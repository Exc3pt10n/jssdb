//! Tight loops over one batch. Each has a portable version; some have an AVX2
//! version chosen at runtime. Masks are bitmaps with one u64 per 64 rows.
//!
//! This is the only module containing `unsafe`. Each AVX2 function requires that
//! the CPU supports AVX2 (guaranteed by `SimdLevel::detect`) and stays inside the
//! slices it is given through `chunks_exact`.

use crate::SimdLevel;
use jssdb_jqir::{CmpOp, DatePart};
use jssdb_storage::{Codes, Decimals, Narrow, each_width};
use jssdb_types::{BinnedSum, ExactSum, cmp_f64};
use std::ops::Range;

#[inline(always)]
pub fn pack(len: usize, mut f: impl FnMut(usize) -> bool) -> Vec<u64> {
    let mut out = vec![0u64; len.div_ceil(64)];
    for (w, word) in out.iter_mut().enumerate() {
        let base = w * 64;
        for i in base..(base + 64).min(len) {
            *word |= u64::from(f(i)) << (i - base);
        }
    }
    out
}

/// Call `f` for every set bit.
#[inline(always)]
pub fn for_each_set(mask: &[u64], mut f: impl FnMut(usize)) {
    for (w, &word) in mask.iter().enumerate() {
        let mut m = word;
        if m == u64::MAX {
            (w * 64..w * 64 + 64).for_each(&mut f);
            continue;
        }
        while m != 0 {
            f(w * 64 + m.trailing_zeros() as usize);
            m &= m - 1;
        }
    }
}

pub fn count(mask: &[u64]) -> u64 {
    mask.iter().map(|w| u64::from(w.count_ones())).sum()
}

pub fn cmp_i64_const(op: CmpOp, a: &[i64], c: i64, simd: SimdLevel) -> Vec<u64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::cmp_i64_const(op, a, c) };
    }
    let _ = simd;
    macro_rules! go { ($($o:ident $t:tt),*) => { match op { $(CmpOp::$o => pack(a.len(), |i| a[i] $t c)),* } } }
    go!(Eq ==, Ne !=, Lt <, Le <=, Gt >, Ge >=)
}

pub fn cmp_f64_const(op: CmpOp, a: &[f64], c: f64, simd: SimdLevel) -> Vec<u64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 && !c.is_nan() {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::cmp_f64_const(op, a, c) };
    }
    let _ = simd;
    pack(a.len(), |i| op.matches(cmp_f64(a[i], c)))
}

pub fn cmp_u32_const(op: CmpOp, a: &[u32], c: u32, simd: SimdLevel) -> Vec<u64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::cmp_small(op, a, c) };
    }
    let _ = simd;
    cmp_small_portable(op, a, c)
}

/// Compare the codes of some rows with one that is not larger than `Codes::max`.
pub fn cmp_codes(op: CmpOp, codes: &Codes, rows: Range<usize>, c: u32, simd: SimdLevel) -> Vec<u64> {
    debug_assert!(c <= codes.max());
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe {
            match codes {
                Codes::U8(d) => avx2::cmp_small(op, &d[rows], c as u8),
                Codes::U16(d) => avx2::cmp_small(op, &d[rows], c as u16),
                Codes::U32(d) => avx2::cmp_small(op, &d[rows], c),
            }
        };
    }
    let _ = simd;
    match codes {
        Codes::U8(d) => cmp_small_portable(op, &d[rows], c as u8),
        Codes::U16(d) => cmp_small_portable(op, &d[rows], c as u16),
        Codes::U32(d) => cmp_small_portable(op, &d[rows], c),
    }
}

/// Run `$go` with the comparison as a function.
macro_rules! each_op {
    ($op:expr, $t:ident => $go:expr) => {
        match $op {
            CmpOp::Eq => { let $t = |a, b| a == b; $go }
            CmpOp::Ne => { let $t = |a, b| a != b; $go }
            CmpOp::Lt => { let $t = |a, b| a < b; $go }
            CmpOp::Le => { let $t = |a, b| a <= b; $go }
            CmpOp::Gt => { let $t = |a, b| a > b; $go }
            CmpOp::Ge => { let $t = |a, b| a >= b; $go }
        }
    };
}

fn cmp_small_portable<T: Copy + Ord>(op: CmpOp, a: &[T], c: T) -> Vec<u64> {
    each_op!(op, test => pack(a.len(), |i| test(a[i], c)))
}

