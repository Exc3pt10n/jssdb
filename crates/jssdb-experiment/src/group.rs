//! Two prototypes of grouping whose use depends on the layout.
//!
//! Both read `scan -> filters / projections -> aggregate`. *Packed* puts all keys into
//! one machine word. *Ordered* needs a table sorted by one of the keys and handles one
//! run of equal keys after the other. A plain text key goes into the word as a hash, and
//! equal words are then compared as strings. Only what the experiment needs is supported:
//! integers and text without NULLs, `count`, and sums that cannot overflow.

use crate::layout::{Narrow, Offsets, int_range};
use jssdb_execution::spread;
use jssdb_jqir::{AggFunc, Aggregate, ArithOp, CmpOp, Expr, Node};
use jssdb_storage::{Column, ColumnData, Table, ZONE_ROWS, Zones};
use jssdb_types::{DataType, Value};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// Why a kernel cannot run a plan.
pub type Refused = &'static str;
type Lowered<T> = std::result::Result<T, Refused>;

const BATCH: usize = 2048;
const EXACT_F64: i128 = 1 << 53;

enum Source<'a> {
    I64(&'a [i64]),
    Narrow(&'a Narrow),
    Codes(&'a [u32]),
}

/// An integer expression that cannot fail; its values lie within `min..=max`.
struct Int<'a> {
    op: IntOp<'a>,
    min: i64,
    max: i64,
}

enum IntOp<'a> {
    Read(Source<'a>),
    Literal(i64),
    Arith(ArithOp, Box<Int<'a>>, Box<Int<'a>>),
}

enum Test<'a> {
    Compare(CmpOp, Int<'a>, Int<'a>),
    /// Plain text against a literal.
    Text(CmpOp, Plain<'a>, String),
    And(Vec<Test<'a>>),
    Or(Vec<Test<'a>>),
    Not(Box<Test<'a>>),
    Always(bool),
}

/// A column of plain text.
#[derive(Clone, Copy)]
struct Plain<'a> {
    offsets: &'a [usize],
    bytes: &'a str,
}

impl<'a> Plain<'a> {
    #[inline]
    fn get(&self, r: usize) -> &'a [u8] {
        &self.bytes.as_bytes()[self.offsets[r]..self.offsets[r + 1]]
    }
}

/// The plain text key, if there is one.
struct TextKey<'a> {
    /// Its place among all keys.
    at: usize,
    column: usize,
    plain: Plain<'a>,
    /// Bits of its hash that fit into the word next to the other keys.
    bits: u32,
}

/// Skips zones in which `column op literal` cannot hold.
struct Prune<'a> {
    zones: &'a [Option<(i64, i64)>],
    op: CmpOp,
    literal: i64,
}

impl Prune<'_> {
    fn may_match(&self, zone: usize) -> bool {
        let Some((lo, hi)) = self.zones[zone] else { return false };
        match self.op {
            CmpOp::Eq => lo <= self.literal && self.literal <= hi,
            CmpOp::Ne => lo != self.literal || hi != self.literal,
            CmpOp::Lt => lo < self.literal,
            CmpOp::Le => lo <= self.literal,
            CmpOp::Gt => hi > self.literal,
            CmpOp::Ge => hi >= self.literal,
        }
    }
}

struct Key<'a> {
    value: Int<'a>,
    bits: u32,
    /// The scanned column, if the key is nothing else.
    column: Option<usize>,
}

/// A lowered grouping. Every sum fits an i64.
pub struct Grouping<'a> {
    rows: usize,
    tests: Vec<Test<'a>>,
    prunes: Vec<Prune<'a>>,
    keys: Vec<Key<'a>>,
    text: Option<TextKey<'a>>,
    /// Arguments of the sums. A count has none.
    args: Vec<Int<'a>>,
    outputs: Vec<Output>,
}

#[derive(Clone, Copy)]
enum Output {
    Count,
    /// Index into the sums, and whether the result is a float.
    Sum(usize, bool),
}

/// One column of groups, in the order keys, then aggregates. Text keys come as codes.
pub enum Values {
    Int(Vec<i64>),
    Float(Vec<f64>),
    /// Rows that hold the values of a column of plain text.
    Rows(usize, Vec<u32>),
}

struct Lower<'a> {
    table: &'a Table,
    narrow: &'a [Option<Narrow>],
}

