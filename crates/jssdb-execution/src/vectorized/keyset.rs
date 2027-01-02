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
/// Bits for each row of an index by rank. A hash table takes 128 to 256 of them.
const MAX_RANKED: usize = 256;
/// Batches that go without a set after it has let nearly all rows of one pass.
const PAUSE: u32 = 15;
/// A set with at most this part of all keys is asked before the filters of a query.
const FEW: f64 = 0.125;

pub(super) struct KeySet<'a> {
    min: i64,
    /// With one word of zeros at the end for all keys outside.
    bits: Vec<u64>,
    /// Which part of the integers between the first and the last key it has.
    share: f64,
    /// Number of keys.
    len: usize,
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
        let bits: Vec<u64> = self.bits.into_iter().map(AtomicU64::into_inner).collect();
        let len = k::count(&bits) as usize;
        let share = len as f64 / (64 * (bits.len() - 1)) as f64;
        KeySet { min: self.min, bits, share, len, pause: AtomicU32::new(0), _held: self.held }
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

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::*;
    use std::arch::x86_64::*;
    use std::ops::Range;

    /// `look_up` for the codes of a narrow column, eight rows at a time. `None` if the numbers do not fit.
    pub fn look_up(bits: &[u64], live: &[u64], n: &Narrow, rows: Range<usize>, min: i64) -> Option<Vec<u64>> {
        // The codes of the smallest and the largest key that the set has room for.
        let room = 64 * (bits.len() as i128 - 1);
        let first = i128::from(min) - i128::from(n.base());
        let (lo, hi) = (first.max(0), (first + room - 1).min(i128::from(u32::MAX)));
        if room > 1 << 32 {
            return None;
        }
        if lo > hi {
            return Some(vec![0; live.len()]);
        }
        // Subtracting modulo 2^32 is right for all codes between the two.
        let (lo, hi, first) = (lo as u32, hi as u32, first as u32);
        // SAFETY: the caller has seen that there is AVX2.
        Some(each_width!(n.codes(), d => unsafe { codes(bits, live, &d[rows], lo, hi, first) }))
    }

    /// Codes of one width.
    trait Code: Copy + Into<u32> {
        /// SAFETY: needs AVX2 and eight codes from `p` on.
        unsafe fn load(p: *const Self) -> __m256i;
    }
    impl Code for u8 {
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn load(p: *const u8) -> __m256i {
            // SAFETY: as promised by the caller.
            unsafe { _mm256_cvtepu8_epi32(_mm_loadl_epi64(p.cast())) }
        }
    }
    impl Code for u16 {
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn load(p: *const u16) -> __m256i {
            // SAFETY: as promised by the caller.
            unsafe { _mm256_cvtepu16_epi32(_mm_loadu_si128(p.cast())) }
        }
    }
    impl Code for u32 {
        #[inline]
        #[target_feature(enable = "avx2")]
        unsafe fn load(p: *const u32) -> __m256i {
            // SAFETY: as promised by the caller.
            unsafe { _mm256_loadu_si256(p.cast()) }
        }
    }

    /// Codes from `lo` to `hi`, less `first`, are the numbers of bits that exist.
    #[target_feature(enable = "avx2")]
    fn codes<C: Code>(bits: &[u64], live: &[u64], d: &[C], lo: u32, hi: u32, first: u32) -> Vec<u64> {
        let (all, low_bits) = (|x: u32| _mm256_set1_epi32(x as i32), _mm256_set1_epi32(31));
        let (least, most, shift) = (all(lo), all(hi), all(first));
        let one = |i: usize| {
            let c: u32 = d[i].into();
            if c < lo || c > hi {
                return 0;
            }
            let at = c.wrapping_sub(first) as usize;
            bits[at / 64] >> (at % 64) & 1
        };
        let word = |(w, live): (usize, &u64)| {
            let start = w * 64;
            let mut out = 0;
            if live.count_ones() <= 8 || start + 64 > d.len() {
                let mut left = *live;
                while left != 0 {
                    let j = left.trailing_zeros() as usize;
                    out |= one(start + j) << j;
                    left &= left - 1;
                }
                return out;
            }
            for (j, eight) in d[start..start + 64].as_chunks::<8>().0.iter().enumerate() {
                // SAFETY: there are eight codes, and a code between `least` and `most` belongs to one of the bits, so its
                // 32 bits lie in the array. The others read nothing. There are less than 2^31 pieces of 32 bits.
                let hits = unsafe {
                    let c = C::load(eight.as_ptr());
                    let inside = _mm256_and_si256(
                        _mm256_cmpeq_epi32(_mm256_max_epu32(c, least), c),
                        _mm256_cmpeq_epi32(_mm256_min_epu32(c, most), c),
                    );
                    let at = _mm256_sub_epi32(c, shift);
                    let words = _mm256_mask_i32gather_epi32::<4>(_mm256_setzero_si256(), bits.as_ptr().cast(), _mm256_srli_epi32::<5>(at), inside);
                    // Each bit moves to the front, where the mask is taken from.
                    let front = _mm256_sllv_epi32(words, _mm256_andnot_si256(at, low_bits));
                    _mm256_movemask_ps(_mm256_castsi256_ps(front))
                };
                out |= (hits as u32 as u64) << (j * 8);
            }
            out & live
        };
        live.iter().enumerate().map(word).collect()
    }
}

