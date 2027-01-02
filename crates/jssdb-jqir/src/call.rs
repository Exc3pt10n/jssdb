//! Functions of one to three values that are neither arithmetic nor have a fixed pattern.

use crate::textfn::substring;
use jssdb_types::{DataType, Error, Result, Value, time};
use memchr::memmem;
use std::ops::Range;

/// The longest text that `Replace` makes. Without a limit, a text of a megabyte could become one of a terabyte.
pub const MAX_TEXT: usize = 1 << 28;

/// NULL if an operand is. Positions and lengths count characters, positions from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CallFn {
    Length,
    /// Where the second text first is in the first one, or 0.
    Position,
    /// Of a text, from a position on so many characters. What lies before the first one counts, too, but is empty.
    Part,
    /// The first characters, or if the number is negative, all but so many of the last.
    Left,
    /// The last characters, or if the number is negative, all but so many of the first.
    Right,
    /// Without the characters of the second text at the beginning, the end or both.
    TrimLeft,
    TrimRight,
    Trim,
    /// Every occurrence of the second text by the third one. An empty one does not occur.
    Replace,
    /// What stands between two occurrences of the second text. The pieces count from 1, or from the end if the number is negative.
    /// Empty if there is no such piece.
    Split,
    Floor,
    Ceil,
    /// Towards 0.
    Trunc,
    Exp,
    /// Of 0 it is negative infinity and of less than that NaN. The same goes for the next one.
    Ln,
    Log10,
    Power,
    /// The rest of a division, with the sign of the first number. Of a division by 0 it is NaN.
    Mod,
    /// A date so many months later. A day that the new month lacks becomes its last one. Fails outside the years 1 to 9999.
    AddMonths,
}

/// An operand that is not NULL.
#[derive(Clone, Copy, Debug)]
pub enum Operand<'a> {
    Int(i64),
    Float(f64),
    Text(&'a str),
}

#[derive(Clone, Debug, PartialEq)]
pub enum CallResult {
    Int(i64),
    Float(f64),
    /// These bytes of the first operand.
    Piece(Range<usize>),
    Text(String),
}

impl CallFn {
    /// The position of each is its tag in the binary form.
    pub const ALL: [CallFn; 19] = {
        use CallFn::*;
        [Length, Position, Part, Left, Right, TrimLeft, TrimRight, Trim, Replace, Split, Floor, Ceil, Trunc, Exp, Ln, Log10, Power, Mod, AddMonths]
    };

