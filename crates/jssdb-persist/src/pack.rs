//! Compressed runs of values, each in the smallest of a few forms. A piece of a column consists of these.
//!
//! Every form begins with a byte that names it. The number of values is known from elsewhere. Nothing
//! read here is trusted, but a wrong value that breaks no rule is only found by the checksum around it.
//!
//! ```text
//! integers  0: 8 bytes each
//!           1: base, bits: distances from the base in so many bits
//!           2: first, base, bits: distances of the differences between neighbours from the base
//!           3: count, integers (values), integers (lengths): runs of equal values
//! floats    0: integers: the bits
//!           1 + p: integers: the value times 10^p
//! texts     0: integers (lengths), bytes
//!           1: integers (lengths), size, LZ4 block
//!           2: count, texts, integers: distinct texts, and which of them it is
//!           3: length, prefix, digits, integers: all are the prefix and a number with so many digits
//! ```

use crate::Result;
use crate::format::{Bytes, corrupt};
use jssdb_storage::Decimals;
use std::collections::HashMap;

const PLAIN: u8 = 0;
pub(crate) const PACKED: u8 = 1;
pub(crate) const STEPS: u8 = 2;
pub(crate) const RUNS: u8 = 3;

const LZ4: u8 = 1;
const DISTINCT: u8 = 2;
const NUMBERED: u8 = 3;

/// Values per block, so that a block takes as many words as a value has bits.
const BLOCK: usize = 64;
/// More digits may not fit an i64.
const MAX_DIGITS: usize = 18;
/// Texts that are larger than this are not searched for repeated ones.
const MAX_REPEATED: usize = 1 << 10;
/// Bytes of text below which LZ4 is not tried.
const MIN_LZ4: usize = 256;

fn bits_for(range: u64) -> u32 {
    64 - range.leading_zeros()
}

/// Bytes that `n` values take.
fn packed_size(n: usize, bits: u32) -> usize {
    n / BLOCK * 8 * bits as usize + (n % BLOCK * bits as usize).div_ceil(8)
}

fn pack(out: &mut Vec<u8>, n: usize, bits: u32, value: impl Fn(usize) -> u64) {
    let end = out.len() + packed_size(n, bits);
    if bits == 0 {
        return;
    }
    let (mut word, mut used) = (0u64, 0);
    for i in 0..n {
        let v = value(i);
        word |= v << used;
        used += bits;
        if used >= 64 {
            out.extend(word.to_le_bytes());
            used -= 64;
            word = if used == 0 { 0 } else { v >> (bits - used) };
        }
    }
    out.extend(word.to_le_bytes());
    out.truncate(end);
}

/// One block. The shifts are constants, so the compiler unrolls it.
#[inline(always)]
fn unpack_block<const BITS: usize>(words: &[u8], out: &mut [u64; BLOCK]) {
    let word = |i: usize| u64::from_le_bytes(words[8 * i..8 * i + 8].try_into().expect("8 bytes"));
    let mask = !0u64 >> (64 - BITS);
    for (i, o) in out.iter_mut().enumerate() {
        let (at, shift) = (i * BITS / 64, i * BITS % 64);
        let low = word(at) >> shift;
        let v = if shift + BITS > 64 { low | word(at + 1) << (64 - shift) } else { low };
        *o = v & mask;
    }
}

fn unpack_blocks<const BITS: usize>(bytes: &[u8], n: usize, take: &mut impl FnMut(&[u64])) {
    let mut block = [0u64; BLOCK];
    let (whole, rest) = bytes.split_at(n / BLOCK * 8 * BITS);
    for words in whole.chunks_exact(8 * BITS) {
        unpack_block::<BITS>(words, &mut block);
        take(&block);
    }
    if !n.is_multiple_of(BLOCK) {
        let mut padded = [0u8; 8 * BLOCK];
        padded[..rest.len()].copy_from_slice(rest);
        unpack_block::<BITS>(&padded[..8 * BITS], &mut block);
        take(&block[..n % BLOCK]);
    }
}

/// Values that are unpacked at once. A multiple of 8, so that each time begins with a whole byte.
const SOME: usize = 512;

