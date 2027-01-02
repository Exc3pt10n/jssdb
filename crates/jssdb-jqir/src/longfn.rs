use jssdb_types::{DataType, Error, Result, Value, long};

/// What is computed with decimals of more than 18 digits, which are texts as `jssdb_types::long`
/// makes them. Here they are integers: only who shows them knows where the point is.
/// NULL if an operand is. Fails if the result has more than 38 digits or is no i64, and for a text that is no such number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LongFn {
    /// Of an i64.
    Of,
    ToI64,
    /// The nearest to a number with so many decimal places.
    ToF64(u8),
    /// A number with so many decimal places, a half away from zero.
    FromF64(u8),
    /// With so many zeros behind.
    Up(u8),
    /// The same for a comparison: what has more than 38 digits then becomes 10^38 or -10^38, which are beyond any other number.
    UpTo(u8),
    /// Without so many of the last digits, a half away from zero.
    Down(u8),
    Add,
    Sub,
    Mul,
    /// So that sums of a window need no function of their own: one of four numbers that stand for 32 bits each.
    /// The last one carries the sign. Sums of 2^31 of them fit an i64.
    Part(u8),
    /// Of the sums of the four.
    Join,
}

const PARTS: u8 = 4;

impl LongFn {
    /// Every kind. The numbers stand for any.
    const ALL: [LongFn; 12] = {
        use LongFn::*;
        [Of, ToI64, ToF64(0), FromF64(0), Up(0), Down(0), Add, Sub, Mul, Part(0), Join, UpTo(0)]
    };

    /// Also its tag in the binary form.
    pub fn kind(self) -> u8 {
        let same = |f: &LongFn| std::mem::discriminant(f) == std::mem::discriminant(&self);
        Self::ALL.iter().position(same).expect("listed") as u8
    }
    pub fn name(self) -> &'static str {
        match self {
            LongFn::Of => "long",
            LongFn::ToI64 => "long-to-i64",
            LongFn::ToF64(_) => "long-to-f64",
            LongFn::FromF64(_) => "long-from-f64",
            LongFn::Up(_) => "long-up",
            LongFn::UpTo(_) => "long-up-to-limit",
            LongFn::Down(_) => "long-down",
            LongFn::Add => "long-add",
            LongFn::Sub => "long-sub",
            LongFn::Mul => "long-mul",
            LongFn::Part(_) => "long-part",
            LongFn::Join => "long-join",
        }
    }
    /// The number it has beside its operands.
    pub fn number(self) -> Option<u8> {
        match self {
            LongFn::ToF64(n) | LongFn::FromF64(n) | LongFn::Up(n) | LongFn::UpTo(n) | LongFn::Down(n) | LongFn::Part(n) => Some(n),
            _ => None,
        }
    }
    /// The function of this kind. `number` must be there exactly if the kind has one.
    pub fn of(kind: u8, number: Option<u8>) -> Option<LongFn> {
        let f = match (*Self::ALL.get(usize::from(kind))?, number) {
            (LongFn::ToF64(_), Some(n)) => LongFn::ToF64(n),
            (LongFn::FromF64(_), Some(n)) => LongFn::FromF64(n),
            (LongFn::Up(_), Some(n)) => LongFn::Up(n),
            (LongFn::UpTo(_), Some(n)) => LongFn::UpTo(n),
            (LongFn::Down(_), Some(n)) => LongFn::Down(n),
            (LongFn::Part(_), Some(n)) => LongFn::Part(n),
            (f, None) if f.number().is_none() => f,
            _ => return None,
        };
        let limit = if matches!(f, LongFn::Part(_)) { PARTS - 1 } else { long::MAX_DIGITS };
        (number.unwrap_or(0) <= limit).then_some(f)
    }
    pub fn parse(name: &str) -> Option<LongFn> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
    pub fn inputs(self) -> &'static [DataType] {
        use DataType::{Float64, Int64, Utf8};
        match self {
            LongFn::Of => &[Int64],
            LongFn::FromF64(_) => &[Float64],
            LongFn::ToI64 | LongFn::ToF64(_) | LongFn::Up(_) | LongFn::UpTo(_) | LongFn::Down(_) | LongFn::Part(_) => &[Utf8],
            LongFn::Add | LongFn::Sub | LongFn::Mul => &[Utf8, Utf8],
            LongFn::Join => &[Int64; PARTS as usize],
        }
    }
    pub fn output(self) -> DataType {
        match self {
            LongFn::ToI64 | LongFn::Part(_) => DataType::Int64,
            LongFn::ToF64(_) => DataType::Float64,
            _ => DataType::Utf8,
        }
    }
    /// The operands are of the types in `inputs`, or NULL.
    pub fn apply(self, args: &[Value]) -> Result<Value> {
        if args.iter().any(Value::is_null) {
            return Ok(Value::Null);
        }
        let mut numbers = [0; PARTS as usize];
        for (n, a) in numbers.iter_mut().zip(args) {
            *n = match a {
                Value::Int64(v) => i128::from(*v),
                Value::Utf8(s) => long::value(s)?,
                Value::Float64(x) => {
                    let LongFn::FromF64(places) = self else { unreachable!("validated operand types") };
                    return Ok(Value::Utf8(long::encode(long::from_f64(*x, places)?)));
                }
                _ => unreachable!("validated operand types"),
            };
        }
        Ok(match self.compute(numbers)? {
            LongResult::Long(v) => Value::Utf8(long::encode(v)),
            LongResult::Int(v) => Value::Int64(v),
            LongResult::Float(v) => Value::Float64(v),
        })
    }

    /// Of the numbers that the operands stand for, and 0 for those that it does not have. Not for `FromF64`.
    #[inline]
    pub fn compute(self, args: [i128; PARTS as usize]) -> Result<LongResult> {
        let [a, b, ..] = args;
        let some = |v: Option<i128>| v.ok_or(Error::Overflow);
        let power = |n: u8| 10i128.pow(n.into());
        let v = match self {
            LongFn::Of => a,
            LongFn::FromF64(_) => unreachable!("its operand is no whole number"),
            LongFn::ToI64 => return i64::try_from(a).map(LongResult::Int).map_err(|_| Error::Overflow),
            LongFn::ToF64(places) => return Ok(LongResult::Float(long::to_f64(a, places))),
            LongFn::Part(n) => {
                let bits = a >> (32 * u32::from(n));
                return Ok(LongResult::Int(if n + 1 == PARTS { bits as i64 } else { (bits & 0xffff_ffff) as i64 }));
            }
            LongFn::Up(n) => some(a.checked_mul(power(n)))?,
            LongFn::UpTo(n) => {
                let limit = power(long::MAX_DIGITS);
                let up = a.checked_mul(power(n)).filter(|v| v.abs() < limit).unwrap_or(limit * a.signum());
                return Ok(LongResult::Long(up));
            }
            LongFn::Down(n) => long::without(a, n),
            // Twice the largest one is too large for an i128.
            LongFn::Add => some(a.checked_add(b))?,
            LongFn::Sub => some(a.checked_sub(b))?,
            LongFn::Mul => some(a.checked_mul(b))?,
            LongFn::Join => {
                // From the top, so that only a sum that is too large overflows.
                let mut sum = args[3];
                for i in [2, 1, 0] {
                    sum = some(sum.checked_mul(1 << 32).and_then(|s| s.checked_add(args[i])))?;
                }
                sum
            }
        };
        Ok(LongResult::Long(long::checked(v)?))
    }
}

