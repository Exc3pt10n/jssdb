//! Several grouping keys as one integer.
//!
//! If every key takes few values, which bounds and dictionaries tell before the query runs,
//! a row's keys are numbered together: each key has a code, 0 for NULL, and the codes are the
//! digits of one number. Grouping then handles a single integer key without NULLs.

use super::*;

enum Digit<'a> {
    Int { min: i64 },
    Code(&'a Dictionary),
    Text(Merged<'a>),
    Bool,
}

/// Texts from several places, in ascending order.
struct Merged<'a> {
    entries: Vec<&'a str>,
    /// For each dictionary, where its entries are.
    places: Vec<(&'a Dictionary, Vec<u32>)>,
}

/// Remembers the code of strings by their place in memory, because a join repeats
/// references to the same few strings. They must live as long as the query's tables.
#[derive(Default)]
pub(super) struct Seen<'a>(Vec<(&'a str, u32)>);

impl<'a> Seen<'a> {
    const SLOTS: usize = 1024;

    #[inline]
    #[allow(clippy::ptr_arg)]
    fn code(&mut self, s: &Cow<'a, str>, find: impl Fn(&str) -> u32) -> u32 {
        let Cow::Borrowed(s) = s else { return find(s) };
        if self.0.is_empty() {
            self.0 = vec![("", find("")); Self::SLOTS];
        }
        let place = s.as_ptr() as usize;
        let slot = &mut self.0[(place ^ place >> 10) % Self::SLOTS];
        if !std::ptr::eq(slot.0, *s) {
            *slot = (s, find(s));
        }
        slot.1
    }
}

/// More are not worth sorting.
const MAX_MERGED: usize = 1 << 16;

impl<'a> Merged<'a> {
    fn new(texts: Texts<'a>) -> Option<Self> {
        let Texts { dictionaries, literals: mut entries } = texts;
        if dictionaries.iter().map(|d| d.len()).sum::<usize>() > MAX_MERGED {
            return None;
        }
        let all = |d: &'a Dictionary| (0..d.len() as u32).map(|c| d.get(c));
        dictionaries.iter().for_each(|d| entries.extend(all(d)));
        entries.sort_unstable();
        entries.dedup();
        let mut merged = Merged { entries, places: vec![] };
        merged.places = dictionaries.iter().map(|d| (*d, all(d).map(|s| merged.find(s)).collect())).collect();
        Some(merged)
    }

    fn find(&self, s: &str) -> u32 {
        self.entries.partition_point(|e| *e < s) as u32
    }
}

/// An integer for packed keys.
pub(super) trait Packed: Copy {
    fn of(code: i64) -> Self;
    /// Put another digit behind this number.
    fn append(self, codes: i64, code: i64) -> Self;
}

macro_rules! packed {
    ($($t:ty)*) => {
        $(impl Packed for $t {
            #[inline(always)]
            fn of(code: i64) -> $t {
                code as $t
            }

            #[inline(always)]
            fn append(self, codes: i64, code: i64) -> $t {
                self.wrapping_mul(codes as $t).wrapping_add(code as $t)
            }
        })*
    };
}
packed!(i64 u16);

pub(super) struct Packing<'a> {
    /// With the number of codes. The last one changes fastest.
    digits: Vec<(Digit<'a>, u64)>,
    /// All packed keys are below.
    pub(super) size: u64,
}

impl<'a> Packing<'a> {
    pub(super) fn new(keys: &'a [(String, Expr)], types: &[DataType], input: &'a Node, exec: &Exec<'a>) -> Option<Self> {
        let (mut digits, mut size) = (vec![], 1u64);
        for ((_, e), ty) in keys.iter().zip(types) {
            let (digit, values) = match ty {
                DataType::Int64 => {
                    let (min, max) = exec.expr_bounds(e, input)?;
                    (Digit::Int { min }, max.wrapping_sub(min) as u64)
                }
                DataType::Utf8 => {
                    let mut texts = Texts::default();
                    if !exec.expr_texts(e, input, &mut texts) {
                        return None;
                    }
                    if let ([d], []) = (&texts.dictionaries[..], &texts.literals[..]) {
                        (Digit::Code(d), d.len() as u64 - 1)
                    } else {
                        let merged = Merged::new(texts)?;
                        let last = merged.entries.len().saturating_sub(1) as u64;
                        (Digit::Text(merged), last)
                    }
                }
                DataType::Bool => (Digit::Bool, 1),
                _ => return None,
            };
            // One more than the largest value's distance, and one for NULL.
            let codes = values.checked_add(2)?;
            size = size.checked_mul(codes).filter(|s| *s <= 1 << 62)?;
            digits.push((digit, codes));
        }
        Some(Packing { digits, size })
    }

    /// Rows that are not live may hold anything, and get any number.
    pub(super) fn pack(&self, keys: &[Vector<'a>], live: &[u64], len: usize, seen: &mut Vec<Seen<'a>>) -> Vector<'static> {
        let mut out: Vec<i64> = vec![];
        self.pack_into(keys, live, len, seen, &mut out);
        Vector { data: Data::I64(out.into()), valid: None }
    }

