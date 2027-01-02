//! Turns a validated plan into one WGSL compute shader plus everything needed to
//! bind its inputs and to decode its output. Values never appear in the shader
//! text, so plans that differ only in literals share a pipeline.

use jssdb_execution::QueryResult;
use jssdb_jqir::{AggFunc, Aggregate, CmpOp, Expr, Node, ValidatedPlan};
use jssdb_storage::{Column, ColumnData, Database, Dictionary, Table};
use jssdb_types::{DataType, Error, ExactSum, Result, Value};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt::Write;

/// Rows one workgroup reads. Every additive lane gains less than 2^16 per row, so
/// 2^16 rows cannot overflow its 32 bits.
pub const GROUP_ROWS: usize = 1 << 16;
/// 16-bit limbs covering every finite f64 as an integer multiple of 2^-1074.
const LIMBS: usize = 132;
/// Positive limbs, negative limbs, then counts of NaN, +inf and -inf.
const FLOAT_LANES: usize = 2 * LIMBS + 3;
const SIGN: u64 = 1 << 63;
/// Bounds shader size, and with it the driver's compile time.
const MAX_STATEMENTS: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Part {
    Data,
    Validity,
}

pub struct Caps {
    /// Input columns count twice if they have NULLs.
    pub storage_buffers: usize,
    pub workgroup_bytes: usize,
}

enum Key<'a> {
    Int(i64),
    Bool,
    Dict(&'a Dictionary),
}

/// A grouping key maps to `0..size`; the last slot holds NULL.
struct Dim<'a> {
    key: Key<'a>,
    size: usize,
}

enum Output<'a> {
    Count { n: usize },
    SumInt { n: usize, lane: usize },
    SumFloat { n: usize, lane: usize },
    /// Slot `slot` holds the maximum of the biased value, or of its complement for MIN.
    Extreme { n: usize, slot: usize, min: bool, kind: Kind<'a> },
}

pub struct Program<'a> {
    pub source: String,
    pub literals: Vec<i64>,
    pub inputs: Vec<(&'a Column, Part)>,
    pub rows: usize,
    /// The output starts with this many sums; the last one counts scanned rows.
    pub counters: usize,
    /// Then follow this many maxima. All are u64 and start at zero.
    pub maxima: usize,
    dims: Vec<Dim<'a>>,
    outputs: Vec<Output<'a>>,
    lanes: usize,
    slots: usize,
}

type Lowered<T> = std::result::Result<T, String>;

fn no<T>(why: impl Into<String>) -> Lowered<T> {
    Err(why.into())
}

/// How the shader represents a value. All but `Bool` are i64 whose order is the
/// semantic order.
#[derive(Clone, Copy)]
enum Kind<'a> {
    Bool,
    Int,
    Float,
    /// A dictionary code; the identity tells equal dictionaries apart.
    Dict(&'a Dictionary, u64),
    /// A utf8 literal, only known on the host.
    Text(&'a str),
    /// Text without a dictionary: only its validity is usable.
    Opaque,
}

/// `value` is a WGSL expression; a bool one is true only if `valid` also holds.
#[derive(Clone)]
struct Operand<'a> {
    kind: Kind<'a>,
    value: String,
    valid: String,
}

struct Emitter<'a> {
    table: &'a Table,
    scan: &'a [usize],
    body: String,
    statements: usize,
    literals: Vec<i64>,
    inputs: Vec<(&'a Column, Part)>,
    declarations: String,
    loaded: HashMap<usize, Operand<'a>>,
}

/// Map f64 to i64 so that integer order is the semantic order: all NaNs become the
/// maximum and -0 becomes +0. The shader function `fkey` does the same.
fn float_key(v: f64) -> i64 {
    let bits = v.to_bits() as i64;
    match v {
        _ if v.is_nan() => i64::MAX,
        _ if v == 0.0 => 0,
        _ => bits ^ ((bits >> 63) & i64::MAX),
    }
}

fn float_of_key(k: i64) -> f64 {
    if k == i64::MAX { f64::NAN } else { f64::from_bits((k ^ ((k >> 63) & i64::MAX)) as u64) }
}

fn all(terms: &[&str]) -> String {
    let mut kept: Vec<&str> = terms.iter().copied().filter(|t| *t != "true").collect();
    kept.dedup();
    if kept.is_empty() { "true".into() } else { kept.join(" && ") }
}

