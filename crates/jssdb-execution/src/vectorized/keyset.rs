//! Sets of integer keys, one bit for each integer between the smallest and the largest.
//!
//! They answer whether a build side has a key at all, which is all that semi and anti joins
//! without a further condition ask for. Before other joins they sort out rows that would find
//! no partner: a bit takes much less of the caches than an index, and no hash is needed.

use super::*;
use std::sync::atomic::{AtomicU32, AtomicU64};

/// Bits for each row that is looked up or put in, at most. A set with more gaps costs more than it saves.
const MAX_GAPS: usize = 16;
/// An array of this size is in the closest caches, where a set gains nothing over it.
pub(super) const CACHED: usize = 1 << 17;
/// Batches that go without a set after it has let nearly all rows of one pass.
const PAUSE: u32 = 15;

pub(super) struct KeySet<'a> {
    min: i64,
    /// With one word of zeros at the end for all keys outside.
    bits: Vec<u64>,
    /// How many batches not to ask it. Workers may overwrite each other's number, which only decides about time.
    pause: AtomicU32,
    _held: Held<'a>,
}

/// A set that workers fill together.
struct Filling<'a> {
    min: i64,
    bits: Vec<AtomicU64>,
    alone: bool,
    held: Held<'a>,
}

impl<'a> Filling<'a> {
    fn new(min: i64, range: usize, alone: bool, memory: &'a Memory) -> Result<Self> {
        let words = range.div_ceil(64) + 1;
        let held = memory.hold(8 * words)?;
        // Zeroed memory is first touched, and so paid for, by the workers.
        let bits = vec![0; words].into_iter().map(AtomicU64::new).collect();
        Ok(Filling { min, bits, alone, held })
    }

    fn insert(&self, key: i64) {
        let (word, bit) = self.place(key);
        self.insert_all(word, bit);
    }

    /// The word and the bit of a key.
    #[inline]
    fn place(&self, key: i64) -> (usize, u64) {
        let at = (key as u64).wrapping_sub(self.min as u64) as usize;
        (at / 64, 1 << (at % 64))
    }

    #[inline]
    fn insert_all(&self, word: usize, bit: u64) {
        let word = &self.bits[word];
        let old = word.load(Ordering::Relaxed);
        if old & bit == bit {
            return;
        }
        // Without other threads there is no need for the locked instruction.
        if self.alone {
            word.store(old | bit, Ordering::Relaxed);
        } else {
            word.fetch_or(bit, Ordering::Relaxed);
        }
    }

    fn finish(self) -> KeySet<'a> {
        let bits = self.bits.into_iter().map(AtomicU64::into_inner).collect();
        KeySet { min: self.min, bits, pause: AtomicU32::new(0), _held: self.held }
    }
}

/// Puts the keys of batches into a set.
struct Filler<'f, 'a> {
    set: &'f Filling<'a>,
    column: usize,
    simd: SimdLevel,
}

impl<'a> Partial<'a> for Filler<'_, 'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let keys = b.cols[self.column].settle(b.len, Some(&b.sel), self.simd);
        let live = active(&b.sel, &keys.valid);
        match &keys.data {
            Data::I64(d) => {
                // Keys that rise with the rows share a word with the key before.
                let (mut word, mut bits) = (0, 0);
                k::for_each_set(&live, |i| {
                    let (at, bit) = self.set.place(d[i]);
                    if at != word {
                        self.set.insert_all(word, bits);
                        (word, bits) = (at, 0);
                    }
                    bits |= bit;
                });
                self.set.insert_all(word, bits);
            }
            Data::ConstI64(c) => if live.iter().any(|w| *w != 0) { self.set.insert(*c) },
            _ => unreachable!("integer key"),
        }
        Ok(())
    }
}

/// The live rows whose bit is set. `place` is the distance of a row's key from the smallest one.
#[inline(always)]
fn look_up(bits: &[u64], live: &[u64], len: usize, place: impl Fn(usize) -> u64) -> Vec<u64> {
    let outside = bits.len() - 1;
    let hit = |i: usize| {
        let at = place(i);
        bits[((at / 64) as usize).min(outside)] >> (at % 64) & 1
    };
    let word = |(w, live): (usize, &u64)| {
        let start = w * 64;
        let mut out = 0;
        if live.count_ones() > 24 && start + 64 <= len {
            // All of them, which needs no search for the next one.
            (0..64).for_each(|j| out |= hit(start + j) << j);
            return out & live;
        }
        let mut left = *live;
        while left != 0 {
            let j = left.trailing_zeros() as usize;
            out |= hit(start + j) << j;
            left &= left - 1;
        }
        out
    };
    live.iter().enumerate().map(word).collect()
}

