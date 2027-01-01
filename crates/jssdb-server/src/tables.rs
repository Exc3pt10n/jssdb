//! The tables that are served. A query keeps the version it started with. Writes take turns, each
//! makes the next version, and nobody sees it before it is durable.

use crate::files::{Files, read_file};
use crate::{Answer, Failure, Runner, Shared, stopped};
use jssdb_execution::{Backend, Gate, VectorOptions};
use jssdb_jqir::ValidatedPlan;
use jssdb_persist::{Change, Error, Rows, Store};
use jssdb_sql::{Content, Delta, Define, Defined, Load, Loaded, Statement, Switches, check_changes, concerned};
use jssdb_storage::{Database, Object, Table};
use jssdb_types::Cancel;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
    /// The directory with the files that clients can load, and so read. `None`: they can load none.
    pub files: Option<PathBuf>,
}

pub(crate) struct Tables {
    current: Mutex<Current>,
    writer: Option<Writer>,
}

/// The current version, and what open transactions need to know about the way to it.
struct Current {
    db: Arc<Database>,
    version: u64,
    /// How many transactions began with which version.
    held: BTreeMap<u64, usize>,
    /// What led to the latest versions, the last of them to `version`. Goes back to the oldest one held.
    history: VecDeque<Arc<Vec<Touched>>>,
}

/// What a new version did to a table.
pub(crate) struct Touched {
    pub table: String,
    /// The rows taken out, as positions in the version before. Others were only added at the end.
    /// `None` if the table or view was created, replaced or dropped.
    pub removed: Option<Rows>,
}

pub(crate) struct Writer {
    /// Held from reading the old rows to publishing the new ones, so no write is based on
    /// rows that another one has replaced.
    turn: Gate,
    /// `None` once the server has stopped.
    store: Mutex<Option<Store>>,
    run: Runner,
    changed: Listener,
    files: Option<Files>,
    /// Files are loaded one after the other. Each uses all cores, and nothing limits its memory.
    loading: Gate,
    checkpoint_at: Option<u64>,
    /// Held while a checkpoint is made. Who waits for it must not have the writers' turn, which its end needs.
    folding: Gate,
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

impl Current {
    fn new(db: Arc<Database>) -> Mutex<Current> {
        Mutex::new(Current { db, version: 0, held: BTreeMap::new(), history: VecDeque::new() })
    }

    /// Drop the history that no transaction needs.
    fn forget(&mut self) {
        let needed = self.held.first_key_value().map_or(0, |(oldest, _)| (self.version - oldest) as usize);
        let extra = self.history.len() - needed;
        self.history.drain(..extra);
    }
}

/// What may be written during a checkpoint, unless the log may be larger anyway. It stays in memory until the end.
const MAX_MEANWHILE: u64 = 16 << 20;

impl Writer {
    /// Wait until no other write is under way, and until the checkpoint is over if very much was written since it began.
    pub fn turn(&self, cancel: &Cancel) -> jssdb_types::Result<impl Drop + use<'_>> {
        loop {
            let turn = self.turn.enter(cancel)?;
            let most = self.checkpoint_at.unwrap_or(0).max(MAX_MEANWHILE);
            if self.store().as_ref().is_none_or(|s| s.bytes_since_checkpoint() <= most) {
                return Ok(turn);
            }
            drop(turn);
            drop(self.folding.enter(cancel)?);
        }
    }

