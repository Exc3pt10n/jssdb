//! Vectorized, morsel-parallel execution. A logical plan is lowered to physical
//! pipelines that push batches of up to `BATCH` rows into an aggregate or result.
//!
//! A batch carries a selection bitmap instead of being compacted, so filters copy
//! nothing. Expressions run over whole batches. Data-dependent errors count only
//! on rows that are selected and non-null, which matches row-at-a-time semantics.

mod join;
mod sort;
mod window;

use crate::workers::spread;
use crate::memory::{Held, Memory, heap, reserve, row_bytes};
use crate::{kernels as k, sort_rows};
use jssdb_jqir::{
    AggFunc, Aggregate, ArithOp, CmpOp, Expr, Node, SortKey, TextFn, ValidatedPlan, expr_field, node_schema,
    node_width,
};
use jssdb_storage::{Column, ColumnData, Database, Dictionary, ZONE_ROWS, Zones, get_bit};
use jssdb_types::{
    BinnedSum, Cancel, DataType, Error, ExactSum, Result, Schema, Value, canonical_f64, cmp_f64,
};
use join::JoinTable;
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Default rows per batch. A multiple of 64, so storage bitmaps slice by word.
pub const BATCH: usize = 2048;
/// Batches claimed at once by a worker; also the least work worth a thread.
const MORSEL_BATCHES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimdLevel {
    Portable,
    Avx2,
}

impl SimdLevel {
    pub fn detect() -> Self {
        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("popcnt") {
            return SimdLevel::Avx2;
        }
        SimdLevel::Portable
    }
}

/// Private fields: `SimdLevel::Avx2` is reachable only through detection.
#[derive(Clone, Copy, Debug)]
pub struct VectorOptions {
    batch: usize,
    threads: usize,
    simd: SimdLevel,
}

impl Default for VectorOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        VectorOptions { batch: BATCH, threads, simd: SimdLevel::detect() }
    }
}

impl VectorOptions {
    pub fn portable() -> Self {
        VectorOptions { simd: SimdLevel::Portable, ..Self::default() }
    }
    /// Upper bound on worker threads for one query.
    pub fn with_threads(self, threads: usize) -> Self {
        VectorOptions { threads: threads.max(1), ..self }
    }
    /// The share of the threads for one of `running` queries, at least one thread.
    pub fn split(self, running: usize) -> Self {
        self.with_threads(self.threads / running.max(1))
    }
    /// Rounded up to a multiple of 64 and capped at 2^20.
    pub fn with_batch(self, rows: usize) -> Self {
        VectorOptions { batch: rows.clamp(1, 1 << 20).next_multiple_of(64), ..self }
    }
}

type Bits<'a> = Cow<'a, [u64]>;

#[derive(Clone)]
enum Data<'a> {
    I64(Cow<'a, [i64]>),
    F64(Cow<'a, [f64]>),
    Bool(Bits<'a>),
    Str(Vec<Cow<'a, str>>),
    /// Text as codes into a sorted dictionary.
    Dict(Cow<'a, [u32]>, &'a Dictionary),
    ConstI64(i64),
    ConstF64(f64),
    ConstStr(&'a str),
    /// A column no later operator reads; never evaluated.
    Unused,
}

impl<'a> Data<'a> {
    fn slice(&self, start: usize, len: usize) -> Data<'a> {
        let range = start..start + len;
        match self {
            Data::I64(d) => Data::I64(d[range].to_vec().into()),
            Data::F64(d) => Data::F64(d[range].to_vec().into()),
            Data::Bool(b) => Data::Bool(b[start / 64..range.end.div_ceil(64)].to_vec().into()),
            Data::Str(s) => Data::Str(s[range].to_vec()),
            Data::Dict(c, d) => Data::Dict(c[range].to_vec().into(), d),
            constant => constant.clone(),
        }
    }

    fn text(&self, i: usize) -> &str {
        match self {
            Data::Str(s) => &s[i],
            Data::Dict(c, d) => d.get(c[i]),
            Data::ConstStr(s) => s,
            _ => unreachable!("validated operand types"),
        }
    }

    /// Like `text`, but it outlives the batch.
    fn shared(&self, i: usize) -> Cow<'a, str> {
        match self {
            Data::Str(s) => s[i].clone(),
            Data::Dict(c, d) => d.get(c[i]).into(),
            Data::ConstStr(s) => (*s).into(),
            _ => unreachable!("validated operand types"),
        }
    }
}

#[derive(Clone)]
struct Vector<'a> {
    data: Data<'a>,
    /// Set bits are non-null; `None` means no NULLs.
    valid: Option<Bits<'a>>,
}

struct Batch<'a> {
    len: usize,
    cols: Vec<Vector<'a>>,
    /// Live rows. Bits at or beyond `len` are zero.
    sel: Bits<'a>,
}

fn ones(len: usize) -> Vec<u64> {
    let mut v = vec![u64::MAX; len.div_ceil(64)];
    if len % 64 != 0 {
        *v.last_mut().unwrap() = (1 << (len % 64)) - 1;
    }
    v
}

fn zip(a: &[u64], b: &[u64], f: impl Fn(u64, u64) -> u64) -> Vec<u64> {
    a.iter().zip(b).map(|(x, y)| f(*x, *y)).collect()
}

fn both_valid<'a>(a: Option<Bits<'a>>, b: Option<Bits<'a>>) -> Option<Bits<'a>> {
    match (a, b) {
        (Some(a), Some(b)) => Some(zip(&a, &b, |x, y| x & y).into()),
        (a, b) => a.or(b),
    }
}

/// Rows that are both selected and non-null.
fn active<'s>(sel: &'s [u64], valid: &Option<Bits>) -> Cow<'s, [u64]> {
    match valid {
        Some(v) => zip(sel, v, |x, y| x & y).into(),
        None => sel.into(),
    }
}

fn read_column(c: &Column, start: usize, len: usize) -> Vector<'_> {
    let words = start / 64..(start + len).div_ceil(64);
    let data = match c.data() {
        ColumnData::Int64(d) => Data::I64(d[start..start + len].into()),
        ColumnData::Float64(d) => Data::F64(d[start..start + len].into()),
        ColumnData::Bool(b) => Data::Bool(b[words.clone()].into()),
        ColumnData::Utf8 { offsets, bytes } => Data::Str(
            offsets[start..=start + len].windows(2).map(|w| bytes[w[0]..w[1]].into()).collect(),
        ),
        ColumnData::Dictionary { codes, dictionary } => {
            Data::Dict(codes[start..start + len].into(), dictionary)
        }
    };
    Vector { data, valid: c.validity().map(|v| v[words].into()) }
}

impl<'a> Vector<'a> {
    /// Memory held, without what is borrowed from a table.
    fn bytes(&self) -> usize {
        #[allow(clippy::ptr_arg)]
        fn array<T: Clone>(d: &Cow<[T]>) -> usize {
            if let Cow::Owned(d) = d { d.capacity() * size_of::<T>() } else { 0 }
        }
        let data = match &self.data {
            Data::I64(d) => array(d),
            Data::F64(d) => array(d),
            Data::Bool(d) => array(d),
            Data::Dict(d, _) => array(d),
            Data::Str(s) => s.capacity() * size_of::<Cow<str>>() + s.iter().map(owned).sum::<usize>(),
            _ => 0,
        };
        data + self.valid.as_ref().map_or(0, array)
    }

    /// Rows `start..start + len`; `start` must be a multiple of 64.
    fn slice(&self, start: usize, len: usize) -> Vector<'a> {
        let words = start / 64..(start + len).div_ceil(64);
        let valid = self.valid.as_ref().map(|b| b[words].to_vec().into());
        Vector { data: self.data.slice(start, len), valid }
    }

    fn value(&self, i: usize) -> Value {
        if self.valid.as_ref().is_some_and(|v| !get_bit(v, i)) {
            return Value::Null;
        }
        match &self.data {
            Data::I64(d) => Value::Int64(d[i]),
            Data::F64(d) => Value::Float64(d[i]),
            Data::Bool(b) => Value::Bool(get_bit(b, i)),
            Data::Str(_) | Data::Dict(..) => Value::Utf8(self.data.text(i).to_string()),
            Data::ConstI64(c) => Value::Int64(*c),
            Data::ConstF64(c) => Value::Float64(*c),
            Data::ConstStr(s) => Value::Utf8(s.to_string()),
            Data::Unused => unreachable!("pruned column"),
        }
    }
}

/// Bind two same-typed operands to index closures, so constants are not
/// broadcast and each shape gets its own monomorphic loop.
macro_rules! operands {
    ($a:expr, $b:expr, $col:ident, $konst:ident, |$x:ident, $y:ident| $body:expr) => {
        match (&$a, &$b) {
            (Data::$col(p), Data::$col(q)) => {
                let ($x, $y) = (|i: usize| p[i], |i: usize| q[i]);
                $body
            }
            (Data::$col(p), Data::$konst(q)) => {
                let ($x, $y) = (|i: usize| p[i], |_: usize| *q);
                $body
            }
            (Data::$konst(p), Data::$col(q)) => {
                let ($x, $y) = (|_: usize| *p, |i: usize| q[i]);
                $body
            }
            (Data::$konst(p), Data::$konst(q)) => {
                let ($x, $y) = (|_: usize| *p, |_: usize| *q);
                $body
            }
            _ => unreachable!("validated operand types"),
        }
    };
}

/// Compare against a string by finding its place in the dictionary once.
fn compare_codes(op: CmpOp, codes: &[u32], d: &Dictionary, s: &str) -> Vec<u64> {
    let (at, found) = d.lower_bound(s);
    let after = at + u32::from(found);
    let n = codes.len();
    match op {
        CmpOp::Eq if !found => vec![0; n.div_ceil(64)],
        CmpOp::Ne if !found => ones(n),
        CmpOp::Eq => k::pack(n, |i| codes[i] == at),
        CmpOp::Ne => k::pack(n, |i| codes[i] != at),
        CmpOp::Lt => k::pack(n, |i| codes[i] < at),
        CmpOp::Ge => k::pack(n, |i| codes[i] >= at),
        CmpOp::Le => k::pack(n, |i| codes[i] < after),
        CmpOp::Gt => k::pack(n, |i| codes[i] >= after),
    }
}

struct Eval<'b, 'a> {
    batch: &'b Batch<'a>,
    /// Rows whose errors count: the live ones, or fewer inside an `if`.
    sel: &'b [u64],
    simd: SimdLevel,
}

