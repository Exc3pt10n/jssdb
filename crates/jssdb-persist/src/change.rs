//! Entries of the log, and what they do to a table.
//!
//! Entries name rows by position. While the log is read, removed rows are only noted,
//! so that the table is rewritten once and not for every entry. The *place* of a row is
//! where it would be if no row had ever been removed: first the rows of the file, then
//! all rows of the log. Its position counts only the rows that are still there.

use crate::format::{Bytes, corrupt};
use crate::{Result, count};
use jssdb_storage::Table;
use std::ops::Range;

/// Rows as ascending ranges that are not empty and do not overlap.
pub(crate) type Rows = Vec<Range<u64>>;

/// One log entry: take out some rows, then add some at the end.
pub(crate) struct LogEntry {
    /// For an entry that removes rows, how many entries of the same table the log holds
    /// before it, and how many rows the table then has. If either differs, an entry is
    /// missing and the positions mean other rows.
    pub expects: Option<(u64, u64)>,
    pub removed: Rows,
    pub added: Table,
}

/// What the entries read so far have done to one table.
pub(crate) struct Progress {
    pub entries: u64,
    /// Rows of the file and rows added, including those removed since.
    places: u64,
    /// The places of removed rows.
    pub gone: Rows,
}

impl Progress {
    pub fn new(rows: u64) -> Progress {
        Progress { entries: 0, places: rows, gone: Vec::new() }
    }

    /// Whether the entry was written for the table as it is now.
    pub fn fits(&self, e: &LogEntry) -> bool {
        e.expects.is_none_or(|e| e == (self.entries, self.places - count(&self.gone)))
    }

    /// Note an entry that fits.
    pub fn apply(&mut self, e: &LogEntry) {
        if !e.removed.is_empty() {
            self.gone = remove_more(&self.gone, &e.removed);
        }
        self.entries += 1;
        self.places = self.places.saturating_add(e.added.rows() as u64);
    }
}

/// Add a range behind all others.
fn push(out: &mut Rows, r: Range<u64>) {
    match out.last_mut() {
        _ if r.is_empty() => {}
        Some(l) if l.end == r.start => l.end = r.end,
        _ => out.push(r),
    }
}

/// The places `gone` and those of the rows that are then at the positions `removed`.
fn remove_more(gone: &[Range<u64>], removed: &[Range<u64>]) -> Rows {
    let mut out = Rows::new();
    let mut before = 0;
    let mut gone = gone.iter().peekable();
    for r in removed {
        let mut at = r.start;
        // Every gap that lies before the end of the range, which may be split by it.
        while let Some(g) = gone.next_if(|g| g.start - before < r.end) {
            let position = g.start - before;
            if position > at {
                push(&mut out, at + before..g.start);
                at = position;
            }
            push(&mut out, g.clone());
            before += g.end - g.start;
        }
        push(&mut out, at + before..r.end + before);
    }
    gone.for_each(|g| push(&mut out, g.clone()));
    out
}

/// `rows` without those in `removed`, counted as if the latter had never been there.
pub(crate) fn renumber(rows: &[Range<u64>], removed: &[Range<u64>]) -> Rows {
    let mut out = Rows::new();
    let (mut i, mut before) = (0, 0);
    // Called with ascending positions.
    let mut position = |at: u64| {
        while let Some(r) = removed.get(i).filter(|r| r.end <= at) {
            before += r.end - r.start;
            i += 1;
        }
        at - before - removed.get(i).map_or(0, |r| at.saturating_sub(r.start))
    };
    for r in rows {
        let (from, to) = (position(r.start), position(r.end));
        push(&mut out, from..to);
    }
    out
}

/// Ranges as they are passed to a table, all of whose rows are in memory.
pub(crate) fn in_memory(rows: &[Range<u64>]) -> Vec<Range<usize>> {
    rows.iter().map(|r| r.start as usize..r.end as usize).collect()
}

fn put_number(out: &mut Vec<u8>, mut n: u64) {
    while n > 127 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// Accepts only the shortest form.
fn number(b: &mut Bytes) -> Result<u64> {
    let mut n = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = b.u8()?;
        let bits = u64::from(byte & 0x7f);
        if bits << shift >> shift != bits || byte == 0 && shift > 0 {
            break;
        }
        n |= bits << shift;
        if byte < 0x80 {
            return Ok(n);
        }
    }
    corrupt("invalid number")
}

