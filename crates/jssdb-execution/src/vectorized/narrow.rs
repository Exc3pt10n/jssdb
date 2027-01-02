//! Conditions on narrow columns, answered by their codes.
//!
//! Larger codes stand for larger values. So whatever holds from some value on holds from some code on, and that code is found
//! once for a batch. Comparing codes takes a fraction of the time that decoding them does.

use super::*;
use jssdb_storage::Codes;

/// The codes of a narrow vector, and the place of the first of them.
fn codes<'v>(v: &'v Vector) -> Option<(&'v Codes, usize)> {
    match &v.data {
        Data::NarrowI64(n, start) => Some((n.codes(), *start)),
        Data::NarrowF64(d, start) => Some((d.numbers().codes(), *start)),
        _ => None,
    }
}

/// What a code stands for, as a constant.
fn decoded<'a>(v: &Vector<'a>, code: u32) -> Data<'a> {
    match &v.data {
        Data::NarrowI64(n, _) => Data::ConstI64(n.value(code)),
        Data::NarrowF64(d, _) => Data::ConstF64(d.value(code)),
        _ => unreachable!("a narrow vector"),
    }
}

/// The first code whose value meets a condition, which all larger values must meet, too. One more than the largest code if
/// there is none.
fn first_code(v: &Vector, codes: &Codes, holds: impl Fn(Data) -> bool) -> u64 {
    let (mut from, mut to) = (0, u64::from(codes.max()) + 1);
    while from < to {
        let middle = from + (to - from) / 2;
        if holds(decoded(v, middle as u32)) {
            to = middle;
        } else {
            from = middle + 1;
        }
    }
    from
}

/// Which of `len` rows have a code from `first` on.
fn from_code(codes: &Codes, start: usize, len: usize, first: u64, simd: SimdLevel) -> Vec<u64> {
    match u32::try_from(first) {
        Ok(first) if first <= codes.max() => k::cmp_codes(CmpOp::Ge, codes, start..start + len, first, simd),
        _ => vec![0; len.div_ceil(64)],
    }
}

fn not(bits: Vec<u64>, len: usize) -> Vec<u64> {
    zip(&bits, &ones(len), |x, all| !x & all)
}

/// Compare `len` rows with a constant that is not NULL. What comes for NULLs says nothing. `None` if the vector is not narrow.
pub(super) fn compare(op: CmpOp, v: &Vector, c: &Value, len: usize, simd: SimdLevel) -> Option<Vec<u64>> {
    let (codes, start) = codes(v)?;
    let order = |x: Data| match (x, c) {
        (Data::ConstI64(x), Value::Int64(c)) => x.cmp(c),
        (Data::ConstF64(x), Value::Float64(c)) => cmp_f64(x, *c),
        _ => unreachable!("validated operand types"),
    };
    let same = || first_code(v, codes, |x| order(x).is_ge());
    let larger = || first_code(v, codes, |x| order(x).is_gt());
    let from = |first| from_code(codes, start, len, first, simd);
    Some(match op {
        CmpOp::Ge => from(same()),
        CmpOp::Lt => not(from(same()), len),
        CmpOp::Gt => from(larger()),
        CmpOp::Le => not(from(larger()), len),
        CmpOp::Eq | CmpOp::Ne => {
            // Different codes stand for different values.
            let at = same();
            let equal = if at < larger() { k::cmp_codes(CmpOp::Eq, codes, start..start + len, at as u32, simd) } else { vec![0; len.div_ceil(64)] };
            if op == CmpOp::Eq { equal } else { not(equal, len) }
        }
    })
}

/// Which of `len` rows have a value that meets a condition, which all larger values must meet, too, or all smaller ones if
/// `smaller`. What comes for NULLs says nothing. `None` if the vector is not narrow.
pub(super) fn reach(v: &Vector, len: usize, smaller: bool, holds: impl Fn(Data) -> bool, simd: SimdLevel) -> Option<Vec<u64>> {
    let (codes, start) = codes(v)?;
    let first = first_code(v, codes, |x| holds(x) != smaller);
    let bits = from_code(codes, start, len, first, simd);
    Some(if smaller { not(bits, len) } else { bits })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_answer_like_values() {
        let some = |base: i64, codes: Codes| Narrow::from_parts(base, codes).unwrap();
        let bytes: Vec<u8> = (0..300).map(|i| (i * 7 % 256) as u8).collect();
        let shorts: Vec<u16> = (0..300).map(|i| (i * 7919 % 65_536) as u16).collect();
        let words: Vec<u32> = (0..300u32).map(|i| i.wrapping_mul(0x9e37_79b9)).collect();
        let numbers = [
            some(-100, Codes::U8(bytes.clone().into())), some(i64::MIN, Codes::U16(shorts.clone().into())),
            some(i64::MAX - i64::from(u32::MAX), Codes::U32(words.clone().into())), some(0, Codes::U32(words.into())),
        ];
        let decimals = [(-100, Codes::U8(bytes.into()), 1), (-30_000, Codes::U16(shorts.into()), 2)];
        let decimals = decimals.map(|(base, codes, places)| Decimals::from_parts(some(base, codes), places).unwrap());
        let vectors = numbers.iter().map(|n| Data::NarrowI64(Cow::Borrowed(n), 10)).chain(decimals.iter().map(|d| Data::NarrowF64(Cow::Borrowed(d), 10)));
        for data in vectors {
            let v = Vector { data, valid: None };
            for simd in [SimdLevel::detect(), SimdLevel::Portable] {
                let plain = v.settle(290, None, simd);
                let value = |i: usize| plain.value(i);
                let mut constants: Vec<Value> = (0..290).step_by(9).map(value).collect();
                match value(0) {
                    Value::Int64(_) => constants.extend([i64::MIN, -1, 0, 1, i64::MAX].map(Value::Int64)),
                    _ => constants.extend([f64::NAN, f64::NEG_INFINITY, f64::INFINITY, -0.0, 0.05, 1e300].map(Value::Float64)),
                }
                for c in &constants {
                    for &op in CmpOp::ALL {
                        for len in [290, 64, 1] {
                            let want = k::pack(len, |i| op.matches(value(i).semantic_cmp(c)));
                            assert_eq!(compare(op, &v, c, len, simd).unwrap(), want, "{op:?} {c:?}");
                        }
                    }
                }
            }
        }
    }
}
