//! A second form of plain text columns in memory: codes into a dictionary, for queries that group by them often.
//!
//! `Table::encode_text` replaces text by codes when a table is loaded, but only text with few different values. For
//! more, building the dictionary takes longer than some queries, every new value would mean numbering all rows
//! again, and a file would have to be read with its whole dictionary. So such codes are kept next to the plain text and
//! never written. They are made once queries have spent as much time as that takes, and are gone with the
//! next change of the column or when its memory is given back.

use crate::stored::Values;
use crate::{Column, ColumnData, Database, Dictionary, ZONE_ROWS, get_bit, parallel};
use jssdb_jqir::Node;
use jssdb_types::{Cancel, DataType, Result};
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Duration;

/// Belongs to the values of one column.
#[derive(Default)]
pub(crate) struct Cell {
    /// Nanoseconds that queries spent which codes could have helped.
    spent: AtomicU64,
    /// `None` if there are too many different texts.
    coded: OnceLock<Option<Column>>,
    building: Mutex<()>,
}

/// Values that are copied are about to change.
impl Clone for Cell {
    fn clone(&self) -> Self {
        Cell::default()
    }
}

impl std::fmt::Debug for Cell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.coded().is_some() { "coded" } else { "not coded" })
    }
}

impl Cell {
    fn coded(&self) -> Option<&Column> {
        self.coded.get().and_then(Option::as_ref)
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.coded().map_or(0, Column::heap_bytes)
    }
}

/// Smaller columns are grouped fast enough.
const MIN_ROWS: usize = 100_000;

/// What a build takes on one thread, in nanoseconds per row and per byte of text: measured on a cloud machine for
/// 10M rows with 0.7M and 3.9M different texts, and rounded up.
const NS_PER_ROW: usize = 200;
const NS_PER_BYTE: usize = 10;

impl Column {
    /// This column with its text as codes, if they were made. Whoever has the result keeps them.
    pub fn coded(&self) -> Option<&Column> {
        if self.is_loaded() { self.coded.coded() } else { None }
    }

    /// Whether `code_text` could do something for this loaded column.
    fn codable(&self) -> bool {
        self.data_type() == DataType::Utf8
            && self.len() >= MIN_ROWS
            && self.is_loaded()
            && matches!(self.data(), ColumnData::Utf8 { .. })
            && self.coded.coded.get().is_none()
    }

    /// Note that a query took `time` which grouped by this column.
    pub fn grouped_for(&self, time: Duration) {
        if self.codable() {
            self.coded.spent.fetch_add(time.as_nanos().try_into().unwrap_or(u64::MAX), Relaxed);
        }
    }

    /// If queries have spent the time that it takes to make codes on `threads` threads, the bytes that these need at most.
    pub fn wants_codes(&self, threads: usize) -> Option<usize> {
        if !self.codable() {
            return None;
        }
        let ColumnData::Utf8 { bytes, .. } = self.data() else { return None };
        let cost = (self.len() * NS_PER_ROW + bytes.len() * NS_PER_BYTE) / threads.max(1);
        (self.coded.spent.load(Relaxed) >= cost as u64).then(|| most_bytes(self))
    }

    /// Make the codes, unless they are there, another thread is making them, or there are fewer than two rows for each
    /// different text. Until `cancel` fires.
    pub fn code_text(&self, threads: usize, cancel: &Cancel) -> Result<Option<&Column>> {
        if self.data_type() != DataType::Utf8 || !matches!(self.data(), ColumnData::Utf8 { .. }) {
            return Ok(None);
        }
        let _building = match self.coded.building.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(self.coded()),
        };
        if self.coded.coded.get().is_none() {
            let made = encode(self, threads, cancel)?;
            let _ = self.coded.coded.set(made.map(|data| self.with(data)));
        }
        Ok(self.coded())
    }
}

impl Database {
    /// This database with codes in the place of the text that a plan reads, where they were made. `None` if there are none.
    pub fn with_codes(&self, plan: &Node) -> Option<Database> {
        let mut coded: Vec<(&str, usize, &Column)> = vec![];
        plan.each_scan(&mut |table, columns| {
            let Some((name, t)) = self.tables.get_key_value(table) else { return };
            coded.extend(columns.iter().filter_map(|i| Some((name.as_str(), *i, t.columns.get(*i)?.coded()?))));
        });
        if coded.is_empty() {
            return None;
        }
        let mut db = self.clone();
        for (table, i, c) in coded {
            db.table_mut(table).expect("just read").columns[i] = c.clone();
        }
        Some(db)
    }
}

