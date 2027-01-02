//! Parts of a plan that are computed once and used several times.

use crate::memory::{heap, rows_bytes, table_bytes};
use crate::{Backend, Limits, Prepared, collect, execute_with, reads_many};
use jssdb_jqir::{Node, Plan, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Room, Table};
use jssdb_types::{Cancel, Error, Result};

/// Compute `parts` of a plan. The rest is then a plan on a database that has them as tables. `None` if
/// that fails, also for lack of memory: the plan as a whole then gives the result or the right error.
pub fn share(plan: &ValidatedPlan, parts: &[Node], db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<Option<Prepared>> {
    if parts.is_empty() || !plan.plan().recursions.is_empty() {
        return Ok(None);
    }
    plan.check_dependencies(db)?;
    match compute(plan, parts, db, backend, limits, cancel) {
        Err(e @ (Error::Cancelled | Error::DeadlineExceeded)) => Err(e),
        Err(_) => Ok(None),
        Ok(p) => Ok(Some(p)),
    }
}

fn compute(plan: &ValidatedPlan, parts: &[Node], db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<Prepared> {
    let mut kept = 0;
    let (mut db, mut tables, mut scans) = (db.clone(), plan.plan().tables.clone(), Vec::new());
    for part in parts {
        let p = validate(Plan { root: part.clone(), ..plan.plan().clone() }, &db)?;
        let schema = p.output_schema().clone();
        let left = limits.less(kept)?;
        let table = match backend {
            // Column by column, which may take a quarter of the memory. The query has the rest.
            Backend::Vectorized(o) if reads_many(&p, &db) => {
                let room = Room { bytes: left.max_bytes / 4, dir: db.scratch() };
                let table = collect(&p, &db, o, left.less(room.bytes)?, room, cancel)?;
                if !table.columns().iter().all(Column::is_loaded) {
                    // Reading it twice from a file may take longer than computing it twice.
                    return Err(Error::ResourceLimit("a part is too large to be kept".into()));
                }
                table
            }
            _ => {
                let rows = execute_with(&p, &db, backend, left, cancel)?.rows;
                // For a moment there are both. No value takes more than 9 bytes, besides its text.
                let size: usize = rows.iter().flatten().map(|v| 9 + heap(v)).sum();
                limits.less(kept + rows_bytes(&rows) + size)?;
                Table::from_rows(schema.fields.clone(), &rows)?
            }
        };
        kept += table_bytes(&table);
        let name = (0..).map(|i| format!("shared {i}")).find(|n| db.table(n).is_none()).expect("there are fewer tables");
        tables.push((name.clone(), schema.fingerprint()));
        scans.push(Node::Scan { table: name.clone(), columns: (0..schema.fields.len()).collect() });
        db.insert(name, table);
    }
    let root = replace(plan.root(), parts, &scans);
    Ok(Prepared { plan: validate(Plan { tables, root, recursions: vec![] }, &db)?, db, limits: limits.less(kept)? })
}

fn replace(n: &Node, parts: &[Node], scans: &[Node]) -> Node {
    if let Some(i) = parts.iter().position(|p| p == n) {
        return scans[i].clone();
    }
    let mut n = n.clone();
    let one = |i: &mut Node| *i = replace(i, parts, scans);
    match &mut n {
        Node::Scan { .. } => {}
        Node::Join { left, right, .. } => [left, right].into_iter().for_each(|i| one(i)),
        Node::Union { inputs } => inputs.iter_mut().for_each(one),
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
        | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => one(input),
    }
    n
}