    fn store(&self) -> MutexGuard<'_, Option<Store>> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait until no other file is being loaded.
    pub fn loading(&self, cancel: &Cancel) -> jssdb_types::Result<impl Drop + use<'_>> {
        self.loading.enter(cancel)
    }

    /// Read the file of a statement.
    pub fn read(&self, shared: &Shared, l: &Load, cancel: &Cancel) -> Result<Table, Failure> {
        let Some(files) = &self.files else {
            return Err(Failure::new("file", "this server has no directory for files, so it cannot load any"));
        };
        let db = shared.tables.snapshot();
        let table = files.open(&l.file.path).and_then(|f| read_file(f, l, db.loading_room(), cancel));
        table.map_err(|e| match e {
            jssdb_types::Error::Storage(m) => Failure::new("file", m),
            e => stopped(shared, e),
        })
    }

    /// A damaged table is not among those that statements see, so they would take it for missing.
    pub fn refuse_damaged(&self, table: &str) -> Result<(), Failure> {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        if store.as_ref().is_some_and(|s| s.damaged().iter().any(|t| t.table == table)) {
            let m = format!("table '{table}' is damaged; first use 'jssdb recover' or 'jssdb drop' while the server is stopped");
            return Err(Failure::new("execution", m));
        }
        Ok(())
    }

    fn is_due(&self, store: &Store) -> bool {
        let log = store.log_bytes();
        // Comparing with the work keeps small changes of a large table from rewriting it all the time.
        self.checkpoint_at.is_some_and(|at| log >= at.max(1) && log >= self.retry_at.load(Ordering::Relaxed))
            && !store.has_failed()
            && (log >= store.checkpoint_bytes() / 2 || store.is_log_too_large())
    }

    /// Queries and writes go on while the files are written. Writes wait while the store changes over to them.
    fn checkpoint(&self, shown: &Tables) {
        let Ok(_folding) = self.folding.enter(&self.stop) else { return };
        let begun = {
            let Ok(_turn) = self.turn.enter(&self.stop) else { return };
            let mut store = self.store();
            let Some(store) = store.as_mut().filter(|s| self.is_due(s)) else { return };
            store.begin_checkpoint()
        };
        let crashed = |_| Err(Error::Io("the checkpoint crashed".into()));
        let done = begun.and_then(|c| {
            let Some(mut c) = c else { return Ok(()) };
            catch_unwind(AssertUnwindSafe(|| c.write())).unwrap_or_else(crashed)?;
            // Not even the end of the server stops this. Then no write takes long any more.
            let _turn = self.turn.enter(&Cancel::new()).map_err(|e| Error::Io(e.to_string()))?;
            let mut store = self.store();
            let Some(store) = store.as_mut() else { return Ok(()) };
            let done = catch_unwind(AssertUnwindSafe(|| store.finish_checkpoint(c))).unwrap_or_else(crashed);
            // The same rows, but what was only in memory before can now be read again.
            shown.replace(store);
            done
        });
        if let Err(e) = done {
            let log = self.store().as_ref().map_or(0, Store::log_bytes);
            self.retry_at.store(log.saturating_mul(2), Ordering::Relaxed);
            (self.checkpoint_failed)(&e);
        } else {
            self.retry_at.store(0, Ordering::Relaxed);
        }
    }
}

/// What a statement does to its table.
pub(crate) struct Effect {
    pub change: Change,
    pub rows: usize,
    pub done: &'static str,
}

pub(crate) fn positions(rows: &[Range<u64>]) -> Vec<Range<usize>> {
    rows.iter().map(|r| r.start as usize..r.end as usize).collect()
}

impl Tables {
    pub fn fixed(db: Arc<Database>) -> Tables {
        Tables { current: Current::new(db), writer: None }
    }

    /// Fails if the directory for files does not exist.
    pub fn stored(w: Writes) -> io::Result<Tables> {
        let files = w.files.as_deref().map(Files::new).transpose()?;
        let current = Current::new(Arc::new(w.store.database().clone()));
        let store = Mutex::new(Some(w.store));
        let (wake, woken) = channel();
        let writer = Writer {
            turn: Gate::new(1),
            store,
            run: w.run,
            changed: w.changed,
            files,
            loading: Gate::new(1),
            checkpoint_at: w.checkpoint_at,
            folding: Gate::new(1),
            checkpoint_failed: w.checkpoint_failed,
            retry_at: AtomicU64::new(0),
            wake: Mutex::new(Some(wake)),
            woken: Mutex::new(Some(woken)),
            stop: Cancel::new(),
        };
        Ok(Tables { current, writer: Some(writer) })
    }

