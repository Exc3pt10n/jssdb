//! Reading table files, whole or one column at a time.

use crate::dir::{Dir, ReadAt};
use crate::format::{BLOCK, Bytes, crc32c, damaged, read_array, read_column, read_text};
use crate::manifest::{Entry, table_file};
use crate::narrow;
use crate::piece::{self, Index, Pieces, index_size, pieces};
use crate::{Error, Result, format, open_existing, within};
use jssdb_storage::{Column, ColumnData, Dictionary, LoadError, Rows, Source, Table, ZONE_ROWS, Zones, parallel};
use jssdb_types::DataType;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::ops::{Deref, Range};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

/// Systems limit how many files a process may have open, often to 1024. Further tables are read at once.
const MAX_OPEN: usize = 400;
/// Pieces of a compressed column that a thread decodes one after the other.
const GROUP: usize = 8;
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
    /// Of compressed columns.
    indexes: Vec<OnceLock<Arc<Index>>>,
}

type Recent = VecDeque<((u64, usize), Arc<Vec<u8>>)>;

/// Some bytes of a file that were checked.
enum Piece {
    Within(Arc<Vec<u8>>, Range<usize>),
    /// From more than one block.
    Joined(Vec<u8>),
}

impl Deref for Piece {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Piece::Within(block, part) => &block[part.clone()],
            Piece::Joined(bytes) => bytes,
        }
    }
}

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