impl<'a> Eval<'_, 'a> {
    fn eval(&self, e: &'a Expr) -> Result<Vector<'a>> {
        let n = self.batch.len;
        Ok(match e {
            Expr::Column(i) => self.batch.cols[*i].clone(),
            Expr::Literal(ty, v) => {
                let valid = v.is_null().then(|| vec![0; n.div_ceil(64)].into());
                let data = match (ty, v) {
                    (_, Value::Int64(c)) => Data::ConstI64(*c),
                    (_, Value::Float64(c)) => Data::ConstF64(*c),
                    (_, Value::Utf8(s)) => Data::ConstStr(s),
                    (_, Value::Bool(true)) => Data::Bool(ones(n).into()),
                    (DataType::Int64, _) => Data::ConstI64(0),
                    (DataType::Float64, _) => Data::ConstF64(0.0),
                    (DataType::Utf8, _) => Data::ConstStr(""),
                    (DataType::Bool, _) => Data::Bool(vec![0; n.div_ceil(64)].into()),
                };
                Vector { data, valid }
            }
            Expr::Arith(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                self.arith(*op, a, b)?
            }
            Expr::Compare(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                let bits = self.compare(*op, &a.data, &b.data);
                Vector { data: Data::Bool(bits.into()), valid: both_valid(a.valid, b.valid) }
            }
            Expr::And(a, b) => self.kleene(self.eval(a)?, self.eval(b)?, false),
            Expr::Or(a, b) => self.kleene(self.eval(a)?, self.eval(b)?, true),
            Expr::Not(a) => {
                let a = self.eval(a)?;
                let bits = zip(self.bools(&a), &ones(n), |x, all| !x & all);
                Vector { data: Data::Bool(bits.into()), valid: a.valid }
            }
            Expr::IsNull(a) => {
                let bits = match self.eval(a)?.valid {
                    Some(v) => zip(&v, &ones(n), |x, all| !x & all),
                    None => vec![0; n.div_ceil(64)],
                };
                Vector { data: Data::Bool(bits.into()), valid: None }
            }
            Expr::ToF64(a) => {
                let a = self.eval(a)?;
                let data = match &a.data {
                    Data::I64(d) => Data::F64(d.iter().map(|x| *x as f64).collect()),
                    Data::ConstI64(c) => Data::ConstF64(*c as f64),
                    _ => unreachable!("validated operand types"),
                };
                Vector { data, valid: a.valid }
            }
            Expr::DatePart(p, a) => {
                let a = self.eval(a)?;
                let data = match &a.data {
                    Data::I64(d) => Data::I64(d.iter().map(|x| p.of(*x)).collect()),
                    Data::ConstI64(c) => Data::ConstI64(p.of(*c)),
                    _ => unreachable!("validated operand types"),
                };
                Vector { data, valid: a.valid }
            }
            Expr::If(c, a, b) => {
                let c = self.eval(c)?;
                let yes = active(self.bools(&c), &c.valid);
                let part = |e, sel: Vec<u64>| Eval { sel: &sel, ..*self }.eval(e);
                let a = part(a, zip(self.sel, &yes, |s, y| s & y))?;
                let b = part(b, zip(self.sel, &yes, |s, y| s & !y))?;
                self.choose(&yes, a, b)
            }
            Expr::Text(f, a) => {
                let a = self.eval(a)?;
                Vector { data: self.text_fn(f, &a.data), valid: a.valid }
            }
        })
    }

    /// Row by row `a` where the bit in `yes` is set, else `b`.
    fn choose(&self, yes: &[u64], a: Vector<'a>, b: Vector<'a>) -> Vector<'a> {
        let n = self.batch.len;
        let bits = |a: &[u64], b: &[u64]| -> Bits<'a> {
            let picked = yes.iter().zip(a).zip(b).map(|((y, a), b)| y & a | !y & b);
            picked.collect::<Vec<_>>().into()
        };
        let data = match (&a.data, &b.data) {
            (Data::Bool(x), Data::Bool(y)) => Data::Bool(bits(x, y)),
            (Data::I64(_) | Data::ConstI64(_), _) => operands!(a.data, b.data, I64, ConstI64, |x, y| {
                Data::I64((0..n).map(|i| if get_bit(yes, i) { x(i) } else { y(i) }).collect())
            }),
            (Data::F64(_) | Data::ConstF64(_), _) => operands!(a.data, b.data, F64, ConstF64, |x, y| {
                Data::F64((0..n).map(|i| if get_bit(yes, i) { x(i) } else { y(i) }).collect())
            }),
            (x, y) => {
                let pick = |i| if get_bit(yes, i) { x.shared(i) } else { y.shared(i) };
                Data::Str((0..n).map(pick).collect())
            }
        };
        let valid = (a.valid.is_some() || b.valid.is_some()).then(|| {
            let all = ones(n);
            bits(&active(&all, &a.valid), &active(&all, &b.valid))
        });
        Vector { data, valid }
    }

    /// These cannot fail, so rows that do not count are skipped.
    fn text_fn(&self, f: &TextFn, a: &Data<'a>) -> Data<'a> {
        let n = self.batch.len;
        match f {
            TextFn::ByteLength => Data::I64((0..n).map(|i| a.text(i).len() as i64).collect()),
            TextFn::Like(l) => Data::Bool(match a {
                // Try each entry of a small dictionary once instead of each row.
                Data::Dict(codes, d) if d.len() <= n => {
                    let hits: Vec<bool> = (0..d.len()).map(|c| l.matches(d.get(c as u32))).collect();
                    k::pack(n, |i| hits[codes[i] as usize]).into()
                }
                _ => k::pack(n, |i| get_bit(self.sel, i) && l.matches(a.text(i))).into(),
            }),
            TextFn::Lower | TextFn::Upper => {
                let change = if *f == TextFn::Lower { jssdb_jqir::lower } else { jssdb_jqir::upper };
                let one = |i| match a.shared(i) {
                    _ if !get_bit(self.sel, i) => "".into(),
                    Cow::Borrowed(s) => change(s),
                    Cow::Owned(s) => change(&s).into_owned().into(),
                };
                Data::Str((0..n).map(one).collect())
            }
            TextFn::Substring { skip, take } => {
                let one = |i| match a.shared(i) {
                    _ if !get_bit(self.sel, i) => "".into(),
                    Cow::Borrowed(s) => jssdb_jqir::substring(s, *skip, *take).into(),
                    Cow::Owned(s) => jssdb_jqir::substring(&s, *skip, *take).to_string().into(),
                };
                Data::Str((0..n).map(one).collect())
            }
            TextFn::Replace(r) => {
                let mut slots = r.slots();
                let mut one = |i| match a.shared(i) {
                    _ if !get_bit(self.sel, i) => "".into(),
                    Cow::Borrowed(s) => r.replace(s, &mut slots),
                    Cow::Owned(s) => r.replace(&s, &mut slots).into_owned().into(),
                };
                Data::Str((0..n).map(&mut one).collect())
            }
        }
    }

    fn bools<'v>(&self, v: &'v Vector<'a>) -> &'v [u64] {
        match &v.data {
            Data::Bool(b) => b,
            _ => unreachable!("validated operand types"),
        }
    }

    /// Kleene AND (`dominant` = false) or OR (`dominant` = true).
    fn kleene(&self, a: Vector<'a>, b: Vector<'a>, dominant: bool) -> Vector<'a> {
        let (x, y) = (self.bools(&a), self.bools(&b));
        let bits = if dominant { zip(x, y, |p, q| p | q) } else { zip(x, y, |p, q| p & q) };
        if a.valid.is_none() && b.valid.is_none() {
            return Vector { data: Data::Bool(bits.into()), valid: None };
        }
        // NULL slots may hold any bit, so derive both outputs from known-true
        // and known-false sets instead of trusting `bits`.
        let all = ones(self.batch.len);
        let (va, vb) = (active(&all, &a.valid), active(&all, &b.valid));
        let known = |v: &[u64], bits: &[u64], want: bool| {
            zip(v, bits, |v, b| v & if want { b } else { !b })
        };
        let (ta, tb) = (known(&va, x, true), known(&vb, y, true));
        let (fa, fb) = (known(&va, x, false), known(&vb, y, false));
        let (t, f) = if dominant {
            (zip(&ta, &tb, |p, q| p | q), zip(&fa, &fb, |p, q| p & q))
        } else {
            (zip(&ta, &tb, |p, q| p & q), zip(&fa, &fb, |p, q| p | q))
        };
        let valid = zip(&t, &f, |p, q| p | q);
        Vector { data: Data::Bool(t.into()), valid: Some(valid.into()) }
    }

    fn compare(&self, op: CmpOp, a: &Data<'a>, b: &Data<'a>) -> Vec<u64> {
        let n = self.batch.len;
        match (a, b) {
            (Data::I64(d), Data::ConstI64(c)) => k::cmp_i64_const(op, d, *c, self.simd),
            (Data::ConstI64(c), Data::I64(d)) => k::cmp_i64_const(op.flip(), d, *c, self.simd),
            (Data::F64(d), Data::ConstF64(c)) => k::cmp_f64_const(op, d, *c, self.simd),
            (Data::ConstF64(c), Data::F64(d)) => k::cmp_f64_const(op.flip(), d, *c, self.simd),
            (Data::Bool(x), Data::Bool(y)) => {
                k::pack(n, |i| op.matches(get_bit(x, i).cmp(&get_bit(y, i))))
            }
            (Data::I64(_) | Data::ConstI64(_), _) => {
                operands!(*a, *b, I64, ConstI64, |x, y| k::pack(n, |i| op.matches(x(i).cmp(&y(i)))))
            }
            (Data::F64(_) | Data::ConstF64(_), _) => {
                operands!(*a, *b, F64, ConstF64, |x, y| k::pack(n, |i| op
                    .matches(cmp_f64(x(i), y(i)))))
            }
            (Data::Dict(c, d), Data::ConstStr(s)) => compare_codes(op, c, d, s),
            (Data::ConstStr(s), Data::Dict(c, d)) => compare_codes(op.flip(), c, d, s),
            // One sorted dictionary: codes order exactly like their strings.
            (Data::Dict(x, d), Data::Dict(y, e)) if std::ptr::eq(*d, *e) => {
                k::pack(n, |i| op.matches(x[i].cmp(&y[i])))
            }
            _ => k::pack(n, |i| op.matches(a.text(i).cmp(b.text(i)))),
        }
    }

    fn arith(&self, op: ArithOp, a: Vector<'a>, b: Vector<'a>) -> Result<Vector<'a>> {
        let n = self.batch.len;
        let valid = both_valid(a.valid, b.valid);
        if matches!(a.data, Data::F64(_) | Data::ConstF64(_)) {
            let out: Vec<f64> = operands!(a.data, b.data, F64, ConstF64, |x, y| match op {
                ArithOp::Add => (0..n).map(|i| x(i) + y(i)).collect(),
                ArithOp::Sub => (0..n).map(|i| x(i) - y(i)).collect(),
                ArithOp::Mul => (0..n).map(|i| x(i) * y(i)).collect(),
                ArithOp::Div => (0..n).map(|i| x(i) / y(i)).collect(),
            });
            return Ok(Vector { data: Data::F64(out.into()), valid });
        }
        let live = active(self.sel, &valid);
        let mut out = vec![0i64; n];
        operands!(a.data, b.data, I64, ConstI64, |x, y| {
            // Compute every row and note whether any overflowed. Only if one did,
            // re-check precisely, since it may be a filtered or NULL row.
            macro_rules! checked {
                ($f:ident) => {{
                    let mut any = false;
                    for (i, o) in out.iter_mut().enumerate() {
                        let (r, of) = x(i).$f(y(i));
                        *o = r;
                        any |= of;
                    }
                    if any {
                        let mut bad = false;
                        k::for_each_set(&live, |i| bad |= x(i).$f(y(i)).1);
                        if bad {
                            return Err(Error::Overflow);
                        }
                    }
                }};
            }
            match op {
                ArithOp::Add => checked!(overflowing_add),
                ArithOp::Sub => checked!(overflowing_sub),
                ArithOp::Mul => checked!(overflowing_mul),
                ArithOp::Div => {
                    let mut error = None;
                    k::for_each_set(&live, |i| match x(i).checked_div(y(i)) {
                        Some(r) => out[i] = r,
                        None if y(i) == 0 => error = Some(Error::DivisionByZero),
                        None => error = Some(Error::Overflow),
                    });
                    if let Some(e) = error {
                        return Err(e);
                    }
                }
            }
        });
        Ok(Vector { data: Data::I64(out.into()), valid })
    }
}