impl<'a> Emitter<'a> {
    fn bind(&mut self, column: &'a Column, part: Part, ty: &str) -> String {
        let same = |(c, p): &(&Column, Part)| *p == part && c.identity() == column.identity();
        if let Some(i) = self.inputs.iter().position(same) {
            return format!("c{i}");
        }
        let i = self.inputs.len();
        self.inputs.push((column, part));
        // Bindings 0 and 1 are the parameters and the output.
        let _ = writeln!(
            self.declarations,
            "@group(0) @binding({}) var<storage, read> c{i}: array<{ty}>;",
            i + 2
        );
        format!("c{i}")
    }

    fn define(&mut self, expr: String) -> Lowered<String> {
        self.statements += 1;
        if self.statements > MAX_STATEMENTS {
            return no("expressions are too large");
        }
        let name = format!("x{}", self.statements);
        let _ = writeln!(self.body, "    let {name} = {expr};");
        Ok(name)
    }

    fn literal(&mut self, v: i64) -> String {
        self.literals.push(v);
        format!("p[{}]", self.literals.len())
    }

    fn column(&mut self, position: usize) -> Lowered<Operand<'a>> {
        let index = self.scan[position];
        if let Some(o) = self.loaded.get(&index) {
            return Ok(o.clone());
        }
        let column = &self.table.columns()[index];
        let valid = match column.validity() {
            None => "true".into(),
            Some(_) => {
                let b = self.bind(column, Part::Validity, "u32");
                self.define(format!("(({b}[r >> 5u] >> (r & 31u)) & 1u) != 0u"))?
            }
        };
        let (kind, value) = match column.data() {
            ColumnData::Int64(_) | ColumnData::NarrowInt64(_) => {
                let b = self.bind(column, Part::Data, "i64");
                (Kind::Int, self.define(format!("{b}[r]"))?)
            }
            ColumnData::Float64(_) | ColumnData::NarrowFloat64(_) => {
                let b = self.bind(column, Part::Data, "i64");
                (Kind::Float, self.define(format!("{b}[r]"))?)
            }
            ColumnData::Bool(_) => {
                let b = self.bind(column, Part::Data, "u32");
                let bit = format!("(({b}[r >> 5u] >> (r & 31u)) & 1u) != 0u");
                (Kind::Bool, self.define(all(&[&valid, &bit]))?)
            }
            ColumnData::Dictionary { dictionary, .. } => {
                let b = self.bind(column, Part::Data, "u32");
                let kind = Kind::Dict(dictionary, **column.identity());
                (kind, self.define(format!("i64({b}[r])"))?)
            }
            ColumnData::Utf8 { .. } => (Kind::Opaque, String::new()),
        };
        let operand = Operand { kind, value, valid };
        self.loaded.insert(index, operand.clone());
        Ok(operand)
    }

    /// Raw float bits become a comparable key only where they are compared.
    fn ordered(&mut self, e: &'a Expr) -> Lowered<Operand<'a>> {
        let mut o = self.expr(e)?;
        if matches!((&o.kind, e), (Kind::Float, Expr::Column(_))) {
            o.value = self.define(format!("fkey({})", o.value))?;
        }
        Ok(o)
    }

    fn expr(&mut self, e: &'a Expr) -> Lowered<Operand<'a>> {
        let logic = |value: String, valid: String| Operand { kind: Kind::Bool, value, valid };
        Ok(match e {
            Expr::Column(i) => self.column(*i)?,
            Expr::Literal(ty, v) => {
                let (kind, value) = match (ty, v) {
                    (DataType::Bool, Value::Bool(b)) => {
                        let p = self.literal(i64::from(*b));
                        (Kind::Bool, format!("({p} != 0li)"))
                    }
                    (DataType::Bool, _) => (Kind::Bool, "false".into()),
                    (DataType::Int64, Value::Int64(x)) => (Kind::Int, self.literal(*x)),
                    (DataType::Int64, _) => (Kind::Int, "0li".into()),
                    (DataType::Float64, Value::Float64(x)) => {
                        (Kind::Float, self.literal(float_key(*x)))
                    }
                    (DataType::Float64, _) => (Kind::Float, "0li".into()),
                    (DataType::Utf8, Value::Utf8(s)) => (Kind::Text(s), String::new()),
                    (DataType::Utf8, _) => (Kind::Text(""), String::new()),
                };
                let valid = if v.is_null() { "false" } else { "true" };
                Operand { kind, value, valid: valid.into() }
            }
            Expr::Compare(op, a, b) => {
                let (a, b) = (self.ordered(a)?, self.ordered(b)?);
                let (x, y) = self.comparable(&a, &b)?;
                let sign = match op {
                    CmpOp::Eq => "==",
                    CmpOp::Ne => "!=",
                    CmpOp::Lt => "<",
                    CmpOp::Le => "<=",
                    CmpOp::Gt => ">",
                    CmpOp::Ge => ">=",
                };
                let valid = all(&[&a.valid, &b.valid]);
                let test = format!("({x} {sign} {y})");
                let value = self.define(all(&[&valid, &test]))?;
                let valid = self.settle(valid)?;
                logic(value, valid)
            }
            Expr::And(a, b) => {
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                let value = self.define(format!("{} && {}", a.value, b.value))?;
                // NULL unless both are known or one is false.
                let valid = match all(&[&a.valid, &b.valid]).as_str() {
                    "true" => "true".into(),
                    both => self.define(format!(
                        "({both}) || ({} && !{}) || ({} && !{})",
                        a.valid, a.value, b.valid, b.value
                    ))?,
                };
                logic(value, valid)
            }
            Expr::Or(a, b) => {
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                let value = self.define(format!("{} || {}", a.value, b.value))?;
                let valid = match all(&[&a.valid, &b.valid]).as_str() {
                    "true" => "true".into(),
                    both => self.define(format!("({both}) || {value}"))?,
                };
                logic(value, valid)
            }
            Expr::Not(a) => {
                let a = self.expr(a)?;
                let value = self.define(all(&[&a.valid, &format!("!{}", a.value)]))?;
                logic(value, a.valid)
            }
            Expr::IsNull(a) => {
                let valid = self.validity(a)?;
                logic(self.define(format!("!({valid})"))?, "true".into())
            }
            Expr::Arith(..) => return no("arithmetic"),
            Expr::ToF64(_) => return no("to-f64"),
            Expr::If(..) => return no("if"),
            Expr::DatePart(..) => return no("part of a date"),
            Expr::Call(f, _) => return no(f.name()),
            Expr::Long(..) => return no("decimals with more than 18 digits"),
            Expr::Zone(..) => return no("time zones"),
            Expr::Concat(..) | Expr::ToText(..) => return no("making texts"),
            Expr::Round(..) => return no("rounding"),
            Expr::FromText(..) => return no("reading texts"),
            Expr::Text(..) => return no("a text function"),
        })
    }

    fn settle(&mut self, valid: String) -> Lowered<String> {
        if valid.contains("&&") { self.define(valid) } else { Ok(valid) }
    }

    /// Whether `e` is NULL is all that matters, so its value need not be loaded.
    fn validity(&mut self, e: &'a Expr) -> Lowered<String> {
        if let Expr::Column(i) = e {
            let index = self.scan[*i];
            let column = &self.table.columns()[index];
            if column.validity().is_none() {
                return Ok("true".into());
            }
            if !self.loaded.contains_key(&index) {
                let b = self.bind(column, Part::Validity, "u32");
                return self.define(format!("(({b}[r >> 5u] >> (r & 31u)) & 1u) != 0u"));
            }
        }
        Ok(self.expr(e)?.valid)
    }

    fn comparable(&mut self, a: &Operand<'a>, b: &Operand<'a>) -> Lowered<(String, String)> {
        // Between code c and c + 1 lies 2c + 1, the place of an absent string.
        let place = |d: &Dictionary, s: &str| {
            let (code, exact) = d.lower_bound(s);
            2 * i64::from(code) - i64::from(!exact)
        };
        Ok(match (a.kind, b.kind) {
            (Kind::Int, Kind::Int) | (Kind::Float, Kind::Float) => (a.value.clone(), b.value.clone()),
            (Kind::Bool, Kind::Bool) => {
                let int = |o: &Operand| format!("select(0u, 1u, {})", o.value);
                (int(a), int(b))
            }
            (Kind::Dict(d, _), Kind::Text(s)) => {
                (format!("{} * 2li", a.value), self.literal(place(d, s)))
            }
            (Kind::Text(s), Kind::Dict(d, _)) => {
                (self.literal(place(d, s)), format!("{} * 2li", b.value))
            }
            (Kind::Dict(_, x), Kind::Dict(_, y)) if x == y => (a.value.clone(), b.value.clone()),
            (Kind::Dict(..), Kind::Dict(..)) => return no("comparing two different text columns"),
            (Kind::Text(x), Kind::Text(y)) => {
                let order = match x.as_bytes().cmp(y.as_bytes()) {
                    Ordering::Less => -1,
                    Ordering::Equal => 0,
                    Ordering::Greater => 1,
                };
                (self.literal(order), "0li".into())
            }
            _ => return no("text without a dictionary"),
        })
    }
}

/// Where a value of an additive lane goes: ungrouped, into a private variable that
/// is flushed once; grouped or for floats, straight into the workgroup's memory.
struct Lanes {
    grouped: bool,
    count: usize,
    private: Vec<usize>,
}

impl Lanes {
    fn reserve(&mut self, n: usize, private: bool) -> usize {
        let first = self.count;
        self.count += n;
        if private && !self.grouped {
            self.private.extend(first..self.count);
        }
        first
    }
    fn add(&self, lane: usize, value: &str) -> String {
        if self.grouped {
            format!("bump(g * LANES + {lane}u, {value});")
        } else {
            format!("a{lane} += {value};")
        }
    }
}

pub fn lower<'a>(plan: &'a ValidatedPlan, db: &'a Database, caps: &Caps) -> Lowered<Program<'a>> {
    let Node::Aggregate { keys, aggs, input } = plan.root() else {
        return no("the plan's root is not an aggregate");
    };
    let mut filters = Vec::new();
    let mut node: &Node = input;
    let (table, scan) = loop {
        match node {
            Node::Filter { predicate, input } => {
                filters.push(predicate);
                node = input;
            }
            Node::Scan { table, columns } => break (table, columns),
            _ => return no("only filters over a scan can feed the aggregate"),
        }
    };
    let Some(table) = db.table(table) else { return no("unknown table") };
    let mut e = Emitter {
        table,
        scan,
        body: String::new(),
        statements: 0,
        literals: vec![],
        inputs: vec![],
        declarations: String::new(),
        loaded: HashMap::new(),
    };
    for f in filters.iter().rev() {
        let pass = e.expr(f)?.value;
        let _ = writeln!(e.body, "    if !({pass}) {{ continue; }}");
    }
    let dims = lower_keys(&mut e, keys)?;
    let groups = dims.iter().try_fold(1usize, |n, d| n.checked_mul(d.size));
    let too_big = || "too many groups for the device's workgroup memory".to_string();
    let groups = groups.filter(|g| *g <= caps.workgroup_bytes / 4).ok_or_else(too_big)?;

    let mut lanes = Lanes { grouped: !keys.is_empty(), count: 0, private: vec![] };
    let live = lanes.reserve(1, true);
    let _ = writeln!(e.body, "    {}", lanes.add(live, "1u"));
    let mut slots = 0;
    let mut outputs = Vec::new();
    let mut counted: HashMap<String, usize> = HashMap::from([("true".into(), live)]);
    for a in aggs {
        outputs.push(lower_aggregate(&mut e, a, &mut lanes, &mut slots, &mut counted)?);
    }

    let (counters, maxima) = (groups * lanes.count + 1, groups * slots);
    if counters * 4 + maxima * 8 > caps.workgroup_bytes {
        return Err(too_big());
    }
    if e.inputs.len() + 2 > caps.storage_buffers {
        return no("more input buffers than the device can bind");
    }
    let source = assemble(&e, &lanes, slots, counters, maxima);
    Ok(Program {
        source,
        literals: e.literals,
        inputs: e.inputs,
        rows: table.rows(),
        counters,
        maxima,
        dims,
        outputs,
        lanes: lanes.count,
        slots,
    })
}

fn lower_keys<'a>(e: &mut Emitter<'a>, keys: &'a [(String, Expr)]) -> Lowered<Vec<Dim<'a>>> {
    let mut dims = Vec::new();
    for (_, k) in keys {
        let o = e.expr(k)?;
        let (key, size, index) = match (o.kind, k) {
            (Kind::Bool, _) => (Key::Bool, 2, format!("select(0u, 1u, {})", o.value)),
            (Kind::Dict(d, _), _) => (Key::Dict(d), d.len(), format!("u32({})", o.value)),
            (Kind::Int, Expr::Column(i)) => {
                let stats = e.table.columns()[e.scan[*i]].stats();
                let (lo, hi) = match (&stats.min, &stats.max) {
                    (Some(Value::Int64(lo)), Some(Value::Int64(hi))) => (*lo, *hi),
                    _ => (0, 0),
                };
                let size = usize::try_from(i128::from(hi) - i128::from(lo) + 1);
                let base = e.literal(lo);
                (Key::Int(lo), size.unwrap_or(usize::MAX), format!("u32({} - {base})", o.value))
            }
            _ => return no("grouping by this type of key"),
        };
        let size = size.saturating_add(1);
        if size > 1 << 16 {
            return no("the key's value range is too wide for a dense table");
        }
        let index = if o.valid == "true" {
            index
        } else {
            format!("select({}u, {index}, {})", size - 1, o.valid)
        };
        let _ = writeln!(e.body, "    g = g * {size}u + {index};");
        dims.push(Dim { key, size });
    }
    Ok(dims)
}

fn lower_aggregate<'a>(
    e: &mut Emitter<'a>,
    a: &'a Aggregate,
    lanes: &mut Lanes,
    slots: &mut usize,
    counted: &mut HashMap<String, usize>,
) -> Lowered<Output<'a>> {
    let Some(arg) = &a.arg else { return Ok(Output::Count { n: 0 }) };
    let operand = match a.func {
        AggFunc::Count => None,
        AggFunc::Sum => Some(e.expr(arg)?),
        AggFunc::Min | AggFunc::Max => Some(e.ordered(arg)?),
        AggFunc::Squares | AggFunc::Quantile(_) | AggFunc::LongSum | AggFunc::ArgMin | AggFunc::ArgMax => return no("this aggregate"),
    };
    let valid = match &operand {
        None => e.validity(arg)?,
        Some(o) => o.valid.clone(),
    };
    let n = match counted.get(&valid) {
        Some(n) => *n,
        None => {
            let n = lanes.reserve(1, true);
            let _ = writeln!(e.body, "    {}", lanes.add(n, &format!("select(0u, 1u, {valid})")));
            counted.insert(valid.clone(), n);
            n
        }
    };
    let Some(o) = operand else { return Ok(Output::Count { n }) };
    // A bias of 2^63 makes i64 unsigned without changing its order.
    let biased = format!("(bitcast<u64>({}) ^ 0x8000000000000000lu)", o.value);
    let mut code = String::new();
    let output = match (a.func, o.kind) {
        (AggFunc::Sum, Kind::Int) => {
            let lane = lanes.reserve(4, true);
            let _ = write!(code, "let u = {biased};");
            for i in 0..4 {
                let limb = format!("u32(u >> {}u) & 0xffffu", 16 * i);
                let _ = write!(code, " {}", lanes.add(lane + i, &limb));
            }
            Output::SumInt { n, lane }
        }
        (AggFunc::Sum, _) => {
            if !matches!(arg, Expr::Column(_)) {
                return no("SUM(f64) of anything but a column");
            }
            let lane = lanes.reserve(FLOAT_LANES, false);
            let _ = write!(code, "addf(g * LANES + {lane}u, bitcast<u64>({}));", o.value);
            Output::SumFloat { n, lane }
        }
        (_, Kind::Int | Kind::Float | Kind::Dict(..)) => {
            let (slot, min) = (*slots, a.func == AggFunc::Min);
            *slots += 1;
            let v = if min { format!("~{biased}") } else { biased };
            let _ = if lanes.grouped {
                write!(code, "atomicMax(&wm[g * SLOTS + {slot}u], {v});")
            } else {
                write!(code, "m{slot} = max(m{slot}, {v});")
            };
            Output::Extreme { n, slot, min, kind: o.kind }
        }
        (_, Kind::Bool) => return no("MIN or MAX of bool"),
        (_, Kind::Text(_) | Kind::Opaque) => return no("text without a dictionary"),
    };
    let _ = writeln!(e.body, "    if {valid} {{ {code} }}");
    Ok(output)
}

