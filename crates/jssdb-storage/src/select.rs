//! Keeping only some rows of a table.

use crate::append::push_bits;
use crate::{Bits, Column, ColumnData, Dictionary, Table, ZONE_ROWS, get_bit, parallel};
use jssdb_types::{Error, Result};
use std::ops::Range;

/// The bits of the rows in `kept`, moved together.
fn select_bits(bits: &[u64], kept: &[Range<usize>]) -> Bits {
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

fn select_values<T: Copy>(values: &[T], kept: &[Range<usize>], len: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(len);
    kept.iter().for_each(|r| out.extend_from_slice(&values[r.clone()]));
    out
}

impl Column {
    /// A copy of the rows in `rows`.
    pub fn slice(&self, rows: Range<usize>) -> Result<Column> {
        if rows.is_empty() {
            return Ok(self.select(&[], 0));
        }
        let rows = std::slice::from_ref(&rows);
        check_ranges(rows, self.len)?;
        Ok(self.select(rows, rows[0].len()))
    }

    /// The rows in `kept`, `len` in all, in the same representation. A dictionary keeps
    /// only the entries that are still used.
    fn select(&self, kept: &[Range<usize>], len: usize) -> Column {
        let validity = self.validity.as_deref().map(|v| select_bits(v, kept));
        let nulls = |v: &Bits| v.iter().map(|w| w.count_ones() as usize).sum::<usize>() < len;
        let validity = validity.filter(nulls);
        let data = match &self.data {
            ColumnData::Bool(b) => ColumnData::Bool(select_bits(b, kept)),
            ColumnData::Int64(d) => ColumnData::Int64(select_values(d, kept, len)),
            ColumnData::Float64(d) => ColumnData::Float64(select_values(d, kept, len)),
            ColumnData::Utf8 { offsets, bytes } => {
                let size = kept.iter().map(|r| offsets[r.end] - offsets[r.start]).sum();
                let (mut to, mut text) = (Vec::with_capacity(len + 1), String::with_capacity(size));
                to.push(0);
                for r in kept {
                    let (from, base) = (offsets[r.start], text.len());
                    text.push_str(&bytes[from..offsets[r.end]]);
                    to.extend(offsets[r.start + 1..=r.end].iter().map(|o| o - from + base));
                }
                ColumnData::Utf8 { offsets: to, bytes: text }
            }
            ColumnData::Dictionary { codes, dictionary } => {
                let mut codes = select_values(codes, kept, len);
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
                ColumnData::Dictionary { codes, dictionary: Dictionary::from_sorted(entries.map(|c| dictionary.get(c))) }
            }
        };
        Column::assemble(data, validity, len)
    }
}

/// The rows that are left without `removed`, and how many.
fn others(removed: &[Range<usize>], rows: usize) -> (Vec<Range<usize>>, usize) {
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
        let columns = self.columns.iter().map(|c| c.select(kept, rows)).collect();
        Ok(Table { schema: self.schema.clone(), columns, rows })
    }

    /// Whether `remove` would accept these ranges.
    pub fn check_remove(&self, removed: &[Range<usize>]) -> Result<()> {
        check_ranges(removed, self.rows)
    }

    /// Take out the rows in `removed`, ranges as for `select`, or change nothing and fail.
    /// The others move together in their order. Every column is written anew, so the
    /// time depends on the size of the table and not on the number of rows removed.
    pub fn remove(&mut self, removed: &[Range<usize>]) -> Result<()> {
        self.check_remove(removed)?;
        if removed.is_empty() {
            return Ok(());
        }
        let (kept, rows) = others(removed, self.rows);
        let threads = self.copy_threads();
        // Each column replaces its old form at once, so that few exist twice.
        parallel::map(self.columns.iter_mut(), threads, |c| *c = c.select(&kept, rows));
        self.rows = rows;
        Ok(())
    }

    fn copy_threads(&self) -> usize {
        if self.rows < ZONE_ROWS { 1 } else { parallel::available().min(self.columns.len()) }
    }

    /// What `remove` and then `append` would make of a clone, copying each column only once.
    /// The caller has checked both.
    pub(crate) fn replaced(&self, removed: &[Range<usize>], added: &Table) -> Table {
        let (kept, rows) = others(removed, self.rows);
        let columns = parallel::map(self.columns.iter().zip(&added.columns), self.copy_threads(), |(old, more)| {
            let mut c = if removed.is_empty() { old.clone_with_room(more) } else { old.select(&kept, rows) };
            if !more.is_empty() {
                c.append(more);
            }
            c
        });
        Table { schema: self.schema.clone(), columns, rows: rows + added.rows }
    }
}
