//! Folding the log into table files, beside other work.
//!
//! `Store::begin_checkpoint` takes a snapshot of the tables with log entries and reserves names for their new files.
//! `Checkpoint::write` writes these files and needs no store, so reads and writes go on. What is written meanwhile goes
//! to the present log, as always, and is also remembered here. `Store::finish_checkpoint` writes a new log with those
//! entries, now based on the new files, and switches to all of it with one manifest.
//!
//! Until that manifest is there, the old files and the old log count, and they have every acknowledged change. From then
//! on the new ones do, and they have it, too. Whatever happens in between leaves only files that no manifest names.

use crate::change::{LogEntry, Progress};
use crate::manifest::{Entry, Manifest, log_file, table_file};
use crate::{Dir, Error, Result, Store, file, format, log};
use jssdb_storage::Table;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

/// What the store remembers while a checkpoint is written.
pub(crate) struct Folding {
    /// Gone once the checkpoint is.
    token: Weak<()>,
    /// Log entries since it began, each behind space for its head.
    entries: Vec<Vec<u8>>,
    /// What they take in the log.
    bytes: u64,
    /// Its files may not be durable, so they must not be used.
    given_up: bool,
}

impl Folding {
    pub fn give_up(&mut self) {
        *self = Folding { token: self.token.clone(), entries: vec![], bytes: 0, given_up: true };
    }
}

/// A table with entries in the log.
struct Part {
    name: String,
    /// Its present file and the new one.
    old: u64,
    new: u64,
    table: Table,
    /// Its entries in the log, whose changes `table` has.
    entries: u64,
    /// The new file, if `Checkpoint::write` got that far. The error says that the present one is damaged.
    written: Option<Result<Entry>>,
    /// A manifest may name the new file.
    used: bool,
}

/// A checkpoint that has begun. Without `Store::finish_checkpoint` nothing has happened, and dropping it removes its files.
/// It keeps the directory locked, also when the store is gone.
pub struct Checkpoint {
    dir: Arc<dyn Dir>,
    parts: Vec<Part>,
    piecewise: usize,
    token: Arc<()>,
    is_written: bool,
}

impl Checkpoint {
    /// Write the new table files. This takes long and may run on another thread. After an error, such as a full disk,
    /// all that is left to do is to drop the checkpoint.
    ///
    /// Tables whose present file turns out to be damaged are left out. Fails only if that leaves none.
    pub fn write(&mut self) -> Result<()> {
        for p in &mut self.parts {
            // If this fails, there may be a file nevertheless.
            p.written = Some(Err(Error::Failed));
            p.written = Some(match Entry::write(&*self.dir, p.new, &p.table, self.piecewise) {
                Err(e) if !matches!(e, Error::Corrupt(_)) => return Err(e),
                done => done,
            });
        }
        if self.parts.iter().all(|p| matches!(p.written, Some(Err(_))))
            && let Some(Some(Err(e))) = self.parts.first().map(|p| &p.written)
        {
            return Err(e.clone());
        }
        self.is_written = true;
        Ok(())
    }
}

impl Drop for Checkpoint {
    fn drop(&mut self) {
        for p in self.parts.iter().filter(|p| p.written.is_some() && !p.used) {
            // Opening removes what stays behind. The names are not used again.
            let _ = self.dir.remove(&table_file(p.new));
        }
    }
}

/// What has happened to a table since the checkpoint began.
struct Since {
    progress: Progress,
    added: Table,
}

impl Since {
    fn apply(&mut self, e: &LogEntry) -> Result<()> {
        if !self.progress.fits(e) {
            return format::corrupt("a log entry does not fit the new table file");
        }
        self.progress.apply(e);
        self.added.append(&e.added).map_err(format::damaged)
    }
}

impl Store {
    /// Write tables with log entries to new files and start an empty log. The
    /// content does not change. Entries of damaged tables move to the new
    /// log as they are. Nothing calls this automatically.
    ///
    /// An error while the new files are written, such as a full disk, leaves everything as it was, and
    /// writing goes on. After a later one the store refuses writes, see `has_failed`.
    ///
    /// A table whose file turns out to be damaged stays as it is, with its entries in the log. The others are
    /// written nevertheless, and then this fails with `Corrupt`.
    pub fn checkpoint(&mut self) -> Result<()> {
        let Some(mut c) = self.begin_checkpoint()? else { return Ok(()) };
        c.write()?;
        self.finish_checkpoint(c)
    }