impl<'a> Lower<'a> {
    fn column(&self, c: usize) -> Lowered<&'a Column> {
        let column = &self.table.columns()[c];
        if column.validity().is_some() { Err("NULLs") } else { Ok(column) }
    }

    fn read(&self, c: usize) -> Lowered<Int<'a>> {
        let column = self.column(c)?;
        let (source, (min, max)) = match column.data() {
            ColumnData::Int64(d) => {
                let source = self.narrow.get(c).and_then(Option::as_ref).map_or(Source::I64(d), Source::Narrow);
                (source, int_range(column).unwrap_or((0, 0)))
            }
            ColumnData::Dictionary { codes, dictionary } => (Source::Codes(codes), (0, dictionary.len() as i64 - 1)),
            ColumnData::Utf8 { .. } => return Err("plain text"),
            _ => return Err("a type other than integer or text"),
        };
        Ok(Int { op: IntOp::Read(source), min, max })
    }

    fn int(&self, e: &Expr) -> Lowered<Int<'a>> {
        match e {
            Expr::Column(c) => self.read(*c),
            Expr::Literal(_, Value::Int64(v)) => Ok(Int { op: IntOp::Literal(*v), min: *v, max: *v }),
            Expr::Arith(op, a, b) => {
                // Codes are not numbers; the validator already rules out arithmetic on text.
                let (a, b) = (self.int(a)?, self.int(b)?);
                let (al, ah, bl, bh) = (i128::from(a.min), i128::from(a.max), i128::from(b.min), i128::from(b.max));
                let ends = match op {
                    ArithOp::Add => [al + bl, ah + bh, al + bl, ah + bh],
                    ArithOp::Sub => [al - bh, ah - bl, al - bh, ah - bl],
                    ArithOp::Mul => [al * bl, al * bh, ah * bl, ah * bh],
                    ArithOp::Div if bl == bh && bl > 0 => [al / bl, ah / bl, al / bl, ah / bl],
                    ArithOp::Div => return Err("division by something other than a positive literal"),
                };
                let fit = |v: Option<&i128>| v.and_then(|v| i64::try_from(*v).ok()).ok_or("arithmetic that may overflow");
                let (min, max) = (fit(ends.iter().min())?, fit(ends.iter().max())?);
                Ok(Int { op: IntOp::Arith(*op, a.into(), b.into()), min, max })
            }
            _ => Err("an expression that is no integer arithmetic"),
        }
    }

    fn test(&self, e: &Expr) -> Lowered<Test<'a>> {
        Ok(match e {
            Expr::And(a, b) => Test::And(vec![self.test(a)?, self.test(b)?]),
            Expr::Or(a, b) => Test::Or(vec![self.test(a)?, self.test(b)?]),
            Expr::Not(a) => Test::Not(self.test(a)?.into()),
            Expr::Literal(_, Value::Bool(b)) => Test::Always(*b),
            Expr::Compare(op, a, b) => match (&**a, &**b) {
                (Expr::Column(c), Expr::Literal(_, Value::Utf8(s))) => self.text(*op, *c, s)?,
                (Expr::Literal(_, Value::Utf8(s)), Expr::Column(c)) => self.text(op.flip(), *c, s)?,
                (Expr::Column(a), Expr::Column(_)) if self.table.schema().fields[*a].ty == DataType::Utf8 => {
                    return Err("a comparison of two text columns");
                }
                _ => Test::Compare(*op, self.int(a)?, self.int(b)?),
            },
            _ => return Err("a predicate other than comparisons"),
        })
    }

    fn text(&self, op: CmpOp, c: usize, s: &str) -> Lowered<Test<'a>> {
        match self.column(c)?.data() {
            ColumnData::Dictionary { dictionary, .. } => {
                let (code, exact) = dictionary.lower_bound(s);
                let literal = |v: u32| Int { op: IntOp::Literal(v.into()), min: v.into(), max: v.into() };
                // Without the string itself, `code` is the first one behind it.
                Ok(match (op, exact) {
                    (_, true) => Test::Compare(op, self.read(c)?, literal(code)),
                    (CmpOp::Eq, _) => Test::Always(false),
                    (CmpOp::Ne, _) => Test::Always(true),
                    (CmpOp::Lt | CmpOp::Le, _) => Test::Compare(CmpOp::Lt, self.read(c)?, literal(code)),
                    (CmpOp::Gt | CmpOp::Ge, _) => Test::Compare(CmpOp::Ge, self.read(c)?, literal(code)),
                })
            }
            ColumnData::Utf8 { offsets, bytes } => Ok(Test::Text(op, Plain { offsets, bytes }, s.into())),
            _ => Err("text of an unknown kind"),
        }
    }
}

