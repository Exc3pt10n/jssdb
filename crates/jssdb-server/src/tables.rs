//! The tables that are served. A query keeps the version it started with. Writes take turns, each
//! makes the next version, and nobody sees it before it is durable.

use crate::{Answer, Failure, Runner, Shared, stopped};
use jssdb_execution::Gate;
use jssdb_jqir::ValidatedPlan;
use jssdb_persist::{Error, Store};
use jssdb_sql::{Define, Defined, Statement};
use jssdb_storage::{Database, Table};
use jssdb_types::Cancel;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

/// Told after each change what the tables are now, which one was changed and how many rows were
/// added, deleted or updated. A new table has its number of rows, and one that was dropped is gone. The client gets its answer afterwards.
pub type Listener = Box<dyn Fn(&Database, &str, usize) + Send + Sync>;

/// Lets clients change the tables of a store.
pub struct Writes {
    pub store: Store,
    /// Executes the queries of `INSERT`, `DELETE` and `UPDATE`. They may read pieces of a table
    /// under its name, with other columns, so what is known about the table does not apply.
    pub run: Runner,
    pub changed: Listener,
    /// A checkpoint is made once the log has this many bytes, and at least half as many as
    /// the checkpoint would write. `None`: never.
    pub checkpoint_at: Option<u64>,
    /// Told about a checkpoint that failed. Unless the store says that it failed as a whole, writing goes on.
    pub checkpoint_failed: Box<dyn Fn(&Error) + Send + Sync>,
}

pub(crate) struct Tables {
    current: Mutex<Arc<Database>>,
    writer: Option<Writer>,
}

struct Writer {
    /// Held from reading the old rows to publishing the new ones, so no write is based on
    /// rows that another one has replaced.
    turn: Gate,
    /// `None` once the server has stopped.
    store: Mutex<Option<Store>>,
    run: Runner,
    changed: Listener,
    checkpoint_at: Option<u64>,
    checkpoint_failed: Box<dyn Fn(&Error) + Send + Sync>,
    /// After a failed checkpoint, the size of the log at which the next one is tried.
    retry_at: AtomicU64,
    /// Wakes the thread that makes checkpoints. `None` once it is to end.
    wake: Mutex<Option<Sender<()>>>,
    /// For that thread to take.
    woken: Mutex<Option<Receiver<()>>>,
    /// Ends its waiting for a turn.
    stop: Cancel,
}

impl Writer {
    fn is_due(&self, store: &Store) -> bool {
        let log = store.log_bytes();
        // Comparing with the work keeps small changes of a large table from rewriting it all the time.
        self.checkpoint_at.is_some_and(|at| log >= at.max(1) && log >= self.retry_at.load(Ordering::Relaxed))
            && !store.has_failed()
            && log >= store.checkpoint_bytes() / 2
    }

    /// Queries go on meanwhile, since the tables in memory stay as they are. Writes wait.
    fn checkpoint(&self) {
        let Ok(_turn) = self.turn.enter(&self.stop) else { return };
        let mut store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(store) = store.as_mut().filter(|s| self.is_due(s)) else { return };
        let done = catch_unwind(AssertUnwindSafe(|| store.checkpoint()));
        if let Err(e) = done.unwrap_or_else(|_| Err(Error::Io("the checkpoint crashed".into()))) {
            self.retry_at.store(store.log_bytes().saturating_mul(2), Ordering::Relaxed);
            (self.checkpoint_failed)(&e);
        }
    }
}

/// What a statement does to its table.
struct Effect {
    table: String,
    removed: Vec<Range<usize>>,
    added: Table,
    rows: usize,
    done: &'static str,
}

impl Tables {
    pub fn fixed(db: Arc<Database>) -> Tables {
        Tables { current: Mutex::new(db), writer: None }
    }

    pub fn stored(w: Writes) -> Tables {
        let current = Mutex::new(Arc::new(w.store.database().clone()));
        let store = Mutex::new(Some(w.store));
        let (wake, woken) = channel();
        let writer = Writer {
            turn: Gate::new(1),
            store,
            run: w.run,
            changed: w.changed,
            checkpoint_at: w.checkpoint_at,
            checkpoint_failed: w.checkpoint_failed,
            retry_at: AtomicU64::new(0),
            wake: Mutex::new(Some(wake)),
            woken: Mutex::new(Some(woken)),
            stop: Cancel::new(),
        };
        Tables { current, writer: Some(writer) }
    }

    fn writer(&self) -> Result<&Writer, Failure> {
        let m = "this server does not allow statements that change something";
        self.writer.as_ref().ok_or_else(|| Failure::new("read-only", m))
    }

    /// Make checkpoints when writes ask for them, until `stop_checkpoints`.
    pub fn make_checkpoints(&self) {
        let Some(w) = &self.writer else { return };
        let Some(woken) = w.woken.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        // The log may be large from the start.
        w.checkpoint();
        while woken.recv().is_ok() {
            w.checkpoint();
        }
    }

