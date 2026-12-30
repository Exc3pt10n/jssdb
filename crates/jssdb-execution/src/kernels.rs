//! Tight loops over one batch. Each has a portable version; some have an AVX2
//! version chosen at runtime. Masks are bitmaps with one u64 per 64 rows.
//!
//! This is the only module containing `unsafe`. Each AVX2 function requires that
//! the CPU supports AVX2 (guaranteed by `SimdLevel::detect`) and stays inside the
//! slices it is given through `chunks_exact`.

use crate::SimdLevel;
use jssdb_jqir::CmpOp;
use jssdb_types::{BinnedSum, ExactSum, cmp_f64};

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

pub fn sum_f64(a: &[f64], mask: &[u64], bins: &mut BinnedSum, special: &mut ExactSum) {
    for_each_set(mask, |i| {
        let x = a[i];
        if x.is_finite() { bins.add(x, i) } else { special.add(x) }
    });
}

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::*;
    use std::arch::x86_64::*;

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