/// Pass on `n` values of 1 to 32 bits, some at a time.
#[inline]
pub(crate) fn some_unpacked(b: &mut Bytes, n: usize, bits: u32, mut take: impl FnMut(&[u32])) -> Result<()> {
    let (bytes, mut some) = (b.take(packed_size(n, bits) as u64)?, [0; SOME]);
    for at in (0..n).step_by(SOME) {
        let some = &mut some[..SOME.min(n - at)];
        jssdb_unpack::unpack(&bytes[at / 8 * bits as usize..], bits, some);
        take(some);
    }
    Ok(())
}

/// Pass on `n` values, some at a time.
fn unpack(b: &mut Bytes, n: usize, bits: u8, mut take: impl FnMut(&[u64])) -> Result<()> {
    if bits > 63 {
        return corrupt("too many bits");
    }
    if (1..=jssdb_unpack::MAX_BITS).contains(&u32::from(bits)) {
        return some_unpacked(b, n, bits.into(), |v| {
            let mut wide = [0; SOME];
            wide.iter_mut().zip(v).for_each(|(w, x)| *w = u64::from(*x));
            take(&wide[..v.len()]);
        });
    }
    let bytes = b.take(packed_size(n, bits.into()) as u64)?;
    macro_rules! each {
        ($($k:literal)*) => {
            match bits {
                $($k => unpack_blocks::<$k>(bytes, n, &mut take),)*
                _ => (0..n).step_by(BLOCK).for_each(|at| take(&[0; BLOCK][..BLOCK.min(n - at)])),
            }
        };
    }
    each!(33 34 35 36 37 38 39 40 41 42 43 44 45 46 47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63);
    Ok(())
}

pub(crate) fn put_integers(out: &mut Vec<u8>, v: &[i64]) {
    put(out, v, true);
}

fn put(out: &mut Vec<u8>, v: &[i64], runs: bool) {
    let (Some(lo), Some(hi)) = (v.iter().min(), v.iter().max()) else { return out.push(PLAIN) };
    let bits = bits_for(hi.wrapping_sub(*lo) as u64);
    let plain = 8 * v.len();
    let packed = if bits < 64 { 9 + packed_size(v.len(), bits) } else { plain };

    // Differences only mean anything if they stay in range.
    let step = |w: &[i64]| w[1].checked_sub(w[0]);
    let (mut least, mut most, mut count, mut exact) = (i64::MAX, i64::MIN, 1, true);
    for w in v.windows(2) {
        count += usize::from(w[0] != w[1]);
        match step(w) {
            Some(d) => (least, most) = (least.min(d), most.max(d)),
            None => exact = false,
        }
    }
    let step_bits = if exact && v.len() > 1 { bits_for(most.wrapping_sub(least) as u64) } else { 64 };
    let steps = if step_bits < 64 { 17 + packed_size(v.len() - 1, step_bits) } else { plain };

    if runs && count < v.len() / 4 {
        let (mut values, mut lengths) = (Vec::with_capacity(count), Vec::with_capacity(count));
        for run in v.chunk_by(|a, b| a == b) {
            values.push(run[0]);
            lengths.push(run.len() as i64);
        }
        let mut b = vec![RUNS];
        b.extend((count as u32).to_le_bytes());
        put(&mut b, &values, false);
        put(&mut b, &lengths, false);
        if b.len() < packed.min(steps).min(plain) {
            return out.extend(b);
        }
    }
    // Adding up takes longer than adding a base, so it must save something.
    if steps < packed.min(plain) / 8 * 7 {
        out.push(STEPS);
        out.extend(v[0].to_le_bytes());
        out.extend(least.to_le_bytes());
        out.push(step_bits as u8);
        pack(out, v.len() - 1, step_bits, |i| v[i + 1].wrapping_sub(v[i]).wrapping_sub(least) as u64);
    } else if packed < plain {
        out.push(PACKED);
        out.extend(lo.to_le_bytes());
        out.push(bits as u8);
        pack(out, v.len(), bits, |i| v[i].wrapping_sub(*lo) as u64);
    } else {
        out.push(PLAIN);
        v.iter().for_each(|x| out.extend(x.to_le_bytes()));
    }
}

// Functions rather than closures, as `integers` calls itself with them.
fn same(v: i64) -> i64 {
    v
}
fn length(v: i64) -> usize {
    usize::try_from(v as u64).unwrap_or(usize::MAX)
}

