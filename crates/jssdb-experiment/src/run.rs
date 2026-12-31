//! Runs one query on one layout with one kernel.

use crate::group::{Grouping, Refused, Values};
use crate::layout::Narrow;
use jssdb_engine::{Engine, EngineOptions};
use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jqir::{Expr, Node, Plan, ValidatedPlan, build::scan, validate};
use jssdb_optimizer::{BackendKind, Statistics, rewrite};
use jssdb_storage::{Column, ColumnData, Database, Dictionary, Table};
use jssdb_types::{DataType, Error, Field, Result, Schema, Value};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kernel {
    Vectorized,
    Jit,
    Packed,
    Ordered,
}

impl Kernel {
    pub const ALL: [Kernel; 4] = [Kernel::Vectorized, Kernel::Jit, Kernel::Packed, Kernel::Ordered];
    pub fn name(self) -> &'static str {
        match self {
            Kernel::Vectorized => "vectorized",
            Kernel::Jit => "jit",
            Kernel::Packed => "packed",
            Kernel::Ordered => "ordered",
        }
    }
    pub fn parse(s: &str) -> Option<Kernel> {
        Kernel::ALL.into_iter().find(|k| k.name() == s)
    }
    /// The existing backends do not look at narrow integers.
    pub fn reads_narrow(self) -> bool {
        matches!(self, Kernel::Packed | Kernel::Ordered)
    }
}

/// The table in one layout, ready to be queried.
pub struct Bench {
    db: Database,
    table: String,
    sorted: Option<usize>,
    narrow: Vec<Option<Narrow>>,
    engine: Engine,
    stats: Statistics,
    threads: usize,
}

/// The prototypes do not count their memory, so nothing else is held to a limit either.
const LIMITS: Limits = Limits { max_bytes: 1 << 40 };

/// Name of the grouped rows in the plan above the grouping.
const INNER: &str = "groups";

