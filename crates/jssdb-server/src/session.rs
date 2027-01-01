//! The transaction of one connection, whatever protocol it speaks.
//!
//! A transaction works on its own version of the tables, which begins as the one that was current at
//! its first statement. Its changes are noted as positions in that first version. To commit, they are
//! carried over to the version that is then current, which is possible unless somebody else
//! has taken out one of the same rows.

use crate::tables::{self, Effect, Tables, Touched, Writer};
use crate::{Answer, Failure, Shared, stopped};
use jssdb_persist::{Change, Rows, count, remove_more, renumber};
use jssdb_jqir::Plan;
use jssdb_sql::{Define, Load, Loaded, Statement, Switches, check_foreign, check_views, concerned};
use jssdb_storage::{Database, Object, Table};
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
    savepoints: Vec<Savepoint>,
}

/// More would keep too many versions of the tables.
const MAX_SAVEPOINTS: usize = 1000;

/// What a `View` was at some time.
struct Savepoint {
    db: Arc<Database>,
    changed: BTreeMap<String, Changed>,
    defined: BTreeMap<String, usize>,
}

struct View<'a> {
    tables: &'a Tables,
    /// The version it began with. The tables remember all later changes until this is dropped.
    version: u64,
    /// What the transaction sees, except for rows in `Changed::pending`.
    db: Arc<Database>,
    changed: BTreeMap<String, Changed>,
    /// Tables and views it has created, replaced or dropped, and how many rows its statements have changed in them.
    /// They are stored as `db` has them, or not at all if it does not have them. None of them is in `changed`.
    defined: BTreeMap<String, usize>,
}

/// What a transaction has done to a table: it took out rows and added some behind the others.
#[derive(Clone)]
struct Changed {
    /// Rows in the version it began with, and those of them that are gone.
    old_rows: u64,
    removed: Rows,
    /// Rows it has inserted, but not read. Often nobody ever does, and then the table is not copied.
    pending: Option<Table>,
    /// How many rows its statements have inserted, updated and deleted.
    rows: usize,
}

impl View<'_> {
    /// Add the rows that wait for it to the tables that a statement reads.
    fn settle(&mut self, reads: impl Fn(&str) -> bool) -> Result<(), Failure> {
        for (table, c) in self.changed.iter_mut().filter(|(t, _)| reads(t)) {
            if let Some(rows) = c.pending.take() {
                Arc::make_mut(&mut self.db).replace_rows(table, &[], &rows).map_err(failed)?;
            }
        }
        Ok(())
    }
}

fn failed(e: jssdb_types::Error) -> Failure {
    Failure::new("execution", e.to_string())
}

impl Drop for View<'_> {
    fn drop(&mut self) {
        self.tables.release(self.version);
    }
}

fn no_transaction() -> Failure {
    Failure::new("transaction", "there is no open transaction")
}

