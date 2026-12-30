//! The transaction of one connection, whatever protocol it speaks.
//!
//! A transaction works on its own version of the tables, which begins as the one that was current at
//! its first statement. Its changes are noted as positions in that first version. To commit, they are
//! carried over to the version that is then current, which is possible unless somebody else
//! has taken out one of the same rows.

use crate::tables::{self, Effect, Tables, Touched, Writer};
use crate::{Answer, Failure, Shared, stopped};
use jssdb_persist::{Change, Rows, count, remove_more, renumber};
use jssdb_sql::{Load, Loaded, Statement};
use jssdb_storage::Database;
use jssdb_types::Cancel;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Every statement stands for itself.
    Idle,
    Open,
    /// A statement of the transaction has failed. Only its end is accepted.
    Failed,
}

/// Dropping it rolls an open transaction back.
pub(crate) struct Session<'a> {
    shared: &'a Shared,
    state: State,
    read_only: bool,
    /// From the first statement of a transaction to its end.
    view: Option<View<'a>>,
}

struct View<'a> {
    tables: &'a Tables,
    /// The version it began with. The tables remember all later changes until this is dropped.
    version: u64,
    /// What the transaction sees.
    db: Arc<Database>,
    changed: BTreeMap<String, Changed>,
}

/// What a transaction has done to a table: it took out rows and added some behind the others.
struct Changed {
    /// Rows in the version it began with, and those of them that are gone.
    old_rows: u64,
    removed: Rows,
    /// How many rows its statements have inserted, updated and deleted.
    rows: usize,
}

impl Drop for View<'_> {
    fn drop(&mut self) {
        self.tables.release(self.version);
    }
}

fn no_transaction() -> Failure {
    Failure::new("transaction", "there is no open transaction")
}

fn no_definitions() -> Failure {
    Failure::new("transaction", "CREATE TABLE and DROP TABLE cannot be part of a transaction yet")
}