/// The expression with every column replaced by the expression that computes it.
fn inline(e: &Expr, inputs: &[Expr]) -> Lowered<Expr> {
    let f = |e: &Expr| inline(e, inputs).map(Box::new);
    Ok(match e {
        Expr::Column(c) => inputs[*c].clone(),
        Expr::Literal(..) => e.clone(),
        Expr::Arith(op, a, b) => Expr::Arith(*op, f(a)?, f(b)?),
        Expr::Compare(op, a, b) => Expr::Compare(*op, f(a)?, f(b)?),
        Expr::And(a, b) => Expr::And(f(a)?, f(b)?),
        Expr::Or(a, b) => Expr::Or(f(a)?, f(b)?),
        Expr::Not(a) => Expr::Not(f(a)?),
        Expr::IsNull(a) => Expr::IsNull(f(a)?),
        Expr::ToF64(a) => Expr::ToF64(f(a)?),
        _ => return Err("CASE or a text function"),
    })
}

/// Columns of the node in terms of the scanned table, and all predicates below it.
fn flatten(n: &Node, tests: &mut Vec<Expr>) -> Lowered<Vec<Expr>> {
    match n {
        Node::Scan { columns, .. } => Ok(columns.iter().map(|c| Expr::Column(*c)).collect()),
        Node::Filter { predicate, input } => {
            let inputs = flatten(input, tests)?;
            tests.push(inline(predicate, &inputs)?);
            Ok(inputs)
        }
        Node::Project { exprs, input } => {
            let inputs = flatten(input, tests)?;
            exprs.iter().map(|(_, e)| inline(e, &inputs)).collect()
        }
        _ => Err("an operator other than filters and projections below the aggregate"),
    }
}

fn conjuncts(e: Expr, out: &mut Vec<Expr>) {
    match e {
        Expr::And(a, b) => {
            conjuncts(*a, out);
            conjuncts(*b, out);
        }
        e => out.push(e),
    }
}