impl KeySet<'_> {
    /// The live rows whose key is in the set. NULL never is.
    fn find(&self, keys: &Vector, sel: &[u64], len: usize) -> Vec<u64> {
        let live = active(sel, &keys.valid);
        let from = |base: i64| (base as u64).wrapping_sub(self.min as u64);
        match &keys.data {
            Data::I64(d) => look_up(&self.bits, &live, len, |i| from(d[i])),
            // Without making them 8 bytes long first.
            Data::NarrowI64(n, start) => {
                let (base, rows) = (from(n.base()), *start..*start + len);
                each_width!(n.codes(), d => {
                    let d = &d[rows];
                    look_up(&self.bits, &live, len, |i| base.wrapping_add(u64::from(d[i])))
                })
            }
            Data::ConstI64(c) => look_up(&self.bits, &live, len, |_| from(*c)),
            _ => unreachable!("integer key"),
        }
    }

    /// Keep the live rows of a batch whose key is in the set, or those whose key is not. Says whether there are any.
    pub(super) fn keep(&self, b: &mut Batch, column: usize, found: bool) -> bool {
        let hits = self.find(&b.cols[column], &b.sel, b.len);
        b.sel = if found { hits } else { zip(&b.sel, &hits, |live, hit| live & !hit) }.into();
        b.sel.iter().any(|w| *w != 0)
    }

    /// `keep`, as long as that is worth the time. Some rows without a partner may stay.
    pub(super) fn thin(&self, b: &mut Batch, column: usize) -> bool {
        let pause = self.pause.load(Ordering::Relaxed);
        if pause > 0 {
            self.pause.store(pause - 1, Ordering::Relaxed);
            return true;
        }
        let before = k::count(&b.sel);
        let any = self.keep(b, column, true);
        if k::count(&b.sel) * 8 > before * 7 {
            self.pause.store(PAUSE, Ordering::Relaxed);
        }
        any
    }
}

impl<'a> Exec<'a> {
    /// The keys of the build side of a semi or anti join on column `c` of `side`, if a set pays. Then neither side
    /// needs an index.
    pub(super) fn keys_of(&self, side: &'a Node, c: usize, input: &[Pipeline<'a>], probe_rows: usize) -> Result<Option<KeySet<'a>>> {
        if self.types(side)?[c] != DataType::Int64 {
            return Ok(None);
        }
        let Some((min, max)) = self.int_bounds(side, c) else { return Ok(None) };
        let (range, rows) = (join::range((min, max)), self.input_rows(input));
        if range > (MAX_GAPS * (rows + probe_rows)) as i128 || !self.memory.has_plenty(range as usize / 8) {
            return Ok(None);
        }
        let set = Filling::new(min, range as usize, self.opts.threads == 1, self.memory)?;
        self.fold(input, || Filler { set: &set, column: c, simd: self.opts.simd })?;
        Ok(Some(set.finish()))
    }

    /// The keys between `min` and `min + range` of `rows` build rows, if sorting out others before looking into an
    /// index of `bytes` can pay. It may only take a small part of the free memory, since the join works without it.
    pub(super) fn keys_for(&self, keys: &Vector<'a>, rows: usize, (min, range): (i64, i128), bytes: usize, probe_rows: usize) -> Result<Option<KeySet<'a>>> {
        let few_gaps = range <= (MAX_GAPS * probe_rows) as i128 && range / 64 <= bytes.max(CACHED) as i128;
        // With rows for nearly every key, nearly every key is found.
        let gaps = range - rows as i128 > range / 8;
        if probe_rows < 4 * rows || !few_gaps || !gaps || !self.memory.has_plenty(range as usize / 2) {
            return Ok(None);
        }
        let set = Filling::new(min, range as usize, self.workers(rows) == 1, self.memory)?;
        self.by_rows(rows, |rows| join::each_int(keys, rows, |_, key| set.insert(key)))?;
        Ok(Some(set.finish()))
    }
}