impl<'a> Session<'a> {
    pub fn new(shared: &'a Shared) -> Session<'a> {
        Session { shared, state: State::Idle, read_only: false, view: None, savepoints: vec![] }
    }

    pub fn state(&self) -> State {
        self.state
    }

    /// The tables with which the next statement is compiled. Rows that the transaction has inserted may be
    /// missing, so a query runs on what `tables_for` returns.
    pub fn snapshot(&mut self) -> Arc<Database> {
        let tables = &self.shared.tables;
        if self.state() != State::Open {
            return tables.snapshot();
        }
        let view = self.view.get_or_insert_with(|| {
            let (version, db) = tables.hold();
            View { tables, version, db, changed: BTreeMap::new(), defined: BTreeMap::new() }
        });
        view.db.clone()
    }

    /// The tables on which a query runs that was compiled with `db`, a snapshot of this session. Outside a
    /// transaction these are the same, as others may have replaced a table since. Fails if the transaction has failed.
    pub fn tables_for(&mut self, db: Arc<Database>, plan: &Plan) -> Result<Arc<Database>, Failure> {
        self.check()?;
        let Some(view) = &mut self.view else { return Ok(db) };
        drop(db);
        view.settle(|t| plan.tables.iter().any(|(name, _)| name == t))?;
        Ok(view.db.clone())
    }

    /// Fails if the transaction has failed.
    pub fn check(&self) -> Result<(), Failure> {
        match self.state {
            State::Failed => Err(Failure::new("aborted", "an earlier statement of this transaction failed; end it with ROLLBACK")),
            _ => Ok(()),
        }
    }

    /// To be called after any failure of a statement. An open transaction can then no longer be stored, unless it
    /// goes back to a savepoint.
    pub fn fail(&mut self) {
        if self.state == State::Open {
            self.state = State::Failed;
            if self.savepoints.is_empty() {
                self.view = None;
            }
        }
    }

    /// Remember what the open transaction has done so far. Savepoints are counted from 0.
    pub fn savepoint(&mut self) -> Result<(), Failure> {
        self.check()?;
        if self.state == State::Idle {
            return Err(no_transaction());
        }
        if self.savepoints.len() >= MAX_SAVEPOINTS {
            return Err(Failure::new("limit", format!("more than {MAX_SAVEPOINTS} savepoints")));
        }
        let db = self.snapshot();
        let view = self.view.as_ref().expect("made by snapshot");
        self.savepoints.push(Savepoint { db, changed: view.changed.clone(), defined: view.defined.clone() });
        Ok(())
    }

    /// Undo everything since a savepoint, also a failure. It stays, and later ones are gone.
    pub fn rollback_to(&mut self, savepoint: usize) {
        self.savepoints.truncate(savepoint + 1);
        let s = self.savepoints.last().expect("there is this savepoint");
        let view = self.view.as_mut().expect("kept because there are savepoints");
        (view.db, view.changed, view.defined) = (s.db.clone(), s.changed.clone(), s.defined.clone());
        self.state = State::Open;
    }

    /// Forget a savepoint and all later ones, but not what was done since.
    pub fn release(&mut self, savepoint: usize) {
        self.savepoints.truncate(savepoint);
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
        self.savepoints.clear();
        Ok(())
    }

    /// Execute a statement that changes rows or tables. Outside a transaction it is stored at once.
    pub fn write(&mut self, statement: &Statement, cancel: &Cancel) -> Result<Answer, Failure> {
        self.check()?;
        match statement {
            Statement::Define(d) => return self.define(d, cancel),
            Statement::Load(l) => return self.load(l, cancel),
            _ => {}
        }
        if self.state == State::Idle {
            return tables::write(self.shared, statement, cancel);
        }
        let writer = self.writer()?;
        drop(self.snapshot());
        let view = self.view.as_mut().expect("made by snapshot");
        view.settle(|t| match statement {
            Statement::Insert(i) => i.reads(t),
            Statement::Change(c) => c.table == t,
            _ => true,
        })?;
        let effect = tables::find(self.shared, writer, statement, &view.db, cancel)?;
        self.apply(effect, cancel)
    }

    fn load(&mut self, l: &Load, cancel: &Cancel) -> Result<Answer, Failure> {
        if self.state == State::Idle {
            return tables::load(self.shared, l, cancel);
        }
        let (shared, writer) = (self.shared, self.writer()?);
        writer.refuse_damaged(&l.table)?;
        let _loading = writer.loading(cancel).map_err(|e| stopped(shared, e))?;
        if !l.is_needed(&self.snapshot()) {
            return Ok(Answer::Changed { rows: 0, done: "unchanged" });
        }
        let content = writer.read(shared, l, cancel)?;
        let placed = l.place(&self.snapshot(), content).map_err(|e| stopped(shared, e))?;
        let (table, done) = match placed {
            Loaded::Unchanged => return Ok(Answer::Changed { rows: 0, done: "unchanged" }),
            Loaded::Added(added) => {
                let rows = added.rows();
                let change = Change { table: l.table.clone(), removed: vec![], added };
                return self.apply(Effect { change, rows, done: "loaded" }, cancel);
            }
            Loaded::Created(t) => (t, "created"),
            Loaded::Replaced(t) => (t, "replaced"),
        };
        self.switch(vec![(l.table.clone(), Some(table.into()))], done, cancel)
    }

    fn define(&mut self, d: &Define, cancel: &Cancel) -> Result<Answer, Failure> {
        if self.state == State::Idle {
            return tables::define(self.shared, d, cancel);
        }
        self.writer()?.refuse_damaged(&d.name)?;
        drop(self.snapshot());
        let view = self.view.as_mut().expect("made by snapshot");
        // A table that refers to another one can be written anew with it.
        let any = view.db.tables().any(|(_, t)| t.rules().is_some_and(|r| !r.foreign.is_empty()));
        view.settle(|t| any || d.reads(t))?;
        let defined = tables::find_object(self.shared, d, &view.db, cancel)?;
        self.switch(defined.switches(&d.name), defined.done(), cancel)
    }

    /// Create, replace or drop tables and views in the transaction's own version.
    fn switch(&mut self, switches: Switches, done: &'static str, cancel: &Cancel) -> Result<Answer, Failure> {
        let shared = self.shared;
        cancel.check().map_err(|e| stopped(shared, e))?;
        let view = self.view.as_mut().expect("made by snapshot");
        let mut all = 0;
        for (name, object) in switches {
            let rows = object.as_ref().map_or(0, Object::rows);
            Arc::make_mut(&mut view.db).put(&name, object);
            // What it did to the old table does not matter any more.
            let before = view.changed.remove(&name).map_or(0, |c| c.rows);
            *view.defined.entry(name).or_insert(before) += rows;
            all += rows;
        }
        Ok(Answer::Changed { rows: all, done })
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
        let concerned = concerned(&view.db, &effect.change.table);
        if !concerned.is_empty() {
            view.settle(|t| concerned.iter().any(|c| c == t))?;
            tables::check(shared, shared.tables.writer()?, &view.db, &[&effect.change], cancel)?;
        }
        let rows = view.db.table(&effect.change.table).map_or(0, |t| t.rows() as u64);
        let Change { table, removed, added } = &effect.change;
        if removed.is_empty() && added.rows() == 0 {
            return Ok(Answer::Changed { rows: effect.rows, done: effect.done });
        }
        if let Some(n) = view.defined.get_mut(table) {
            Arc::make_mut(&mut view.db).replace_rows(table, removed, added).map_err(failed)?;
            *n += effect.rows;
            return Ok(Answer::Changed { rows: effect.rows, done: effect.done });
        }
        let new = || Changed { old_rows: rows, removed: vec![], pending: None, rows: 0 };
        let changed = view.changed.entry(table.clone()).or_insert_with(new);
        changed.rows += effect.rows;
        if removed.is_empty() {
            match &mut changed.pending {
                Some(p) => p.append(added).map_err(failed)?,
                None => changed.pending = Some(added.clone()),
            }
            return Ok(Answer::Changed { rows: effect.rows, done: effect.done });
        }
        Arc::make_mut(&mut view.db).replace_rows(table, removed, added).map_err(failed)?;
        // Rows that the transaction has added itself are simply gone.
        let old = changed.old_rows - count(&changed.removed);
        let removed: Rows =
            removed.iter().map(|r| r.start as u64..(r.end as u64).min(old)).filter(|r| r.start < r.end).collect();
        changed.removed = remove_more(&changed.removed, &removed);
        Ok(Answer::Changed { rows: effect.rows, done: effect.done })
    }

    /// Store all changes of the transaction and end it. After any error nothing is stored, except
    /// that after `storage` nobody knows. Returns how many rows its statements have changed.
    pub fn commit(&mut self, cancel: &Cancel) -> Result<usize, Failure> {
        let view = self.view.take();
        self.savepoints.clear();
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Idle => return Err(no_transaction()),
            State::Failed => {
                let m = "nothing was stored, because an earlier statement of this transaction failed";
                return Err(Failure::new("aborted", m));
            }
            State::Open => {}
        }
        let Some(mut view) = view.filter(|v| !v.changed.is_empty() || !v.defined.is_empty()) else { return Ok(0) };
        let shared = self.shared;
        let writer = shared.tables.writer()?;
        let _turn = writer.turn(cancel).map_err(|e| stopped(shared, e))?;
        let conflict = |what: &str, table: &str| {
            let m = format!("nothing was stored, because another client has changed {what} '{table}' meanwhile; repeat the transaction");
            Err(Failure::new("conflict", m))
        };
        let later = view.tables.since(view.version);
        let is_alone = later.is_empty();
        for later in later {
            for Touched { table, removed } in later.iter() {
                // The new content may come from the old one, and so miss what the others did.
                if view.defined.contains_key(table) {
                    return conflict("table", table);
                }
                let Some(mine) = view.changed.get_mut(table) else { continue };
                match removed {
                    Some(theirs) if !overlap(&mine.removed, theirs) => mine.removed = renumber(&mine.removed, theirs),
                    _ => return conflict("the same rows of table", table),
                }
            }
        }
        let mut changes = Vec::new();
        for (table, c) in &view.changed {
            let own = view.db.table(table).expect("changed by this transaction");
            // The rows it has added are behind the old ones. Carrying over changes no number of rows.
            let first = (c.old_rows - count(&c.removed)) as usize;
            let added = if first < own.rows() { own.select(std::slice::from_ref(&(first..own.rows()))) } else { own.select(&[]) };
            let mut added = added.map_err(failed)?;
            if let Some(p) = &c.pending {
                added.append(p).map_err(failed)?;
            }
            changes.push((Change { table: table.clone(), removed: tables::positions(&c.removed), added }, c.rows));
        }
        let rows = changes.iter().map(|(_, n)| n).chain(view.defined.values()).sum();
        let now = shared.tables.snapshot();
        let switches = view.defined.keys().map(|n| (n.clone(), view.db.object(n)));
        // One that it has created and dropped again never was there.
        let switches: Vec<_> = switches.filter(|(n, t)| t.is_some() || now.object(n).is_some()).collect();
        // Others may have created a view meanwhile that needs what is dropped here, or dropped what a new view needs.
        if !switches.is_empty() {
            let broken = |e| Failure::new("conflict", format!("nothing was stored, because of what another client has changed meanwhile: {e}"));
            check_views(&now, &switches).map_err(broken)?;
        }
        // Each statement was checked with what this transaction sees, which is all there is if nobody else has written.
        if !is_alone {
            recheck(shared, writer, &now, &changes, &switches, cancel).map_err(|e| match e.code {
                "execution" => Failure::new("conflict", format!("nothing was stored, because of what another client has changed meanwhile: {}", e.message)),
                _ => e,
            })?;
        }
        drop((view, now));
        cancel.check().map_err(|e| stopped(shared, e))?;
        tables::store(shared, writer, changes, switches)?;
        Ok(rows)
    }
}

/// Check the rules of tables for everything that a transaction stores, with what others have stored since it began.
fn recheck(shared: &Shared, w: &Writer, now: &Database, changes: &[(Change, usize)], switches: &Switches, cancel: &Cancel) -> Result<(), Failure> {
    let mut db = now.clone();
    switches.iter().for_each(|(n, o)| db.put(n, o.clone()));
    let changes: Vec<&Change> = changes.iter().map(|c| &c.0).collect();
    tables::check(shared, w, &db, &changes, cancel)?;
    // Of a new table it is not known which rows are new.
    let new: Vec<_> = switches.iter().map(|(n, _)| n).filter(|n| !concerned(&db, n).is_empty()).collect();
    if new.is_empty() {
        return Ok(());
    }
    for c in changes {
        db.replace_rows(&c.table, &c.removed, &c.added).map_err(failed)?;
    }
    new.into_iter().try_for_each(|n| tables::asked(shared, w, cancel, |run| check_foreign(&db, n, run)))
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
