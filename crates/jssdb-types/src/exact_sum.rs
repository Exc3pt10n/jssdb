//! Order-independent, correctly rounded summation of f64.
//!
//! Floating-point addition is not associative, so a naive SUM changes when rows
//! are reordered, batched, parallelised or re-laid-out. JQIR defines SUM(f64) as
//! the exact real sum rounded once (nearest, ties to even). The technique is a
//! superaccumulator, after R. Neal, "Fast exact summation using small and large
//! superaccumulators" (2015).

const CHUNKS: usize = 70;
/// Each add contributes < 2^32 per chunk; normalise long before i64 overflows.
const MAX_PENDING: u32 = 1 << 29;

/// Small accumulator: value = sum(chunk[i] * 2^(32 i - 1074)). 
#[derive(Clone)]
pub struct ExactSum {
    chunks: [i64; CHUNKS],
    pending: u32,
    nan: bool,
    pos_inf: bool,
    neg_inf: bool,
}

impl Default for ExactSum {
    fn default() -> Self {
        ExactSum { chunks: [0; CHUNKS], pending: 0, nan: false, pos_inf: false, neg_inf: false }
    }
}

impl ExactSum {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn add(&mut self, x: f64) {
        let bits = x.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as usize;
        if exp == 0x7ff {
            self.add_special(x);
            return;
        }
        let frac = bits & ((1 << 52) - 1);
        let mant = if exp == 0 { frac } else { frac | (1 << 52) };
        // `add_scaled` for one value: always three chunks, without loop or branch.
        let pos = exp.max(1) - 1;
        let mag = u128::from(mant) << (pos % 32);
        let sign = (bits as i64) >> 63;
        let chunks = &mut self.chunks[pos / 32..pos / 32 + 3];
        for (i, c) in chunks.iter_mut().enumerate() {
            *c += (i64::from((mag >> (32 * i)) as u32) ^ sign) - sign;
        }
        self.pending += 1;
        if self.pending >= MAX_PENDING {
            self.normalise();
        }
    }

    fn add_special(&mut self, x: f64) {
        if x.is_nan() {
            self.nan = true;
        } else if x > 0.0 {
            self.pos_inf = true;
        } else {
            self.neg_inf = true;
        }
    }

    /// Add v * 2^(pos - 1074). Requires |v| < 2^96 and pos <= 2045.
    #[inline]
    pub fn add_scaled(&mut self, v: i128, pos: usize) {
        let (idx, shift) = (pos / 32, pos % 32);
        let mut mag = v.unsigned_abs() << shift;
        let sign = if v < 0 { -1 } else { 1 };
        let mut i = idx;
        while mag != 0 {
            self.chunks[i] += sign * (mag as u32 as i64);
            mag >>= 32;
            i += 1;
        }
        self.pending += 1;
        if self.pending >= MAX_PENDING {
            self.normalise();
        }
    }

    /// Propagate carries: chunks 0..top land in [0, 2^32), the top keeps the sign.
    fn normalise(&mut self) {
        let mut carry = 0i64;
        for c in &mut self.chunks[..CHUNKS - 1] {
            let t = *c + carry;
            *c = t & 0xffff_ffff;
            carry = t >> 32;
        }
        self.chunks[CHUNKS - 1] += carry;
        self.pending = 1;
    }

    pub fn merge(&mut self, other: &ExactSum) {
        let mut o = other.clone();
        o.normalise();
        self.normalise();
        for (a, b) in self.chunks.iter_mut().zip(o.chunks) {
            *a += b;
        }
        self.pending = 2;
        self.nan |= o.nan;
        self.pos_inf |= o.pos_inf;
        self.neg_inf |= o.neg_inf;
    }

    /// The correctly rounded sum. An exact zero is +0.0; NaN is canonical.
    pub fn finish(&self) -> f64 {
        if self.nan || (self.pos_inf && self.neg_inf) {
            return f64::NAN;
        }
        if self.pos_inf {
            return f64::INFINITY;
        }
        if self.neg_inf {
            return f64::NEG_INFINITY;
        }
        let mut s = self.clone();
        s.normalise();
        let negative = s.chunks[CHUNKS - 1] < 0;
        if negative {
            for c in &mut s.chunks {
                *c = -*c;
            }
            s.normalise();
        }
        let Some(top) = s.chunks.iter().rposition(|c| *c != 0) else { return 0.0 };
        // Highest set bit, counted in units of 2^-1074.
        let high = top * 32 + (63 - s.chunks[top].leading_zeros() as usize);
        let bit = |i: usize| (s.chunks[i / 32] >> (i % 32)) as u64 & 1;
        let magnitude = if high <= 52 {
            // Subnormal or smallest normal binade: the integer is the bit pattern.
            f64::from_bits((s.chunks[1] as u64) << 32 | s.chunks[0] as u64)
        } else {
            let low = high - 52;
            let mant = (low..=high).rev().fold(0u64, |m, i| m << 1 | bit(i));
            let guard = bit(low - 1) == 1;
            let sticky = (0..low - 1).any(|i| bit(i) == 1);
            let up = u64::from(guard && (sticky || mant & 1 == 1));
            let field = (low + 1) as u64;
            if field >= 0x7ff {
                f64::INFINITY
            } else {
                // A mantissa carry correctly rolls into the exponent field.
                f64::from_bits((field << 52) + (mant - (1 << 52)) + up)
            }
        };
        if negative { -magnitude } else { magnitude }
    }
}

