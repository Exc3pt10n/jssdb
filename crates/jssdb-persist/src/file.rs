//! Reading table files, whole or one column at a time.

use crate::dir::{Dir, ReadAt};
use crate::format::{BLOCK, crc32c, read_column};
use crate::manifest::{Entry, table_file};
use crate::{Error, Result, format, open_existing, within};
use jssdb_storage::{Column, LoadError, Source, Table};
use std::io::{self, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Systems limit how many files a process may have open, often to 1024. Further tables are read at once.
const MAX_OPEN: usize = 400;
static OPEN: AtomicUsize = AtomicUsize::new(0);

/// A table file that stays open, so that its columns can be read later. That goes on working when the file
/// has been removed, because older snapshots may still need it.
pub(crate) struct TableFile {
    file: Box<dyn ReadAt>,
    /// The name of the file and of the table, for messages.
    name: String,
    entry: Entry,
    /// Where each column starts, and the end of the last.
    places: Vec<u64>,
}

impl Drop for TableFile {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Passes on the bytes of a file from `at` on, each only after checking the block it is in.
struct Checked<'a> {
    file: &'a TableFile,
    at: u64,
    /// The block that contains `at`, once it is read.
    block: Vec<u8>,
}

impl Read for Checked<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let within = (self.at % BLOCK as u64) as usize;
        if self.block.is_empty() || within == 0 {
            if self.at >= self.file.len() {
                return Ok(0);
            }
            self.file.read_block((self.at / BLOCK as u64) as usize, &mut self.block)?;
        }
        (&self.block[within..]).read(out).inspect(|n| self.at += *n as u64)
    }
}

impl TableFile {
    /// Compare the size with the description, but do not read anything.
    fn open(dir: &dyn Dir, table: &str, entry: &Entry) -> Result<TableFile> {
        let (file, len) = open_existing(dir, &table_file(entry.id))?;
        let mut places = vec![0u64];
        for (f, l) in entry.schema.fields.iter().zip(&entry.layouts) {
            let end = l.size(f.ty, entry.rows).and_then(|n| places.last()?.checked_add(n));
            places.push(end.unwrap_or(u64::MAX));
        }
        if places.last() != Some(&len) {
            return format::corrupt("size does not match the described columns");
        }
        if entry.size().is_none() {
            return format::corrupt("wrong number of blocks");
        }
        // Counted here, since dropping it counts, too.
        OPEN.fetch_add(1, Ordering::Relaxed);
        Ok(TableFile { file, name: format!("{} (table '{table}')", table_file(entry.id)), entry: entry.clone(), places })
    }

    fn len(&self) -> u64 {
        *self.places.last().expect("never empty")
    }

    /// Read a block and compare its checksum.
    fn read_block(&self, i: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let start = (i * BLOCK) as u64;
        out.resize((self.len() - start).min(BLOCK as u64) as usize, 0);
        let mut done = 0;
        while done < out.len() {
            match self.file.read_at(start + done as u64, &mut out[done..]) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if crc32c(out) != self.entry.blocks[i] {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "block checksum mismatch"));
        }
        Ok(())
    }

    fn from(&self, column: usize) -> Checked<'_> {
        Checked { file: self, at: self.places[column], block: Vec::new() }
    }

    /// Read a column, at whose beginning `r` is.
    fn column(&self, i: usize, more: usize, r: &mut Checked) -> Result<Column> {
        let (field, e) = (&self.entry.schema.fields[i], &self.entry);
        let column = read_column(field.ty, &e.layouts[i], e.rows, more as u64, r)?;
        if !field.nullable && column.stats().null_count > 0 {
            return format::corrupt(format!("NULL in non-nullable column '{}'", field.name));
        }
        Ok(column)
    }

    /// Compare all checksums, until `stop` says so.
    pub fn verify(&self, stop: &dyn Fn() -> bool) -> Result<()> {
        let mut block = Vec::new();
        for i in 0..self.entry.blocks.len() {
            if stop() {
                break;
            }
            self.read_block(i, &mut block).map_err(|e| within(&self.name, e.into()))?;
        }
        Ok(())
    }
}

impl Source for TableFile {
    fn read(&self, column: usize, more: usize) -> std::result::Result<Column, LoadError> {
        self.column(column, more, &mut self.from(column)).map_err(|e| {
            let damaged = matches!(e, Error::Corrupt(_));
            LoadError { damaged, message: within(&self.name, e).to_string() }
        })
    }
    fn bytes(&self, column: usize) -> usize {
        (self.places[column + 1] - self.places[column]) as usize
    }
}

fn too_many() -> bool {
    OPEN.load(Ordering::Relaxed) >= MAX_OPEN
}

/// A table whose columns are read when they are needed, with its file, or a small one that is read now.
/// `check` reads all columns now, but does not keep those of a large one.
pub(crate) fn open(dir: &dyn Dir, name: &str, entry: &Entry, check: bool) -> Result<(Table, Option<Arc<TableFile>>)> {
    let file = Arc::new(TableFile::open(dir, name, entry)?);
    let Ok(rows) = usize::try_from(entry.rows) else { return format::corrupt("too many rows") };
    let fields = entry.schema.fields.iter().enumerate();
    let mut r = file.from(0);
    if file.len() <= dir.read_at_once() || too_many() {
        let columns = fields.map(|(i, _)| file.column(i, 0, &mut r).map(|c| c.narrow().unwrap_or(c)));
        let table = Table::new(entry.schema.clone(), columns.collect::<Result<_>>()?).map_err(format::damaged)?;
        return Ok((table, None));
    }
    if check {
        fields.clone().try_for_each(|(i, _)| file.column(i, 0, &mut r).map(drop))?;
    }
    let columns = fields.map(|(i, f)| Column::stored(file.clone(), i, f.ty, rows, f.nullable)).collect();
    let table = Table::new(entry.schema.clone(), columns).map_err(format::damaged)?;
    Ok((table, Some(file)))
}

/// The same table, now that `entry` describes a file with its content. If that is small or cannot be opened, the table
/// stays as it is. It does not need the new file.
pub(crate) fn moved(dir: &dyn Dir, name: &str, entry: &Entry, table: &Table) -> Table {
    if entry.size().is_some_and(|s| s <= dir.read_at_once()) || too_many() {
        return table.clone();
    }
    match TableFile::open(dir, name, entry) {
        Ok(file) => table.moved_to(&(Arc::new(file) as Arc<dyn Source>)),
        Err(_) => table.clone(),
    }
}
