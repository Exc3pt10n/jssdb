//! How far numbers are from their mean: the squared distances, added up, exactly and then rounded once.
//!
//! With the sum S and the sum of squares Q of n numbers that is Q - S²/n. In floating point most digits can cancel
//! there, so both sums are kept as integers in a common unit and nothing is lost. The result therefore depends
//! neither on the order of the numbers nor on how they were divided among threads.

/// For numbers whose exponents are not further apart than `SPAN`. Others need `WideMoments`.
#[derive(Clone, Debug)]
pub struct Moments {
    n: u64,
    /// In units of 2^unit, as two's complement with the lowest digits first.
    sum: [u64; 3],
    /// In units of 2^(2 unit).
    squares: [u64; 5],
    /// The exponent of all numbers is at least `unit` and at most `top`.
    unit: i32,
    top: i32,
}

/// With 54 bits of a number and its sign, `sum` then has more than 2^64 times what one of them needs, and `squares` too.
const SPAN: i32 = 72;
/// Numbers that are a little smaller than the first one then change nothing.
const SLACK: i32 = 12;
const LEAST: i32 = -1074;

impl Default for Moments {
    fn default() -> Self {
        // No number that is not 0 has been added as long as `unit` is above `top`.
        Moments { n: 0, sum: [0; 3], squares: [0; 5], unit: 0, top: i32::MIN }
    }
}

/// A finite number is the first one times 2 to the power of the second.
#[inline(always)]
fn parts(x: f64) -> (i64, i32) {
    let bits = x.to_bits();
    let exp = (bits >> 52 & 0x7ff) as i32;
    let frac = (bits & ((1 << 52) - 1)) as i64;
    let sign = (bits as i64) >> 63;
    let m = if exp == 0 { frac } else { frac | 1 << 52 };
    ((m ^ sign) - sign, exp.max(1) + LEAST - 1)
}

/// Add `more` at a place of `to` and carry on from there.
#[inline(always)]
fn add_at<const N: usize>(to: &mut [u64], at: usize, more: [u64; N]) {
    let (low, high) = to[at..].split_at_mut(N);
    let mut carry = false;
    for (t, m) in low.iter_mut().zip(more) {
        (*t, carry) = t.carrying_add(m, carry);
    }
    for t in high {
        if !carry {
            break;
        }
        (*t, carry) = t.overflowing_add(1);
    }
}

fn shift_up(v: &mut [u64], by: u32) {
    let (whole, bits) = ((by / 64) as usize, by % 64);
    for i in (0..v.len()).rev() {
        let digit = |i: Option<usize>| i.map_or(0, |i| v[i]);
        let (this, below) = (digit(i.checked_sub(whole)), digit(i.checked_sub(whole + 1)));
        v[i] = if bits == 0 { this } else { this << bits | below >> (64 - bits) };
    }
}

impl Moments {
    /// How many numbers there are.
    pub fn count(&self) -> u64 {
        self.n
    }

    /// Changes nothing and says `false` if the numbers then are too different, or if `x` is not finite.
    #[inline]
    pub fn add(&mut self, x: f64) -> bool {
        if !x.is_finite() {
            return false;
        }
        let (m, e) = parts(x);
        if (e < self.unit || e > self.top) && m != 0 && !self.cover(e, e) {
            return false;
        }
        self.n += 1;
        if m != 0 {
            self.put(m, (e - self.unit) as u32);
        }
        true
    }

    /// The same for an integer, if nothing but integers is ever added.
    #[inline]
    pub fn add_int(&mut self, x: i64) {
        self.top = 0;
        self.n += 1;
        self.put(x, 0);
    }

    #[inline(always)]
    fn put(&mut self, m: i64, up: u32) {
        let v = i128::from(m) << up;
        add_at(&mut self.sum, 0, [v as u64, (v >> 64) as u64, (v >> 127) as u64]);
        let size = u128::from(m.unsigned_abs());
        let square = size * size;
        let (whole, bits) = ((2 * up / 64) as usize, 2 * up % 64);
        let (low, high) = (square as u64, (square >> 64) as u64);
        // In two steps, because shifting by 64 is none.
        add_at(&mut self.squares, whole, [low << bits, high << bits | low >> 1 >> (63 - bits), high >> 1 >> (63 - bits)]);
    }

