//! Filters of several parts: what was dropped by one part need not go through the next, and what several parts compute
//! alike is computed once.

use super::*;

/// Values that are looked for by comparing with each of them.
const MAX_LISTED: usize = 64;

impl<'a> Batch<'a> {
    /// `keep` for the parts of an AND one after the other, as long as the later ones cannot fail: those must raise
    /// their errors for all rows. The batch may get smaller on the way.
    pub(super) fn sieve(&mut self, predicate: &'a Expr, simd: SimdLevel) -> Result<bool> {
        match predicate {
            Expr::And(a, b) if infallible(b) => {
                if !self.sieve(a, simd)? {
                    return Ok(false);
                }
                self.compact();
                self.sieve(b, simd)
            }
            _ => self.keep(predicate, simd),
        }
    }
}

/// The `x` and the values of `x = 1 OR x = 2 OR ...`, if there are at least three. NULL is none of them.
fn listed(e: &Expr) -> Option<(&Expr, Vec<&Value>)> {
    fn collect<'e>(e: &'e Expr, x: &mut Option<&'e Expr>, values: &mut Vec<&'e Value>) -> bool {
        match e {
            Expr::Or(a, b) => collect(a, x, values) && collect(b, x, values),
            Expr::Compare(CmpOp::Eq, a, v) => match &**v {
                Expr::Literal(_, v @ (Value::Int64(_) | Value::Utf8(_))) if values.len() < MAX_LISTED => {
                    values.push(v);
                    **x.get_or_insert(a) == **a
                }
                _ => false,
            },
            _ => false,
        }
    }
    let (mut x, mut values) = (None, vec![]);
    let all = collect(e, &mut x, &mut values) && values.len() > 2;
    let x = x?;
    let simple = match x {
        Expr::Text(_, x) => matches!(**x, Expr::Column(_)),
        x => matches!(x, Expr::Column(_)),
    };
    (all && simple).then_some((x, values))
}

/// A text of at most seven bytes as a number, which is faster to compare.
#[inline]
fn short(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() > 7 {
        return None;
    }
    Some(b.iter().fold(b.len() as u64, |n, b| n << 8 | u64::from(*b)))
}

impl<'a> Eval<'_, 'a> {
    /// The value of an OR that compares the same expression with several constants.
    pub(super) fn among(&self, e: &'a Expr) -> Result<Option<Vector<'a>>> {
        let Some((x, values)) = listed(e) else { return Ok(None) };
        // Cutting a piece out of a text needs no place to keep it in.
        let (x, cut) = match x {
            Expr::Text(TextFn::Substring { skip, take }, x) => (&**x, Some((*skip, *take))),
            x => (x, None),
        };
        let v = self.eval(x)?;
        let n = self.batch.len;
        let live = active(self.sel, &v.valid);
        let mut out = vec![0u64; n.div_ceil(64)];
        let mut mark = |i: usize, hit: bool| out[i / 64] |= u64::from(hit) << (i % 64);
        match &v.data {
            Data::I64(_) | Data::ConstI64(_) => {
                let list: Vec<i64> = values.iter().filter_map(|v| if let Value::Int64(v) = v { Some(*v) } else { None }).collect();
                let at = |i: usize| if let Data::I64(d) = &v.data { d[i] } else { int_at(&v, i).unwrap_or(0) };
                k::for_each_set(&live, |i| mark(i, list.iter().fold(false, |hit, x| hit | (*x == at(i)))));
            }
            Data::Dict(codes, d) if cut.is_none() => {
                let list: Vec<u32> = values.iter().filter_map(|v| match v {
                    Value::Utf8(s) => Some(d.lower_bound(s)).filter(|(_, found)| *found).map(|(at, _)| at),
                    _ => None,
                }).collect();
                k::for_each_set(&live, |i| mark(i, list.iter().fold(false, |hit, x| hit | (*x == codes[i]))));
            }
            _ => {
                let list: Vec<&str> = values.iter().filter_map(|v| if let Value::Utf8(s) = v { Some(s.as_str()) } else { None }).collect();
                let text = |i: usize| match cut {
                    Some((skip, take)) => jssdb_jqir::substring(v.data.text(i), skip, take),
                    None => v.data.text(i),
                };
                match list.iter().map(|s| short(s)).collect::<Option<Vec<_>>>() {
                    Some(list) => k::for_each_set(&live, |i| {
                        mark(i, short(text(i)).is_some_and(|x| list.iter().fold(false, |hit, y| hit | (x == *y))));
                    }),
                    None => k::for_each_set(&live, |i| mark(i, list.contains(&text(i)))),
                }
            }
        }
        Ok(Some(Vector { data: Data::Bool(out.into()), valid: v.valid }))
    }
}

/// Two columns of numbers that are kept alike, compared without spelling the numbers out.
pub(super) fn alike(op: CmpOp, a: &Vector, b: &Vector, len: usize, simd: SimdLevel) -> Option<Vec<u64>> {
    use jssdb_storage::Codes;
    let (Data::NarrowI64(a, i), Data::NarrowI64(b, j)) = (&a.data, &b.data) else { return None };
    if a.base() != b.base() {
        return None;
    }
    macro_rules! compare {
        ($a:expr, $b:expr) => {{
            let (a, b) = (&$a[*i..*i + len], &$b[*j..*j + len]);
            #[cfg(target_arch = "x86_64")]
            if simd == SimdLevel::Avx2 {
                // SAFETY: AVX2 support was detected at runtime.
                return Some(unsafe { compare_avx2(op, a, b) });
            }
            let _ = simd;
            Some(compare(op, a, b))
        }};
    }
    match (a.codes(), b.codes()) {
        (Codes::U8(a), Codes::U8(b)) => compare!(a, b),
        (Codes::U16(a), Codes::U16(b)) => compare!(a, b),
        (Codes::U32(a), Codes::U32(b)) => compare!(a, b),
        _ => None,
    }
}

/// The same code, for which the compiler may use the larger registers.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
fn compare_avx2<T: Copy + Ord>(op: CmpOp, a: &[T], b: &[T]) -> Vec<u64> {
    compare(op, a, b)
}

#[inline(always)]
fn compare<T: Copy + Ord>(op: CmpOp, a: &[T], b: &[T]) -> Vec<u64> {
    #[inline(always)]
    fn bits<T: Copy>(a: &[T], b: &[T], f: impl Fn(T, T) -> bool) -> Vec<u64> {
        let word = |(a, b): (&[T], &[T])| {
            // First bytes and then bits, since the compiler finds registers for both steps.
            let mut hits = [0u8; 64];
            hits.iter_mut().zip(a.iter().zip(b)).for_each(|(h, (x, y))| *h = u8::from(f(*x, *y)));
            // The ones of eight bytes move next to each other into the highest byte.
            let eight = |b: &[u8; 8]| u64::from_le_bytes(*b).wrapping_mul(0x0102_0408_1020_4080) >> 56;
            hits.as_chunks::<8>().0.iter().enumerate().fold(0, |w, (i, b)| w | eight(b) << (8 * i))
        };
        a.chunks(64).zip(b.chunks(64)).map(word).collect()
    }
    match op {
        CmpOp::Eq => bits(a, b, |x, y| x == y),
        CmpOp::Ne => bits(a, b, |x, y| x != y),
        CmpOp::Lt => bits(a, b, |x, y| x < y),
        CmpOp::Le => bits(a, b, |x, y| x <= y),
        CmpOp::Gt => bits(a, b, |x, y| x > y),
        CmpOp::Ge => bits(a, b, |x, y| x >= y),
    }
}
