//! Durable tables: a directory with one file per table, a manifest and a
//! write-ahead log for added and removed rows. `docs/storage-design.md` states what is
//! guaranteed after a crash and what is not.
#![forbid(unsafe_code)]

mod change;
mod checkpoint;
mod dir;
mod file;
mod format;
mod log;
mod manifest;
mod blocks;
mod narrow;
mod pack;
mod piece;
mod recover;
mod snapshot;
mod survey;

pub use change::renumber;
pub use checkpoint::Checkpoint;
pub use dir::{Dir, DirFile, ReadAt};
pub use jssdb_storage::{Rows, remove_more};
#[doc(hidden)]
pub use format::crc32c;
pub use recover::{Recovered, count};
pub use snapshot::{Part, Snapshot};
pub use survey::{LogSurvey, Survey};

use file::TableFile;
use jssdb_storage::{Column, Database, LoadError, ONE_ROW, Object, Table};
use jssdb_types::Value;
use change::Progress;
use checkpoint::Folding;
use log::Log;
use manifest::{Entry, Manifest, PART_HEAD, log_file, table_file};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, Weak};

/// Version of the log and of the oldest manifests. See `Manifest::version`.
pub const VERSION: u32 = 1;
/// Where a database of format version 1 is kept, inside its own directory, once a build has written a later one, and where
/// one of version 2 is.
pub const KEPT_VERSIONS: [&str; 2] = ["format-1", "format-2"];
const MANIFEST: &str = "MANIFEST";
const MANIFEST_TMP: &str = "MANIFEST.tmp";
/// Has the same content as `MANIFEST`. Opening never uses it, only recovering does.
const MANIFEST_COPY: &str = "MANIFEST.copy";
const LOCK: &str = "LOCK";

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The operating system reported a failure. If a write operation returns this, nothing was changed, unless
    /// `Store::has_failed` says that it could not be taken back. Then it may be there after reopening.
    Io(String),
    /// The same as `Io`, because there is no room left on the disk, or no more that this account may use.
    Full(String),
    /// The files break a rule of the format.
    Corrupt(String),
    /// The files have a format version this build does not know.
    Version(u32),
    /// Another store has the directory open.
    Locked,
    /// The request was invalid and changed nothing.
    Rejected(String),
    /// An earlier write failed and could not be taken back yet, for example because the disk is full. Reading still
    /// works. Later writes try again; otherwise reopen to write again.
    Failed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(m) => write!(f, "I/O error: {m}"),
            Error::Full(m) => write!(f, "the disk is full: {m}"),
            Error::Corrupt(m) => write!(f, "damaged database: {m}"),
            Error::Version(v) => write!(f, "unsupported storage format version {v}"),
            Error::Locked => f.write_str("the database is open elsewhere"),
            Error::Rejected(m) => f.write_str(m),
            Error::Failed => f.write_str("an earlier write failed and cannot be taken back yet; make room if the disk is full, or reopen the database"),
        }
    }
}
impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Error::Corrupt(e.to_string()),
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Error::Full(e.to_string()),
            _ => Error::Io(e.to_string()),
        }
    }
}
impl From<LoadError> for Error {
    fn from(e: LoadError) -> Error {
        if e.damaged { Error::Corrupt(e.message) } else { Error::Io(e.message) }
    }
}
impl From<Error> for jssdb_types::Error {
    fn from(e: Error) -> Self {
        jssdb_types::Error::Storage(e.to_string())
    }
}
pub type Result<T> = std::result::Result<T, Error>;

/// What opening found in the log.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Entries found in the log, each of one `append`, `replace_rows` or commit.
    pub replayed: usize,
    /// Bytes of an unfinished entry that were removed.
    pub discarded_bytes: u64,
    /// The log carried the mark that its last entry was complete. Without it
    /// the last run was probably interrupted; it can also mean that somebody
    /// cut the end of the log off, which cannot be told apart.
    pub sealed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TableState {
    Intact,
    /// The file is missing or breaks a rule of the format.
    Damaged(String),
    /// The system could not read the file. That may pass, so it proves nothing.
    Unreadable(String),
}

/// What the manifest, the log and a check of the file say about one table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableReport {
    pub table: String,
    pub file: String,
    /// Rows the file should hold.
    pub rows: u64,
    /// Further rows that are in the log.
    pub logged_rows: u64,
    /// Rows of the file or the log that the log takes out again.
    pub removed_rows: u64,
    pub state: TableState,
}

/// What `Store::check` found.
#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub tables: Vec<TableReport>,
    /// What opening would do with the log. If the log is damaged, `logged_rows`
    /// and `removed_rows` are 0 everywhere.
    pub log: Result<Recovery>,
    /// Whether `MANIFEST.copy` is there and up to date. If not, opening renews
    /// it, but until then damage to `MANIFEST` could not be repaired.
    pub manifest_copy: bool,
}

impl Check {
    /// Whether `Store::open` would accept these files.
    pub fn is_intact(&self) -> bool {
        self.log.is_ok() && self.tables.iter().all(|t| t.state == TableState::Intact)
    }
}

/// A change up to this size always goes to the log.
const SMALL_LOG: usize = 16 << 20;
/// A change from this size on makes a new table file if that has few other rows. The log takes rows as they are and is soon
/// folded into such a file anyway, which is packed, so this writes much less.
const WHOLE_FILE: usize = 64 << 20;

