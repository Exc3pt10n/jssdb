//! Tables that are too large for the memory.
//!
//! `Database::load_within` says which columns of a query stay in their file. A worker reads those in pieces as
//! large as a zone. Its batches copy from there, except for narrow numbers, whose memory they share as long as they live.
//! Whoever keeps rows of a batch copies them in any case. Only the dictionaries stay in memory.

use super::*;
use jssdb_storage::Reuse;
use std::ops::Range;

/// A column of a table.
#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub(super) column: &'a Column,
    /// Read it in pieces.
    pub(super) streamed: bool,
}

impl Input<'_> {
    /// Might any of these rows meet the condition, by the zones?
    pub(super) fn may_match(&self, op: CmpOp, v: &Value, start: usize, len: usize) -> bool {
        if !self.streamed {
            if let Value::Utf8(v) = v {
                let covered = start / ZONE_ROWS..(start + len).div_ceil(ZONE_ROWS);
                return self.column.text_zones_may(covered, |low, high| may_match(op, low.cmp(v), high.cmp(v)));
            }
            return zones_may_match(self.column.zones(), start / ZONE_ROWS..(start + len).div_ceil(ZONE_ROWS), op, v);
        }
        if !matches!(self.column.data_type(), DataType::Int64 | DataType::Float64) {
            return true;
        }
        // If they cannot be read, the rows cannot either, and that is reported.
        let Ok(zones) = self.column.stored_zones(start..start + len) else { return true };
        zones.into_iter().any(|(zones, covered)| zones_may_match(zones, covered, op, v))
    }
}

impl<'a> Input<'a> {
    /// Give `f` the bounds of the values of each zone with some of these rows, or nothing if they are not known.
    pub(super) fn zones(&self, start: usize, len: usize, mut f: impl FnMut(&Zones, Range<usize>)) {
        if !self.streamed {
            f(self.column.zones(), start / ZONE_ROWS..(start + len).div_ceil(ZONE_ROWS));
        } else if let Ok(zones) = self.column.stored_zones(start..start + len) {
            zones.into_iter().for_each(|(z, covered)| f(z, covered));
        }
    }
}

/// The bounds of a streamed integer column, as in `Exec::span`.
pub(super) fn span(c: &Column) -> Option<(i64, i64)> {
    if c.data_type() != DataType::Int64 {
        return None;
    }
    // This includes values that are gone, which does no harm.
    let own = c.stored_zones(0..c.len()).ok()?;
    let own = own.into_iter().next().and_then(|(z, _)| z.integers());
    let added = c.stored_added().and_then(|a| a.zones().integers());
    Some([own, added].into_iter().flatten().fold(NOTHING, cover))
}

/// The piece of a table that a worker is reading.
#[derive(Default)]
pub(super) struct Window {
    rows: Range<usize>,
    /// Those of the streamed columns that were needed so far.
    pieces: Vec<Option<Column>>,
    reuse: Reuse,
}

impl Window {
    /// Forget the piece, before another table.
    pub(super) fn leave(&mut self) {
        self.rows = 0..0;
        self.reuse.leave(self.pieces.drain(..).flatten());
    }

    /// Prepare for reading a batch, which must not cross the end of a run of batches with together `ZONE_ROWS` rows.
    pub(super) fn go_to(&mut self, cols: &[Option<Input>], rows: usize, start: usize, len: usize) -> Result<()> {
        if start >= self.rows.start && start + len <= self.rows.end || cols.iter().flatten().all(|c| !c.streamed) {
            return Ok(());
        }
        // Give them up before others are read, which then use the same memory.
        self.leave();
        let size = (ZONE_ROWS / len.max(1)).max(1) * len;
        let first = start / size.max(1) * size;
        // The last batch can be shorter than the others.
        self.rows = if start + len >= rows { start..rows } else { first..(first + size).min(rows) };
        self.pieces.resize(cols.len(), None);
        Ok(())
    }

    /// Some rows of the column that is the `at`th of the table, all within the piece.
    pub(super) fn read<'a>(&mut self, at: usize, c: &'a Column, start: usize, len: usize) -> Result<Vector<'a>> {
        if self.pieces[at].is_none() {
            self.pieces[at] = Some(c.piece(self.rows.clone())?);
        }
        let piece = self.pieces[at].as_ref().expect("just read");
        let start = start - self.rows.start;
        let (rows, words) = (start..start + len, start / 64..(start + len).div_ceil(64));
        let data = match piece.data() {
            ColumnData::Bool(b) => Data::Bool(b[words.clone()].to_vec().into()),
            ColumnData::Int64(d) => Data::I64(d[rows].to_vec().into()),
            ColumnData::Float64(d) => Data::F64(d[rows].to_vec().into()),
            ColumnData::Utf8 { offsets, bytes } => {
                let mut texts = Flat { offsets: Vec::with_capacity(len + 1), ..Flat::default() };
                texts.offsets.push(0);
                texts.extend(&offsets[start..=start + len], bytes);
                texts.into()
            }
            ColumnData::Dictionary { codes, .. } => {
                Data::Dict(codes[rows].to_vec().into(), c.stored_dictionary()?.expect("the piece has its codes"))
            }
            ColumnData::NarrowInt64(n) => Data::NarrowI64(Cow::Owned(n.clone()), start),
            ColumnData::NarrowFloat64(d) => Data::NarrowF64(Cow::Owned(d.clone()), start),
        };
        Ok(Vector { data, valid: piece.validity().map(|v| v[words].to_vec().into()) })
    }
}

impl<'a> Exec<'a> {
    pub(super) fn input(&self, column: &'a Column) -> Input<'a> {
        Input { column, streamed: self.streamed.contains(column) }
    }
}