    pub fn name(self) -> &'static str {
        match self {
            CallFn::Length => "length",
            CallFn::Position => "position",
            CallFn::Part => "part",
            CallFn::Left => "left",
            CallFn::Right => "right",
            CallFn::TrimLeft => "trim-left",
            CallFn::TrimRight => "trim-right",
            CallFn::Trim => "trim",
            CallFn::Replace => "replace",
            CallFn::Split => "split",
            CallFn::Floor => "floor",
            CallFn::Ceil => "ceil",
            CallFn::Trunc => "trunc",
            CallFn::Exp => "exp",
            CallFn::Ln => "ln",
            CallFn::Log10 => "log10",
            CallFn::Power => "power",
            CallFn::Mod => "mod",
            CallFn::AddMonths => "add-months",
        }
    }
    pub fn parse(name: &str) -> Option<CallFn> {
        Self::ALL.into_iter().find(|f| f.name() == name)
    }
    pub fn inputs(self) -> &'static [DataType] {
        use DataType::{Float64, Int64, Utf8};
        match self {
            CallFn::Length => &[Utf8],
            CallFn::Position | CallFn::TrimLeft | CallFn::TrimRight | CallFn::Trim => &[Utf8, Utf8],
            CallFn::Part => &[Utf8, Int64, Int64],
            CallFn::Left | CallFn::Right => &[Utf8, Int64],
            CallFn::Replace => &[Utf8, Utf8, Utf8],
            CallFn::Split => &[Utf8, Utf8, Int64],
            CallFn::Floor | CallFn::Ceil | CallFn::Trunc | CallFn::Exp | CallFn::Ln | CallFn::Log10 => &[Float64],
            CallFn::Power | CallFn::Mod => &[Float64, Float64],
            CallFn::AddMonths => &[Int64, Int64],
        }
    }
    pub fn output(self) -> DataType {
        match self {
            CallFn::Length | CallFn::Position | CallFn::AddMonths => DataType::Int64,
            f if f.inputs()[0] == DataType::Float64 => DataType::Float64,
            _ => DataType::Utf8,
        }
    }
    /// Apart from texts that become too long, as with `Expr::Concat`.
    pub fn can_fail(self) -> bool {
        self == CallFn::AddMonths
    }

    /// The operands are of the types in `inputs`, or NULL.
    pub fn apply(self, args: &[Value]) -> Result<Value> {
        let mut operands = Vec::with_capacity(args.len());
        for a in args {
            operands.push(match a {
                Value::Null => return Ok(Value::Null),
                Value::Int64(v) => Operand::Int(*v),
                Value::Float64(v) => Operand::Float(*v),
                Value::Utf8(s) => Operand::Text(s),
                Value::Bool(_) => unreachable!("validated operand types"),
            });
        }
        Ok(match self.compute(&operands)? {
            CallResult::Int(v) => Value::Int64(v),
            CallResult::Float(v) => Value::Float64(v),
            CallResult::Text(s) => Value::Utf8(s),
            CallResult::Piece(r) => {
                let Operand::Text(s) = operands[0] else { unreachable!("only of a text") };
                Value::Utf8(s[r].into())
            }
        })
    }

    pub fn compute(self, args: &[Operand]) -> Result<CallResult> {
        use CallResult::{Float, Int, Piece};
        use Operand::{Float as F, Int as I, Text as T};
        Ok(match (self, args) {
            (CallFn::Length, [T(s)]) => Int(characters(s)),
            (CallFn::Position, [T(s), T(find)]) => Int(memmem::find(s.as_bytes(), find.as_bytes()).map_or(0, |i| characters(&s[..i]) + 1)),
            (CallFn::Part, [T(s), I(from), I(length)]) => {
                let end = from.saturating_add((*length).max(0));
                let from = (*from).max(1);
                Piece(within(s, substring(s, from.abs_diff(1), if end > from { end.abs_diff(from) } else { 0 })))
            }
            (CallFn::Left, [T(s), I(n)]) => Piece(0..if *n < 0 { end_without(s, n.unsigned_abs()) } else { substring(s, 0, n.unsigned_abs()).len() }),
            (CallFn::Right, [T(s), I(n)]) => Piece(if *n < 0 { substring(s, 0, n.unsigned_abs()).len() } else { end_without(s, n.unsigned_abs()) }..s.len()),
            (CallFn::TrimLeft | CallFn::TrimRight | CallFn::Trim, [T(s), T(chars)]) => {
                let mut rest = *s;
                let drop = |c: char| chars.contains(c);
                if self != CallFn::TrimRight {
                    rest = rest.trim_start_matches(drop);
                }
                if self != CallFn::TrimLeft {
                    rest = rest.trim_end_matches(drop);
                }
                Piece(within(s, rest))
            }
            (CallFn::Replace, [T(s), T(find), T(with)]) => {
                let hits = if find.is_empty() { 0 } else { memmem::find_iter(s.as_bytes(), find.as_bytes()).count() };
                if hits == 0 {
                    return Ok(Piece(0..s.len()));
                }
                if (s.len() - hits * find.len()).saturating_add(hits.saturating_mul(with.len())) > MAX_TEXT {
                    return Err(Error::ResourceLimit(format!("replacing makes a text longer than {MAX_TEXT} bytes")));
                }
                CallResult::Text(s.replace(find, with))
            }
            (CallFn::Split, [T(s), T(by), I(n)]) => {
                let piece = match usize::try_from(n.unsigned_abs()).unwrap_or(usize::MAX) {
                    0 => None,
                    1 if by.is_empty() => Some(*s),
                    _ if by.is_empty() => None,
                    i if *n > 0 => s.split(by).nth(i - 1),
                    i => {
                        // From the end, overlapping separators would be found at other places.
                        let count = s.split(by).count();
                        count.checked_sub(i).and_then(|i| s.split(by).nth(i))
                    }
                };
                Piece(piece.map_or(0..0, |p| within(s, p)))
            }
            (CallFn::Floor, [F(x)]) => Float(x.floor()),
            (CallFn::Ceil, [F(x)]) => Float(x.ceil()),
            (CallFn::Trunc, [F(x)]) => Float(x.trunc()),
            (CallFn::Exp, [F(x)]) => Float(x.exp()),
            (CallFn::Ln, [F(x)]) => Float(x.ln()),
            (CallFn::Log10, [F(x)]) => Float(x.log10()),
            (CallFn::Power, [F(x), F(y)]) => Float(x.powf(*y)),
            (CallFn::Mod, [F(x), F(y)]) => Float(x % y),
            (CallFn::AddMonths, [I(day), I(months)]) => Int(time::add_months(*day, *months).ok_or(Error::Overflow)?),
            _ => unreachable!("validated operand types"),
        })
    }
}

fn characters(s: &str) -> i64 {
    s.chars().count() as i64
}

/// Where `part`, a piece of `s`, is in it.
fn within(s: &str, part: &str) -> Range<usize> {
    let start = part.as_ptr() as usize - s.as_ptr() as usize;
    start..start + part.len()
}