impl<'a> Grouping<'a> {
    /// Lower `keys` and `aggs` over `input`, a chain down to a scan of `table`. Anything
    /// that could fail is refused, so evaluating it on more rows would change nothing.
    pub fn new(
        keys: &[(String, Expr)],
        aggs: &[Aggregate],
        input: &Node,
        table: &'a Table,
        narrow: &'a [Option<Narrow>],
    ) -> Lowered<Grouping<'a>> {
        if keys.is_empty() {
            return Err("no keys");
        }
        let lower = Lower { table, narrow };
        let (mut predicates, mut split) = (vec![], vec![]);
        let inputs = flatten(input, &mut predicates)?;
        predicates.into_iter().for_each(|p| conjuncts(p, &mut split));
        let mut prunes = vec![];
        for p in &split {
            let Expr::Compare(op, a, b) = p else { continue };
            let (c, op, literal) = match (&**a, &**b) {
                (Expr::Column(c), Expr::Literal(_, Value::Int64(v))) => (*c, *op, *v),
                (Expr::Literal(_, Value::Int64(v)), Expr::Column(c)) => (*c, op.flip(), *v),
                _ => continue,
            };
            if let Zones::Int64(zones) = lower.column(c)?.zones() {
                prunes.push(Prune { zones, op, literal });
            }
        }
        // Projected expressions nobody reads must not be able to fail either.
        for e in &inputs {
            if !matches!(e, Expr::Column(_) | Expr::Literal(..)) {
                lower.int(e)?;
            }
        }
        let tests = split.iter().map(|p| lower.test(p)).collect::<Lowered<_>>()?;
        let mut text = None;
        let mut key = |(at, (_, e)): (usize, &(String, Expr))| {
            let e = inline(e, &inputs)?;
            if let Expr::Column(column) = e
                && let ColumnData::Utf8 { offsets, bytes } = lower.column(column)?.data()
            {
                if text.is_some() {
                    return Err("two keys of plain text");
                }
                text = Some(TextKey { at, column, plain: Plain { offsets, bytes }, bits: 0 });
                // Takes no part in the word by itself.
                return Ok(Key { value: Int { op: IntOp::Literal(0), min: 0, max: 0 }, bits: 0, column: None });
            }
            let value = lower.int(&e)?;
            let bits = 64 - (value.max.wrapping_sub(value.min) as u64).leading_zeros();
            Ok(Key { value, bits, column: if let Expr::Column(c) = e { Some(c) } else { None } })
        };
        let keys: Vec<Key> = keys.iter().enumerate().map(&mut key).collect::<Lowered<_>>()?;
        let numbers: u32 = keys.iter().map(|k| k.bits).sum();
        if let Some(t) = &mut text {
            // Fewer bits mean more comparisons of strings, never a wrong result.
            t.bits = 128u32.saturating_sub(numbers).min(64);
            if t.bits < 32 {
                return Err("too little room for a hash of the text");
            }
        }
        let (mut args, mut outputs) = (vec![], vec![]);
        for a in aggs {
            let (e, float) = match (a.func, &a.arg) {
                (AggFunc::Count, None) => {
                    outputs.push(Output::Count);
                    continue;
                }
                // Without NULLs every row counts, but the argument must not be able to fail.
                (AggFunc::Count, Some(e)) => {
                    let e = if let Expr::ToF64(e) = e { e } else { e };
                    lower.int(&inline(e, &inputs)?)?;
                    outputs.push(Output::Count);
                    continue;
                }
                (AggFunc::Sum, Some(Expr::ToF64(e))) => (&**e, true),
                (AggFunc::Sum, Some(e)) => (e, false),
                _ => return Err("an aggregate other than count(*) and sum"),
            };
            let v = lower.int(&inline(e, &inputs)?)?;
            let largest = i128::from(v.min).abs().max(i128::from(v.max).abs());
            if largest * table.rows() as i128 > i128::from(i64::MAX) || float && largest > EXACT_F64 {
                return Err("a sum that may overflow or round");
            }
            outputs.push(Output::Sum(args.len(), float));
            args.push(v);
        }
        Ok(Grouping { rows: table.rows(), tests, prunes, keys, text, args, outputs })
    }

    /// Bits of all keys together, without the key `skip`.
    fn bits(&self, skip: Option<usize>) -> u32 {
        self.keys.iter().enumerate().filter(|(i, _)| Some(*i) != skip).map(|(_, k)| k.bits).sum::<u32>()
            + self.text.as_ref().map_or(0, |t| t.bits)
    }

    /// Group by all keys packed into one word.
    pub fn packed(&self, threads: usize) -> Lowered<Vec<Values>> {
        match self.bits(None) {
            0..=16 => Ok(self.dense(threads)),
            17..=64 => Ok(self.hashed::<u64>(threads)),
            65..=128 => Ok(self.hashed::<u128>(threads)),
            _ => Err("keys of more than 128 bits"),
        }
    }

    /// Group a table that is sorted by column `sorted`, which must be one of the keys.
    pub fn ordered(&self, sorted: Option<usize>, threads: usize) -> Lowered<Vec<Values>> {
        let lead = sorted.and_then(|s| self.keys.iter().position(|k| k.column == Some(s)));
        let lead = lead.ok_or("not sorted by a key")?;
        match self.bits(Some(lead)) {
            0..=64 => Ok(self.runs::<u64>(lead, threads)),
            65..=128 => Ok(self.runs::<u128>(lead, threads)),
            _ => Err("keys of more than 128 bits"),
        }
    }

    fn zone_matches(&self, zone: usize) -> bool {
        self.prunes.iter().all(|p| p.may_match(zone))
    }

    /// Call `sink` with the rows in `from..to` that pass, batch by batch.
    fn select(&self, from: usize, to: usize, s: &mut Scratch, mut sink: impl FnMut(Rows, &mut Buffers)) {
        let mut at = from;
        while at < to {
            let zone_end = to.min((at / ZONE_ROWS + 1) * ZONE_ROWS);
            if !self.zone_matches(at / ZONE_ROWS) {
                at = zone_end;
                continue;
            }
            let len = BATCH.min(zone_end - at);
            let all = Rows { start: at, len, picked: None };
            at += len;
            if self.tests.is_empty() {
                sink(all, &mut s.buffers);
                continue;
            }
            s.mask.clear();
            s.mask.resize(len, true);
            for t in &self.tests {
                let passed = t.eval(all);
                s.mask.iter_mut().zip(&passed).for_each(|(m, p)| *m &= p);
            }
            s.picked.clear();
            s.picked.extend(s.mask.iter().enumerate().filter(|(_, m)| **m).map(|(i, _)| i as u32));
            if !s.picked.is_empty() {
                sink(Rows { len: s.picked.len(), picked: Some(&s.picked), ..all }, &mut s.buffers);
            }
        }
    }

    /// Whether a row has the same text key as the first row of a group.
    #[inline]
    fn same_text(&self, row: u32, first: u32) -> bool {
        self.text.as_ref().is_none_or(|t| row == first || t.plain.get(row as usize) == t.plain.get(first as usize))
    }

    /// Pack the keys of the rows, the hash of a text in the highest bits, then the first key.
    fn pack<W: Word>(&self, rows: Rows, skip: Option<usize>, b: &mut Vec<i64>, out: &mut Vec<W>) {
        out.clear();
        out.resize(rows.len, W::default());
        if let Some(t) = &self.text {
            let hash = |i| hash_text(t.plain.get(rows.row(i))) >> (64 - t.bits);
            out.iter_mut().enumerate().for_each(|(i, w)| *w = W::default().push(t.bits, hash(i)));
        }
        for (i, k) in self.keys.iter().enumerate() {
            if Some(i) == skip {
                continue;
            }
            k.value.eval(rows, b);
            let (min, bits) = (k.value.min, k.bits);
            out.iter_mut().zip(&*b).for_each(|(w, v)| *w = w.push(bits, v.wrapping_sub(min) as u64));
        }
    }

    /// Load the arguments of the sums, one vector for each.
    fn load(&self, rows: Rows, args: &mut Vec<Vec<i64>>) {
        args.resize_with(self.args.len(), Vec::new);
        self.args.iter().zip(args).for_each(|(a, out)| a.eval(rows, out));
    }

    /// Up to 16 bits: an array indexed by key.
    fn dense(&self, threads: usize) -> Vec<Values> {
        let (slots, width) = (1usize << self.bits(None), self.args.len() + 1);
        let next = AtomicUsize::new(0);
        let zones = self.rows.div_ceil(ZONE_ROWS);
        let mut parts = spread(threads, &|| next.load(Relaxed) < zones, &|| {
            let (mut s, mut words) = (Scratch::default(), Vec::<u64>::new());
            let mut states = vec![0i64; slots * width];
            while let Some(z) = Some(next.fetch_add(1, Relaxed)).filter(|z| *z < zones) {
                self.select(z * ZONE_ROWS, self.rows.min((z + 1) * ZONE_ROWS), &mut s, |rows, b| {
                    self.pack(rows, None, &mut b.values, &mut words);
                    self.load(rows, &mut b.args);
                    words.iter().for_each(|w| states[*w as usize * width] += 1);
                    for (a, values) in b.args.iter().enumerate() {
                        words.iter().zip(values).for_each(|(w, v)| states[*w as usize * width + a + 1] += v);
                    }
                });
            }
            states
        });
        let mut total = parts.pop().expect("at least one worker");
        for p in parts {
            total.iter_mut().zip(p).for_each(|(a, b)| *a += b);
        }
        let mut g = Groups::<u64>::new(width);
        for (w, state) in total.chunks_exact(width).enumerate().filter(|(_, s)| s[0] > 0) {
            g.words.push(w as u64);
            g.rows.push(0);
            g.states.extend_from_slice(state);
        }
        self.finish(vec![g], None, threads)
    }

    /// Scatter rows by the hash of their key, then group each part on its own.
    fn hashed<W: Word>(&self, threads: usize) -> Vec<Values> {
        const PART_BITS: u32 = 8;
        const PARTS: usize = 1 << PART_BITS;
        let width = self.args.len() + 1;
        let next = AtomicUsize::new(0);
        let zones = self.rows.div_ceil(ZONE_ROWS);
        let scattered = spread(threads, &|| next.load(Relaxed) < zones, &|| {
            let (mut s, mut words) = (Scratch::default(), Vec::<W>::new());
            let mut parts: Vec<(Vec<W>, Vec<i64>, Vec<u32>)> = vec![Default::default(); PARTS];
            while let Some(z) = Some(next.fetch_add(1, Relaxed)).filter(|z| *z < zones) {
                self.select(z * ZONE_ROWS, self.rows.min((z + 1) * ZONE_ROWS), &mut s, |rows, b| {
                    self.pack(rows, None, &mut b.values, &mut words);
                    self.load(rows, &mut b.args);
                    for (i, w) in words.iter().enumerate() {
                        let part = &mut parts[(w.hash() >> (64 - PART_BITS)) as usize];
                        part.0.push(*w);
                        b.args.iter().for_each(|a| part.1.push(a[i]));
                        if self.text.is_some() {
                            part.2.push(rows.row(i) as u32);
                        }
                    }
                });
            }
            parts
        });
        let ids: Vec<usize> = (0..PARTS).collect();
        let groups = crate::layout::each(threads, &ids, |p| {
            let (mut g, mut index) = (Groups::<W>::new(width), Index::default());
            for worker in &scattered {
                let (words, args, rows) = &worker[*p];
                for (i, w) in words.iter().enumerate() {
                    let row = rows.get(i).copied().unwrap_or(0);
                    let id = index.locate(*w, row, &mut g, 0, &|a, b| self.same_text(a, b));
                    let state = &mut g.states[id * width..][..width];
                    state[0] += 1;
                    let args = &args[i * (width - 1)..][..width - 1];
                    state[1..].iter_mut().zip(args).for_each(|(s, v)| *s += v);
                }
            }
            g
        });
        self.finish(groups, None, threads)
    }

    /// One run of equal leading keys after the other; the other keys are looked up
    /// among the groups of the run only.
    fn runs<W: Word>(&self, lead: usize, threads: usize) -> Vec<Values> {
        let width = self.args.len() + 1;
        let alone = self.keys.len() == 1;
        let has_text = self.text.is_some();
        let column = &self.keys[lead].value;
        // Where the run that covers the row `r - 1` ends, if `r` is in it, else `r`.
        let boundary = |r: usize| {
            if r == 0 || r >= self.rows {
                return r.min(self.rows);
            }
            let v = column.at(r - 1);
            let (mut lo, mut hi) = (r, self.rows);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if column.at(mid) == v { lo = mid + 1 } else { hi = mid }
            }
            lo
        };
        let morsels: Vec<usize> = (0..self.rows).step_by(ZONE_ROWS).collect();
        let groups = crate::layout::each(threads, &morsels, |m| {
            let mut g = Groups::<W>::new(width);
            let (from, to) = (boundary(*m), boundary(m + ZONE_ROWS));
            let (mut s, mut leads, mut words) = (Scratch::default(), Vec::new(), Vec::<W>::new());
            let (mut index, mut start) = (Index::default(), 0);
            self.select(from, to, &mut s, |rows, b| {
                column.eval(rows, &mut leads);
                self.pack(rows, Some(lead), &mut b.values, &mut words);
                self.load(rows, &mut b.args);
                for i in 0..rows.len {
                    if g.leads.last() != Some(&leads[i]) {
                        start = g.words.len();
                        index.clear();
                    }
                    let before = g.words.len();
                    let id = match alone {
                        true if before > start => start,
                        true => g.add(W::default(), 0),
                        false => {
                            let row = if has_text { rows.row(i) as u32 } else { 0 };
                            index.locate(words[i], row, &mut g, start, &|a, b| self.same_text(a, b))
                        }
                    };
                    if g.words.len() > before {
                        g.leads.push(leads[i]);
                    }
                    let state = &mut g.states[id * width..][..width];
                    state[0] += 1;
                    state[1..].iter_mut().zip(&b.args).for_each(|(s, a)| *s += a[i]);
                }
            });
            g
        });
        self.finish(groups, Some(lead), threads)
    }

    /// Turn groups into columns.
    fn finish<W: Word>(&self, parts: Vec<Groups<W>>, lead: Option<usize>, threads: usize) -> Vec<Values> {
        let columns: Vec<usize> = (0..self.keys.len() + self.outputs.len()).collect();
        let n: usize = parts.iter().map(|p| p.words.len()).sum();
        crate::layout::each(threads, &columns, |c| {
            let ints = |f: &dyn Fn(&Groups<W>, &mut Vec<i64>)| {
                let mut out = Vec::with_capacity(n);
                parts.iter().for_each(|p| f(p, &mut out));
                Values::Int(out)
            };
            if let Some(t) = self.text.as_ref().filter(|t| t.at == *c) {
                return Values::Rows(t.column, parts.iter().flat_map(|p| p.rows.iter().copied()).collect());
            }
            if let Some(k) = self.keys.get(*c) {
                if lead == Some(*c) {
                    return ints(&|p, out| out.extend_from_slice(&p.leads));
                }
                let behind = self.keys.iter().enumerate().skip(c + 1).filter(|(i, _)| Some(*i) != lead);
                let shift: u32 = behind.map(|(_, k)| k.bits).sum();
                let part = |w: &W| k.value.min.wrapping_add(w.part(shift, k.bits) as i64);
                return ints(&|p, out| out.extend(p.words.iter().map(part)));
            }
            let state = |p: &Groups<W>, i| p.states.iter().skip(i).step_by(p.width).copied().collect::<Vec<i64>>();
            match self.outputs[c - self.keys.len()] {
                Output::Count => ints(&|p, out| out.extend(state(p, 0))),
                Output::Sum(a, false) => ints(&|p, out| out.extend(state(p, a + 1))),
                Output::Sum(a, true) => {
                    Values::Float(parts.iter().flat_map(|p| state(p, a + 1)).map(|v| v as f64).collect())
                }
            }
        })
    }
}