/// Each range as the distance to the one before it and its length, in seven bits per byte.
pub(crate) fn put_ranges(out: &mut Vec<u8>, rows: &[Range<usize>]) {
    out.extend((rows.len() as u64).to_le_bytes());
    let mut at = 0;
    for r in rows {
        put_number(out, (r.start - at) as u64);
        put_number(out, r.len() as u64);
        at = r.end;
    }
}

/// Ranges within the first `rows` rows.
pub(crate) fn ranges(b: &mut Bytes, rows: u64) -> Result<Rows> {
    let (n, mut at, mut out) = (b.u64()?, 0u64, Rows::new());
    for _ in 0..n {
        let start = at.checked_add(number(b)?);
        let end = start.and_then(|s| Some((s, s.checked_add(number(b).ok()?)?)));
        let Some((start, end)) = end.filter(|(s, e)| s < e && *e <= rows) else {
            return corrupt("invalid row ranges");
        };
        out.push(start..end);
        at = end;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next(s: &mut u64) -> u64 {
        *s = s.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        *s >> 40
    }

    fn random(s: &mut u64, rows: u64) -> Rows {
        let (mut out, mut at) = (Rows::new(), 0);
        let step = 1 + next(s) % 5;
        loop {
            let from = at + next(s) % step;
            at = from + 1 + next(s) % step;
            if at > rows {
                return out;
            }
            out.push(from..at);
        }
    }

    fn list(rows: &[Range<u64>]) -> Vec<u64> {
        rows.iter().cloned().flatten().collect()
    }

    #[test]
    fn positions_and_places_match_a_list_of_rows() {
        for seed in 0..5000 {
            let s = &mut (seed * 7919 + 1);
            let all = next(s) % 40;
            let (mut there, mut gone): (Vec<u64>, Rows) = ((0..all).collect(), Rows::new());
            for _ in 0..4 {
                let removed = random(s, there.len() as u64);
                gone = remove_more(&gone, &removed);
                let positions = list(&removed);
                let mut at = 0..;
                there.retain(|_| !positions.contains(&at.next().unwrap()));
                assert!(gone.windows(2).all(|w| w[0].end < w[1].start), "{gone:?}");
                assert_eq!(list(&gone), (0..all).filter(|r| !there.contains(r)).collect::<Vec<_>>());
            }
            let some = random(s, all);
            let left = list(&some).into_iter().filter_map(|r| there.iter().position(|t| *t == r));
            assert_eq!(list(&renumber(&some, &gone)), left.map(|p| p as u64).collect::<Vec<_>>());
        }
    }

    #[test]
    fn ranges_survive_and_bad_ones_are_refused() {
        for seed in 0..2000 {
            let s = &mut (seed * 7919 + 1);
            let rows = [30, 1000, u64::MAX >> 1][next(s) as usize % 3];
            let mut want = random(s, rows.min(1000));
            if rows > 1000 {
                want.push(1 << 40..rows);
            }
            let mut bytes = Vec::new();
            put_ranges(&mut bytes, &in_memory(&want));
            let mut b = Bytes(&bytes);
            assert_eq!(ranges(&mut b, rows).unwrap(), want);
            assert!(b.0.is_empty());
            if let Some(last) = want.last() {
                assert!(ranges(&mut Bytes(&bytes), last.end - 1).is_err());
                assert!(ranges(&mut Bytes(&bytes[..bytes.len() - 1]), rows).is_err());
            }
        }
        let read = |numbers: &[u8]| ranges(&mut Bytes(&[&1u64.to_le_bytes()[..], numbers].concat()), u64::MAX);
        assert_eq!(read(&[1, 2]).unwrap(), [Range { start: 1, end: 3 }]);
        assert!(read(&[1, 0]).is_err(), "empty");
        assert!(read(&[0x81, 0, 1]).is_err(), "not the shortest form");
        assert!(read(&[&[0xff; 9][..], &[2, 1]].concat()).is_err(), "more than 64 bits");
        assert!(read(&[&[0xff; 9][..], &[1, 1]].concat()).is_err(), "the end is beyond 64 bits");
        assert!(ranges(&mut Bytes(&[0xff; 100]), u64::MAX).is_err());
    }
}
