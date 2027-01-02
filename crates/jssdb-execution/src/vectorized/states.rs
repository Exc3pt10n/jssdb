//! What an aggregate keeps for each group.

use super::bestby::BestBy;
use super::longs::LongSums;
use super::values::Values;
use super::*;
use crate::memory::heap;
use std::collections::HashMap;

/// Per-aggregate state, indexed by group id.
pub(super) enum GroupState {
    Count(Vec<i64>),
    SumInt(IntSums),
    SumFloat(FloatSums),
    /// Least or greatest number so far, for floats as `order_key`, and whether there is one.
    BestNumber { func: AggFunc, float: bool, best: Vec<i64>, some: Vec<bool> },
    /// With the bytes of all texts.
    Best(AggFunc, Vec<Value>, usize),
    Squares(Squares),
    Values(Values),
    Longs(LongSums),
    BestBy(BestBy),
}

/// Distances from the mean. Nearly all numbers of a group are similar enough for the small form, and the rest is stored apart.
#[derive(Default)]
pub(super) struct Squares {
    groups: Vec<Moments>,
    others: HashMap<u32, Box<WideMoments>>,
}

impl Squares {
    #[inline]
    fn add(&mut self, g: usize, x: f64) {
        if !self.groups[g].add(x) {
            self.other(g).add(x);
        }
    }

    #[cold]
    fn other(&mut self, g: usize) -> &mut WideMoments {
        self.others.entry(g as u32).or_default()
    }

    fn merge(&mut self, id: usize, other: &Squares, g: usize) {
        if !self.groups[id].merge(&other.groups[g]) {
            self.other(id).merge_narrow(&other.groups[g]);
        }
        if let Some(o) = other.others.get(&(g as u32)) {
            self.other(id).merge(o);
        }
    }

    fn get(&self, g: usize) -> Option<f64> {
        let all = self.others.get(&(g as u32)).map(|o| {
            let mut all = o.clone();
            all.merge_narrow(&self.groups[g]);
            all.finish()
        });
        all.unwrap_or_else(|| self.groups[g].finish())
    }
}

/// Exact sums of integers. Nearly all fit 64 bits, so the rest is stored apart.
#[derive(Default)]
pub(super) struct IntSums {
    low: Vec<i64>,
    /// Multiples of 2^64 to add to `low`. Empty until a sum first leaves its range.
    carry: Vec<i64>,
    /// Whether there was a value.
    some: Vec<bool>,
}

impl IntSums {
    #[inline]
    pub(super) fn add(&mut self, g: usize, x: i64) {
        let (sum, over) = self.low[g].overflowing_add(x);
        self.low[g] = sum;
        self.some[g] = true;
        if over {
            self.carry(g, if x > 0 { 1 } else { -1 });
        }
    }

    #[cold]
    fn carry(&mut self, g: usize, n: i64) {
        self.carry.resize(self.low.len(), 0);
        self.carry[g] += n;
    }
}

/// Exact sums per group. Two numbers hold nearly every one of them, and the rest is stored apart. While there are few
/// groups, values are first collected per group, because a full buffer is much cheaper to add than single values.
pub(super) struct FloatSums {
    /// The sum of the two is exact. The first is NaN if the group is in `large`.
    pairs: Vec<(f64, f64)>,
    /// Whether there was a value.
    pub(super) some: Vec<bool>,
    /// Sums with more digits than a pair holds, and those of NaN and infinity.
    large: HashMap<u32, Box<ExactSum>>,
    /// `PENDING` slots per group and how many are filled. Empty once unused.
    pending: Vec<f64>,
    filled: Vec<usize>,
    simd: SimdLevel,
}

const PENDING: usize = 512;
const MAX_PENDING_GROUPS: usize = 64;

/// The rounded sum and what rounding lost, which is exact unless the sum is not finite (Knuth, The Art of Computer
/// Programming, volume 2, 4.2.2).
#[inline(always)]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let sum = a + b;
    let part = sum - a;
    (sum, (a - (sum - part)) + (b - part))
}

impl FloatSums {
    fn new(simd: SimdLevel) -> Self {
        FloatSums { pairs: vec![], some: vec![], large: HashMap::new(), pending: vec![], filled: vec![], simd }
    }

