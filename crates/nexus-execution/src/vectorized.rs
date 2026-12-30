//! Vectorized, morsel-parallel execution. A logical plan is lowered to physical
//! pipelines that push batches of up to `BATCH` rows into an aggregate or result.
//!
//! A batch carries a selection bitmap instead of being compacted, so filters copy
//! nothing. Expressions run over whole batches. Data-dependent errors count only
//! on rows that are selected and non-null, which matches row-at-a-time semantics.

use crate::{Limits, kernels as k, sort_rows};
use nexus_nqir::{
    AggFunc, Aggregate, ArithOp, CmpOp, Expr, Node, ValidatedPlan, expr_field, node_schema,
};
use nexus_storage::{Column, ColumnData, Database, get_bit};
use nexus_types::{
    BinnedSum, DataType, Error, ExactSum, Result, Schema, Value, canonical_f64, cmp_f64,
};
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
    ConstI64(i64),
    ConstF64(f64),
    ConstStr(&'a str),
}

impl Data<'_> {
    fn text(&self, i: usize) -> &str {
        match self {
            Data::Str(s) => &s[i],
            Data::ConstStr(s) => s,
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
    };
    Vector { data, valid: c.validity().map(|v| v[words].into()) }
}

impl Vector<'_> {
    fn value(&self, i: usize) -> Value {
        if self.valid.as_ref().is_some_and(|v| !get_bit(v, i)) {
            return Value::Null;
        }
        match &self.data {
            Data::I64(d) => Value::Int64(d[i]),
            Data::F64(d) => Value::Float64(d[i]),
            Data::Bool(b) => Value::Bool(get_bit(b, i)),
            Data::Str(s) => Value::Utf8(s[i].to_string()),
            Data::ConstI64(c) => Value::Int64(*c),
            Data::ConstF64(c) => Value::Float64(*c),
            Data::ConstStr(s) => Value::Utf8(s.to_string()),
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

struct Eval<'b, 'a> {
    batch: &'b Batch<'a>,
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
        })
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
        let live = active(&self.batch.sel, &valid);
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

/// Seeded multiply-fold hash for integer keys. Much cheaper than SipHash; the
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
        bytes.iter().for_each(|b| self.write_u64(u64::from(*b)));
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
    valid: Vec<bool>,
    nulls: bool,
}

impl<'a> Gathered<'a> {
    fn new(ty: DataType) -> Self {
        let data = match ty {
            DataType::Int64 => Data::I64(vec![].into()),
            DataType::Float64 => Data::F64(vec![].into()),
            DataType::Utf8 => Data::Str(vec![]),
            // Unpacked while gathering, because bits cannot be appended cheaply.
            DataType::Bool => Data::I64(vec![].into()),
        };
        Gathered { data, valid: vec![], nulls: false }
    }

    fn append(&mut self, v: &Vector<'a>, rows: &[u32]) {
        let at = rows.iter().map(|r| *r as usize);
        match (&mut self.data, &v.data) {
            (Data::I64(o), Data::I64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::I64(o), Data::ConstI64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::I64(o), Data::Bool(b)) => o.to_mut().extend(at.map(|i| i64::from(get_bit(b, i)))),
            (Data::F64(o), Data::F64(d)) => o.to_mut().extend(at.map(|i| d[i])),
            (Data::F64(o), Data::ConstF64(c)) => o.to_mut().extend(at.map(|_| *c)),
            (Data::Str(o), Data::Str(d)) => o.extend(at.map(|i| d[i].clone())),
            (Data::Str(o), Data::ConstStr(c)) => o.extend(at.map(|_| Cow::Borrowed(*c))),
            _ => unreachable!("validated column types"),
        }
        match &v.valid {
            None => self.valid.resize(self.valid.len() + rows.len(), true),
            Some(bits) => {
                self.valid.extend(rows.iter().map(|r| get_bit(bits, *r as usize)));
                self.nulls = true;
            }
        }
    }