/// Seeded multiply-fold hash for keys. Much cheaper than SipHash; the
/// random seed keeps collisions from being predictable from the data alone.
#[derive(Clone)]
struct IntHash(u64);

impl IntHash {
    fn new() -> Self {
        use std::hash::BuildHasher;
        IntHash(std::collections::hash_map::RandomState::new().hash_one(0u64))
    }
}
impl std::hash::BuildHasher for IntHash {
    type Hasher = IntHasher;
    fn build_hasher(&self) -> IntHasher {
        IntHasher(self.0)
    }
}
struct IntHasher(u64);
impl std::hash::Hasher for IntHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        let (words, tail) = bytes.as_chunks::<8>();
        words.iter().for_each(|w| self.write_u64(u64::from_le_bytes(*w)));
        let mut last = [0u8; 8];
        last[..tail.len()].copy_from_slice(tail);
        // The length keeps zero padding from colliding with real zero bytes.
        self.write_u64(u64::from_le_bytes(last) ^ (bytes.len() as u64) << 56);
    }
    fn write_i64(&mut self, v: i64) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        let p = u128::from(self.0 ^ v) * 0x9e37_79b9_7f4a_7c15;
        self.0 = p as u64 ^ (p >> 64) as u64;
    }
}

/// Growable owned column used for join build sides and join output.
struct Gathered<'a> {
    data: Data<'a>,
    len: usize,
    /// Empty until a batch with a validity bitmap arrives.
    valid: Vec<bool>,
    /// Bytes of the texts that it owns.
    text: usize,
}

impl<'a> Gathered<'a> {
    /// Growing copies the data and touches fresh memory, so size it if possible.
    fn with_capacity(ty: Option<DataType>, rows: usize) -> Self {
        let mut g = Gathered::new(ty);
        match &mut g.data {
            Data::I64(d) => d.to_mut().reserve(rows),
            Data::F64(d) => d.to_mut().reserve(rows),
            _ => {}
        }
        g
    }

    /// `None` marks a column nobody reads, which gathers nothing.
    fn new(ty: Option<DataType>) -> Self {
        let Some(ty) = ty else {
            return Gathered { data: Data::Unused, len: 0, valid: vec![], text: 0 };
        };
        let data = match ty {
            DataType::Int64 => Data::I64(vec![].into()),
            DataType::Float64 => Data::F64(vec![].into()),
            DataType::Utf8 => Data::Str(vec![]),
            // Unpacked while gathering, because bits cannot be appended cheaply.
            DataType::Bool => Data::I64(vec![].into()),
        };
        Gathered { data, len: 0, valid: vec![], text: 0 }
    }

    /// Bytes per row, without owned texts.
    fn width(ty: Option<DataType>) -> usize {
        match ty {
            None => 0,
            Some(DataType::Utf8) => size_of::<Cow<str>>(),
            Some(_) => 8,
        }
    }

    /// Make room for `rows` more rows.
    fn reserve(&mut self, rows: usize, held: &mut Held) -> Result<()> {
        match &mut self.data {
            Data::I64(d) => reserve(d.to_mut(), rows, held),
            Data::F64(d) => reserve(d.to_mut(), rows, held),
            Data::Str(s) => reserve(s, rows, held),
            _ => Ok(()),
        }
    }

    /// Memory held, including what is reserved.
    fn bytes(&self) -> usize {
        let data = match &self.data {
            Data::I64(Cow::Owned(d)) => d.capacity() * 8,
            Data::F64(Cow::Owned(d)) => d.capacity() * 8,
            Data::Str(s) => s.capacity() * size_of::<Cow<str>>(),
            _ => 0,
        };
        data + self.valid.capacity() + self.text
    }

    fn append(&mut self, v: &Vector<'a>, rows: &[u32]) {
        let at = rows.iter().map(|r| *r as usize);
        match (&mut self.data, &v.data) {
            (Data::Unused, _) => return,
            (Data::I64(o), Data::I64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::I64(o), Data::ConstI64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::I64(o), Data::Bool(b)) => o.to_mut().extend(at.map(|i| i64::from(get_bit(b, i)))),
            (Data::F64(o), Data::F64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::F64(o), Data::ConstF64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::Str(o), Data::Dict(c, d)) => o.extend(at.map(|i| Cow::Borrowed(d.get(c[i])))),
            (Data::Str(o), Data::Str(d)) => {
                let text = &mut self.text;
                o.extend(at.map(|i| {
                    *text += owned(&d[i]);
                    d[i].clone()
                }));
            }
            (Data::Str(o), Data::ConstStr(c)) => o.extend(at.map(|_| Cow::Borrowed(*c))),
            _ => unreachable!("validated column types"),
        }
        if let Some(bits) = &v.valid {
            self.valid.resize(self.len, true);
            self.valid.extend(rows.iter().map(|r| get_bit(bits, *r as usize)));
        } else if !self.valid.is_empty() {
            self.valid.resize(self.len + rows.len(), true);
        }
        self.len += rows.len();
    }

    fn finish(self, ty: Option<DataType>) -> Vector<'a> {
        let n = self.len;
        let data = match (ty, self.data) {
            (Some(DataType::Bool), Data::I64(d)) => Data::Bool(k::pack(n, |i| d[i] != 0).into()),
            (_, d) => d,
        };
        let valid = (!self.valid.is_empty()).then(|| k::pack(n, |i| self.valid[i]).into());
        Vector { data, valid }
    }
}

#[allow(clippy::ptr_arg)]
fn owned(s: &Cow<str>) -> usize {
    match s {
        Cow::Owned(s) => s.capacity(),
        Cow::Borrowed(_) => 0,
    }
}

fn int_at(v: &Vector, i: usize) -> Option<i64> {
    if v.valid.as_ref().is_some_and(|b| !get_bit(b, i)) {
        return None;
    }
    match &v.data {
        Data::I64(d) => Some(d[i]),
        Data::ConstI64(c) => Some(*c),
        _ => unreachable!("integer key"),
    }
}

type Sink<'s, 'a> = &'s mut dyn FnMut(Batch<'a>) -> Result<()>;

/// An owned, materialised piece of an intermediate result.
struct Chunk<'a> {
    len: usize,
    cols: Vec<Vector<'a>>,
    /// The memory of the columns, counted until this is dropped.
    _held: Held<'a>,
}

/// Physical plan: a source and a chain of streaming operators. Everything that
/// must be materialised first (join builds, nested aggregates) already is, so a
/// pipeline is immutable and any number of workers can run it.
struct Pipeline<'a> {
    source: Source<'a>,
    ops: Vec<Op<'a>>,
}

enum Source<'a> {
    Table {
        /// `None` for columns no operator reads.
        cols: Vec<Option<&'a Column>>,
        rows: usize,
        /// Conjuncts that zone maps can refute without reading data.
        prune: Vec<(&'a Column, CmpOp, &'a Value)>,
    },
    Chunks { chunks: Vec<Chunk<'a>>, batches: Vec<(usize, usize, usize)> },
}