const FUNCTIONS: &str = "
fn fkey(b: i64) -> i64 {
  let magnitude = b & 0x7fffffffffffffffli;
  if magnitude > 0x7ff0000000000000li { return 0x7fffffffffffffffli; }
  if magnitude == 0li { return 0li; }
  return select(b, b ^ 0x7fffffffffffffffli, b < 0li);
}
fn bump(i: u32, v: u32) {
  if v != 0u { atomicAdd(&wa[i], v); }
}
";

const ADD_FLOAT: &str = "
fn addf(at: u32, b: u64) {
  let e = u32(b >> 52u) & 0x7ffu;
  let negative = u32(b >> 63u);
  let fraction = b & 0xffffffffffffflu;
  if e == 0x7ffu {
    bump(at + 2u * LIMBS + select(1u + negative, 0u, fraction != 0lu), 1u);
    return;
  }
  let m = select(fraction | 0x10000000000000lu, fraction, e == 0u);
  let place = max(e, 1u) - 1u;
  let shift = place & 15u;
  let i = at + negative * LIMBS + (place >> 4u);
  let low = m << shift;
  bump(i, u32(low) & 0xffffu);
  bump(i + 1u, u32(low >> 16u) & 0xffffu);
  bump(i + 2u, u32(low >> 32u) & 0xffffu);
  bump(i + 3u, u32(low >> 48u));
  bump(i + 4u, u32((m >> 32u) >> (32u - shift)));
}
";