impl Checked<'_> {
    fn go(&mut self, to: u64) {
        if to / BLOCK as u64 != self.at / BLOCK as u64 {
            self.block.clear();
        }
        self.at = to;
    }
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
    pub(crate) fn open(dir: &dyn Dir, table: &str, entry: &Entry) -> Result<TableFile> {
        let (file, len) = open_existing(dir, &table_file(entry.id))?;
        let mut places = vec![0u64];
        for (f, l) in entry.schema.fields.iter().zip(&entry.layouts) {
            if l.packed.is_some_and(|size| size < index_size(entry.rows)) {
                return format::corrupt("a column is smaller than its index");
            }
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
            indexes: (0..columns).map(|_| OnceLock::new()).collect(),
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
        let l = &e.layouts[i];
        let column = match l.packed {
            None => read_column(field.ty, l, e.rows, more as u64, r)?,
            Some(size) => {
                let c = self.packed_column(i, more)?;
                // The next column begins behind the dictionary and the index.
                r.go(self.places[i] + size);
                c
            }
        };
        if !field.nullable && column.stats().null_count > 0 {
            return format::corrupt(format!("NULL in non-nullable column '{}'", field.name));
        }
        Ok(column)
    }

    fn packed_column(&self, i: usize, more: usize) -> Result<Column> {
        let (field, l) = (&self.entry.schema.fields[i], &self.entry.layouts[i]);
        let index = self.index(i)?;
        let Ok(rows) = usize::try_from(self.entry.rows) else { return format::corrupt("too many rows") };
        let mut all = Pieces::new(field.ty, l.is_encoded(), self.entry.rows.saturating_add(more as u64), l.text)?;
        // The pieces of about a block together, so that few blocks are read twice.
        let (mut groups, mut first) = (Vec::new(), 0);
        for i in 1..index.ends.len() {
            if i - first == GROUP || index.ends[i] - index.ends[first] >= BLOCK as u64 || i == index.ends.len() - 1 {
                groups.push(first..i);
                first = i;
            }
        }
        let decode = |group: Range<usize>| -> Result<Pieces> {
            let range = group.start * ZONE_ROWS..rows.min(group.end * ZONE_ROWS);
            let mut some = Pieces::new(field.ty, l.is_encoded(), range.len() as u64, 0)?;
            let mut r = self.from(i);
            r.go(self.places[i] + index.ends[group.start]);
            let mut bytes = Vec::new();
            for (rows, ends) in pieces(range.len()).zip(index.ends[group.start..=group.end].windows(2)) {
                bytes.clear();
                r.by_ref().take(ends[1] - ends[0]).read_to_end(&mut bytes)?;
                let mut b = Bytes(&bytes);
                some.add(&mut b, rows.len())?;
                if !b.0.is_empty() {
                    return format::corrupt("a piece of a column has a wrong size");
                }
            }
            Ok(some)
        };
        // Not all of them at once, since each is copied into the whole.
        let threads = if groups.len() > 1 { parallel::available() } else { 1 };
        for some in groups.chunks(2 * threads) {
            for group in parallel::map(some.iter().cloned(), threads.min(some.len()), decode) {
                all.append(group?)?;
            }
        }
        if !l.is_encoded() && all.text() != l.text {
            return format::corrupt("wrong size of texts");
        }
        let (data, validity, len) = all.finish(self.read_dictionary(i)?)?;
        let c = Column::from_parts(data, validity, len).map_err(damaged)?;
        // Queries skip pieces because of these, so nothing else would notice.
        if !index.fits(&c) {
            return format::corrupt("wrong bounds in the index of a column");
        }
        Ok(c)
    }

    fn index(&self, column: usize) -> Result<Arc<Index>> {
        if let Some(i) = self.indexes[column].get() {
            return Ok(i.clone());
        }
        let size = index_size(self.entry.rows);
        let before = self.places[column + 1] - self.places[column] - size;
        let bytes = self.bytes_at(self.places[column] + before, size)?;
        let index = Index::read(self.entry.schema.fields[column].ty, &bytes, before)?;
        Ok(self.indexes[column].get_or_init(|| Arc::new(index)).clone())
    }

    fn packed_piece(&self, column: usize, rows: Range<usize>) -> Result<Column> {
        let (field, l) = (&self.entry.schema.fields[column], &self.entry.layouts[column]);
        let index = self.index(column)?;
        let (first, last) = (rows.start / ZONE_ROWS, rows.end.div_ceil(ZONE_ROWS).max(rows.start / ZONE_ROWS));
        let start = first * ZONE_ROWS;
        // Most pieces are wanted as they are. Those of numbers often need not be made wide for that.
        if last == first + 1 && start == rows.start && rows.len() == ZONE_ROWS.min(self.entry.rows as usize - start) {
            let (from, to) = (index.ends[first], index.ends[last]);
            let bytes = self.bytes_at(self.places[column] + from, to - from)?;
            if let Some((data, validity)) = narrow::piece(field.ty, &bytes, rows.len())? {
                return Column::piece_from_parts(data, validity, rows.len(), 0..rows.len()).map_err(damaged);
            }
        }
        let mut all = Pieces::reusing(field.ty, l.is_encoded())?;
        for i in first..last {
            let (from, to) = (index.ends[i], index.ends[i + 1]);
            let bytes = self.bytes_at(self.places[column] + from, to - from)?;
            let mut b = Bytes(&bytes);
            all.add(&mut b, ZONE_ROWS.min(self.entry.rows as usize - i * ZONE_ROWS))?;
            if !b.0.is_empty() {
                return format::corrupt("a piece of a column has a wrong size");
            }
        }
        let len = all.len();
        let wanted = if rows.is_empty() { 0..0 } else { rows.start - start..rows.end - start };
        let (data, validity, _) = all.finish(self.read_dictionary(column)?)?;
        Column::piece_from_parts(data, validity, len, wanted).map_err(damaged)
    }

    /// Some bytes, for reading in pieces.
    fn bytes_at(&self, at: u64, len: u64) -> Result<Piece> {
        // The caller stays within a column, whose size was compared with that of the file.
        let from = (at % BLOCK as u64) as usize;
        if len > 0 && from as u64 + len <= BLOCK as u64 {
            return Ok(Piece::Within(self.block((at / BLOCK as u64) as usize)?, from..from + len as usize));
        }
        let mut out = Vec::with_capacity(len as usize);
        let (mut at, end) = (at, at + len);
        while at < end {
            let block = self.block((at / BLOCK as u64) as usize)?;
            let from = (at % BLOCK as u64) as usize;
            let part = &block[from..block.len().min(from + (end - at) as usize)];
            out.extend_from_slice(part);
            at += part.len() as u64;
        }
        Ok(Piece::Joined(out))
    }

    /// A block that was checked, from those that were read last if it is there.
    fn block(&self, i: usize) -> Result<Arc<Vec<u8>>> {
        let mut all = recent();
        if let Some(e) = all.iter().position(|(k, _)| *k == (self.number, i)).and_then(|p| all.remove(p)) {
            let block = e.1.clone();
            all.push_back(e);
            return Ok(block);
        }
        // The new block takes the memory of the oldest, unless that is being read.
        let oldest = if all.len() >= MAX_RECENT { all.pop_front() } else { None };
        drop(all);
        let mut b = oldest.and_then(|(_, b)| Arc::try_unwrap(b).ok()).unwrap_or_default();
        self.read_block(i, &mut b)?;
        let b = Arc::new(b);
        let mut all = recent();
        all.push_back(((self.number, i), b.clone()));
        // Others may have added some meanwhile.
        if all.len() > MAX_RECENT {
            all.pop_front();
        }
        Ok(b)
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
            Some(_) if l.packed.is_some() => {
                let from = self.places[column] + self.index(column)?.ends.last().expect("never empty");
                let to = self.places[column + 1] - index_size(self.entry.rows);
                Some(piece::dictionary(l, &self.bytes_at(from, to - from)?)?)
            }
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
        if l.packed.is_some() {
            let c = self.packed_piece(column, rows)?;
            if !field.nullable && c.validity().is_some() {
                return format::corrupt(format!("NULL in non-nullable column '{}'", field.name));
            }
            return Ok(c);
        }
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
                let Ok(bytes) = String::from_utf8(bytes.to_vec()) else { return format::corrupt("text is not utf8") };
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
        if self.entry.layouts[column].packed.is_some() {
            return Ok(known.insert(Arc::new(self.index(column)?.zones.clone())).clone());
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
    fn has_zones(&self, column: usize) -> bool {
        self.entry.layouts[column].packed.is_some()
    }
    fn rest(&self) {
        recent().retain(|((n, _), _)| *n != self.number);
    }
    fn bytes(&self, column: usize) -> usize {
        // What it takes in memory counts.
        let size = self.entry.layouts[column].plain_size(self.entry.schema.fields[column].ty, self.entry.rows);
        size.and_then(|s| usize::try_from(s).ok()).unwrap_or(usize::MAX)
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
    // In memory it can be much larger than in the file.
    if entry.plain_size().is_some_and(|s| s <= dir.read_at_once()) || too_many() {
        let columns = fields.map(|(i, _)| file.column(i, 0, &mut r).map(|c| c.narrow().unwrap_or(c)));
        let table = Table::new(entry.schema.clone(), columns.collect::<Result<_>>()?).map_err(format::damaged)?;
        return Ok((with_rules(table, entry), None));
    }
    if check {
        fields.clone().try_for_each(|(i, _)| file.column(i, 0, &mut r).map(drop))?;
    }
    let columns = fields.map(|(i, f)| Column::stored(file.clone(), i, f.ty, rows, f.nullable)).collect();
    let table = Table::new(entry.schema.clone(), columns).map_err(format::damaged)?;
    Ok((with_rules(table, entry), Some(file)))
}

fn with_rules(table: Table, entry: &Entry) -> Table {
    table.with_rules(entry.rules.clone().unwrap_or_default())
}

/// The same table, now that `entry` describes a file with its content before the changes `since`, see
/// `Table::moved_behind`. If that is small or cannot be opened, the table stays as it is. It does not need the new file.
pub(crate) fn moved(dir: &dyn Dir, name: &str, entry: &Entry, table: &Table, since: Option<(Table, Rows)>) -> Table {
    if entry.plain_size().is_some_and(|s| s <= dir.read_at_once()) || too_many() {
        return table.clone();
    }
    match TableFile::open(dir, name, entry) {
        Ok(file) => {
            let (added, gone) = since.unzip();
            let source = Arc::new(file) as Arc<dyn Source>;
            table.moved_behind(&source, entry.rows as usize, added.as_ref(), gone.unwrap_or_default()).unwrap_or_else(|| table.clone())
        }
        Err(_) => table.clone(),
    }
}