impl Bench {
    pub fn new(name: &str, table: Table, sorted: Option<usize>, threads: usize) -> Bench {
        let mut db = Database::default();
        db.insert(name, table);
        let vectorized = VectorOptions::default().with_threads(threads);
        let engine = Engine::new(EngineOptions { gpu: false, threads, vectorized, limits: LIMITS, ..EngineOptions::default() });
        engine.refresh(&db);
        let mut stats = Statistics::default();
        for (n, t) in db.tables() {
            stats.collect(n, t);
        }
        Bench { db, table: name.into(), sorted, narrow: vec![], engine, stats, threads }
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    /// Add narrow copies of all integer columns that allow it, or remove them.
    pub fn set_narrow(&mut self, on: bool) {
        let columns = self.db.table(&self.table).expect("inserted by new").columns();
        self.narrow = if on { crate::layout::each(self.threads, columns, Narrow::new) } else { vec![] };
    }

    pub fn narrow_bytes(&self) -> usize {
        self.narrow.iter().flatten().map(Narrow::heap_bytes).sum()
    }

    /// The result, the time spent compiling, and all other time. `None` if the kernel
    /// cannot run the query on this layout.
    pub fn run(&self, kernel: Kernel, plan: &ValidatedPlan) -> Result<Option<(QueryResult, Duration, Duration)>> {
        let start = Instant::now();
        let backend = match kernel {
            Kernel::Vectorized => BackendKind::Vectorized,
            Kernel::Jit => BackendKind::Jit,
            _ => {
                let result = self.group(kernel, plan)?;
                return Ok(result.ok().map(|r| (r, Duration::ZERO, start.elapsed())));
            }
        };
        let done = self.engine.execute_on(backend, plan, &self.db)?;
        let total = start.elapsed();
        Ok(done.map(|(r, trace)| (r, trace.one_time, total.saturating_sub(trace.one_time))))
    }

    /// Run the grouping next to the scan with a prototype and the rest of the plan on the
    /// vectorized backend.
    pub fn group(&self, kernel: Kernel, plan: &ValidatedPlan) -> Result<std::result::Result<QueryResult, Refused>> {
        let better = rewrite(plan, &self.db, &self.stats);
        let Some(aggregate) = lowest_aggregate(better.root()) else { return Ok(Err("no grouping of a scan")) };
        let Node::Aggregate { keys, aggs, input } = aggregate else { unreachable!("found as such") };
        let table = self.db.table(&self.table).expect("inserted by new");
        let values = Grouping::new(keys, aggs, input, table, &self.narrow).and_then(|g| match kernel {
            Kernel::Ordered => g.ordered(self.sorted, self.threads),
            _ => g.packed(self.threads),
        });
        let values = match values {
            Ok(v) => v,
            Err(why) => return Ok(Err(why)),
        };
        // Keys from a dictionary stay codes until the end. Codes order like their strings.
        let below = validate(Plan { root: aggregate.clone(), ..better.plan().clone() }, &self.db)?;
        let mut coded = vec![None; keys.len() + aggs.len()];
        let mut fields = below.output_schema().fields.clone();
        for (i, f) in fields.iter_mut().enumerate().filter(|(_, f)| f.ty == DataType::Utf8) {
            let Some(c) = scanned(&keys[i].1, input) else { return Ok(Err("a computed text key")) };
            if dictionary(&table.columns()[c]).is_none() {
                continue;
            }
            coded[i] = Some(c);
            *f = Field::new(f.name.clone(), DataType::Int64, f.nullable);
        }
        let build = |v: Values| match v {
            Values::Int(d) => (d.len(), ColumnData::Int64(d.into())),
            Values::Float(d) => (d.len(), ColumnData::Float64(d.into())),
            Values::Rows(c, rows) => (rows.len(), gather(&table.columns()[c], &rows)),
        };
        // One thread per column: deriving statistics reads every value.
        let columns = std::thread::scope(|s| {
            let build = &build;
            let spawn = |v| {
                s.spawn(move || {
                    let (n, d) = build(v);
                    Column::from_parts(d, None, n)
                })
            };
            let running: Vec<_> = values.into_iter().map(spawn).collect();
            running.into_iter().map(|t| t.join().expect("no panic")).collect::<Result<Vec<_>>>()
        })?;
        let groups = Table::new(Schema::new(fields), columns)?;
        let tables = vec![(INNER.to_string(), groups.schema().fingerprint())];
        let all: Vec<usize> = (0..coded.len()).collect();
        let above = replace(better.root(), aggregate, &scan(INNER, &all));
        let Some(coded) = trace_codes(&above, &coded) else { return Ok(Err("text used above the grouping")) };
        let mut db = Database::default();
        db.insert(INNER, groups);
        let above = validate(Plan { tables, recursions: vec![], root: above }, &db)?;
        let backend = Backend::Vectorized(VectorOptions::default().with_threads(self.threads));
        let mut result = execute(&above, &db, backend, LIMITS)?;
        for (i, c) in coded.iter().enumerate() {
            let Some(c) = c else { continue };
            let d = dictionary(&table.columns()[*c]).ok_or_else(|| Error::Storage("codes without a dictionary".into()))?;
            for row in &mut result.rows {
                if let Value::Int64(code) = row[i] {
                    row[i] = Value::Utf8(d.get(code as u32).into());
                }
            }
        }
        result.schema = plan.output_schema().clone();
        Ok(Ok(result))
    }
}

/// The plain text in some rows of a column.
fn gather(c: &Column, rows: &[u32]) -> ColumnData {
    let ColumnData::Utf8 { offsets, bytes } = c.data() else { unreachable!("only plain text is read by row") };
    let (mut o, mut b) = (Vec::with_capacity(rows.len() + 1), String::new());
    o.push(0);
    for r in rows {
        b.push_str(&bytes[offsets[*r as usize]..offsets[*r as usize + 1]]);
        o.push(b.len());
    }
    ColumnData::Utf8 { offsets: o.into(), bytes: b.into() }
}

fn dictionary(c: &Column) -> Option<&Dictionary> {
    if let ColumnData::Dictionary { dictionary, .. } = c.data() { Some(dictionary) } else { None }
}

/// The aggregate that reads a scan through filters and projections only.
fn lowest_aggregate(n: &Node) -> Option<&Node> {
    let input = match n {
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
        | Node::Sort { input, .. } | Node::Limit { input, .. } => input,
        Node::Scan { .. } | Node::Join { .. } | Node::Union { .. } | Node::Window { .. } => return None,
    };
    lowest_aggregate(input).or_else(|| matches!(n, Node::Aggregate { .. }).then_some(n))
}

/// The table column that an expression over `input` passes on unchanged.
fn scanned(e: &Expr, input: &Node) -> Option<usize> {
    let Expr::Column(c) = e else { return None };
    match input {
        Node::Scan { columns, .. } => columns.get(*c).copied(),
        Node::Filter { input, .. } => scanned(e, input),
        Node::Project { exprs, input } => scanned(&exprs[*c].1, input),
        _ => None,
    }
}

fn replace(n: &Node, old: &Node, new: &Node) -> Node {
    if std::ptr::eq(n, old) {
        return new.clone();
    }
    let f = |n: &Node| Box::new(replace(n, old, new));
    match n {
        Node::Filter { predicate, input } => Node::Filter { predicate: predicate.clone(), input: f(input) },
        Node::Project { exprs, input } => Node::Project { exprs: exprs.clone(), input: f(input) },
        Node::Aggregate { keys, aggs, input } => {
            Node::Aggregate { keys: keys.clone(), aggs: aggs.clone(), input: f(input) }
        }
        Node::Sort { keys, input } => Node::Sort { keys: keys.clone(), input: f(input) },
        Node::Limit { count, skip, input } => Node::Limit { count: *count, skip: *skip, input: f(input) },
        Node::Scan { .. } | Node::Join { .. } | Node::Union { .. } | Node::Window { .. } => n.clone(),
    }
}

fn reads(e: &Expr, coded: &[Option<usize>]) -> bool {
    match e {
        Expr::Column(c) => coded[*c].is_some(),
        Expr::Literal(..) => false,
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => {
            reads(a, coded) || reads(b, coded)
        }
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) => reads(a, coded),
        // Whatever else there is, it is safe to assume that it reads them.
        _ => true,
    }
}