    fn push(&mut self) {
        self.pairs.push((0.0, 0.0));
        self.some.push(false);
        if self.pairs.len() <= MAX_PENDING_GROUPS {
            self.pending.resize(self.pairs.len() * PENDING, 0.0);
            self.filled.push(0);
        } else if !self.filled.is_empty() {
            self.settle();
            (self.pending, self.filled) = (vec![], vec![]);
        }
    }

    #[inline]
    fn add(&mut self, g: usize, x: f64) {
        self.some[g] = true;
        let Some(n) = self.filled.get_mut(g) else { return self.put(g, x) };
        self.pending[g * PENDING + *n] = x;
        *n += 1;
        if *n == PENDING {
            self.flush(g);
        }
    }

    #[inline]
    pub(super) fn put(&mut self, g: usize, x: f64) {
        let pair = &mut self.pairs[g];
        let (high, lost) = two_sum(pair.0, x);
        let (low, lost) = two_sum(pair.1, lost);
        // NaN is not equal to anything, so it ends up there, too.
        if lost == 0.0 {
            *pair = (high, low);
        } else {
            self.large(g).add(x);
        }
    }

    /// Where the group is if its pair does not hold the sum.
    #[cold]
    fn large(&mut self, g: usize) -> &mut ExactSum {
        let pair = &mut self.pairs[g];
        self.large.entry(g as u32).or_insert_with(|| {
            let mut s = Box::new(ExactSum::new());
            s.add(pair.0);
            s.add(pair.1);
            *pair = (f64::NAN, 0.0);
            s
        })
    }

    fn flush(&mut self, g: usize) {
        let n = std::mem::take(&mut self.filled[g]);
        let values = &self.pending[g * PENDING..][..n];
        match k::split_sum(values, self.simd) {
            Some(parts) => parts.into_iter().for_each(|x| self.put(g, x)),
            None => (g * PENDING..g * PENDING + n).for_each(|i| self.put(g, self.pending[i])),
        }
    }

    /// Empty the buffers; needed before sums are read.
    pub(super) fn settle(&mut self) {
        (0..self.filled.len()).for_each(|g| self.flush(g));
    }

    fn merge(&mut self, id: usize, other: &FloatSums, g: usize) {
        debug_assert!(other.filled.iter().all(|n| *n == 0), "settled first");
        self.some[id] |= other.some[g];
        let (high, low) = other.pairs[g];
        if high.is_nan() {
            self.large(id).merge(&other.large[&(g as u32)]);
        } else {
            self.put(id, high);
            self.put(id, low);
        }
    }

    fn bytes(&self) -> usize {
        let large = self.large.len() * size_of::<ExactSum>() + self.large.capacity() * size_of::<(u32, usize)>();
        self.pairs.capacity() * size_of::<(f64, f64)>() + self.some.capacity() + self.pending.capacity() * 8 + large
    }

    /// Correctly rounded.
    fn get(&self, g: usize) -> f64 {
        let (high, low) = self.pairs[g];
        if high.is_nan() { self.large[&(g as u32)].finish() } else { high + low }
    }
}

impl GroupState {
    /// With the types of what it computes with.
    pub(super) fn new(a: &Aggregate, args: &[Option<DataType>], simd: SimdLevel) -> Self {
        let arg = args[0];
        let float = arg == Some(DataType::Float64);
        match a.func {
            AggFunc::Count => GroupState::Count(vec![]),
            AggFunc::Sum if float => GroupState::SumFloat(FloatSums::new(simd)),
            AggFunc::Sum => GroupState::SumInt(IntSums::default()),
            AggFunc::Squares => GroupState::Squares(Squares::default()),
            AggFunc::LongSum => GroupState::Longs(LongSums::default()),
            AggFunc::ArgMin | AggFunc::ArgMax => {
                GroupState::BestBy(BestBy::new(a.func, arg.expect("validated aggregate"), args[1].expect("validated aggregate")))
            }
            AggFunc::Quantile(share) => GroupState::Values(Values::new(share, float, true)),
            func if float || arg == Some(DataType::Int64) => {
                GroupState::BestNumber { func, float, best: vec![], some: vec![] }
            }
            func => GroupState::Best(func, vec![], 0),
        }
    }