enum Op<'a> {
    Filter(&'a Expr),
    Project(&'a [(String, Expr)]),
    Probe(JoinTable<'a>),
}

/// Might any value within `[lo, hi]` satisfy `value op c`?
fn may_match(op: CmpOp, lo: std::cmp::Ordering, hi: std::cmp::Ordering) -> bool {
    match op {
        CmpOp::Eq => lo.is_le() && hi.is_ge(),
        CmpOp::Ne => lo.is_ne() || hi.is_ne(),
        CmpOp::Lt => lo.is_lt(),
        CmpOp::Le => lo.is_le(),
        CmpOp::Gt => hi.is_gt(),
        CmpOp::Ge => hi.is_ge(),
    }
}

fn zones_may_match(c: &Column, op: CmpOp, v: &Value, start: usize, len: usize) -> bool {
    let covered = start / ZONE_ROWS..(start + len).div_ceil(ZONE_ROWS);
    match (c.zones(), v) {
        (Zones::Int64(z), Value::Int64(v)) => {
            z[covered].iter().flatten().any(|(lo, hi)| may_match(op, lo.cmp(v), hi.cmp(v)))
        }
        (Zones::Float64(z), Value::Float64(v)) => {
            let hit = |(lo, hi): &(f64, f64)| may_match(op, cmp_f64(*lo, *v), cmp_f64(*hi, *v));
            z[covered].iter().flatten().any(hit)
        }
        _ => true,
    }
}

/// Integer arithmetic is the only expression that can fail. A predicate using it
/// must run on every row, because skipping a zone could hide an error.
fn infallible(e: &Expr) -> bool {
    match e {
        Expr::Column(_) | Expr::Literal(..) => true,
        Expr::Arith(..) => false,
        Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => infallible(a) && infallible(b),
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) => infallible(a),
        Expr::If(c, a, b) => infallible(c) && infallible(a) && infallible(b),
    }
}

/// Collect `column op literal` conjuncts, which must all hold for a row to pass.
fn conjuncts<'a>(e: &'a Expr, out: &mut Vec<(usize, CmpOp, &'a Value)>) {
    match e {
        Expr::And(a, b) => {
            conjuncts(a, out);
            conjuncts(b, out);
        }
        Expr::Compare(op, a, b) => match (&**a, &**b) {
            (Expr::Column(c), Expr::Literal(_, v)) => out.push((*c, *op, v)),
            (Expr::Literal(_, v), Expr::Column(c)) => out.push((*c, op.flip(), v)),
            _ => {}
        },
        _ => {}
    }
}

impl<'a> Pipeline<'a> {
    fn chunks(chunks: Vec<Chunk<'a>>, batch: usize) -> Self {
        let mut batches = Vec::new();
        for (c, chunk) in chunks.iter().enumerate() {
            let starts = (0..chunk.len).step_by(batch);
            batches.extend(starts.map(|s| (c, s, batch.min(chunk.len - s))));
        }
        Pipeline { source: Source::Chunks { chunks, batches }, ops: vec![] }
    }

    fn batches(&self, batch: usize) -> usize {
        match &self.source {
            Source::Table { rows, .. } => rows.div_ceil(batch),
            Source::Chunks { batches, .. } => batches.len(),
        }
    }

    /// Morsels left after zone-map pruning, which bounds useful parallelism.
    fn morsels(&self, batch: usize) -> usize {
        let n = self.batches(batch);
        let survives = |i: &usize| (*i..(i + MORSEL_BATCHES).min(n)).any(|b| !self.pruned(b, batch));
        (0..n).step_by(MORSEL_BATCHES).filter(survives).count()
    }

    fn pruned(&self, i: usize, batch: usize) -> bool {
        let Source::Table { rows, prune, .. } = &self.source else { return false };
        let (start, len) = (i * batch, batch.min(rows - i * batch));
        !prune.iter().all(|(c, op, v)| zones_may_match(c, *op, v, start, len))
    }

    /// Read batch `i`, or `None` if zone maps prove that no row can qualify.
    fn read(&self, i: usize, batch: usize) -> Option<Batch<'a>> {
        if self.pruned(i, batch) {
            return None;
        }
        let unused = || Vector { data: Data::Unused, valid: None };
        let (len, cols) = match &self.source {
            Source::Table { cols, rows, .. } => {
                let (start, len) = (i * batch, batch.min(rows - i * batch));
                let read = |c: &Option<&'a Column>| c.map_or_else(unused, |c| read_column(c, start, len));
                (len, cols.iter().map(read).collect())
            }
            Source::Chunks { chunks, batches } => {
                let (c, start, len) = batches[i];
                (len, chunks[c].cols.iter().map(|v| v.slice(start, len)).collect())
            }
        };
        Some(Batch { len, cols, sel: ones(len).into() })
    }

    /// Pull morsels from the shared cursor until the source is exhausted.
    fn work(&self, cursor: &AtomicUsize, o: VectorOptions, cancel: &Cancel, sink: Sink<'_, 'a>) -> Result<()> {
        let total = self.batches(o.batch);
        loop {
            let begin = cursor.fetch_add(MORSEL_BATCHES, Ordering::Relaxed);
            if begin >= total {
                return Ok(());
            }
            cancel.check()?;
            for i in begin..(begin + MORSEL_BATCHES).min(total) {
                if let Some(b) = self.read(i, o.batch) {
                    self.apply(0, b, o, cancel, sink)?;
                }
            }
        }
    }

    fn apply(
        &self,
        at: usize,
        mut b: Batch<'a>,
        o: VectorOptions,
        cancel: &Cancel,
        sink: Sink<'_, 'a>,
    ) -> Result<()> {
        let Some(op) = self.ops.get(at) else { return sink(b) };
        let ev = Eval { batch: &b, sel: &b.sel, simd: o.simd };
        match op {
            Op::Filter(p) => {
                let p = ev.eval(p)?;
                let Data::Bool(bits) = &p.data else { unreachable!("validated predicate") };
                let keep = zip(&active(&b.sel, &p.valid), bits, |x, y| x & y);
                if keep.iter().all(|w| *w == 0) {
                    return Ok(());
                }
                b.sel = keep.into();
                self.apply(at + 1, b, o, cancel, sink)
            }
            Op::Project(exprs) => {
                // Unread outputs are still evaluated: they may raise errors.
                b.cols = exprs.iter().map(|(_, e)| ev.eval(e)).collect::<Result<_>>()?;
                self.apply(at + 1, b, o, cancel, sink)
            }
            // One batch can match any number of rows, so check per batch of output.
            Op::Probe(t) => t.probe(&b, o, &mut |b| {
                cancel.check()?;
                self.apply(at + 1, b, o, cancel, sink)
            }),
        }
    }
}

/// Build an owned vector from values of one type.
fn from_values(ty: DataType, values: impl Iterator<Item = Value>) -> Result<Vector<'static>> {
    let col = Column::from_values(ty, values)?;
    let valid = col.validity().map(|v| Cow::Owned(v.to_vec()));
    let data = match col.data() {
        ColumnData::Int64(d) => Data::I64(d.to_vec().into()),
        ColumnData::Float64(d) => Data::F64(d.to_vec().into()),
        ColumnData::Bool(b) => Data::Bool(b.clone().into()),
        ColumnData::Utf8 { offsets, bytes } => {
            let text = |w: &[usize]| Cow::Owned(bytes[w[0]..w[1]].to_string());
            Data::Str(offsets.windows(2).map(text).collect())
        }
        ColumnData::Dictionary { .. } => unreachable!("new columns are plain"),
    };
    Ok(Vector { data, valid })
}

/// `from_values` for many values.
fn long_column(
    ty: DataType,
    values: impl Iterator<Item = Value>,
    cancel: &Cancel,
) -> Result<Vector<'static>> {
    let going = values.enumerate().take_while(|(i, _)| cancel.check_at(*i).is_ok());
    let v = from_values(ty, going.map(|(_, v)| v))?;
    // The values may have been cut short, in which case this fails too.
    cancel.check()?;
    Ok(v)
}

fn mark(e: &Expr, used: &mut [bool]) {
    match e {
        Expr::Column(i) => used[*i] = true,
        Expr::Literal(..) => {}
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => {
            mark(a, used);
            mark(b, used);
        }
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) => mark(a, used),
        Expr::If(c, a, b) => [c, a, b].into_iter().for_each(|e| mark(e, used)),
    }
}

struct Exec<'a> {
    plan: &'a ValidatedPlan,
    db: &'a Database,
    memory: &'a Memory,
    opts: VectorOptions,
    /// To be checked in every long loop, about once per morsel.
    cancel: &'a Cancel,
}

pub fn run(
    plan: &ValidatedPlan,
    db: &Database,
    memory: &Memory,
    opts: VectorOptions,
    cancel: &Cancel,
) -> Result<Vec<Vec<Value>>> {
    let exec = Exec { plan, db, memory, opts, cancel };
    if let Node::Sort { .. } | Node::Limit { .. } = plan.root() {
        return Ok(exec.rows(plan.root())?.0);
    }
    let chunks = exec.chunks(plan.root())?;
    let mut held = memory.nothing();
    let mut rows = Vec::with_capacity(chunks.iter().map(|c| c.len).sum());
    for c in &chunks {
        for start in (0..c.len).step_by(BOXED) {
            cancel.check()?;
            let piece = start..(start + BOXED).min(c.len);
            let row = |i| c.cols.iter().map(|v| v.value(i)).collect();
            held.join(boxed(memory, c.cols.len(), piece.map(row), &mut rows)?);
        }
    }
    Ok(rows)
}

/// Rows turned into boxed values between two looks at the memory.
const BOXED: usize = 1 << 14;

/// Append rows to `out` and count them.
fn boxed<'m>(
    memory: &'m Memory,
    columns: usize,
    rows: impl ExactSizeIterator<Item = Vec<Value>>,
    out: &mut Vec<Vec<Value>>,
) -> Result<Held<'m>> {
    let mut held = memory.hold(rows.len() * row_bytes(columns))?;
    let mut text = 0;
    out.extend(rows.inspect(|r| text += r.iter().map(heap).sum::<usize>()));
    held.add(text)?;
    Ok(held)
}

/// Partial result of one worker.
trait Partial<'a>: Send {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()>;
}

/// Run `f` on up to `threads` scoped threads, this one included.
fn parallel<T: Send>(threads: usize, f: impl Fn(usize) -> Result<T> + Sync) -> Result<Vec<T>> {
    if threads <= 1 {
        return Ok(vec![f(0)?]);
    }
    std::thread::scope(|s| {
        let f = &f;
        let handles: Vec<_> = (1..threads).map(|i| s.spawn(move || f(i))).collect();
        let mut out = vec![f(0)];
        for h in handles {
            out.push(h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)));
        }
        out.into_iter().collect()
    })
}

impl<'a> Exec<'a> {
    fn schema(&self, node: &Node) -> Result<Schema> {
        node_schema(node, self.plan, self.db)
    }

    fn types(&self, node: &Node) -> Result<Vec<DataType>> {
        Ok(self.schema(node)?.fields.iter().map(|f| f.ty).collect())
    }

