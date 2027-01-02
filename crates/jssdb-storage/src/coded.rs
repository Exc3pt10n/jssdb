//! A second form of plain text columns in memory: codes into a dictionary, for queries that group by them often.
//!
//! `Table::encode_text` replaces text by codes when a table is loaded, but only text with few different values. For
//! more, building the dictionary takes longer than some queries, every new value would mean numbering all rows
//! again, and a file would have to be read with its whole dictionary. So such codes are kept next to the plain text and
//! never written. They are made once queries have spent as much time as that takes, and are gone with the
//! next change of the column or when its memory is given back.

use crate::stored::Values;
use crate::{Column, ColumnData, Database, Dictionary, ZONE_ROWS, get_bit, parallel};
use jssdb_types::{Cancel, DataType, Error, Result};
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, TryLockError};
use std::time::Duration;

/// Belongs to the values of one column.
#[derive(Default)]
pub(crate) struct Cell {
    /// Nanoseconds that queries spent which codes could have helped.
    spent: AtomicU64,
    /// The longest time of one of these queries.
    longest: AtomicU64,
    /// How often making codes was given up: each time, queries must have spent twice as much before the next try.
    given_up: AtomicU32,
    /// `None` if there are too many different texts.
    coded: OnceLock<Option<Column>>,
    building: Mutex<()>,
    pub(crate) zones: crate::textzones::TextZones,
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
        self.coded().map_or(0, Column::heap_bytes) + self.zones.heap_bytes()
    }
}

/// What making the codes of a column takes, by an estimate.
#[derive(Clone, Copy, Debug)]
pub struct Making {
    /// Memory for the codes that stays, at most.
    pub bytes: usize,
    pub time: Duration,
    /// The longest time that a query took which grouped by the column.
    pub query: Duration,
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
            let time = time.as_nanos().try_into().unwrap_or(u64::MAX);
            self.coded.spent.fetch_add(time, Relaxed);
            self.coded.longest.fetch_max(time, Relaxed);
        }
    }

    /// If queries have spent the time that it takes to make codes on `threads` threads, what that is.
    pub fn wants_codes(&self, threads: usize) -> Option<Making> {
        if !self.codable() {
            return None;
        }
        let ColumnData::Utf8 { bytes, .. } = self.data() else { return None };
        let cost = ((self.len() * NS_PER_ROW + bytes.len() * NS_PER_BYTE) / threads.max(1)) as u64;
        let needed = cost.saturating_mul(1 << self.coded.given_up.load(Relaxed).min(20));
        let query = Duration::from_nanos(self.coded.longest.load(Relaxed));
        let making = || Making { bytes: most_bytes(self), time: Duration::from_nanos(cost), query };
        (self.coded.spent.load(Relaxed) >= needed).then(making)
    }

    /// Make the codes, unless they are there, another thread is making them, or there are fewer than two rows for each
    /// different text. An error if `cancel` fires or more than `memory` bytes would be needed on the way. Then queries
    /// have to spend time anew before `wants_codes` asks for another try.
    pub fn code_text(&self, threads: usize, memory: usize, cancel: &Cancel) -> Result<Option<&Column>> {
        if self.data_type() != DataType::Utf8 || !matches!(self.data(), ColumnData::Utf8 { .. }) {
            return Ok(None);
        }
        let _building = match self.coded.building.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(self.coded()),
        };
        if self.coded.coded.get().is_none() {
            let made = encode(self, threads, &Work { most: memory, used: AtomicUsize::new(0) }, cancel).inspect_err(|_| {
                self.coded.spent.store(0, Relaxed);
                self.coded.given_up.fetch_add(1, Relaxed);
            })?;
            let _ = self.coded.coded.set(made.map(|data| self.with(data)));
        }
        Ok(self.coded())
    }
}