    /// Choose the unit so that exponents from `low` to `high`, which are not too different by themselves, fit, too.
    #[cold]
    fn cover(&mut self, low: i32, high: i32) -> bool {
        if self.unit > self.top {
            (self.unit, self.top) = ((low - SLACK).max(high - SPAN).max(LEAST), high);
            return true;
        }
        let (unit, top) = (self.unit.min(low), self.top.max(high));
        if top - unit > SPAN {
            return false;
        }
        // Leave some room again, if there is any.
        let unit = if unit < self.unit { (unit - SLACK).max(top - SPAN).max(LEAST) } else { unit };
        let by = (self.unit - unit) as u32;
        if by > 0 {
            shift_up(&mut self.sum, by);
            shift_up(&mut self.squares, 2 * by);
        }
        (self.unit, self.top) = (unit, top);
        true
    }

    /// Changes nothing and says `false` if the numbers of both are too different.
    pub fn merge(&mut self, other: &Moments) -> bool {
        if other.unit > other.top {
            self.n += other.n;
            return true;
        }
        if self.unit > self.top {
            // With the same unit, so that integers keep theirs.
            *self = Moments { n: self.n + other.n, ..other.clone() };
            return true;
        }
        if (other.unit < self.unit || other.top > self.top) && !self.cover(other.unit, other.top) {
            return false;
        }
        let (mut sum, mut squares) = (other.sum, other.squares);
        // The unit of the other one is not below this one now.
        let by = (other.unit - self.unit) as u32;
        shift_up(&mut sum, by);
        shift_up(&mut squares, 2 * by);
        add_at(&mut self.sum, 0, sum);
        add_at(&mut self.squares, 0, squares);
        self.n += other.n;
        true
    }

    /// `None` without numbers.
    pub fn finish(&self) -> Option<f64> {
        let mut sum = self.sum;
        if sum[2] >> 63 != 0 {
            negate(&mut sum);
        }
        (self.n > 0).then(|| distances::<7>(self.n, &sum, &self.squares, self.unit))
    }
}

fn negate(v: &mut [u64]) {
    let mut carry = true;
    for d in v {
        (*d, carry) = (!*d).overflowing_add(u64::from(carry));
    }
}

/// n Q - S², divided by n. `N` digits must be enough for n Q.
fn distances<const N: usize>(n: u64, sum: &[u64], squares: &[u64], unit: i32) -> f64 {
    let mut all = [0u64; N];
    let mut carry = 0;
    for (i, a) in all.iter_mut().enumerate() {
        (*a, carry) = squares.get(i).copied().unwrap_or(0).carrying_mul(n, carry);
    }
    let used = |v: &[u64]| v.iter().rposition(|d| *d != 0).map_or(0, |i| i + 1);
    let sum = &sum[..used(sum)];
    for (i, a) in sum.iter().enumerate() {
        // Subtract one digit times all of them.
        let (mut carry, mut borrow) = (0, false);
        for (j, o) in all[i..].iter_mut().enumerate() {
            let product;
            (product, carry) = match sum.get(j) {
                Some(b) => a.carrying_mul(*b, carry),
                None if carry == 0 && !borrow => break,
                None => (carry, 0),
            };
            (*o, borrow) = o.borrowing_sub(product, borrow);
        }
    }
    quotient(&all, n, 2 * unit)
}

/// v / n times 2^exp, rounded to nearest, ties to even.
fn quotient(v: &[u64], n: u64, exp: i32) -> f64 {
    let Some(high) = v.iter().rposition(|d| *d != 0) else { return 0.0 };
    // The highest 128 bits and whether there is anything below.
    let digit = |i: Option<usize>| i.map_or(0, |i| v[i]);
    let (a, b, c) = (v[high], digit(high.checked_sub(1)), digit(high.checked_sub(2)));
    let free = a.leading_zeros();
    let mut head = (u128::from(a) << 64 | u128::from(b)) << free;
    let mut rest = c;
    if free > 0 {
        head |= u128::from(c >> (64 - free));
        rest = c << free;
    }
    let sticky = rest != 0 || v[..high.saturating_sub(2)].iter().any(|d| *d != 0);
    let exp = exp + 64 * (high as i32 - 1) - free as i32;
    let q = head / u128::from(n);
    // Dividing once more would take as long again.
    let sticky = sticky || q * u128::from(n) != head;
    // At least 64 bits, since n has at most 64.
    let bits = 128 - q.leading_zeros() as i32;
    let order = bits - 1 + exp;
    if order > 1023 {
        return f64::INFINITY;
    }
    // Below the normal numbers the last place stays the same.
    let drop = (bits - 53).max(LEAST - exp);
    if drop > bits {
        return 0.0;
    }
    let kept = if drop == 128 { 0 } else { (q >> drop) as u64 };
    let half = q >> (drop - 1) & 1 == 1;
    let below = sticky || q & ((1 << (drop - 1)) - 1) != 0;
    let up = u64::from(half && (below || kept & 1 == 1));
    // A carry rolls into the exponent.
    f64::from_bits(if order < -1022 { kept } else { ((order + 1022) as u64) << 52 } + if order < -1022 { 0 } else { kept } + up)
}