    /// Lower a logical sub-plan, running whatever has to be materialised.
    /// `used` flags the output columns that the consumer reads.
    fn pipeline(&self, node: &'a Node, used: &[bool]) -> Result<Pipeline<'a>> {
        match node {
            Node::Scan { table, columns } => {
                let t = self.db.table(table).expect("dependencies were checked");
                let col = |(c, used): (&usize, &bool)| used.then(|| &t.columns()[*c]);
                let cols = columns.iter().zip(used).map(col).collect();
                let source = Source::Table { cols, rows: t.rows(), prune: vec![] };
                Ok(Pipeline { source, ops: vec![] })
            }
            Node::Filter { predicate, input } => {
                let mut below = used.to_vec();
                mark(predicate, &mut below);
                let mut p = self.pipeline(input, &below)?;
                let only_safe_filters =
                    p.ops.iter().all(|o| matches!(o, Op::Filter(e) if infallible(e)));
                if let Source::Table { cols, prune, .. } = &mut p.source
                    && only_safe_filters
                    && infallible(predicate)
                {
                    let mut found = Vec::new();
                    conjuncts(predicate, &mut found);
                    let found = found.into_iter().filter(|(_, _, v)| !v.is_null());
                    let bind = |(c, op, v): (usize, _, _)| (cols[c].expect("the predicate reads it"), op, v);
                    prune.extend(found.map(bind));
                }
                p.ops.push(Op::Filter(predicate));
                Ok(p)
            }
            Node::Project { exprs, input } => {
                let mut below = vec![false; self.types(input)?.len()];
                exprs.iter().for_each(|(_, e)| mark(e, &mut below));
                let mut p = self.pipeline(input, &below)?;
                p.ops.push(Op::Project(exprs));
                Ok(p)
            }
            Node::Join { kind, on, condition, left, right } => {
                let (lt, rt) = (self.types(left)?, self.types(right)?);
                let mut used = used.to_vec();
                used.resize(lt.len() + rt.len(), false);
                if let Some(c) = condition {
                    mark(c, &mut used);
                }
                let (l, r) = used.split_at(lt.len());
                let keep = |types: &[DataType], used: &[bool]| {
                    types.iter().zip(used).map(|(t, u)| u.then_some(*t)).collect::<Vec<_>>()
                };
                let (probe_types, build_types) = (keep(&lt, l), keep(&rt, r));
                let (mut l, mut r) = (l.to_vec(), r.to_vec());
                on.iter().for_each(|(a, b)| (l[*a], r[*b]) = (true, true));
                let mut p = self.pipeline(left, &l)?;
                let rows = p.batches(self.opts.batch) * self.opts.batch;
                let mut table = self.build(on, right, &r, rows, probe_types, build_types)?;
                (table.kind, table.condition) = (*kind, condition.as_ref());
                p.ops.push(Op::Probe(table));
                Ok(p)
            }
            Node::Aggregate { .. } | Node::Union { .. } | Node::Window { .. } | Node::Sort { .. } | Node::Limit { .. } => {
                Ok(Pipeline::chunks(self.gather(node, used)?, self.opts.batch))
            }
        }
    }

    fn collector(&self, types: &[Option<DataType>]) -> Collect<'a> {
        let cols = types.iter().map(|t| Gathered::new(*t)).collect();
        Collect { cols, len: 0, rows: vec![], held: self.memory.nothing() }
    }

    /// Materialise a sub-plan as columns.
    fn chunks(&self, node: &'a Node) -> Result<Vec<Chunk<'a>>> {
        self.gather(node, &vec![true; node_width(node)])
    }

    /// `chunks`, but columns not in `used` may be missing.
    fn gather(&self, node: &'a Node, used: &[bool]) -> Result<Vec<Chunk<'a>>> {
        match node {
            Node::Aggregate { keys, aggs, input } => self.aggregate(node, keys, aggs, input),
            Node::Window { partition, order, funcs, input } => self.window(partition, order, funcs, input),
            Node::Sort { .. } | Node::Limit { .. } => self.sorted_chunks(node),
            Node::Union { inputs } => {
                let mut all = Vec::new();
                for input in inputs {
                    all.append(&mut self.gather(input, used)?);
                }
                Ok(all)
            }
            Node::Scan { .. } | Node::Filter { .. } | Node::Project { .. } | Node::Join { .. } => {
                let types: Vec<_> = self.types(node)?.into_iter().zip(used).map(|(t, u)| u.then_some(t)).collect();
                let p = self.pipeline(node, used)?;
                let parts = self.fold(&p, || self.collector(&types))?;
                let chunk = |p: Collect<'a>| Chunk {
                    len: p.len,
                    cols: p.cols.into_iter().zip(&types).map(|(g, t)| g.finish(*t)).collect(),
                    _held: p.held,
                };
                Ok(parts.into_iter().map(chunk).collect())
            }
        }
    }

    /// order-independent (SUM(f64) is exact), so neither the thread count nor
    /// scheduling can change the final result.
    fn fold<P: Partial<'a>>(&self, p: &Pipeline<'a>, new: impl Fn() -> P + Sync) -> Result<Vec<P>> {
        let cursor = AtomicUsize::new(0);
        let workers = if self.opts.threads > 1 { self.opts.threads.min(p.morsels(self.opts.batch)) } else { 1 };
        let (batches, piece) = (p.batches(self.opts.batch), MORSEL_BATCHES);
        let more = || cursor.load(Ordering::Relaxed).saturating_add(piece) < batches;
        let work = || {
            let mut state = new();
            let r = p.work(&cursor, self.opts, self.cancel, &mut |b| state.consume(&b));
            if r.is_err() {
                // Stop the other workers; the query has failed.
                cursor.store(usize::MAX / 2, Ordering::Relaxed);
            }
            r.map(|()| state)
        };
        spread(workers, &more, &work).into_iter().collect()
    }

    /// Bounds of an integer output column, if it is an unmodified table column.
    fn int_bounds(&self, node: &Node, c: usize) -> Option<(i64, i64)> {
        match node {
            Node::Scan { table, columns } => {
                let stats = self.db.table(table)?.columns()[columns[c]].stats();
                match (&stats.min, &stats.max) {
                    (Some(Value::Int64(a)), Some(Value::Int64(b))) => Some((*a, *b)),
                    _ => None,
                }
            }
            Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => {
                self.int_bounds(input, c)
            }
            Node::Project { exprs, input } => match exprs[c].1 {
                Expr::Column(i) => self.int_bounds(input, i),
                _ => None,
            },
            Node::Join { left, right, .. } => {
                let n = self.types(left).ok()?.len();
                if c < n { self.int_bounds(left, c) } else { self.int_bounds(right, c - n) }
            }
            // An input without values has no bounds, and then neither has the union.
            Node::Union { inputs } => {
                let mut all = inputs.iter().map(|n| self.int_bounds(n, c));
                let first = all.next()??;
                all.try_fold(first, |(lo, hi), b| b.map(|(l, h)| (lo.min(l), hi.max(h))))
            }
            Node::Aggregate { .. } | Node::Window { .. } => None,
        }
    }

    fn aggregate(
        &self,
        node: &Node,
        keys: &'a [(String, Expr)],
        aggs: &'a [Aggregate],
        input: &'a Node,
    ) -> Result<Vec<Chunk<'a>>> {
        let schema = self.schema(input)?;
        let float = |a: &Aggregate| match &a.arg {
            Some(e) => Ok(expr_field(e, &schema)?.0 == DataType::Float64),
            None => Ok(false),
        };
        let floats = aggs.iter().map(float).collect::<Result<Vec<bool>>>()?;
        let mut used = vec![false; schema.fields.len()];
        keys.iter().for_each(|(_, e)| mark(e, &mut used));
        aggs.iter().filter_map(|a| a.arg.as_ref()).for_each(|e| mark(e, &mut used));
        let p = self.pipeline(input, &used)?;
        let types = self.types(node)?;
        let simd = self.opts.simd;
        if keys.is_empty() {
            let mut parts = self.fold(&p, || Totals::new(aggs, &floats, simd))?.into_iter();
            let mut total = parts.next().expect("at least one worker");
            parts.for_each(|p| total.merge(p));
            let one = |(v, t): (Value, &DataType)| from_values(*t, std::iter::once(v));
            let cols = total.finish()?.into_iter().zip(&types).map(one).collect::<Result<_>>()?;
            return Ok(vec![Chunk { len: 1, cols, _held: Held::default() }]);
        }
        let single_int = keys.len() == 1 && expr_field(&keys[0].1, &schema)?.0 == DataType::Int64;
        // Direct indexing pays when the slots fit in cache, or when there are
        // enough rows per slot to repay clearing the array.
        let bounds = match &keys[0].1 {
            Expr::Column(c) if single_int => self.int_bounds(input, *c),
            _ => None,
        };
        let input_rows = (p.batches(self.opts.batch) * self.opts.batch) as i128;
        let range = bounds.map_or(i128::MAX, |(lo, hi)| hi as i128 - lo as i128 + 1);
        let (threads, small) = (self.opts.threads, range <= 1 << 16);
        let router = if !small && threads > 1 && range <= 4 * input_rows {
            Router::range(bounds.expect("range is known"), 4 * threads)
        } else {
            Router::Hash { partitions: 2 * threads }
        };
        let new = |dense| Groups::new(keys, aggs, &floats, single_int, dense, self.memory, simd, self.cancel);
        let local = bounds.filter(|_| small || threads == 1 && range <= input_rows);
        let key_types: Vec<_> = types[..keys.len()].iter().map(|t| Some(*t)).collect();
        let arg_types = aggs.iter().map(|a| a.arg.as_ref().map(|e| expr_field(e, &schema)).transpose());
        let arg_types: Vec<_> = arg_types.map(|t| Ok(t?.map(|t| t.0))).collect::<Result<_>>()?;
        let mut parts = self.fold(&p, || Spread {
            groups: new(local),
            seen: 0,
            adaptive: threads > 1 && !small,
            scattering: matches!(router, Router::Range { .. }),
            router,
            types: key_types.iter().chain(&arg_types).copied().collect(),
            parts: vec![],
            lists: vec![],
            memory: self.memory,
            held: self.memory.nothing(),
            expected: input_rows as usize / threads / router.partitions() * 9 / 8,
        })?;
        if parts.len() == 1 && parts[0].parts.is_empty() {
            return Ok(vec![parts.remove(0).groups.finish(&types)?]);
        }
        for s in parts.iter_mut().flat_map(|p| &mut p.groups.states) {
            if let GroupState::SumFloat(s) = s {
                s.settle();
            }
        }
        // Merge by key partition, so that workers never touch the same group.
        let found: usize = parts.iter().map(|p| p.groups.len()).sum();
        let scattered = parts.iter().any(|p| !p.parts.is_empty());
        let router = if scattered || found >= MIN_PARALLEL_MERGE {
            router
        } else {
            Router::Hash { partitions: 1 }
        };
        let n = router.partitions();
        let mut rows: Vec<Vec<(Vec<Gathered>, Held)>> = (0..n).map(|_| vec![]).collect();
        for p in &mut parts {
            for (cols, r) in p.parts.drain(..).zip(&mut rows) {
                let held = p.held.split(cols.iter().map(Gathered::bytes).sum());
                r.push((cols, held));
            }
        }
        let rows: Vec<_> = rows.into_iter().map(std::sync::Mutex::new).collect();
        let workers = threads.min(n);
        let _routes = self.memory.hold(found * 4)?;
        let routes = parallel(workers, |w| {
            let mine = parts.iter().skip(w).step_by(workers);
            mine.map(|p| p.groups.route(router)).collect::<Result<Vec<_>>>()
        })?;
        let next = AtomicUsize::new(0);
        let work = || {
            let mut out = Vec::new();
            loop {
                let part = next.fetch_add(1, Ordering::Relaxed);
                if part >= n {
                    return Ok(out);
                }
                let mut g = new(router.bounds(part));
                for (i, p) in parts.iter().enumerate() {
                    g.merge(&p.groups, &routes[i % workers][i / workers][part])?;
                }
                let mine = std::mem::take(&mut *rows[part].lock().expect("no worker panicked"));
                for (cols, _held) in mine {
                    g.absorb(cols, &key_types, &arg_types, self.opts.batch)?;
                }
                out.push(g.finish(&types)?);
            }
        };
        let done = spread(workers, &|| next.load(Ordering::Relaxed) < n, &work);
        Ok(done.into_iter().collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
    }
}

