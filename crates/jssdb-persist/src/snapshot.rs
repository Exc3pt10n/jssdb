//! The files of the database at one moment, for backups of a store that goes on working.
//!
//! Table files never change and can be read after they were removed, if somebody has them open. Of the log,
//! only the end changes. So copying the files takes no longer pause than opening them.

use crate::dir::{Dir, ReadAt};
use crate::format::{BLOCK, corrupt, crc32c};
use crate::manifest::{Entry, log_file, table_file};
use crate::{Error, MANIFEST, Result, Store, log, open_existing, within};
use std::sync::Arc;

/// So many table files are opened at most, since systems limit that. Others may be gone when it is their turn.
const MAX_OPEN: usize = 200;

/// What the database consists of at one moment. Later changes do not touch it. It keeps the directory locked.
pub struct Snapshot {
    dir: Arc<dyn Dir>,
    parts: Vec<Part>,
}

/// One file of a `Snapshot`.
pub struct Part {
    /// As it must be called in the directory of the copy.
    pub name: String,
    /// Stands for the content of a table file, which never changes, so a copy of it is good for all later snapshots
    /// that name the same. It tells files of different databases apart, too. `None` for the other files.
    pub print: Option<String>,
    source: Source,
}

enum Source {
    Manifest(Vec<u8>),
    Log { id: u64, file: Box<dyn ReadAt>, end: u64, seal: Vec<u8> },
    Table(Entry, Option<Box<dyn ReadAt>>),
}

/// Changes with any block of the file, also where its length and id are the same.
fn print(e: &Entry) -> String {
    let mix = |h: u64, n: u64| (h ^ n).wrapping_mul(0x9E37_79B9_7F4A_7C15).rotate_left(29);
    let blocks = e.blocks.iter().fold(e.rows, |h, b| mix(h, u64::from(*b)));
    format!("{}-{}-{:016x}", e.id, e.blocks.len(), mix(blocks, e.size().unwrap_or(0)))
}

impl Store {
    /// The files as they are now, with every acknowledged change. This takes a moment, however large they are; only
    /// copying them takes long, and the store can be used meanwhile. `has` says of which table files there is a copy
    /// already, by `Part::print`, so that they need not be opened. They are in the result nevertheless.
    ///
    /// Fails if an earlier write could not be taken back.
    pub fn snapshot(&mut self, has: impl Fn(&str) -> bool) -> Result<Snapshot> {
        self.ready()?;
        let mut parts = vec![Part { name: MANIFEST.into(), print: None, source: Source::Manifest(self.manifest.encode()) }];
        let name = log_file(self.manifest.log);
        let (file, _) = open_existing(&*self.dir, &name).map_err(|e| within(&name, e))?;
        let (end, seal) = self.log.sealed_end();
        parts.push(Part { name, print: None, source: Source::Log { id: self.manifest.log, file, end, seal } });
        let mut open = 0;
        for e in self.manifest.tables.values() {
            let (name, print) = (table_file(e.id), print(e));
            let mut file = None;
            if open < MAX_OPEN && !has(&print) {
                file = Some(open_existing(&*self.dir, &name).map_err(|e| within(&name, e))?.0);
                open += 1;
            }
            parts.push(Part { name, print: Some(print), source: Source::Table(e.clone(), file) });
        }
        Ok(Snapshot { dir: self.dir.clone(), parts })
    }
}

impl Snapshot {
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    /// Hand the content of a file to `out`, in order and piece by piece. Every piece has been compared with its checksum before, so
    /// damage ends up in no copy: it makes this fail with `Corrupt`.
    ///
    /// Returns `false`, before anything was handed over, if the store has removed the file meanwhile. That happens only with more than
    /// 200 new tables. Then take another snapshot.
    pub fn read(&self, part: &Part, out: &mut dyn FnMut(&[u8]) -> Result<()>) -> Result<bool> {
        let fail = |e| within(&part.name, e);
        match &part.source {
            Source::Manifest(bytes) => out(bytes)?,
            Source::Log { id, file, end, seal } => {
                let mut bytes = vec![0; *end as usize];
                fill(&**file, 0, &mut bytes).map_err(fail)?;
                let scan = log::scan(&bytes, *id).map_err(fail)?;
                if scan.discarded > 0 {
                    return corrupt(format!("{}: an acknowledged entry is broken", part.name));
                }
                out(&bytes)?;
                out(seal)?;
            }
            Source::Table(entry, file) => {
                let opened;
                let file = match file {
                    Some(f) => f,
                    None => match self.dir.open_to_read(&part.name) {
                        Ok((f, _)) => {
                            opened = f;
                            &opened
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                        Err(e) => return Err(fail(e.into())),
                    },
                };
                let Some(size) = entry.size() else { return corrupt(format!("{}: wrong number of blocks", part.name)) };
                let mut block = vec![0; BLOCK];
                for (i, crc) in entry.blocks.iter().enumerate() {
                    let at = (i * BLOCK) as u64;
                    block.truncate((size - at).min(BLOCK as u64) as usize);
                    fill(&**file, at, &mut block).map_err(fail)?;
                    if crc32c(&block) != *crc {
                        return corrupt(format!("{}: checksum mismatch in block {i}", part.name));
                    }
                    out(&block)?;
                }
            }
        }
        Ok(true)
    }
}

fn fill(file: &dyn ReadAt, mut at: u64, mut out: &mut [u8]) -> Result<()> {
    while !out.is_empty() {
        match file.read_at(at, out) {
            Ok(0) => return corrupt("the file is too short"),
            Ok(n) => {
                at += n as u64;
                out = &mut out[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Error::from(e)),
        }
    }
    Ok(())
}