/// Some rows of the table: a range, or those picked from it.
#[derive(Clone, Copy)]
struct Rows<'s> {
    start: usize,
    len: usize,
    picked: Option<&'s [u32]>,
}

impl Rows<'_> {
    #[inline]
    fn row(&self, i: usize) -> usize {
        self.start + self.picked.map_or(i, |p| p[i] as usize)
    }
}

#[derive(Default)]
struct Buffers {
    values: Vec<i64>,
    args: Vec<Vec<i64>>,
}

#[derive(Default)]
struct Scratch {
    mask: Vec<bool>,
    picked: Vec<u32>,
    buffers: Buffers,
}

impl Int<'_> {
    fn eval(&self, rows: Rows, out: &mut Vec<i64>) {
        fn read<T: Copy>(d: &[T], rows: Rows, out: &mut Vec<i64>, f: impl Fn(T) -> i64) {
            let d = &d[rows.start..];
            match rows.picked {
                None => out.extend(d[..rows.len].iter().map(|v| f(*v))),
                Some(p) => out.extend(p.iter().map(|i| f(d[*i as usize]))),
            }
        }
        out.clear();
        match &self.op {
            IntOp::Literal(v) => out.resize(rows.len, *v),
            IntOp::Read(Source::I64(d)) => read(d, rows, out, |v| v),
            IntOp::Read(Source::Codes(d)) => read(d, rows, out, i64::from),
            IntOp::Read(Source::Narrow(n)) => match &n.offsets {
                Offsets::U8(d) => read(d, rows, out, |v| n.base + i64::from(v)),
                Offsets::U16(d) => read(d, rows, out, |v| n.base + i64::from(v)),
                Offsets::U32(d) => read(d, rows, out, |v| n.base + i64::from(v)),
            },
            IntOp::Arith(op, a, b) => {
                a.eval(rows, out);
                let mut apply = |f: &dyn Fn(&mut i64, i64), b: &[i64]| out.iter_mut().zip(b).for_each(|(a, b)| f(a, *b));
                if let (ArithOp::Div, IntOp::Literal(d)) = (op, &b.op) {
                    out.iter_mut().for_each(|a| *a /= d);
                    return;
                }
                let mut right = Vec::with_capacity(rows.len);
                b.eval(rows, &mut right);
                match op {
                    ArithOp::Add => apply(&|a, b| *a += b, &right),
                    ArithOp::Sub => apply(&|a, b| *a -= b, &right),
                    ArithOp::Mul => apply(&|a, b| *a *= b, &right),
                    ArithOp::Div => apply(&|a, b| *a /= b, &right),
                }
            }
        }
    }

    /// The value in one row of a column.
    fn at(&self, r: usize) -> i64 {
        match &self.op {
            IntOp::Read(Source::I64(d)) => d[r],
            IntOp::Read(Source::Codes(d)) => d[r].into(),
            IntOp::Read(Source::Narrow(n)) => n.base + match &n.offsets {
                Offsets::U8(d) => i64::from(d[r]),
                Offsets::U16(d) => i64::from(d[r]),
                Offsets::U32(d) => i64::from(d[r]),
            },
            _ => unreachable!("a sorted key is a column"),
        }
    }
}

