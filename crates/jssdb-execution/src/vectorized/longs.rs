//! Computing with decimals of more than 18 digits, which columns hold as texts.

use super::*;
use jssdb_jqir::LongResult;
use jssdb_types::long;

/// Exact sums. Nearly all fit 128 bits on the way, so the rest is stored apart.
#[derive(Default)]
pub(super) struct LongSums {
    low: Vec<i128>,
    /// Multiples of 2^128 to add to `low`. Empty until a sum first leaves its range.
    carry: Vec<i64>,
    /// Whether there was a value.
    some: Vec<bool>,
}

impl LongSums {
    /// With one group.
    pub(super) fn one() -> Self {
        LongSums { low: vec![0], carry: vec![], some: vec![false] }
    }

    /// Bytes per group.
    pub(super) const WIDTH: usize = size_of::<i128>() + 1;

    pub(super) fn push(&mut self) {
        self.low.push(0);
        self.some.push(false);
        if !self.carry.is_empty() {
            self.carry.push(0);
        }
    }

    pub(super) fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        reserve(&mut self.low, groups, held)?;
        reserve(&mut self.some, groups, held)
    }

    pub(super) fn bytes(&self) -> usize {
        self.low.capacity() * size_of::<i128>() + self.carry.capacity() * size_of::<i64>() + self.some.capacity()
    }

    #[inline]
    fn add(&mut self, g: usize, x: i128) {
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

    /// Row `i` belongs to group `group(i)`.
    pub(super) fn update(&mut self, d: &Data, live: &[u64], group: impl Fn(usize) -> usize) -> Result<()> {
        let mut failed = false;
        each(d, live, |i, v| match v {
            Some(v) => self.add(group(i), v),
            None => failed = true,
        });
        if failed { Err(unreadable()) } else { Ok(()) }
    }

    /// Fold group `g` of `other` into group `id`.
    pub(super) fn merge(&mut self, id: usize, other: &LongSums, g: usize) {
        if other.some[g] {
            self.add(id, other.low[g]);
        }
        if let Some(n) = other.carry.get(g).filter(|n| **n != 0) {
            self.carry(id, *n);
        }
    }

    pub(super) fn finish(&self, cancel: &Cancel) -> Result<Vector<'static>> {
        let mut out = Flat::default();
        for (g, v) in self.low.iter().enumerate() {
            cancel.check_at(g)?;
            if self.carry.get(g).is_some_and(|c| *c != 0) {
                return Err(Error::Overflow);
            }
            if self.some[g] {
                long::write(long::checked(*v)?, &mut out.bytes);
            }
            out.offsets.push(out.bytes.len());
        }
        let valid = self.some.contains(&false).then(|| k::pack(self.some.len(), |i| self.some[i]).into());
        Ok(Vector { data: Data::Flat(out.into(), 0), valid })
    }
}

#[cold]
fn unreadable() -> Error {
    long::value("").expect_err("no number")
}

/// The numbers of the rows in `live`, `None` for a text that stands for none.
#[inline(always)]
fn each(d: &Data, live: &[u64], mut f: impl FnMut(usize, Option<i128>)) {
    match d {
        Data::Texts(o, t) => {
            let t = t.as_bytes();
            k::for_each_set(live, |i| f(i, long::decode_in(t, o[i], o[i + 1])));
        }
        Data::Flat(t, from) => {
            let (o, t) = (&t.offsets[*from..], t.bytes.as_bytes());
            k::for_each_set(live, |i| f(i, long::decode_in(t, o[i], o[i + 1])));
        }
        Data::ConstStr(s) => {
            let v = long::decode(s);
            k::for_each_set(live, |i| f(i, v));
        }
        d => k::for_each_set(live, |i| f(i, long::decode(d.text(i)))),
    }
}