/// Add `n` integers to `out`, as what `f` makes of them.
pub(crate) fn integers<T: Copy>(b: &mut Bytes, n: usize, out: &mut Vec<T>, f: impl Fn(i64) -> T + Copy) -> Result<()> {
    out.reserve(n);
    match b.u8()? {
        PLAIN => {
            let bytes = b.take(8 * n as u64)?;
            out.extend(bytes.as_chunks().0.iter().map(|x| f(i64::from_le_bytes(*x))));
        }
        PACKED => {
            let (base, bits) = (b.u64()? as i64, b.u8()?);
            unpack(b, n, bits, |v| out.extend(v.iter().map(|d| f(base.wrapping_add(*d as i64)))))?;
        }
        STEPS if n > 0 => {
            let (mut last, base, bits) = (b.u64()? as i64, b.u64()? as i64, b.u8()?);
            out.push(f(last));
            unpack(b, n - 1, bits, |v| {
                out.extend(v.iter().map(|d| {
                    last = last.wrapping_add(base).wrapping_add(*d as i64);
                    f(last)
                }));
            })?;
        }
        RUNS => {
            let (values, lengths) = runs(b, n)?;
            values.into_iter().zip(lengths).for_each(|(v, len)| out.extend(std::iter::repeat_n(f(v), len)));
        }
        _ => return corrupt("unknown form of integers"),
    }
    Ok(())
}

/// Add `n` codes of a dictionary to `out`. What is no u32 is no code of any dictionary.
pub(crate) fn codes(b: &mut Bytes, n: usize, out: &mut Vec<u32>) -> Result<()> {
    // Nearly always they are packed in a few bits, which need not become wider first.
    if let Some((&[PACKED, a, c, d, e, f, g, h, i, bits], rest)) = b.0.split_first_chunk::<10>()
        && let Ok(base) = u32::try_from(u64::from_le_bytes([a, c, d, e, f, g, h, i]))
        && (1..31).contains(&bits)
        && base < 1 << 31
    {
        b.0 = rest;
        out.reserve(n);
        return some_unpacked(b, n, bits.into(), |v| out.extend(v.iter().map(|x| base + x)));
    }
    integers(b, n, out, |x| u32::try_from(x).unwrap_or(u32::MAX))
}

/// Values and how often each is there, together `n` times.
pub(crate) fn runs(b: &mut Bytes, n: usize) -> Result<(Vec<i64>, Vec<usize>)> {
    let count = b.u32()? as usize;
    // Runs are not empty, and do not consist of runs.
    if count > n || b.0.first() == Some(&RUNS) {
        return corrupt("invalid runs");
    }
    let (mut values, mut lengths) = (Vec::with_capacity(count), Vec::with_capacity(count));
    integers(b, count, &mut values, same)?;
    if b.0.first() == Some(&RUNS) {
        return corrupt("invalid runs");
    }
    integers(b, count, &mut lengths, length)?;
    match lengths.iter().try_fold(n, |left, len| left.checked_sub(*len)) {
        Some(0) => Ok((values, lengths)),
        Some(_) => corrupt("runs are too short"),
        None => corrupt("runs are too long"),
    }
}

pub(crate) fn put_floats(out: &mut Vec<u8>, v: &[f64]) {
    let mut bits = vec![0];
    put_integers(&mut bits, &v.iter().map(|x| x.to_bits() as i64).collect::<Vec<_>>());
    if let Some((places, whole)) = Decimals::split(v) {
        let at = out.len();
        out.push(1 + places);
        put_integers(out, &whole);
        if out.len() - at <= bits.len() {
            return;
        }
        out.truncate(at);
    }
    out.extend(bits);
}

pub(crate) fn floats(b: &mut Bytes, n: usize, out: &mut Vec<f64>) -> Result<()> {
    match b.u8()? {
        0 => integers(b, n, out, |x| f64::from_bits(x as u64)),
        p => match Decimals::power_of(p - 1) {
            Some(power) => integers(b, n, out, |x| x as f64 / power),
            None => corrupt("unknown form of floats"),
        },
    }
}

/// Texts as ends and bytes, as a column has them: text `i` lies between `offsets[i]` and `offsets[i + 1]`.
#[derive(Clone, Copy)]
pub(crate) struct Texts<'a> {
    pub offsets: &'a [usize],
    pub bytes: &'a str,
}

impl<'a> Texts<'a> {
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    fn get(&self, i: usize) -> &'a str {
        &self.bytes[self.offsets[i]..self.offsets[i + 1]]
    }
    fn all(&self) -> &'a [u8] {
        &self.bytes.as_bytes()[self.offsets[0]..self.offsets[self.len()]]
    }
}