/// Fewer groups than this merge faster on one thread than on several.
const MIN_PARALLEL_MERGE: usize = 20_000;

/// Gathers selected rows as columns.
struct Collect<'a> {
    cols: Vec<Gathered<'a>>,
    len: usize,
    rows: Vec<u32>,
    held: Held<'a>,
}

impl<'a> Partial<'a> for Collect<'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        self.rows.clear();
        k::for_each_set(&b.sel, |i| self.rows.push(i as u32));
        self.len += self.rows.len();
        for (g, c) in self.cols.iter_mut().zip(&b.cols) {
            g.reserve(self.rows.len(), &mut self.held)?;
            g.append(c, &self.rows);
        }
        self.held.set(self.cols.iter().map(Gathered::bytes).sum())
    }
}

struct Totals<'a> {
    aggs: &'a [Aggregate],
    states: Vec<Total>,
    simd: SimdLevel,
    scratch: Vec<f64>,
}

struct Total {
    rows: u64,
    int: i128,
    bins: Option<BinnedSum>,
    exact: ExactSum,
    best: Value,
}

impl<'a> Totals<'a> {
    fn new(aggs: &'a [Aggregate], floats: &[bool], simd: SimdLevel) -> Self {
        let state = |(a, float): (&Aggregate, &bool)| Total {
            rows: 0,
            int: 0,
            bins: (*float && a.func == AggFunc::Sum).then(BinnedSum::default),
            exact: ExactSum::new(),
            best: Value::Null,
        };
        Totals { aggs, states: aggs.iter().zip(floats).map(state).collect(), simd, scratch: vec![] }
    }

    fn finish(self) -> Result<Vec<Value>> {
        let one = |(mut s, a): (Total, &Aggregate)| {
            Ok(match a.func {
                AggFunc::Count => Value::Int64(s.rows as i64),
                AggFunc::Min | AggFunc::Max => canonical(s.best),
                AggFunc::Sum if s.rows == 0 => Value::Null,
                AggFunc::Sum => match &mut s.bins {
                    Some(b) => {
                        b.drain_into(&mut s.exact);
                        Value::Float64(s.exact.finish())
                    }
                    None => Value::Int64(i64::try_from(s.int).map_err(|_| Error::Overflow)?),
                },
            })
        };
        self.states.into_iter().zip(self.aggs).map(one).collect()
    }
}

impl<'a> Partial<'a> for Totals<'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let simd = self.simd;
        for (s, a) in self.states.iter_mut().zip(self.aggs) {
            let Some(e) = &a.arg else {
                s.rows += k::count(&b.sel);
                continue;
            };
            let v = Eval { batch: b, sel: &b.sel, simd }.eval(e)?;
            let live = active(&b.sel, &v.valid);
            let n = k::count(&live);
            s.rows += n;
            match (a.func, &v.data) {
                (AggFunc::Count, _) => {}
                (AggFunc::Sum, Data::I64(d)) => s.int += k::sum_i64(d, &live, simd),
                (AggFunc::Sum, Data::ConstI64(c)) => s.int += i128::from(*c) * i128::from(n),
                (AggFunc::Sum, Data::F64(d)) => {
                    k::sum_f64(d, &live, simd, &mut self.scratch, s.bins.as_mut().unwrap(), &mut s.exact);
                }
                (AggFunc::Sum, Data::ConstF64(c)) => (0..n).for_each(|_| s.exact.add(*c)),
                (AggFunc::Sum, _) => unreachable!("validated aggregate"),
                (f, Data::I64(d)) => {
                    let row = extreme_row(&live, f, |i| d[i]);
                    row.into_iter().for_each(|i| improve(&mut s.best, f, &v, i));
                }
                (f, Data::F64(d)) => {
                    let row = extreme_row(&live, f, |i| order_key(d[i]));
                    row.into_iter().for_each(|i| improve(&mut s.best, f, &v, i));
                }
                (f, _) => k::for_each_set(&live, |i| improve(&mut s.best, f, &v, i)),
            }
        }
        Ok(())
    }
}

impl Totals<'_> {
    fn merge(&mut self, other: Self) {
        for ((s, mut o), a) in self.states.iter_mut().zip(other.states).zip(self.aggs) {
            s.rows += o.rows;
            s.int += o.int;
            if let Some(b) = &mut o.bins {
                b.drain_into(&mut o.exact);
            }
            s.exact.merge(&o.exact);
            merge_best(&mut s.best, a.func, o.best);
        }
    }
}

fn merge_best(best: &mut Value, func: AggFunc, v: Value) {
    let o = v.semantic_cmp(best);
    let better = if func == AggFunc::Min { o.is_lt() } else { o.is_gt() };
    if !v.is_null() && (best.is_null() || better) {
        *best = v;
    }
}

fn canonical(v: Value) -> Value {
    match v {
        Value::Float64(f) => Value::Float64(canonical_f64(f)),
        v => v,
    }
}

/// An integer with the order of `x`: NaN is largest. -0 lies just below 0, which
/// changes nothing, because no other value lies between and results are canonical.
fn order_key(x: f64) -> i64 {
    let bits = x.to_bits() as i64;
    if x.is_nan() { i64::MAX } else { bits ^ ((bits >> 63) as u64 >> 1) as i64 }
}

/// The selected row with the smallest or largest key.
#[inline(always)]
fn extreme_row(live: &[u64], func: AggFunc, key: impl Fn(usize) -> i64) -> Option<usize> {
    // Complementing reverses the order.
    let flip = if func == AggFunc::Max { -1 } else { 0 };
    let mut best = None;
    let mut least = i64::MAX;
    k::for_each_set(live, |i| {
        let k = key(i) ^ flip;
        if k < least || best.is_none() {
            (least, best) = (k, Some(i));
        }
    });
    best
}

/// Replace `best` if row `i` beats it, without boxing losing candidates.
fn improve(best: &mut Value, func: AggFunc, v: &Vector, i: usize) {
    let order = match (&*best, &v.data) {
        (Value::Null, _) => None,
        (Value::Int64(b), Data::I64(d)) => Some(d[i].cmp(b)),
        (Value::Float64(b), Data::F64(d)) => Some(cmp_f64(d[i], *b)),
        (Value::Utf8(b), Data::Str(_) | Data::Dict(..)) => Some(v.data.text(i).cmp(b.as_str())),
        (b, _) => Some(v.value(i).semantic_cmp(b)),
    };
    let better = order.is_none_or(|o| if func == AggFunc::Min { o.is_lt() } else { o.is_gt() });
    if better {
        *best = v.value(i);
    }
}

/// Injective encoding of a key cell; semantically equal floats encode equally.
#[inline]
fn encode_key(v: &Vector, i: usize, out: &mut Vec<u8>) {
    if v.valid.as_ref().is_some_and(|b| !get_bit(b, i)) {
        out.push(0);
        return;
    }
    out.push(1);
    match &v.data {
        Data::Bool(b) => out.push(u8::from(get_bit(b, i))),
        Data::I64(d) => out.extend(d[i].to_le_bytes()),
        Data::ConstI64(c) => out.extend(c.to_le_bytes()),
        Data::F64(d) => out.extend(canonical_f64(d[i]).to_bits().to_le_bytes()),
        Data::ConstF64(c) => out.extend(canonical_f64(*c).to_bits().to_le_bytes()),
        d => {
            let s = d.text(i);
            out.extend((s.len() as u64).to_le_bytes());
            out.extend(s.as_bytes());
        }
    }
}

/// Per-aggregate state, indexed by group id.
enum GroupState {
    Count(Vec<i64>),
    SumInt(Vec<(i128, bool)>),
    SumFloat(FloatSums),
    /// With the bytes of all texts.
    Best(AggFunc, Vec<Value>, usize),
}

/// Exact sums per group. While there are few groups, values are first collected
/// per group, because a full buffer is much cheaper to add than single values.
struct FloatSums {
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
    fn settle(&mut self) {
        (0..self.filled.len()).for_each(|g| self.flush(g));
    }
}

impl GroupState {
    fn push(&mut self) {
        match self {
            GroupState::Count(v) => v.push(0),
            GroupState::SumInt(v) => v.push((0, false)),
            GroupState::SumFloat(s) => s.push(),
            GroupState::Best(_, v, _) => v.push(Value::Null),
        }
    }

    fn reserve(&mut self, groups: usize, held: &mut Held) -> Result<()> {
        match self {
            GroupState::Count(v) => reserve(v, groups, held),
            GroupState::SumInt(v) => reserve(v, groups, held),
            GroupState::SumFloat(s) => reserve(&mut s.sums, groups, held),
            GroupState::Best(_, v, _) => reserve(v, groups, held),
        }
    }

    /// Memory held, including what is reserved.
    fn bytes(&self) -> usize {
        fn array<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        match self {
            GroupState::Count(v) => array(v),
            GroupState::SumInt(v) => array(v),
            GroupState::SumFloat(s) => array(&s.sums) + array(&s.pending),
            GroupState::Best(_, v, text) => array(v) + text,
        }
    }