/// What a function computes with: numbers from texts, or i64 as they are.
fn numbers(d: &Data, live: &[u64], n: usize) -> Result<Vec<i128>> {
    let mut out = vec![0; n];
    match d {
        Data::I64(d) => k::for_each_set(live, |i| out[i] = i128::from(d[i])),
        Data::ConstI64(c) => out.fill(i128::from(*c)),
        d => {
            let mut failed = false;
            each(d, live, |i, v| match v {
                Some(v) => out[i] = v,
                None => failed = true,
            });
            if failed {
                return Err(unreadable());
            }
        }
    }
    Ok(out)
}

/// `f` for the rows in `live`. The others are NULL for the caller.
pub(super) fn apply(f: LongFn, args: &[Vector], live: &[u64], n: usize) -> Result<Data<'static>> {
    if let LongFn::FromF64(places) = f {
        let (mut out, mut failed) = (Flat::default(), None);
        for i in 0..n {
            if get_bit(live, i) {
                let x = match &args[0].data {
                    Data::F64(d) => d[i],
                    Data::ConstF64(c) => *c,
                    _ => unreachable!("validated operand types"),
                };
                match long::from_f64(x, places) {
                    Ok(v) => long::write(v, &mut out.bytes),
                    Err(e) => failed = Some(e),
                }
            }
            out.offsets.push(out.bytes.len());
        }
        return failed.map_or(Ok(Data::Flat(out.into(), 0)), Err);
    }
    let args = args.iter().map(|a| numbers(&a.data, live, n)).collect::<Result<Vec<_>>>()?;
    let of = |i: usize| f.compute(std::array::from_fn(|a| args.get(a).map_or(0, |a| a[i])));
    let mut failed = None;
    let data = match f.output() {
        DataType::Int64 => {
            let mut out = vec![0; n];
            k::for_each_set(live, |i| match of(i) {
                Ok(LongResult::Int(v)) => out[i] = v,
                Ok(_) => unreachable!("an i64"),
                Err(e) => failed = Some(e),
            });
            Data::I64(out.into())
        }
        DataType::Float64 => {
            let mut out = vec![0.0; n];
            k::for_each_set(live, |i| match of(i) {
                Ok(LongResult::Float(v)) => out[i] = v,
                Ok(_) => unreachable!("an f64"),
                Err(e) => failed = Some(e),
            });
            Data::F64(out.into())
        }
        _ => {
            let mut out = Flat::default();
            for i in 0..n {
                if get_bit(live, i) {
                    match of(i) {
                        Ok(LongResult::Long(v)) => long::write(v, &mut out.bytes),
                        Ok(_) => unreachable!("a text"),
                        Err(e) => failed = Some(e),
                    }
                }
                out.offsets.push(out.bytes.len());
            }
            Data::Flat(out.into(), 0)
        }
    };
    failed.map_or(Ok(data), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_may_leave_the_range_on_the_way() {
        let top = 10i128.pow(38) - 1;
        for (values, want) in [
            (vec![top, top, top, -top, -top, -top, 2], Ok(Some(2))),
            (vec![-top, -top, -top, top, top, -5], Err(Error::Overflow)),
            (vec![-top, -top, top, top, -5], Ok(Some(-5))),
            (vec![top, 1], Err(Error::Overflow)),
            (vec![top, top, top, top], Err(Error::Overflow)),
            (vec![top], Ok(Some(top))),
            (vec![], Ok(None)),
        ] {
            let texts: Vec<Cow<str>> = values.iter().map(|v| long::encode(*v).into()).collect();
            // Cut in two parts, the way that two workers would.
            for cut in 0..=texts.len() {
                let sum = |texts: &[Cow<'static, str>]| {
                    let mut s = LongSums::one();
                    s.update(&Data::Str(texts.to_vec()), &ones(texts.len()), |_| 0).unwrap();
                    s
                };
                let mut all = sum(&texts[..cut]);
                all.merge(0, &sum(&texts[cut..]), 0);
                let got = all.finish(&Cancel::new()).map(|v| v.value(0));
                let want = want.clone().map(|v| v.map_or(Value::Null, |v| Value::Utf8(long::encode(v))));
                assert_eq!(got, want, "{values:?} cut at {cut}");
            }
        }
    }
}
