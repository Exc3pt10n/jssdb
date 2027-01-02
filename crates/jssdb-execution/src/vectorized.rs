//! Vectorized, morsel-parallel execution. A logical plan is lowered to physical
//! pipelines that push batches of up to `BATCH` rows into an aggregate or result.
//!
//! A batch carries a selection bitmap instead of being compacted, so filters copy
//! nothing. Expressions run over whole batches. Data-dependent errors count only
//! on rows that are selected and non-null, which matches row-at-a-time semantics.

mod bestby;
mod compact;
mod few;
mod filter;
mod group;
mod join;
mod keyset;
mod narrow;
mod pack;
mod sort;
mod spill;
mod longs;
mod states;
mod stream;
mod values;
mod window;

use crate::workers::spread;
use crate::memory::{Held, Memory, heap, reserve, row_bytes};
use crate::{compare_by, kernels as k, sort_rows};
use jssdb_jqir::{
    AggFunc, Aggregate, ArithOp, CallFn, CallResult, CmpOp, DatePart, Expr, JoinKind, LongFn, MAX_TEXT, Node, Operand, SortKey, TextFn, ValidatedPlan, expr_field, node_schema,
    node_width,
};
use jssdb_storage::{Chunk as StoredChunk, Part, Plain, Room, Spool};
use jssdb_storage::{Column, ColumnData, Database, Decimals, Dictionary, Narrow, Streamed, each_width, ZONE_ROWS, Zones, get_bit};
use jssdb_types::{
    BinnedSum, Cancel, DataType, Error, ExactSum, Meaning, Moments, Reading, Result, Rounding, Schema, Value, WideMoments, canonical_f64,
    cmp_f64, to_text,
};
use group::Shape;
use join::JoinTable;
use keyset::KeySet;
use longs::LongSums;
use states::GroupState;
use sort::Top;
use values::Values;
use stream::{Input, Window};
use std::borrow::Cow;
use std::sync::{Arc, Mutex, PoisonError};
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
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("popcnt") && std::is_x86_feature_detected!("fma") {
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
    /// See `with_spill`.
    spill: Option<usize>,
}