    fn finish(self, ty: DataType) -> Vector<'a> {
        let n = self.valid.len();
        let data = match (ty, self.data) {
            (DataType::Bool, Data::I64(d)) => Data::Bool(k::pack(n, |i| d[i] != 0).into()),
            (_, d) => d,
        };
        let valid = self.nulls.then(|| k::pack(n, |i| self.valid[i]).into());
        Vector { data, valid }
    }
}

fn gather<'a>(v: &Vector<'a>, ty: DataType, rows: &[u32]) -> Vector<'a> {
    let mut g = Gathered::new(ty);
    g.append(v, rows);
    g.finish(ty)
}

enum JoinIndex {
    Int(HashMap<i64, u32, IntHash>),
    Bytes(HashMap<Vec<u8>, u32>),
}

/// Build side of a hash join: columns plus key -> first row, chained by `next`.
struct JoinTable<'a> {
    probe_keys: Vec<usize>,
    probe_types: Vec<DataType>,
    build_types: Vec<DataType>,
    cols: Vec<Vector<'a>>,
    index: JoinIndex,
    next: Vec<u32>,
}

const END: u32 = u32::MAX;

/// Encode a join key, or return false if any part is NULL.
fn join_key(cols: &[Vector], keys: &[usize], i: usize, buf: &mut Vec<u8>) -> bool {
    buf.clear();
    keys.iter().all(|c| {
        let v = cols[*c].value(i);
        encode_key(&v, buf);
        !v.is_null()
    })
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

impl<'a> JoinTable<'a> {
    fn first(&self, cols: &[Vector], i: usize, buf: &mut Vec<u8>) -> u32 {
        let hit = match &self.index {
            JoinIndex::Int(m) => int_at(&cols[self.probe_keys[0]], i).and_then(|k| m.get(&k)),
            JoinIndex::Bytes(m) => {
                join_key(cols, &self.probe_keys, i, buf).then(|| m.get(buf)).flatten()
            }
        };
        hit.copied().unwrap_or(END)
    }

    /// Join one probe batch, emitting output batches of bounded size.
    fn probe(&self, b: &Batch<'a>, max: usize, emit: Sink<'_, 'a>) -> Result<()> {
        let (mut left, mut right, mut buf) = (Vec::new(), Vec::new(), Vec::new());
        let mut flush = |left: &mut Vec<u32>, right: &mut Vec<u32>| -> Result<()> {
            if left.is_empty() {
                return Ok(());
            }
            let l = b.cols.iter().zip(&self.probe_types).map(|(c, t)| gather(c, *t, left));
            let r = self.cols.iter().zip(&self.build_types).map(|(c, t)| gather(c, *t, right));
            let cols = l.chain(r).collect();
            let len = left.len();
            left.clear();
            right.clear();
            emit(Batch { len, cols, sel: ones(len).into() })
        };
        for w in 0..b.sel.len() {
            let mut m = b.sel[w];
            while m != 0 {
                let i = w * 64 + m.trailing_zeros() as usize;
                m &= m - 1;
                let mut row = self.first(&b.cols, i, &mut buf);
                while row != END {
                    left.push(i as u32);
                    right.push(row);
                    if left.len() == max {
                        flush(&mut left, &mut right)?;
                    }
                    row = self.next[row as usize];
                }
            }
        }
        flush(&mut left, &mut right)
    }
}

type Sink<'s, 'a> = &'s mut dyn FnMut(Batch<'a>) -> Result<()>;

/// Physical plan: a source and a chain of streaming operators. Everything that
/// must be materialised first (join builds, nested aggregates) already is, so a
/// pipeline is immutable and any number of workers can run it.
struct Pipeline<'a> {
    source: Source<'a>,
    ops: Vec<Op<'a>>,
}

enum Source<'a> {
    Table { cols: Vec<&'a Column>, rows: usize },
    Rows { rows: Vec<Vec<Value>>, schema: Schema },
}