    fn update(&mut self, arg: Option<&Vector>, live: &[u64], ids: &[u32]) {
        let g = |i: usize| ids[i] as usize;
        match (self, arg.map(|v| &v.data)) {
            (GroupState::Count(c), _) => k::for_each_set(live, |i| c[g(i)] += 1),
            (GroupState::SumInt(s), Some(d)) => {
                let mut add = |i: usize, x: i64| {
                    let e = &mut s[g(i)];
                    *e = (e.0 + i128::from(x), true);
                };
                match d {
                    Data::I64(d) => k::for_each_set(live, |i| add(i, d[i])),
                    Data::ConstI64(c) => k::for_each_set(live, |i| add(i, *c)),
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
    fn merge(&mut self, id: usize, other: &GroupState, g: usize) {
        match (self, other) {
            (GroupState::Count(a), GroupState::Count(b)) => a[id] += b[g],
            (GroupState::SumInt(a), GroupState::SumInt(b)) => {
                a[id] = (a[id].0 + b[g].0, a[id].1 | b[g].1);
            }
            (GroupState::SumFloat(a), GroupState::SumFloat(b)) => {
                debug_assert!(b.filled.iter().all(|n| *n == 0), "settled first");
                a.sums[id].0.merge(&b.sums[g].0);
                a.sums[id].1 |= b.sums[g].1;
            }
            (GroupState::Best(f, a, text), GroupState::Best(_, b, _)) => {
                *text -= heap(&a[id]);
                merge_best(&mut a[id], *f, b[g].clone());
                *text += heap(&a[id]);
            }
            _ => unreachable!("workers share one plan"),
        }
    }

    fn finish(self, ty: DataType, cancel: &Cancel) -> Result<Vector<'static>> {
        fn sums<S, T>(
            s: Vec<(S, bool)>,
            cancel: &Cancel,
            f: impl Fn(S) -> Result<T>,
        ) -> Result<(Vec<T>, Option<Bits<'static>>)> {
            let valid = k::pack(s.len(), |i| s[i].1);
            let valid = s.iter().any(|x| !x.1).then(|| valid.into());
            // `collect` would reuse the allocation, which is up to 70 times too large.
            let mut out = Vec::with_capacity(s.len());
            for (i, (x, _)) in s.into_iter().enumerate() {
                cancel.check_at(i)?;
                out.push(f(x)?);
            }
            Ok((out, valid))
        }
        Ok(match self {
            GroupState::Count(c) => Vector { data: Data::I64(c.into()), valid: None },
            GroupState::SumInt(s) => {
                let (d, valid) = sums(s, cancel, |x| i64::try_from(x).map_err(|_| Error::Overflow))?;
                Vector { data: Data::I64(d.into()), valid }
            }
            GroupState::SumFloat(mut s) => {
                s.settle();
                let (d, valid) = sums(s.sums, cancel, |x| Ok(x.finish()))?;
                Vector { data: Data::F64(d.into()), valid }
            }
            GroupState::Best(_, b, _) => long_column(ty, b.into_iter().map(canonical), cancel)?,
        })
    }
}

enum GroupIndex {
    /// Slot `key - min` holds the group id plus one; 0 is empty. NULL is last.
    Dense { min: i64, slots: Vec<u32> },
    Int(HashMap<Option<i64>, u32, IntHash>),
    Bytes(HashMap<Box<[u8]>, u32, IntHash>),
}

enum GroupKeys {
    Int(Vec<Option<i64>>),
    /// Encoded form, for merging, and the values.
    Rows(Vec<(Box<[u8]>, Vec<Value>)>),
}

struct Groups<'a> {
    key_exprs: &'a [(String, Expr)],
    aggs: &'a [Aggregate],
    simd: SimdLevel,
    cancel: &'a Cancel,
    index: GroupIndex,
    keys: GroupKeys,
    /// Bytes behind the pointers of `index` and `keys`.
    behind: usize,
    held: Held<'a>,
    states: Vec<GroupState>,
    ids: Vec<u32>,
    /// Group id plus one for each code of a dictionary key; NULL is last.
    by_code: Option<(&'a Dictionary, Vec<u32>)>,
}

impl<'a> Groups<'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        key_exprs: &'a [(String, Expr)],
        aggs: &'a [Aggregate],
        floats: &[bool],
        single_int: bool,
        dense: Option<(i64, i64)>,
        memory: &'a Memory,
        simd: SimdLevel,
        cancel: &'a Cancel,
    ) -> Self {
        let state = |(a, float): (&Aggregate, &bool)| match (a.func, float) {
            (AggFunc::Count, _) => GroupState::Count(vec![]),
            (AggFunc::Sum, true) => GroupState::SumFloat(FloatSums::new(simd)),
            (AggFunc::Sum, false) => GroupState::SumInt(vec![]),
            (f, _) => GroupState::Best(f, vec![], 0),
        };
        let (index, keys) = match dense {
            Some((min, max)) => {
                let slots = vec![0; (max as i128 - min as i128) as usize + 2];
                (GroupIndex::Dense { min, slots }, GroupKeys::Int(vec![]))
            }
            None if single_int => {
                (GroupIndex::Int(HashMap::with_hasher(IntHash::new())), GroupKeys::Int(vec![]))
            }
            None => {
                (GroupIndex::Bytes(HashMap::with_hasher(IntHash::new())), GroupKeys::Rows(vec![]))
            }
        };
        let states = aggs.iter().zip(floats).map(state).collect();
        let held = memory.nothing();
        Groups { key_exprs, aggs, simd, cancel, index, keys, behind: 0, held, states, ids: vec![], by_code: None }
    }

    /// Memory of the index if it has room for `capacity` groups.
    fn index_bytes(&self, capacity: usize) -> usize {
        // A hash table keeps an eighth of its slots free, and one byte more per slot.
        let table = |entry: usize| capacity / 7 * 8 * (entry + 1);
        match &self.index {
            GroupIndex::Dense { slots, .. } => slots.capacity() * 4,
            GroupIndex::Int(_) => table(size_of::<(Option<i64>, u32)>()),
            GroupIndex::Bytes(_) => table(size_of::<(Box<[u8]>, u32)>()),
        }
    }

    /// Before up to `more` new groups: grow what is full. Small tables just grow, so that
    /// a query with few groups keeps small arrays.
    fn reserve(&mut self, more: usize) -> Result<()> {
        if self.len() < BATCH {
            return Ok(());
        }
        let (len, capacity) = (self.len(), self.index_capacity());
        if capacity - len < more {
            let (old, new) = (self.index_bytes(capacity), self.index_bytes((2 * capacity).max(len + more)));
            self.held.add(new)?;
            match &mut self.index {
                GroupIndex::Dense { .. } => {}
                GroupIndex::Int(m) => m.reserve(more),
                GroupIndex::Bytes(m) => m.reserve(more),
            }
            self.held.sub(old);
        }
        match &mut self.keys {
            GroupKeys::Int(k) => reserve(k, more, &mut self.held)?,
            GroupKeys::Rows(k) => reserve(k, more, &mut self.held)?,
        }
        self.states.iter_mut().try_for_each(|s| s.reserve(more, &mut self.held))
    }

    fn index_capacity(&self) -> usize {
        match &self.index {
            GroupIndex::Dense { .. } => usize::MAX,
            GroupIndex::Int(m) => m.capacity(),
            GroupIndex::Bytes(m) => m.capacity(),
        }
    }

    /// Count what the groups hold by now.
    fn count(&mut self) -> Result<()> {
        let index = self.index_bytes(self.index_capacity());
        let keys = match &self.keys {
            GroupKeys::Int(k) => k.capacity() * size_of::<Option<i64>>(),
            GroupKeys::Rows(k) => k.capacity() * size_of::<(Box<[u8]>, Vec<Value>)>(),
        };
        let states: usize = self.states.iter().map(GroupState::bytes).sum();
        self.held.set(index + keys + self.behind + states)
    }

    fn len(&self) -> usize {
        match &self.keys {
            GroupKeys::Int(k) => k.len(),
            GroupKeys::Rows(k) => k.len(),
        }
    }

    #[inline]
    fn locate_int(&mut self, key: Option<i64>) -> u32 {
        let GroupKeys::Int(keys) = &mut self.keys else { unreachable!("integer keys") };
        let fresh = keys.len() as u32;
        let id = match &mut self.index {
            GroupIndex::Dense { min, slots } => {
                let last = slots.len() - 1;
                let slot = &mut slots[key.map_or(last, |k| (k as u64).wrapping_sub(*min as u64) as usize)];
                if *slot == 0 {
                    *slot = fresh + 1;
                }
                *slot - 1
            }
            GroupIndex::Int(m) => *m.entry(key).or_insert(fresh),
            GroupIndex::Bytes(_) => unreachable!("integer keys"),
        };
        if id == fresh {
            keys.push(key);
            self.states.iter_mut().for_each(GroupState::push);
        }
        id
    }

    #[inline]
    fn locate_bytes(&mut self, key: &[u8], values: impl FnOnce() -> Vec<Value>) -> u32 {
        let (GroupIndex::Bytes(m), GroupKeys::Rows(keys)) = (&mut self.index, &mut self.keys) else {
            unreachable!("encoded keys")
        };
        if let Some(id) = m.get(key) {
            return *id;
        }
        let id = keys.len() as u32;
        m.insert(key.into(), id);
        let values = values();
        // Three allocations with 16 bytes each for the allocator.
        self.behind += 2 * key.len() + 48 + values.iter().map(|v| size_of::<Value>() + heap(v)).sum::<usize>();
        keys.push((key.into(), values));
        self.states.iter_mut().for_each(GroupState::push);
        id
    }

    /// Group ids by partition. Equal keys land in equal partitions everywhere.
    fn route(&self, router: Router) -> Result<Vec<Vec<u32>>> {
        let mut out = vec![Vec::new(); router.partitions()];
        for g in 0..self.len() {
            self.cancel.check_at(g)?;
            let part = match &self.keys {
                GroupKeys::Int(k) => router.int(k[g]),
                GroupKeys::Rows(k) => router.bytes(&k[g].0),
            };
            out[part].push(g as u32);
        }
        Ok(out)
    }

    /// Fold the listed groups of another worker into this table.
    fn merge(&mut self, other: &Self, groups: &[u32]) -> Result<()> {
        for (i, &g) in groups.iter().enumerate() {
            self.cancel.check_at(i)?;
            if i.is_multiple_of(BATCH) {
                self.count()?;
                self.reserve(BATCH.min(groups.len() - i))?;
            }
            let g = g as usize;
            let id = match &other.keys {
                GroupKeys::Int(k) => self.locate_int(k[g]),
                GroupKeys::Rows(k) => self.locate_bytes(&k[g].0, || k[g].1.clone()),
            };
            for (s, o) in self.states.iter_mut().zip(&other.states) {
                s.merge(id as usize, o, g);
            }
        }
        self.count()
    }

    fn finish(self, types: &[DataType]) -> Result<Chunk<'a>> {
        let (len, mut held) = (self.len(), self.held);
        held.add(len * types.iter().map(|t| Gathered::width(Some(*t))).sum::<usize>())?;
        let width = self.key_exprs.len();
        let mut cols: Vec<Vector> = match self.keys {
            GroupKeys::Int(k) => {
                let valid = k.iter().any(Option::is_none).then(|| k::pack(len, |i| k[i].is_some()).into());
                vec![Vector { data: Data::I64(k.iter().map(|k| k.unwrap_or(0)).collect()), valid }]
            }
            GroupKeys::Rows(k) => (0..width)
                .map(|c| long_column(types[c], k.iter().map(|r| r.1[c].clone()), self.cancel))
                .collect::<Result<_>>()?,
        };
        for (s, t) in self.states.into_iter().zip(&types[width..]) {
            cols.push(s.finish(*t, self.cancel)?);
        }
        held.set(cols.iter().map(Vector::bytes).sum())?;
        Ok(Chunk { len, cols, _held: held })
    }
}

