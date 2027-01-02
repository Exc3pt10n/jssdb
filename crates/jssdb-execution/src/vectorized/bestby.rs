//! The value in the row with the least or greatest other value.

use super::*;
use crate::memory::heap;
use std::cmp::Ordering;

/// One value for each group.
enum Side {
    /// Floats as `order_key`.
    Number { float: bool, of: Vec<i64> },
    /// With the bytes of all texts.
    Other(Vec<Value>, usize),
}

impl Side {
    fn new(ty: DataType) -> Side {
        match ty {
            DataType::Int64 | DataType::Float64 => Side::Number { float: ty == DataType::Float64, of: vec![] },
            DataType::Bool | DataType::Utf8 => Side::Other(vec![], 0),
        }
    }

    fn width(ty: DataType) -> usize {
        if matches!(ty, DataType::Int64 | DataType::Float64) { 8 } else { size_of::<Value>() }
    }

    fn push(&mut self) {
        match self {
            Side::Number { of, .. } => of.push(0),
            Side::Other(of, _) => of.push(Value::Null),
        }
    }

    fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        match self {
            Side::Number { of, .. } => reserve(of, groups, held),
            Side::Other(of, _) => reserve(of, groups, held),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Side::Number { of, .. } => of.capacity() * 8,
            Side::Other(of, text) => of.capacity() * size_of::<Value>() + text,
        }
    }

    /// Row `i` against group `g`.
    #[inline]
    fn compare(&self, row: &Row, i: usize, g: usize) -> Ordering {
        match (self, row) {
            (Side::Number { of, .. }, Row::Number(d)) => d[i].cmp(&of[g]),
            (Side::Other(of, _), Row::Other(v)) => match (&of[g], &v.data) {
                (Value::Utf8(s), d) => d.text(i).cmp(s),
                (b, _) => v.value(i).semantic_cmp(b),
            },
            _ => unreachable!("workers share one plan"),
        }
    }

    #[inline]
    fn set(&mut self, row: &Row, i: usize, g: usize) {
        match (self, row) {
            (Side::Number { of, .. }, Row::Number(d)) => of[g] = d[i],
            (Side::Other(of, text), Row::Other(v)) => {
                *text -= heap(&of[g]);
                of[g] = v.value(i);
                *text += heap(&of[g]);
            }
            _ => unreachable!("workers share one plan"),
        }
    }

    /// Group `b` of `other` against group `g`.
    fn compare_group(&self, other: &Side, b: usize, g: usize) -> Ordering {
        match (self, other) {
            (Side::Number { of, .. }, Side::Number { of: o, .. }) => o[b].cmp(&of[g]),
            (Side::Other(of, _), Side::Other(o, _)) => o[b].semantic_cmp(&of[g]),
            _ => unreachable!("workers share one plan"),
        }
    }

    fn set_group(&mut self, other: &Side, b: usize, g: usize) {
        match (self, other) {
            (Side::Number { of, .. }, Side::Number { of: o, .. }) => of[g] = o[b],
            (Side::Other(of, text), Side::Other(o, _)) => {
                *text -= heap(&of[g]);
                of[g] = o[b].clone();
                *text += heap(&of[g]);
            }
            _ => unreachable!("workers share one plan"),
        }
    }
}

/// The rows of a batch in the form of a `Side`.
enum Row<'v, 'a> {
    Number(Cow<'v, [i64]>),
    Other(&'v Vector<'a>),
}

impl<'v, 'a> Row<'v, 'a> {
    fn new(v: &'v Vector<'a>, rows: usize) -> Self {
        // -0 and 0 are one value, as are all NaN.
        let key = |x: f64| order_key(canonical_f64(x));
        match &v.data {
            Data::I64(d) => Row::Number(Cow::Borrowed(d)),
            Data::ConstI64(c) => Row::Number(vec![*c; rows].into()),
            Data::F64(d) => Row::Number(d.iter().map(|x| key(*x)).collect()),
            Data::ConstF64(c) => Row::Number(vec![key(*c); rows].into()),
            _ => Row::Other(v),
        }
    }
}

pub(super) struct BestBy {
    greatest: bool,
    value: Side,
    by: Side,
    /// Whether there was a row.
    some: Vec<bool>,
}

impl BestBy {
    pub(super) fn new(func: AggFunc, value: DataType, by: DataType) -> Self {
        BestBy { greatest: func == AggFunc::ArgMax, value: Side::new(value), by: Side::new(by), some: vec![] }
    }

    /// Bytes per group.
    pub(super) fn width(value: DataType, by: DataType) -> usize {
        Side::width(value) + Side::width(by) + 1
    }

    pub(super) fn push(&mut self) {
        self.value.push();
        self.by.push();
        self.some.push(false);
    }

    pub(super) fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        self.value.reserve(groups, held)?;
        self.by.reserve(groups, held)?;
        reserve(&mut self.some, groups, held)
    }

    pub(super) fn bytes(&self) -> usize {
        self.value.bytes() + self.by.bytes() + self.some.capacity()
    }

    /// Rows in `live` have both values. Row `i` belongs to group `group(i)`.
    pub(super) fn update(&mut self, value: &Vector, by: &Vector, live: &[u64], group: impl Fn(usize) -> usize) {
        let rows = live.len() * 64;
        let (value, by) = (Row::new(value, rows), Row::new(by, rows));
        k::for_each_set(live, |i| {
            let g = group(i);
            if self.some[g] {
                match self.by.compare(&by, i, g) {
                    Ordering::Equal if self.value.compare(&value, i, g).is_lt() => {}
                    Ordering::Greater if self.greatest => {}
                    Ordering::Less if !self.greatest => {}
                    _ => return,
                }
            }
            self.some[g] = true;
            self.by.set(&by, i, g);
            self.value.set(&value, i, g);
        });
    }

    /// Fold group `b` of `other` into group `g`.
    pub(super) fn merge(&mut self, g: usize, other: &BestBy, b: usize) {
        if !other.some[b] {
            return;
        }
        if self.some[g] {
            match self.by.compare_group(&other.by, b, g) {
                Ordering::Equal if self.value.compare_group(&other.value, b, g).is_lt() => {}
                Ordering::Greater if self.greatest => {}
                Ordering::Less if !self.greatest => {}
                _ => return,
            }
        }
        self.some[g] = true;
        self.by.set_group(&other.by, b, g);
        self.value.set_group(&other.value, b, g);
    }

    pub(super) fn finish(self, ty: DataType, cancel: &Cancel) -> Result<Vector<'static>> {
        let some = self.some;
        let valid = some.contains(&false).then(|| k::pack(some.len(), |i| some[i]).into());
        let data = match self.value {
            Side::Number { float: false, of } => Data::I64(of.into()),
            Side::Number { of, .. } => Data::F64(of.into_iter().map(|x| canonical_f64(from_order_key(x))).collect::<Vec<_>>().into()),
            Side::Other(of, _) => return long_column(ty, of.into_iter(), cancel),
        };
        Ok(Vector { data, valid })
    }
}
