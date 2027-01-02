//! Runs plans on a given backend, rewritten if that can pay. What chooses the backend too is `jssdb-engine`.

use crate::sums::has_averages;
use crate::{Statistics, repeated, rewrite};
use jssdb_execution::{Backend, Limits, QueryResult, execute_with, recursions, share};
use jssdb_jqir::{Node, ValidatedPlan};
use jssdb_storage::Database;
use jssdb_types::{Cancel, Error, Result};
use std::collections::BTreeMap;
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
            if !(reads_much(plan, db) && plan.plan().recursions.is_empty() && has_averages(plan.root())) {
                return run(plan, db, limits);
            }
            // How large the sums get is known only of columns that are loaded. Nothing else here needs statistics.
            db.load_within(plan.root(), cancel)?;
            return run(&rewrite(plan, db, &Statistics::default()), db, limits);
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
        // The statistics of columns that are loaded are better.
        db.load_within(plan.root(), cancel)?;
        let known = self.statistics.read().unwrap_or_else(PoisonError::into_inner);
        let missing = outdated(known.as_ref(), plan, db);
        let improve = |s: &Statistics| {
            let better = rewrite(plan, db, s);
            let parts = repeated(&better, db, s);
            Ok((better, parts))
        };
        if missing.is_empty() {
            return improve(known.as_ref().unwrap_or(&Statistics::default()));
        }
        // Others need not wait while something is read. Two queries may read the same.
        let mut names = Vec::new();
        plan.root().each_scan(&mut |name, _| names.push(name.to_string()));
        let mut own = known.as_ref().map(|k| k.only(&names)).unwrap_or_default();
        drop(known);
        for (name, columns) in &missing {
            if let Some(t) = db.table(name) {
                own.collect_for(name, t, columns, cancel)?;
            }
        }
        let better = improve(&own);
        self.statistics.write().unwrap_or_else(PoisonError::into_inner).get_or_insert_default().learn(own);
        better
    }
}

/// Tables that a plan reads and about which something is not known, with the columns that it reads.
fn outdated(s: Option<&Statistics>, plan: &ValidatedPlan, db: &Database) -> Vec<(String, Vec<usize>)> {
    let mut out: BTreeMap<String, (Vec<usize>, bool)> = BTreeMap::new();
    plan.root().each_scan(&mut |name, columns| {
        let Some(t) = db.table(name) else { return };
        let fits = s.and_then(|s| s.table(name)).is_some_and(|s| {
            s.schema_fingerprint == t.schema().fingerprint()
                && s.rows.abs_diff(t.rows()) <= s.rows / 10
                && columns.iter().all(|c| s.columns[*c].known || s.columns[*c].unreadable && !t.columns()[*c].is_loaded())
        });
        let (all, missing) = out.entry(name.into()).or_default();
        all.extend(columns);
        *missing |= !fits;
    });
    out.into_iter().filter(|(_, (_, missing))| *missing).map(|(name, (columns, _))| (name, columns)).collect()
}

/// Whether a plan reads a large table in a way that leaves something to improve.
fn can_gain(plan: &ValidatedPlan, db: &Database) -> bool {
    let p = plan.plan();
    (!p.recursions.is_empty() || !is_simple(&p.root)) && reads_much(plan, db)
}

fn reads_much(plan: &ValidatedPlan, db: &Database) -> bool {
    let p = plan.plan();
    let mut large = false;
    let mut look = |n: &Node| n.each_scan(&mut |table, _| large |= db.table(table).is_some_and(|t| t.rows() >= MIN_ROWS));
    look(&p.root);
    p.recursions.iter().for_each(|r| [&r.first, &r.step].into_iter().for_each(&mut look));
    large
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