fn assemble(e: &Emitter, lanes: &Lanes, slots: usize, counters: usize, maxima: usize) -> String {
    let mut s = String::new();
    let w = &mut s;
    // Parameter 0 is the number of rows, the literals follow.
    let _ = writeln!(w, "@group(0) @binding(0) var<storage, read> p: array<i64>;");
    let _ = writeln!(w, "@group(0) @binding(1) var<storage, read_write> out: array<atomic<u64>>;");
    let _ = writeln!(w, "var<workgroup> wa: array<atomic<u32>, {counters}>;");
    if maxima > 0 {
        let _ = writeln!(w, "var<workgroup> wm: array<atomic<u64>, {maxima}>;");
    }
    w.push_str(&e.declarations);
    let _ = writeln!(w, "const LANES = {}u;\nconst SLOTS = {slots}u;\nconst LIMBS = {LIMBS}u;", lanes.count);
    w.push_str(FUNCTIONS);
    w.push_str(ADD_FLOAT);
    let _ = writeln!(
        w,
        "@compute @workgroup_size(256)\n\
         fn main(@builtin(workgroup_id) w: vec3<u32>, @builtin(local_invocation_index) l: u32) {{\n\
         \x20 let first = w.x * {GROUP_ROWS}u;\n\
         \x20 let end = min(u32(p[0]), first + {GROUP_ROWS}u);\n\
         \x20 var seen = 0u;"
    );
    for a in &lanes.private {
        let _ = writeln!(w, "  var a{a} = 0u;");
    }
    if !lanes.grouped {
        (0..slots).for_each(|m| { let _ = writeln!(w, "  var m{m} = 0lu;"); });
    }
    let _ = writeln!(w, "  for (var r = first + l; r < end; r += 256u) {{\n    seen += 1u;\n    var g = 0u;");
    w.push_str(&e.body);
    let _ = writeln!(w, "  }}\n  bump({}u, seen);", counters - 1);
    for a in &lanes.private {
        let _ = writeln!(w, "  bump({a}u, a{a});");
    }
    if !lanes.grouped {
        (0..slots).for_each(|m| { let _ = writeln!(w, "  atomicMax(&wm[{m}], m{m});"); });
    }
    // The output is shared by all workgroups of the query.
    let _ = writeln!(
        w,
        "  workgroupBarrier();\n\
         \x20 for (var i = l; i < {counters}u; i += 256u) {{\n\
         \x20   let v = atomicLoad(&wa[i]);\n\
         \x20   if v != 0u {{ atomicAdd(&out[i], u64(v)); }}\n\
         \x20 }}"
    );
    if maxima > 0 {
        let _ = writeln!(
            w,
            "  for (var i = l; i < {maxima}u; i += 256u) {{ atomicMax(&out[{counters}u + i], atomicLoad(&wm[i])); }}"
        );
    }
    w.push_str("}\n");
    s
}