/// The length of `s` without its last `n` characters.
fn end_without(s: &str, n: u64) -> usize {
    match usize::try_from(n).ok().and_then(|n| n.checked_sub(1)) {
        None if n == 0 => s.len(),
        None => 0,
        Some(before) => s.char_indices().nth_back(before).map_or(0, |(i, _)| i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CallFn::*;

    fn text(f: CallFn, args: &[Value]) -> String {
        let Value::Utf8(s) = f.apply(args).unwrap() else { panic!("{f:?}") };
        s
    }
    fn s(t: &str) -> Value {
        Value::Utf8(t.into())
    }

    #[test]
    fn pieces_follow_their_definition() {
        for t in ["", "a", "aéb", "日本語x", "a b"] {
            let all: Vec<char> = t.chars().collect();
            let n = all.len() as i64;
            let pick = |keep: &dyn Fn(i64) -> bool| all.iter().zip(1..).filter(|(_, i)| keep(*i)).map(|(c, _)| *c).collect::<String>();
            let numbers = [i64::MIN, -5, -4, -2, -1, 0, 1, 2, 3, 4, 5, i64::MAX];
            for a in numbers {
                let left = pick(&|i| if a < 0 { i <= n.saturating_add(a) } else { i <= a });
                let right = pick(&|i| if a < 0 { i > a.saturating_neg() } else { i > n.saturating_sub(a) });
                assert_eq!((text(Left, &[s(t), Value::Int64(a)]), text(Right, &[s(t), Value::Int64(a)])), (left, right), "{t} {a}");
                for b in numbers {
                    let want = pick(&|i| i >= a && i128::from(i) < i128::from(a) + i128::from(b));
                    assert_eq!(text(Part, &[s(t), Value::Int64(a), Value::Int64(b)]), want, "{t} {a} {b}");
                }
            }
            assert_eq!(Length.apply(&[s(t)]), Ok(Value::Int64(n)));
        }
    }

    #[test]
    fn splitting_and_replacing() {
        for (n, want) in [(1, "a"), (2, ""), (3, "b"), (4, ""), (0, ""), (-1, "b"), (-2, ""), (-3, "a"), (-4, ""), (i64::MIN, ""), (i64::MAX, "")] {
            assert_eq!(text(Split, &[s("a--b"), s("-"), Value::Int64(n)]), want, "{n}");
        }
        assert_eq!(text(Split, &[s("aaab"), s("aa"), Value::Int64(-1)]), "ab");
        assert_eq!(text(Split, &[s("ab"), s(""), Value::Int64(1)]), "ab");
        assert_eq!(text(Split, &[s("ab"), s(""), Value::Int64(-2)]), "");
        for (t, find, with, want) in [("aéaé", "é", "", "aa"), ("aaa", "aa", "b", "ba"), ("ab", "", "x", "ab"), ("", "a", "x", "")] {
            assert_eq!(text(Replace, &[s(t), s(find), s(with)]), want);
        }
        let long = "a".repeat(1 << 15);
        assert!(matches!(Replace.apply(&[s(&long), s("a"), s(&long)]), Err(Error::ResourceLimit(_))));
        for (t, find, want) in [("aéb", "b", 3), ("aéb", "", 1), ("aéb", "x", 0), ("", "", 1)] {
            assert_eq!(Position.apply(&[s(t), s(find)]), Ok(Value::Int64(want)));
        }
        assert_eq!([TrimLeft, TrimRight, Trim].map(|f| text(f, &[s("éa b é"), s("é ")])), ["a b é", "éa b", "a b"]);
        assert_eq!(text(Trim, &[s(" a "), s("")]), " a ");
    }

    #[test]
    fn months() {
        let day = |t| time::parse_date(t).unwrap();
        for (from, months, want) in [("2027-01-31", 1, "2027-02-28"), ("2028-02-29", -12, "2027-02-28"), ("2027-12-15", 1, "2028-01-15")] {
            assert_eq!(AddMonths.apply(&[Value::Int64(day(from)), Value::Int64(months)]), Ok(Value::Int64(day(want))));
        }
        for (d, m) in [(day("9999-12-01"), 1), (0, i64::MAX), (0, i64::MIN), (i64::MAX, 1), (i64::MIN, -1), (i64::MAX, 0)] {
            assert_eq!(AddMonths.apply(&[Value::Int64(d), Value::Int64(m)]), Err(Error::Overflow), "{d} {m}");
        }
    }

    #[test]
    fn names_and_types() {
        for f in CallFn::ALL {
            assert_eq!(CallFn::parse(f.name()), Some(f));
            let nulls: Vec<_> = f.inputs().iter().map(|_| Value::Null).collect();
            assert_eq!(f.apply(&nulls), Ok(Value::Null));
        }
    }
}