/// What a commit does to one table.
#[derive(Clone, Debug)]
pub struct Change {
    pub table: String,
    /// Rows to take out: ascending ranges that are not empty and do not overlap.
    pub removed: Vec<Range<usize>>,
    /// Rows to add at the end.
    pub added: Table,
}

/// A `Change` of whatever holds its parts.
type RowChange<'a> = (&'a str, &'a [Range<usize>], &'a Table);

/// A log entry of a damaged table.
struct Kept {
    /// The table's file.
    id: u64,
    payload: Vec<u8>,
    /// What it takes in the log.
    bytes: u64,
}

impl Kept {
    /// One that is, or will be, no part of a group.
    fn alone(id: u64, payload: Vec<u8>) -> Kept {
        Kept { id, bytes: (log::HEAD + payload.len()) as u64, payload }
    }
}

/// An open database directory. Columns of large tables are read when somebody needs them, see `Column::load`.
pub struct Store {
    /// Shared with a checkpoint that is being written.
    dir: Arc<dyn Dir>,
    manifest: Manifest,
    log: Log,
    /// Tables with entries in the log, and how many.
    logged: BTreeMap<String, u64>,
    /// Tables of the manifest that are not in `db`.
    damaged: Vec<TableReport>,
    /// Log entries of damaged tables. A checkpoint copies them, since they may be
    /// all that is left of the table.
    kept: Vec<Kept>,
    db: Database,
    recovery: Recovery,
    state: State,
    /// Files whose content was not checked when they were opened.
    unchecked: Vec<Weak<TableFile>>,
    folding: Option<Folding>,
}

/// Whether a store can write.
enum State {
    Working,
    /// A write failed, and the files may contain it. This takes it back.
    Undo(Undo),
    /// A write broke off in between, so nobody knows what is in memory.
    Broken,
}

/// What a failed write may have left in the files. Memory is as it was before.
struct Undo {
    /// The end of the log, or otherwise the manifest.
    in_log: bool,
    /// Files that only the failed manifest names.
    files: Vec<String>,
}

/// Open a file that must exist, so its absence is damage.
fn read_existing(dir: &dyn Dir, name: &str) -> Result<(Box<dyn io::Read>, u64)> {
    dir.read(name).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::Corrupt("the file is missing".into()),
        _ => e.into(),
    })
}

/// Like `read_existing`, for reading parts of the file.
fn open_existing(dir: &dyn Dir, name: &str) -> Result<(Box<dyn ReadAt>, u64)> {
    dir.open_to_read(name).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => Error::Corrupt("the file is missing".into()),
        _ => e.into(),
    })
}