impl Database {
    /// This database with codes in the place of the text of some columns, given by table and position, where they were
    /// made. `None` if there are none.
    pub fn with_codes(&self, columns: &[(&str, usize)]) -> Option<Database> {
        let coded = columns.iter().filter_map(|(t, i)| Some((*t, *i, self.table(t)?.columns.get(*i)?.coded()?)));
        let coded: Vec<(&str, usize, &Column)> = coded.collect();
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

/// The memory that is needed on the way to codes, counted before it is allocated.
struct Work {
    most: usize,
    used: AtomicUsize,
}

impl Work {
    fn add(&self, bytes: usize) -> Result<()> {
        if self.used.fetch_add(bytes, Relaxed).saturating_add(bytes) > self.most {
            return Err(Error::ResourceLimit(format!("codes for a column of text need more than {} bytes on the way", self.most)));
        }
        Ok(())
    }

    fn sub(&self, bytes: usize) {
        self.used.fetch_sub(bytes, Relaxed);
    }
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
    /// At most needed for `n` texts, also while the arrays grow.
    fn bytes(n: usize) -> usize {
        (n * 3 / 2 + 1).next_power_of_two().max(1024) * 8 + Self::text_bytes(n) * 3 / 2
    }

    /// What is left of that once all have their number.
    fn text_bytes(n: usize) -> usize {
        n.next_power_of_two().max(4) * size_of::<(u64, &str)>()
    }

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

/// A different text of one thread, after its place among those of all threads.
type Text<'a> = (u32, &'a str);

fn encode(v: &Values, threads: usize, work: &Work, cancel: &Cancel) -> Result<Option<ColumnData>> {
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
        work.add(4 * rows.len())?;
        let (mut numbers, mut codes, mut held) = (Numbers::default(), Vec::with_capacity(rows.len()), 0);
        for r in rows.clone() {
            if codes.len() % ZONE_ROWS == 0 {
                cancel.check()?;
                if numbers.texts.len() > most {
                    return Ok(None);
                }
                // As if all texts of the next rows were new ones.
                let need = Numbers::bytes(numbers.texts.len() + ZONE_ROWS.min(rows.end - r));
                work.add(need.saturating_sub(held))?;
                held = held.max(need);
            }
            codes.push(if live(r) {
                let s = &bytes[offsets[r]..offsets[r + 1]];
                numbers.number(hash(s.as_bytes()), s)
            } else {
                0
            });
        }
        work.sub(held.saturating_sub(Numbers::text_bytes(numbers.texts.len())));
        Ok(Some((codes, numbers.texts)))
    };
    let done = parallel::map(ranges.into_iter(), threads, count).into_iter().collect::<Result<Option<Vec<_>>>>()?;
    let Some(done) = done else { return Ok(None) };
    let mut first = vec![0];
    done.iter().for_each(|(_, texts)| first.push(first[first.len() - 1] + texts.len()));
    let all = first[done.len()];
    // Two numbers for each text, and the texts of the parts, with room to grow.
    work.add(all * (2 * size_of::<u32>() + 2 * size_of::<Text>()))?;
    // The text that stands for each one: the first equal one of all threads.
    let same: Vec<AtomicU32> = (0..all).map(|_| AtomicU32::new(0)).collect();
    let part = |p: usize| -> Result<Vec<Text>> {
        cancel.check()?;
        // The hashes divide the texts evenly.
        let held = Numbers::bytes(2 * all / PARTS);
        work.add(held)?;
        let (mut numbers, mut places) = (Numbers::default(), Vec::<Text>::new());
        for ((_, texts), first) in done.iter().zip(&first) {
            for (i, (h, s)) in texts.iter().enumerate().filter(|(_, (h, _))| *h as usize % PARTS == p) {
                let (n, place) = (numbers.number(*h, s) as usize, (first + i) as u32);
                if n == places.len() {
                    places.push((place, s));
                }
                same[place as usize].store(places[n].0, Relaxed);
            }
        }
        work.sub(held);
        Ok(places)
    };
    let parts = parallel::map(0..PARTS, threads, part).into_iter().collect::<Result<Vec<_>>>()?;
    let distinct = parts.iter().map(Vec::len).sum::<usize>();
    // Their texts are not needed any more, only the parts.
    work.sub(done.iter().map(|(_, texts)| Numbers::text_bytes(texts.len())).sum());
    let mut done: Vec<Vec<u32>> = done.into_iter().map(|(codes, _)| codes).collect();
    // Without any text there is one entry nevertheless.
    if distinct.max(1) > most {
        return Ok(None);
    }
    // Divided with room to grow, being sorted, and sorted.
    work.add(distinct * (3 * size_of::<Text>() + size_of::<(u64, &str, u32)>()))?;
    let sorted = sort(parts, threads, cancel)?;
    work.sub(all * 2 * size_of::<Text>() + distinct * (2 * size_of::<Text>() + size_of::<(u64, &str, u32)>()));
    // The code of each text that stands for others.
    let code: Vec<AtomicU32> = (0..all).map(|_| AtomicU32::new(0)).collect();
    let starts = sorted.iter().scan(0, |at, b| Some(std::mem::replace(at, *at + b.len())));
    let write = |(b, start): (&Vec<Text>, usize)| {
        b.iter().enumerate().for_each(|(i, (place, _))| code[*place as usize].store((start + i) as u32, Relaxed));
    };
    parallel::map(sorted.iter().zip(starts), threads, write);
    // The dictionary and the codes at the end, and a new number for each text.
    work.add(4 * v.len + 2 * sorted.iter().flatten().map(|(_, s)| s.len() + size_of::<usize>()).sum::<usize>() + 4 * all)?;
    let dictionary = Dictionary::from_sorted(sorted.iter().flatten().map(|(_, s)| *s));
    cancel.check()?;
    let recode = |(codes, first): (&mut Vec<u32>, &[usize])| {
        let new = |i: usize| code[same[first[0] + i].load(Relaxed) as usize].load(Relaxed);
        let new: Vec<u32> = (0..first[1] - first[0]).map(new).collect();
        // Without any text there are only NULLs, whose code is 0.
        if !new.is_empty() {
            codes.iter_mut().for_each(|c| *c = new[*c as usize]);
        }
    };
    parallel::map(done.iter_mut().zip(first.windows(2)), threads, recode);
    let mut codes = Vec::with_capacity(v.len);
    done.iter().for_each(|c| codes.extend_from_slice(c));
    if v.validity.is_some() {
        (0..v.len).filter(|r| !live(*r)).for_each(|r| codes[r] = 0);
    }
    Ok(Some(ColumnData::Dictionary { codes: codes.into(), dictionary }))
}

/// All texts in ascending order, in pieces, each with its place.
fn sort<'a>(parts: Vec<Vec<Text<'a>>>, threads: usize, cancel: &Cancel) -> Result<Vec<Vec<Text<'a>>>> {
    let all: usize = parts.iter().map(Vec::len).sum();
    let pieces = if threads == 1 || all < 10_000 { 1 } else { 8 * threads };
    // The order by hash is as good as random.
    let step = (all / (32 * pieces)).max(1);
    let mut sample: Vec<&str> = parts.iter().flatten().step_by(step).map(|t| t.1).collect();
    sample.sort_unstable();
    let bounds: Vec<&str> = (1..pieces).map(|i| sample[i * sample.len() / pieces]).collect();
    let divide = |part: Vec<Text<'a>>| {
        let mut out = vec![vec![]; pieces];
        part.into_iter().for_each(|(place, s)| out[bounds.partition_point(|b| *b <= s)].push((place, s)));
        out
    };
    let divided = parallel::map(parts.into_iter(), threads, divide);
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
                    let got = plain.code_text(threads, usize::MAX, &Cancel::new()).unwrap();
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
        assert_eq!(c.wants_codes(1).map(|m| m.bytes), None);
        c.grouped_for(Duration::from_secs(10));
        let bytes = c.wants_codes(1).unwrap().bytes;
        let clone = c.clone();
        let fired = Cancel::new();
        fired.cancel();
        assert_eq!(c.code_text(2, usize::MAX, &fired).err(), Some(Error::Cancelled));
        // The time counts anew, and twice as much is needed, also if there was too little memory.
        assert!(c.wants_codes(1).is_none());
        let once = Duration::from_nanos((MIN_ROWS * NS_PER_ROW) as u64 * 3 / 2);
        c.grouped_for(once);
        assert!(c.wants_codes(1).is_none());
        c.grouped_for(once);
        assert_eq!(c.wants_codes(1).map(|m| m.query), Some(Duration::from_secs(10)));
        assert!(matches!(c.code_text(2, MIN_ROWS * 20, &Cancel::new()), Err(Error::ResourceLimit(_))));
        assert!(c.wants_codes(1).is_none());
        assert!(c.code_text(2, usize::MAX, &Cancel::new()).unwrap().is_some());
        // Clones share them.
        assert!(clone.coded().is_some() && clone.wants_codes(1).is_none());
        assert!(c.coded.heap_bytes() > 4 * MIN_ROWS && c.coded.heap_bytes() <= bytes);
        c.append(&column(1, 1, 0, false));
        assert!(c.coded().is_none() && c.wants_codes(1).is_none() && clone.coded().is_some());
        drop(clone);
        // Also if nobody else has the values, so that they change in place.
        c.code_text(2, usize::MAX, &Cancel::new()).unwrap().unwrap();
        c.append(&column(1, 1, 0, false));
        assert!(c.coded().is_none() && c.coded.heap_bytes() == 0);
        // Too many different texts are found out once.
        let c = column(MIN_ROWS, MIN_ROWS, 0, false);
        c.grouped_for(Duration::from_secs(10));
        assert!(c.wants_codes(1).is_some() && c.code_text(2, usize::MAX, &Cancel::new()).unwrap().is_none());
        assert_eq!(c.wants_codes(1).map(|m| m.bytes), None);
    }
}