type Inputs<'a> = (Vec<Vector<'a>>, Vec<Option<Vector<'a>>>);

impl<'a> Groups<'a> {
    /// Evaluate the keys and aggregate arguments of a batch.
    fn inputs(&self, b: &Batch<'a>) -> Result<Inputs<'a>> {
        let ev = Eval { batch: b, sel: &b.sel, simd: self.simd };
        let keys = self.key_exprs.iter().map(|(_, e)| ev.eval(e)).collect::<Result<_>>()?;
        let args = self.aggs.iter().map(|a| a.arg.as_ref().map(|e| ev.eval(e)).transpose());
        Ok((keys, args.collect::<Result<_>>()?))
    }

    fn update(&mut self, len: usize, sel: &[u64], (kv, args): &Inputs<'a>) -> Result<()> {
        let mut ids = std::mem::take(&mut self.ids);
        ids.clear();
        ids.resize(len, 0);
        self.reserve(k::count(sel) as usize)?;
        if matches!(self.keys, GroupKeys::Int(_)) {
            k::for_each_set(sel, |i| ids[i] = self.locate_int(int_at(&kv[0], i)));
        } else if let [Vector { data: Data::Dict(codes, d), valid }] = &kv[..] {
            // Look each distinct string up once, then group by code.
            let mut slots = match self.by_code.take() {
                Some((known, slots)) if std::ptr::eq(known, *d) => slots,
                _ => vec![0; d.len() + 1],
            };
            let mut buf = Vec::new();
            k::for_each_set(sel, |i| {
                let null = valid.as_ref().is_some_and(|v| !get_bit(v, i));
                let slot = if null { d.len() } else { codes[i] as usize };
                if slots[slot] == 0 {
                    buf.clear();
                    encode_key(&kv[0], i, &mut buf);
                    slots[slot] = 1 + self.locate_bytes(&buf, || vec![kv[0].value(i)]);
                }
                ids[i] = slots[slot] - 1;
            });
            self.by_code = Some((d, slots));
        } else {
            let mut buf = Vec::new();
            k::for_each_set(sel, |i| {
                buf.clear();
                kv.iter().for_each(|c| encode_key(c, i, &mut buf));
                ids[i] = self.locate_bytes(&buf, || kv.iter().map(|c| canonical(c.value(i))).collect());
            });
        }
        for (state, arg) in self.states.iter_mut().zip(args) {
            match arg {
                None => state.update(None, sel, &ids),
                Some(v) => state.update(Some(v), &active(sel, &v.valid), &ids),
            }
        }
        self.ids = ids;
        self.count()
    }

    /// Aggregate rows that a worker scattered into this partition.
    fn absorb(
        &mut self,
        cols: Vec<Gathered<'a>>,
        keys: &[Option<DataType>],
        args: &[Option<DataType>],
        batch: usize,
    ) -> Result<()> {
        let len = cols[0].len;
        let types = keys.iter().chain(args);
        let cols: Vec<Vector> = cols.into_iter().zip(types).map(|(g, t)| g.finish(*t)).collect();
        for start in (0..len).step_by(batch) {
            self.cancel.check()?;
            let n = batch.min(len - start);
            let (k, a) = cols.split_at(keys.len());
            let k = k.iter().map(|v| v.slice(start, n)).collect();
            let a = a.iter().zip(args).map(|(v, t)| t.map(|_| v.slice(start, n))).collect();
            self.update(n, &ones(n), &(k, a))?;
        }
        Ok(())
    }
}

/// Assigns keys to partitions, identically on every worker.
#[derive(Clone, Copy)]
enum Router {
    Hash { partitions: usize },
    /// Partition `(key - min) >> shift`, so each covers a small dense range.
    Range { min: i64, max: i64, shift: u32 },
}

impl Router {
    fn range((min, max): (i64, i64), at_most: usize) -> Self {
        let span = max.wrapping_sub(min) as u64;
        let shift = (0..64).find(|s| (span >> s) < at_most as u64).expect("span >> 63 < 2");
        Router::Range { min, max, shift }
    }
    fn partitions(self) -> usize {
        match self {
            Router::Hash { partitions } => partitions,
            Router::Range { min, max, shift } => (max.wrapping_sub(min) as u64 >> shift) as usize + 1,
        }
    }
    /// Key bounds of a partition, for direct indexing.
    fn bounds(self, part: usize) -> Option<(i64, i64)> {
        let Router::Range { min, max, shift } = self else { return None };
        let low = min as i128 + ((part as i128) << shift);
        let high = (low + (1i128 << shift) - 1).min(max as i128);
        Some((low as i64, high as i64))
    }
    #[inline]
    fn int(self, key: Option<i64>) -> usize {
        match self {
            Router::Hash { partitions } => {
                Self::hash(partitions, |h| {
                    std::hash::Hasher::write_u64(h, key.unwrap_or(0) as u64 ^ u64::from(key.is_none()));
                })
            }
            Router::Range { min, shift, .. } => {
                key.map_or(0, |k| (k.wrapping_sub(min) as u64 >> shift) as usize)
            }
        }
    }
    fn bytes(self, key: &[u8]) -> usize {
        Self::hash(self.partitions(), |h| std::hash::Hasher::write(h, key))
    }
    #[inline]
    fn hash(partitions: usize, feed: impl Fn(&mut IntHasher)) -> usize {
        // A fixed seed, so all workers agree, unlike the tables' own seeds.
        let mut h = IntHasher(0x2545_f491_4f6c_dd1d);
        feed(&mut h);
        (((h.0 >> 32) * partitions as u64) >> 32) as usize
    }
}

/// Grouping state of one worker. It aggregates locally while that reduces the
/// data. With about as many groups as rows it does not; rows are then only
/// scattered by key partition, and each partition is aggregated once.
struct Spread<'a> {
    groups: Groups<'a>,
    seen: usize,
    adaptive: bool,
    scattering: bool,
    router: Router,
    /// Keys, then aggregate arguments; `None` for COUNT(*).
    types: Vec<Option<DataType>>,
    parts: Vec<Vec<Gathered<'a>>>,
    lists: Vec<Vec<u32>>,
    memory: &'a Memory,
    /// The memory of `parts`.
    held: Held<'a>,
    /// Rows to expect per partition and worker.
    expected: usize,
}

/// Local groups must at least outgrow the cache before scattering is considered.
const MIN_SCATTER_GROUPS: usize = 32_768;

impl<'a> Partial<'a> for Spread<'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let inputs = self.groups.inputs(b)?;
        let n = k::count(&b.sel) as usize;
        self.seen += n;
        // Leave half of the memory for the groups. Beyond that, group locally, which
        // needs less if there are few groups after all.
        let width: usize = self.types.iter().map(|t| Gathered::width(*t)).sum();
        let first = if self.parts.is_empty() { self.router.partitions() * self.expected * width } else { 0 };
        let room = self.memory.has_plenty(first) && (first == 0 || self.held.set(first).is_ok());
        if !self.scattering || !room {
            self.groups.update(b.len, &b.sel, &inputs)?;
            let groups = self.groups.len();
            self.scattering |=
                self.adaptive && groups > MIN_SCATTER_GROUPS && groups * 2 > self.seen;
            return Ok(());
        }
        if self.parts.is_empty() {
            let row = || self.types.iter().map(|t| Gathered::with_capacity(*t, self.expected)).collect();
            self.parts = (0..self.router.partitions()).map(|_| row()).collect();
            self.lists = vec![vec![]; self.parts.len()];
        }
        let (kv, args) = &inputs;
        let (router, lists) = (self.router, &mut self.lists);
        if matches!(self.groups.keys, GroupKeys::Int(_)) {
            k::for_each_set(&b.sel, |i| lists[router.int(int_at(&kv[0], i))].push(i as u32));
        } else {
            let mut buf = Vec::new();
            k::for_each_set(&b.sel, |i| {
                buf.clear();
                kv.iter().for_each(|c| encode_key(c, i, &mut buf));
                lists[router.bytes(&buf)].push(i as u32);
            });
        }
        let mut parts = lists.iter().zip(&mut self.parts);
        let held = &mut self.held;
        if parts.any(|(rows, cols)| cols.iter_mut().any(|g| g.reserve(rows.len(), held).is_err())) {
            lists.iter_mut().for_each(Vec::clear);
            return self.groups.update(b.len, &b.sel, &inputs);
        }
        for (rows, cols) in lists.iter_mut().zip(&mut self.parts) {
            if rows.is_empty() {
                continue;
            }
            let vectors = kv.iter().map(Some).chain(args.iter().map(Option::as_ref));
            for (g, v) in cols.iter_mut().zip(vectors) {
                if let Some(v) = v {
                    g.append(v, rows);
                }
            }
            rows.clear();
        }
        self.held.set(self.parts.iter().flatten().map(Gathered::bytes).sum())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests that time whole queries cannot tell which loop noticed the token.
    #[test]
    fn a_fired_token_stops_every_step_of_a_grouping() {
        let (live, fired) = (Cancel::new(), Cancel::new());
        fired.cancel();
        let ints = || (0..10).map(Value::Int64);
        assert!(long_column(DataType::Int64, ints(), &live).is_ok());
        // Above all it must not return the values up to the check.
        assert_eq!(long_column(DataType::Int64, ints(), &fired).err(), Some(Error::Cancelled));

        let keys = [("k".to_string(), Expr::Column(0))];
        let aggs = [Aggregate { name: "s".into(), func: AggFunc::Sum, arg: Some(Expr::Column(0)) }];
        let types = [DataType::Int64; 2];
        let (key, arg) = ([Some(types[0])], [Some(types[1])]);
        let column = || {
            let mut g = Gathered::new(key[0]);
            g.append(&from_values(types[0], ints()).unwrap(), &(0..10).collect::<Vec<_>>());
            g
        };
        let memory = Memory::new(crate::Limits::default());
        let groups = |c| Groups::new(&keys, &aggs, &[false], true, None, &memory, SimdLevel::Portable, c);
        for (cancel, want) in [(&live, None), (&fired, Some(Error::Cancelled))] {
            let mut full = groups(&live);
            full.absorb(vec![column(), column()], &key, &arg, BATCH).unwrap();
            assert_eq!(full.len(), 10);
            let mut other = groups(cancel);
            assert_eq!(other.absorb(vec![column(), column()], &key, &arg, BATCH).err(), want);
            assert_eq!(other.merge(&full, &[0, 1]).err(), want);
            full.cancel = cancel;
            assert_eq!(full.route(Router::Hash { partitions: 2 }).err(), want);
            assert_eq!(full.finish(&types).err(), want);
        }
    }
}
