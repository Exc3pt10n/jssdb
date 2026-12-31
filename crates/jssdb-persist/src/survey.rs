//! Reading what is left of a database whose manifest or log is damaged, and
//! copying it to a new directory.

use crate::change::Progress;
use crate::dir::Dir;
use crate::format::{BLOCK, corrupt};
use crate::log::{self, Log};
use crate::manifest::{Manifest, log_file};
use crate::{Kept, Error, LOCK, MANIFEST, MANIFEST_COPY, Result, TableReport, TableState, count, is_new, Loaded, load_tables, within};
use std::collections::BTreeMap;
use std::io::{self, Read};
use std::ops::Range;

/// What is left of a database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Survey {
    /// Why `MANIFEST` is not usable. Everything else here then rests on its copy.
    pub manifest: Option<String>,
    /// Only if the copy was used: files with a higher number than it knows. They
    /// are left over from an unfinished operation, or the copy is out of date
    /// because an older version of JSSDB, which writes none, changed the
    /// database. Then newer tables are missing here.
    pub unknown: Vec<String>,
    /// `logged_rows` and `removed_rows` rest on the intact log entries, without those
    /// counted in `LogSurvey::unusable`.
    pub tables: Vec<TableReport>,
    pub log: LogSurvey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogSurvey {
    pub file: String,
    /// Why opening refuses the log.
    pub damage: Option<String>,
    /// Intact entries, including those of tables that were since dropped.
    pub entries: usize,
    /// Bytes of the file that hold no intact entry. Which tables they belonged to
    /// is unknown. If there is no damage, they are an unfinished entry.
    pub lost: Vec<Range<u64>>,
    /// Tables with intact entries that remove rows but cannot be used, and how many. They
    /// name rows by position, which means nothing once an earlier entry of the table is
    /// lost. Rows they deleted are back, and rows they changed have their old values.
    pub unusable: Vec<(String, u64)>,
    /// As in `Recovery`. If false, entries may also be missing at the end.
    pub sealed: bool,
}

impl Survey {
    /// Whether the manifest or the log keeps the database from being opened.
    pub fn is_damaged(&self) -> bool {
        self.manifest.is_some() || self.log.damage.is_some()
    }
}

pub(crate) struct Found {
    pub survey: Survey,
    manifest: Manifest,
    /// Intact log entries of existing tables, with the table's file id.
    entries: Vec<Kept>,
}

/// Why a file is damaged. Other errors are passed on.
fn reason(file: &str, e: Error) -> Result<String> {
    match e {
        Error::Corrupt(m) => Ok(m),
        e => Err(within(file, e)),
    }
}

/// The number in the name of a table or log file.
fn number(name: &str) -> Option<u64> {
    let table = name.strip_prefix("table-").and_then(|n| n.strip_suffix(".dat"));
    table.or_else(|| name.strip_prefix("log-")?.strip_suffix(".wal"))?.parse().ok()
}

