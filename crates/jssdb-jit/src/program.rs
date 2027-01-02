//! Lowers a validated plan to a flat, typed program in which every value is an
//! index into `insts`. Code generation sees nothing but the `Program`, so using it
//! as the cache key covers everything a kernel depends on by construction. What
//! may differ between two uses of one kernel is kept outside, in `Lowered`.

use jssdb_jqir::{AggFunc, ArithOp, CmpOp, Expr, Node, ValidatedPlan};
use jssdb_storage::{Narrow, Column, ColumnData, Database, Table, ZONE_ROWS, Zones};
use jssdb_types::{DataType, Value, cmp_f64};
use std::collections::HashMap;

/// Bounds compile time and the size of the generated code.
const MAX_INSTS: usize = 2_000;
/// Every float sum costs 32 KiB per worker, or one `ExactSum` per group.
const MAX_FLOAT_SUMS: usize = 64;
const MAX_GROUPS: usize = 1 << 16;
const MAX_GROUPED_FLOAT_STATES: usize = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Repr {
    Int64,
    Float64,
    Bool,
    /// Integers as a base plus codes of `1 << log2` bytes.
    NarrowInt64 { log2: u8, base: i64 },
    /// Such integers divided by a power of ten, given by its bits.
    NarrowFloat64 { log2: u8, base: i64, power: u64 },
    /// Dictionary codes, widened to i64.
    Codes,
    /// Plain text, of which only the validity is ever read.
    Opaque,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Inst {
    Column(u32),
    /// A literal, or a code bound derived from one. `nan` is known at compile
    /// time because comparisons are cheaper when one side cannot be NaN.
    Param { slot: u32, ty: DataType, nan: bool },
    Null(DataType),
    Arith(ArithOp, u32, u32),
    Compare(CmpOp, u32, u32),
    And(u32, u32),
    Or(u32, u32),
    Not(u32),
    IsNull(u32),
    ToF64(u32),
    /// Everything after this sees only rows for which the operand is true.
    Filter(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Acc {
    /// Rows, or non-NULL values of an instruction.
    Count(Option<u32>),
    SumInt(u32),
    SumFloat(u32),
    Min(u32),
    Max(u32),
}

impl Acc {
    pub fn arg(self) -> Option<u32> {
        match self {
            Acc::Count(a) => a,
            Acc::SumInt(a) | Acc::SumFloat(a) | Acc::Min(a) | Acc::Max(a) => Some(a),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Program {
    /// Representation, and whether there is a validity bitmap.
    pub columns: Vec<(Repr, bool)>,
    pub params: usize,
    pub insts: Vec<Inst>,
    /// Whether each instruction may yield NULL.
    pub nullable: Vec<bool>,
    pub accs: Vec<Acc>,
    /// A `Column` instruction whose values index the groups.
    pub key: Option<u32>,
}

/// How an accumulator becomes a result value.
#[derive(Clone, Copy)]
pub enum Decode<'a> {
    Plain(DataType),
    /// MIN or MAX over codes of this column.
    Text(&'a Column),
    /// MIN or MAX of a text literal, from the number of values.
    Literal(&'a str),
}

pub struct GroupKey<'a> {
    pub column: &'a Column,
    /// Slot `s` stands for key `min + s`; the last slot is NULL.
    pub min: i64,
    pub slots: usize,
}

/// A program and everything one execution binds to it.
pub struct Lowered<'a> {
    pub program: Program,
    pub table: &'a Table,
    pub columns: Vec<&'a Column>,
    pub params: Vec<u64>,
    /// Accumulator and decoding of each aggregate in the plan.
    pub outputs: Vec<(usize, Decode<'a>)>,
    pub key: Option<GroupKey<'a>>,
    prune: Vec<(&'a Column, CmpOp, Value)>,
}

/// A value during lowering. Text never becomes a machine value of its own.
#[derive(Clone, Copy)]
enum Low<'a> {
    /// A table column nobody has read yet.
    Unread(usize),
    Value(u32, DataType),
    Text(u32, &'a Column),
    TextLiteral(&'a str),
    TextNull,
}

type Lowering<T> = Result<T, String>;

struct Lower<'a> {
    out: Lowered<'a>,
    seen: HashMap<Inst, u32>,
    /// Whether any instruction so far can raise an error.
    fallible: bool,
}

/// `Err` is the reason why the plan is unsupported.
pub fn lower<'a>(plan: &'a ValidatedPlan, db: &'a Database) -> Lowering<Lowered<'a>> {
    let Node::Aggregate { keys, aggs, input } = plan.root() else {
        return Err("the plan's root is not an aggregate".into());
    };
    if keys.len() > 1 {
        return Err("more than one group key".into());
    }
    let table = db.table(scanned(input)?).ok_or("unknown table")?;
    let out = Lowered {
        program: Program::default(),
        table,
        columns: vec![],
        params: vec![],
        outputs: vec![],
        key: None,
        prune: vec![],
    };
    let mut l = Lower { out, seen: HashMap::new(), fallible: false };
    let row = l.node(input)?;
    if let Some((_, e)) = keys.first() {
        let key = l.expr(e, &row)?;
        l.group_key(key)?;
    }
    for a in aggs {
        let output = l.aggregate(a.func, a.arg.as_ref(), &row)?;
        l.out.outputs.push(output);
    }
    let float_sums = l.out.program.accs.iter().filter(|a| matches!(a, Acc::SumFloat(_))).count();
    if float_sums > MAX_FLOAT_SUMS {
        return Err(format!("more than {MAX_FLOAT_SUMS} float sums"));
    }
    if l.out.key.as_ref().is_some_and(|k| k.slots * float_sums > MAX_GROUPED_FLOAT_STATES) {
        return Err("too many groups for float sums".into());
    }
    Ok(l.out)
}

fn scanned(n: &Node) -> Lowering<&str> {
    match n {
        Node::Scan { table, .. } => Ok(table),
        Node::Filter { input, .. } | Node::Project { input, .. } => scanned(input),
        Node::Aggregate { .. } => Err("nested aggregate".into()),
        Node::Join { .. } => Err("join".into()),
        Node::Union { .. } => Err("union".into()),
        Node::Window { .. } => Err("window function".into()),
        Node::Sort { .. } | Node::Limit { .. } => Err("sort or limit below an aggregate".into()),
    }
}

impl<'a> Lower<'a> {
    fn node(&mut self, n: &'a Node) -> Lowering<Vec<Low<'a>>> {
        match n {
            Node::Scan { columns, .. } => Ok(columns.iter().map(|c| Low::Unread(*c)).collect()),
            Node::Filter { predicate, input } => {
                let row = self.node(input)?;
                let p = self.expr(predicate, &row)?;
                let p = numeric(p)?.0;
                // Skipping rows is sound only if no evaluation on them can fail.
                if !self.fallible {
                    self.prunable(p);
                }
                self.push(Inst::Filter(p))?;
                Ok(row)
            }
            Node::Project { exprs, input } => {
                let row = self.node(input)?;
                // Outputs nobody reads are lowered too: they may raise errors.
                exprs.iter().map(|(_, e)| self.expr(e, &row)).collect()
            }
            _ => Err("unexpected node".into()),
        }
    }

    /// Append an instruction, or reuse an equal one. That is sound even if a
    /// filter lies between them: rows only ever become fewer, so an error the
    /// later one would raise has already been raised by the earlier one.
    fn push(&mut self, inst: Inst) -> Lowering<u32> {
        if let Some(i) = self.seen.get(&inst) {
            return Ok(*i);
        }
        let p = &mut self.out.program;
        if p.insts.len() >= MAX_INSTS {
            return Err(format!("more than {MAX_INSTS} operations"));
        }
        let null = |i: u32| p.nullable[i as usize];
        let nullable = match inst {
            Inst::Column(c) => p.columns[c as usize].1,
            Inst::Param { .. } | Inst::IsNull(_) | Inst::Filter(_) => false,
            Inst::Null(_) => true,
            Inst::Arith(_, a, b) | Inst::Compare(_, a, b) | Inst::And(a, b) | Inst::Or(a, b) => {
                null(a) || null(b)
            }
            Inst::Not(a) | Inst::ToF64(a) => null(a),
        };
        let at = p.insts.len() as u32;
        p.insts.push(inst);
        p.nullable.push(nullable);
        self.seen.insert(inst, at);
        Ok(at)
    }

    fn param(&mut self, ty: DataType, bits: u64) -> Lowering<u32> {
        let nan = ty == DataType::Float64 && f64::from_bits(bits).is_nan();
        let equal = |i: &&Inst| match i {
            Inst::Param { slot, ty: t, .. } => *t == ty && self.out.params[*slot as usize] == bits,
            _ => false,
        };
        // Equal literals share a slot, so that expressions using them can be shared.
        if let Some(inst) = self.out.program.insts.iter().find(equal) {
            return self.push(*inst);
        }
        let slot = self.out.params.len() as u32;
        self.out.params.push(bits);
        self.out.program.params += 1;
        self.push(Inst::Param { slot, ty, nan })
    }

    fn column(&mut self, index: usize) -> Lowering<Low<'a>> {
        let c = &self.out.table.columns()[index];
        let slot = match self.out.columns.iter().position(|k| std::ptr::eq(*k, c)) {
            Some(slot) => slot,
            None => {
                let log2 = |n: &Narrow| n.codes().width().ilog2() as u8;
                let repr = match c.data() {
                    ColumnData::Int64(_) => Repr::Int64,
                    ColumnData::Float64(_) => Repr::Float64,
                    ColumnData::NarrowInt64(n) => Repr::NarrowInt64 { log2: log2(n), base: n.base() },
                    ColumnData::NarrowFloat64(d) => {
                        let n = d.numbers();
                        Repr::NarrowFloat64 { log2: log2(n), base: n.base(), power: d.power().to_bits() }
                    }
                    ColumnData::Bool(_) => Repr::Bool,
                    ColumnData::Dictionary { .. } => Repr::Codes,
                    ColumnData::Utf8 { .. } => Repr::Opaque,
                };
                self.out.columns.push(c);
                self.out.program.columns.push((repr, c.validity().is_some()));
                self.out.columns.len() - 1
            }
        };
        let i = self.push(Inst::Column(slot as u32))?;
        Ok(match c.data_type() {
            DataType::Utf8 => Low::Text(i, c),
            ty => Low::Value(i, ty),
        })
    }

    fn expr(&mut self, e: &'a Expr, row: &[Low<'a>]) -> Lowering<Low<'a>> {
        Ok(match e {
            Expr::Column(i) => match row[*i] {
                Low::Unread(c) => self.column(c)?,
                known => known,
            },
            Expr::Literal(ty, v) => {
                let i = match v {
                    Value::Null if *ty == DataType::Utf8 => return Ok(Low::TextNull),
                    Value::Utf8(s) => return Ok(Low::TextLiteral(s)),
                    Value::Null => self.push(Inst::Null(*ty))?,
                    Value::Bool(b) => self.param(*ty, u64::from(*b))?,
                    Value::Int64(x) => self.param(*ty, *x as u64)?,
                    Value::Float64(x) => self.param(*ty, x.to_bits())?,
                };
                Low::Value(i, *ty)
            }
            Expr::Arith(op, a, b) => {
                let ((a, ty), (b, _)) = (self.number(a, row)?, self.number(b, row)?);
                self.fallible |= ty == DataType::Int64;
                Low::Value(self.push(Inst::Arith(*op, a, b))?, ty)
            }
            Expr::Compare(op, a, b) => {
                let (a, b) = (self.expr(a, row)?, self.expr(b, row)?);
                Low::Value(self.compare(*op, a, b)?, DataType::Bool)
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                let (a, b) = (self.number(a, row)?.0, self.number(b, row)?.0);
                let inst = if matches!(e, Expr::And(..)) { Inst::And(a, b) } else { Inst::Or(a, b) };
                Low::Value(self.push(inst)?, DataType::Bool)
            }
            Expr::Not(a) => {
                let a = self.number(a, row)?.0;
                Low::Value(self.push(Inst::Not(a))?, DataType::Bool)
            }
            Expr::IsNull(a) => {
                let i = match self.expr(a, row)? {
                    Low::Value(i, _) | Low::Text(i, _) => self.push(Inst::IsNull(i))?,
                    text => self.param(DataType::Bool, u64::from(matches!(text, Low::TextNull)))?,
                };
                Low::Value(i, DataType::Bool)
            }
            Expr::If(..) => return Err("if".into()),
            Expr::DatePart(..) => return Err("part of a date".into()),
            Expr::Long(..) => return Err("decimals with more than 18 digits".into()),
            Expr::Zone(..) => return Err("time zones".into()),
            Expr::Concat(..) | Expr::ToText(..) => return Err("making texts".into()),
            Expr::Round(..) => return Err("rounding".into()),
            Expr::FromText(..) => return Err("reading texts".into()),
            Expr::Text(..) => return Err("text function".into()),
            Expr::ToF64(a) => {
                let a = self.number(a, row)?.0;
                Low::Value(self.push(Inst::ToF64(a))?, DataType::Float64)
            }
        })
    }

    fn number(&mut self, e: &'a Expr, row: &[Low<'a>]) -> Lowering<(u32, DataType)> {
        let v = self.expr(e, row)?;
        numeric(v)
    }

    fn compare(&mut self, op: CmpOp, a: Low<'a>, b: Low<'a>) -> Lowering<u32> {
        match (a, b) {
            (Low::Value(a, _), Low::Value(b, _)) => self.push(Inst::Compare(op, a, b)),
            (Low::TextNull, _) | (_, Low::TextNull) => self.push(Inst::Null(DataType::Bool)),
            (Low::TextLiteral(a), Low::TextLiteral(b)) => {
                self.param(DataType::Bool, u64::from(op.matches(a.cmp(b))))
            }
            (Low::Text(i, c), Low::TextLiteral(s)) => self.compare_code(op, i, c, s),
            (Low::TextLiteral(s), Low::Text(i, c)) => self.compare_code(op.flip(), i, c, s),
            _ => Err("comparison of two text columns".into()),
        }
    }

    /// Codes are in string order, so any comparison with a literal is one integer
    /// comparison with a bound. The bound is a parameter: the kernel therefore
    /// does not depend on the contents of the dictionary.
    fn compare_code(&mut self, op: CmpOp, i: u32, c: &Column, s: &str) -> Lowering<u32> {
        let ColumnData::Dictionary { dictionary, .. } = c.data() else {
            return Err("comparison on text without a dictionary".into());
        };
        let (at, found) = dictionary.lower_bound(s);
        let at = i64::from(at);
        let after = at + i64::from(found);
        let (op, bound) = match op {
            // No code is negative, so an absent string equals nothing.
            CmpOp::Eq | CmpOp::Ne => (op, if found { at } else { -1 }),
            CmpOp::Lt | CmpOp::Ge => (op, at),
            CmpOp::Le => (CmpOp::Lt, after),
            CmpOp::Gt => (CmpOp::Ge, after),
        };
        let bound = self.param(DataType::Int64, bound as u64)?;
        self.push(Inst::Compare(op, i, bound))
    }

    /// Collect `column op literal` conjuncts for zone maps.
    fn prunable(&mut self, i: u32) {
        let insts = &self.out.program.insts;
        match insts[i as usize] {
            Inst::And(a, b) => {
                self.prunable(a);
                self.prunable(b);
            }
            Inst::Compare(op, a, b) => {
                let (column, op, slot, ty) = match (insts[a as usize], insts[b as usize]) {
                    (Inst::Column(c), Inst::Param { slot, ty, .. }) => (c, op, slot, ty),
                    (Inst::Param { slot, ty, .. }, Inst::Column(c)) => (c, op.flip(), slot, ty),
                    _ => return,
                };
                let bits = self.out.params[slot as usize];
                let v = match ty {
                    DataType::Int64 => Value::Int64(bits as i64),
                    DataType::Float64 => Value::Float64(f64::from_bits(bits)),
                    _ => return,
                };
                self.out.prune.push((self.out.columns[column as usize], op, v));
            }
            _ => {}
        }
    }

    fn group_key(&mut self, key: Low<'a>) -> Lowering<()> {
        let (i, column) = match key {
            Low::Text(i, c) => (i, c),
            Low::Value(i, DataType::Int64) => match self.out.program.insts[i as usize] {
                Inst::Column(c) => (i, self.out.columns[c as usize]),
                _ => return Err("group key is not a plain column".into()),
            },
            _ => return Err("group key is not an integer or dictionary column".into()),
        };
        let (min, values) = match column.data() {
            ColumnData::Dictionary { dictionary, .. } => (0, dictionary.len() as i128),
            ColumnData::Utf8 { .. } => return Err("group key is text without a dictionary".into()),
            _ => match (&column.stats().min, &column.stats().max) {
                (Some(Value::Int64(lo)), Some(Value::Int64(hi))) => {
                    (*lo, i128::from(*hi) - i128::from(*lo) + 1)
                }
                _ => (0, 0),
            },
        };
        if values > MAX_GROUPS as i128 {
            return Err(format!("group key spans more than {MAX_GROUPS} values"));
        }
        self.out.key = Some(GroupKey { column, min, slots: values as usize + 1 });
        self.out.program.key = Some(i);
        Ok(())
    }

    fn aggregate(
        &mut self,
        func: AggFunc,
        arg: Option<&'a Expr>,
        row: &[Low<'a>],
    ) -> Lowering<(usize, Decode<'a>)> {
        if matches!(func, AggFunc::Squares | AggFunc::Quantile(_) | AggFunc::LongSum) {
            return Err("squares, quantiles and sums of long decimals".into());
        }
        let arg = arg.map(|e| self.expr(e, row)).transpose()?;
        let int = Decode::Plain(DataType::Int64);
        let (acc, decode) = match (func, arg) {
            (AggFunc::Count, None | Some(Low::TextLiteral(_))) => (Acc::Count(None), int),
            (_, Some(Low::TextLiteral(s))) => (Acc::Count(None), Decode::Literal(s)),
            (_, Some(Low::TextNull)) => {
                let null = self.push(Inst::Null(DataType::Bool))?;
                let decode = if func == AggFunc::Count { int } else { Decode::Literal("") };
                (Acc::Count(Some(null)), decode)
            }
            (AggFunc::Count, Some(Low::Value(i, _) | Low::Text(i, _))) => {
                (Acc::Count(self.out.program.nullable[i as usize].then_some(i)), int)
            }
            (AggFunc::Sum, Some(Low::Value(i, DataType::Float64))) => {
                (Acc::SumFloat(i), Decode::Plain(DataType::Float64))
            }
            (AggFunc::Sum, Some(Low::Value(i, _))) => (Acc::SumInt(i), int),
            (AggFunc::Min, Some(Low::Value(i, ty))) => (Acc::Min(i), Decode::Plain(ty)),
            (AggFunc::Max, Some(Low::Value(i, ty))) => (Acc::Max(i), Decode::Plain(ty)),
            (AggFunc::Min | AggFunc::Max, Some(Low::Text(i, c))) => {
                if !matches!(c.data(), ColumnData::Dictionary { .. }) {
                    return Err("min or max of text without a dictionary".into());
                }
                (if func == AggFunc::Min { Acc::Min(i) } else { Acc::Max(i) }, Decode::Text(c))
            }
            _ => return Err("unexpected aggregate".into()),
        };
        let accs = &mut self.out.program.accs;
        let at = accs.iter().position(|a| *a == acc).unwrap_or_else(|| {
            accs.push(acc);
            accs.len() - 1
        });
        Ok((at, decode))
    }
}

fn numeric(v: Low) -> Lowering<(u32, DataType)> {
    match v {
        Low::Value(i, ty) => Ok((i, ty)),
        _ => Err("text operand".into()),
    }
}

impl Lowered<'_> {
    /// May zone `z` hold a row that passes the filters?
    pub fn zone_may_match(&self, z: usize) -> bool {
        self.prune.iter().all(|(c, op, v)| {
            // The orders of the zone's smallest and largest value against `v`.
            let (lo, hi) = match (c.zones(), v) {
                (Zones::Int64(zones), Value::Int64(v)) => match zones[z] {
                    Some((lo, hi)) => (lo.cmp(v), hi.cmp(v)),
                    None => return false,
                },
                (Zones::Float64(zones), Value::Float64(v)) => match zones[z] {
                    Some((lo, hi)) => (cmp_f64(lo, *v), cmp_f64(hi, *v)),
                    None => return false,
                },
                _ => return true,
            };
            match op {
                CmpOp::Eq => lo.is_le() && hi.is_ge(),
                CmpOp::Ne => lo.is_ne() || hi.is_ne(),
                CmpOp::Lt | CmpOp::Le => op.matches(lo),
                CmpOp::Gt | CmpOp::Ge => op.matches(hi),
            }
        })
    }

    pub fn zones(&self) -> usize {
        self.table.rows().div_ceil(ZONE_ROWS)
    }
}
