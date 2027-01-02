//! Keeping only some rows of a table.

use crate::gather::each_column;
use crate::piece::collect;
use crate::stored::Removal;
use crate::append::push_bits;
use crate::narrow::same_width;
use crate::{Bits, Codes, Narrow, Column, ColumnData, Dictionary, Table, ZONE_ROWS, Zones, get_bit, parallel};
use jssdb_types::{Error, Result};
use std::ops::Range;

/// The bits of the rows in `kept`, moved together.
pub(crate) fn select_bits(bits: &[u64], kept: &[Range<usize>]) -> Bits {
    let (mut out, mut len) = (Bits::new(), 0);
    for r in kept {
        let mut at = r.start;
        while at < r.end {
            // The rest of a word, so that `word` holds only bits of this one.
            let n = (64 - at % 64).min(r.end - at);
            let word = bits[at / 64] >> (at % 64) & (!0 >> (64 - n));
            push_bits(&mut out, len, &[word], n);
            (at, len) = (at + n, len + n);
        }
    }
    out
}

/// `room` is the number of places for further values.
fn select_values<T: Copy>(values: &[T], kept: &[Range<usize>], len: usize, room: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(len + room);
    kept.iter().for_each(|r| out.extend_from_slice(&values[r.clone()]));
    out
}

impl Zones {
    /// Those in `range`.
    fn slice(&self, range: Range<usize>) -> Zones {
        match self {
            Zones::Int64(z) => Zones::Int64(z[range].to_vec()),
            Zones::Float64(z) => Zones::Float64(z[range].to_vec()),
            Zones::None => Zones::None,
        }
    }
}

/// Whether each text of the rows `removed` is also in one of the others, whose codes are `kept`.
fn all_still_used(c: &Column, codes: &[u32], entries: usize, removed: &[Range<usize>], kept: &[u32], validity: Option<&Bits>) -> bool {
    let (mut missing, mut n) = (vec![false; entries], 0);
    for r in removed.iter().cloned().flatten().filter(|r| c.validity.as_ref().is_none_or(|v| get_bit(v, *r))) {
        n += usize::from(!std::mem::replace(&mut missing[codes[r] as usize], true));
    }
    if n == 0 {
        return true;
    }
    for (r, code) in kept.iter().enumerate() {
        if missing[*code as usize] && validity.is_none_or(|v| get_bit(v, r)) {
            missing[*code as usize] = false;
            n -= 1;
            if n == 0 {
                return true;
            }
        }
    }
    false
}

impl Column {
    /// The rows in `rows`. Numbers and dictionary codes are not copied. The dictionary stays as
    /// it is, so it may have texts that no row uses.
    pub fn slice(&self, rows: Range<usize>) -> Result<Column> {
        if rows.is_empty() {
            return Ok(self.select(&[], 0, 0, None));
        }
        let kept = std::slice::from_ref(&rows);
        check_ranges(kept, self.len)?;
        self.load()?;
        let data = match &self.data {
            ColumnData::Int64(d) => ColumnData::Int64(d.slice(rows.clone())),
            ColumnData::Float64(d) => ColumnData::Float64(d.slice(rows.clone())),
            ColumnData::NarrowInt64(n) => ColumnData::NarrowInt64(n.slice(rows.clone())),
            ColumnData::NarrowFloat64(d) => ColumnData::NarrowFloat64(d.with(d.numbers.slice(rows.clone()))),
            ColumnData::Dictionary { codes, dictionary } => {
                ColumnData::Dictionary { codes: codes.slice(rows.clone()), dictionary: dictionary.clone() }
            }
            ColumnData::Bool(_) | ColumnData::Utf8 { .. } => return Ok(self.select(kept, rows.len(), 0, None)),
        };
        let zones = if rows.start.is_multiple_of(ZONE_ROWS) {
            self.zones.slice(rows.start / ZONE_ROWS..rows.end / ZONE_ROWS)
        } else {
            Zones::None
        };
        Ok(Column::assemble_with(data, self.select_validity(kept, rows.len()), rows.len(), zones))
    }

    /// The rows that are left without `removed`, which are ranges as for `Table::remove`.
    pub(crate) fn without(&self, removed: &[Range<usize>]) -> Column {
        let (kept, rows) = others(removed, self.len);
        self.select(&kept, rows, 0, Some(removed))
    }