/// The smallest or largest of some codes.
pub fn extreme_code(codes: &Codes, rows: Range<usize>, largest: bool, simd: SimdLevel) -> Option<u32> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::extreme_code(codes, rows, largest) };
    }
    let _ = simd;
    extreme_code_body(codes, rows, largest)
}

#[inline(always)]
fn extreme_code_body(codes: &Codes, rows: Range<usize>, largest: bool) -> Option<u32> {
    each_width!(codes, d => {
        let d = &d[rows];
        let first = *d.first()?;
        let code = if largest { d.iter().fold(first, |a, b| a.max(*b)) } else { d.iter().fold(first, |a, b| a.min(*b)) };
        Some(u64::from(code) as u32)
    })
}

pub fn sum_codes(codes: &Codes, rows: Range<usize>, simd: SimdLevel) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::sum_codes(codes, rows) };
    }
    let _ = simd;
    sum_codes_body(codes, rows)
}

#[inline(always)]
fn sum_codes_body(codes: &Codes, rows: Range<usize>) -> u64 {
    each_width!(codes, d => d[rows].iter().map(|c| u64::from(*c)).sum())
}

/// Sums or differences of integers. `None` if one of them leaves the range.
pub fn add_or_sub(a: &[i64], b: &[i64], sub: bool, simd: SimdLevel) -> Option<Vec<i64>> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::add_or_sub(a, b, sub) };
    }
    let _ = simd;
    add_or_sub_body(a, b, sub)
}

#[inline(always)]
fn add_or_sub_body(a: &[i64], b: &[i64], sub: bool) -> Option<Vec<i64>> {
    // Negative as soon as a result has a sign that it cannot have.
    let mut wrong = 0;
    let pairs = a.iter().zip(b);
    let out = if sub {
        pairs.map(|(x, y)| {
            let r = x.wrapping_sub(*y);
            wrong |= (x ^ y) & (x ^ r);
            r
        }).collect()
    } else {
        pairs.map(|(x, y)| {
            let r = x.wrapping_add(*y);
            wrong |= (x ^ r) & (y ^ r);
            r
        }).collect()
    };
    (wrong >= 0).then_some(out)
}

/// The same as `DatePart::of_all`.
pub fn date_parts(part: DatePart, days: &[i64], simd: SimdLevel) -> Vec<i64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::date_parts(part, days) };
    }
    let _ = simd;
    part.of_all(days)
}

/// The values of some rows of a narrow column.
pub fn integers(n: &Narrow, rows: Range<usize>, simd: SimdLevel) -> Vec<i64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::integers(n, rows) };
    }
    let _ = simd;
    n.integers(rows)
}

pub fn floats(d: &Decimals, rows: Range<usize>, simd: SimdLevel) -> Vec<f64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: support for AVX2 and FMA was detected at runtime.
        return unsafe { avx2::floats(d, rows) };
    }
    let _ = simd;
    d.floats(rows)
}

/// Exact sum of the selected values. Cannot overflow for in-memory inputs.
pub fn sum_i64(a: &[i64], mask: &[u64], simd: SimdLevel) -> i128 {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::sum_i64(a, mask) };
    }
    let _ = simd;
    let mut s = 0i128;
    for_each_set(mask, |i| s += i128::from(a[i]));
    s
}

/// Add the selected values exactly. `scratch` is only reused memory.
pub fn sum_f64(
    a: &[f64],
    mask: &[u64],
    simd: SimdLevel,
    scratch: &mut Vec<f64>,
    bins: &mut BinnedSum,
    special: &mut ExactSum,
) {
    let mut add = |xs: &[f64]| {
        let mut put = |x: f64| if x.is_finite() { bins.add(x) } else { special.add(x) };
        match split_sum(xs, simd) {
            Some(parts) => parts.into_iter().for_each(put),
            None => xs.iter().for_each(|x| put(*x)),
        }
    };
    let selected = count(mask) as usize;
    if selected == a.len() {
        return a.chunks(SPLIT_ROWS).for_each(add);
    }
    scratch.clear();
    scratch.resize(selected, 0.0);
    let mut n = 0;
    for_each_set(mask, |i| {
        scratch[n] = a[i];
        n += 1;
    });
    scratch.chunks(SPLIT_ROWS).for_each(&mut add);
}

/// Longest slice `split_sum` takes.
pub const SPLIT_ROWS: usize = 2048;