/// A set that also tells the place of each key among all its keys, which makes it an index: the keys need not be hashed,
/// stored or compared, and keys that are close to each other have places that are close to each other.
pub(super) struct Ranks<'a> {
    pub(super) set: Arc<KeySet<'a>>,
    /// How many keys there are before those of each word.
    before: Vec<u32>,
}

impl<'a> Ranks<'a> {
    fn new(set: KeySet<'a>, memory: &'a Memory) -> Result<(Self, Held<'a>)> {
        let held = memory.hold(4 * set.bits.len())?;
        let mut sum = 0;
        let count = |word: &u64| {
            let before = sum;
            sum += word.count_ones();
            before
        };
        let before = set.bits.iter().map(count).collect();
        Ok((Ranks { set: Arc::new(set), before }, held))
    }

    /// The place of a key, if it is in the set.
    #[inline]
    pub(super) fn place(&self, key: i64) -> Option<usize> {
        let at = (key as u64).wrapping_sub(self.set.min as u64);
        let (w, bit) = ((at / 64) as usize, 1u64 << (at % 64));
        let word = *self.set.bits.get(w)?;
        if word & bit == 0 {
            return None;
        }
        Some((self.before[w] + (word & (bit - 1)).count_ones()) as usize)
    }

    pub(super) fn len(&self) -> usize {
        self.set.len
    }
}

impl KeySet<'_> {
    /// The live rows whose key is in the set. NULL never is.
    fn find(&self, keys: &Vector, sel: &[u64], len: usize, simd: SimdLevel) -> Vec<u64> {
        let live = active(sel, &keys.valid);
        let from = |base: i64| (base as u64).wrapping_sub(self.min as u64);
        match &keys.data {
            Data::I64(d) => look_up(&self.bits, &live, len, |i| from(d[i])),
            // Without making them 8 bytes long first.
            Data::NarrowI64(n, start) => {
                let (base, rows) = (from(n.base()), *start..*start + len);
                #[cfg(target_arch = "x86_64")]
                if simd == SimdLevel::Avx2
                    && let Some(found) = avx2::look_up(&self.bits, &live, n, rows.clone(), self.min)
                {
                    return found;
                }
                let _ = simd;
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
    pub(super) fn keep(&self, b: &mut Batch, column: usize, found: bool, simd: SimdLevel) -> bool {
        let hits = self.find(&b.cols[column], &b.sel, b.len, simd);
        b.sel = if found { hits } else { zip(&b.sel, &hits, |live, hit| live & !hit) }.into();
        b.sel.iter().any(|w| *w != 0)
    }

    /// `keep`, as long as that is worth the time. Some rows without a partner may stay.
    pub(super) fn thin(&self, b: &mut Batch, column: usize, simd: SimdLevel) -> bool {
        let pause = self.pause.load(Ordering::Relaxed);
        if pause > 0 {
            self.pause.store(pause - 1, Ordering::Relaxed);
            return true;
        }
        let before = k::count(&b.sel);
        let any = self.keep(b, column, true, simd);
        if k::count(&b.sel) * 8 > before * 7 {
            self.pause.store(PAUSE, Ordering::Relaxed);
        }
        any
    }
}

impl<'a> Pipeline<'a> {
    /// Add a join. Its sets sort out rows as early as the columns of the keys are there, before other joins copy them.
    pub(super) fn probe(&mut self, table: Arc<JoinTable<'a>>) {
        for (set, column) in table.sets() {
            let (at, column) = self.earliest(set, *column);
            self.ops.insert(at, Op::Sift(set.clone(), column));
        }
        self.ops.push(Op::Probe(table));
    }

    /// The first place among the operators where rows may be dropped because of a column behind all of them, and the
    /// number of this column there. Nothing may fail in between, since that would no longer happen for these rows.
    fn earliest(&self, set: &KeySet, mut column: usize) -> (usize, usize) {
        let mut best = (self.ops.len(), column);
        for (at, op) in self.ops.iter().enumerate().rev() {
            let ahead = match op {
                Op::Project(exprs) => match exprs[column] {
                    Some(Expr::Column(c)) if exprs.iter().flatten().all(|e| infallible(e)) => {
                        column = *c;
                        true
                    }
                    _ => break,
                },
                Op::Filter(e) if infallible(e) => set.share <= FEW,
                Op::Probe(t) if t.is_plain() && column < t.probe_width() => true,
                Op::Among(other, ..) | Op::Sift(other, _) => set.share < other.share,
                _ => break,
            };
            if ahead {
                best = (at, column);
            }
        }
        best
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
        self.fill(keys, rows, (min, range as usize)).map(Some)
    }

    fn fill(&self, keys: &Vector<'a>, rows: usize, (min, range): (i64, usize)) -> Result<KeySet<'a>> {
        let set = Filling::new(min, range, self.workers(rows) == 1, self.memory)?;
        self.by_rows(rows, |rows| join::each_int(keys, rows, |_, key| set.insert(key)))?;
        Ok(set.finish())
    }

    /// The same as an index, if it does not take much more memory than a hash table.
    pub(super) fn ranks(&self, keys: &Vector<'a>, rows: usize, (min, range): (i64, i128)) -> Result<Option<(Ranks<'a>, Held<'a>)>> {
        if range > (MAX_RANKED * rows) as i128 || !self.memory.has_plenty(range as usize / 5) {
            return Ok(None);
        }
        Ranks::new(self.fill(keys, rows, (min, range as usize))?, self.memory).map(Some)
    }
}