    fn select_validity(&self, kept: &[Range<usize>], len: usize) -> Option<Bits> {
        let validity = self.validity.as_deref().map(|v| select_bits(v, kept));
        validity.filter(|v| v.iter().map(|w| w.count_ones() as usize).sum::<usize>() < len)
    }

    /// The rows in `kept`, `len` in all, in the same representation. A dictionary keeps
    /// only the entries that are still used. Then, `room` more rows can be appended without copying these again.
    /// `removed` are all other rows, if the caller has them. That saves time if they are few.
    pub(crate) fn select(&self, kept: &[Range<usize>], len: usize, room: usize, removed: Option<&[Range<usize>]>) -> Column {
        let validity = self.select_validity(kept, len);
        let narrow = |n: &Narrow| n.with(same_width!(&n.codes, d => select_values(d, kept, len, room).into()));
        let data = match &self.data {
            ColumnData::Bool(b) => ColumnData::Bool(select_bits(b, kept)),
            ColumnData::Int64(d) => ColumnData::Int64(select_values(d, kept, len, room).into()),
            ColumnData::Float64(d) => ColumnData::Float64(select_values(d, kept, len, room).into()),
            ColumnData::NarrowInt64(n) => ColumnData::NarrowInt64(narrow(n)),
            ColumnData::NarrowFloat64(d) => ColumnData::NarrowFloat64(d.with(narrow(&d.numbers))),
            ColumnData::Utf8 { offsets, bytes } => {
                let size: usize = kept.iter().map(|r| offsets[r.end] - offsets[r.start]).sum();
                let (mut to, mut text) = (Vec::with_capacity(len + 1 + room), String::with_capacity(size + size.checked_div(len).unwrap_or(0) * room));
                to.push(0);
                for r in kept {
                    let (from, base) = (offsets[r.start], text.len());
                    text.push_str(&bytes[from..offsets[r.end]]);
                    to.extend(offsets[r.start + 1..=r.end].iter().map(|o| o - from + base));
                }
                ColumnData::Utf8 { offsets: to.into(), bytes: text.into() }
            }
            ColumnData::Dictionary { codes: old, dictionary } => {
                let mut codes = select_values(old, kept, len, room);
                if removed.is_some_and(|r| all_still_used(self, old, dictionary.len(), r, &codes, validity.as_ref())) {
                    let data = ColumnData::Dictionary { codes: codes.into(), dictionary: dictionary.clone() };
                    return Column::assemble(data, validity, len);
                }
                let live = |r: usize| validity.as_ref().is_none_or(|v| get_bit(v, r));
                let mut used = vec![false; dictionary.len()];
                codes.iter().enumerate().filter(|(r, _)| live(*r)).for_each(|(_, c)| used[*c as usize] = true);
                let mut next = 0;
                let rank: Vec<u32> = used.iter().map(|u| {
                    next += u32::from(*u);
                    next.saturating_sub(1)
                }).collect();
                for (r, c) in codes.iter_mut().enumerate() {
                    *c = if live(r) { rank[*c as usize] } else { 0 };
                }
                let entries = (0..dictionary.len() as u32).filter(|c| used[*c as usize]);
                ColumnData::Dictionary { codes: codes.into(), dictionary: Dictionary::from_sorted(entries.map(|c| dictionary.get(c))) }
            }
        };
        // Up to the first gap every row stays where it is.
        let same = kept.first().filter(|r| r.start == 0).map_or(0, |r| r.end / ZONE_ROWS);
        Column::assemble_with(data, validity, len, self.zones.slice(0..same))
    }
}

/// The rows that are left without `removed`, and how many.
pub(crate) fn others(removed: &[Range<usize>], rows: usize) -> (Vec<Range<usize>>, usize) {
    let starts = std::iter::once(0).chain(removed.iter().map(|r| r.end));
    let ends = removed.iter().map(|r| r.start).chain([rows]);
    let kept: Vec<_> = starts.zip(ends).filter(|(a, b)| a < b).map(|(a, b)| a..b).collect();
    let n = kept.iter().map(Range::len).sum();
    (kept, n)
}

/// Fails unless the ranges are ascending, not empty, do not overlap and end by `rows`.
fn check_ranges(ranges: &[Range<usize>], rows: usize) -> Result<()> {
    let ordered = ranges.windows(2).all(|w| w[0].end <= w[1].start);
    if ordered && ranges.iter().all(|r| r.start < r.end && r.end <= rows) {
        return Ok(());
    }
    Err(Error::Storage(format!("invalid row ranges for a table of {rows} rows")))
}

