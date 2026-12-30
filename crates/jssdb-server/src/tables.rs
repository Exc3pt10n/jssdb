//! The tables that are served. A query keeps the version it started with. Writes take turns, each
//! makes the next version, and nobody sees it before it is durable.

use crate::{Answer, Failure, Runner, Shared, stopped};
use jssdb_execution::Gate;
use jssdb_jqir::ValidatedPlan;
use jssdb_persist::{Error, Store};
use jssdb_sql::Statement;
use jssdb_storage::{Database, Table};
use jssdb_types::Cancel;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, PoisonError};

/// Told after each change what the tables are now, which one was changed and how many rows were
/// added, deleted or updated. The client gets its answer afterwards.
pub type Listener = Box<dyn Fn(&Database, &str, usize) + Send + Sync>;

/// Lets clients change the tables of a store.
pub struct Writes {
    pub store: Store,
    /// Executes the queries of `INSERT`, `DELETE` and `UPDATE`. They may read pieces of a table
    /// under its name, with other columns, so what is known about the table does not apply.
    pub run: Runner,
    pub changed: Listener,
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
        Tables { current, writer: Some(Writer { turn: Gate::new(1), store, run: w.run, changed: w.changed }) }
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

/// Execute a statement that changes a table. Any error but `storage` means that nothing was changed.
pub(crate) fn write(shared: &Shared, statement: &Statement, cancel: &Cancel) -> Result<Answer, Failure> {
    let Some(w) = &shared.tables.writer else {
        return Err(Failure::new("read-only", "this server does not allow INSERT, DELETE and UPDATE"));
    };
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
    stored.unwrap_or_else(|_| Err(Error::Io("storing crashed".into()))).map_err(|e| match e {
        Error::Rejected(m) => Failure::new("execution", m),
        Error::Failed => {
            let m = "nothing was changed, because an earlier write failed; restart the server to write again";
            Failure::new("read-only", m)
        }
        e => {
            let m = format!("{e}; only a restart of the server shows whether the change was stored, until then nothing can be written");
            Failure::new("storage", m)
        }
    })?;
    let now = Arc::new(store.database().clone());
    *shared.tables.current.lock().unwrap_or_else(PoisonError::into_inner) = now.clone();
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
        Statement::Query(_) => Err(jssdb_types::Error::Validation("a query changes nothing".into())),
    }
}