impl Program<'_> {
    /// Decode the output over all rows.
    pub fn finish(&self, plan: &ValidatedPlan, totals: &[u64]) -> Result<QueryResult> {
        let (counters, maxima) = totals.split_at(self.counters);
        let mut rows = Vec::new();
        for g in 0..(self.counters - 1) / self.lanes {
            let c = &counters[g * self.lanes..][..self.lanes];
            if !self.dims.is_empty() && c[0] == 0 {
                continue;
            }
            let mut row = self.keys(g);
            for o in &self.outputs {
                row.push(match o {
                    Output::Count { n } => Value::Int64(c[*n] as i64),
                    Output::SumInt { n, .. } | Output::SumFloat { n, .. } | Output::Extreme { n, .. }
                        if c[*n] == 0 => Value::Null,
                    Output::SumInt { n, lane } => sum_int(c[*n], &c[*lane..][..4])?,
                    Output::SumFloat { lane, .. } => sum_float(&c[*lane..][..FLOAT_LANES]),
                    Output::Extreme { slot, min, kind, .. } => {
                        let m = maxima[g * self.slots + slot];
                        let v = ((if *min { !m } else { m }) ^ SIGN) as i64;
                        match kind {
                            Kind::Float => Value::Float64(float_of_key(v)),
                            Kind::Dict(d, _) => Value::Utf8(d.get(v as u32).to_string()),
                            _ => Value::Int64(v),
                        }
                    }
                });
            }
            rows.push(row);
        }
        Ok(QueryResult { schema: plan.output_schema().clone(), rows, ordered: false })
    }

    fn keys(&self, mut g: usize) -> Vec<Value> {
        let mut out = Vec::with_capacity(self.dims.len() + self.outputs.len());
        for d in self.dims.iter().rev() {
            let i = g % d.size;
            g /= d.size;
            out.push(match d.key {
                _ if i == d.size - 1 => Value::Null,
                Key::Int(base) => Value::Int64(base.wrapping_add(i as i64)),
                Key::Bool => Value::Bool(i == 1),
                Key::Dict(dictionary) => Value::Utf8(dictionary.get(i as u32).to_string()),
            });
        }
        out.reverse();
        out
    }
}

