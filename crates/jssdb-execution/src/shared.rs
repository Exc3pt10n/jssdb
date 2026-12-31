//! Parts of a plan that are computed once and used several times.

use crate::{Backend, Limits, execute_with};
use jssdb_jqir::{Node, Plan, ValidatedPlan, validate};
use jssdb_storage::{Database, Table};
use jssdb_types::{Cancel, Error, Result};

/// More rows than this are not kept, since nothing counts the memory they take.
const MAX_ROWS: usize = 1_000_000;

/// Compute `parts` of a plan. The rest is then a plan on a database that has them as tables. `None` if
/// that is no use: the plan as a whole then also gives the right error, if there is one.
pub fn share(plan: &ValidatedPlan, parts: &[Node], db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<Option<(ValidatedPlan, Database)>> {
    if parts.is_empty() || !plan.plan().recursions.is_empty() {
        return Ok(None);
    }
    plan.check_dependencies(db)?;
    match compute(plan, parts, db, backend, limits, cancel) {
        Err(e @ (Error::Cancelled | Error::DeadlineExceeded)) => Err(e),
        Err(_) => Ok(None),
        done => done,
    }
}

fn compute(plan: &ValidatedPlan, parts: &[Node], db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<Option<(ValidatedPlan, Database)>> {
    let (mut db, mut tables, mut scans) = (db.clone(), plan.plan().tables.clone(), Vec::new());
    for part in parts {
        let p = validate(Plan { root: part.clone(), ..plan.plan().clone() }, &db)?;
        let schema = p.output_schema().clone();
        let rows = execute_with(&p, &db, backend, limits, cancel)?.rows;
        if rows.len() > MAX_ROWS {
            return Ok(None);
        }
        let name = (0..).map(|i| format!("shared {i}")).find(|n| db.table(n).is_none()).expect("there are fewer tables");
        tables.push((name.clone(), schema.fingerprint()));
        scans.push(Node::Scan { table: name.clone(), columns: (0..schema.fields.len()).collect() });
        db.insert(name, Table::from_rows(schema.fields, &rows)?);
    }
    let root = replace(plan.root(), parts, &scans);
    Ok(Some((validate(Plan { tables, root, recursions: vec![] }, &db)?, db)))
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