/// A code for each row, and a dictionary with an entry for every second one that has all of the text.
fn most_bytes(v: &Values) -> usize {
    let ColumnData::Utf8 { bytes, .. } = &v.data else { return 0 };
    8 * v.len + 16 + bytes.len() + v.validity.as_ref().map_or(0, |b| 8 * b.len())
}

fn hash(s: &[u8]) -> u64 {
    let mix = |h: u64, w: u64| {
        let p = u128::from(h ^ w) * 0x9e37_79b9_7f4a_7c15;
        p as u64 ^ (p >> 64) as u64
    };
    let (words, tail) = s.as_chunks::<8>();
    let h = words.iter().fold(0x2545_f491_4f6c_dd1d, |h, w| mix(h, u64::from_le_bytes(*w)));
    let mut last = [0; 8];
    last[..tail.len()].copy_from_slice(tail);
    // The length tells padding from real zeros. The last step spreads what only the length changed.
    mix(mix(h, u64::from_le_bytes(last) ^ (s.len() as u64) << 56), 0xd6e8_feb8_6659_fd93)
}

/// Numbers different texts in the order in which they come.
#[derive(Default)]
struct Numbers<'a> {
    /// The high half of a hash and the number plus one, or 0.
    slots: Vec<u64>,
    texts: Vec<(u64, &'a str)>,
}

impl<'a> Numbers<'a> {
    fn number(&mut self, h: u64, s: &'a str) -> u32 {
        if self.texts.len() * 3 >= self.slots.len() * 2 {
            self.grow();
        }
        let (mask, high) = (self.slots.len() - 1, h & !u64::from(u32::MAX));
        let mut at = (h >> 32) as usize & mask;
        loop {
            let slot = self.slots[at];
            if slot == 0 {
                self.texts.push((h, s));
                self.slots[at] = high | self.texts.len() as u64;
                return self.texts.len() as u32 - 1;
            }
            let n = slot as u32 - 1;
            if slot & !u64::from(u32::MAX) == high && self.texts[n as usize].1 == s {
                return n;
            }
            at = (at + 1) & mask;
        }
    }

    fn grow(&mut self) {
        let size = (2 * self.slots.len()).max(1024);
        self.slots.clear();
        self.slots.resize(size, 0);
        for (i, (h, _)) in self.texts.iter().enumerate() {
            let mut at = (h >> 32) as usize & (size - 1);
            while self.slots[at] != 0 {
                at = (at + 1) & (size - 1);
            }
            self.slots[at] = h & !u64::from(u32::MAX) | (i as u64 + 1);
        }
    }
}

/// Parts in which the texts of all threads are compared, by the low bits of the hash.
const PARTS: usize = 64;

/// The numbers of some rows, and the numbered texts with their hashes.
type Numbered<'a> = (Vec<u32>, Vec<(u64, &'a str)>);

/// A different text of one thread, by its place among those of all threads.
type Text<'a> = (u32, u64, &'a str);