pub(crate) fn put_texts(out: &mut Vec<u8>, t: Texts) {
    if put_numbered(out, t) {
        return;
    }
    let mut best = Vec::new();
    put_plain(&mut best, t);
    if let Some(b) = distinct(t).filter(|b| b.len() < best.len() / 8 * 7) {
        best = b;
    }
    out.extend(best);
}

fn put_plain(out: &mut Vec<u8>, t: Texts) {
    let lengths: Vec<i64> = t.offsets.windows(2).map(|w| (w[1] - w[0]) as i64).collect();
    // For a few bytes it is not worth its tables.
    let small = if t.all().len() < MIN_LZ4 { vec![] } else { lz4_flex::block::compress(t.all()) };
    // Copying is much faster, so it must save something.
    let pays = t.all().len() >= MIN_LZ4 && small.len() < t.all().len() / 5 * 4;
    out.push(if pays { LZ4 } else { PLAIN });
    put_integers(out, &lengths);
    if pays {
        out.extend((small.len() as u64).to_le_bytes());
        out.extend(small);
    } else {
        out.extend(t.all());
    }
}

/// Texts that occur more than twice on average.
fn distinct(t: Texts) -> Option<Vec<u8>> {
    if t.all().len() / t.len().max(1) > MAX_REPEATED {
        return None;
    }
    let (mut places, mut offsets, mut bytes) = (HashMap::new(), vec![0], String::new());
    let mut codes = Vec::with_capacity(t.len());
    for i in 0..t.len() {
        let text = t.get(i);
        let next = places.len() as i64;
        codes.push(*places.entry(text).or_insert_with(|| {
            bytes.push_str(text);
            offsets.push(bytes.len());
            next
        }));
        // Give up early.
        if i == t.len() / 8 && places.len() > i / 2 || places.len() > t.len() / 2 {
            return None;
        }
    }
    let mut out = vec![DISTINCT];
    out.extend((places.len() as u32).to_le_bytes());
    put_plain(&mut out, Texts { offsets: &offsets, bytes: &bytes });
    put_integers(&mut out, &codes);
    Some(out)
}

/// Texts like `B0000004711`, if all are of this kind.
fn put_numbered(out: &mut Vec<u8>, t: Texts) -> bool {
    if t.len() == 0 {
        return false;
    }
    let first = t.get(0);
    let digits = first.bytes().rev().take(MAX_DIGITS).take_while(u8::is_ascii_digit).count();
    let (prefix, _) = first.split_at(first.len() - digits);
    if digits == 0 || prefix.len() > usize::from(u8::MAX) {
        return false;
    }
    let mut numbers = Vec::with_capacity(t.len());
    for i in 0..t.len() {
        let number = t.get(i).strip_prefix(prefix).filter(|n| n.len() == digits && n.bytes().all(|b| b.is_ascii_digit()));
        let Some(number) = number else { return false };
        numbers.push(number.bytes().fold(0, |n, b| 10 * n + i64::from(b - b'0')));
    }
    out.extend([NUMBERED, prefix.len() as u8]);
    out.extend(prefix.as_bytes());
    out.push(digits as u8);
    put_integers(out, &numbers);
    true
}

