//! Changes from the log of a database: every row that came, changed or went, without asking for all rows each time.
//! What a kind of database must be able to do for it.

use crate::connect::{Access, Texts, is_postgres};
use crate::odbc::{PREFIX, log::SqlServerLog};
use crate::postgres::log::PostgresLog;
use crate::stream::Positions;
use crate::users::{guarded, write_private};
use std::fs;
use std::io;
use std::path::Path;

/// In the folder `zugang`. Left out of backups, because two copies of a project must not share a place in a log.
pub const FILE: &str = "log.txt";

/// A row as it is from then on, or what is known of one that is gone: at least its key.
pub struct Row {
    /// Microseconds since 1970, in UTC.
    pub time: Option<i64>,
    pub gone: bool,
    /// In the order of `Reader::columns`.
    pub values: Texts,
}

/// A table of the model that follows a table of the source.
pub struct Reader {
    pub table: String,
    /// Its name in the source.
    pub relation: String,
    pub columns: Vec<String>,
    /// As stored together with its rows.
    pub from: Option<Positions>,
}

/// What came of reading, besides the rows.
#[derive(Debug, Default)]
pub struct Heard {
    /// These are all rows of the source, not the changes since.
    pub whole: bool,
    /// Why all were read, if they were there before.
    pub why: String,
    pub positions: Positions,
    /// There are more.
    pub more: bool,
    pub warnings: Vec<String>,
}

/// The log of one source during one run.
pub trait Log {
    /// The rows for a table in the order in which they became so: what changed since its position, or everything if it
    /// has none, if that is no longer possible, or if it is to begin `anew`.
    fn read(&mut self, table: &str, anew: bool, each: &mut dyn FnMut(Row) -> Result<(), String>) -> Result<Heard, String>;
}

/// `source` is its name in the project. With `look`, nothing is changed in the source.
pub fn connect(a: &Access, project: &Path, source: &str, readers: Vec<Reader>, look: bool) -> Result<Box<dyn Log>, String> {
    if is_postgres(&a.address) {
        Ok(Box::new(PostgresLog::open(a, &name_there(project, source, look)?, readers, look)?))
    } else if a.address.starts_with(PREFIX) {
        Ok(Box::new(SqlServerLog::open(a, readers)?))
    } else {
        Err(UNKNOWN.into())
    }
}

/// What the log tells of a table.
pub struct Logged {
    pub columns: Vec<String>,
    /// What it says at least about a row that is gone.
    pub key: Vec<String>,
}

/// An error if `table` cannot be followed.
pub fn check(a: &Access, table: &str) -> Result<Logged, String> {
    match &a.address {
        address if is_postgres(address) => PostgresLog::check(a, table),
        address if address.starts_with(PREFIX) => SqlServerLog::check(a, table),
        _ => Err(UNKNOWN.into()),
    }
}

/// Nobody reads the log any more, so the source need not keep it. SQL Server never does so for us. Says whether there was something to end.
pub fn end(a: &Access, place: &str) -> Result<bool, String> {
    if is_postgres(&a.address) { PostgresLog::end(a, place) } else { Ok(false) }
}

pub const UNKNOWN: &str = "Änderungen aus dem Log gibt es bisher nur aus PostgreSQL (postgresql://...) und SQL Server (odbc:...)";

/// What the source calls our place in its log. Each copy of a project has its own.
pub fn name_there(project: &Path, source: &str, look: bool) -> Result<String, String> {
    let dir = project.join("zugang");
    let read = || match fs::read_to_string(dir.join(FILE)) {
        Ok(id) if id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(Some(id)),
        Ok(_) => Err(format!("{}: unlesbar. Lösche die Datei, dann werden die Tabellen einmal ganz neu gelesen", dir.join(FILE).display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", dir.join(FILE).display())),
    };
    let id = match read()? {
        Some(id) => id,
        None if look => return Ok("jssdb_".into()),
        None => guarded(&dir, || {
            if let Some(id) = read()? {
                return Ok(id);
            }
            let mut id = [0; 8];
            getrandom::fill(&mut id).map_err(|e| e.to_string())?;
            let id: String = id.iter().map(|b| format!("{b:02x}")).collect();
            write_private(&dir, FILE, &id)?;
            Ok(id)
        })?,
    };
    // Databases allow 63 bytes.
    let source = if source.len() > 40 { &crate::build::checksum(source.as_bytes()) } else { source };
    Ok(format!("jssdb_{id}_{source}"))
}