/// Accumulator with one wide bin per exponent: less work per value than
/// `ExactSum` but 128 KiB of state, so it only suits ungrouped aggregation.
/// Bins are i128 and need no overflow checks below 2^43 rows.
pub struct BinnedSum {
    /// Four lanes per exponent. Consecutive values often share an exponent;
    /// spreading them avoids waiting for the previous store to the same bin.
    bins: Box<[[i128; 4]; 2048]>,
}

impl Default for BinnedSum {
    fn default() -> Self {
        BinnedSum { bins: Box::new([[0; 4]; 2048]) }
    }
}

impl BinnedSum {
    /// Any `lane` is correct; pass a running index for speed.
    #[inline(always)]
    pub fn add(&mut self, x: f64, lane: usize) {
        let bits = x.to_bits();
        let exp = ((bits >> 52) & 0x7ff) as usize;
        let mant = ((bits & ((1 << 52) - 1)) | (u64::from(exp != 0) << 52)) as i64;
        let sign = (bits as i64) >> 63;
        // Bin 2047 is garbage for inf/NaN; callers route those to `add_special`.
        self.bins[exp][lane % 4] += i128::from((mant ^ sign) - sign);
    }

    /// The raw bins, for generated code that inlines `add`: the lanes of bin
    /// `e` add up to the signed mantissas of all values whose exponent field is `e`.
    pub fn bins_mut(&mut self) -> &mut [[i128; 4]; 2048] {
        &mut self.bins
    }

    /// Drain into `out`. Bin 2047 must never have been touched.
    pub fn drain_into(&mut self, out: &mut ExactSum) {
        for (exp, lanes) in self.bins.iter_mut().enumerate() {
            let b: i128 = lanes.iter().sum();
            if b != 0 {
                debug_assert!(exp != 2047);
                out.add_scaled(b, exp.max(1) - 1);
            }
            *lanes = [0; 4];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(xs: &[f64]) -> f64 {
        let (mut a, mut b, mut out) = (ExactSum::new(), BinnedSum::default(), ExactSum::new());
        for (i, &x) in xs.iter().enumerate() {
            a.add(x);
            if x.is_finite() { b.add(x, i) } else { out.add(x) }
        }
        b.drain_into(&mut out);
        let (r, s) = (a.finish(), out.finish());
        assert_eq!(r.to_bits(), s.to_bits(), "accumulators disagree on {xs:?}");
        r
    }

    #[test]
    fn known_values() {
        assert_eq!(both(&[]).to_bits(), 0);
        assert_eq!(both(&[-0.0]).to_bits(), 0);
        assert_eq!(both(&[1e100, 1.0, -1e100]), 1.0);
        assert_eq!(both(&[0.1; 10]), 1.0);
        assert_eq!(both(&[f64::MAX, f64::MAX]), f64::INFINITY);
        assert_eq!(both(&[f64::MAX, f64::MAX, -f64::MAX]), f64::MAX);
        assert_eq!(both(&[f64::MIN, f64::MIN]), f64::NEG_INFINITY);
        let tiny = f64::from_bits(1);
        assert_eq!(both(&[tiny, tiny]), f64::from_bits(2));
        assert_eq!(both(&[f64::MIN_POSITIVE, -tiny]), f64::from_bits((1 << 52) - 1));
        // Ties to even, and a sticky bit far below the guard bit.
        assert_eq!(both(&[1.0, f64::EPSILON / 2.0]), 1.0);
        assert_eq!(both(&[1.0, f64::EPSILON / 2.0, tiny]), 1.0 + f64::EPSILON);
        assert!(both(&[f64::INFINITY, f64::NEG_INFINITY]).is_nan());
        assert_eq!(both(&[f64::INFINITY, 1.0]), f64::INFINITY);
        assert!(both(&[f64::NAN, 1.0]).is_nan());
    }

    #[test]
    fn single_values_round_trip() {
        let mut s = 1u64;
        for _ in 0..200_000 {
            s = s.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let x = f64::from_bits(s ^ (s >> 29));
            if x.is_finite() && x != 0.0 {
                let mut a = ExactSum::new();
                a.add(x);
                assert_eq!(a.finish().to_bits(), x.to_bits());
            }
        }
    }

    /// Expected values come from CPython's `math.fsum`, an independent
    /// correctly rounded implementation (see benchmarks/gen_fsum_vectors.py).
    #[test]
    fn matches_python_fsum() {
        let text = include_str!("../tests/fsum_vectors.txt");
        let mut cases = 0;
        for line in text.lines() {
            let v: Vec<f64> = line
                .split(' ')
                .map(|h| f64::from_bits(u64::from_str_radix(h, 16).unwrap()))
                .collect();
            let (want, xs) = v.split_first().unwrap();
            assert_eq!(both(xs).to_bits(), want.to_bits());
            let mut rev = xs.to_vec();
            rev.reverse();
            assert_eq!(both(&rev).to_bits(), want.to_bits());
            let (l, r) = xs.split_at(xs.len() / 3);
            let (mut a, mut b) = (ExactSum::new(), ExactSum::new());
            l.iter().for_each(|x| a.add(*x));
            r.iter().for_each(|x| b.add(*x));
            a.merge(&b);
            assert_eq!(a.finish().to_bits(), want.to_bits());
            cases += 1;
        }
        assert_eq!(cases, 600);
    }
}
