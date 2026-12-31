//! Tables that a plan computes by itself, see `Recursion`.

use crate::memory::{Memory, rows_bytes, table_bytes};
use crate::{Backend, Limits, execute_with, row_cmp};
use jssdb_jqir::{Node, Plan, ValidatedPlan, validate};
use jssdb_storage::{Database, Table};
use jssdb_types::{Cancel, Error, Result, Value, canonical_f64};
use std::cmp::Ordering;
use std::collections::BTreeSet;

/// No tree is that deep, but relations in a circle never end.
const MAX_ROUNDS: usize = 10_000;

struct Row(Vec<Value>);

impl Ord for Row {
    fn cmp(&self, other: &Self) -> Ordering {
        row_cmp(&self.0, &other.0)
    }
}
impl PartialOrd for Row {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for Row {}

/// A plan on a database that has parts of the original one as tables.
pub struct Prepared {
    pub plan: ValidatedPlan,
    pub db: Database,
    /// What these tables leave of the memory that the query may take.
    pub limits: Limits,
}

/// Compute the recursive tables of a plan. The rest of the plan is then an ordinary one on a database
/// that has them. `None` if there are none.
pub fn recursions(plan: &ValidatedPlan, db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<Option<Prepared>> {
    if plan.plan().recursions.is_empty() {
        return Ok(None);
    }
    plan.check_dependencies(db)?;
    let (mut db, mut tables) = (db.clone(), plan.plan().tables.clone());
    let mut kept = 0;
    for r in &plan.plan().recursions {
        let part = |root: &Node, tables: &[(String, u64)], db: &Database| {
            validate(Plan { tables: tables.to_vec(), recursions: vec![], root: root.clone() }, db)
        };
        let first = part(&r.first, &tables, &db)?;
        let mut schema = first.output_schema().clone();
        schema.fields.iter_mut().for_each(|f| f.nullable = true);
        tables.push((r.name.clone(), schema.fingerprint()));
        let memory = Memory::new(limits.less(kept)?);
        let mut held = memory.nothing();
        let mut seen: BTreeSet<Row> = BTreeSet::new();
        let mut all: Vec<Vec<Value>> = Vec::new();
        let mut new = execute_with(&first, &db, backend, limits.less(kept)?, cancel)?.rows;
        let mut step = None;
        for round in 0.. {
            new.iter_mut().flatten().for_each(|v| if let Value::Float64(x) = v { *x = canonical_f64(*x) });
            if r.distinct {
                new.retain(|row| seen.insert(Row(row.clone())));
            }
            let copies = if r.distinct { 3 } else { 2 };
            held.add(copies * rows_bytes(&new))?;
            if new.is_empty() {
                break;
            }
            if round == MAX_ROUNDS {
                let m = format!("the recursion did not end after {MAX_ROUNDS} rounds. Rows that refer to each other in a circle never do, unless UNION in place of UNION ALL drops repeated rows");
                return Err(Error::ResourceLimit(m));
            }
            db.insert(r.name.clone(), Table::from_rows(schema.fields.clone(), &new)?);
            all.append(&mut new);
            let step = match &mut step {
                Some(step) => step,
                none => none.insert(part(&r.step, &tables, &db)?),
            };
            new = execute_with(step, &db, backend, limits.less(kept + held.bytes())?, cancel)?.rows;
        }
        let table = Table::from_rows(schema.fields, &all)?;
        kept += table_bytes(&table);
        db.insert(r.name.clone(), table);
    }
    let root = plan.plan().root.clone();
    Ok(Some(Prepared { plan: validate(Plan { tables, recursions: vec![], root }, &db)?, db, limits: limits.less(kept)? }))
}
