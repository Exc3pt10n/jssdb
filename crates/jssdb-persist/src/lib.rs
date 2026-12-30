//! Durable tables: a directory with one file per table, a manifest and a
//! write-ahead log for appends. `docs/storage-design.md` states what is
//! guaranteed after a crash and what is not.
#![forbid(unsafe_code)]

mod dir;
mod format;
mod log;
mod manifest;

pub use dir::{Dir, DirFile};
#[doc(hidden)]
pub use format::crc32c;

use jssdb_storage::{Database, Table};
use jssdb_types::Value;
use log::Log;
use manifest::{Entry, Manifest, log_file, table_file};
use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::Path;

/// Version of the manifest, table and log formats. Others are refused.
pub const VERSION: u32 = 1;
const MANIFEST: &str = "MANIFEST";
const MANIFEST_TMP: &str = "MANIFEST.tmp";
const LOCK: &str = "LOCK";

#[derive(Clone, Debug, PartialEq)]
pub enum Error {
    /// The operating system reported a failure. If a write operation returns
    /// this, whether it took effect is known only after reopening.
    Io(String),
    /// The files break a rule of the format.
    Corrupt(String),
    /// The files have a format version this build does not know.
    Version(u32),
    /// Another store has the directory open.
    Locked,
    /// The request was invalid and changed nothing.
    Rejected(String),
    /// An earlier write failed. Reading still works; reopen to write again.
    Failed,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(m) => write!(f, "I/O error: {m}"),
            Error::Corrupt(m) => write!(f, "damaged database: {m}"),
            Error::Version(v) => write!(f, "unsupported storage format version {v}"),
            Error::Locked => f.write_str("the database is open elsewhere"),
            Error::Rejected(m) => f.write_str(m),
            Error::Failed => f.write_str("an earlier write failed; reopen the database"),
        }
    }
}
impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        match e.kind() {
            io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof => Error::Corrupt(e.to_string()),
            _ => Error::Io(e.to_string()),
        }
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
    /// Appends taken from the log.
    pub replayed: usize,
    /// Bytes of an unfinished append that were removed.
    pub discarded_bytes: u64,
    /// The log carried the mark that its last append was complete. Without it
    /// the last run was probably interrupted; it can also mean that somebody
    /// cut the end of the log off, which cannot be told apart.
    pub sealed: bool,
}

/// An open database directory. All tables are held in memory.
pub struct Store {
    dir: Box<dyn Dir>,
    manifest: Manifest,
    log: Log,
    /// Tables with rows that are only in the log.
    logged: BTreeSet<String>,
    db: Database,
    recovery: Recovery,
    failed: bool,
}