    /// Bytes per group.
    pub(super) fn width(a: &Aggregate, args: &[Option<DataType>]) -> usize {
        if let [Some(value), Some(by)] = args {
            return BestBy::width(*value, *by);
        }
        match (a.func, args[0]) {
            (AggFunc::Count, _) => 8,
            (AggFunc::Sum, Some(DataType::Float64)) => size_of::<(f64, f64)>() + 1,
            (AggFunc::Squares, _) => size_of::<Moments>(),
            (AggFunc::LongSum, _) => LongSums::WIDTH,
            // As if each group had one value, since there are at least as many rows as groups.
            (AggFunc::Quantile(_), _) => Values::WIDTH,
            (_, Some(DataType::Utf8 | DataType::Bool)) => size_of::<Value>(),
            _ => 9,
        }
    }

    pub(super) fn push(&mut self) {
        match self {
            GroupState::Count(v) => v.push(0),
            GroupState::SumInt(s) => {
                s.low.push(0);
                s.some.push(false);
                if !s.carry.is_empty() {
                    s.carry.push(0);
                }
            }
            GroupState::BestNumber { func, best, some, .. } => {
                best.push(if *func == AggFunc::Min { i64::MAX } else { i64::MIN });
                some.push(false);
            }
            GroupState::SumFloat(s) => s.push(),
            GroupState::Best(_, v, _) => v.push(Value::Null),
            GroupState::Squares(s) => s.groups.push(Moments::default()),
            GroupState::Values(v) => v.push(),
            GroupState::Longs(s) => s.push(),
            GroupState::BestBy(s) => s.push(),
        }
    }

