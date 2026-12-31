//! What an aggregate keeps for each group.

use super::*;
use crate::memory::heap;

/// Per-aggregate state, indexed by group id.
pub(super) enum GroupState {
    Count(Vec<i64>),
    SumInt(IntSums),
    SumFloat(FloatSums),
    /// Least or greatest number so far, for floats as `order_key`, and whether there is one.
    BestNumber { func: AggFunc, float: bool, best: Vec<i64>, some: Vec<bool> },
    /// With the bytes of all texts.
    Best(AggFunc, Vec<Value>, usize),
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
    fn add(&mut self, g: usize, x: i64) {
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

/// Exact sums per group. While there are few groups, values are first collected
/// per group, because a full buffer is much cheaper to add than single values.
pub(super) struct FloatSums {
    sums: Vec<(ExactSum, bool)>,
    /// `PENDING` slots per group and how many are filled. Empty once unused.
    pending: Vec<f64>,
    filled: Vec<usize>,
    simd: SimdLevel,
}

const PENDING: usize = 512;
const MAX_PENDING_GROUPS: usize = 64;

impl FloatSums {
    fn new(simd: SimdLevel) -> Self {
        FloatSums { sums: vec![], pending: vec![], filled: vec![], simd }
    }

    fn push(&mut self) {
        self.sums.push((ExactSum::new(), false));
        if self.sums.len() <= MAX_PENDING_GROUPS {
            self.pending.resize(self.sums.len() * PENDING, 0.0);
            self.filled.push(0);
        } else if !self.filled.is_empty() {
            self.settle();
            (self.pending, self.filled) = (vec![], vec![]);
        }
    }

    #[inline]
    fn add(&mut self, g: usize, x: f64) {
        self.sums[g].1 = true;
        let Some(n) = self.filled.get_mut(g) else { return self.sums[g].0.add(x) };
        self.pending[g * PENDING + *n] = x;
        *n += 1;
        if *n == PENDING {
            self.flush(g);
        }
    }

    fn flush(&mut self, g: usize) {
        let n = std::mem::take(&mut self.filled[g]);
        let values = &self.pending[g * PENDING..][..n];
        let sum = &mut self.sums[g].0;
        match k::split_sum(values, self.simd) {
            Some(parts) => parts.into_iter().for_each(|x| sum.add(x)),
            None => values.iter().for_each(|x| sum.add(*x)),
        }
    }

    /// Move everything into `sums`; needed before they are read.
    pub(super) fn settle(&mut self) {
        (0..self.filled.len()).for_each(|g| self.flush(g));
    }
}

impl GroupState {
    pub(super) fn new(a: &Aggregate, arg: Option<DataType>, simd: SimdLevel) -> Self {
        let float = arg == Some(DataType::Float64);
        match a.func {
            AggFunc::Count => GroupState::Count(vec![]),
            AggFunc::Sum if float => GroupState::SumFloat(FloatSums::new(simd)),
            AggFunc::Sum => GroupState::SumInt(IntSums::default()),
            func if float || arg == Some(DataType::Int64) => {
                GroupState::BestNumber { func, float, best: vec![], some: vec![] }
            }
            func => GroupState::Best(func, vec![], 0),
        }
    }

    /// Bytes per group.
    pub(super) fn width(a: &Aggregate, arg: Option<DataType>) -> usize {
        match (a.func, arg) {
            (AggFunc::Count, _) => 8,
            (AggFunc::Sum, Some(DataType::Float64)) => size_of::<(ExactSum, bool)>(),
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
        }
    }

    pub(super) fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        match self {
            GroupState::Count(v) => reserve(v, groups, held),
            GroupState::SumInt(IntSums { low: v, some, .. }) | GroupState::BestNumber { best: v, some, .. } => {
                reserve(v, groups, held)?;
                reserve(some, groups, held)
            }
            GroupState::SumFloat(s) => reserve(&mut s.sums, groups, held),
            GroupState::Best(_, v, _) => reserve(v, groups, held),
        }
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
            GroupState::SumFloat(s) => array(&s.sums) + array(&s.pending),
            GroupState::Best(_, v, text) => array(v) + text,
        }
    }

    pub(super) fn update(&mut self, arg: Option<&Vector>, live: &[u64], ids: &[u32]) {
        let g = |i: usize| ids[i] as usize;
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
            (GroupState::SumFloat(a), GroupState::SumFloat(b)) => {
                debug_assert!(b.filled.iter().all(|n| *n == 0), "settled first");
                a.sums[id].0.merge(&b.sums[g].0);
                a.sums[id].1 |= b.sums[g].1;
            }
            (GroupState::BestNumber { func, best, some, .. }, GroupState::BestNumber { best: b, some: s, .. }) => {
                best[id] = if *func == AggFunc::Min { best[id].min(b[g]) } else { best[id].max(b[g]) };
                some[id] |= s[g];
            }
            (GroupState::Best(f, a, text), GroupState::Best(_, b, _)) => {
                *text -= heap(&a[id]);
                merge_best(&mut a[id], *f, b[g].clone());
                *text += heap(&a[id]);
            }
            _ => unreachable!("workers share one plan"),
        }
    }

    pub(super) fn finish(self, ty: DataType, cancel: &Cancel) -> Result<Vector<'static>> {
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
                let some: Vec<bool> = s.sums.iter().map(|s| s.1).collect();
                // `collect` would reuse the allocation, which is up to 70 times too large.
                let mut out = Vec::with_capacity(some.len());
                for (i, (x, _)) in s.sums.into_iter().enumerate() {
                    cancel.check_at(i)?;
                    out.push(x.finish());
                }
                Vector { data: Data::F64(out.into()), valid: valid(&some) }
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
                    s.update(Some(&v), &ones(values.len()), &vec![0; values.len()]);
                    s
                };
                let mut all = sum(&values[..cut]);
                all.merge(0, &sum(&values[cut..]), 0);
                let got = all.finish(DataType::Int64, &Cancel::new()).map(|v| v.value(0));
                assert_eq!(got, want, "{values:?} cut at {cut}");
            }
        }
    }
}
