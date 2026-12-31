//! Reading table files, whole or one column at a time.

use crate::dir::{Dir, ReadAt};
use crate::format::{BLOCK, crc32c, damaged, read_array, read_column, read_text};
use crate::manifest::{Entry, table_file};
use crate::{Error, Result, format, open_existing, within};
use jssdb_storage::{Column, ColumnData, Dictionary, LoadError, Source, Table, ZONE_ROWS, Zones, parallel};
use jssdb_types::DataType;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::ops::Range;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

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
    /// Names it in `RECENT`.
    number: u64,
    /// Of the columns that were read in pieces, as soon as they are known.
    dictionaries: Vec<OnceLock<Option<Dictionary>>>,
    zones: Vec<Mutex<Option<Arc<Zones>>>>,
}

type Recent = VecDeque<((u64, usize), Arc<Vec<u8>>)>;

/// Blocks that were read and checked last, for all files. Pieces of a column are smaller than a block, and
/// several columns are read in turn.
static RECENT: Mutex<Recent> = Mutex::new(VecDeque::new());
const MAX_RECENT: usize = 64;

fn recent() -> MutexGuard<'static, Recent> {
    RECENT.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for TableFile {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Ordering::Relaxed);
        self.rest();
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
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (number, columns) = (NEXT.fetch_add(1, Ordering::Relaxed), entry.schema.fields.len());
        Ok(TableFile {
            file,
            name: format!("{} (table '{table}')", table_file(entry.id)),
            entry: entry.clone(),
            places,
            number,
            dictionaries: (0..columns).map(|_| OnceLock::new()).collect(),
            zones: (0..columns).map(|_| Mutex::default()).collect(),
        })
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

    /// Some bytes, for reading in pieces.
    fn bytes_at(&self, at: u64, len: u64) -> Result<Vec<u8>> {
        // The caller stays within a column, whose size was compared with that of the file.
        let mut out = Vec::with_capacity(len as usize);
        let (mut at, end) = (at, at + len);
        while at < end {
            let i = (at / BLOCK as u64) as usize;
            let known = {
                let mut all = recent();
                let place = all.iter().position(|(k, _)| *k == (self.number, i));
                place.and_then(|p| all.remove(p)).map(|e| {
                    let block = e.1.clone();
                    all.push_back(e);
                    block
                })
            };
            let block = match known {
                Some(b) => b,
                None => {
                    let mut b = Vec::new();
                    self.read_block(i, &mut b)?;
                    let b = Arc::new(b);
                    let mut all = recent();
                    all.push_back(((self.number, i), b.clone()));
                    if all.len() > MAX_RECENT {
                        all.pop_front();
                    }
                    b
                }
            };
            let from = (at % BLOCK as u64) as usize;
            let part = &block[from..block.len().min(from + (end - at) as usize)];
            out.extend_from_slice(part);
            at += part.len() as u64;
        }
        Ok(out)
    }

    /// Where the values of a column start, behind the validity.
    fn values_at(&self, column: usize) -> u64 {
        self.places[column] + if self.entry.layouts[column].validity { 8 * self.entry.rows.div_ceil(64) } else { 0 }
    }

    fn read_dictionary(&self, column: usize) -> Result<Option<Dictionary>> {
        if let Some(d) = self.dictionaries[column].get() {
            return Ok(d.clone());
        }
        let l = &self.entry.layouts[column];
        let d = match l.entries {
            None => None,
            Some(entries) => {
                let mut r = Checked { file: self, at: self.values_at(column) + 4 * self.entry.rows, block: Vec::new() };
                let (offsets, bytes) = read_text(&mut r, entries, 0, l.text)?;
                Some(Dictionary::from_parts(offsets, bytes).map_err(damaged)?)
            }
        };
        Ok(self.dictionaries[column].get_or_init(|| d).clone())
    }

    fn read_piece(&self, column: usize, rows: Range<usize>) -> Result<Column> {
        let (field, l) = (&self.entry.schema.fields[column], &self.entry.layouts[column]);
        assert!(rows.start <= rows.end && rows.end as u64 <= self.entry.rows, "rows outside the file");
        // Bits are stored in words, so begin with one.
        let start = rows.start / 64 * 64;
        let (len, wanted) = (rows.end - start, rows.start - start..rows.end - start);
        let words = |at: u64| -> Result<Vec<u64>> {
            let n = len.div_ceil(64) as u64;
            let mut v = read_array(&mut &*self.bytes_at(at + start as u64 / 8, 8 * n)?, n, 0, u64::from_le_bytes)?;
            // The rest of the last word belongs to other rows, unless the column ends here.
            if let Some(last) = v.last_mut().filter(|_| len % 64 > 0 && (rows.end as u64) < self.entry.rows) {
                *last &= !(!0 << (len % 64));
            }
            Ok(v)
        };
        let validity = l.validity.then(|| words(self.places[column])).transpose()?;
        let (at, from, n) = (self.values_at(column), start as u64, len as u64);
        let data = match (field.ty, l.entries) {
            (DataType::Bool, _) => ColumnData::Bool(words(at)?),
            (DataType::Int64, _) => {
                ColumnData::Int64(read_array(&mut &*self.bytes_at(at + 8 * from, 8 * n)?, n, 0, i64::from_le_bytes)?.into())
            }
            (DataType::Float64, _) => {
                let f = |b| f64::from_bits(u64::from_le_bytes(b));
                ColumnData::Float64(read_array(&mut &*self.bytes_at(at + 8 * from, 8 * n)?, n, 0, f)?.into())
            }
            (DataType::Utf8, None) => {
                let ends = read_array(&mut &*self.bytes_at(at + 8 * from, 8 * (n + 1))?, n + 1, 0, u64::from_le_bytes)?;
                let (first, last) = (ends[0], ends[len]);
                let edges = (from > 0 || first == 0) && (rows.end as u64 != self.entry.rows || last == l.text);
                if !ends.is_sorted() || last > l.text || !edges {
                    return format::corrupt("invalid text offsets");
                }
                let bytes = self.bytes_at(at + 8 * (self.entry.rows + 1) + first, last - first)?;
                let Ok(bytes) = String::from_utf8(bytes) else { return format::corrupt("text is not utf8") };
                let offsets: Vec<usize> = ends.iter().map(|e| (e - first) as usize).collect();
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
            (DataType::Utf8, Some(_)) => {
                let codes = read_array(&mut &*self.bytes_at(at + 4 * from, 4 * n)?, n, 0, u32::from_le_bytes)?;
                let dictionary = self.read_dictionary(column)?.expect("there are entries");
                ColumnData::Dictionary { codes: codes.into(), dictionary }
            }
        };
        let c = Column::piece_from_parts(data, validity, len, wanted).map_err(damaged)?;
        if !field.nullable && c.validity().is_some() {
            return format::corrupt(format!("NULL in non-nullable column '{}'", field.name));
        }
        Ok(c)
    }

    fn read_zones(&self, column: usize) -> Result<Arc<Zones>> {
        // Whoever else needs them waits, instead of reading everything, too.
        let mut known = self.zones[column].lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(z) = &*known {
            return Ok(z.clone());
        }
        let mut all = Zones::None;
        if matches!(self.entry.schema.fields[column].ty, DataType::Int64 | DataType::Float64) {
            let rows = self.entry.rows as usize;
            let pieces = (0..rows).step_by(ZONE_ROWS).map(|start| start..rows.min(start + ZONE_ROWS));
            let zones = parallel::map(pieces, parallel::available(), |r| self.read_piece(column, r).map(|c| Zones::of(&c)));
            for z in zones {
                all.extend(&z?);
            }
        }
        Ok(known.insert(Arc::new(all)).clone())
    }

    /// Say which file it is.
    fn named<T>(&self, r: Result<T>) -> std::result::Result<T, LoadError> {
        r.map_err(|e| {
            let damaged = matches!(e, Error::Corrupt(_));
            LoadError { damaged, message: within(&self.name, e).to_string() }
        })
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
        self.named(self.column(column, more, &mut self.from(column)))
    }
    fn piece(&self, column: usize, rows: Range<usize>) -> std::result::Result<Column, LoadError> {
        self.named(self.read_piece(column, rows))
    }
    fn dictionary(&self, column: usize) -> std::result::Result<Option<Dictionary>, LoadError> {
        self.named(self.read_dictionary(column))
    }
    fn zones(&self, column: usize) -> std::result::Result<Arc<Zones>, LoadError> {
        self.named(self.read_zones(column))
    }
    fn rest(&self) {
        recent().retain(|((n, _), _)| *n != self.number);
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