enum Op<'a> {
    Filter(&'a Expr),
    Project(&'a [(String, Expr)]),
    Probe(JoinTable<'a>),
}

impl<'a> Pipeline<'a> {
    fn rows(&self) -> usize {
        match &self.source {
            Source::Table { rows, .. } => *rows,
            Source::Rows { rows, .. } => rows.len(),
        }
    }

    /// Pull morsels from the shared cursor until the source is exhausted.
    fn work(&self, cursor: &AtomicUsize, opts: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let (total, morsel) = (self.rows(), opts.batch * MORSEL_BATCHES);
        loop {
            let begin = cursor.fetch_add(morsel, Ordering::Relaxed);
            if begin >= total {
                return Ok(());
            }
            let end = (begin + morsel).min(total);
            for start in (begin..end).step_by(opts.batch) {
                let len = opts.batch.min(end - start);
                let cols = match &self.source {
                    Source::Table { cols, .. } => {
                        cols.iter().map(|c| read_column(c, start, len)).collect()
                    }
                    Source::Rows { rows, schema } => rebatch(&rows[start..start + len], schema)?,
                };
                self.apply(0, Batch { len, cols, sel: ones(len).into() }, opts, sink)?;
            }
        }
    }

    fn apply(&self, at: usize, mut b: Batch<'a>, o: VectorOptions, sink: Sink<'_, 'a>) -> Result<()> {
        let Some(op) = self.ops.get(at) else { return sink(b) };
        let ev = Eval { batch: &b, simd: o.simd };
        match op {
            Op::Filter(p) => {
                let p = ev.eval(p)?;
                let Data::Bool(bits) = &p.data else { unreachable!("validated predicate") };
                let keep = zip(&active(&b.sel, &p.valid), bits, |x, y| x & y);
                if keep.iter().all(|w| *w == 0) {
                    return Ok(());
                }
                b.sel = keep.into();
                self.apply(at + 1, b, o, sink)
            }
            Op::Project(exprs) => {
                b.cols = exprs.iter().map(|(_, e)| ev.eval(e)).collect::<Result<_>>()?;
                self.apply(at + 1, b, o, sink)
            }
            Op::Probe(t) => t.probe(&b, o.batch, &mut |b| self.apply(at + 1, b, o, sink)),
        }
    }
}

/// Turn materialised rows back into owned columns.
fn rebatch<'a>(rows: &[Vec<Value>], schema: &Schema) -> Result<Vec<Vector<'a>>> {
    let column = |(c, f): (usize, &nexus_types::Field)| {
        let col = Column::from_values(f.ty, rows.iter().map(|r| r[c].clone()))?;
        let valid = col.validity().map(|v| Cow::Owned(v.to_vec()));
        let data = match col.data() {
            ColumnData::Int64(d) => Data::I64(d.clone().into()),
            ColumnData::Float64(d) => Data::F64(d.clone().into()),
            ColumnData::Bool(b) => Data::Bool(b.clone().into()),
            ColumnData::Utf8 { offsets, bytes } => {
                let text = |w: &[usize]| Cow::Owned(bytes[w[0]..w[1]].to_string());
                Data::Str(offsets.windows(2).map(text).collect())
            }
        };
        Ok(Vector { data, valid })
    };
    schema.fields.iter().enumerate().map(column).collect()
}

struct Exec<'a> {
    plan: &'a ValidatedPlan,
    db: &'a Database,
    limits: Limits,
    opts: VectorOptions,
}

pub fn run(
    plan: &ValidatedPlan,
    db: &Database,
    limits: Limits,
    opts: VectorOptions,
) -> Result<Vec<Vec<Value>>> {
    Exec { plan, db, limits, opts }.rows(plan.root())
}

/// Partial aggregation state of one worker.
trait Partial<'a>: Send {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()>;
    fn merge(&mut self, other: Self) -> Result<()>;
}

impl<'a> Exec<'a> {
    fn types(&self, node: &Node) -> Result<Vec<DataType>> {
        let s = node_schema(node, self.plan, self.db)?;
        Ok(s.fields.iter().map(|f| f.ty).collect())
    }