    pub(super) fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        match self {
            GroupState::Count(v) => reserve(v, groups, held),
            GroupState::SumInt(IntSums { low: v, some, .. }) | GroupState::BestNumber { best: v, some, .. } => {
                reserve(v, groups, held)?;
                reserve(some, groups, held)
            }
            GroupState::SumFloat(s) => {
                reserve(&mut s.pairs, groups, held)?;
                reserve(&mut s.some, groups, held)
            }
            GroupState::Best(_, v, _) => reserve(v, groups, held),
            GroupState::Squares(s) => reserve(&mut s.groups, groups, held),
            GroupState::Values(_) => Ok(()),
            GroupState::Longs(s) => s.reserve(groups, held),
            GroupState::BestBy(s) => s.reserve(groups, held),
        }
    }

    /// Before so many rows, for what keeps them.
    pub(super) fn reserve_rows(&mut self, rows: usize, held: &mut Held) -> Result<()> {
        if let GroupState::Values(v) = self { v.reserve(rows, held) } else { Ok(()) }
    }

    /// Needed before this is read or merged into another one.
    pub(super) fn settle(&mut self, held: &mut Held, cancel: &Cancel) -> Result<()> {
        match self {
            GroupState::SumFloat(s) => s.settle(),
            GroupState::Values(v) => v.settle(held, cancel)?,
            _ => {}
        }
        Ok(())
    }

    /// Memory held, including what is reserved.
    pub(super) fn bytes(&self) -> usize {
        fn array<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        match self {
            GroupState::Count(v) => array(v),
            GroupState::SumInt(s) => array(&s.low) + array(&s.carry) + array(&s.some),
            GroupState::BestNumber { best, some, .. } => array(best) + array(some),
            GroupState::SumFloat(s) => s.bytes(),
            GroupState::Best(_, v, text) => array(v) + text,
            GroupState::Squares(s) => array(&s.groups) + s.others.len() * (size_of::<WideMoments>() + 32),
            GroupState::Values(v) => v.bytes(),
            GroupState::Longs(s) => s.bytes(),
            GroupState::BestBy(s) => s.bytes(),
        }
    }

    /// With each of its arguments, and the rows in which none of them is NULL.
    pub(super) fn update(&mut self, args: &[Option<Vector>], live: &[u64], ids: &[u32]) -> Result<()> {
        let g = |i: usize| ids[i] as usize;
        if let (GroupState::BestBy(s), [Some(value), Some(by)]) = (&mut *self, args) {
            s.update(value, by, live, g);
            return Ok(());
        }
        let arg = args[0].as_ref();
        match (self, arg.map(|v| &v.data)) {
            (GroupState::Count(c), _) => k::for_each_set(live, |i| c[g(i)] += 1),
            (GroupState::SumInt(s), Some(d)) => match d {
                Data::I64(d) => k::for_each_set(live, |i| s.add(g(i), d[i])),
                Data::ConstI64(c) => k::for_each_set(live, |i| s.add(g(i), *c)),
                _ => unreachable!("validated aggregate"),
            },
            (GroupState::BestNumber { func, best, some, .. }, Some(d)) => {
                let least = *func == AggFunc::Min;
                let mut add = |i: usize, x: i64| {
                    let b = &mut best[g(i)];
                    *b = if least { x.min(*b) } else { x.max(*b) };
                    some[g(i)] = true;
                };
                match d {
                    Data::I64(d) => k::for_each_set(live, |i| add(i, d[i])),
                    Data::ConstI64(c) => k::for_each_set(live, |i| add(i, *c)),
                    Data::F64(d) => k::for_each_set(live, |i| add(i, order_key(d[i]))),
                    Data::ConstF64(c) => k::for_each_set(live, |i| add(i, order_key(*c))),
                    _ => unreachable!("validated aggregate"),
                }
            }
            (GroupState::SumFloat(s), Some(d)) => {
                match d {
                    Data::F64(d) => k::for_each_set(live, |i| s.add(g(i), d[i])),
                    Data::ConstF64(c) => k::for_each_set(live, |i| s.add(g(i), *c)),
                    _ => unreachable!("validated aggregate"),
                }
            }
            (GroupState::Squares(s), Some(d)) => match d {
                Data::I64(d) => k::for_each_set(live, |i| s.groups[g(i)].add_int(d[i])),
                Data::ConstI64(c) => k::for_each_set(live, |i| s.groups[g(i)].add_int(*c)),
                Data::F64(d) => k::for_each_set(live, |i| s.add(g(i), d[i])),
                Data::ConstF64(c) => k::for_each_set(live, |i| s.add(g(i), *c)),
                _ => unreachable!("validated aggregate"),
            },
            (GroupState::Values(v), Some(d)) => v.update(d, live, ids),
            (GroupState::Longs(s), Some(d)) => s.update(d, live, g)?,
            (GroupState::Best(f, b, text), _) => {
                let v = arg.expect("min/max have an argument");
                k::for_each_set(live, |i| {
                    let best = &mut b[g(i)];
                    *text -= heap(best);
                    improve(best, *f, v, i);
                    *text += heap(best);
                });
            }
            _ => unreachable!("sum has an argument"),
        }
        Ok(())
    }

    /// Fold group `g` of `other` into group `id`.
    pub(super) fn merge(&mut self, id: usize, other: &GroupState, g: usize) {
        match (self, other) {
            (GroupState::Count(a), GroupState::Count(b)) => a[id] += b[g],
            (GroupState::SumInt(a), GroupState::SumInt(b)) => {
                if b.some[g] {
                    a.add(id, b.low[g]);
                }
                match b.carry.get(g) {
                    None | Some(0) => {}
                    Some(n) => a.carry(id, *n),
                }
            }
            (GroupState::SumFloat(a), GroupState::SumFloat(b)) => a.merge(id, b, g),
            (GroupState::BestNumber { func, best, some, .. }, GroupState::BestNumber { best: b, some: s, .. }) => {
                best[id] = if *func == AggFunc::Min { best[id].min(b[g]) } else { best[id].max(b[g]) };
                some[id] |= s[g];
            }
            (GroupState::Best(f, a, text), GroupState::Best(_, b, _)) => {
                *text -= heap(&a[id]);
                merge_best(&mut a[id], *f, b[g].clone());
                *text += heap(&a[id]);
            }
            (GroupState::Squares(a), GroupState::Squares(b)) => a.merge(id, b, g),
            (GroupState::Values(a), GroupState::Values(b)) => a.merge(id, b, g),
            (GroupState::Longs(a), GroupState::Longs(b)) => a.merge(id, b, g),
            (GroupState::BestBy(a), GroupState::BestBy(b)) => a.merge(id, b, g),
            _ => unreachable!("workers share one plan"),
        }
    }

    pub(super) fn finish(self, ty: DataType, held: &mut Held, cancel: &Cancel) -> Result<Vector<'static>> {
        let valid = |some: &[bool]| some.contains(&false).then(|| k::pack(some.len(), |i| some[i]).into());
        Ok(match self {
            GroupState::Count(c) => Vector { data: Data::I64(c.into()), valid: None },
            GroupState::SumInt(s) => {
                if s.carry.iter().any(|c| *c != 0) {
                    return Err(Error::Overflow);
                }
                Vector { valid: valid(&s.some), data: Data::I64(s.low.into()) }
            }
            GroupState::SumFloat(mut s) => {
                s.settle();
                let mut out = Vec::with_capacity(s.some.len());
                for g in 0..s.some.len() {
                    cancel.check_at(g)?;
                    out.push(s.get(g));
                }
                Vector { data: Data::F64(out.into()), valid: valid(&s.some) }
            }
            GroupState::BestNumber { float, best, some, .. } => {
                let valid = valid(&some);
                // Without a value, `best` is still where it started.
                let data = if float {
                    Data::F64(best.into_iter().map(|x| canonical_f64(from_order_key(x))).collect::<Vec<_>>().into())
                } else {
                    Data::I64(best.into())
                };
                Vector { data, valid }
            }
            GroupState::Squares(s) => {
                let (mut out, mut some) = (Vec::with_capacity(s.groups.len()), Vec::with_capacity(s.groups.len()));
                for g in 0..s.groups.len() {
                    cancel.check_at(g)?;
                    let x = s.get(g);
                    out.push(x.unwrap_or(0.0));
                    some.push(x.is_some());
                }
                Vector { data: Data::F64(out.into()), valid: valid(&some) }
            }
            GroupState::Values(v) => v.finish(held, cancel)?,
            GroupState::Longs(s) => s.finish(cancel)?,
            GroupState::BestBy(s) => s.finish(ty, cancel)?,
            GroupState::Best(_, b, _) => long_column(ty, b.into_iter().map(canonical), cancel)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_sums_may_leave_the_range_on_the_way() {
        const LOW: i64 = i64::MIN;
        const HIGH: i64 = i64::MAX;
        for (values, want) in [
            (vec![LOW, LOW, HIGH, HIGH, 2], Ok(Value::Int64(0))),
            (vec![HIGH, HIGH, LOW, LOW, 7], Ok(Value::Int64(5))),
            (vec![HIGH, 1], Err(Error::Overflow)),
            (vec![LOW, -1], Err(Error::Overflow)),
            (vec![], Ok(Value::Null)),
        ] {
            // Cut in two parts, the way that two workers would.
            for cut in 0..=values.len() {
                let sum = |values: &[i64]| {
                    let mut s = GroupState::SumInt(IntSums::default());
                    s.push();
                    let v = Vector { data: Data::I64(values.to_vec().into()), valid: None };
                    s.update(&[Some(v)], &ones(values.len()), &vec![0; values.len()]).unwrap();
                    s
                };
                let mut all = sum(&values[..cut]);
                all.merge(0, &sum(&values[cut..]), 0);
                let got = all.finish(DataType::Int64, &mut Held::default(), &Cancel::new()).map(|v| v.value(0));
                assert_eq!(got, want, "{values:?} cut at {cut}");
            }
        }
    }

    #[test]
    fn pairs_of_floats_are_as_exact_as_many_digits() {
        let mut seed = 1u64;
        let mut next = || {
            seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            seed ^ seed >> 29
        };
        let special = [0.0, -0.0, f64::MAX, -f64::MAX, f64::MIN_POSITIVE, 5e-324, -5e-324, 1e16, -1e16, 1e308, 0.1, f64::INFINITY, f64::NEG_INFINITY, f64::NAN];
        for case in 0..20_000 {
            let n = next() as usize % 12;
            let values: Vec<f64> = (0..n).map(|_| match case % 5 {
                0 => special[next() as usize % special.len()],
                1 => special[next() as usize % 11],
                2 => (next() % 100_000) as f64 / 100.0 - 300.0,
                3 => f64::from_bits(next()),
                // Similar sizes, so that much cancels.
                _ => f64::from_bits(next() & !(0x7ff << 52) | (1000 + next() % 80) << 52),
            }).collect();
            let mut want = ExactSum::new();
            values.iter().for_each(|x| want.add(*x));
            for few in [true, false] {
                let sums = |values: &[f64]| {
                    let mut s = FloatSums::new(SimdLevel::Portable);
                    // With many groups there are no buffers.
                    (0..if few { 1 } else { MAX_PENDING_GROUPS + 1 }).for_each(|_| s.push());
                    values.iter().for_each(|x| s.add(0, *x));
                    s.settle();
                    s
                };
                let (left, right) = values.split_at(n / 3);
                let mut merged = sums(left);
                merged.merge(0, &sums(right), 0);
                for s in [sums(&values), merged] {
                    assert_eq!(s.get(0).to_bits(), want.finish().to_bits(), "{values:?}");
                    assert_eq!(s.some[0], n > 0);
                }
            }
        }
    }
}