/// What a function gives before it is written down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LongResult {
    Long(i128),
    Int(i64),
    Float(f64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_largest_numbers() {
        let nines = 10i128.pow(38) - 1;
        let values = [nines, -nines, nines / 2, -nines / 2, 1, -1, 0].map(|v| (v, Value::Utf8(long::encode(v))));
        for (a, x) in &values {
            for (b, y) in &values {
                for (f, want) in [(LongFn::Add, a.checked_add(*b)), (LongFn::Sub, a.checked_sub(*b)), (LongFn::Mul, a.checked_mul(*b))] {
                    let want = want.filter(|v| v.abs() <= nines).map(|v| Value::Utf8(long::encode(v))).ok_or(Error::Overflow);
                    assert_eq!(f.apply(&[x.clone(), y.clone()]), want, "{f:?} {a} {b}");
                }
            }
            for n in 0..=38 {
                assert_eq!(LongFn::Up(n).apply(std::slice::from_ref(x)).is_ok(), a.checked_mul(10i128.pow(n.into())).is_some_and(|v| v.abs() <= nines), "{a} {n}");
                for f in [LongFn::UpTo(n), LongFn::Down(n)] {
                    assert!(f.apply(std::slice::from_ref(x)).is_ok(), "{f:?} {a}");
                }
            }
        }
    }

    #[test]
    fn sums_of_parts() {
        let nines = 10i128.pow(38) - 1;
        for values in [vec![nines], vec![-nines], vec![-1, -1, -1], vec![nines, -nines, 5], vec![1 << 32, -(1 << 64), (1 << 96) + 7]] {
            let mut sums = [0i64; 4];
            for v in &values {
                for (n, sum) in sums.iter_mut().enumerate() {
                    let Value::Int64(p) = LongFn::Part(n as u8).apply(&[Value::Utf8(long::encode(*v))]).unwrap() else { panic!() };
                    *sum += p;
                }
            }
            let joined = LongFn::Join.apply(&sums.map(Value::Int64)).unwrap();
            assert_eq!(joined, Value::Utf8(long::encode(values.iter().sum())), "{values:?}");
        }
        assert_eq!(LongFn::Join.apply(&[i64::MAX; 4].map(Value::Int64)), Err(Error::Overflow));
    }
}