    /// One that is being made is finished.
    pub fn stop_checkpoints(&self) {
        if let Some(w) = &self.writer {
            w.stop.cancel();
            w.wake.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }

    /// Let queries see a new version, which must be durable.
    fn publish(&self, db: Arc<Database>) {
        *self.current.lock().unwrap_or_else(PoisonError::into_inner) = db;
    }

    /// The tables as they are now. Later writes do not change this version.
    pub fn snapshot(&self) -> Arc<Database> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Close the store, so that others can open it.
    pub fn close(&self) {
        if let Some(w) = &self.writer {
            w.store.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }
}

/// Why nothing, or perhaps nothing, was stored.
fn failure(e: Error, store: &Store) -> Failure {
    match e {
        Error::Rejected(m) => Failure::new("execution", m),
        Error::Failed => {
            let m = "nothing was changed, because an earlier write failed; restart the server to write again";
            Failure::new("read-only", m)
        }
        e if !store.has_failed() => Failure::new("storage", format!("{e}; nothing was changed, and writing goes on")),
        e => {
            let m = format!("{e}; only a restart of the server shows whether the change was stored, until then nothing can be written");
            Failure::new("storage", m)
        }
    }
}

/// Create, replace or drop a table. Any error but `storage` means that nothing was changed.
pub(crate) fn define(shared: &Shared, d: &Define, cancel: &Cancel) -> Result<Answer, Failure> {
    let w = shared.tables.writer()?;
    let _turn = w.turn.enter(cancel).map_err(|e| stopped(shared, e))?;
    let lock = || w.store.lock().unwrap_or_else(PoisonError::into_inner);
    // It is not among the tables of the snapshot, so the statement would take it for missing.
    if lock().as_ref().is_some_and(|s| s.damaged().iter().any(|t| t.table == d.table)) {
        let m = format!("table '{}' is damaged; first use 'jssdb recover' or 'jssdb drop' while the server is stopped", d.table);
        return Err(Failure::new("execution", m));
    }
    let db = shared.tables.snapshot();
    // Unlike the other statements that write, this one reads only whole tables, so it runs like any query.
    let defined = shared.gate.run(cancel, |running, token| {
        d.prepare(&db, |p, db| (shared.run)(p, db, running, token).map(|r| r.rows))
    });
    let defined = defined.map_err(|e| stopped(shared, e))?;
    drop(db);
    let (table, done) = match defined {
        Defined::Unchanged => return Ok(Answer::Changed { rows: 0, done: "unchanged" }),
        Defined::Dropped => (None, "dropped"),
        Defined::Created(t) => (Some(t), "created"),
        Defined::Replaced(t) => (Some(t), "replaced"),
    };
    let rows = table.as_ref().map_or(0, Table::rows);
    // The last chance to stop. From here on it is done exactly once.
    cancel.check().map_err(|e| stopped(shared, e))?;
    let mut store = lock();
    let store = store.as_mut().ok_or_else(|| Failure::new("shutdown", "the server is shutting down"))?;
    let stored = catch_unwind(AssertUnwindSafe(|| store.switch_tables(vec![(d.table.clone(), table)])));
    stored.unwrap_or_else(|_| Err(Error::Io("storing crashed".into()))).map_err(|e| failure(e, store))?;
    let now = Arc::new(store.database().clone());
    shared.tables.publish(now.clone());
    // Stored, so whatever happens here must not look like a failure.
    let _ = catch_unwind(AssertUnwindSafe(|| (w.changed)(&now, &d.table, rows)));
    Ok(Answer::Changed { rows, done })
}

/// Execute a statement that changes the rows of a table. Any error but `storage` means that nothing was changed.
pub(crate) fn write(shared: &Shared, statement: &Statement, cancel: &Cancel) -> Result<Answer, Failure> {
    let w = shared.tables.writer()?;
    let _turn = w.turn.enter(cancel).map_err(|e| stopped(shared, e))?;
    let db = shared.tables.snapshot();
    // This part may be tried and repeated, as it only computes the rows.
    let effect = shared.gate.run(cancel, |running, token| {
        let run = |p: &ValidatedPlan, db: &Database| (w.run)(p, db, running, token).map(|r| r.rows);
        prepare(statement, &db, run)
    });
    let effect = effect.map_err(|e| stopped(shared, e))?;
    drop(db);
    // The last chance to stop. From here on it is done exactly once.
    cancel.check().map_err(|e| stopped(shared, e))?;
    let mut store = w.store.lock().unwrap_or_else(PoisonError::into_inner);
    let store = store.as_mut().ok_or_else(|| Failure::new("shutdown", "the server is shutting down"))?;
    let stored = catch_unwind(AssertUnwindSafe(|| store.replace_rows(&effect.table, &effect.removed, &effect.added)));
    stored.unwrap_or_else(|_| Err(Error::Io("storing crashed".into()))).map_err(|e| failure(e, store))?;
    if w.is_due(store) && let Some(wake) = &*w.wake.lock().unwrap_or_else(PoisonError::into_inner) {
        let _ = wake.send(());
    }
    let now = Arc::new(store.database().clone());
    shared.tables.publish(now.clone());
    if effect.rows > 0 {
        // The change is stored, so whatever happens here must not look like a failure.
        let _ = catch_unwind(AssertUnwindSafe(|| (w.changed)(&now, &effect.table, effect.rows)));
    }
    Ok(Answer::Changed { rows: effect.rows, done: effect.done })
}

fn prepare(
    statement: &Statement,
    db: &Database,
    run: impl FnMut(&ValidatedPlan, &Database) -> jssdb_types::Result<Vec<Vec<jssdb_types::Value>>>,
) -> jssdb_types::Result<Effect> {
    let gone = |table: &str| jssdb_types::Error::Validation(format!("no table '{table}'"));
    match statement {
        Statement::Insert(i) => {
            let added = i.prepare(db, run)?;
            Ok(Effect { table: i.table.clone(), removed: vec![], rows: added.rows(), added, done: "inserted" })
        }
        Statement::Change(c) => {
            let new = c.prepare(db.table(&c.table).ok_or_else(|| gone(&c.table))?, run)?;
            let done = if c.columns.is_empty() { "deleted" } else { "updated" };
            Ok(Effect { table: c.table.clone(), rows: new.rows(), removed: new.removed, added: new.added, done })
        }
        Statement::Query(_) | Statement::Define(_) => {
            Err(jssdb_types::Error::Validation("this changes no rows".into()))
        }
    }
}