    /// Lower a logical sub-plan, running whatever has to be materialised.
    fn pipeline(&self, node: &'a Node) -> Result<Pipeline<'a>> {
        let (input, op) = match node {
            Node::Scan { table, columns } => {
                let t = self.db.table(table).expect("dependencies were checked");
                let cols = columns.iter().map(|c| &t.columns()[*c]).collect();
                return Ok(Pipeline { source: Source::Table { cols, rows: t.rows() }, ops: vec![] });
            }
            Node::Filter { predicate, input } => (input, Op::Filter(predicate)),
            Node::Project { exprs, input } => (input, Op::Project(exprs)),
            Node::Join { on, left, right } => {
                // Lower the probe side first so its errors are not skipped.
                let mut p = self.pipeline(left)?;
                p.ops.push(Op::Probe(self.build(on, left, right)?));
                return Ok(p);
            }
            _ => {
                let source = Source::Rows {
                    rows: self.rows(node)?,
                    schema: node_schema(node, self.plan, self.db)?,
                };
                return Ok(Pipeline { source, ops: vec![] });
            }
        };
        let mut p = self.pipeline(input)?;
        p.ops.push(op);
        Ok(p)
    }

    fn build(&self, on: &[(usize, usize)], left: &Node, right: &'a Node) -> Result<JoinTable<'a>> {
        let (probe_types, build_types) = (self.types(left)?, self.types(right)?);
        let mut cols: Vec<Gathered> = build_types.iter().map(|t| Gathered::new(*t)).collect();
        let (mut rows, mut count) = (Vec::new(), 0usize);
        self.pipeline(right)?.work(&AtomicUsize::new(0), self.opts, &mut |b| {
            rows.clear();
            k::for_each_set(&b.sel, |i| rows.push(i as u32));
            count += rows.len();
            self.limits.check(count)?;
            if count >= END as usize {
                return Err(Error::ResourceLimit("join build side exceeds 2^32 rows".into()));
            }
            cols.iter_mut().zip(&b.cols).for_each(|(g, c)| g.append(c, &rows));
            Ok(())
        })?;
        let cols: Vec<Vector> = cols.into_iter().zip(&build_types).map(|(g, t)| g.finish(*t)).collect();
        let build_keys: Vec<usize> = on.iter().map(|(_, r)| *r).collect();
        let mut next = vec![END; count];
        let index = if on.len() == 1 && build_types[build_keys[0]] == DataType::Int64 {
            let mut m = HashMap::with_capacity_and_hasher(count, IntHash::new());
            for i in 0..count {
                if let Some(key) = int_at(&cols[build_keys[0]], i) {
                    next[i] = m.insert(key, i as u32).unwrap_or(END);
                }
            }
            JoinIndex::Int(m)
        } else {
            let (mut m, mut buf) = (HashMap::new(), Vec::new());
            for i in 0..count {
                if join_key(&cols, &build_keys, i, &mut buf) {
                    next[i] = m.insert(buf.clone(), i as u32).unwrap_or(END);
                }
            }
            JoinIndex::Bytes(m)
        };
        let probe_keys = on.iter().map(|(l, _)| *l).collect();
        Ok(JoinTable { probe_keys, probe_types, build_types, cols, index, next })
    }

    /// Materialise a sub-plan. Pipeline breakers and the final result end here.
    fn rows(&self, node: &'a Node) -> Result<Vec<Vec<Value>>> {
        match node {
            Node::Aggregate { keys, aggs, input } => self.aggregate(keys, aggs, input),
            Node::Sort { keys, input } => {
                let mut rows = self.rows(input)?;
                sort_rows(&mut rows, keys);
                Ok(rows)
            }
            Node::Limit { count, input } => {
                let mut rows = self.rows(input)?;
                rows.truncate(usize::try_from(*count).unwrap_or(usize::MAX));
                Ok(rows)
            }
            _ => {
                let mut out = Vec::new();
                self.pipeline(node)?.work(&AtomicUsize::new(0), self.opts, &mut |b| {
                    self.limits.check(out.len() + k::count(&b.sel) as usize)?;
                    k::for_each_set(&b.sel, |i| {
                        out.push(b.cols.iter().map(|c| c.value(i)).collect());
                    });
                    Ok(())
                })?;
                Ok(out)
            }
        }
    }

    /// Run a pipeline into partial states on up to `threads` workers and merge.
    /// Every aggregate is order-independent (SUM(f64) is exact), so neither the
    /// thread count nor scheduling can change the result.
    fn fold<P: Partial<'a>>(&self, input: &'a Node, new: impl Fn() -> P + Sync) -> Result<P> {
        let p = self.pipeline(input)?;
        let morsels = p.rows().div_ceil(self.opts.batch * MORSEL_BATCHES);
        let workers = self.opts.threads.min(morsels).max(1);
        let cursor = AtomicUsize::new(0);
        let work = || {
            let mut state = new();
            let r = p.work(&cursor, self.opts, &mut |b| state.consume(&b));
            if r.is_err() {
                // Stop the other workers; the query has failed.
                cursor.store(usize::MAX / 2, Ordering::Relaxed);
            }
            r.map(|()| state)
        };
        if workers == 1 {
            return work();
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = (1..workers).map(|_| s.spawn(&work)).collect();
            let mut result = work();
            for h in handles {
                let other = h.join().unwrap_or_else(|p| std::panic::resume_unwind(p));
                result = match (result, other) {
                    (Ok(mut a), Ok(b)) => a.merge(b).map(|()| a),
                    (Err(e), _) | (_, Err(e)) => Err(e),
                };
            }
            result
        })
    }