impl Test<'_> {
    fn eval(&self, rows: Rows) -> Vec<bool> {
        let both = |tests: &[Test], f: fn(&mut bool, bool)| {
            let mut out = tests[0].eval(rows);
            for t in &tests[1..] {
                out.iter_mut().zip(t.eval(rows)).for_each(|(a, b)| f(a, b));
            }
            out
        };
        match self {
            Test::Always(b) => vec![*b; rows.len],
            Test::Not(t) => t.eval(rows).into_iter().map(|b| !b).collect(),
            Test::And(t) => both(t, |a, b| *a &= b),
            Test::Or(t) => both(t, |a, b| *a |= b),
            Test::Compare(op, a, b) => {
                let (mut left, mut right) = (Vec::with_capacity(rows.len), Vec::new());
                a.eval(rows, &mut left);
                if let IntOp::Literal(v) = b.op {
                    let v = &v;
                    return match op {
                        CmpOp::Eq => left.iter().map(|a| a == v).collect(),
                        CmpOp::Ne => left.iter().map(|a| a != v).collect(),
                        CmpOp::Lt => left.iter().map(|a| a < v).collect(),
                        CmpOp::Le => left.iter().map(|a| a <= v).collect(),
                        CmpOp::Gt => left.iter().map(|a| a > v).collect(),
                        CmpOp::Ge => left.iter().map(|a| a >= v).collect(),
                    };
                }
                b.eval(rows, &mut right);
                left.iter().zip(&right).map(|(a, b)| op.matches(a.cmp(b))).collect()
            }
            // Most tests are for the empty string, which needs no look at the text.
            Test::Text(op, t, s) if s.is_empty() => {
                (0..rows.len).map(|i| rows.row(i)).map(|r| op.matches(t.offsets[r + 1].cmp(&t.offsets[r]))).collect()
            }
            Test::Text(op, t, s) => {
                (0..rows.len).map(|i| op.matches(t.get(rows.row(i)).cmp(s.as_bytes()))).collect()
            }
        }
    }
}