/// Two numbers whose exact sum is the exact sum of `xs`, or `None` if this method
/// cannot provide them: then the values span too many magnitudes or are not finite.
pub fn split_sum(xs: &[f64], simd: SimdLevel) -> Option<[f64; 2]> {
    assert!(xs.len() <= SPLIT_ROWS);
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::split_sum(xs) };
    }
    let _ = simd;
    split_sum_body(xs)
}

/// Error-free extraction as in Rump, Ogita and Oishi, "Accurate floating-point
/// summation". Let every |x| < 2^e and s = 1.5 * 2^(e+12). Then s + x stays in the
/// binade of s, so q = (s + x) - s is x rounded to a multiple of 2^(e-40), and q and
/// x - q are exact. Up to 2^11 such q add up to a multiple of 2^(e-40) below
/// 2^(e+11), which has at most 51 bits, so their sum in f64 is exact in any order.
/// The rests are at most 2^(e-41); a second round with e-40 does the same for them.
/// If nothing is left after it, the two sums represent everything.
#[inline(always)]
fn split_sum_body(xs: &[f64]) -> Option<[f64; 2]> {
    const LANES: usize = 16;
    let magnitude = |x: f64| x.to_bits() << 1;
    // Integer maximum of the magnitudes: unlike f64::max it cannot miss a NaN.
    let mut top = [0u64; LANES];
    let (chunks, tail) = xs.as_chunks::<LANES>();
    for c in chunks {
        for (t, x) in top.iter_mut().zip(c) {
            *t = (*t).max(magnitude(*x));
        }
    }
    let top = top.into_iter().chain(tail.iter().map(|x| magnitude(*x))).max().unwrap_or(0);
    if top == 0 {
        return Some([0.0; 2]);
    }
    // Keep all quantities below clear of overflow and of subnormal numbers.
    let e = (top >> 53) as i64 - 1022;
    if !(-800..=900).contains(&e) {
        return None;
    }
    let shift = |e: i64| 1.5 * f64::from_bits(((e + 12 + 1023) as u64) << 52);
    let (s1, s2) = (shift(e), shift(e - 40));
    let (mut a, mut b, mut left) = ([0.0; LANES], [0.0; LANES], [0u64; LANES]);
    let mut step = |i: usize, x: f64| {
        let q1 = (s1 + x) - s1;
        let r = x - q1;
        let q2 = (s2 + r) - s2;
        a[i] += q1;
        b[i] += q2;
        left[i] |= magnitude(r - q2);
    };
    for c in chunks {
        c.iter().enumerate().for_each(|(i, x)| step(i, *x));
    }
    tail.iter().enumerate().for_each(|(i, x)| step(i, *x));
    (left == [0; LANES]).then(|| [a.iter().sum(), b.iter().sum()])
}

/// The values of a narrow column from `start` on, as their bits.
pub fn lane(n: &Narrow, start: usize, out: &mut [u64], simd: SimdLevel) {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::lane(n, start, out) };
    }
    let _ = simd;
    lane_body(n, start, out);
}

#[inline(always)]
fn lane_body(n: &Narrow, start: usize, out: &mut [u64]) {
    let base = n.base() as u64;
    each_width!(n.codes(), d => {
        let d = &d[start..start + out.len()];
        out.iter_mut().zip(d).for_each(|(o, x)| *o = base.wrapping_add(u64::from(*x)));
    });
}

/// Parts of a float that `split` can give.
pub const MOST_PARTS: usize = 3;
/// So many of them can be added up.
pub const SPLIT_TIMES: usize = 1 << 15;
/// Bits that each part has more than the one before.
const PART_BITS: i64 = 36;

/// Let every |x| < 2^e and s = 1.5 * 2^(e+16). Then q = (s + x) - s is x rounded to a multiple of 2^(e-36), and the rest
/// x - q is exact and at most 2^(e-37), so the same can be done with it for e-36, and then for e-72. As s and
/// s + x have the same exponent, the difference of their bits is q as a number of such multiples, at most 2^36.
fn part_shift(exponent: i64, part: usize) -> f64 {
    1.5 * f64::from_bits(((exponent - PART_BITS * part as i64 + 16 + 1023) as u64) << 52)
}

/// The value of some sum of parts, of which there were at most `SPLIT_TIMES`. This is exact, as it has at most 51 bits.
pub fn joined(sum: i64, exponent: i64, part: usize) -> f64 {
    sum as f64 * f64::from_bits(((exponent - PART_BITS * (part as i64 + 1) + 1023) as u64) << 52)
}