    fn aggregate(
        &self,
        keys: &'a [(String, Expr)],
        aggs: &'a [Aggregate],
        input: &'a Node,
    ) -> Result<Vec<Vec<Value>>> {
        let schema = node_schema(input, self.plan, self.db)?;
        let float = |a: &Aggregate| match &a.arg {
            Some(e) => Ok(expr_field(e, &schema)?.0 == DataType::Float64),
            None => Ok(false),
        };
        let floats = aggs.iter().map(float).collect::<Result<Vec<bool>>>()?;
        let simd = self.opts.simd;
        if keys.is_empty() {
            return self.fold(input, || Totals::new(aggs, &floats, simd))?.finish();
        }
        let single_int = keys.len() == 1 && expr_field(&keys[0].1, &schema)?.0 == DataType::Int64;
        let new = || Groups::new(keys, aggs, &floats, single_int, self.limits, simd);
        self.fold(input, new)?.finish()
    }
}

/// Ungrouped aggregation has no group ids, so whole-batch kernels apply.
struct Totals<'a> {
    aggs: &'a [Aggregate],
    states: Vec<Total>,
    simd: SimdLevel,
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
        Totals { aggs, states: aggs.iter().zip(floats).map(state).collect(), simd }
    }

    fn finish(self) -> Result<Vec<Vec<Value>>> {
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
        Ok(vec![self.states.into_iter().zip(self.aggs).map(one).collect::<Result<_>>()?])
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
            let v = Eval { batch: b, simd }.eval(e)?;
            let live = active(&b.sel, &v.valid);
            let n = k::count(&live);
            s.rows += n;
            match (a.func, &v.data) {
                (AggFunc::Count, _) => {}
                (AggFunc::Sum, Data::I64(d)) => s.int += k::sum_i64(d, &live, simd),
                (AggFunc::Sum, Data::ConstI64(c)) => s.int += i128::from(*c) * i128::from(n),
                (AggFunc::Sum, Data::F64(d)) => {
                    k::sum_f64(d, &live, s.bins.as_mut().unwrap(), &mut s.exact);
                }
                (AggFunc::Sum, Data::ConstF64(c)) => (0..n).for_each(|_| s.exact.add(*c)),
                (AggFunc::Sum, _) => unreachable!("validated aggregate"),
                (f, _) => k::for_each_set(&live, |i| improve(&mut s.best, f, &v, i)),
            }
        }
        Ok(())
    }

    fn merge(&mut self, other: Self) -> Result<()> {
        for ((s, mut o), a) in self.states.iter_mut().zip(other.states).zip(self.aggs) {
            s.rows += o.rows;
            s.int += o.int;
            if let Some(b) = &mut o.bins {
                b.drain_into(&mut o.exact);
            }
            s.exact.merge(&o.exact);
            merge_best(&mut s.best, a.func, o.best);
        }
        Ok(())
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

/// Replace `best` if row `i` beats it, without boxing losing candidates.
fn improve(best: &mut Value, func: AggFunc, v: &Vector, i: usize) {
    let order = match (&*best, &v.data) {
        (Value::Null, _) => None,
        (Value::Int64(b), Data::I64(d)) => Some(d[i].cmp(b)),
        (Value::Float64(b), Data::F64(d)) => Some(cmp_f64(d[i], *b)),
        (Value::Utf8(b), Data::Str(s)) => Some(s[i].as_ref().cmp(b.as_str())),
        (b, _) => Some(v.value(i).semantic_cmp(b)),
    };
    let better = order.is_none_or(|o| if func == AggFunc::Min { o.is_lt() } else { o.is_gt() });
    if better {
        *best = v.value(i);
    }
}

/// Injective encoding of a key value; semantically equal floats encode equally.
fn encode_key(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.push(0),
        Value::Bool(b) => out.extend([1, u8::from(*b)]),
        Value::Int64(x) => {
            out.push(1);
            out.extend(x.to_le_bytes());
        }
        Value::Float64(x) => {
            out.push(1);
            out.extend(canonical_f64(*x).to_bits().to_le_bytes());
        }
        Value::Utf8(s) => {
            out.push(1);
            out.extend((s.len() as u64).to_le_bytes());
            out.extend(s.as_bytes());
        }
    }
}