/// Read and check every file. Changes none.
pub(crate) fn find(dir: &dyn Dir) -> Result<Found> {
    let names = dir.list()?;
    if !names.iter().any(|n| n == MANIFEST_COPY) && is_new(&names)? {
        return Err(Error::Rejected("there is no database in this directory".into()));
    }
    let (manifest, damage) = match Manifest::read_remains(dir, MANIFEST) {
        Ok(m) => (m, None),
        Err(e) => {
            let why = reason(MANIFEST, e)?;
            match Manifest::read_remains(dir, MANIFEST_COPY) {
                Ok(m) => (m, Some(why)),
                Err(e) => {
                    let copy = reason(MANIFEST_COPY, e)?;
                    return corrupt(format!(
                        "{MANIFEST}: {why}; {MANIFEST_COPY}: {copy}; nothing else says what the files contain"
                    ));
                }
            }
        }
    };
    let is_unknown = |n: &&String| number(n).is_some_and(|id| id >= manifest.next_id);
    let mut unknown: Vec<String> = names.iter().filter(is_unknown).cloned().collect();
    unknown.sort();
    if damage.is_none() {
        unknown.clear();
    }

    let Loaded { mut tables, .. } = load_tables(dir, &manifest, true)?;
    let file = log_file(manifest.log);
    let (bytes, missing) = match log::read(dir, &file) {
        Ok(b) => (b, None),
        Err(e) => (vec![], Some(reason(&file, e)?)),
    };
    let strict = log::scan(&bytes, manifest.log).err().map(|e| match e {
        Error::Corrupt(m) => m,
        e => e.to_string(),
    });
    let mut log_damage = missing.or(strict);
    let found = log::fragments(&bytes);
    let mut lost = found.lost;
    let (mut entries, mut intact) = (Vec::new(), 0);
    let (mut progress, mut unusable) = (BTreeMap::new(), BTreeMap::new());
    for p in found.payloads {
        // All entries of a group are read before any is used.
        let parts = Manifest::parts(&bytes[p.clone()]);
        let read = |p| Ok((p, manifest.read_entry(p)?));
        let parts = match parts.and_then(|parts| parts.into_iter().map(read).collect::<Result<Vec<_>>>()) {
            Ok(parts) => parts,
            Err(e) => {
                log_damage.get_or_insert(reason(&file, e)?);
                lost.push(p.start - log::HEAD..p.end);
                continue;
            }
        };
        for (payload, entry) in parts {
            if let Some((name, id, entry)) = entry {
                let done = progress.entry(name).or_insert_with(|| Progress::new(manifest.tables[name].rows));
                if done.fits(&entry) {
                    done.apply(&entry);
                    let report = tables.iter_mut().find(|t| t.table == name).expect("every table has a report");
                    report.logged_rows = report.logged_rows.saturating_add(entry.added.rows() as u64);
                    report.removed_rows = count(&done.gone);
                    entries.push(Kept::alone(id, payload.to_vec()));
                } else {
                    log_damage.get_or_insert_with(|| format!("an entry of table '{name}' is missing"));
                    *unusable.entry(name.to_string()).or_default() += 1;
                }
            }
        }
        intact += 1;
    }
    lost.sort_unstable_by_key(|r| r.start);
    let lost = lost.into_iter().map(|r| r.start as u64..r.end as u64).collect();
    let unusable = unusable.into_iter().collect();
    let log = LogSurvey { file, damage: log_damage, entries: intact, lost, unusable, sealed: found.sealed };
    Ok(Found { survey: Survey { manifest: damage, unknown, tables, log }, manifest, entries })
}

fn copy_file(from: &dyn Dir, to: &dyn Dir, name: &str) -> Result<()> {
    let (mut reader, _) = from.read(name)?;
    let mut file = to.create(name)?;
    let (mut at, mut buf) = (0, Vec::new());
    while reader.by_ref().take(BLOCK as u64).read_to_end(&mut buf)? > 0 {
        file.write_at(at, &buf)?;
        at += buf.len() as u64;
        buf.clear();
    }
    Ok(file.sync()?)
}

/// `to` is only opened once it is clear that there is something to copy.
pub(crate) fn copy(from: &dyn Dir, to: impl FnOnce() -> Result<Box<dyn Dir>>) -> Result<Survey> {
    let Found { survey, manifest, entries } = find(from)?;
    if !survey.is_damaged() {
        return Err(Error::Rejected("neither the manifest nor the log is damaged, so nothing was copied".into()));
    }
    // It may be readable later, so it must not be left behind.
    for t in &survey.tables {
        if let TableState::Unreadable(m) = &t.state {
            return Err(Error::Io(format!("{} (table '{}'): {m}", t.file, t.table)));
        }
    }
    let to = to()?;
    if let Some(n) = to.list()?.iter().find(|n| *n != LOCK) {
        return Err(Error::Rejected(format!("the new directory is not empty, it contains '{n}'")));
    }
    for t in &survey.tables {
        match from.read(&t.file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound && t.state != TableState::Intact => {}
            _ => copy_file(from, &*to, &t.file).map_err(|e| within(&t.file, e))?,
        }
    }
    Log::create(&*to, &log_file(manifest.log), manifest.log, entries.iter().map(|k| &*k.payload))?;
    to.sync()?;
    // Until here the new directory is refused as one without a manifest.
    manifest.commit(&*to)?;
    Ok(survey)
}