/// Add `n` texts to those in `offsets` and `bytes`.
pub(crate) fn texts(b: &mut Bytes, n: usize, offsets: &mut Vec<usize>, bytes: &mut Vec<u8>) -> Result<()> {
    let form = b.u8()?;
    offsets.reserve(n);
    match form {
        PLAIN | LZ4 => {
            let start = bytes.len();
            let mut end = Some(start);
            let mut lengths = Vec::with_capacity(n);
            integers(b, n, &mut lengths, |l| l as u64)?;
            for l in lengths {
                end = end.and_then(|e| e.checked_add(usize::try_from(l).ok()?));
                offsets.push(end.unwrap_or(usize::MAX));
            }
            let Some(size) = end.map(|e| e - start) else { return corrupt("invalid lengths of texts") };
            if form == PLAIN {
                bytes.extend(b.take(size as u64)?);
            } else {
                let small = b.u64()?;
                let small = b.take(small)?;
                // LZ4 makes at most 255 bytes of one.
                if size / 255 > small.len() {
                    return corrupt("invalid size of texts");
                }
                bytes.resize(start + size, 0);
                if lz4_flex::block::decompress_into(small, &mut bytes[start..]).ok() != Some(size) {
                    return corrupt("invalid compressed text");
                }
            }
        }
        DISTINCT => {
            let count = b.u32()? as usize;
            if count > n || b.0.first() == Some(&DISTINCT) {
                return corrupt("invalid distinct texts");
            }
            let (mut own, mut all) = (vec![0], Vec::new());
            texts(b, count, &mut own, &mut all)?;
            let mut codes = Vec::with_capacity(n);
            integers(b, n, &mut codes, |c| c as u64 as usize)?;
            if codes.iter().any(|c| *c >= count) {
                return corrupt("invalid distinct texts");
            }
            // `distinct` makes none that are longer on average, and a file must not claim any size.
            let size = codes.iter().fold(0usize, |s, c| s.saturating_add(own[c + 1] - own[*c]));
            if size / n.max(1) > MAX_REPEATED {
                return corrupt("invalid distinct texts");
            }
            bytes.reserve(size);
            for c in codes {
                bytes.extend(&all[own[c]..own[c + 1]]);
                offsets.push(bytes.len());
            }
        }
        NUMBERED => {
            let len = b.u8()?;
            let prefix = b.take(len.into())?;
            let digits = usize::from(b.u8()?);
            if !(1..=MAX_DIGITS).contains(&digits) {
                return corrupt("invalid number of digits");
            }
            let mut numbers = Vec::with_capacity(n);
            integers(b, n, &mut numbers, |x| x as u64)?;
            let mut text = [prefix, &[b'0'; MAX_DIGITS][..digits]].concat();
            bytes.reserve(n * text.len());
            for mut x in numbers {
                for d in text[prefix.len()..].iter_mut().rev() {
                    *d = b'0' + (x % 10) as u8;
                    x /= 10;
                }
                if x > 0 {
                    return corrupt("a number has too many digits");
                }
                bytes.extend(&text);
                offsets.push(bytes.len());
            }
        }
        _ => return corrupt("unknown form of texts"),
    }
    Ok(())
}

/// Bits, such as bools or which values there are. A byte says if all are the same.
pub(crate) fn put_bits(out: &mut Vec<u8>, words: &[u64], n: usize) {
    let ones: usize = words.iter().map(|w| w.count_ones() as usize).sum();
    match ones {
        0 => out.push(0),
        _ if ones == n => out.push(1),
        _ => {
            out.push(2);
            words.iter().for_each(|w| out.extend(w.to_le_bytes()));
        }
    }
}