/// Per-aggregate state, indexed by group id.
enum GroupState {
    Count(Vec<i64>),
    SumInt(Vec<(i128, bool)>),
    SumFloat(Vec<(ExactSum, bool)>),
    Best(AggFunc, Vec<Value>),
}

impl GroupState {
    fn push(&mut self) {
        match self {
            GroupState::Count(v) => v.push(0),
            GroupState::SumInt(v) => v.push((0, false)),
            GroupState::SumFloat(v) => v.push((ExactSum::new(), false)),
            GroupState::Best(_, v) => v.push(Value::Null),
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
                let mut add = |i: usize, x: f64| {
                    let e = &mut s[g(i)];
                    e.0.add(x);
                    e.1 = true;
                };
                match d {
                    Data::F64(d) => k::for_each_set(live, |i| add(i, d[i])),
                    Data::ConstF64(c) => k::for_each_set(live, |i| add(i, *c)),
                    _ => unreachable!("validated aggregate"),
                }
            }
            (GroupState::Best(f, b), _) => {
                let v = arg.expect("min/max have an argument");
                k::for_each_set(live, |i| improve(&mut b[g(i)], *f, v, i));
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
                a[id].0.merge(&b[g].0);
                a[id].1 |= b[g].1;
            }
            (GroupState::Best(f, a), GroupState::Best(_, b)) => {
                merge_best(&mut a[id], *f, b[g].clone());
            }
            _ => unreachable!("workers share one plan"),
        }
    }

    fn finish(&self, g: usize) -> Result<Value> {
        Ok(match self {
            GroupState::Count(c) => Value::Int64(c[g]),
            GroupState::SumInt(s) if s[g].1 => {
                Value::Int64(i64::try_from(s[g].0).map_err(|_| Error::Overflow)?)
            }
            GroupState::SumFloat(s) if s[g].1 => Value::Float64(s[g].0.finish()),
            GroupState::SumInt(_) | GroupState::SumFloat(_) => Value::Null,
            GroupState::Best(_, b) => canonical(b[g].clone()),
        })
    }
}

struct Groups<'a> {
    key_exprs: &'a [(String, Expr)],
    aggs: &'a [Aggregate],
    limits: Limits,
    simd: SimdLevel,
    single_int: bool,
    by_int: HashMap<Option<i64>, u32, IntHash>,
    by_bytes: HashMap<Vec<u8>, u32>,
    keys: Vec<Vec<Value>>,
    states: Vec<GroupState>,
    ids: Vec<u32>,
}