/// Whether we may have created a file of this name.
fn is_ours(name: &str) -> bool {
    let id = |prefix, suffix| {
        let id = name.strip_prefix(prefix).and_then(|n: &str| n.strip_suffix(suffix));
        id.is_some_and(|id: &str| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
    };
    name == MANIFEST_TMP || id("table-", ".dat") || id("log-", ".wal")
}

fn within(file: &str, e: Error) -> Error {
    match e {
        Error::Corrupt(m) => Error::Corrupt(format!("{file}: {m}")),
        Error::Io(m) => Error::Io(format!("{file}: {m}")),
        Error::Full(m) => Error::Full(format!("{file}: {m}")),
        e => e,
    }
}

/// Whether there is no database yet. Fails if something else is there.
fn is_new(names: &[String]) -> Result<bool> {
    if names.iter().any(|n| n == MANIFEST) {
        return Ok(false);
    }
    // A first start that was interrupted leaves only these.
    let known = [LOCK, MANIFEST_TMP, &log_file(1)];
    match names.iter().find(|n| !known.contains(&n.as_str())) {
        Some(n) => format::corrupt(format!("no {MANIFEST}, but the directory contains '{n}'")),
        None => Ok(true),
    }
}

/// No tables yet. Queries load half as much as fits the memory, and read the rest in pieces.
fn empty() -> Database {
    let mut db = Database::default();
    db.set_room(jssdb_hardware::memory().map_or(usize::MAX, |b| usize::try_from(b / 2).unwrap_or(usize::MAX)));
    db
}

struct Loaded {
    db: Database,
    /// One for each table.
    tables: Vec<TableReport>,
    unchecked: Vec<Weak<TableFile>>,
}

/// Open every table file. The database gets the intact ones. Without `check`, damage inside a large
/// one is only found when the columns concerned are loaded. Changes no file.
fn load_tables(dir: &dyn Dir, manifest: &Manifest, check: bool) -> Result<Loaded> {
    let (mut db, mut tables, mut unchecked) = (empty(), Vec::new(), Vec::new());
    for (name, entry) in &manifest.tables {
        let state = match file::open(dir, name, entry, check) {
            Ok((table, file)) => {
                db.insert(name, table);
                unchecked.extend(file.filter(|_| !check).map(|f| Arc::downgrade(&f)));
                TableState::Intact
            }
            Err(Error::Corrupt(m)) => TableState::Damaged(m),
            Err(Error::Io(m)) => TableState::Unreadable(m),
            Err(e) => return Err(e),
        };
        let (table, file) = (name.clone(), table_file(entry.id));
        tables.push(TableReport { table, file, rows: entry.rows, logged_rows: 0, removed_rows: 0, state });
    }
    for (name, v) in &manifest.views {
        db.put(name, Some(Object::View(v.clone())));
    }
    Ok(Loaded { db, tables, unchecked })
}

struct Replay {
    bytes: Vec<u8>,
    scan: log::Scan,
    logged: BTreeMap<String, u64>,
    kept: Vec<Kept>,
}

/// Apply the log to `db`. Entries of tables that are not there are checked as
/// well, and kept. Changes no file.
fn load_log(dir: &dyn Dir, manifest: &Manifest, db: &mut Database, reports: &mut [TableReport]) -> Result<Replay> {
    let bytes = log::read(dir, &log_file(manifest.log))?;
    let scan = log::scan(&bytes, manifest.log)?;
    let (mut progress, mut kept) = (BTreeMap::new(), Vec::new());
    for p in &scan.payloads {
        let parts = Manifest::parts(&bytes[p.clone()])?;
        let head = if parts.len() > 1 { PART_HEAD } else { log::HEAD };
        for payload in parts {
            let Some((name, id, entry)) = manifest.read_entry(payload)? else { continue };
            let p = progress.entry(name).or_insert_with(|| Progress::new(manifest.tables[name].rows));
            if !p.fits(&entry) {
                return format::corrupt(format!("an entry does not fit the state of table '{name}'"));
            }
            p.apply(&entry);
            if let Some(r) = reports.iter_mut().find(|r| r.table == name) {
                r.logged_rows = r.logged_rows.saturating_add(entry.added.rows() as u64);
                r.removed_rows = count(&p.gone);
            }
            if let Some(table) = db.table_mut(name) {
                table.append(&entry.added).map_err(format::damaged)?;
            } else {
                kept.push(Kept { id, payload: payload.to_vec(), bytes: (head + payload.len()) as u64 });
            }
        }
    }
    let mut logged = BTreeMap::new();
    for (name, p) in progress {
        if let Some(table) = db.table_mut(name) {
            table.remove(&change::in_memory(&p.gone)).map_err(format::damaged)?;
            logged.insert(name.into(), p.entries);
        }
    }
    Ok(Replay { bytes, scan, logged, kept })
}

impl Store {
    /// Open a database, or start one in a missing or empty directory. Takes an
    /// exclusive lock, reads the log and all small tables, and finishes recovery.
    /// Fails, and leaves all files alone, if any table is found to be damaged.
    ///
    /// Of a large table only the size of the file is compared. Its columns are read and checked when
    /// somebody loads them, which then fails if they are damaged. `check` and `open_salvage` look at everything.
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        Store::at(path.as_ref(), false)
    }

    /// Like `open`, but read and check all files, and set damaged tables aside instead of failing. They are
    /// not in `database()`, so the caller must look at `damaged()`. Their names
    /// stay taken, and their files and logged rows are kept, until
    /// `replace_table` or `drop_table` names them. A file the system cannot
    /// read is not proof of damage and still makes this fail, as does damage to
    /// the manifest or the log, for which there is `copy_remains`.
    pub fn open_salvage(path: impl AsRef<Path>) -> Result<Store> {
        Store::at(path.as_ref(), true)
    }

    fn at(path: &Path, salvage: bool) -> Result<Store> {
        let mut store = Store::start(Box::new(dir::RealDir::open(path)?), salvage)?;
        store.db.set_scratch(path);
        Ok(store)
    }

    /// All tables as they are now, for somebody who only looks: changes no file. Finds damage like `open`. Fails if any
    /// table is damaged, and with `Locked` while a store has the directory open. The directory
    /// is free again on return.
    pub fn read(path: impl AsRef<Path>) -> Result<Database> {
        let dir = dir::RealDir::open_to_read(path.as_ref())?;
        if is_new(&Dir::list(&dir)?)? {
            return Ok(Database::default());
        }
        let manifest = Manifest::read(&dir).map_err(|e| within(MANIFEST, e))?;
        let Loaded { mut db, mut tables, .. } = load_tables(&dir, &manifest, false)?;
        for t in &tables {
            match &t.state {
                TableState::Intact => {}
                TableState::Damaged(m) => return format::corrupt(format!("{} (table '{}'): {m}", t.file, t.table)),
                TableState::Unreadable(m) => return Err(Error::Io(format!("{} (table '{}'): {m}", t.file, t.table))),
            }
        }
        load_log(&dir, &manifest, &mut db, &mut tables).map_err(|e| within(&log_file(manifest.log), e))?;
        Ok(db)
    }

    /// Report the state of every table without changing any file. Fails with
    /// `Locked` while a store has the directory open.
    pub fn check(path: impl AsRef<Path>) -> Result<Check> {
        Store::check_in(&dir::RealDir::open_to_read(path.as_ref())?)
    }

    /// Read what is left of a database whose manifest or log is damaged. Changes
    /// no file. Works on an intact database too.
    pub fn survey(path: impl AsRef<Path>) -> Result<Survey> {
        Store::survey_in(&dir::RealDir::open_to_read(path.as_ref())?)
    }

    /// Start a new database in the missing or empty directory `to` with
    /// everything that `survey` finds. The damaged one stays as it is. Damaged
    /// table files are copied as they are, for `recover_table`. The new database
    /// does not know that something is missing; only the result says so.
    pub fn copy_remains(path: impl AsRef<Path>, to: impl AsRef<Path>) -> Result<Survey> {
        let from = dir::RealDir::open_to_read(path.as_ref())?;
        survey::copy(&from, || Ok(Box::new(dir::RealDir::open(to.as_ref())?)))
    }

    /// `survey` on another `Dir`.
    pub fn survey_in(dir: &dyn Dir) -> Result<Survey> {
        Ok(survey::find(dir)?.survey)
    }

    /// `copy_remains` on other `Dir`s.
    pub fn copy_remains_in(from: &dyn Dir, to: Box<dyn Dir>) -> Result<Survey> {
        survey::copy(from, || Ok(to))
    }

    /// Open on another `Dir`, which must see to locking itself.
    pub fn open_in(dir: Box<dyn Dir>) -> Result<Store> {
        Store::start(dir, false)
    }

    /// `open_salvage` on another `Dir`.
    pub fn open_salvage_in(dir: Box<dyn Dir>) -> Result<Store> {
        Store::start(dir, true)
    }

    /// `check` on another `Dir`.
    pub fn check_in(dir: &dyn Dir) -> Result<Check> {
        if is_new(&dir.list()?)? {
            let log = Ok(Recovery { sealed: true, ..Recovery::default() });
            return Ok(Check { tables: vec![], log, manifest_copy: true });
        }
        let manifest = Manifest::read(dir).map_err(|e| within(MANIFEST, e))?;
        let Loaded { mut db, mut tables, .. } = load_tables(dir, &manifest, true)?;
        let log = load_log(dir, &manifest, &mut db, &mut tables)
            .map(|r| r.scan.recovery())
            .map_err(|e| within(&log_file(manifest.log), e));
        if log.is_err() {
            tables.iter_mut().for_each(|t| (t.logged_rows, t.removed_rows) = (0, 0));
        }
        Ok(Check { tables, log, manifest_copy: manifest.has_copy(dir) })
    }

    fn start(dir: Box<dyn Dir>, salvage: bool) -> Result<Store> {
        let dir: Arc<dyn Dir> = dir.into();
        let names = dir.list()?;
        if is_new(&names)? {
            let manifest = Manifest { next_id: 2, log: 1, tables: Default::default(), views: Default::default() };
            let log = Log::create(&*dir, &log_file(1), 1, std::iter::empty())?;
            dir.sync()?;
            manifest.commit(&*dir)?;
            let recovery = Recovery { sealed: true, ..Recovery::default() };
            let (db, (logged, damaged, kept)) = (empty(), Default::default());
            return Ok(Store { dir, manifest, log, logged, damaged, kept, db, recovery, state: State::Working, unchecked: vec![], folding: None });
        }

        let manifest = Manifest::read(&*dir).map_err(|e| within(MANIFEST, e))?;
        let Loaded { mut db, mut tables, unchecked } = load_tables(&*dir, &manifest, salvage)?;
        // Everything set aside may later be dropped by name, so it must be
        // damaged for certain.
        for t in &tables {
            if let TableState::Unreadable(m) = &t.state {
                return Err(Error::Io(format!("{} (table '{}'): {m}", t.file, t.table)));
            }
        }
        let describe = |t: &TableReport| match &t.state {
            TableState::Damaged(m) => Some(format!("{} (table '{}'): {m}", t.file, t.table)),
            _ => None,
        };
        let damage: Vec<String> = tables.iter().filter_map(describe).collect();
        if !salvage && !damage.is_empty() {
            return format::corrupt(damage.join("; "));
        }
        let log_name = log_file(manifest.log);
        let mut replay = || {
            let r = load_log(&*dir, &manifest, &mut db, &mut tables)?;
            // The manifest may have been renamed, but not durably, before a crash.
            dir.sync()?;
            Ok((Log::resume(&*dir, &log_name, &r.bytes, &r.scan)?, r))
        };
        let (log, Replay { scan, logged, kept, .. }) = replay().map_err(|e| within(&log_name, e))?;
        // Databases from before there was a copy have none, and a crash can leave
        // an old one. Failing here must not keep anybody from reading the tables;
        // the next commit writes it again.
        if !manifest.has_copy(&*dir) {
            let _ = manifest.write_copy(&*dir);
        }
        // Including the files of damaged tables.
        let mut used: BTreeSet<String> = manifest.tables.values().map(|e| table_file(e.id)).collect();
        used.insert(log_name);
        // Left over from operations that did not finish. If one cannot be
        // removed now, the next open tries again.
        for n in names.iter().filter(|n| is_ours(n) && !used.contains(*n)) {
            let _ = dir.remove(n);
        }
        tables.retain(|t| t.state != TableState::Intact);
        let recovery = scan.recovery();
        Ok(Store { dir, manifest, log, logged, damaged: tables, kept, db, recovery, state: State::Working, unchecked, folding: None })
    }

    /// All tables but the damaged ones, with every acknowledged operation applied. A clone is a
    /// snapshot that later operations leave as it is.
    pub fn database(&self) -> &Database {
        &self.db
    }
    /// The tables that `open_salvage` set aside and that still are.
    pub fn damaged(&self) -> &[TableReport] {
        &self.damaged
    }

    /// Read what is left of a damaged table: the rows in which every column but
    /// those in `without` is intact, with the rows in the log. Changes nothing.
    /// To keep the result, store it under another name with `create_table`, or
    /// give up everything else with `replace_table`.
    pub fn recover_table(&self, name: &str, without: &[&str]) -> Result<Recovered> {
        let Some(report) = self.damaged.iter().find(|d| d.table == name) else {
            return Err(Error::Rejected(match self.db.table(name) {
                Some(_) => format!("table '{name}' is not damaged"),
                None => format!("no table '{name}'"),
            }));
        };
        let entry = &self.manifest.tables[name];
        let fields = &entry.schema.fields;
        if let Some(c) = without.iter().find(|c| fields.iter().all(|f| f.name != **c)) {
            return Err(Error::Rejected(format!("table '{name}' has no column '{c}'")));
        }
        let chosen: Vec<usize> = (0..fields.len()).filter(|i| !without.contains(&&*fields[*i].name)).collect();
        if chosen.is_empty() {
            return Err(Error::Rejected("no column is left".into()));
        }
        let mut out = entry.recover(&*self.dir, &chosen).map_err(|e| within(&report.file, e))?;
        let mut progress = Progress::new(entry.rows);
        for Kept { payload, .. } in self.kept.iter().filter(|k| k.id == entry.id) {
            let Some((_, _, change)) = self.manifest.read_entry(payload)? else { continue };
            progress.apply(&change);
            let columns = chosen.iter().map(|c| change.added.columns()[*c].clone()).collect();
            let batch = Table::new(recover::select(&entry.schema, &chosen), columns).map_err(format::damaged)?;
            out.table.append(&batch).map_err(format::damaged)?;
        }
        // Until here `out` counts places. A removed row is neither there nor lost.
        let gone = progress.gone;
        out.table.remove(&change::in_memory(&change::renumber(&gone, &out.lost))).map_err(format::damaged)?;
        out.lost = change::renumber(&out.lost, &gone);
        out.columns.iter_mut().for_each(|(_, lost)| *lost = change::renumber(lost, &gone));
        if let Some(rules) = entry.rules.as_ref().filter(|_| chosen.len() == fields.len()) {
            out.table = out.table.with_rules(rules.clone());
        }
        Ok(out)
    }

    pub fn recovery(&self) -> Recovery {
        self.recovery
    }
    /// Size of the entries that a checkpoint would fold into table files.
    pub fn log_bytes(&self) -> u64 {
        // Entries of damaged tables stay in the log.
        self.log.len() - self.kept.iter().map(|k| k.bytes).sum::<u64>()
    }

    /// Run a write. After an error the files may or may not contain it, so it is taken back at once. If that fails,
    /// too, every later write tries it again first.
    fn write<T>(&mut self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        self.state = State::Broken;
        let done = f(self);
        match &done {
            Ok(_) => self.state = State::Working,
            Err(_) if matches!(self.state, State::Undo(_)) => self.undo(),
            Err(_) => {}
        }
        done
    }

    /// Bring the files back to what is in memory after a failed write, if that is known.
    fn undo(&mut self) {
        let State::Undo(u) = std::mem::replace(&mut self.state, State::Broken) else { return };
        let done = if u.in_log { self.log.undo() } else { self.manifest.commit(&*self.dir) };
        self.state = match done {
            Ok(()) => {
                self.remove(&u.files);
                State::Working
            }
            Err(_) => State::Undo(u),
        };
    }

    /// Remove files that no manifest names. What cannot be removed now, opening removes.
    fn remove(&self, files: &[String]) {
        for f in files {
            let _ = self.dir.remove(f);
        }
    }

    /// Every write begins with this.
    fn ready(&mut self) -> Result<()> {
        if matches!(self.state, State::Undo(_)) {
            self.undo();
        }
        if self.has_failed() { Err(Error::Failed) } else { Ok(()) }
    }

    fn table(&self, name: &str) -> Result<&Table> {
        // Not the one that every database has without storing it.
        self.db.table(name).filter(|_| name != ONE_ROW).ok_or_else(|| {
            Error::Rejected(match self.manifest.tables.contains_key(name) {
                true => format!("table '{name}' is damaged; it can only be recovered, replaced or dropped"),
                false if self.manifest.views.contains_key(name) => format!("'{name}' is a view"),
                false => format!("no table '{name}'"),
            })
        })
    }

    /// Whether the name is taken, be it by a damaged table or a view.
    fn exists(&self, name: &str) -> bool {
        self.manifest.tables.contains_key(name) || self.manifest.views.contains_key(name)
    }

    /// Store a new table in its current physical representation.
    pub fn create_table(&mut self, name: &str, table: Table) -> Result<()> {
        self.ready()?;
        if self.exists(name) {
            // Says so if the table is damaged.
            self.table(name)?;
            return Err(Error::Rejected(format!("table '{name}' exists")));
        }
        self.switch_tables(vec![(name.into(), Some(table))])
    }

    /// Exchange all content of an existing table, including its schema. For a
    /// damaged table this deletes its file and its logged rows.
    pub fn replace_table(&mut self, name: &str, table: Table) -> Result<()> {
        self.must_exist(name)?;
        self.switch_tables(vec![(name.into(), Some(table))])
    }

    /// Delete a table or view. For a damaged table that includes its file and its logged rows.
    pub fn drop_table(&mut self, name: &str) -> Result<()> {
        self.switch_tables(vec![(name.into(), None)])
    }

    /// The size from which on a column that is not in memory is written without being there.
    /// Opening reads the whole log and keeps its rows in memory, so a larger change does not go there.
    fn most_logged(&self) -> usize {
        self.piecewise().max(SMALL_LOG)
    }

    /// Whether the log has so much that opening could take too much memory. A checkpoint is due then.
    pub fn is_log_too_large(&self) -> bool {
        // A removed row takes 2 bytes in the log and 16 in memory.
        self.log_bytes() > (self.most_logged() / 4).max(SMALL_LOG) as u64
    }

    /// Whether a change of a table makes a new file instead of going to the log.
    fn is_too_large(&self, name: &str, removed: &[Range<usize>], added: &Table) -> bool {
        let bytes = size_of_val(removed) + added.columns().iter().map(Column::heap_bytes).sum::<usize>();
        let others = || {
            let rows = self.db.table(name).map_or(usize::MAX, Table::rows);
            rows.saturating_sub(removed.iter().map(Range::len).sum())
        };
        self.db.is_too_large(added) || bytes > self.most_logged() || bytes >= WHOLE_FILE && others() <= added.rows()
    }

    fn piecewise(&self) -> usize {
        self.db.room() / 4
    }

    fn must_exist(&self, name: &str) -> Result<()> {
        if self.exists(name) { Ok(()) } else { Err(Error::Rejected(format!("no table '{name}'"))) }
    }

    /// Create or replace each named table, or delete it if it comes with `None`: all of them or none,
    /// also after a crash. For damaged tables this deletes their files and logged rows.
    ///
    /// Like `checkpoint`, an error while the new files are written leaves everything as it was, and
    /// writing goes on.
    pub fn switch_tables(&mut self, changes: Vec<(String, Option<Table>)>) -> Result<()> {
        self.commit_with(&[], changes.into_iter().map(|(n, t)| (n, t.map(Object::Table))).collect())
    }

    /// Do what `commit` and `switch_tables` do, both or nothing. No table may be named in both.
    ///
    /// Tables and views share their names, so a view can take the place of a table.
    ///
    /// If there is anything of both kinds, the log is copied. Then the same manifest that names the new
    /// tables also names a log that has the changes.
    pub fn commit_with(&mut self, changes: &[Change], switches: Vec<(String, Option<Object>)>) -> Result<()> {
        self.ready()?;
        let mut names = BTreeSet::<String>::new();
        for (name, table) in &switches {
            if !names.insert(name.clone()) {
                return Err(Error::Rejected(format!("table '{name}' is named twice")));
            }
            if table.is_none() {
                self.must_exist(name)?;
            }
            // A manifest that says otherwise is refused as damaged.
            if let Some(Object::Table(t)) = table && t.rules().is_some_and(|r| !manifest::fit(r, t.schema())) {
                return Err(Error::Rejected(format!("the rules of table '{name}' do not fit its columns")));
            }
        }
        // Rows that are too many for the log go into a new file, together with those that are there already.
        let (large, small): (Vec<_>, Vec<_>) = changes.iter().partition(|c| self.is_too_large(&c.table, &c.removed, &c.added));
        let mut switches = switches;
        for c in large {
            let mut table = self.table(&c.table)?.clone();
            if names.contains(&*c.table) || small.iter().any(|s| s.table == c.table)
            {
                return Err(Error::Rejected(format!("table '{}' is changed twice in one commit", c.table)));
            }
            table.check_remove(&c.removed).and_then(|()| table.check_append(&c.added)).map_err(rejected)?;
            table.remove(&c.removed).and_then(|()| table.append(&c.added)).map_err(rejected)?;
            names.insert(c.table.clone());
            switches.push((c.table.clone(), Some(table.into())));
        }
        let changes: Vec<_> = small.iter().map(|c| (&*c.table, &*c.removed, &c.added)).collect();
        let changes = self.check_changes(&changes, |n| names.contains(n))?;
        if switches.is_empty() {
            return self.change(&changes);
        }
        let kept = self.keeping_files(&switches);
        let (next, log) = self.write_files(|s, next| {
            for (name, object) in &switches {
                next.tables.remove(name);
                next.views.remove(name);
                match object {
                    Some(Object::Table(t)) => {
                        let entry = match kept.get(name) {
                            Some(old) => {
                                let (schema, rules) = (t.schema().clone(), t.rules().cloned());
                                Entry { schema, rules, ..s.manifest.tables[old].clone() }
                            }
                            None => Entry::write(&*s.dir, next.new_id(), t, s.piecewise())?,
                        };
                        next.tables.insert(name.clone(), entry);
                    }
                    Some(Object::View(v)) => drop(next.views.insert(name.clone(), v.clone())),
                    None => {}
                }
            }
            if changes.is_empty() { Ok(None) } else { s.copy_log(next, &changes).map(Some) }
        })?;
        self.write(|s| {
            let old_log = s.manifest.log;
            s.install(next)?;
            if let Some((log, entry)) = log {
                s.log = log;
                let _ = s.dir.remove(&log_file(old_log));
                s.note(entry);
            }
            s.apply(&changes);
            // Their entries in the log go by the file, which now is that of another name.
            let logged: Vec<_> = kept.iter().filter_map(|(new, old)| Some((new.clone(), *s.logged.get(old)?))).collect();
            for (name, _) in &switches {
                s.logged.remove(name);
            }
            s.logged.extend(logged);
            for (name, object) in switches {
                let object = object.map(|o| match o {
                    Object::Table(t) if kept.contains_key(&name) => t.into(),
                    Object::Table(t) => file::moved(&*s.dir, &name, &s.manifest.tables[&name], &t, None).into(),
                    view => view,
                });
                s.db.put(&name, object);
            }
            Ok(())
        })
    }

    /// The new tables that have the rows of one that they take the place of, or that loses its name to them, with the name of that
    /// one. Only names, rules or nothing at all are different, so its file and its entries in the log stay good.
    ///
    /// None while there is a checkpoint, which knows its tables by name and has old names and rules in its new files.
    fn keeping_files(&self, switches: &[(String, Option<Object>)]) -> BTreeMap<String, String> {
        let mut kept = BTreeMap::new();
        if self.is_checkpoint_open() {
            return kept;
        }
        let mut free: Vec<&str> = switches.iter().map(|(n, _)| n.as_str()).filter(|n| self.db.table(n).is_some()).collect();
        for (name, object) in switches {
            let Some(Object::Table(t)) = object else { continue };
            // No two tables may share a file.
            if let Some(i) = free.iter().position(|old| self.db.table(old).is_some_and(|old| t.has_columns_of(old))) {
                kept.insert(name.clone(), free.remove(i).to_string());
            }
        }
        kept
    }

    /// Write a log with all entries of the present one and another for `changes`, which is returned, too.
    fn copy_log(&self, next: &mut Manifest, changes: &[RowChange]) -> Result<(Log, Vec<u8>)> {
        let bytes = log::read(&*self.dir, &log_file(self.manifest.log))?;
        let scan = log::scan(&bytes, self.manifest.log)?;
        let entry = self.entry(changes);
        let payloads = scan.payloads.iter().map(|p| &bytes[p.clone()]).chain([&entry[log::HEAD..]]);
        next.log = next.new_id();
        let log = Log::create(&*self.dir, &log_file(next.log), next.log, payloads)?;
        Ok((log, entry))
    }

    /// Let `f` write new files and name them in a copy of the manifest, and make them durable. After an
    /// error nothing has changed.
    fn write_files<T>(&mut self, f: impl FnOnce(&Store, &mut Manifest) -> Result<T>) -> Result<(Manifest, T)> {
        let mut next = self.manifest.clone();
        let done = f(self, &mut next).and_then(|t| {
            self.dir.sync()?;
            Ok(t)
        });
        match done {
            Ok(t) => Ok((next, t)),
            Err(e) => {
                // No manifest names these files. What cannot be removed now, opening removes. Their
                // names are not used again: after a failed sync nobody knows what is durable under them.
                for id in self.manifest.next_id..next.next_id {
                    let _ = self.dir.remove(&table_file(id));
                    let _ = self.dir.remove(&log_file(id));
                }
                self.manifest.next_id = next.next_id;
                // Neither does anybody know that of the files that a checkpoint has created meanwhile, even
                // if the next sync works.
                if let Some(f) = &mut self.folding {
                    f.give_up();
                }
                Err(e)
            }
        }
    }

    /// Commit a manifest and delete the table files it no longer uses. For use in `write`.
    fn install(&mut self, next: Manifest) -> Result<()> {
        if let Err((e, is_published)) = self.publish(&next) {
            let named = |m: &Manifest| -> BTreeSet<String> {
                m.tables.values().map(|e| table_file(e.id)).chain([log_file(m.log)]).collect()
            };
            let files = named(&next).difference(&named(&self.manifest)).cloned().collect();
            // As in `write_files`.
            self.manifest.next_id = next.next_id;
            if is_published {
                if let Some(f) = &mut self.folding {
                    f.give_up();
                }
                self.state = State::Undo(Undo { in_log: false, files });
            } else {
                let _ = self.dir.remove(MANIFEST_TMP);
                self.remove(&files);
                self.state = State::Working;
            }
            return Err(e);
        }
        let old = std::mem::replace(&mut self.manifest, next);
        let used: BTreeSet<u64> = self.manifest.tables.values().map(|e| e.id).collect();
        for e in old.tables.values().filter(|e| !used.contains(&e.id)) {
            // Opening removes what stays behind.
            let _ = self.dir.remove(&table_file(e.id));
        }
        self.kept.retain(|k| used.contains(&k.id));
        self.damaged.retain(|d| used.iter().any(|id| table_file(*id) == d.file));
        Ok(())
    }

    /// Make a manifest the one that counts. The error comes with whether it may do so already.
    fn publish(&self, next: &Manifest) -> std::result::Result<(), (Error, bool)> {
        if next.version() > self.manifest.version() && !self.manifest.tables.is_empty() {
            // From here on the build that wrote the database refuses it. This is its way back.
            let tables: Vec<_> = self.manifest.tables.values().map(|e| table_file(e.id)).collect();
            let others = [MANIFEST.into(), MANIFEST_COPY.into(), log_file(self.manifest.log)];
            let to = KEPT_VERSIONS[self.manifest.version() as usize - 1];
            self.dir.keep(to, &tables, &others).map_err(|e| (within(to, e.into()), false))?;
        }
        next.prepare(&*self.dir).map_err(|e| (e, false))?;
        next.publish(&*self.dir).map_err(|e| (e, true))
    }

    /// Add all rows of `rows`, or none. Returns once they are durable in the log.
    pub fn append(&mut self, name: &str, rows: &Table) -> Result<()> {
        self.replace_rows(name, &[], rows)
    }

    /// Take the rows at the positions `removed` out of a table and add those of `added` at
    /// its end, both or neither. Returns once that is durable in the log. With an empty
    /// `added` this deletes rows, with the new versions of the removed rows it changes them.
    ///
    /// `removed` consists of ascending ranges that are not empty and do not overlap. The log
    /// takes 2 to 20 bytes per range, but every column in memory is written anew.
    pub fn replace_rows(&mut self, name: &str, removed: &[Range<usize>], added: &Table) -> Result<()> {
        if self.is_too_large(name, removed, added) {
            return self.commit(&[Change { table: name.into(), removed: removed.to_vec(), added: added.clone() }]);
        }
        let changes = self.check_changes(&[(name, removed, added)], |_| false)?;
        self.change(&changes)
    }

    /// Like `replace_rows` for several tables, each named once: all changes happen, or none.
    /// Together they are one entry of the log and are synced once. Only changes that are too large for the log, compared
    /// with the room for columns or with the table, make a new table file.
    pub fn commit(&mut self, changes: &[Change]) -> Result<()> {
        self.commit_with(changes, vec![])
    }

    /// Those changes that change something. Fails if any is not valid, or concerns a table that
    /// is `taken` or the same one as another.
    fn check_changes<'a>(&self, changes: &[RowChange<'a>], taken: impl Fn(&str) -> bool) -> Result<Vec<RowChange<'a>>> {
        let mut names = BTreeSet::new();
        for (name, removed, added) in changes {
            let table = self.table(name)?;
            table.check_remove(removed).and_then(|()| added.load()).and_then(|()| table.check_append(added)).map_err(rejected)?;
            if taken(name) || !names.insert(name) {
                return Err(Error::Rejected(format!("table '{name}' is changed twice in one commit")));
            }
        }
        Ok(changes.iter().filter(|c| !c.1.is_empty() || c.2.rows() > 0).copied().collect())
    }

    /// The log entry for changes, of which there is at least one, behind space for its head.
    fn entry(&self, changes: &[RowChange]) -> Vec<u8> {
        let put = |out: &mut Vec<u8>, (name, removed, added): &RowChange| {
            let id = self.manifest.tables[*name].id;
            if removed.is_empty() {
                return Manifest::put_append(out, id, added);
            }
            let state = (self.logged.get(*name).copied().unwrap_or(0), self.db.table(name).expect("checked").rows() as u64);
            Manifest::put_change(out, id, state, removed, added);
        };
        let mut frame = vec![0; log::HEAD];
        match changes {
            [one] => put(&mut frame, one),
            all => Manifest::put_group(&mut frame, all, put),
        }
        frame
    }

    /// Do in memory what is stored.
    fn apply(&mut self, changes: &[RowChange]) {
        for (name, removed, added) in changes {
            *self.logged.entry((*name).into()).or_default() += 1;
            self.db.replace_rows(name, removed, added).expect("checked");
        }
    }

    fn change(&mut self, changes: &[RowChange]) -> Result<()> {
        self.ready()?;
        if changes.is_empty() {
            return Ok(());
        }
        self.write(|s| {
            let mut entry = s.entry(changes);
            if let Err(e) = s.log.append(&mut entry) {
                s.state = State::Undo(Undo { in_log: true, files: vec![] });
                return Err(e);
            }
            s.note(entry);
            s.apply(changes);
            Ok(())
        })
    }

    pub fn append_rows(&mut self, name: &str, rows: &[Vec<Value>]) -> Result<()> {
        let fields = self.table(name)?.schema().fields.clone();
        self.append(name, &Table::from_rows(fields, rows).map_err(rejected)?)
    }

    /// How many bytes of the tables queries may keep in memory, see `Database::set_room`. Half of the memory
    /// unless this is called.
    pub fn set_room(&mut self, bytes: usize) {
        self.db.set_room(bytes);
    }

    /// Give memory back: see `Database::release`. Snapshots taken before keep what they have.
    pub fn release(&mut self, limit: usize) -> bool {
        self.db.release(limit)
    }

    /// Compares the checksums of all files that were opened without that, which reads them completely. It can run on
    /// another thread, while the store is in use, and calls the function before each MiB to ask whether to stop.
    /// Returns what is damaged or unreadable.
    pub fn verifier(&mut self) -> impl FnOnce(&dyn Fn() -> bool) -> Vec<Error> + Send + 'static {
        let files = std::mem::take(&mut self.unchecked);
        // A file that nobody has any more was replaced.
        move |stop| files.iter().filter_map(|f| f.upgrade()?.verify(stop).err()).collect()
    }

    /// The first table after `name` in their order, with what reads its whole file again and compares the checksums,
    /// also if that was done before. To check all of them, begin with an empty name. Like `verifier`, it can run
    /// beside everything else. What is in the log is not looked at.
    #[allow(clippy::type_complexity)]
    pub fn verifier_after(&self, name: &str) -> Option<(String, impl FnOnce(&dyn Fn() -> bool) -> Result<()> + Send + 'static)> {
        use std::ops::Bound::{Excluded, Unbounded};
        let (name, entry) = self.manifest.tables.range::<str, _>((Excluded(name), Unbounded)).next()?;
        let file = TableFile::open(&*self.dir, name, entry).map_err(|e| within(&format!("{} (table '{name}')", table_file(entry.id)), e));
        Some((name.clone(), move |stop: &dyn Fn() -> bool| file?.verify(stop)))
    }

    /// Do what `verifier` offers on a thread that ends with the process, and tell `found` what is damaged. It pauses
    /// between the pieces, so that queries get most of what the disk can do.
    pub fn verify_in_background(&mut self, found: impl Fn(&Error) + Send + 'static) {
        let verify = self.verifier();
        let pause = || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            false
        };
        // Without a thread, damage is found when a query reads it.
        let _ = std::thread::Builder::new().name("jssdb-verify".into()).spawn(move || verify(&pause).iter().for_each(found));
    }

    /// About how many bytes a checkpoint would write.
    pub fn checkpoint_bytes(&self) -> u64 {
        let tables = self.logged.keys().filter_map(|n| self.db.table(n));
        tables.flat_map(Table::columns).map(|c| c.heap_bytes() as u64).sum()
    }

    /// Whether an earlier write failed and could not be taken back, so that it may be in the files. Every further write
    /// first tries again to take it back and fails with `Error::Failed` if that does not work.
    pub fn has_failed(&self) -> bool {
        !matches!(self.state, State::Working)
    }
}

fn rejected(e: jssdb_types::Error) -> Error {
    Error::Rejected(e.to_string())
}
