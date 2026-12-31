//! Runs plans on a given backend, rewritten if that can pay. What chooses the backend too is `jssdb-engine`.

use crate::{Statistics, repeated, rewrite};
use jssdb_execution::{Backend, Limits, QueryResult, execute_with, recursions, share};
use jssdb_jqir::{Node, ValidatedPlan};
use jssdb_storage::Database;
use jssdb_types::{Cancel, Error, Result};
use std::sync::{PoisonError, RwLock};

/// Smaller tables are read in less time than it takes to find a better way.
const MIN_ROWS: usize = 20_000;

/// Remembers what it learned about tables, by name. That only decides how fast a query is, so it may be
/// out of date or belong to a table of the same name in another database.
#[derive(Default)]
pub struct Planner {
    statistics: RwLock<Option<Statistics>>,
}

impl Planner {
    pub const fn new() -> Planner {
        Planner { statistics: RwLock::new(None) }
    }

    /// Like `execute_with` of `jssdb-execution`, which runs a plan as written.
    pub fn execute(&self, plan: &ValidatedPlan, db: &Database, backend: Backend, limits: Limits, cancel: &Cancel) -> Result<QueryResult> {
        self.run(plan, db, backend, limits, cancel, |plan, db, limits| execute_with(plan, db, backend, limits, cancel))
    }

    /// Give `run` a plan with the same result as `plan`, the database for it and what it may take of `limits`.
    /// If it takes too much memory, `run` is called again with a plan that may take less. `backend` computes
    /// what is needed before.
    pub fn run<T>(
        &self,
        plan: &ValidatedPlan,
        db: &Database,
        backend: Backend,
        limits: Limits,
        cancel: &Cancel,
        run: impl Fn(&ValidatedPlan, &Database, Limits) -> Result<T>,
    ) -> Result<T> {
        cancel.check()?;
        if !can_gain(plan, db) {
            return run(plan, db, limits);
        }
        plan.check_dependencies(db)?;
        if let Some(p) = recursions(plan, db, backend, limits, cancel)? {
            return self.run(&p.plan, &p.db, backend, p.limits, cancel, run);
        }
        let (better, parts) = self.improve(plan, db, cancel)?;
        if let Some(p) = share(&better, &parts, db, backend, limits, cancel)? {
            match run(&p.plan, &p.db, p.limits) {
                // Without what is kept there is more room.
                Err(Error::ResourceLimit(_)) => {}
                done => return done,
            }
        }
        match run(&better, db, limits) {
            // A wrong estimate may have put the larger input of a join into memory.
            Err(Error::ResourceLimit(_)) if better.plan() != plan.plan() => run(plan, db, limits),
            done => done,
        }
    }

    /// A faster plan with the same result, and parts that occur in it more than once.
    pub fn improve(&self, plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> Result<(ValidatedPlan, Vec<Node>)> {
        // Nothing is known about columns that are not loaded.
        db.load_within(plan.root(), cancel)?;
        let mut known = self.statistics.read().unwrap_or_else(PoisonError::into_inner);
        let missing = outdated(known.as_ref(), plan, db);
        if !missing.is_empty() {
            drop(known);
            let mut all = self.statistics.write().unwrap_or_else(PoisonError::into_inner);
            let s = all.get_or_insert_default();
            // Another query may have done it meanwhile.
            for name in outdated(Some(s), plan, db) {
                if let Some(t) = db.table(&name) {
                    s.collect(&name, t);
                }
            }
            drop(all);
            known = self.statistics.read().unwrap_or_else(PoisonError::into_inner);
        }
        let none = Statistics::default();
        let s = known.as_ref().unwrap_or(&none);
        let better = rewrite(plan, db, s);
        let parts = repeated(&better, db, s);
        Ok((better, parts))
    }
}

/// Tables that a plan reads and about which something is not known that could be.
fn outdated(s: Option<&Statistics>, plan: &ValidatedPlan, db: &Database) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    plan.root().each_scan(&mut |name, columns| {
        let Some(t) = db.table(name) else { return };
        let fits = s.and_then(|s| s.table(name)).is_some_and(|s| {
            s.schema_fingerprint == t.schema().fingerprint()
                && s.rows.abs_diff(t.rows()) <= s.rows / 10
                // Those without room stay unknown.
                && columns.iter().all(|c| s.columns[*c].known || !t.columns()[*c].is_loaded())
        });
        if !fits && !out.iter().any(|o| o == name) {
            out.push(name.to_string());
        }
    });
    out
}

/// Whether a plan reads a large table in a way that leaves something to improve.
fn can_gain(plan: &ValidatedPlan, db: &Database) -> bool {
    let p = plan.plan();
    let mut large = false;
    let mut look = |n: &Node| n.each_scan(&mut |table, _| large |= db.table(table).is_some_and(|t| t.rows() >= MIN_ROWS));
    look(&p.root);
    p.recursions.iter().for_each(|r| [&r.first, &r.step].into_iter().for_each(&mut look));
    large && (!p.recursions.is_empty() || !is_simple(&p.root))
}

/// Whether a plan reads one table and drops rows before anything else. The backend does that as well as it can.
fn is_simple(n: &Node) -> bool {
    match n {
        Node::Scan { .. } => true,
        Node::Join { .. } | Node::Union { .. } => false,
        Node::Filter { input, .. } => matches!(**input, Node::Scan { .. } | Node::Filter { .. }) && is_simple(input),
        Node::Project { input, .. }
        | Node::Aggregate { input, .. }
        | Node::Window { input, .. }
        | Node::Sort { input, .. }
        | Node::Limit { input, .. } => is_simple(input),
    }
}