impl Table {
    /// Only the rows in `kept`: ascending ranges that are not empty and do not overlap.
    pub fn select(&self, kept: &[Range<usize>]) -> Result<Table> {
        check_ranges(kept, self.rows)?;
        let rows = kept.iter().map(Range::len).sum();
        if rows == 0 {
            // Nobody needs to know the values for that.
            let columns = self.columns.iter().map(|c| if c.is_loaded() { c.select(kept, 0, 0, None) } else { Column::empty(c.ty) });
            return Ok(Table { schema: self.schema.clone(), columns: columns.collect(), rows, rules: None });
        }
        self.load()?;
        let columns = self.columns.iter().map(|c| c.select(kept, rows, 0, None)).collect();
        Ok(Table { schema: self.schema.clone(), columns, rows, rules: None })
    }

    /// Like `select`, but columns that are not loaded stay so. Of these only the rows are read.
    pub fn read_rows(&self, columns: &[usize], kept: &[Range<usize>]) -> Result<Vec<Column>> {
        check_ranges(kept, self.rows)?;
        let rows = kept.iter().map(Range::len).sum();
        let one = |i: &usize| {
            let c = &self.columns[*i];
            if rows > 0 && let Some(some) = c.noted_rows(kept) {
                return Ok(some);
            }
            if c.is_loaded() || rows == 0 {
                return match kept {
                    [one] => c.slice(one.clone()),
                    _ if rows == 0 => Ok(Column::empty(c.ty)),
                    _ => Ok(c.select(kept, rows, 0, None)),
                };
            }
            let (mut parts, mut at) = (vec![], 0);
            while at < kept.len() {
                // All ranges that end in the zone where this one ends, but at most a zone at once.
                let end = (kept[at].end.div_ceil(ZONE_ROWS) * ZONE_ROWS).min(self.rows);
                let n = kept[at..].partition_point(|k| k.end <= end);
                let (from, to) = (kept[at].start, kept[at + n - 1].end);
                for start in (from..to).step_by(ZONE_ROWS) {
                    let piece = start..to.min(start + ZONE_ROWS);
                    let mine = kept[at..at + n].iter().map(|k| k.start.max(piece.start)..k.end.min(piece.end));
                    let mine: Vec<_> = mine.filter(|k| k.start < k.end).map(|k| k.start - start..k.end - start).collect();
                    if !mine.is_empty() {
                        // Only what is needed stays in memory.
                        let some = collect(c.ty, &[(c.piece(piece)?, mine)], false);
                        let all = std::iter::once(0..some.len).collect();
                        parts.push((some, all));
                    }
                }
                at += n;
            }
            let all = collect(c.ty, &parts, false);
            Ok(Column::assemble(all.data.clone(), all.validity.clone(), all.len))
        };
        each_column(columns.iter().collect(), rows, one)
    }

    /// Whether `remove` would accept these ranges.
    pub fn check_remove(&self, removed: &[Range<usize>]) -> Result<()> {
        check_ranges(removed, self.rows)
    }

    /// Take out the rows in `removed`, ranges as for `select`, or change nothing and fail.
    /// The others move together in their order. Small columns are written anew at once. Large ones only note what is gone
    /// and are put together when somebody reads them, see `changed`.
    pub fn remove(&mut self, removed: &[Range<usize>]) -> Result<()> {
        self.check_remove(removed)?;
        if removed.is_empty() {
            return Ok(());
        }
        let rows = self.rows - removed.iter().map(Range::len).sum::<usize>();
        let mut removal = Removal::new(removed);
        let now: Vec<_> = self.columns.iter_mut().filter_map(|c| (!c.remove_later(&mut removal) && !c.note_removal(&mut removal)).then_some(c)).collect();
        drop(removal);
        if now.is_empty() {
            self.rows = rows;
            return Ok(());
        }
        let (kept, _) = others(removed, self.rows);
        // An update appends the new versions. Memory that nobody writes to costs nothing.
        let room = rows / 4;
        let threads = if self.rows < ZONE_ROWS { 1 } else { parallel::available().min(now.len()) };
        // Each column replaces its old form at once, so that few exist twice.
        parallel::map(now.into_iter(), threads, |c| *c = c.select(&kept, rows, room, Some(removed)));
        self.rows = rows;
        Ok(())
    }

    /// How many threads should copy all columns.
    pub(crate) fn copy_threads(&self) -> usize {
        if self.rows < ZONE_ROWS { 1 } else { parallel::available().min(self.columns.len()) }
    }
}