/// An exponent for `split` that suits these values and is not below `least`. `None` for NaN, infinity and others that
/// are too large.
pub fn exponent(xs: &[f64], least: i64, simd: SimdLevel) -> Option<i64> {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::exponent(xs, least) };
    }
    let _ = simd;
    exponent_body(xs, least)
}

#[inline(always)]
fn exponent_body(xs: &[f64], least: i64) -> Option<i64> {
    // Without the sign, the bits of larger numbers are larger, and those of NaN are largest.
    let top = xs.iter().fold(0i64, |top, x| top.max((x.to_bits() & !(1 << 63)) as i64));
    let e = ((top >> 52) - 1022).max(least).max(-700);
    (e <= 900).then_some(e)
}

/// Split up to `N` values into integers that stand for parts of them, see `joined`. False if something is left, for which
/// there would have to be more parts.
pub fn split<const N: usize>(xs: &[f64], exponent: i64, parts: &mut [[u64; N]], simd: SimdLevel) -> bool {
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::split(xs, exponent, parts) };
    }
    let _ = simd;
    split_body(xs, exponent, parts)
}

#[inline(always)]
fn split_body<const N: usize>(xs: &[f64], exponent: i64, parts: &mut [[u64; N]]) -> bool {
    let shift = |p| part_shift(exponent, p);
    let once = |x: f64, s: f64| {
        let moved = s + x;
        (moved.to_bits().wrapping_sub(s.to_bits()), x - (moved - s))
    };
    // The bits of what is left, without the sign.
    let mut left = 0;
    match parts {
        [a] => {
            let s = shift(0);
            for (x, a) in xs.iter().zip(a) {
                let r;
                (*a, r) = once(*x, s);
                left |= r.to_bits() << 1;
            }
        }
        [a, b] => {
            let (s, t) = (shift(0), shift(1));
            for ((x, a), b) in xs.iter().zip(a).zip(b) {
                let mut r;
                (*a, r) = once(*x, s);
                (*b, r) = once(r, t);
                left |= r.to_bits() << 1;
            }
        }
        [a, b, c] => {
            let (s, t, u) = (shift(0), shift(1), shift(2));
            for (((x, a), b), c) in xs.iter().zip(a).zip(b).zip(c) {
                let mut r;
                (*a, r) = once(*x, s);
                (*b, r) = once(r, t);
                (*c, r) = once(r, u);
                left |= r.to_bits() << 1;
            }
        }
        _ => unreachable!("one to three parts"),
    }
    left == 0
}

/// Places for which `add_lanes` adds.
pub const PLACES: usize = 1 << 12;

/// Add to four sums for each row, whose place is its id.
pub fn add_lanes<const N: usize>(ids: &[u16], lanes: &[[u64; N]; 4], sums: &mut [[u64; 4]; PLACES], simd: SimdLevel) {
    assert!(ids.len() <= N);
    #[cfg(target_arch = "x86_64")]
    if simd == SimdLevel::Avx2 {
        // SAFETY: AVX2 support was detected at runtime.
        return unsafe { avx2::add_lanes(ids, lanes, sums) };
    }
    let _ = simd;
    add_lanes_from(0, ids, lanes, sums);
}