    /// Make checkpoints when writes ask for them, until `stop_checkpoints`.
    pub fn make_checkpoints(&self) {
        let Some(w) = &self.writer else { return };
        let Some(woken) = w.woken.lock().unwrap_or_else(PoisonError::into_inner).take() else { return };
        // The log may be large from the start.
        w.checkpoint(self);
        while woken.recv().is_ok() {
            w.checkpoint(self);
            // Writing the table files anew took a lot of it.
            jssdb_hardware::give_back_memory();
        }
    }

    /// One that is being made is finished.
    pub fn stop_checkpoints(&self) {
        if let Some(w) = &self.writer {
            w.stop.cancel();
            w.wake.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }

    pub fn writable(&self) -> bool {
        self.writer.is_some()
    }

    /// The tables as they are now. Later writes do not change this version.
    pub fn snapshot(&self) -> Arc<Database> {
        self.current().db.clone()
    }

    fn current(&self) -> MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The current tables with the number of their version. All later changes are remembered until
    /// that number is given to `release`.
    pub fn hold(&self) -> (u64, Arc<Database>) {
        let mut c = self.current();
        let version = c.version;
        *c.held.entry(version).or_default() += 1;
        (version, c.db.clone())
    }

    pub fn release(&self, version: u64) {
        let mut c = self.current();
        if let Some(n) = c.held.get_mut(&version) {
            *n -= 1;
            if *n == 0 {
                c.held.remove(&version);
            }
        }
        c.forget();
    }

    /// What happened after a version that is held, in order.
    pub fn since(&self, version: u64) -> Vec<Arc<Vec<Touched>>> {
        let c = self.current();
        let n = (c.version - version) as usize;
        c.history.iter().skip(c.history.len() - n).cloned().collect()
    }

    /// Let everybody see a new version. Only for who has the writers' turn.
    pub fn publish(&self, db: Arc<Database>, touched: Vec<Touched>) {
        let mut c = self.current();
        let old = std::mem::replace(&mut c.db, db);
        c.version += 1;
        c.history.push_back(Arc::new(touched));
        c.forget();
        drop(c);
        // This may free a large table, so nobody should wait for it.
        drop(old);
    }

    /// Show the tables of the store, which must have the same rows as the current version. Its number stays, because
    /// nothing has changed for transactions. While the caller has the store, nobody publishes another version.
    fn replace(&self, store: &Store) {
        let new = Arc::new(store.database().clone());
        let old = std::mem::replace(&mut self.current().db, new);
        drop(old);
    }

    /// Give back columns that were read from files, if they take more than `limit` bytes. Queries keep what they use.
    pub fn trim(&self, limit: usize) {
        if self.snapshot().releasable_bytes() <= limit {
            return;
        }
        let Some(w) = &self.writer else {
            let mut c = self.current();
            let mut db = (*c.db).clone();
            db.release(limit);
            let old = std::mem::replace(&mut c.db, Arc::new(db));
            drop(c);
            drop(old);
            return;
        };
        // During a write, the next query can do it.
        let Ok(mut store) = w.store.try_lock() else { return };
        if let Some(store) = store.as_mut() && store.release(limit) {
            self.replace(store);
        }
    }

    /// Fails if this server only reads.
    pub fn writer(&self) -> Result<&Writer, Failure> {
        let refused = || Failure::new("read-only", "this server does not allow statements that change something");
        self.writer.as_ref().ok_or_else(refused)
    }

    /// Close the store, so that others can open it.
    pub fn close(&self) {
        if let Some(w) = &self.writer {
            w.store.lock().unwrap_or_else(PoisonError::into_inner).take();
        }
    }
}

/// Execute a statement that changes a table, and store the change. Any error but `storage` means that
/// nothing was changed.
pub(crate) fn write(shared: &Shared, statement: &Statement, cancel: &Cancel) -> Result<Answer, Failure> {
    let w = shared.tables.writer()?;
    let _turn = w.turn(cancel).map_err(|e| stopped(shared, e))?;
    let db = shared.tables.snapshot();
    let Effect { change, rows, done } = find(shared, w, statement, &db, cancel)?;
    check(shared, w, &db, &[&change], cancel)?;
    drop(db);
    // The last chance to stop. From here on it is done exactly once.
    cancel.check().map_err(|e| stopped(shared, e))?;
    store(shared, w, vec![(change, rows)], vec![])?;
    Ok(Answer::Changed { rows, done })
}

/// Create, replace or drop a table or view, and store that. Any error means that nothing was changed, except that
/// after `storage` it may be unknown.
pub(crate) fn define(shared: &Shared, d: &Define, cancel: &Cancel) -> Result<Answer, Failure> {
    let w = shared.tables.writer()?;
    let _turn = w.turn(cancel).map_err(|e| stopped(shared, e))?;
    w.refuse_damaged(&d.name)?;
    let defined = find_object(shared, d, &shared.tables.snapshot(), cancel)?;
    let (switches, done) = (defined.switches(&d.name), defined.done());
    if switches.is_empty() {
        return Ok(Answer::Changed { rows: 0, done });
    }
    let rows = switches.iter().flat_map(|(_, o)| o).map(Object::rows).sum();
    // The last chance to stop. From here on it is done exactly once.
    cancel.check().map_err(|e| stopped(shared, e))?;
    store(shared, w, vec![], switches)?;
    Ok(Answer::Changed { rows, done })
}

/// Load a file into a table, and store that. Others can write while the file is read. Any error means that
/// nothing was changed, except that after `storage` it may be unknown.
pub(crate) fn load(shared: &Shared, l: &Load, cancel: &Cancel) -> Result<Answer, Failure> {
    let w = shared.tables.writer()?;
    w.refuse_damaged(&l.table)?;
    let _loading = w.loading(cancel).map_err(|e| stopped(shared, e))?;
    if !l.is_needed(&shared.tables.snapshot()) {
        return Ok(Answer::Changed { rows: 0, done: "unchanged" });
    }
    let content = w.read(shared, l, cancel)?;
    let rows = content.rows();
    let _turn = w.turn(cancel).map_err(|e| stopped(shared, e))?;
    let db = shared.tables.snapshot();
    let placed = l.place(&db, content).map_err(|e| stopped(shared, e))?;
    if let Loaded::Added(added) = &placed {
        check(shared, w, &db, &[&Change { table: l.table.clone(), removed: vec![], added: added.clone() }], cancel)?;
    }
    drop(db);
    // The last chance to stop. From here on it is done exactly once.
    cancel.check().map_err(|e| stopped(shared, e))?;
    let (table, done) = match placed {
        Loaded::Unchanged => return Ok(Answer::Changed { rows: 0, done: "unchanged" }),
        Loaded::Added(added) => {
            store(shared, w, vec![(Change { table: l.table.clone(), removed: vec![], added }, rows)], vec![])?;
            return Ok(Answer::Changed { rows, done: "loaded" });
        }
        Loaded::Created(t) => (t, "created"),
        Loaded::Replaced(t) => (t, "replaced"),
    };
    store(shared, w, vec![], vec![(l.table.clone(), Some(table.into()))])?;
    Ok(Answer::Changed { rows, done })
}

/// The result of a query for a table. If it is too large to have all rows at once, columns that are partly on disk.
fn rows(shared: &Shared, run: &Runner, p: &ValidatedPlan, db: &Database, running: usize, cancel: &Cancel) -> jssdb_types::Result<Content> {
    match run(p, db, running, cancel) {
        Err(jssdb_types::Error::ResourceLimit(_)) => {
            let (o, limits) = (VectorOptions::default().split(running), shared.options.limits);
            let table = shared.planner.run(p, db, Backend::Vectorized(o), limits, cancel, |p, db, limits| {
                jssdb_execution::collect(p, db, o, limits, db.loading_room(), cancel)
            });
            table.map(Content::Columns)
        }
        r => r.map(|r| r.rows.into()),
    }
}

/// Compute what a statement does to a table or view of `db`. This may be tried and repeated. Unlike the other
/// statements that write, this one reads only whole tables, so it runs like any query.
pub(crate) fn find_object(shared: &Shared, d: &Define, db: &Database, cancel: &Cancel) -> Result<Defined, Failure> {
    let defined = shared.gate.run(cancel, |running, token| {
        d.prepare(db, |p, db| rows(shared, &shared.run, p, db, running, token))
    });
    shared.tables.trim(shared.options.cache_bytes);
    defined.map_err(|e| stopped(shared, e))
}

/// Compute what a statement does to `db`. This may be tried and repeated.
pub(crate) fn find(shared: &Shared, w: &Writer, s: &Statement, db: &Database, cancel: &Cancel) -> Result<Effect, Failure> {
    let effect = shared.gate.run(cancel, |running, token| {
        prepare(s, db, token, |p: &ValidatedPlan, db: &Database| rows(shared, &w.run, p, db, running, token))
    });
    shared.tables.trim(shared.options.cache_bytes);
    effect.map_err(|e| stopped(shared, e))
}

/// Fails if changes of rows, which are not in `db` yet, break a rule of a table.
pub(crate) fn check(shared: &Shared, w: &Writer, db: &Database, changes: &[&Change], cancel: &Cancel) -> Result<(), Failure> {
    if changes.iter().all(|c| concerned(db, &c.table).is_empty()) {
        return Ok(());
    }
    let deltas: Vec<_> = changes.iter().map(|c| Delta { table: &c.table, removed: &c.removed, added: &c.added }).collect();
    asked(shared, w, cancel, |run| check_changes(db, &deltas, run))
}

/// Let `f` run queries like those of a statement that writes.
pub(crate) fn asked(
    shared: &Shared,
    w: &Writer,
    cancel: &Cancel,
    f: impl Fn(&mut dyn FnMut(&ValidatedPlan, &Database) -> jssdb_types::Result<Content>) -> jssdb_types::Result<()>,
) -> Result<(), Failure> {
    let done = shared.gate.run(cancel, |running, token| f(&mut |p, db| rows(shared, &w.run, p, db, running, token)));
    shared.tables.trim(shared.options.cache_bytes);
    done.map_err(|e| stopped(shared, e))
}

/// Change rows of the current version, each with the number of rows that its statements have changed, and
/// create or replace other tables and views, or drop those with `None`. That all becomes durable, or nothing, and then
/// everybody sees it. The caller has the writers' turn.
pub(crate) fn store(
    shared: &Shared,
    w: &Writer,
    changes: Vec<(Change, usize)>,
    switches: Switches,
) -> Result<(), Failure> {
    let (changes, rows): (Vec<_>, Vec<_>) = changes.into_iter().unzip();
    let changed = changes.iter().zip(rows).filter(|(_, n)| *n > 0).map(|(c, n)| (c.table.clone(), n));
    let switched = switches.iter().map(|(n, t)| (n.clone(), t.as_ref().map_or(0, Object::rows)));
    let tell: Vec<_> = changed.chain(switched).collect();
    let removed = |c: &Change| c.removed.iter().map(|r| r.start as u64..r.end as u64).collect();
    // Who changed nothing should not be in anybody's way.
    let any = changes.iter().filter(|c| !c.removed.is_empty() || c.added.rows() > 0);
    let changed = any.map(|c| Touched { table: c.table.clone(), removed: Some(removed(c)) });
    let switched = switches.iter().map(|(n, _)| Touched { table: n.clone(), removed: None });
    let touched = changed.chain(switched).collect();

    let mut store = w.store.lock().unwrap_or_else(PoisonError::into_inner);
    let store = store.as_mut().ok_or_else(|| Failure::new("shutdown", "the server is shutting down"))?;
    let stored = catch_unwind(AssertUnwindSafe(|| store.commit_with(&changes, switches)));
    stored.unwrap_or_else(|_| Err(Error::Io("storing crashed".into()))).map_err(|e| failure(e, store))?;
    if w.is_due(store) && let Some(wake) = &*w.wake.lock().unwrap_or_else(PoisonError::into_inner) {
        let _ = wake.send(());
    }
    let now = Arc::new(store.database().clone());
    shared.tables.publish(now.clone(), touched);
    for (table, rows) in tell {
        // The change is stored, so whatever happens here must not look like a failure.
        let _ = catch_unwind(AssertUnwindSafe(|| (w.changed)(&now, &table, rows)));
    }
    Ok(())
}

/// Why a store has refused a write or failed.
fn failure(e: Error, store: &Store) -> Failure {
    match e {
        Error::Rejected(m) => Failure::new("execution", m),
        Error::Failed => {
            let m = "nothing was changed, because an earlier write failed and cannot be undone yet; make room if the disk is full, the next write tries again";
            Failure::new("read-only", m)
        }
        e if !store.has_failed() => Failure::new("storage", format!("{e}; nothing was changed, and writing goes on")),
        e => {
            let m = format!("{e}; the change cannot be undone yet, so it may be there after a restart; make room if the disk is full, the next write tries again");
            Failure::new("storage", m)
        }
    }
}

fn prepare(
    statement: &Statement,
    db: &Database,
    cancel: &Cancel,
    mut run: impl FnMut(&ValidatedPlan, &Database) -> jssdb_types::Result<Content>,
) -> jssdb_types::Result<Effect> {
    let gone = |table: &str| jssdb_types::Error::Validation(format!("no table '{table}'"));
    match statement {
        Statement::Insert(i) => {
            let added = i.prepare(db, run)?;
            let rows = added.rows();
            Ok(Effect { change: Change { table: i.table.clone(), removed: vec![], added }, rows, done: "inserted" })
        }
        Statement::Change(c) => {
            db.load_some(&c.table, &c.needs(), cancel)?;
            let run = |p: &ValidatedPlan, db: &Database| run(p, db)?.into_rows();
            let new = c.prepare_in(db.table(&c.table).ok_or_else(|| gone(&c.table))?, db.loading_room(), run)?;
            let done = if c.columns.is_empty() { "deleted" } else { "updated" };
            let rows = new.rows();
            Ok(Effect { change: Change { table: c.table.clone(), removed: new.removed, added: new.added }, rows, done })
        }
        _ => Err(jssdb_types::Error::Validation("this statement changes no table".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_goes_back_to_the_oldest_version_held() {
        let t = Tables::fixed(Arc::default());
        let publish = |table: &str| t.publish(Arc::default(), vec![Touched { table: table.into(), removed: None }]);
        let since = |v| t.since(v).iter().map(|c| c[0].table.clone()).collect::<String>();
        let len = || t.current().history.len();
        publish("a");
        assert_eq!(len(), 0, "nobody needs it");
        let (first, _) = t.hold();
        let (again, _) = t.hold();
        publish("b");
        let (second, _) = t.hold();
        publish("c");
        publish("d");
        assert_eq!((since(first), since(second)), ("bcd".into(), "cd".into()));
        t.release(first);
        assert_eq!((since(again), len()), ("bcd".into(), 3));
        t.release(again);
        assert_eq!((since(second), len()), ("cd".into(), 2));
        let (last, _) = t.hold();
        t.release(second);
        assert_eq!((since(last), len()), (String::new(), 0));
        t.release(last);
    }
}