    /// The first of three steps that do what `checkpoint` does, for whoever wants to use the store meanwhile: this one, then
    /// `Checkpoint::write`, then `finish_checkpoint`. Only the second takes long, and it does not need the store.
    /// `None` if there is nothing to do. Fails with `Rejected` while there is another checkpoint.
    ///
    /// Writes that happen meanwhile stay in memory until the end, so whoever writes without pause should wait once
    /// `bytes_since_checkpoint` is large.
    pub fn begin_checkpoint(&mut self) -> Result<Option<Checkpoint>> {
        if self.failed {
            return Err(Error::Failed);
        }
        if self.is_checkpoint_open() {
            return Err(Error::Rejected("another checkpoint is under way".into()));
        }
        if self.log_bytes() == 0 {
            return Ok(None);
        }
        let mut parts = Vec::new();
        for (name, entries) in &self.logged {
            let table = self.db.table(name).expect("logged tables exist").clone();
            // Reserved here, so that nothing else gets these names meanwhile.
            let (old, new) = (self.manifest.tables[name].id, self.manifest.new_id());
            parts.push(Part { name: name.clone(), old, new, table, entries: *entries, written: None, used: false });
        }
        let token = Arc::new(());
        self.folding = Some(Folding { token: Arc::downgrade(&token), entries: vec![], bytes: 0, given_up: false });
        Ok(Some(Checkpoint { dir: self.dir.clone(), parts, piecewise: self.piecewise(), token, is_written: false }))
    }

    /// Whether a checkpoint has begun that is neither finished nor dropped.
    pub fn is_checkpoint_open(&self) -> bool {
        self.folding.as_ref().is_some_and(|f| f.token.strong_count() > 0)
    }

    /// What was written to the log since a checkpoint began that is still open.
    pub fn bytes_since_checkpoint(&self) -> u64 {
        self.folding.as_ref().filter(|_| self.is_checkpoint_open()).map_or(0, |f| f.bytes)
    }

    /// Remember an entry of the log for the checkpoint that is under way.
    pub(crate) fn note(&mut self, entry: Vec<u8>) {
        if self.is_checkpoint_open()
            && let Some(f) = self.folding.as_mut().filter(|f| !f.given_up)
        {
            f.bytes += entry.len() as u64;
            f.entries.push(entry);
        }
    }