/// Bits per digit of a `Long`, whose digits have room for many carries.
const DIGIT: usize = 32;
const MANY: u32 = 1 << 29;

/// An integer of so many digits, which can be negative for the time being.
#[derive(Clone, Debug)]
struct Long<const N: usize> {
    digits: [i64; N],
    pending: u32,
}

impl<const N: usize> Long<N> {
    fn new() -> Self {
        Long { digits: [0; N], pending: 0 }
    }

    fn settle(&mut self) {
        let mut carry = 0;
        for d in &mut self.digits[..N - 1] {
            let v = *d + carry;
            *d = v & 0xffff_ffff;
            carry = v >> DIGIT;
        }
        self.digits[N - 1] += carry;
        self.pending = 1;
    }

    /// Add v times 2^at.
    fn add(&mut self, v: &[u64], at: usize, negative: bool) {
        let (mut i, bits) = (at / DIGIT, at % DIGIT);
        let mut carry = 0u64;
        for half in v.iter().flat_map(|d| [d & 0xffff_ffff, d >> DIGIT]).chain([0]) {
            let here = half << bits | carry;
            carry = here >> DIGIT;
            let here = (here & 0xffff_ffff) as i64;
            if here != 0 {
                self.digits[i] += if negative { -here } else { here };
            }
            i += 1;
        }
        self.pending += 1;
        if self.pending >= MANY {
            self.settle();
        }
    }

    fn merge(&mut self, other: &Self) {
        let mut other = other.clone();
        other.settle();
        self.settle();
        self.digits.iter_mut().zip(other.digits).for_each(|(a, b)| *a += b);
        self.pending = 2;
    }

    /// Without the sign, and two digits in one.
    fn size(&self) -> Vec<u64> {
        let mut v = self.clone();
        v.settle();
        if v.digits[N - 1] < 0 {
            v.digits.iter_mut().for_each(|d| *d = -*d);
            v.settle();
        }
        v.digits.chunks(2).map(|d| d[0] as u64 | d.get(1).map_or(0, |h| (*h as u64) << DIGIT)).collect()
    }
}

/// For any numbers. Takes much more memory.
#[derive(Clone, Debug)]
pub struct WideMoments {
    n: u64,
    /// In units of 2^-1074 and of its square.
    sum: Long<70>,
    squares: Long<140>,
    /// Whether one of them is not finite.
    odd: bool,
}

impl Default for WideMoments {
    fn default() -> Self {
        WideMoments { n: 0, sum: Long::new(), squares: Long::new(), odd: false }
    }
}

impl WideMoments {
    pub fn count(&self) -> u64 {
        self.n
    }

    pub fn add(&mut self, x: f64) {
        self.n += 1;
        if x.is_finite() {
            let (m, e) = parts(x);
            self.put(m, e);
        } else {
            self.odd = true;
        }
    }

    pub fn add_int(&mut self, x: i64) {
        self.n += 1;
        self.put(x, 0);
    }

    fn put(&mut self, m: i64, e: i32) {
        let at = (e - LEAST) as usize;
        let size = m.unsigned_abs();
        let square = u128::from(size) * u128::from(size);
        self.sum.add(&[size], at, m < 0);
        self.squares.add(&[square as u64, (square >> 64) as u64], 2 * at, false);
    }

    pub fn merge(&mut self, other: &WideMoments) {
        self.n += other.n;
        self.odd |= other.odd;
        self.sum.merge(&other.sum);
        self.squares.merge(&other.squares);
    }

    pub fn merge_narrow(&mut self, other: &Moments) {
        self.n += other.n;
        if other.unit <= other.top {
            let at = (other.unit - LEAST) as usize;
            let (mut sum, negative) = (other.sum, other.sum[2] >> 63 != 0);
            if negative {
                negate(&mut sum);
            }
            self.sum.add(&sum, at, negative);
            self.squares.add(&other.squares, 2 * at, false);
        }
    }