pub(crate) fn bits(b: &mut Bytes, n: usize) -> Result<Vec<u64>> {
    let words = n.div_ceil(64);
    Ok(match b.u8()? {
        0 => vec![0; words],
        1 => (0..words).map(|w| !0 >> (64 - (n - 64 * w).min(64))).collect(),
        2 => b.take(8 * words as u64)?.as_chunks().0.iter().map(|w| u64::from_le_bytes(*w)).collect(),
        _ => return corrupt("unknown form of bits"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn back(v: &[i64]) -> usize {
        let mut out = Vec::new();
        put_integers(&mut out, v);
        let (mut b, mut got) = (Bytes(&out), Vec::new());
        integers(&mut b, v.len(), &mut got, |x| x).unwrap();
        assert!(b.0.is_empty());
        assert!(got == v);
        // The codes of a dictionary, with which something must be wrong if they are no u32.
        let (mut b, mut got) = (Bytes(&out), Vec::new());
        codes(&mut b, v.len(), &mut got).unwrap();
        assert!(b.0.is_empty());
        assert!(got.iter().zip(v).all(|(c, x)| *c == u32::try_from(*x).unwrap_or(u32::MAX)) && got.len() == v.len());
        out.len()
    }

    #[test]
    fn integers_come_back_in_every_width() {
        let mut x = 1u64;
        let mut next = move || {
            x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            x ^ x >> 32
        };
        for bits in 0..=64u32 {
            for n in [0usize, 1, 2, 63, 64, 65, 200] {
                let mask = if bits == 0 { 0 } else { !0u64 >> (64 - bits) };
                for base in [0i64, -5, i64::MIN, i64::MAX.wrapping_sub(mask as i64)] {
                    let v: Vec<i64> = (0..n).map(|_| base.wrapping_add((next() & mask) as i64)).collect();
                    let size = back(&v);
                    assert!(size <= 1 + 8 * n && (n < 64 || bits > 60 || size <= 18 + packed_size(n, bits)), "{bits} bits, {n}: {size}");
                }
            }
        }
        // Ascending, constant, in runs, with a step that overflows.
        assert!(back(&(0..65_536).collect::<Vec<_>>()) < 20);
        assert!(back(&(0..65_536).map(|i| i * 1000 + i % 3).collect::<Vec<_>>()) < 65_536 / 4 + 32);
        assert!(back(&[7; 65_536]) < 12);
        assert!(back(&(0..65_536).map(|i| i / 1000 * 1_000_003 % 977).collect::<Vec<_>>()) < 200);
        back(&[i64::MIN, i64::MAX, 0, -1, i64::MIN]);
    }

    #[test]
    fn floats_keep_their_bits() {
        let same = |v: &[f64]| {
            let mut out = Vec::new();
            put_floats(&mut out, v);
            let (mut b, mut got) = (Bytes(&out), Vec::new());
            floats(&mut b, v.len(), &mut got).unwrap();
            assert!(b.0.is_empty());
            assert!(got.iter().map(|x| x.to_bits()).eq(v.iter().map(|x| x.to_bits())));
            out.len()
        };
        assert!(same(&(0..10_000).map(|i| f64::from(i * 7919 % 5000) / 100.0).collect::<Vec<_>>()) < 10_000 * 13 / 8 + 200);
        same(&[]);
        same(&[f64::NAN, -f64::NAN, -0.0, 0.0, f64::INFINITY, 0.1, 1.0 / 3.0, f64::MAX]);
        same(&(1..1000).map(|i| 1.0 / f64::from(i)).collect::<Vec<_>>());
    }

    #[test]
    fn texts_come_back_in_every_form() {
        let same = |all: Vec<String>, form: u8| {
            let mut offsets = vec![3];
            let mut bytes = "abc".to_string();
            for t in &all {
                bytes.push_str(t);
                offsets.push(bytes.len());
            }
            let mut out = Vec::new();
            put_texts(&mut out, Texts { offsets: &offsets, bytes: &bytes });
            assert_eq!(out[0], form, "{:?}", all.first());
            let (mut b, mut o, mut t) = (Bytes(&out), vec![3], b"abc".to_vec());
            texts(&mut b, all.len(), &mut o, &mut t).unwrap();
            assert!(b.0.is_empty() && o == offsets && t == bytes.as_bytes());
        };
        let mix = |i: usize| i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 20;
        same(vec![], PLAIN);
        same(vec![String::new(); 5], PLAIN);
        same((0..1000).map(|i| format!("é{:x}", mix(i))).collect(), PLAIN);
        same((0..1000).map(|i| format!("a longer text in which only {} changes", mix(i))).collect(), LZ4);
        same((0..1000).map(|i| format!("{:x}", mix(mix(i) % 30))).collect(), DISTINCT);
        same((0..1000).map(|i| format!("é-{:018}", mix(i))).collect(), NUMBERED);
        same((0..1000).map(|i| format!("{:03}", i % 7)).collect(), NUMBERED);
        same(vec!["4".into(), "é5".into(), "6x".into()], PLAIN);
    }

    /// Damage that a checksum did not find must not lead to a panic or endless work.
    #[test]
    fn any_bytes_give_a_result_or_an_error() {
        let mut x = 7u64;
        for i in 0..200_000usize {
            let mut bytes = Vec::new();
            for _ in 0..i % 60 {
                x = x.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
                bytes.push(if x >> 63 == 0 { (x >> 33) as u8 % 5 } else { (x >> 33) as u8 });
            }
            let n = i % 100;
            let mut out = Vec::new();
            if integers(&mut Bytes(&bytes), n, &mut out, |v| v).is_ok() {
                assert_eq!(out.len(), n);
            }
            let _ = floats(&mut Bytes(&bytes), n, &mut Vec::new());
            let _ = bits(&mut Bytes(&bytes), n);
            let (mut offsets, mut text) = (vec![0], Vec::new());
            if texts(&mut Bytes(&bytes), n, &mut offsets, &mut text).is_ok() {
                assert!(offsets.len() == n + 1 && offsets.is_sorted() && offsets[n] == text.len());
            }
        }
    }
}