impl<'a> Groups<'a> {
    fn new(
        key_exprs: &'a [(String, Expr)],
        aggs: &'a [Aggregate],
        floats: &[bool],
        single_int: bool,
        limits: Limits,
        simd: SimdLevel,
    ) -> Self {
        let state = |(a, float): (&Aggregate, &bool)| match (a.func, float) {
            (AggFunc::Count, _) => GroupState::Count(vec![]),
            (AggFunc::Sum, true) => GroupState::SumFloat(vec![]),
            (AggFunc::Sum, false) => GroupState::SumInt(vec![]),
            (f, _) => GroupState::Best(f, vec![]),
        };
        Groups {
            key_exprs,
            aggs,
            limits,
            simd,
            single_int,
            by_int: HashMap::with_hasher(IntHash::new()),
            by_bytes: HashMap::new(),
            keys: vec![],
            states: aggs.iter().zip(floats).map(state).collect(),
            ids: vec![],
        }
    }

    /// Find or create the group of row `i` of the key columns.
    fn locate(&mut self, kv: &[Vector], i: usize, buf: &mut Vec<u8>) -> u32 {
        let fresh = self.keys.len() as u32;
        let id = if self.single_int {
            *self.by_int.entry(int_at(&kv[0], i)).or_insert(fresh)
        } else {
            buf.clear();
            kv.iter().for_each(|c| encode_key(&c.value(i), buf));
            match self.by_bytes.get(buf) {
                Some(id) => *id,
                None => {
                    self.by_bytes.insert(buf.clone(), fresh);
                    fresh
                }
            }
        };
        if id == fresh {
            self.keys.push(kv.iter().map(|c| canonical(c.value(i))).collect());
            self.states.iter_mut().for_each(GroupState::push);
        }
        id
    }

    fn finish(self) -> Result<Vec<Vec<Value>>> {
        let states = &self.states;
        let row = |(g, mut key): (usize, Vec<Value>)| {
            for s in states {
                key.push(s.finish(g)?);
            }
            Ok(key)
        };
        self.keys.into_iter().enumerate().map(row).collect()
    }
}

impl<'a> Partial<'a> for Groups<'a> {
    fn consume(&mut self, b: &Batch<'a>) -> Result<()> {
        let ev = Eval { batch: b, simd: self.simd };
        let kv = self.key_exprs.iter().map(|(_, e)| ev.eval(e)).collect::<Result<Vec<_>>>()?;
        let mut ids = std::mem::take(&mut self.ids);
        ids.clear();
        ids.resize(b.len, 0);
        let mut buf = Vec::new();
        k::for_each_set(&b.sel, |i| ids[i] = self.locate(&kv, i, &mut buf));
        self.limits.check(self.keys.len())?;
        for (state, a) in self.states.iter_mut().zip(self.aggs) {
            match &a.arg {
                None => state.update(None, &b.sel, &ids),
                Some(e) => {
                    let v = ev.eval(e)?;
                    state.update(Some(&v), &active(&b.sel, &v.valid), &ids);
                }
            }
        }
        self.ids = ids;
        Ok(())
    }

    fn merge(&mut self, other: Self) -> Result<()> {
        let mut buf = Vec::new();
        for (g, key) in other.keys.iter().enumerate() {
            let kv: Vec<Vector> = key.iter().map(constant).collect();
            let id = self.locate(&kv, 0, &mut buf) as usize;
            for (s, o) in self.states.iter_mut().zip(&other.states) {
                s.merge(id, o, g);
            }
        }
        self.limits.check(self.keys.len())
    }
}

/// A one-row constant vector. An untyped NULL reads as a NULL integer, which
/// encodes identically for every key type.
fn constant(v: &Value) -> Vector<'static> {
    let data = match v {
        Value::Null => Data::ConstI64(0),
        Value::Bool(b) => Data::Bool(vec![u64::from(*b)].into()),
        Value::Int64(x) => Data::ConstI64(*x),
        Value::Float64(x) => Data::ConstF64(*x),
        Value::Utf8(s) => Data::Str(vec![s.clone().into()]),
    };
    Vector { data, valid: v.is_null().then(|| vec![0].into()) }
}