    /// `None` without numbers, NaN if one of them is not finite.
    pub fn finish(&self) -> Option<f64> {
        match self.n {
            0 => None,
            _ if self.odd => Some(f64::NAN),
            n => Some(distances::<72>(n, &self.sum.size(), &self.squares.size(), LEAST)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The numbers in one piece and in several, in the small form as long as that is possible.
    fn all_ways(values: &[f64]) -> f64 {
        let mut wide = WideMoments::default();
        values.iter().for_each(|x| wide.add(*x));
        let want = wide.finish().unwrap();
        for cut in [0, values.len() / 3, values.len()] {
            let of = |values: &[f64]| {
                let (mut narrow, mut wide) = (Moments::default(), WideMoments::default());
                let mut stopped = false;
                for x in values {
                    stopped = stopped || !narrow.add(*x);
                    if stopped {
                        wide.add(*x);
                    }
                }
                (narrow, wide)
            };
            let (left, right) = values.split_at(cut);
            let ((mut a, mut w), (b, v)) = (of(left), of(right));
            if !a.merge(&b) {
                w.merge_narrow(&b);
            }
            w.merge(&v);
            if w.count() == 0 {
                assert_eq!(a.finish().unwrap().to_bits(), want.to_bits(), "{values:?} cut at {cut}");
            }
            w.merge_narrow(&a);
            assert_eq!(w.finish().unwrap().to_bits(), want.to_bits(), "{values:?} cut at {cut}");
        }
        want
    }

    #[test]
    fn known_results() {
        assert_eq!(all_ways(&[2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0]), 32.0);
        assert_eq!(all_ways(&[1.0, 2.0]), 0.5);
        assert_eq!(all_ways(&[0.1; 7]), 0.0);
        assert_eq!(all_ways(&[0.0, -0.0]), 0.0);
        // A third, rounded: 1, 1 and 2 have the mean 4/3.
        assert_eq!(all_ways(&[1.0, 1.0, 2.0]), 2.0 / 3.0);
        assert_eq!(all_ways(&[1e16, 1e16 + 2.0]), 2.0);
        assert_eq!(all_ways(&[-1e300, 1e300]), f64::INFINITY);
        assert_eq!(all_ways(&[1e300, 1e300]), 0.0);
        assert_eq!(all_ways(&[5e-324, 0.0]), 0.0);
        // Half of (2^-537)², the smallest number there is, and half of that, a tie.
        assert_eq!(all_ways(&[2f64.powi(-536), 0.0]), 2f64.powi(-1073));
        assert_eq!(all_ways(&[2f64.powi(-537), 0.0]), 0.0);
        assert_eq!(all_ways(&[3.0 * 2f64.powi(-537), 0.0]), 2f64.powi(-1072));
        assert!(all_ways(&[f64::INFINITY, 1.0]).is_nan() && all_ways(&[f64::NAN]).is_nan());
        assert_eq!((Moments::default().finish(), WideMoments::default().finish()), (None, None));
    }

    #[test]
    fn integers_of_any_size() {
        for values in [vec![i64::MIN, i64::MAX], vec![i64::MIN; 9], vec![1, 2, 4], vec![i64::MAX, i64::MAX - 1, 0], vec![7]] {
            let (mut narrow, mut wide, mut rest) = (Moments::default(), WideMoments::default(), Moments::default());
            for (i, x) in values.iter().enumerate() {
                if i % 2 == 0 { &mut narrow } else { &mut rest }.add_int(*x);
                wide.add_int(*x);
            }
            let mut all = Moments::default();
            assert!(all.merge(&narrow) && all.merge(&rest));
            assert_eq!(all.finish(), wide.finish(), "{values:?}");
            all.add_int(5);
            wide.add_int(5);
            assert_eq!(all.finish(), wide.finish(), "{values:?} and 5");
        }
        let mut m = Moments::default();
        [i64::MIN, i64::MAX].iter().for_each(|x| m.add_int(*x));
        // (2^64 - 1)² / 2
        assert_eq!(m.finish(), Some(2f64.powi(127)));
    }

    #[test]
    fn the_small_form_is_as_exact_as_the_large_one() {
        let mut seed = 1u64;
        let mut next = || {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            seed ^ seed >> 29
        };
        for case in 0..20_000 {
            let n = next() as usize % 12 + 1;
            let base = next() % 1900;
            let values: Vec<f64> = (0..n).map(|_| match case % 5 {
                0 => (next() % 100_000) as f64 / 100.0 - 300.0,
                1 => f64::from_bits(next()),
                // Of similar sizes, more or less.
                2 => f64::from_bits(next() & !(0x7ff << 52) | (base + next() % 73) << 52),
                3 => f64::from_bits(next() & !(0x7ff << 52) | (base + next() % 90) << 52),
                _ => f64::from_bits(((next() % 3) << 62) | (next() % 9)),
            }).collect();
            all_ways(&values);
        }
    }
}