/// Overflow is judged here, on the exact total.
fn sum_int(n: u64, limbs: &[u64]) -> Result<Value> {
    let biased: i128 = limbs.iter().enumerate().map(|(i, l)| i128::from(*l) << (16 * i)).sum();
    let total = biased - (i128::from(n) << 63);
    i64::try_from(total).map(Value::Int64).map_err(|_| Error::Overflow)
}

fn sum_float(lanes: &[u64]) -> Value {
    let mut sum = ExactSum::new();
    let special = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY];
    for (n, v) in lanes[2 * LIMBS..].iter().zip(special) {
        if *n > 0 {
            sum.add(v);
        }
    }
    for i in 0..LIMBS {
        let net = i128::from(lanes[i]) - i128::from(lanes[LIMBS + i]);
        // `add_scaled` takes positions up to 2045; the top limb starts at 2096.
        let place = (16 * i).min(2045);
        sum.add_scaled(net << (16 * i - place), place);
    }
    Value::Float64(sum.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::cmp_f64;

    #[test]
    fn float_keys_follow_the_semantic_order() {
        let sub = f64::from_bits(1);
        let v = [
            f64::NEG_INFINITY, f64::MIN, -1.0, -f64::MIN_POSITIVE, -sub, -0.0, 0.0, sub,
            f64::MIN_POSITIVE, 1.0, f64::MAX, f64::INFINITY, f64::NAN, -f64::NAN,
        ];
        for a in v {
            for b in v {
                assert_eq!(float_key(a).cmp(&float_key(b)), cmp_f64(a, b), "{a} {b}");
            }
            assert_eq!(cmp_f64(float_of_key(float_key(a)), a), Ordering::Equal);
        }
        assert_eq!(float_of_key(float_key(-0.0)).to_bits(), 0);
    }

    #[test]
    fn integer_totals_are_exact() {
        let limbs = |v: &[i64]| {
            let mut l = [0u64; 4];
            for x in v {
                let u = *x as u64 ^ SIGN;
                (0..4).for_each(|i| l[i] += u >> (16 * i) & 0xffff);
            }
            sum_int(v.len() as u64, &l)
        };
        assert_eq!(limbs(&[i64::MAX, i64::MAX, i64::MIN, i64::MIN, 2]), Ok(Value::Int64(0)));
        assert_eq!(limbs(&[i64::MIN]), Ok(Value::Int64(i64::MIN)));
        assert_eq!(limbs(&[i64::MAX, 1]), Err(Error::Overflow));
        assert_eq!(limbs(&[i64::MIN, -1]), Err(Error::Overflow));
    }
}
