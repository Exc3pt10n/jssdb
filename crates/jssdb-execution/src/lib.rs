//! Query execution backends. Every backend accepts only `ValidatedPlan` and must
//! agree with the reference interpreter on results and on error class.
#![deny(unsafe_op_in_unsafe_fn)]

mod coded;
mod gate;
mod kernels;
mod memory;
mod recursion;
mod shared;
mod reference;
mod vectorized;
mod workers;

pub use gate::{Gate, Pass};
pub use recursion::{Prepared, recursions};
pub use shared::share;
pub use vectorized::{BATCH, SimdLevel, VectorOptions};
pub use workers::spread;

use jssdb_jqir::ValidatedPlan;
use jssdb_storage::{Database, Room, Table};
use jssdb_types::{Cancel, Error, Result, Schema, Value};
use std::time::Instant;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Upper bound on the memory that a query holds at any time, besides the tables and
    /// buffers of fixed size. While a large array grows, its old and new copy both count.
    pub max_bytes: usize,
}

impl Limits {
    /// What is left when the query already holds `bytes`.
    pub(crate) fn less(self, bytes: usize) -> Result<Limits> {
        let left = self.max_bytes.checked_sub(bytes);
        let error = || Error::ResourceLimit(format!("the query needs more than {} bytes of memory", self.max_bytes));
        left.map(|max_bytes| Limits { max_bytes }).ok_or_else(error)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_bytes: 2 << 30 }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Backend {
    /// Row-at-a-time tree walker: slow, simple, the correctness oracle.
    Reference,
    Vectorized(VectorOptions),
}

/// Rows are an unordered bag unless `ordered` is set.
#[derive(Clone, Debug)]
pub struct QueryResult {
    pub schema: Schema,
    pub rows: Vec<Vec<Value>>,
    pub ordered: bool,
}

pub fn row_cmp(a: &[Value], b: &[Value]) -> std::cmp::Ordering {
    a.iter()
        .zip(b)
        .map(|(x, y)| x.tiebreak_cmp(y))
        .find(|o| o.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

impl QueryResult {
    /// Semantic equality: bag comparison unless both results are ordered.
    pub fn same_as(&self, other: &QueryResult) -> bool {
        if self.schema != other.schema || self.ordered != other.ordered {
            return false;
        }
        if self.ordered {
            return self.rows == other.rows;
        }
        let sorted = |r: &QueryResult| {
            let mut v = r.rows.clone();
            v.sort_by(|a, b| row_cmp(a, b));
            v
        };
        sorted(self) == sorted(other)
    }
}

pub fn execute(
    plan: &ValidatedPlan,
    db: &Database,
    backend: Backend,
    limits: Limits,
) -> Result<QueryResult> {
    execute_with(plan, db, backend, limits, &Cancel::new())
}

/// The result as a table, in the order of the rows if it has one. There may be more rows than `limits` allow at once:
/// what does not fit into `room` goes to a temporary file, see `Spool`.
pub fn collect(
    plan: &ValidatedPlan,
    db: &Database,
    options: VectorOptions,
    limits: Limits,
    room: Room,
    cancel: &Cancel,
) -> Result<Table> {
    cancel.check()?;
    if let Some(p) = recursions(plan, db, Backend::Vectorized(options), limits, cancel)? {
        return collect(&p.plan, &p.db, options, p.limits, room, cancel);
    }
    plan.check_dependencies(db)?;
    let memory = memory::Memory::new(limits);
    let streamed = db.load_within(plan.root(), cancel)?;
    let (parts, spool) = vectorized::collect(plan, db, &streamed, &memory, options, room, cancel)?;
    spool.table(plan.output_schema().fields.clone(), parts, options.threads())
}

/// Whether a plan reads so many rows that its result is better gathered by `collect`, column by column, if it goes into a
/// table. For few rows, `execute` is as fast and can use any backend.
pub fn reads_many(plan: &ValidatedPlan, db: &Database) -> bool {
    plan.plan().tables.iter().filter_map(|(t, _)| db.table(t)).map(Table::rows).sum::<usize>() >= MANY
}

const MANY: usize = 1 << 16;

/// Like `execute`, but stops with an error soon after `cancel` fires. A query that
/// finishes first returns its result.
pub fn execute_with(
    plan: &ValidatedPlan,
    db: &Database,
    backend: Backend,
    limits: Limits,
    cancel: &Cancel,
) -> Result<QueryResult> {
    cancel.check()?;
    if let Some(p) = recursions(plan, db, backend, limits, cancel)? {
        return execute_with(&p.plan, &p.db, backend, p.limits, cancel);
    }
    plan.check_dependencies(db)?;
    let memory = memory::Memory::new(limits);
    let rows = match backend {
        Backend::Reference => {
            db.load_for(plan.root(), cancel)?;
            reference::run(plan.root(), db, &memory, cancel)?.0
        }
        Backend::Vectorized(o) => {
            let streamed = db.load_within(plan.root(), cancel)?;
            if streamed.is_empty() {
                let places = coded::prepare(plan.root(), db, o.threads(), &memory, cancel)?;
                let (coded, start) = (db.with_codes(&places), Instant::now());
                let rows = vectorized::run(plan, coded.as_ref().unwrap_or(db), &streamed, &memory, o, cancel)?;
                coded::columns(&places, db).for_each(|c| c.grouped_for(start.elapsed()));
                rows
            } else {
                vectorized::run(plan, db, &streamed, &memory, o, cancel)?
            }
        }
    };
    use jssdb_jqir::Node;
    let ordered = matches!(plan.root(), Node::Sort { .. } | Node::Limit { .. });
    Ok(QueryResult { schema: plan.output_schema().clone(), rows, ordered })
}

/// The order of two values by a key.
fn compare_by(k: &jssdb_jqir::SortKey, x: &Value, y: &Value) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    match (x.is_null(), y.is_null()) {
        (true, true) => Ordering::Equal,
        (true, false) if k.nulls_first => Ordering::Less,
        (true, false) => Ordering::Greater,
        (false, true) if k.nulls_first => Ordering::Greater,
        (false, true) => Ordering::Less,
        _ if k.descending => y.semantic_cmp(x),
        _ => x.semantic_cmp(y),
    }
}

/// Sort rows by the plan's keys, then by all columns ascending. The tie-break
/// makes ORDER BY + LIMIT independent of physical input order.
fn sort_rows(rows: &mut [Vec<Value>], keys: &[jssdb_jqir::SortKey]) {
    rows.sort_by(|a, b| {
        for k in keys {
            let o = compare_by(k, &a[k.column], &b[k.column]);
            if o.is_ne() {
                return o;
            }
        }
        row_cmp(a, b)
    });
}