/// A packed key.
trait Word: Copy + Default + Eq + Send + Sync {
    fn push(self, bits: u32, v: u64) -> Self;
    fn part(self, shift: u32, bits: u32) -> u64;
    fn hash(self) -> u64;
}

fn mix(v: u64) -> u64 {
    let v = (v ^ (v >> 32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (v ^ (v >> 29)).wrapping_mul(0xBF58_476D_1CE4_E5B9)
}

fn hash_text(s: &[u8]) -> u64 {
    let (words, rest) = s.as_chunks::<8>();
    let mut h = s.len() as u64;
    for w in words {
        h = (h.rotate_left(23) ^ u64::from_le_bytes(*w)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    mix(h.rotate_left(23) ^ u64::from_le_bytes(last))
}

fn low_bits(bits: u32) -> u64 {
    u64::MAX.checked_shr(64 - bits).unwrap_or(0)
}

impl Word for u64 {
    #[inline]
    fn push(self, bits: u32, v: u64) -> u64 {
        self.checked_shl(bits).unwrap_or(0) | v
    }
    fn part(self, shift: u32, bits: u32) -> u64 {
        self.checked_shr(shift).unwrap_or(0) & low_bits(bits)
    }
    #[inline]
    fn hash(self) -> u64 {
        mix(self)
    }
}

impl Word for u128 {
    #[inline]
    fn push(self, bits: u32, v: u64) -> u128 {
        self << bits | u128::from(v)
    }
    fn part(self, shift: u32, bits: u32) -> u64 {
        self.checked_shr(shift).unwrap_or(0) as u64 & low_bits(bits)
    }
    #[inline]
    fn hash(self) -> u64 {
        mix(self as u64 ^ mix((self >> 64) as u64))
    }
}

struct Groups<W> {
    /// Leading keys, for a sorted table only.
    leads: Vec<i64>,
    words: Vec<W>,
    /// The first row of each group, where a text key can be read. Otherwise 0.
    rows: Vec<u32>,
    /// Per group the count, then the sums.
    states: Vec<i64>,
    width: usize,
}

impl<W: Word> Groups<W> {
    fn new(width: usize) -> Self {
        Groups { leads: vec![], words: vec![], rows: vec![], states: vec![], width }
    }
    fn add(&mut self, w: W, row: u32) -> usize {
        self.words.push(w);
        self.rows.push(row);
        self.states.resize(self.states.len() + self.width, 0);
        self.words.len() - 1
    }
}

/// Finds a key among the groups from some position on. Short lists are searched
/// directly, longer ones through a hash table that is cheap to clear.
#[derive(Default)]
struct Index {
    /// Era and group.
    slots: Vec<(u32, u32)>,
    era: u32,
    /// Groups that are in the table.
    filled: usize,
}

const SHORT: usize = 8;

impl Index {
    fn clear(&mut self) {
        self.filled = 0;
        self.era = self.era.wrapping_add(1);
        if self.era == 0 {
            self.slots.iter_mut().for_each(|s| *s = (0, 0));
            self.era = 1;
        }
    }

    /// `same` says whether two rows with equal words belong to one group.
    #[inline]
    fn locate<W: Word>(
        &mut self,
        w: W,
        row: u32,
        g: &mut Groups<W>,
        start: usize,
        same: &impl Fn(u32, u32) -> bool,
    ) -> usize {
        let n = g.words.len() - start;
        if n <= SHORT {
            return match (start..g.words.len()).find(|i| g.words[*i] == w && same(row, g.rows[*i])) {
                Some(i) => i,
                None => g.add(w, row),
            };
        }
        if self.era == 0 {
            self.era = 1;
        }
        if (n + 1) * 2 > self.slots.len() {
            self.slots = vec![(0, 0); (n * 4).next_power_of_two().max(64)];
            self.filled = 0;
        }
        while self.filled < n {
            let id = start + self.filled;
            let slot = self.find(g.words[id], g.rows[id], g, same).expect_err("groups are distinct");
            self.slots[slot] = (self.era, id as u32);
            self.filled += 1;
        }
        match self.find(w, row, g, same) {
            Ok(id) => id,
            Err(slot) => {
                let id = g.add(w, row);
                self.slots[slot] = (self.era, id as u32);
                self.filled += 1;
                id
            }
        }
    }

    /// The group, or the free slot where it belongs.
    #[inline]
    fn find<W: Word>(
        &self,
        w: W,
        row: u32,
        g: &Groups<W>,
        same: &impl Fn(u32, u32) -> bool,
    ) -> std::result::Result<usize, usize> {
        let mask = self.slots.len() - 1;
        let mut slot = w.hash() as usize & mask;
        loop {
            let (era, id) = self.slots[slot];
            if era != self.era {
                return Err(slot);
            }
            if g.words[id as usize] == w && same(row, g.rows[id as usize]) {
                return Ok(id as usize);
            }
            slot = (slot + 1) & mask;
        }
    }
}