/// Which output columns hold codes, and of which table column. `None` if codes are used
/// for more than being passed on, grouped by or sorted by.
fn trace_codes(n: &Node, scan: &[Option<usize>]) -> Option<Vec<Option<usize>>> {
    let pass = |exprs: &[(String, Expr)], coded: &[Option<usize>]| {
        let one = |(_, e): &(String, Expr)| match e {
            Expr::Column(c) => Some(coded[*c]),
            e => (!reads(e, coded)).then_some(None),
        };
        exprs.iter().map(one).collect::<Option<Vec<_>>>()
    };
    match n {
        Node::Scan { .. } => Some(scan.to_vec()),
        Node::Sort { input, .. } | Node::Limit { input, .. } => trace_codes(input, scan),
        Node::Filter { predicate, input } => trace_codes(input, scan).filter(|c| !reads(predicate, c)),
        Node::Project { exprs, input } => pass(exprs, &trace_codes(input, scan)?),
        Node::Aggregate { keys, aggs, input } => {
            let coded = trace_codes(input, scan)?;
            if aggs.iter().filter_map(|a| a.arg.as_ref()).any(|e| reads(e, &coded)) {
                return None;
            }
            let mut out = pass(keys, &coded)?;
            out.resize(out.len() + aggs.len(), None);
            Some(out)
        }
        Node::Join { .. } | Node::Union { .. } | Node::Window { .. } => None,
    }
}