    /// Use the files of a checkpoint that was written. Errors mean the same as those of `checkpoint`. The checkpoint
    /// is also given up, with an `Io` error, if another operation could not make its files durable meanwhile.
    pub fn finish_checkpoint(&mut self, mut c: Checkpoint) -> Result<()> {
        if self.failed {
            return Err(Error::Failed);
        }
        let is_mine = self.folding.as_ref().is_some_and(|f| std::ptr::eq(f.token.as_ptr(), Arc::as_ptr(&c.token)));
        if !is_mine || !c.is_written {
            return Err(Error::Rejected("the checkpoint is not complete, or not of this store".into()));
        }
        let folding = self.folding.take().expect("just seen");
        if folding.given_up {
            return Err(Error::Io("the checkpoint was given up, because files could not be written meanwhile".into()));
        }
        // Tables that were replaced or dropped meanwhile need neither their new file nor their entries.
        let (mut live, mut damaged) = (BTreeMap::new(), BTreeMap::new());
        for p in &c.parts {
            if self.manifest.tables.get(&p.name).is_some_and(|e| e.id == p.old) {
                match p.written.as_ref().expect("written") {
                    Ok(entry) => drop(live.insert(p.old, (p, entry))),
                    Err(e) => drop(damaged.insert(p.old, e.clone())),
                }
            }
        }
        if live.is_empty() && let Some(e) = damaged.values().next() {
            return Err(e.clone());
        }
        let (next, (log, mut since)) = self.write_files(|s, next| {
            for (p, entry) in live.values() {
                next.tables.insert(p.name.clone(), (*entry).clone());
            }
            s.next_log(next, &live, &damaged, &folding.entries)
        })?;
        let used: BTreeSet<u64> = live.values().map(|(p, _)| p.new).collect();
        // From here on the manifest may name them, whatever goes wrong.
        c.parts.iter_mut().for_each(|p| p.used = used.contains(&p.new));
        self.write(|s| {
            let old_log = s.manifest.log;
            s.install(next)?;
            s.log = log;
            // They were written one by one.
            s.kept.iter_mut().for_each(|k| k.bytes = (log::HEAD + k.payload.len()) as u64);
            for p in c.parts.iter().filter(|p| p.used) {
                let since = since.remove(&p.new);
                match &since {
                    Some(t) => drop(s.logged.insert(p.name.clone(), t.progress.entries)),
                    None => drop(s.logged.remove(&p.name)),
                }
                let table = s.db.table(&p.name).expect("in the manifest");
                let since = since.map(|t| (t.added, t.progress.gone));
                let table = file::moved(&*s.dir, &p.name, &s.manifest.tables[&p.name], table, since);
                s.db.insert(p.name.clone(), table);
            }
            let _ = s.dir.remove(&log_file(old_log));
            Ok(())
        })?;
        match damaged.into_values().next() {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Write the log for `next`: the entries of all tables that keep their file, and those that came after the
    /// checkpoint began, `entries`. Also returns what the latter do to the tables with new files, by file.
    #[allow(clippy::type_complexity)]
    fn next_log(
        &self,
        next: &mut Manifest,
        live: &BTreeMap<u64, (&Part, &Entry)>,
        damaged: &BTreeMap<u64, Error>,
        entries: &[Vec<u8>],
    ) -> Result<(log::Log, BTreeMap<u64, Since>)> {
        let bytes = if damaged.is_empty() { vec![] } else { log::read(&*self.dir, &log_file(self.manifest.log))? };
        let mut out: Vec<Cow<[u8]>> = self.kept.iter().map(|k| (&*k.payload).into()).collect();
        if !damaged.is_empty() {
            for p in log::scan(&bytes, self.manifest.log)?.payloads {
                for part in Manifest::parts(&bytes[p])? {
                    if damaged.contains_key(&Manifest::entry_id(part)?) {
                        out.push(part.into());
                    }
                }
            }
        }
        let present: BTreeSet<u64> = self.manifest.tables.values().map(|e| e.id).collect();
        let mut since = BTreeMap::new();
        for entry in entries {
            let mut parts: Vec<Cow<[u8]>> = Vec::new();
            for part in Manifest::parts(&entry[log::HEAD..])? {
                let id = Manifest::entry_id(part)?;
                if let Some((p, _)) = live.get(&id) {
                    let moved = Manifest::moved_entry(part, p.new, p.entries)?;
                    // As opening will read it, so that a mistake cannot become part of the database.
                    let Some((_, _, change)) = next.read_entry(&moved)? else { return format::corrupt("a log entry names no table") };
                    let start = || Since { progress: Progress::new(p.table.rows() as u64), added: empty(&p.table) };
                    since.entry(p.new).or_insert_with(start).apply(&change)?;
                    parts.push(moved.into());
                } else if present.contains(&id) && !damaged.contains_key(&id) {
                    parts.push(part.into());
                }
            }
            // What was written together stays one entry, so that later damage to this log costs all of it or nothing.
            if parts.len() > 1 {
                let mut group = Vec::new();
                Manifest::put_group(&mut group, &parts, |out, p| out.extend_from_slice(p));
                out.push(group.into());
            } else {
                out.append(&mut parts);
            }
        }
        for (p, _) in live.values() {
            let rows = self.db.table(&p.name).expect("in the manifest").rows() as u64;
            if since.get(&p.new).map_or(p.table.rows() as u64, |s| s.progress.rows()) != rows {
                return format::corrupt(format!("the new file and log of table '{}' have a wrong number of rows", p.name));
            }
        }
        next.log = next.new_id();
        let log = log::Log::create(&*self.dir, &log_file(next.log), next.log, out.iter().map(|p| &**p))?;
        Ok((log, since))
    }
}

/// A table without rows, like `t`.
fn empty(t: &Table) -> Table {
    Table::from_rows(t.schema().fields.clone(), &[]).expect("no value is wrong")
}