/// Open a file that must exist, so its absence is damage.
fn read_existing(dir: &dyn Dir, name: &str) -> Result<(Box<dyn io::Read>, u64)> {
    dir.read(name).map_err(|e| match e.kind() {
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

impl Store {
    /// Open a database, or start one in a missing or empty directory. Takes an
    /// exclusive lock, reads and checks everything, and finishes recovery.
    pub fn open(path: impl AsRef<Path>) -> Result<Store> {
        Store::open_in(Box::new(dir::RealDir::open(path.as_ref())?))
    }

    /// Open on another `Dir`, which must see to locking itself.
    pub fn open_in(dir: Box<dyn Dir>) -> Result<Store> {
        let names = dir.list()?;
        if !names.iter().any(|n| n == MANIFEST) {
            // A first start that was interrupted leaves only these.
            let known = [LOCK, MANIFEST_TMP, &log_file(1)];
            if let Some(n) = names.iter().find(|n| !known.contains(&n.as_str())) {
                return format::corrupt(format!("no {MANIFEST}, but the directory contains '{n}'"));
            }
            let manifest = Manifest { next_id: 2, log: 1, tables: Default::default() };
            let log = Log::create(&*dir, &log_file(1), 1)?;
            dir.sync()?;
            manifest.commit(&*dir)?;
            let recovery = Recovery { sealed: true, ..Recovery::default() };
            let (db, logged) = (Database::default(), BTreeSet::new());
            return Ok(Store { dir, manifest, log, logged, db, recovery, failed: false });
        }

        let within = |file: &str, e: Error| match e {
            Error::Corrupt(m) => Error::Corrupt(format!("{file}: {m}")),
            Error::Io(m) => Error::Io(format!("{file}: {m}")),
            e => e,
        };
        let manifest = Manifest::read(&*dir).map_err(|e| within(MANIFEST, e))?;
        let mut db = Database::default();
        for (name, entry) in &manifest.tables {
            let table = entry.read(&*dir).map_err(|e| within(&table_file(entry.id), e))?;
            db.insert(name, table);
        }
        let log_name = log_file(manifest.log);
        let mut replay = || {
            let bytes = log::read(&*dir, &log_name)?;
            let scan = log::scan(&bytes, manifest.log)?;
            let mut logged = BTreeSet::new();
            for p in &scan.payloads {
                logged.extend(manifest.replay(&bytes[p.clone()], &mut db)?);
            }
            // The manifest may have been renamed, but not durably, before a crash.
            dir.sync()?;
            Ok((Log::resume(&*dir, &log_name, &bytes, &scan)?, scan, logged))
        };
        let (log, scan, logged) = replay().map_err(|e| within(&log_name, e))?;
        let recovery =
            Recovery { replayed: scan.payloads.len(), discarded_bytes: scan.discarded, sealed: scan.sealed };
        let mut used: BTreeSet<String> = manifest.tables.values().map(|e| table_file(e.id)).collect();
        used.insert(log_name);
        // Left over from operations that did not finish. If one cannot be
        // removed now, the next open tries again.
        for n in names.iter().filter(|n| is_ours(n) && !used.contains(*n)) {
            let _ = dir.remove(n);
        }
        Ok(Store { dir, manifest, log, logged, db, recovery, failed: false })
    }

    /// All tables, with every acknowledged operation applied.
    pub fn database(&self) -> &Database {
        &self.db
    }
    pub fn recovery(&self) -> Recovery {
        self.recovery
    }
    /// Size of the appends that a checkpoint would fold into table files.
    pub fn log_bytes(&self) -> u64 {
        self.log.len()
    }

    /// Run a write. After an error the files may or may not contain it, so no
    /// further write is allowed on this handle.
    fn write<T>(&mut self, f: impl FnOnce(&mut Store) -> Result<T>) -> Result<T> {
        self.failed = true;
        let done = f(self)?;
        self.failed = false;
        Ok(done)
    }

    fn table(&self, name: &str) -> Result<&Table> {
        if self.failed {
            return Err(Error::Failed);
        }
        self.db.table(name).ok_or_else(|| Error::Rejected(format!("no table '{name}'")))
    }

    /// Store a new table in its current physical representation.
    pub fn create_table(&mut self, name: &str, table: Table) -> Result<()> {
        match self.table(name) {
            Ok(_) => Err(Error::Rejected(format!("table '{name}' exists"))),
            Err(Error::Failed) => Err(Error::Failed),
            Err(_) => self.write(|s| s.put(name, table)),
        }
    }

    /// Exchange all content of an existing table, including its schema.
    pub fn replace_table(&mut self, name: &str, table: Table) -> Result<()> {
        self.table(name)?;
        self.write(|s| s.put(name, table))
    }

    fn put(&mut self, name: &str, table: Table) -> Result<()> {
        let mut next = self.manifest.clone();
        let entry = Entry::write(&*self.dir, next.next_id, &table)?;
        next.next_id += 1;
        self.dir.sync()?;
        next.tables.insert(name.into(), entry);
        self.install(next)?;
        self.logged.remove(name);
        self.db.insert(name, table);
        Ok(())
    }

    pub fn drop_table(&mut self, name: &str) -> Result<()> {
        self.table(name)?;
        self.write(|s| {
            let mut next = s.manifest.clone();
            next.tables.remove(name);
            s.install(next)?;
            s.logged.remove(name);
            s.db.remove(name);
            Ok(())
        })
    }

    /// Commit a manifest and delete the table files it no longer uses.
    fn install(&mut self, next: Manifest) -> Result<()> {
        next.commit(&*self.dir)?;
        let old = std::mem::replace(&mut self.manifest, next);
        let used: BTreeSet<u64> = self.manifest.tables.values().map(|e| e.id).collect();
        for e in old.tables.values().filter(|e| !used.contains(&e.id)) {
            // Opening removes what stays behind.
            let _ = self.dir.remove(&table_file(e.id));
        }
        Ok(())
    }

    /// Add all rows of `rows`, or none. Returns once they are durable in the log.
    pub fn append(&mut self, name: &str, rows: &Table) -> Result<()> {
        self.table(name)?.check_append(rows).map_err(rejected)?;
        if rows.rows() == 0 {
            return Ok(());
        }
        self.write(|s| {
            let mut frame = vec![0; log::HEAD];
            Manifest::put_append(&mut frame, s.manifest.tables[name].id, rows);
            s.log.append(frame)?;
            s.logged.insert(name.into());
            s.db.table_mut(name).expect("checked").append(rows).expect("checked");
            Ok(())
        })
    }

    pub fn append_rows(&mut self, name: &str, rows: &[Vec<Value>]) -> Result<()> {
        let fields = self.table(name)?.schema().fields.clone();
        self.append(name, &Table::from_rows(fields, rows).map_err(rejected)?)
    }

    /// Write tables with logged rows to new files and start an empty log. The
    /// content does not change. Nothing calls this automatically.
    pub fn checkpoint(&mut self) -> Result<()> {
        if self.failed {
            return Err(Error::Failed);
        }
        if self.log.len() == 0 {
            return Ok(());
        }
        self.write(|s| {
            let mut next = s.manifest.clone();
            for name in &s.logged {
                let table = s.db.table(name).expect("logged tables exist");
                next.tables.insert(name.clone(), Entry::write(&*s.dir, next.next_id, table)?);
                next.next_id += 1;
            }
            let old_log = std::mem::replace(&mut next.log, next.next_id);
            next.next_id += 1;
            let log = Log::create(&*s.dir, &log_file(next.log), next.log)?;
            s.dir.sync()?;
            s.install(next)?;
            s.log = log;
            s.logged.clear();
            let _ = s.dir.remove(&log_file(old_log));
            Ok(())
        })
    }
}

fn rejected(e: jssdb_types::Error) -> Error {
    Error::Rejected(e.to_string())
}