fn encode(v: &Values, threads: usize, cancel: &Cancel) -> Result<Option<ColumnData>> {
    let ColumnData::Utf8 { offsets, bytes } = &v.data else { return Ok(None) };
    let threads = threads.clamp(1, v.len.div_ceil(ZONE_ROWS).max(1));
    let most = v.len / 2;
    if u32::try_from(v.len).is_err() {
        return Ok(None);
    }
    // Every thread numbers the texts in its rows.
    let size = v.len.div_ceil(threads).max(1);
    let ranges: Vec<Range<usize>> = (0..v.len).step_by(size).map(|s| s..(s + size).min(v.len)).collect();
    let live = |r: usize| v.validity.as_ref().is_none_or(|b| get_bit(b, r));
    let count = |rows: Range<usize>| -> Result<Option<Numbered>> {
        let (mut numbers, mut codes) = (Numbers::default(), Vec::with_capacity(rows.len()));
        for r in rows {
            if codes.len() % ZONE_ROWS == 0 {
                cancel.check()?;
                if numbers.texts.len() > most {
                    return Ok(None);
                }
            }
            codes.push(if live(r) {
                let s = &bytes[offsets[r]..offsets[r + 1]];
                numbers.number(hash(s.as_bytes()), s)
            } else {
                0
            });
        }
        Ok(Some((codes, numbers.texts)))
    };
    let done = parallel::map(ranges.into_iter(), threads, count).into_iter().collect::<Result<Option<Vec<_>>>>()?;
    let Some(mut done) = done else { return Ok(None) };
    let mut first = vec![0];
    done.iter().for_each(|(_, texts)| first.push(first[first.len() - 1] + texts.len()));
    let all = first[done.len()];
    // The text that stands for each one: the first equal one of all threads.
    let same: Vec<AtomicU32> = (0..all).map(|_| AtomicU32::new(0)).collect();
    let part = |p: usize| -> Result<Vec<Text>> {
        cancel.check()?;
        let (mut numbers, mut places) = (Numbers::default(), Vec::<Text>::new());
        for ((_, texts), first) in done.iter().zip(&first) {
            for (i, (h, s)) in texts.iter().enumerate().filter(|(_, (h, _))| *h as usize % PARTS == p) {
                let (n, place) = (numbers.number(*h, s) as usize, (first + i) as u32);
                if n == places.len() {
                    places.push((place, *h, s));
                }
                same[place as usize].store(places[n].0, Relaxed);
            }
        }
        Ok(places)
    };
    let parts = parallel::map(0..PARTS, threads, part).into_iter().collect::<Result<Vec<_>>>()?;
    let distinct = parts.iter().map(Vec::len).sum::<usize>();
    // Without any text there is one entry nevertheless.
    if distinct.max(1) > most {
        return Ok(None);
    }
    let sorted = sort(&parts, threads, cancel)?;
    // The code of each text that stands for others.
    let code: Vec<AtomicU32> = (0..all).map(|_| AtomicU32::new(0)).collect();
    let starts = sorted.iter().scan(0, |at, b| Some(std::mem::replace(at, *at + b.len())));
    let write = |(b, start): (&Vec<(u32, &str)>, usize)| {
        b.iter().enumerate().for_each(|(i, (place, _))| code[*place as usize].store((start + i) as u32, Relaxed));
    };
    parallel::map(sorted.iter().zip(starts), threads, write);
    let dictionary = Dictionary::from_sorted(sorted.iter().flatten().map(|(_, s)| *s));
    cancel.check()?;
    let recode = |((codes, texts), first): (&mut Numbered, &usize)| {
        let new = |i: usize| code[same[first + i].load(Relaxed) as usize].load(Relaxed);
        let new: Vec<u32> = (0..texts.len()).map(new).collect();
        // Without any text there are only NULLs, whose code is 0.
        if !new.is_empty() {
            codes.iter_mut().for_each(|c| *c = new[*c as usize]);
        }
    };
    parallel::map(done.iter_mut().zip(&first), threads, recode);
    let mut codes = Vec::with_capacity(v.len);
    done.iter().for_each(|(c, _)| codes.extend_from_slice(c));
    if v.validity.is_some() {
        (0..v.len).filter(|r| !live(*r)).for_each(|r| codes[r] = 0);
    }
    Ok(Some(ColumnData::Dictionary { codes: codes.into(), dictionary }))
}