impl Default for VectorOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        VectorOptions { batch: BATCH, threads, simd: SimdLevel::detect(), spill: None }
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
    pub(crate) fn threads(self) -> usize {
        self.threads
    }
    /// Use temporary files even if there is enough memory, and let each worker keep only about so
    /// many bytes before it writes them. For tests.
    pub fn with_spill(self, share: usize) -> Self {
        VectorOptions { spill: Some(share), ..self }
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
    /// Rows of a plain text column: one more offset than rows, into the text.
    Texts(&'a [usize], &'a str),
    /// Owned texts in one piece, from the given one on.
    Flat(Arc<Flat>, usize),
    /// Text as codes into a sorted dictionary.
    Dict(Cow<'a, [u32]>, &'a Dictionary),
    /// Rows of a narrow table column, or of a piece of one, from the given one on. Only in the columns of a `Batch`:
    /// `Vector::settle` decodes them, and what reads few rows takes them from here.
    NarrowI64(Cow<'a, Narrow>, usize),
    NarrowF64(Cow<'a, Decimals>, usize),
    ConstI64(i64),
    ConstF64(f64),
    ConstStr(&'a str),
    /// A column no later operator reads; never evaluated.
    Unused,
}

/// Texts one behind the other, which takes less time and memory than one `String` for each.
#[derive(Clone)]
struct Flat {
    /// One more than texts, beginning with 0.
    offsets: Vec<usize>,
    bytes: String,
}

impl Default for Flat {
    fn default() -> Self {
        Flat { offsets: vec![0], bytes: String::new() }
    }
}

impl Flat {
    fn get(&self, i: usize) -> &str {
        &self.bytes[self.offsets[i]..self.offsets[i + 1]]
    }

    fn push(&mut self, s: &str) {
        self.bytes.push_str(s);
        self.offsets.push(self.bytes.len());
    }

    /// Append texts whose ends in `bytes` follow the first of `offsets`.
    fn extend(&mut self, offsets: &[usize], bytes: &str) {
        let (from, at) = (offsets[0], self.bytes.len());
        self.bytes.push_str(&bytes[from..offsets[offsets.len() - 1]]);
        self.offsets.extend(offsets[1..].iter().map(|o| o - from + at));
    }

    fn heap(&self) -> usize {
        self.offsets.capacity() * size_of::<usize>() + self.bytes.capacity()
    }
}

impl<'a> From<Flat> for Data<'a> {
    fn from(f: Flat) -> Self {
        Data::Flat(Arc::new(f), 0)
    }
}

impl<'a> Data<'a> {
    fn slice(&self, start: usize, len: usize) -> Data<'a> {
        let range = start..start + len;
        match self {
            Data::I64(d) => Data::I64(d[range].to_vec().into()),
            Data::F64(d) => Data::F64(d[range].to_vec().into()),
            Data::Bool(b) => Data::Bool(b[start / 64..range.end.div_ceil(64)].to_vec().into()),
            Data::Str(s) => Data::Str(s[range].to_vec()),
            Data::Texts(o, t) => Data::Texts(&o[start..=start + len], t),
            Data::Flat(f, from) => Data::Flat(f.clone(), from + start),
            Data::Dict(c, d) => Data::Dict(c[range].to_vec().into(), d),
            constant => constant.clone(),
        }
    }

    fn text(&self, i: usize) -> &str {
        match self {
            Data::Str(s) => &s[i],
            Data::Texts(o, t) => &t[o[i]..o[i + 1]],
            Data::Flat(f, from) => f.get(from + i),
            Data::Dict(c, d) => d.get(c[i]),
            Data::ConstStr(s) => s,
            _ => unreachable!("validated operand types"),
        }
    }

    /// Like `text`, but it outlives the batch.
    fn shared(&self, i: usize) -> Cow<'a, str> {
        match self {
            Data::Str(s) => s[i].clone(),
            Data::Texts(o, t) => t[o[i]..o[i + 1]].into(),
            Data::Flat(f, from) => f.get(from + i).to_string().into(),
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

impl<'a> Batch<'a> {
    /// Keep the live rows for which the predicate holds. Says whether there are any.
    fn keep(&mut self, predicate: &'a Expr, simd: SimdLevel) -> Result<bool> {
        let p = Eval { batch: self, sel: &self.sel, simd }.eval(predicate)?;
        let Data::Bool(bits) = &p.data else { unreachable!("validated predicate") };
        self.sel = zip(&active(&self.sel, &p.valid), bits, |x, y| x & y).into();
        Ok(self.sel.iter().any(|w| *w != 0))
    }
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
        ColumnData::NarrowInt64(n) => Data::NarrowI64(Cow::Borrowed(n), start),
        ColumnData::NarrowFloat64(d) => Data::NarrowF64(Cow::Borrowed(d), start),
        ColumnData::Bool(b) => Data::Bool(b[words.clone()].into()),
        ColumnData::Utf8 { offsets, bytes } => Data::Texts(&offsets[start..=start + len], bytes),
        ColumnData::Dictionary { codes, dictionary } => {
            Data::Dict(codes[start..start + len].into(), dictionary)
        }
    };
    Vector { data, valid: c.validity().map(|v| v[words].into()) }
}

impl<'a> Vector<'a> {
    fn is_narrow(&self) -> bool {
        matches!(self.data, Data::NarrowI64(..) | Data::NarrowF64(..))
    }

    /// Decoded if it is narrow. Rows that are not `live` may become 0, which saves time if they are most of the `len` rows.
    fn settle(&self, len: usize, live: Option<&[u64]>, simd: SimdLevel) -> Vector<'a> {
        let few = live.filter(|l| k::count(l) as usize * 8 < len);
        macro_rules! decode {
            ($get:expr, $start:expr, $all:path) => {
                if let Some(live) = few {
                    let mut out = vec![Default::default(); len];
                    k::for_each_set(live, |i| out[i] = $get.get($start + i));
                    out.into()
                } else {
                    $all($get, *$start..$start + len, simd).into()
                }
            };
        }
        let data = match &self.data {
            Data::NarrowI64(n, start) => Data::I64(decode!(n, start, k::integers)),
            Data::NarrowF64(d, start) => Data::F64(decode!(d, start, k::floats)),
            settled => settled.clone(),
        };
        Vector { data, valid: self.valid.clone() }
    }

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
            Data::Flat(f, _) => f.heap(),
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
            Data::NarrowI64(n, start) => Value::Int64(n.get(start + i)),
            Data::NarrowF64(d, start) => Value::Float64(d.get(start + i)),
            Data::Bool(b) => Value::Bool(get_bit(b, i)),
            Data::Str(_) | Data::Texts(..) | Data::Flat(..) | Data::Dict(..) => Value::Utf8(self.data.text(i).to_string()),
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
fn compare_codes(op: CmpOp, codes: &[u32], d: &Dictionary, s: &str, simd: SimdLevel) -> Vec<u64> {
    let (at, found) = d.lower_bound(s);
    let after = at + u32::from(found);
    let n = codes.len();
    match op {
        CmpOp::Eq if !found => vec![0; n.div_ceil(64)],
        CmpOp::Ne if !found => ones(n),
        CmpOp::Le => k::cmp_u32_const(CmpOp::Lt, codes, after, simd),
        CmpOp::Gt => k::cmp_u32_const(CmpOp::Ge, codes, after, simd),
        _ => k::cmp_u32_const(op, codes, at, simd),
    }
}

/// Bytes that joining texts may give in one batch.
const MAX_JOINED: usize = 1 << 28;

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
            Expr::Column(i) => self.batch.cols[*i].settle(n, Some(self.sel), self.simd),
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
                if let (Expr::Column(a), Expr::Column(b)) = (&**a, &**b) {
                    let (a, b) = (&self.batch.cols[*a], &self.batch.cols[*b]);
                    if let Some(bits) = filter::alike(*op, a, b, n, self.simd) {
                        return Ok(Vector { data: Data::Bool(bits.into()), valid: both_valid(a.valid.clone(), b.valid.clone()) });
                    }
                }
                let narrow = match (&**a, &**b) {
                    (Expr::Column(i), Expr::Literal(_, c)) => Some((*op, &self.batch.cols[*i], c)),
                    (Expr::Literal(_, c), Expr::Column(i)) => Some((op.flip(), &self.batch.cols[*i], c)),
                    _ => None,
                };
                if let Some((op, v, c)) = narrow.filter(|(.., c)| !c.is_null())
                    && let Some(bits) = narrow::compare(op, v, c, n, self.simd)
                {
                    return Ok(Vector { data: Data::Bool(bits.into()), valid: v.valid.clone() });
                }
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                let bits = self.compare(*op, &a.data, &b.data);
                Vector { data: Data::Bool(bits.into()), valid: both_valid(a.valid, b.valid) }
            }
            Expr::And(a, b) => self.kleene(self.eval(a)?, self.eval(b)?, false),
            Expr::Or(a, b) => if let Some(v) = self.among(e)? { v } else { self.kleene(self.eval(a)?, self.eval(b)?, true) },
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
                    Data::I64(d) => Data::I64(k::date_parts(*p, d, self.simd).into()),
                    Data::ConstI64(c) => Data::ConstI64(p.of(*c)),
                    _ => unreachable!("validated operand types"),
                };
                Vector { data, valid: a.valid }
            }
            Expr::Zone(z, a) => {
                let a = self.eval(a)?;
                let data = match &a.data {
                    Data::I64(d) => Data::I64(d.iter().map(|t| z.of(*t)).collect()),
                    Data::ConstI64(c) => Data::ConstI64(z.of(*c)),
                    _ => unreachable!("validated operand types"),
                };
                Vector { data, valid: a.valid }
            }
            Expr::Long(f, args) => {
                let args = args.iter().map(|a| self.eval(a)).collect::<Result<Vec<_>>>()?;
                self.long(*f, &args)?
            }
            Expr::Call(f, args) => {
                let args = args.iter().map(|a| self.eval(a)).collect::<Result<Vec<_>>>()?;
                self.call(*f, &args)?
            }
            Expr::If(c, a, b) => {
                let c = self.eval(c)?;
                let yes = active(self.bools(&c), &c.valid);
                let part = |e, sel: Vec<u64>| Eval { sel: &sel, ..*self }.eval(e);
                let a = part(a, zip(self.sel, &yes, |s, y| s & y))?;
                let b = part(b, zip(self.sel, &yes, |s, y| s & !y))?;
                self.choose(&yes, a, b)
            }
            Expr::Concat(..) => self.concat(e)?,
            Expr::ToText(m, a) => {
                let a = self.eval(a)?;
                Vector { data: self.to_text(*m, &a), valid: a.valid }
            }
            Expr::Round(r, a) => {
                let a = self.eval(a)?;
                self.round(*r, a)?
            }
            Expr::FromText(r, a) => {
                let a = self.eval(a)?;
                self.read(*r, &a)?
            }
            Expr::Text(f, a) => {
                let a = self.eval(a)?;
                Vector { data: self.text_fn(f, &a.data), valid: a.valid }
            }
        })
    }

    /// All texts of a chain at once, so that each is copied once.
    fn concat(&self, e: &'a Expr) -> Result<Vector<'a>> {
        fn chain<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
            match e {
                Expr::Concat(a, b) => [a, b].into_iter().for_each(|e| chain(e, out)),
                _ => out.push(e),
            }
        }
        let mut parts = Vec::new();
        chain(e, &mut parts);
        let parts = parts.into_iter().map(|e| self.eval(e)).collect::<Result<Vec<_>>>()?;
        let valid = parts.iter().fold(None, |all, p| both_valid(all, p.valid.clone()));
        let some = active(self.sel, &valid);
        let len = |i| if get_bit(&some, i) { parts.iter().map(|p| p.data.text(i).len()).sum() } else { 0 };
        let lens: Vec<usize> = (0..self.batch.len).map(len).collect();
        // Before it is built: a text joined with itself again and again soon exceeds any memory.
        if lens.iter().sum::<usize>() > MAX_JOINED {
            return Err(Error::ResourceLimit(format!("the query joins texts to more than {MAX_JOINED} bytes at once")));
        }
        let one = |(i, len): (usize, usize)| {
            let mut s = String::with_capacity(len);
            if get_bit(&some, i) {
                parts.iter().for_each(|p| s.push_str(p.data.text(i)));
            }
            s.into()
        };
        Ok(Vector { data: Data::Str(lens.into_iter().enumerate().map(one).collect()), valid })
    }

    fn to_text(&self, m: Meaning, a: &Vector<'a>) -> Data<'a> {
        let some = active(self.sel, &a.valid);
        let one = |i| match get_bit(&some, i).then(|| to_text(m, &a.value(i))) {
            Some(Value::Utf8(s)) => s.into(),
            _ => "".into(),
        };
        Data::Str((0..self.batch.len).map(one).collect())
    }

    /// Only rows in use can fail.
    fn round(&self, r: Rounding, a: Vector<'a>) -> Result<Vector<'a>> {
        let x = |i: usize| match &a.data {
            Data::F64(d) => d[i],
            Data::ConstF64(c) => *c,
            _ => unreachable!("validated operand types"),
        };
        let some = active(self.sel, &a.valid);
        let n = self.batch.len;
        let data = if r.can_fail() {
            let mut out = vec![0i64; n];
            let mut failed = None;
            k::for_each_set(&some, |i| match r.apply(x(i)) {
                Ok(Value::Int64(v)) => out[i] = v,
                Ok(_) => unreachable!("rounded to an i64"),
                Err(e) => failed = Some(e),
            });
            if let Some(e) = failed {
                return Err(e);
            }
            Data::I64(out.into())
        } else {
            let mut out = vec![0f64; n];
            k::for_each_set(&some, |i| {
                if let Ok(Value::Float64(v)) = r.apply(x(i)) {
                    out[i] = v;
                }
            });
            Data::F64(out.into())
        };
        Ok(Vector { data, valid: a.valid })
    }

    /// Only rows in use are read: another one may hold anything.
    fn read(&self, r: Reading, a: &Vector<'a>) -> Result<Vector<'a>> {
        self.collect(r.ty, &active(self.sel, &a.valid), |i| r.read(a.data.text(i)))
    }

    fn long(&self, f: LongFn, args: &[Vector<'a>]) -> Result<Vector<'a>> {
        let valid = args.iter().fold(None, |all, a| both_valid(all, a.valid.clone()));
        Ok(Vector { data: longs::apply(f, args, &active(self.sel, &valid), self.batch.len)?, valid })
    }

    /// Only rows in use are computed: another one may hold anything.
    fn call(&self, f: CallFn, args: &[Vector<'a>]) -> Result<Vector<'a>> {
        let valid = args.iter().fold(None, |all, a| both_valid(all, a.valid.clone()));
        let some = active(self.sel, &valid);
        let n = self.batch.len;
        let mut failed = None;
        let mut each = |put: &mut dyn FnMut(usize, CallResult)| {
            let mut operands = [Operand::Int(0); 3];
            k::for_each_set(&some, |i| {
                if failed.is_some() {
                    return;
                }
                for (o, a) in operands.iter_mut().zip(args) {
                    *o = match &a.data {
                        Data::I64(d) => Operand::Int(d[i]),
                        Data::ConstI64(c) => Operand::Int(*c),
                        Data::F64(d) => Operand::Float(d[i]),
                        Data::ConstF64(c) => Operand::Float(*c),
                        d => Operand::Text(d.text(i)),
                    };
                }
                match f.compute(&operands[..args.len()]) {
                    Ok(r) => put(i, r),
                    Err(e) => failed = Some(e),
                }
            });
        };
        let data = match f.output() {
            DataType::Int64 => {
                let mut out = vec![0i64; n];
                each(&mut |i, r| if let CallResult::Int(v) = r { out[i] = v });
                Data::I64(out.into())
            }
            DataType::Float64 => {
                let mut out = vec![0f64; n];
                each(&mut |i, r| if let CallResult::Float(v) = r { out[i] = v });
                Data::F64(out.into())
            }
            _ => {
                let mut out = vec![Cow::Borrowed(""); n];
                // Together they may not be longer than one of them alone.
                let mut left = Some(MAX_TEXT);
                each(&mut |i, r| match r {
                    CallResult::Text(s) => {
                        left = left.and_then(|l| l.checked_sub(s.len()));
                        if left.is_some() {
                            out[i] = s.into();
                        }
                    }
                    CallResult::Piece(r) => out[i] = match args[0].data.shared(i) {
                        Cow::Borrowed(s) => s[r].into(),
                        Cow::Owned(s) => s[r].to_string().into(),
                    },
                    _ => unreachable!("a text"),
                });
                if left.is_none() {
                    return Err(Error::ResourceLimit(format!("the query makes texts of more than {MAX_TEXT} bytes at once")));
                }
                Data::Str(out.into())
            }
        };
        match failed {
            Some(e) => Err(e),
            None => Ok(Vector { data, valid }),
        }
    }

    /// The values of `get` for the rows in `some`, which gives NULL for the others.
    fn collect(&self, ty: DataType, some: &[u64], mut get: impl FnMut(usize) -> Result<Value>) -> Result<Vector<'a>> {
        let mut failed = None;
        let one = |i| match get_bit(some, i).then(|| get(i)) {
            Some(Ok(v)) => v,
            Some(Err(e)) => {
                failed.get_or_insert(e);
                Value::Null
            }
            None => Value::Null,
        };
        let values: Vec<Value> = (0..self.batch.len).map(one).collect();
        if let Some(e) = failed {
            return Err(e);
        }
        let bits = |f: &dyn Fn(&Value) -> bool| {
            let mut out = vec![0u64; values.len().div_ceil(64)];
            values.iter().enumerate().filter(|(_, v)| f(v)).for_each(|(i, _)| out[i / 64] |= 1 << (i % 64));
            out
        };
        let valid = Some(bits(&|v| !v.is_null()).into());
        let data = match ty {
            DataType::Bool => Data::Bool(bits(&|v| *v == Value::Bool(true)).into()),
            DataType::Float64 => Data::F64(values.iter().map(|v| if let Value::Float64(x) = v { *x } else { 0.0 }).collect()),
            DataType::Int64 => Data::I64(values.iter().map(|v| if let Value::Int64(x) = v { *x } else { 0 }).collect()),
            DataType::Utf8 => Data::Str(values.into_iter().map(|v| if let Value::Utf8(s) = v { s.into() } else { "".into() }).collect()),
        };
        Ok(Vector { data, valid })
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
            TextFn::ByteLength => Data::I64(match a {
                Data::Texts(o, _) => o.windows(2).map(|w| (w[1] - w[0]) as i64).collect(),
                _ => (0..n).map(|i| a.text(i).len() as i64).collect(),
            }),
            TextFn::Like(l) => Data::Bool(match a {
                // Try each entry of a small dictionary once instead of each row.
                Data::Dict(codes, d) if d.len() <= n => {
                    let hits: Vec<bool> = (0..d.len()).map(|c| l.matches(d.get(c as u32))).collect();
                    k::pack(n, |i| hits[codes[i] as usize]).into()
                }
                // Going through the text at once beats starting anew in every row.
                Data::Texts(o, t) if l.has_text() && k::count(self.sel) as usize * 4 >= n => {
                    let mut hits = vec![0u64; n.div_ceil(64)];
                    l.search(t, o, |i| hits[i / 64] |= 1 << (i % 64));
                    hits.into()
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
            TextFn::Pad { left, to, with } => {
                let one = |i| if get_bit(self.sel, i) { jssdb_jqir::pad(a.text(i), *left, *to, with).into() } else { "".into() };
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
            (Data::Dict(c, d), Data::ConstStr(s)) => compare_codes(op, c, d, s, self.simd),
            (Data::ConstStr(s), Data::Dict(c, d)) => compare_codes(op.flip(), c, d, s, self.simd),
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
        // If a number overflows, perhaps in a row that does not count, the loops below find out.
        if let (Data::I64(x), Data::I64(y), ArithOp::Add | ArithOp::Sub) = (&a.data, &b.data, op)
            && let Some(out) = k::add_or_sub(x, y, op == ArithOp::Sub, self.simd)
        {
            return Ok(Vector { data: Data::I64(out.into()), valid });
        }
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

/// Copies of texts up to this size take about as much memory as references to them.
const SHORT_TEXT: usize = 24;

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
            Data::Flat(f, _) => reserve(&mut own(f).offsets, rows, held),
            Data::Dict(c, _) => reserve(c.to_mut(), rows, held),
            _ => Ok(()),
        }
    }

    /// Memory held, including what is reserved.
    fn bytes(&self) -> usize {
        let data = match &self.data {
            Data::I64(Cow::Owned(d)) => d.capacity() * 8,
            Data::F64(Cow::Owned(d)) => d.capacity() * 8,
            Data::Str(s) => s.capacity() * size_of::<Cow<str>>(),
            Data::Flat(f, _) => f.heap(),
            Data::Dict(Cow::Owned(c), _) => c.capacity() * 4,
            _ => 0,
        };
        data + self.valid.capacity() + self.text
    }

    /// Text stays in codes as long as all of it comes from one dictionary, and in one piece once some comes that way.
    fn choose_text(&mut self, v: &Vector<'a>) {
        match (&mut self.data, &v.data) {
            (Data::Str(_), Data::Dict(_, d)) if self.len == 0 => self.data = Data::Dict(vec![].into(), d),
            (Data::Str(_) | Data::Dict(..), Data::Flat(..)) => {
                let mut texts = Flat::default();
                (0..self.len).for_each(|i| texts.push(self.data.text(i)));
                (self.data, self.text) = (texts.into(), 0);
            }
            (Data::Dict(_, d), Data::Dict(_, e)) if std::ptr::eq(*d, *e) => {}
            (Data::Dict(..), Data::ConstStr(_)) if v.valid.as_ref().is_some_and(|v| v.iter().all(|w| *w == 0)) => {}
            (Data::Dict(..), _) => self.spell_out(),
            _ => {}
        }
    }

    /// Before the first rows of `v`: copy its texts if they are short. Rows that are taken from here and there and
    /// then used one after the other are much faster to read that way.
    fn pack_text(&mut self, v: &Vector<'a>) {
        if let (0, Data::Str(_), Data::Texts(o, _)) = (self.len, &self.data, &v.data)
            && o[o.len() - 1] - o[0] <= (o.len() - 1) * SHORT_TEXT
        {
            self.data = Flat::default().into();
        }
    }

    /// Replace codes by references to their strings.
    fn spell_out(&mut self) {
        if let Data::Dict(c, d) = &self.data {
            self.data = Data::Str(c.iter().map(|c| Cow::Borrowed(d.get(*c))).collect());
        }
    }

    fn append(&mut self, v: &Vector<'a>, rows: &[u32]) {
        self.choose_text(v);
        let at = rows.iter().map(|r| *r as usize);
        match (&mut self.data, &v.data) {
            (Data::Unused, _) => return,
            (Data::I64(o), Data::I64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::I64(o), Data::NarrowI64(n, start)) => {
                let base = n.base();
                each_width!(n.codes(), d => {
                    let d = &d[*start..];
                    o.to_mut().extend(at.map(|i| base.wrapping_add(i64::from(d[i]))))
                })
            }
            (Data::F64(o), Data::NarrowF64(d, start)) => o.to_mut().extend(at.map(|i| d.get(start + i))),
            (Data::I64(o), Data::ConstI64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::I64(o), Data::Bool(b)) => o.to_mut().extend(at.map(|i| i64::from(get_bit(b, i)))),
            (Data::F64(o), Data::F64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::F64(o), Data::ConstF64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::Dict(o, _), Data::Dict(c, _)) => o.to_mut().extend(at.map(|i| c[i])),
            // Only NULLs, for which any code will do.
            (Data::Dict(o, _), Data::ConstStr(_)) => o.to_mut().extend(at.map(|_| 0)),
            (Data::Str(o), Data::Dict(c, d)) => o.extend(at.map(|i| Cow::Borrowed(d.get(c[i])))),
            (Data::Str(o), Data::Str(d)) => {
                let text = &mut self.text;
                o.extend(at.map(|i| {
                    *text += owned(&d[i]);
                    d[i].clone()
                }));
            }
            (Data::Flat(o, _), Data::Flat(f, from)) => {
                let o = own(o);
                at.for_each(|i| o.push(f.get(from + i)));
            }
            // A NULL may stand for anything.
            (Data::Flat(o, _), d) => {
                let o = own(o);
                at.for_each(|i| o.push(d.text(i)));
            }
            (Data::Str(o), Data::Texts(..)) => o.extend(at.map(|i| v.data.shared(i))),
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

    /// For a table, where NULL is a zero value.
    fn chunk(self, ty: Option<DataType>) -> Result<StoredChunk> {
        let (n, null) = (self.len, |i: usize| self.valid.get(i) == Some(&false));
        let validity = k::pack(n, |i| !null(i));
        let data = match (ty, self.data) {
            (Some(DataType::Bool), Data::I64(d)) => Plain::Bool(k::pack(n, |i| d[i] != 0 && !null(i))),
            (_, Data::I64(d)) => {
                let mut d = d.into_owned();
                (0..n).filter(|i| null(*i)).for_each(|i| d[i] = 0);
                Plain::Int64(d)
            }
            (_, Data::F64(d)) => {
                let mut d = d.into_owned();
                (0..n).filter(|i| null(*i)).for_each(|i| d[i] = 0.0);
                Plain::Float64(d)
            }
            (_, Data::Flat(f, 0)) if self.valid.is_empty() => {
                let Flat { offsets, bytes } = Arc::unwrap_or_clone(f);
                Plain::Utf8 { offsets, bytes }
            }
            (_, d) => {
                let (mut offsets, mut bytes) = (Vec::with_capacity(n + 1), String::new());
                offsets.push(0);
                for i in 0..n {
                    bytes.push_str(if null(i) { "" } else { d.text(i) });
                    offsets.push(bytes.len());
                }
                Plain::Utf8 { offsets, bytes }
            }
        };
        StoredChunk::from_parts(data, validity, n)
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

/// What nobody else has yet.
fn own(f: &mut Arc<Flat>) -> &mut Flat {
    Arc::make_mut(f)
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
    /// It may only start once all pipelines of earlier stages have ended.
    stage: usize,
    /// Only the first rows in some order are wanted.
    top: Option<Top>,
}

enum Source<'a> {
    Table {
        /// `None` for columns no operator reads.
        cols: Vec<Option<Input<'a>>>,
        rows: usize,
        /// Conjuncts that zone maps can refute without reading data.
        prune: Vec<(Input<'a>, CmpOp, &'a Value)>,
    },
    Chunks { chunks: Vec<Chunk<'a>>, batches: Vec<(usize, usize, usize)> },
    /// The build rows of a flipped join that found a match, or those that did not. The
    /// latter come with NULLs for these columns.
    Marked { table: Arc<JoinTable<'a>>, matched: bool, nulls: Vec<Option<DataType>> },
    /// What did not fit into memory. One partition takes the place of one morsel.
    Parts(Arc<dyn spill::Parts<'a> + 'a>),
}

enum Op<'a> {
    Filter(&'a Expr),
    /// `None` for outputs that nobody reads and that cannot fail.
    Project(Vec<Option<&'a Expr>>),
    /// Shared, since several inputs of a union may probe the same table.
    Probe(Arc<JoinTable<'a>>),
    /// Keep the rows whose key in a column is in the set (`true`) or not in it: a semi or anti join.
    Among(Arc<KeySet<'a>>, usize, bool),
    /// Drop rows that a later join would drop because of their key in a column. Some of them may stay.
    Sift(Arc<KeySet<'a>>, usize),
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

fn zones_may_match(zones: &Zones, covered: std::ops::Range<usize>, op: CmpOp, v: &Value) -> bool {
    match (zones, v) {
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

/// Only integer arithmetic, the strict reading of texts and rounding to an integer can fail. A predicate using them
/// must run on every row, because skipping a zone could hide an error.
fn infallible(e: &Expr) -> bool {
    match e {
        Expr::Column(_) | Expr::Literal(..) => true,
        Expr::Arith(..) | Expr::Long(..) => false,
        Expr::Call(f, args) => !f.can_fail() && args.iter().all(infallible),
        Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => infallible(a) && infallible(b),
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) => infallible(a),
        Expr::FromText(r, a) => !r.strict && infallible(a),
        Expr::Round(r, a) => !r.can_fail() && infallible(a),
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
        Pipeline { source: Source::Chunks { chunks, batches }, ops: vec![], stage: 0, top: None }
    }

    fn filter(&mut self, predicate: &'a Expr) {
        let only_safe_filters = self.ops.iter().all(|o| matches!(o, Op::Filter(e) if infallible(e)));
        if let Source::Table { cols, prune, .. } = &mut self.source
            && only_safe_filters
            && infallible(predicate)
        {
            let mut found = Vec::new();
            conjuncts(predicate, &mut found);
            let found = found.into_iter().filter(|(_, _, v)| !v.is_null());
            let bind = |(c, op, v): (usize, _, _)| (cols[c].expect("the predicate reads it"), op, v);
            for (c, op, v) in found.map(bind) {
                if !c.streamed && matches!(v, Value::Utf8(_)) {
                    c.column.compared_with_text(jssdb_storage::parallel::available());
                }
                prune.push((c, op, v));
            }
        }
        self.ops.push(Op::Filter(predicate));
    }

    /// `None` for outputs that nobody needs.
    fn project(&mut self, exprs: &[Option<&'a Expr>]) {
        // Picking columns of a table leaves it a table, which a join can use where it is.
        if let Source::Table { cols, .. } = &mut self.source
            && self.ops.is_empty()
            && exprs.iter().flatten().all(|e| matches!(e, Expr::Column(_)))
        {
            let pick = |e: &Option<&Expr>| if let Some(Expr::Column(c)) = e { cols[*c] } else { None };
            *cols = exprs.iter().map(pick).collect();
            return;
        }
        self.ops.push(Op::Project(exprs.to_vec()));
    }

    fn batches(&self, batch: usize) -> usize {
        match &self.source {
            Source::Table { rows, .. } => rows.div_ceil(batch),
            Source::Chunks { batches, .. } => batches.len(),
            Source::Marked { table, .. } => table.marks().len().div_ceil(batch),
            Source::Parts(p) => p.count() * MORSEL_BATCHES,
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
        !prune.iter().all(|(c, op, v)| c.may_match(*op, v, start, len))
    }

    /// If reading takes time: which columns decide about the rows, so that others need not be read for all rows, and
    /// how many operators at the beginning do that.
    fn early(&self) -> Option<(Vec<bool>, usize)> {
        let Source::Table { cols, .. } = &self.source else { return None };
        let filters = self.ops.iter().take_while(|o| matches!(o, Op::Filter(_) | Op::Sift(..))).count();
        if filters == 0 && self.top.is_none() || cols.iter().flatten().all(|c| !c.streamed) {
            return None;
        }
        let mut used = vec![false; cols.len()];
        self.ops[..filters].iter().for_each(|o| match o {
            Op::Filter(e) => mark(e, &mut used),
            Op::Sift(_, c) => used[*c] = true,
            _ => {}
        });
        self.top.iter().for_each(|t| used[t.column] = true);
        Some((used, filters))
    }

    /// Read batch `i`, or `None` if no row can qualify. The operators that `early` counts are done then.
    fn read(&self, i: usize, o: VectorOptions, window: &mut Window, early: Option<&(Vec<bool>, usize)>) -> Result<Option<Batch<'a>>> {
        let batch = o.batch;
        if self.pruned(i, batch) {
            return Ok(None);
        }
        let unused = || Vector { data: Data::Unused, valid: None };
        let (len, cols) = match &self.source {
            Source::Parts(_) => unreachable!("they are run as a whole"),
            Source::Marked { table, matched, nulls } => return Ok(table.marked(i * batch, batch, *matched, nulls)),
            Source::Table { cols, rows, .. } => {
                let (start, len) = (i * batch, batch.min(rows - i * batch));
                window.go_to(cols, *rows, start, len)?;
                let mut read = |(at, c): (usize, &Option<Input<'a>>)| match c {
                    None => Ok(unused()),
                    Some(c) if c.streamed => window.read(at, c.column, start, len),
                    Some(c) => Ok(read_column(c.column, start, len)),
                };
                let Some((early, filters)) = early else {
                    let cols = cols.iter().enumerate().map(read).collect::<Result<_>>()?;
                    return Ok(Some(Batch { len, cols, sel: ones(len).into() }));
                };
                let first = cols.iter().enumerate().map(|(at, c)| if early[at] { read((at, c)) } else { Ok(unused()) });
                let mut b = Batch { len, cols: first.collect::<Result<_>>()?, sel: ones(len).into() };
                for op in &self.ops[..*filters] {
                    let any = match op {
                        Op::Filter(p) => b.keep(p, o.simd)?,
                        Op::Sift(set, column) => set.thin(&mut b, *column, o.simd),
                        _ => unreachable!("counted as filters"),
                    };
                    if !any {
                        return Ok(None);
                    }
                }
                let mut late = early.iter().map(|e| !e).collect::<Vec<_>>();
                if let Some(t) = &self.top {
                    if !t.keep(&mut b, o.simd) {
                        return Ok(None);
                    }
                    // Of the rows that are left, many may only be as good as the last one by the first key.
                    if t.can_keep_exactly() {
                        for (at, _) in &t.then {
                            if std::mem::take(&mut late[*at]) {
                                b.cols[*at] = read((*at, &cols[*at]))?;
                            }
                        }
                        if !t.keep_exactly(&mut b) {
                            return Ok(None);
                        }
                    }
                }
                for (at, c) in cols.iter().enumerate().filter(|(at, _)| late[*at]) {
                    b.cols[at] = read((at, c))?;
                }
                return Ok(Some(b));
            }
            Source::Chunks { chunks, batches } => {
                let (c, start, len) = batches[i];
                (len, chunks[c].cols.iter().map(|v| v.slice(start, len)).collect())
            }
        };
        Ok(Some(Batch { len, cols, sel: ones(len).into() }))
    }

    /// Pull morsels from the shared cursor until the source is exhausted.
    fn work(&self, cursor: &AtomicUsize, o: VectorOptions, cancel: &Cancel, sink: Sink<'_, 'a>) -> Result<()> {
        let total = self.batches(o.batch);
        let mut window = Window::default();
        let early = self.early();
        let done = early.as_ref().map_or(0, |e| e.1);
        loop {
            let mut begin = cursor.fetch_add(MORSEL_BATCHES, Ordering::Relaxed);
            if begin >= total {
                return Ok(());
            }
            cancel.check()?;
            if let Some(t) = &self.top {
                match t.morsel(begin / MORSEL_BATCHES) {
                    Some(m) => begin = m * MORSEL_BATCHES,
                    None => continue,
                }
            }
            if let Source::Parts(p) = &self.source {
                p.run(begin / MORSEL_BATCHES, o, &mut |b| {
                    cancel.check()?;
                    self.apply(0, b, o, cancel, sink)
                })?;
                continue;
            }
            for i in begin..(begin + MORSEL_BATCHES).min(total) {
                if let Some(b) = self.read(i, o, &mut window, early.as_ref())? {
                    if done > 0 {
                        self.apply_to_few(done, b, o, cancel, sink)?;
                    } else {
                        self.apply(done, b, o, cancel, sink)?;
                    }
                }
            }
        }
    }

    /// `apply` after rows were dropped.
    fn apply_to_few(&self, at: usize, mut b: Batch<'a>, o: VectorOptions, cancel: &Cancel, sink: Sink<'_, 'a>) -> Result<()> {
        b.compact();
        self.apply(at, b, o, cancel, sink)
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
            Op::Filter(p) => if b.sieve(p, o.simd)? { self.apply_to_few(at + 1, b, o, cancel, sink) } else { Ok(()) },
            Op::Project(exprs) => {
                let one = |e: &Option<&'a Expr>| match e {
                    None => Ok(Vector { data: Data::Unused, valid: None }),
                    // Moved as it is, narrow or not.
                    Some(Expr::Column(c)) => Ok(b.cols[*c].clone()),
                    Some(e) => ev.eval(e),
                };
                b.cols = exprs.iter().map(one).collect::<Result<_>>()?;
                self.apply(at + 1, b, o, cancel, sink)
            }
            // One batch can match any number of rows, so check per batch of output.
            Op::Among(set, column, found) => if set.keep(&mut b, *column, *found, o.simd) { self.apply_to_few(at + 1, b, o, cancel, sink) } else { Ok(()) },
            Op::Sift(set, column) => if set.thin(&mut b, *column, o.simd) { self.apply_to_few(at + 1, b, o, cancel, sink) } else { Ok(()) },
            Op::Probe(t) => {
                t.settle_keys(&mut b, o.simd);
                t.probe(&b, o, &mut |b| {
                    cancel.check()?;
                    self.apply(at + 1, b, o, cancel, sink)
                })
            }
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
            Flat { offsets: offsets.to_vec(), bytes: bytes.to_string() }.into()
        }
        _ => unreachable!("new columns are plain"),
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
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => {
            mark(a, used);
            mark(b, used);
        }
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => mark(a, used),
        Expr::If(c, a, b) => [c, a, b].into_iter().for_each(|e| mark(e, used)),
        Expr::Long(_, args) | Expr::Call(_, args) => args.iter().for_each(|e| mark(e, used)),
    }
}

/// Longest plain text column whose values are listed to number them.
const MAX_LISTED: usize = 1 << 14;

/// Everything that a text column can hold, besides NULL.
#[derive(Default)]
struct Texts<'a> {
    dictionaries: Vec<&'a Dictionary>,
    literals: Vec<&'a str>,
}

impl<'a> Texts<'a> {
    fn dictionary(&mut self, dictionary: &'a Dictionary) {
        if !self.dictionaries.iter().any(|d| std::ptr::eq(*d, dictionary)) {
            self.dictionaries.push(dictionary);
        }
    }

    /// All texts of a column in memory.
    fn add(&mut self, c: &'a Column) -> bool {
        match c.data() {
            ColumnData::Dictionary { dictionary, .. } => self.dictionary(dictionary),
            // Small tables are often not worth a dictionary.
            ColumnData::Utf8 { offsets, bytes } if offsets.len() <= MAX_LISTED => {
                self.literals.extend(offsets.windows(2).map(|w| &bytes[w[0]..w[1]]));
            }
            _ => return false,
        }
        true
    }
}

/// The bounds of no values at all.
const NOTHING: (i64, i64) = (i64::MAX, i64::MIN);

/// Any bounds do for no values.
fn known(span: (i64, i64)) -> (i64, i64) {
    if span == NOTHING { (0, 0) } else { span }
}

fn cover(a: (i64, i64), b: (i64, i64)) -> (i64, i64) {
    (a.0.min(b.0), a.1.max(b.1))
}

#[derive(Clone, Copy)]
struct Exec<'a> {
    plan: &'a ValidatedPlan,
    db: &'a Database,
    /// Columns to read in pieces.
    streamed: &'a Streamed,
    memory: &'a Memory,
    opts: VectorOptions,
    /// To be checked in every long loop, about once per morsel.
    cancel: &'a Cancel,
    /// Write to disk what does not fit into memory.
    spill: bool,
    /// Keep nothing in memory for later that could be written to disk.
    lean: bool,
    /// Use up the memory before giving up, since there is no other way.
    persist: bool,
}

/// First everything in memory, which is fastest. If that is not enough, again and with temporary files.
pub fn run(
    plan: &ValidatedPlan,
    db: &Database,
    streamed: &Streamed,
    memory: &Memory,
    opts: VectorOptions,
    cancel: &Cancel,
) -> Result<Vec<Vec<Value>>> {
    twice(Exec { plan, db, streamed, memory, opts, cancel, spill: opts.spill.is_some(), lean: false, persist: false }, rows)
}

/// The parts of each column of the result.
pub fn collect<'r>(
    plan: &ValidatedPlan,
    db: &Database,
    streamed: &Streamed,
    memory: &Memory,
    opts: VectorOptions,
    room: Room<'r>,
    cancel: &Cancel,
) -> Result<(Vec<Vec<Part>>, Spool<'r>)> {
    twice(Exec { plan, db, streamed, memory, opts, cancel, spill: opts.spill.is_some(), lean: false, persist: false }, |e| e.spool(room))
}

fn twice<T>(exec: Exec, run: impl Fn(&Exec) -> Result<T>) -> Result<T> {
    match run(&exec) {
        Err(Error::ResourceLimit(_)) if !exec.spill && exec.memory.has_refused() => {
            let given_up = exec.memory.has_given_up();
            let spilled = match run(&Exec { spill: true, ..exec }) {
                // One grouping may have left too little for the next one.
                Err(Error::ResourceLimit(_)) => run(&Exec { spill: true, lean: true, ..exec }),
                done => done,
            };
            match spilled {
                // Perhaps temporary files cannot be written. Then the estimate that led here must not be the reason to fail.
                Err(Error::Storage(e)) if given_up => run(&Exec { persist: true, ..exec }).map_err(|again| match again {
                    Error::ResourceLimit(_) => Error::Storage(e),
                    other => other,
                }),
                done => done,
            }
        }
        done => done,
    }
}

/// The rows of a plan.
fn rows(exec: &Exec) -> Result<Vec<Vec<Value>>> {
    let (plan, memory, cancel) = (exec.plan, exec.memory, exec.cancel);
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
    fn spool<'r>(&self, room: Room<'r>) -> Result<(Vec<Vec<Part>>, Spool<'r>)> {
        let (root, spool) = (self.plan.root(), Spool::new(room));
        let types: Vec<_> = self.types(root)?.into_iter().map(Some).collect();
        let new = || Spooling { spool: &spool, types: &types, now: self.collector(&types), done: vec![] };
        let mut workers = if let Node::Sort { .. } | Node::Limit { .. } = root {
            let mut one = new();
            for c in self.sorted_chunks(root)? {
                self.cancel.check()?;
                spill::each_batch(&c.cols, c.len, self.opts, &mut |b| one.consume(&b))?;
            }
            vec![one]
        } else {
            self.fold(&self.pipelines(root, &vec![true; types.len()])?, new)?
        };
        let mut out: Vec<Vec<Part>> = types.iter().map(|_| vec![]).collect();
        for w in &mut workers {
            w.flush()?;
            for parts in std::mem::take(&mut w.done) {
                out.iter_mut().zip(parts).for_each(|(o, p)| o.push(p));
            }
        }
        drop(workers);
        Ok((out, spool))
    }

    fn schema(&self, node: &Node) -> Result<Schema> {
        node_schema(node, self.plan, self.db)
    }

    fn types(&self, node: &Node) -> Result<Vec<DataType>> {
        Ok(self.schema(node)?.fields.iter().map(|f| f.ty).collect())
    }

    /// Lower a logical sub-plan, running whatever has to be materialised. The inputs of a
    /// union become pipelines of their own, which spares copying them.
    /// `used` flags the output columns that the consumer reads.
    fn pipelines(&self, node: &'a Node, used: &[bool]) -> Result<Vec<Pipeline<'a>>> {
        match node {
            Node::Scan { table, columns } => {
                let t = self.db.table(table).expect("dependencies were checked");
                let col = |(c, used): (&usize, &bool)| used.then(|| self.input(&t.columns()[*c]));
                let cols = columns.iter().zip(used).map(col).collect();
                let source = Source::Table { cols, rows: t.rows(), prune: vec![] };
                Ok(vec![Pipeline { source, ops: vec![], stage: 0, top: None }])
            }
            Node::Filter { predicate, input } => {
                let mut below = used.to_vec();
                mark(predicate, &mut below);
                let mut all = self.pipelines(input, &below)?;
                all.iter_mut().for_each(|p| p.filter(predicate));
                Ok(all)
            }
            Node::Project { exprs, input } => {
                let mut below = vec![false; self.types(input)?.len()];
                // Unread outputs are still evaluated if they may raise errors.
                let needed = |((_, e), used): (&'a (String, Expr), &bool)| (*used || !infallible(e)).then_some(e);
                let exprs: Vec<_> = exprs.iter().zip(used).map(needed).collect();
                exprs.iter().flatten().for_each(|e| mark(e, &mut below));
                let mut all = self.pipelines(input, &below)?;
                all.iter_mut().for_each(|p| p.project(&exprs));
                Ok(all)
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
                let mut all = self.pipelines(left, &l)?;
                let build = self.pipelines(right, &r)?;
                // Few rows on the left sort out most of the right ones while those are read.
                let flips = !self.spill && *kind != JoinKind::Inner && self.flip_pays(&all, &build)?;
                if let (false, JoinKind::Semi | JoinKind::Anti, None, [(a, b)]) = (flips, kind, condition, &on[..])
                    && let Some(set) = self.keys_of(right, *b, &build, self.input_rows(&all))?
                {
                    let set = Arc::new(set);
                    all.iter_mut().for_each(|p| p.ops.push(Op::Among(set.clone(), *a, *kind == JoinKind::Semi)));
                    return Ok(all);
                }
                if self.spill && !on.is_empty() {
                    let sides = (keep(&lt, &l), keep(&rt, &r));
                    return self.rejoin((*kind, condition.as_ref()), on, (all, build), sides, (probe_types, build_types));
                }
                if flips {
                    let swapped: Vec<_> = on.iter().map(|(a, b)| (*b, *a)).collect();
                    let rows = self.input_rows(&build);
                    let mut table = self.build(&swapped, left, all, &l, rows, build_types, probe_types, true)?;
                    (table.kind, table.condition) = (*kind, condition.as_ref());
                    return self.probe_flipped(table, build);
                }
                let rows = self.input_rows(&all);
                let mut table = self.build(on, right, build, &r, rows, probe_types, build_types, false)?;
                (table.kind, table.condition) = (*kind, condition.as_ref());
                let table = Arc::new(table);
                all.iter_mut().for_each(|p| p.probe(table.clone()));
                Ok(all)
            }
            Node::Union { inputs } => {
                let all = inputs.iter().map(|n| self.pipelines(n, used)).collect::<Result<Vec<_>>>()?;
                Ok(all.into_iter().flatten().collect())
            }
            Node::Aggregate { keys, aggs, input } if self.spill && !keys.is_empty() => {
                let (shape, input) = self.shape(node, keys, aggs, input)?;
                self.regroup(shape, &input)
            }
            Node::Window { partition, order, funcs, input } if self.spill && !partition.is_empty() => {
                self.rewindow(partition, order, funcs, input)
            }
            Node::Aggregate { .. } | Node::Window { .. } | Node::Sort { .. } | Node::Limit { .. } => {
                Ok(vec![Pipeline::chunks(self.gather(node, used)?, self.opts.batch)])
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
            Node::Aggregate { keys, aggs, input } if !self.spill || keys.is_empty() => self.aggregate(node, keys, aggs, input),
            Node::Window { partition, order, funcs, input } if !self.spill || partition.is_empty() => self.window(partition, order, funcs, input),
            Node::Sort { .. } | Node::Limit { .. } => self.sorted_chunks(node),
            Node::Scan { .. } | Node::Filter { .. } | Node::Project { .. } | Node::Join { .. } | Node::Union { .. }
            | Node::Aggregate { .. } | Node::Window { .. } => {
                let types: Vec<_> = self.types(node)?.into_iter().zip(used).map(|(t, u)| u.then_some(t)).collect();
                let parts = self.fold(&self.pipelines(node, used)?, || self.collector(&types))?;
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
    fn fold<P: Partial<'a>>(&self, pipelines: &[Pipeline<'a>], new: impl Fn() -> P + Sync) -> Result<Vec<P>> {
        let mut states = vec![];
        let last = pipelines.iter().map(|p| p.stage).max().unwrap_or(0);
        for stage in 0..=last {
            let now: Vec<_> = pipelines.iter().filter(|p| p.stage == stage).collect();
            // Workers of an earlier stage go on with what they have.
            let old = Mutex::new(states);
            let next = || old.lock().unwrap_or_else(PoisonError::into_inner).pop().unwrap_or_else(&new);
            let done = self.fold_stage(&now, next)?;
            states = old.into_inner().unwrap_or_else(PoisonError::into_inner);
            states.extend(done);
        }
        Ok(states)
    }

    fn fold_stage<P: Partial<'a>>(&self, pipelines: &[&Pipeline<'a>], new: impl Fn() -> P + Sync) -> Result<Vec<P>> {
        let batch = self.opts.batch;
        let cursors: Vec<_> = pipelines.iter().map(|_| AtomicUsize::new(0)).collect();
        let morsels = || pipelines.iter().map(|p| p.morsels(batch)).sum();
        let workers = if self.opts.threads > 1 { self.opts.threads.min(morsels()) } else { 1 };
        let left = |(p, c): (&&Pipeline, &AtomicUsize)| c.load(Ordering::Relaxed).saturating_add(MORSEL_BATCHES) < p.batches(batch);
        let more = || pipelines.iter().zip(&cursors).any(left);
        let work = || {
            let mut state = new();
            for (p, cursor) in pipelines.iter().zip(&cursors) {
                if let Err(e) = p.work(cursor, self.opts, self.cancel, &mut |b| state.consume(&b)) {
                    // Stop the other workers; the query has failed.
                    cursors.iter().for_each(|c| c.store(usize::MAX / 2, Ordering::Relaxed));
                    return Err(e);
                }
            }
            Ok(state)
        };
        spread(workers, &more, &work).into_iter().collect()
    }

    /// The rows that the pipelines read, rounded up to whole batches.
    fn input_rows(&self, pipelines: &[Pipeline<'a>]) -> usize {
        let rows = |p: &Pipeline| match &p.source {
            Source::Parts(p) => p.rows(),
            _ => p.batches(self.opts.batch) * self.opts.batch,
        };
        pipelines.iter().map(rows).sum()
    }

    /// Bounds of an integer output column, if they are easy to tell.
    fn int_bounds(&self, node: &Node, c: usize) -> Option<(i64, i64)> {
        self.span(node, c).map(known)
    }

    /// The same for an expression over the output of `input`.
    fn expr_bounds(&self, e: &Expr, input: &Node) -> Option<(i64, i64)> {
        self.expr_span(e, input).map(known)
    }

    /// Like `int_bounds`, but `NOTHING` if there are only NULLs.
    fn span(&self, node: &Node, c: usize) -> Option<(i64, i64)> {
        match node {
            Node::Scan { table, columns } => {
                let column = &self.db.table(table)?.columns()[columns[c]];
                if self.streamed.contains(column) {
                    return stream::span(column);
                }
                match (&column.stats().min, &column.stats().max) {
                    (Some(Value::Int64(a)), Some(Value::Int64(b))) => Some((*a, *b)),
                    (None, None) if column.data_type() == DataType::Int64 => Some(NOTHING),
                    _ => None,
                }
            }
            Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => self.span(input, c),
            Node::Project { exprs: from, input } | Node::Aggregate { keys: from, input, .. } => {
                self.expr_span(&from.get(c)?.1, input)
            }
            Node::Join { left, right, .. } => {
                let n = node_width(left);
                if c < n { self.span(left, c) } else { self.span(right, c - n) }
            }
            Node::Window { input, .. } => if c < node_width(input) { self.span(input, c) } else { None },
            Node::Union { inputs } => inputs.iter().try_fold(NOTHING, |all, n| Some(cover(all, self.span(n, c)?))),
        }
    }

    fn expr_span(&self, e: &Expr, input: &Node) -> Option<(i64, i64)> {
        match e {
            Expr::Column(c) => self.span(input, *c),
            Expr::Literal(_, Value::Int64(v)) => Some((*v, *v)),
            Expr::Literal(DataType::Int64, Value::Null) => Some(NOTHING),
            // Later days never have an earlier year. Far away from today that is not worth proving.
            Expr::DatePart(p, a) => match (p, self.expr_span(a, input)) {
                (_, Some(NOTHING)) => Some(NOTHING),
                (DatePart::Month, _) => Some((1, 12)),
                (DatePart::Day, _) => Some((1, 31)),
                (_, days) => days.filter(|(lo, hi)| *lo > -1 << 40 && *hi < 1 << 40).map(|(lo, hi)| (p.of(lo), p.of(hi))),
            },
            Expr::If(_, a, b) => Some(cover(self.expr_span(a, input)?, self.expr_span(b, input)?)),
            _ => None,
        }
    }

    /// Collect where the values of a text column come from. False if that is hard to tell.
    fn texts(&self, node: &'a Node, c: usize, out: &mut Texts<'a>) -> bool {
        match node {
            Node::Scan { table, columns } => self.db.table(table).is_some_and(|t| {
                let column = &t.columns()[columns[c]];
                if !self.streamed.contains(column) {
                    return out.add(column);
                }
                let Ok(Some(d)) = column.stored_dictionary() else { return false };
                out.dictionary(d);
                column.stored_added().is_none_or(|a| out.add(a))
            }),
            Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => self.texts(input, c, out),
            Node::Project { exprs: from, input } | Node::Aggregate { keys: from, input, .. } => {
                from.get(c).is_some_and(|(_, e)| self.expr_texts(e, input, out))
            }
            Node::Window { input, .. } => c < node_width(input) && self.texts(input, c, out),
            Node::Join { left, right, .. } => {
                let n = node_width(left);
                if c < n { self.texts(left, c, out) } else { self.texts(right, c - n, out) }
            }
            Node::Union { inputs } => inputs.iter().all(|n| self.texts(n, c, out)),
        }
    }

    fn expr_texts(&self, e: &'a Expr, input: &'a Node, out: &mut Texts<'a>) -> bool {
        match e {
            Expr::Column(c) => self.texts(input, *c, out),
            Expr::Literal(_, Value::Utf8(s)) => {
                out.literals.push(s);
                true
            }
            Expr::Literal(_, Value::Null) => true,
            Expr::If(_, a, b) => self.expr_texts(a, input, out) && self.expr_texts(b, input, out),
            _ => false,
        }
    }

}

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

/// Passes on what it gathers as soon as that is a chunk of useful size.
struct Spooling<'a, 's, 'r> {
    spool: &'s Spool<'r>,
    types: &'s [Option<DataType>],
    now: Collect<'a>,
    done: Vec<Vec<Part>>,
}

impl Spooling<'_, '_, '_> {
    fn flush(&mut self) -> Result<()> {
        let len = std::mem::take(&mut self.now.len);
        if len == 0 {
            return Ok(());
        }
        let new = self.types.iter().map(|t| Gathered::new(*t)).collect();
        let parts = std::mem::replace(&mut self.now.cols, new).into_iter().zip(self.types).map(|(g, t)| self.spool.put(g.chunk(*t)?));
        self.done.push(parts.collect::<Result<_>>()?);
        self.now.held.set(0)
    }
}

impl<'a> Partial<'a> for Spooling<'a, '_, '_> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        self.now.consume(b)?;
        if self.now.len >= ZONE_ROWS { self.flush() } else { Ok(()) }
    }
}

struct Totals<'a> {
    aggs: &'a [Aggregate],
    states: Vec<Total>,
    simd: SimdLevel,
    scratch: Vec<f64>,
    cancel: &'a Cancel,
    /// Of `values`.
    held: Held<'a>,
}

struct Total {
    rows: u64,
    int: i128,
    bins: Option<BinnedSum>,
    exact: ExactSum,
    best: Value,
    squares: (Moments, Option<Box<WideMoments>>),
    /// Of one group.
    longs: LongSums,
    values: Option<Values>,
    /// Of its argument.
    ty: DataType,
    /// Of one group, for an aggregate with two arguments.
    by: Option<GroupState>,
}

impl<'a> Totals<'a> {
    fn new(shape: &Shape<'a>, simd: SimdLevel, cancel: &'a Cancel, memory: &'a Memory) -> Self {
        let state = |(a, args): (&'a Aggregate, &[Option<DataType>])| Total {
            rows: 0,
            int: 0,
            bins: (args[0] == Some(DataType::Float64) && a.func == AggFunc::Sum).then(BinnedSum::default),
            exact: ExactSum::new(),
            best: Value::Null,
            squares: Default::default(),
            longs: LongSums::one(),
            values: if let AggFunc::Quantile(share) = a.func { Some(Values::new(share, args[0] == Some(DataType::Float64), false)) } else { None },
            ty: args[0].unwrap_or(DataType::Int64),
            by: a.by.is_some().then(|| {
                let mut one = GroupState::new(a, args, simd);
                one.push();
                one
            }),
        };
        let states = shape.states().map(state).collect();
        Totals { aggs: shape.aggs, states, simd, scratch: vec![], cancel, held: memory.nothing() }
    }

    fn finish(mut self) -> Result<Vec<Value>> {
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
                AggFunc::Squares => {
                    let all = s.squares.1.as_mut().map(|all| {
                        all.merge_narrow(&s.squares.0);
                        all.finish()
                    });
                    all.unwrap_or_else(|| s.squares.0.finish()).map_or(Value::Null, Value::Float64)
                }
                AggFunc::LongSum => s.longs.finish(self.cancel)?.value(0),
                AggFunc::ArgMin | AggFunc::ArgMax => s.by.expect("made for it").finish(s.ty, &mut self.held, self.cancel)?.value(0),
                AggFunc::Quantile(_) => s.values.expect("made for it").finish(&mut self.held, self.cancel)?.value(0),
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
            if let Expr::Column(c) = e
                && let v = &b.cols[*c]
                && v.is_narrow()
                && matches!((a.func, &v.data), (AggFunc::Count | AggFunc::Min | AggFunc::Max, _) | (AggFunc::Sum, Data::NarrowI64(..)))
            {
                let live = active(&b.sel, &v.valid);
                let n = k::count(&live) as usize;
                s.rows += n as u64;
                match (a.func, &v.data) {
                    (AggFunc::Count, _) => {}
                    (AggFunc::Sum, Data::NarrowI64(d, start)) => s.int += narrow::sum(d, *start, &live, n, b.len, simd),
                    (f, _) => narrow::extreme(v, &live, n, b.len, f, simd).into_iter().for_each(|x| merge_best(&mut s.best, f, x)),
                }
                continue;
            }
            let v = Eval { batch: b, sel: &b.sel, simd }.eval(e)?;
            if let (Some(s), Some(by)) = (&mut s.by, &a.by) {
                let by = Eval { batch: b, sel: &b.sel, simd }.eval(by)?;
                let live = active(&b.sel, &v.valid);
                let live = active(&live, &by.valid).into_owned();
                s.update(&[Some(v), Some(by)], &live, &vec![0; b.len])?;
                continue;
            }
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
                (AggFunc::Squares, d) => {
                    let (small, large) = &mut s.squares;
                    let mut add = |x: f64| {
                        if !small.add(x) {
                            large.get_or_insert_default().add(x);
                        }
                    };
                    match d {
                        Data::I64(d) => k::for_each_set(&live, |i| small.add_int(d[i])),
                        Data::ConstI64(c) => (0..n).for_each(|_| small.add_int(*c)),
                        Data::F64(d) => k::for_each_set(&live, |i| add(d[i])),
                        Data::ConstF64(c) => (0..n).for_each(|_| add(*c)),
                        _ => unreachable!("validated aggregate"),
                    }
                }
                (AggFunc::LongSum, d) => s.longs.update(d, &live, |_| 0)?,
                (AggFunc::Quantile(_), d) => {
                    let values = s.values.as_mut().expect("made for it");
                    values.reserve(n as usize, &mut self.held)?;
                    values.update(d, &live, &[]);
                }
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
            s.longs.merge(0, &o.longs, 0);
            if let (Some(s), Some(o)) = (&mut s.by, &o.by) {
                s.merge(0, o, 0);
            }
            if !s.squares.0.merge(&o.squares.0) {
                s.squares.1.get_or_insert_default().merge_narrow(&o.squares.0);
            }
            if let Some(o) = o.squares.1 {
                s.squares.1.get_or_insert_default().merge(&o);
            }
            if let (Some(s), Some(o)) = (&mut s.values, o.values) {
                s.join(o);
            }
        }
        self.held.join(other.held);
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

/// The way back; every NaN has become the same one. Applying the change twice undoes it.
fn from_order_key(key: i64) -> f64 {
    if key == i64::MAX { f64::NAN } else { f64::from_bits((key ^ ((key >> 63) as u64 >> 1) as i64) as u64) }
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
        (Value::Utf8(b), Data::Str(_) | Data::Texts(..) | Data::Flat(..) | Data::Dict(..)) => Some(v.data.text(i).cmp(b.as_str())),
        (b, _) => Some(v.value(i).semantic_cmp(b)),
    };
    let better = order.is_none_or(|o| if func == AggFunc::Min { o.is_lt() } else { o.is_gt() });
    if better {
        *best = v.value(i);
    }
}