    /// The same for an empty `out`, whose type must have room for all packed keys.
    pub(super) fn pack_into<T: Packed>(&self, keys: &[Vector<'a>], live: &[u64], len: usize, seen: &mut Vec<Seen<'a>>, out: &mut Vec<T>) {
        seen.resize_with(keys.len(), Seen::default);
        for (((digit, codes), v), seen) in self.digits.iter().zip(keys).zip(seen) {
            let codes = *codes as i64;
            // Each case gets its own loops for the first key and for keys without NULLs.
            macro_rules! add {
                (|$i:ident| $code:expr) => {
                    if out.is_empty() {
                        out.extend((0..len).map(|$i| T::of($code)));
                    } else {
                        out.iter_mut().enumerate().for_each(|($i, o)| *o = o.append(codes, $code));
                    }
                };
            }
            macro_rules! push {
                (|$i:ident| $code:expr) => {
                    match &v.valid {
                        None => add!(|$i| ($code).wrapping_add(1)),
                        Some(valid) => add!(|$i| if get_bit(valid, $i) { ($code).wrapping_add(1) } else { 0 }),
                    }
                };
            }
            match (digit, &v.data) {
                (Digit::Int { min }, Data::I64(d)) => {
                    let d = &d[..len];
                    push!(|i| d[i].wrapping_sub(*min))
                }
                (Digit::Int { min }, Data::NarrowI64(n, start)) => {
                    let first = n.base().wrapping_sub(*min);
                    each_width!(n.codes(), d => {
                        let d = &d[*start..start + len];
                        push!(|i| first.wrapping_add(i64::from(d[i])))
                    })
                }
                (Digit::Int { min }, Data::ConstI64(c)) => {
                    let c = c.wrapping_sub(*min);
                    push!(|_i| c)
                }
                (Digit::Code(d), Data::Dict(c, e)) if std::ptr::eq(*d, *e) => {
                    let c = &c[..len];
                    push!(|i| i64::from(c[i]))
                }
                (Digit::Bool, Data::Bool(b)) => push!(|i| i64::from(get_bit(b, i))),
                // Text that was spelled out on the way here.
                (Digit::Text(m), Data::Dict(c, d)) if let Some((_, places)) = m.places.iter().find(|p| std::ptr::eq(p.0, *d)) => {
                    let c = &c[..len];
                    push!(|i| i64::from(places[c[i] as usize]))
                }
                (Digit::Text(m), Data::ConstStr(s)) => {
                    let place = i64::from(m.find(s));
                    push!(|_i| place)
                }
                // Only NULLs, which outer joins add.
                (Digit::Code(_), Data::ConstStr(_)) => push!(|_i| 0i64),
                // Plain text, or some that was spelled out on the way here.
                (Digit::Text(_) | Digit::Code(_), text @ (Data::Str(_) | Data::Texts(..) | Data::Flat(..))) => {
                    let find = |s: &str| match digit {
                        Digit::Code(d) => d.lower_bound(s).0,
                        Digit::Text(m) => m.find(s),
                        _ => unreachable!("a text key"),
                    };
                    let valid = active(live, &v.valid);
                    let mut code = |i| match text {
                        Data::Str(s) => seen.code(&s[i], find),
                        Data::Flat(..) => find(text.text(i)),
                        _ => seen.code(&text.shared(i), find),
                    };
                    push!(|i| if get_bit(&valid, i) { i64::from(code(i)) } else { 0 })
                }
                _ => unreachable!("validated key types"),
            }
        }
    }

    /// The columns of keys that belong to some packed keys.
    pub(super) fn unpack(&self, mut packed: Vec<i64>) -> Vec<Vector<'a>> {
        let last = |(digit, codes): &(Digit<'a>, u64)| {
            let own = split_last(&mut packed, *codes);
            let valid = own.contains(&0).then(|| k::pack(own.len(), |i| own[i] != 0).into());
            // The value of a NULL is never looked at, but must be a possible one.
            let data = match digit {
                Digit::Int { min } => Data::I64(own.into_iter().map(|c| min.wrapping_add(c.max(1) - 1)).collect::<Vec<_>>().into()),
                Digit::Code(d) => Data::Dict(own.iter().map(|c| (c.max(&1) - 1) as u32).collect(), d),
                Digit::Text(m) => {
                    let text = |c: &i64| Cow::Borrowed(m.entries.get((c.max(&1) - 1) as usize).copied().unwrap_or(""));
                    Data::Str(own.iter().map(text).collect())
                }
                Digit::Bool => Data::Bool(k::pack(own.len(), |i| own[i] == 2).into()),
            };
            Vector { data, valid }
        };
        let mut cols: Vec<_> = self.digits.iter().rev().map(last).collect();
        cols.reverse();
        cols
    }
}

/// Take the last digit with `codes` values off each number, which is below 2^62.
fn split_last(numbers: &mut [i64], codes: u64) -> Vec<i64> {
    // Multiplying is several times faster than dividing. The quotient is then too small
    // by one at most: `inverse` is less than one below 2^64 / codes.
    let inverse = u64::MAX / codes;
    let one = |n: &mut i64| {
        let mut quotient = ((u128::from(*n as u64) * u128::from(inverse)) >> 64) as u64;
        let mut rest = *n as u64 - quotient * codes;
        if rest >= codes {
            (quotient, rest) = (quotient + 1, rest - codes);
        }
        *n = quotient as i64;
        rest as i64
    };
    numbers.iter_mut().map(one).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_digit_is_exact() {
        for codes in [2, 3, 7, 13, 1000, 65_537, 3 << 40, (1 << 62) - 1, 1 << 62] {
            let near = |n: u64| (n.saturating_sub(3)..=n + 3).filter(|n| *n < 1 << 62);
            let numbers = [0, codes, 2 * codes, (1 << 61) / codes * codes, (1 << 62) / codes * codes, 1 << 62];
            let numbers: Vec<i64> = numbers.into_iter().flat_map(near).map(|n| n as i64).collect();
            let mut rest = numbers.clone();
            let digits = split_last(&mut rest, codes);
            for ((n, rest), digit) in numbers.iter().zip(rest).zip(digits) {
                assert_eq!((n / codes as i64, n % codes as i64), (rest, digit), "{n} by {codes}");
            }
        }
    }
}