impl<'a> Session<'a> {
    pub fn new(shared: &'a Shared) -> Session<'a> {
        Session { shared, state: State::Idle, read_only: false, view: None }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The tables that the next statement sees.
    pub fn snapshot(&mut self) -> Arc<Database> {
        let tables = &self.shared.tables;
        if self.state() != State::Open {
            return tables.snapshot();
        }
        let view = self.view.get_or_insert_with(|| {
            let (version, db) = tables.hold();
            View { tables, version, db, changed: BTreeMap::new() }
        });
        view.db.clone()
    }

    /// Fails if the transaction has failed. To be called for each statement that does not end it.
    pub fn check(&self) -> Result<(), Failure> {
        match self.state {
            State::Failed => Err(Failure::new("aborted", "an earlier statement of this transaction failed; end it with ROLLBACK")),
            _ => Ok(()),
        }
    }

    /// To be called after any failure of a statement. An open transaction can then no longer be stored.
    pub fn fail(&mut self) {
        if self.state == State::Open {
            (self.state, self.view) = (State::Failed, None);
        }
    }

    pub fn begin(&mut self, read_only: bool) -> Result<(), Failure> {
        self.check()?;
        if self.state == State::Open {
            return Err(Failure::new("transaction", "a transaction is already open"));
        }
        (self.state, self.read_only) = (State::Open, read_only);
        Ok(())
    }

    pub fn rollback(&mut self) -> Result<(), Failure> {
        if self.state == State::Idle {
            return Err(no_transaction());
        }
        (self.state, self.view) = (State::Idle, None);
        Ok(())
    }

    /// Execute a statement that changes rows or tables. Outside a transaction it is stored at once.
    pub fn write(&mut self, statement: &Statement, cancel: &Cancel) -> Result<Answer, Failure> {
        self.check()?;
        match statement {
            Statement::Define(_) if self.state != State::Idle => return Err(no_definitions()),
            Statement::Define(d) => return tables::define(self.shared, d, cancel),
            Statement::Load(l) => return self.load(l, cancel),
            _ => {}
        }
        if self.state == State::Idle {
            return tables::write(self.shared, statement, cancel);
        }
        let writer = self.writer()?;
        let effect = tables::find(self.shared, writer, statement, &self.snapshot(), cancel)?;
        self.apply(effect, cancel)
    }

    fn load(&mut self, l: &Load, cancel: &Cancel) -> Result<Answer, Failure> {
        if self.state == State::Idle {
            return tables::load(self.shared, l, cancel);
        }
        if l.types().is_none() {
            return Err(no_definitions());
        }
        let (shared, writer) = (self.shared, self.writer()?);
        let _loading = writer.loading(cancel).map_err(|e| stopped(shared, e))?;
        let content = writer.read(shared, l, cancel)?;
        let placed = l.place(&self.snapshot(), content).map_err(|e| stopped(shared, e))?;
        let Loaded::Added(added) = placed else { unreachable!("the statement creates no table") };
        let rows = added.rows();
        self.apply(Effect { change: Change { table: l.table.clone(), removed: vec![], added }, rows, done: "loaded" }, cancel)
    }

    /// Fails if the transaction must not write.
    fn writer(&self) -> Result<&'a Writer, Failure> {
        let writer = self.shared.tables.writer()?;
        if self.read_only {
            return Err(Failure::new("read-only", "this transaction can only read"));
        }
        Ok(writer)
    }

    /// Make a change in the transaction's own version. Nobody else may hold that, or the table is copied.
    fn apply(&mut self, effect: Effect, cancel: &Cancel) -> Result<Answer, Failure> {
        let shared = self.shared;
        cancel.check().map_err(|e| stopped(shared, e))?;
        let view = self.view.as_mut().expect("made by snapshot");
        let failed = |e: jssdb_types::Error| Failure::new("execution", e.to_string());
        let rows = view.db.table(&effect.change.table).map_or(0, |t| t.rows() as u64);
        let Change { table, removed, added } = &effect.change;
        Arc::make_mut(&mut view.db).replace_rows(table, removed, added).map_err(failed)?;
        let new = || Changed { old_rows: rows, removed: vec![], rows: 0 };
        let changed = view.changed.entry(table.clone()).or_insert_with(new);
        // Rows that the transaction has added itself are simply gone.
        let old = changed.old_rows - count(&changed.removed);
        let removed: Rows =
            removed.iter().map(|r| r.start as u64..(r.end as u64).min(old)).filter(|r| r.start < r.end).collect();
        changed.removed = remove_more(&changed.removed, &removed);
        changed.rows += effect.rows;
        Ok(Answer::Changed { rows: effect.rows, done: effect.done })
    }

    /// Store all changes of the transaction and end it. After any error nothing is stored, except
    /// that after `storage` nobody knows. Returns how many rows its statements have changed.
    pub fn commit(&mut self, cancel: &Cancel) -> Result<usize, Failure> {
        let view = self.view.take();
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => return Err(no_transaction()),
            State::Failed => {
                let m = "nothing was stored, because an earlier statement of this transaction failed";
                return Err(Failure::new("aborted", m));
            }
            State::Open => {}
        }
        let Some(mut view) = view.filter(|v| !v.changed.is_empty()) else { return Ok(0) };
        let shared = self.shared;
        let writer = shared.tables.writer()?;
        let _turn = writer.turn(cancel).map_err(|e| stopped(shared, e))?;
        for later in view.tables.since(view.version) {
            for Touched { table, removed } in later.iter() {
                let Some(mine) = view.changed.get_mut(table) else { continue };
                match removed {
                    Some(theirs) if !overlap(&mine.removed, theirs) => mine.removed = renumber(&mine.removed, theirs),
                    _ => {
                        let m = format!("nothing was stored, because another client has changed the same rows of table '{table}' meanwhile; repeat the transaction");
                        return Err(Failure::new("conflict", m));
                    }
                }
            }
        }
        let mut changes = Vec::new();
        for (table, c) in &view.changed {
            let own = view.db.table(table).expect("changed by this transaction");
            // The rows it has added are behind the old ones. Carrying over changes no number of rows.
            let first = (c.old_rows - count(&c.removed)) as usize;
            let added = if first < own.rows() { own.select(std::slice::from_ref(&(first..own.rows()))) } else { own.select(&[]) };
            let added = added.map_err(|e| Failure::new("execution", e.to_string()))?;
            changes.push((Change { table: table.clone(), removed: tables::positions(&c.removed), added }, c.rows));
        }
        let rows = changes.iter().map(|(_, n)| n).sum();
        drop(view);
        cancel.check().map_err(|e| stopped(shared, e))?;
        tables::store(shared, writer, changes)?;
        Ok(rows)
    }
}

/// Whether two lists of ascending ranges have a row in common.
fn overlap(a: &[std::ops::Range<u64>], b: &[std::ops::Range<u64>]) -> bool {
    let (mut i, mut j) = (0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        if x.start < y.end && y.start < x.end {
            return true;
        }
        if x.end <= y.end { i += 1 } else { j += 1 }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::overlap;

    #[test]
    fn overlap_equals_comparing_single_rows() {
        let ranges = |bits: u32| (0..8u64).filter(|i| bits >> i & 1 == 1).map(|i| i..i + 1).collect::<Vec<_>>();
        let joined = |bits: u32| {
            let mut out: Vec<std::ops::Range<u64>> = vec![];
            for r in ranges(bits) {
                match out.last_mut() {
                    Some(l) if l.end == r.start => l.end = r.end,
                    _ => out.push(r),
                }
            }
            out
        };
        for a in 0..256 {
            for b in 0..256 {
                assert_eq!(overlap(&joined(a), &joined(b)), a & b != 0, "{a:b} {b:b}");
                assert_eq!(overlap(&ranges(a), &joined(b)), a & b != 0, "{a:b} {b:b}");
            }
        }
    }
}