fn add_lanes_from<const N: usize>(first: usize, ids: &[u16], lanes: &[[u64; N]; 4], sums: &mut [[u64; 4]; PLACES]) {
    for (i, id) in ids.iter().enumerate().skip(first) {
        let sum = &mut sums[usize::from(*id) % PLACES];
        sum.iter_mut().zip(lanes).for_each(|(s, l)| *s = s.wrapping_add(l[i]));
    }
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    // The suggested `as_chunks` makes `sum_i64` 40% slower with Rust 1.101; see
    // docs/decisions.md.
    #![allow(clippy::chunks_exact_to_as_chunks)]
    use super::*;
    use std::arch::x86_64::*;

    /// The portable code, compiled with wider registers.
    #[target_feature(enable = "avx2")]
    pub fn split_sum(xs: &[f64]) -> Option<[f64; 2]> {
        split_sum_body(xs)
    }

    #[target_feature(enable = "avx2")]
    pub fn lane(n: &Narrow, start: usize, out: &mut [u64]) {
        lane_body(n, start, out)
    }

    #[target_feature(enable = "avx2")]
    pub fn exponent(xs: &[f64], least: i64) -> Option<i64> {
        exponent_body(xs, least)
    }

    #[target_feature(enable = "avx2")]
    pub fn split<const N: usize>(xs: &[f64], exponent: i64, parts: &mut [[u64; N]]) -> bool {
        split_body(xs, exponent, parts)
    }

    /// Four rows at once, whose lanes become registers with one row each.
    #[target_feature(enable = "avx2")]
    pub fn add_lanes<const N: usize>(ids: &[u16], lanes: &[[u64; N]; 4], sums: &mut [[u64; 4]; PLACES]) {
        let (fours, _) = ids.as_chunks::<4>();
        let [a, b, c, d] = lanes.each_ref().map(|l| l.as_chunks::<4>().0);
        for ((((ids, a), b), c), d) in fours.iter().zip(a).zip(b).zip(c).zip(d) {
            // SAFETY: each is an array of four 8-byte elements.
            let [a, b, c, d] = [a, b, c, d].map(|l| unsafe { _mm256_loadu_si256(l.as_ptr().cast()) });
            let (ab, ba) = (_mm256_unpacklo_epi64(a, b), _mm256_unpackhi_epi64(a, b));
            let (cd, dc) = (_mm256_unpacklo_epi64(c, d), _mm256_unpackhi_epi64(c, d));
            let rows = [
                _mm256_permute2x128_si256::<0x20>(ab, cd),
                _mm256_permute2x128_si256::<0x20>(ba, dc),
                _mm256_permute2x128_si256::<0x31>(ab, cd),
                _mm256_permute2x128_si256::<0x31>(ba, dc),
            ];
            for (id, row) in ids.iter().zip(rows) {
                let sum = sums[usize::from(*id) % PLACES].as_mut_ptr().cast();
                // SAFETY: `sum` has exactly four 8-byte elements.
                unsafe { _mm256_storeu_si256(sum, _mm256_add_epi64(_mm256_loadu_si256(sum), row)) };
            }
        }
        add_lanes_from(4 * fours.len(), ids, lanes, sums);
    }

    #[target_feature(enable = "avx2")]
    pub fn integers(n: &Narrow, rows: Range<usize>) -> Vec<i64> {
        n.integers(rows)
    }

    #[target_feature(enable = "avx2,fma")]
    pub fn floats(d: &Decimals, rows: Range<usize>) -> Vec<f64> {
        d.floats_fused(rows)
    }

    /// Fill one mask word per 64 rows from a 4-lane comparison and a scalar tail.
    macro_rules! mask_loop {
        ($a:expr, $load:ident, $lanes:expr, $scalar:expr) => {{
            let a = $a;
            let mut out = Vec::with_capacity(a.len().div_ceil(64));
            let chunks = a.chunks_exact(64);
            let tail = chunks.remainder();
            for c in chunks {
                let mut word = 0u64;
                for (j, q) in c.chunks_exact(4).enumerate() {
                    // SAFETY: `q` has exactly four 8-byte elements.
                    let v = unsafe { $load(q.as_ptr()) };
                    word |= ($lanes(v) as u32 as u64) << (j * 4);
                }
                out.push(word);
            }
            if !tail.is_empty() {
                out.push(pack(tail.len(), |i| $scalar(tail[i]))[0]);
            }
            out
        }};
    }

    #[inline]
    #[target_feature(enable = "avx2")]
    unsafe fn load_i64(p: *const i64) -> __m256i {
        // SAFETY: the caller passes a pointer to four readable i64.
        unsafe { _mm256_loadu_si256(p.cast()) }
    }

    /// The compiler makes good code for 64 comparisons with a byte for each, and there is an instruction that
    /// takes a bit from each byte.
    #[target_feature(enable = "avx2")]
    pub fn cmp_small<T: Copy + Ord>(op: CmpOp, a: &[T], c: T) -> Vec<u64> {
        let (words, rest) = a.as_chunks::<64>();
        each_op!(op, test => {
            let mut out = Vec::with_capacity(a.len().div_ceil(64));
            for w in words {
                let mut bytes = [0u8; 64];
                bytes.iter_mut().zip(w).for_each(|(b, x)| *b = if test(*x, c) { 0xff } else { 0 });
                let (halves, _) = bytes.as_chunks::<32>();
                // SAFETY: each half has 32 bytes.
                let [a, b] = [&halves[0], &halves[1]].map(|h| unsafe { _mm256_loadu_si256(h.as_ptr().cast()) });
                let [a, b] = [a, b].map(|h| u64::from(_mm256_movemask_epi8(h) as u32));
                out.push(a | b << 32);
            }
            if !rest.is_empty() {
                out.extend(pack(rest.len(), |i| test(rest[i], c)));
            }
            out
        })
    }

    #[target_feature(enable = "avx2")]
    pub fn extreme_code(codes: &Codes, rows: Range<usize>, largest: bool) -> Option<u32> {
        extreme_code_body(codes, rows, largest)
    }

    #[target_feature(enable = "avx2")]
    pub fn sum_codes(codes: &Codes, rows: Range<usize>) -> u64 {
        sum_codes_body(codes, rows)
    }

    #[target_feature(enable = "avx2")]
    pub fn add_or_sub(a: &[i64], b: &[i64], sub: bool) -> Option<Vec<i64>> {
        add_or_sub_body(a, b, sub)
    }

    #[target_feature(enable = "avx2")]
    pub fn date_parts(part: DatePart, days: &[i64]) -> Vec<i64> {
        part.of_all(days)
    }

    #[target_feature(enable = "avx2")]
    pub fn cmp_i64_const(op: CmpOp, a: &[i64], c: i64) -> Vec<u64> {
        let k = _mm256_set1_epi64x(c);
        macro_rules! go {
            ($v:ident => $cmp:expr, $flip:expr, $t:tt) => {
                mask_loop!(a, load_i64,
                    |$v| _mm256_movemask_pd(_mm256_castsi256_pd($cmp)) ^ $flip,
                    |x: i64| x $t c)
            };
        }
        match op {
            CmpOp::Eq => go!(v => _mm256_cmpeq_epi64(v, k), 0, ==),
            CmpOp::Ne => go!(v => _mm256_cmpeq_epi64(v, k), 15, !=),
            CmpOp::Gt => go!(v => _mm256_cmpgt_epi64(v, k), 0, >),
            CmpOp::Le => go!(v => _mm256_cmpgt_epi64(v, k), 15, <=),
            CmpOp::Lt => go!(v => _mm256_cmpgt_epi64(k, v), 0, <),
            CmpOp::Ge => go!(v => _mm256_cmpgt_epi64(k, v), 15, >=),
        }
    }

    /// `c` is not NaN. NaN inputs order above every number, so NE, GT and GE use
    /// the unordered predicates (true for NaN) and the others the ordered ones.
    #[target_feature(enable = "avx2")]
    pub fn cmp_f64_const(op: CmpOp, a: &[f64], c: f64) -> Vec<u64> {
        let k = _mm256_set1_pd(c);
        macro_rules! go {
            ($p:ident) => {
                mask_loop!(a, _mm256_loadu_pd,
                    |v| _mm256_movemask_pd(_mm256_cmp_pd::<$p>(v, k)),
                    |x: f64| op.matches(cmp_f64(x, c)))
            };
        }
        match op {
            CmpOp::Eq => go!(_CMP_EQ_OQ),
            CmpOp::Ne => go!(_CMP_NEQ_UQ),
            CmpOp::Lt => go!(_CMP_LT_OQ),
            CmpOp::Le => go!(_CMP_LE_OQ),
            CmpOp::Gt => go!(_CMP_NLE_UQ),
            CmpOp::Ge => go!(_CMP_NLT_UQ),
        }
    }

    /// Sums low and high 32-bit halves separately, so 64-bit lanes stay exact:
    /// a batch is far smaller than the 2^31 rows needed to overflow a lane.
    #[target_feature(enable = "avx2,popcnt")]
    pub fn sum_i64(a: &[i64], mask: &[u64]) -> i128 {
        let low32 = _mm256_set1_epi64x(0xffff_ffff);
        let bits = _mm256_setr_epi64x(1, 2, 4, 8);
        let bias = _mm256_set1_epi64x(i64::MIN);
        let (mut lo, mut hi) = (_mm256_setzero_si256(), _mm256_setzero_si256());
        let mut selected = 0u64;
        let mut tail = 0i128;
        for (c, &m) in a.chunks(64).zip(mask) {
            if m == 0 {
                continue;
            }
            if c.len() < 64 {
                for_each_set(&[m], |i| tail += i128::from(c[i]));
                continue;
            }
            selected += u64::from(m.count_ones());
            for (j, q) in c.chunks_exact(4).enumerate() {
                // SAFETY: `q` has exactly four elements.
                let v = unsafe { load_i64(q.as_ptr()) };
                let nibble = _mm256_set1_epi64x((m >> (j * 4)) as i64);
                let keep = _mm256_cmpeq_epi64(_mm256_and_si256(nibble, bits), bits);
                // Bias to unsigned so the high half needs no arithmetic shift.
                let v = _mm256_and_si256(_mm256_xor_si256(v, bias), keep);
                lo = _mm256_add_epi64(lo, _mm256_and_si256(v, low32));
                hi = _mm256_add_epi64(hi, _mm256_srli_epi64::<32>(v));
            }
        }
        let lanes = |v: __m256i| -> i128 {
            let mut t = [0u64; 4];
            // SAFETY: `t` is 32 writable bytes.
            unsafe { _mm256_storeu_si256(t.as_mut_ptr().cast(), v) };
            t.iter().map(|x| i128::from(*x)).sum()
        };
        lanes(lo) + (lanes(hi) << 32) - (i128::from(selected) << 63) + tail
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_and_differences_notice_what_does_not_fit() {
        let some = [i64::MIN, i64::MIN + 1, -7, -1, 0, 1, 9, i64::MAX - 1, i64::MAX];
        for simd in [SimdLevel::detect(), SimdLevel::Portable] {
            for (x, y) in some.iter().flat_map(|x| some.iter().map(move |y| (*x, *y))) {
                // At each place of a vector, and behind it.
                for at in 0..7 {
                    let (mut a, mut b) = (vec![3; 7], vec![4; 7]);
                    (a[at], b[at]) = (x, y);
                    let all = |f: fn(i64, i64) -> Option<i64>| a.iter().zip(&b).map(|(x, y)| f(*x, *y)).collect::<Option<Vec<_>>>();
                    assert_eq!(add_or_sub(&a, &b, false, simd), all(i64::checked_add));
                    assert_eq!(add_or_sub(&a, &b, true, simd), all(i64::checked_sub));
                }
            }
        }
    }

    /// Sums of parts give the exact sum whenever all is split, and ordinary data are.
    #[test]
    fn parts_of_floats_are_exact() {
        fn parts<const P: usize>(xs: &[f64], e: i64, simd: SimdLevel) -> Option<[[u64; 128]; P]> {
            let mut out = [[0; 128]; P];
            split(xs, e, &mut out, simd).then_some(out)
        }
        let mut s = 3u64;
        let mut next = || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            s ^ (s >> 31)
        };
        let mut given = [0; 4];
        for case in 0..20_000 {
            let top = [0, 1, 300, 1000, 1023, 1040, 1900, 1950, 2047][next() as usize % 9];
            let spread = [1, 10, 20, 50, 60, 2047][next() as usize % 6];
            let digits = [0, 20, 52][next() as usize % 3];
            let xs: Vec<f64> = (0..next() % 129).map(|_| {
                let exp = u64::saturating_sub(top, next() % spread);
                f64::from_bits(next() << 63 | exp << 52 | (next() & ((1 << 52) - 1)) >> (52 - digits) << (52 - digits))
            }).collect();
            let least = if case % 3 == 0 { 20 } else { i64::MIN };
            let detected = SimdLevel::detect();
            let e = exponent(&xs, least, detected);
            assert_eq!(e, exponent(&xs, least, SimdLevel::Portable));
            let Some(e) = e else {
                assert!(xs.iter().any(|x| x.is_nan() || x.abs() > 1e260));
                continue;
            };
            let mut exact = ExactSum::new();
            xs.iter().for_each(|x| exact.add(*x));
            let check = |parts: Option<&[[u64; 128]]>| {
                let Some(parts) = parts else { return false };
                let mut sum = ExactSum::new();
                for (p, part) in parts.iter().enumerate() {
                    assert!(part.iter().all(|x| (*x as i64).unsigned_abs() <= 1 << 36));
                    sum.add(joined(part.iter().fold(0u64, |s, x| s.wrapping_add(*x)) as i64, e, p));
                }
                assert_eq!(sum.finish().to_bits(), exact.finish().to_bits());
                true
            };
            let (a, b, c) = (parts::<1>(&xs, e, detected), parts::<2>(&xs, e, detected), parts::<3>(&xs, e, detected));
            assert!(a == parts::<1>(&xs, e, SimdLevel::Portable) && b == parts::<2>(&xs, e, SimdLevel::Portable) && c == parts::<3>(&xs, e, SimdLevel::Portable));
            let fit = [check(a.as_ref().map(|p| &p[..])), check(b.as_ref().map(|p| &p[..])), check(c.as_ref().map(|p| &p[..]))];
            given[fit.iter().position(|f| *f).unwrap_or(3)] += 1;
        }
        assert!(given.iter().all(|n| *n > 500), "{given:?}");
    }

    #[test]
    fn lanes_are_added_to_the_places_of_their_rows() {
        let ids: Vec<u16> = (0..200u32).map(|i| (i * i % 4096) as u16).collect();
        let lanes: [[u64; 256]; 4] = std::array::from_fn(|l| std::array::from_fn(|i| (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ l as u64));
        for n in [0, 1, 3, 4, 5, 199, 200] {
            let mut want = vec![[0u64; 4]; PLACES];
            for (i, id) in ids[..n].iter().enumerate() {
                (0..4).for_each(|l| want[usize::from(*id)][l] = want[usize::from(*id)][l].wrapping_add(lanes[l][i]));
            }
            for simd in [SimdLevel::detect(), SimdLevel::Portable] {
                let mut sums = Box::new([[0; 4]; PLACES]);
                add_lanes(&ids[..n], &lanes, &mut sums, simd);
                assert!(sums[..] == want[..], "{n} rows");
            }
        }
    }

    /// The split must be exact whenever it is offered, and offered for ordinary data.
    #[test]
    fn split_sums_are_exact() {
        let mut s = 11u64;
        let mut next = || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            s ^ (s >> 31)
        };
        let (mut offered, mut refused) = (0, 0);
        for case in 0..6000 {
            let len = [0, 1, 2, 15, 16, 17, 100, 512, SPLIT_ROWS][next() as usize % 9];
            // Exponents from `spread` binades below `top`, reaching both ends of f64.
            let top = [0, 1, 52, 200, 1023, 1040, 1900, 1950, 2046, 2047][next() as usize % 10];
            let spread = [1, 10, 27, 28, 29, 30, 45, 90, 2047][next() as usize % 9];
            let full = next() % 2 == 0;
            let xs: Vec<f64> = (0..len).map(|_| {
                let exp = u64::saturating_sub(top, next() % spread);
                let (sign, mantissa) = (next() << 63, if full { !0 } else { next() });
                f64::from_bits(sign | exp << 52 | mantissa & ((1 << 52) - 1))
            }).collect();
            let mut want = ExactSum::new();
            xs.iter().for_each(|x| want.add(*x));
            let got = split_sum(&xs, SimdLevel::detect());
            assert_eq!(got.map(|p| p.map(f64::to_bits)), split_sum(&xs, SimdLevel::Portable).map(|p| p.map(f64::to_bits)));
            match got {
                Some(parts) => {
                    offered += 1;
                    let mut sum = ExactSum::new();
                    parts.into_iter().for_each(|x| sum.add(x));
                    assert_eq!(sum.finish().to_bits(), want.finish().to_bits(), "case {case}: {xs:?}");
                }
                None => {
                    refused += 1;
                    assert!(len > 0 && (spread > 28 || !(224..=1922).contains(&top)), "case {case}");
                }
            }
        }
        assert!(offered > 1500 && refused > 1000, "{offered} {refused}");
    }

    #[test]
    fn simd_matches_portable() {
        let simd = SimdLevel::detect();
        let mut s = 7u64;
        let mut next = || {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            s ^ (s >> 31)
        };
        let ints = [0, 1, -1, i64::MAX, i64::MIN, 42];
        let floats = [0.0, -0.0, 1.5, f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
        for len in [0, 1, 3, 4, 63, 64, 65, 127, 128, 200, 2048] {
            let a: Vec<i64> = (0..len).map(|_| {
                let r = next();
                if r % 3 == 0 { ints[(r >> 8) as usize % ints.len()] } else { r as i64 }
            }).collect();
            let f: Vec<f64> = (0..len).map(|_| floats[(next() >> 8) as usize % floats.len()]).collect();
            for &op in CmpOp::ALL {
                for c in ints {
                    assert_eq!(cmp_i64_const(op, &a, c, simd), cmp_i64_const(op, &a, c, SimdLevel::Portable));
                }
                for c in floats {
                    assert_eq!(cmp_f64_const(op, &f, c, simd), cmp_f64_const(op, &f, c, SimdLevel::Portable));
                }
            }
            let m = pack(len, |_| next() & 256 != 0);
            for m in [m, pack(len, |_| true), pack(len, |_| false)] {
                assert_eq!(sum_i64(&a, &m, simd), sum_i64(&a, &m, SimdLevel::Portable));
            }
        }
    }
}
