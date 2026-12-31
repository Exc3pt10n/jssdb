//! Some rows of a column that is not loaded.
//!
//! A piece is a `Column` without statistics and zones: whoever reads a column in pieces needs neither,
//! and computing them would cost more than reading.

use crate::append::{all_ones, push_bits};
use crate::parts::{check, ensure};
use crate::select::select_bits;
use crate::stored::Values;
use crate::{Bits, Column, ColumnData, ColumnStats, Dictionary, Zones};
use jssdb_types::{DataType, Result};
use std::ops::Range;

/// Without statistics and zones.
pub(crate) fn bare(data: ColumnData, validity: Option<Bits>, len: usize) -> Column {
    let count = |v: &Bits| v.iter().map(|w| w.count_ones() as usize).sum::<usize>();
    let validity = validity.filter(|v| count(v) < len);
    Column::own(Values { data, validity, len, stats: ColumnStats::default(), zones: Zones::None, coded: Default::default() })
}

/// Which rows to take of a column.
pub(crate) type Part = (Column, Vec<Range<usize>>);

/// Some rows of some columns, one after the other. If `codes`, all have the same dictionary, which the result
/// has, too. Otherwise text is plain.
pub(crate) fn collect(ty: DataType, parts: &[Part], codes: bool) -> Column {
    let len = parts.iter().flat_map(|(_, rows)| rows).map(Range::len).sum();
    let bits = |of: &dyn Fn(&Column) -> Bits| {
        let (mut out, mut at) = (Bits::new(), 0);
        for (c, rows) in parts {
            let n = rows.iter().map(Range::len).sum();
            push_bits(&mut out, at, &select_bits(&of(c), rows), n);
            at += n;
        }
        out
    };
    let nulls = parts.iter().any(|(c, _)| c.validity.is_some());
    let validity = nulls.then(|| bits(&|c| c.validity.clone().unwrap_or_else(|| all_ones(c.len))));
    let ranges = || parts.iter().flat_map(|(c, rows)| rows.iter().map(move |r| (c, r.clone())));
    let data = match ty {
        DataType::Bool => ColumnData::Bool(bits(&|c| match &c.data {
            ColumnData::Bool(b) => b.clone(),
            _ => unreachable!("a bool column"),
        })),
        DataType::Int64 => {
            let mut out = Vec::with_capacity(len);
            ranges().for_each(|(c, r)| out.extend_from_slice(&c.data.integers(r).expect("integers")));
            ColumnData::Int64(out.into())
        }
        DataType::Float64 => {
            let mut out = Vec::with_capacity(len);
            ranges().for_each(|(c, r)| out.extend_from_slice(&c.data.floats(r).expect("floats")));
            ColumnData::Float64(out.into())
        }
        DataType::Utf8 => {
            let first = parts.first().map(|(c, _)| &c.data);
            if let (true, Some(ColumnData::Dictionary { dictionary, .. })) = (codes, first) {
                let mut out = Vec::with_capacity(len);
                for (c, r) in ranges() {
                    let ColumnData::Dictionary { codes, .. } = &c.data else { unreachable!("all have the dictionary") };
                    out.extend_from_slice(&codes[r]);
                }
                ColumnData::Dictionary { codes: out.into(), dictionary: dictionary.clone() }
            } else {
                let (mut offsets, mut bytes) = (Vec::with_capacity(len + 1), String::new());
                offsets.push(0);
                for (c, r) in ranges() {
                    for i in r {
                        bytes.push_str(c.text(i).unwrap_or(""));
                        offsets.push(bytes.len());
                    }
                }
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
        }
    };
    bare(data, validity, len)
}

impl Column {
    /// Check values like `from_parts`, but derive no statistics and no zones. `validity` may be there without a NULL.
    /// If `rows` is a part of them, only these stay.
    pub fn piece_from_parts(data: ColumnData, validity: Option<Bits>, len: usize, rows: Range<usize>) -> Result<Column> {
        check(data.view(), validity.as_deref(), len)?;
        ensure(rows.start <= rows.end && rows.end <= len, "wrong rows")?;
        let c = bare(data, validity, len);
        if rows == (0..len) {
            return Ok(c);
        }
        let (ty, codes) = (c.ty, matches!(c.data, ColumnData::Dictionary { .. }));
        Ok(collect(ty, &[(c, vec![rows])], codes))
    }

    /// The dictionary of a text column that has one.
    pub fn dictionary(&self) -> Option<&Dictionary> {
        if let ColumnData::Dictionary { dictionary, .. } = &self.data { Some(dictionary) } else { None }
    }
}

impl Zones {
    /// Add the zones of the rows that follow.
    pub fn extend(&mut self, more: &Zones) {
        match (&mut *self, more) {
            (Zones::Int64(a), Zones::Int64(b)) => a.extend(b),
            (Zones::Float64(a), Zones::Float64(b)) => a.extend(b),
            (Zones::None, b) => *self = b.clone(),
            _ => unreachable!("zones of one column"),
        }
    }

    /// The smallest and largest value in all zones.
    pub fn integers(&self) -> Option<(i64, i64)> {
        if let Zones::Int64(z) = self { crate::merge(z, |a, b| a.cmp(&b)) } else { None }
    }

    /// The zones of a column in memory, such as a piece.
    pub fn of(c: &Column) -> Zones {
        Column::assemble(c.data.clone(), c.validity.clone(), c.len).zones.clone()
    }
}