/// All texts in ascending order, in pieces, each with its place.
fn sort<'a>(parts: &[Vec<Text<'a>>], threads: usize, cancel: &Cancel) -> Result<Vec<Vec<(u32, &'a str)>>> {
    let all: usize = parts.iter().map(Vec::len).sum();
    let pieces = if threads == 1 || all < 10_000 { 1 } else { 8 * threads };
    // The order by hash is as good as random.
    let step = (all / (32 * pieces)).max(1);
    let mut sample: Vec<&str> = parts.iter().flatten().step_by(step).map(|t| t.2).collect();
    sample.sort_unstable();
    let bounds: Vec<&str> = (1..pieces).map(|i| sample[i * sample.len() / pieces]).collect();
    let divide = |part: &Vec<Text<'a>>| {
        let mut out = vec![vec![]; pieces];
        part.iter().for_each(|(place, _, s)| out[bounds.partition_point(|b| b <= s)].push((*place, *s)));
        out
    };
    let divided = parallel::map(parts.iter(), threads, divide);
    let piece = |p: usize| {
        cancel.check()?;
        // Texts between two bounds begin like both of them, so the next bytes tell most apart.
        let skip = match (p.checked_sub(1).map(|p| bounds[p]), bounds.get(p)) {
            (Some(a), Some(b)) => a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count(),
            _ => 0,
        };
        let key = |s: &str| {
            let (rest, mut key) = (&s.as_bytes()[skip..], [0; 8]);
            let n = rest.len().min(8);
            key[..n].copy_from_slice(&rest[..n]);
            u64::from_be_bytes(key)
        };
        let mut texts: Vec<(u64, &str, u32)> = divided.iter().flat_map(|d| &d[p]).map(|(place, s)| (key(s), *s, *place)).collect();
        texts.sort_unstable();
        Ok(texts.into_iter().map(|(_, s, place)| (place, s)).collect())
    };
    parallel::map(0..pieces, threads, piece).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::{Error, Value};

    /// Texts that differ late, early or not at all, with and without NULLs.
    fn column(rows: usize, distinct: usize, kind: usize, nulls: bool) -> Column {
        let text = |i: usize| {
            let n = i * 7919 % distinct;
            match kind {
                0 => format!("{n}"),
                1 => format!("a long beginning that all have {n:07} and an end"),
                _ if n == 0 => String::new(),
                _ => "\0é".repeat(n % 5) + &n.to_string(),
            }
        };
        let value = |i: usize| if nulls && i % 3 == 0 { Value::Null } else { Value::Utf8(text(i)) };
        Column::from_values(DataType::Utf8, (0..rows).map(value)).unwrap()
    }

    #[test]
    fn codes_are_those_of_a_dictionary() {
        for (rows, distinct) in [(0, 1), (1, 1), (4, 2), (3_000, 700), (200_000, 5), (200_000, 60_000)] {
            for (kind, nulls) in [(0, false), (1, true), (2, false), (2, true)] {
                let plain = column(rows, distinct, kind, nulls);
                let want = plain.dictionary_encode(usize::MAX).unwrap();
                for threads in [1, 3, 8] {
                    // Without the codes of the last round.
                    let plain = Column::own((*plain).clone());
                    let got = plain.code_text(threads, &Cancel::new()).unwrap();
                    let enough = want.dictionary().unwrap().len() <= rows / 2;
                    assert_eq!(got.is_some(), enough, "{rows} rows, {distinct} texts, {threads} threads");
                    let content = |c: &Column| format!("{:?} {:?} {:?}", c.data(), c.validity(), c.stats());
                    if let Some(got) = got {
                        assert!(content(got) == content(&want), "{rows} rows, {distinct} texts, {threads} threads");
                    }
                }
            }
        }
    }

    #[test]
    fn codes_come_after_enough_time_and_go_with_a_change() {
        let mut c = column(MIN_ROWS, 40_000, 0, false);
        assert_eq!(c.wants_codes(1), None);
        c.grouped_for(Duration::from_secs(10));
        let bytes = c.wants_codes(1).unwrap();
        let clone = c.clone();
        let fired = Cancel::new();
        fired.cancel();
        assert_eq!(c.code_text(2, &fired).err(), Some(Error::Cancelled));
        assert!(c.code_text(2, &Cancel::new()).unwrap().is_some());
        // Clones share them.
        assert!(clone.coded().is_some() && clone.wants_codes(1).is_none());
        assert!(c.coded.heap_bytes() > 4 * MIN_ROWS && c.coded.heap_bytes() <= bytes);
        c.append(&column(1, 1, 0, false));
        assert!(c.coded().is_none() && c.wants_codes(1).is_none() && clone.coded().is_some());
        drop(clone);
        // Also if nobody else has the values, so that they change in place.
        c.code_text(2, &Cancel::new()).unwrap().unwrap();
        c.append(&column(1, 1, 0, false));
        assert!(c.coded().is_none() && c.coded.heap_bytes() == 0);
        // Too many different texts are found out once.
        let c = column(MIN_ROWS, MIN_ROWS, 0, false);
        c.grouped_for(Duration::from_secs(10));
        assert!(c.wants_codes(1).is_some() && c.code_text(2, &Cancel::new()).unwrap().is_none());
        assert_eq!(c.wants_codes(1), None);
    }
}
