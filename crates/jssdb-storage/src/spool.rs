//! Tables that are not in memory as a whole although no table file has them yet: what a loader has read so far, and
//! a table with another one behind it. They are made to be written to a table file, piece by piece.

use crate::chunks::join;
use crate::dictionary::max_distinct;
use crate::piece::{bare, collect};
use crate::scratch::{Scratch, failed};
use crate::{Bits, Chunk, Column, ColumnData, Database, Dictionary, LoadError, Plain, Source, Table, ZONE_ROWS, Zones, parallel};
use jssdb_types::{DataType, Field, Result, Schema, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::ErrorKind::InvalidData;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

/// Most entries of a dictionary.
const MAX_ENTRIES: usize = 1 << 16;

/// What a loader may keep in memory. The rest goes to a temporary file.
#[derive(Clone, Copy, Debug)]
pub struct Room<'a> {
    pub bytes: usize,
    /// Where the file is, see `Scratch::new`.
    pub dir: Option<&'a Path>,
}

impl Default for Room<'_> {
    /// No limit.
    fn default() -> Self {
        Room { bytes: usize::MAX, dir: None }
    }
}

/// Collects the chunks that loaders make, on any number of threads.
pub struct Spool<'a> {
    room: Room<'a>,
    held: AtomicUsize,
    file: Mutex<Option<Arc<Scratch>>>,
}

/// A chunk that a `Spool` has taken.
pub struct Part(Place);

enum Place {
    Memory(Chunk),
    File(InFile),
    /// Of another table.
    Column(Column),
    /// So many times the same value.
    Same(DataType, Value, usize),
}

/// NULL flags if there is any NULL, and values, or the ends of texts and all texts.
struct InFile {
    file: Arc<Scratch>,
    ty: DataType,
    at: u64,
    rows: usize,
    nulls: bool,
    text: usize,
}

fn put<T: Copy, const N: usize>(out: &mut Vec<u8>, values: &[T], f: impl Fn(T) -> [u8; N]) {
    values.iter().for_each(|v| out.extend(f(*v)));
}

fn words(bytes: &[u8]) -> impl Iterator<Item = u64> {
    bytes.as_chunks::<8>().0.iter().map(|w| u64::from_ne_bytes(*w))
}

impl InFile {
    fn write(file: Arc<Scratch>, c: &Chunk) -> Result<InFile> {
        let mut out = Vec::with_capacity(c.bytes());
        if c.nulls {
            put(&mut out, &c.validity, u64::to_ne_bytes);
        }
        let mut text = 0;
        match &c.data {
            Plain::Bool(b) => put(&mut out, b, u64::to_ne_bytes),
            Plain::Int64(d) => put(&mut out, d, i64::to_ne_bytes),
            Plain::Float64(d) => put(&mut out, d, |x| x.to_bits().to_ne_bytes()),
            Plain::Utf8 { offsets, bytes } => {
                put(&mut out, offsets, |o| (o as u64).to_ne_bytes());
                out.extend(bytes.as_bytes());
                text = bytes.len();
            }
        }
        let at = file.write(&out)?;
        Ok(InFile { file, ty: c.data.data_type(), at, rows: c.len, nulls: c.nulls, text })
    }

    fn bytes(&self) -> usize {
        let bits = self.rows.div_ceil(64) * 8;
        let values = match self.ty {
            DataType::Bool => bits,
            DataType::Utf8 => 8 * (self.rows + 1) + self.text,
            _ => 8 * self.rows,
        };
        values + if self.nulls { bits } else { 0 }
    }

    /// Without statistics.
    fn read(&self, rows: Range<usize>) -> Result<Column> {
        let start = rows.start / 64 * 64;
        let len = rows.end - start;
        let bits = |at: u64| -> Result<Bits> {
            let bytes = self.file.read(at + start as u64 / 8, len.div_ceil(64) * 8)?;
            let mut out: Bits = words(&bytes).collect();
            if let Some(last) = out.last_mut().filter(|_| len % 64 > 0) {
                *last &= !(!0 << (len % 64));
            }
            Ok(out)
        };
        let validity = if self.nulls { Some(bits(self.at)?) } else { None };
        let at = self.at + if self.nulls { 8 * self.rows.div_ceil(64) as u64 } else { 0 };
        let numbers = |n: usize| self.file.read(at + 8 * start as u64, 8 * n);
        let data = match self.ty {
            DataType::Bool => ColumnData::Bool(bits(at)?),
            DataType::Int64 => ColumnData::Int64(words(&numbers(len)?).map(|w| w as i64).collect::<Vec<_>>().into()),
            DataType::Float64 => ColumnData::Float64(words(&numbers(len)?).map(f64::from_bits).collect::<Vec<_>>().into()),
            DataType::Utf8 => {
                let mut offsets: Vec<usize> = words(&numbers(len + 1)?).map(|w| w as usize).collect();
                let (first, last) = (offsets[0], offsets[len]);
                offsets.iter_mut().for_each(|o| *o -= first);
                let bytes = self.file.read(at + 8 * (self.rows as u64 + 1) + first as u64, last - first)?;
                let bytes = String::from_utf8(bytes).map_err(|_| failed(InvalidData.into()))?;
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
        };
        let c = bare(data, validity, len);
        Ok(if rows.start == start { c } else { c.piece(rows.start - start..len)? })
    }
}

impl Place {
    fn rows(&self) -> usize {
        match self {
            Place::Memory(c) => c.len,
            Place::File(f) => f.rows,
            Place::Column(c) => c.len(),
            Place::Same(.., n) => *n,
        }
    }
}

impl<'a> Spool<'a> {
    pub fn new(room: Room<'a>) -> Self {
        Spool { room, held: AtomicUsize::new(0), file: Mutex::default() }
    }

    pub fn put(&self, chunk: Chunk) -> Result<Part> {
        if self.take(chunk.bytes()) {
            return Ok(Part(Place::Memory(chunk)));
        }
        InFile::write(self.open()?, &chunk).map(|f| Part(Place::File(f)))
    }

    /// Whether there is room for so many more bytes, which are taken then.
    fn take(&self, bytes: usize) -> bool {
        let fits = |held: usize| held.checked_add(bytes).filter(|sum| *sum <= self.room.bytes);
        self.held.try_update(Ordering::Relaxed, Ordering::Relaxed, fits).is_ok()
    }

    fn open(&self) -> Result<Arc<Scratch>> {
        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(match &*file {
            Some(f) => f.clone(),
            None => file.insert(Arc::new(Scratch::new(self.room.dir)?)).clone(),
        })
    }

    /// The same value in many rows. If there is no room for these, they are not written anywhere.
    pub fn repeat(&self, ty: DataType, v: &Value, rows: usize) -> Result<Vec<Part>> {
        let one = Column::from_values(ty, [v.clone()])?.to_chunk()?;
        if !self.take(one.bytes().saturating_mul(rows)) {
            self.open()?;
            return Ok(vec![Part(Place::Same(ty, v.clone(), rows))]);
        }
        let piece = |from: usize| Ok(Part(Place::Memory(same(ty, v, ZONE_ROWS.min(rows - from)).to_chunk()?)));
        (0..rows).step_by(ZONE_ROWS).map(piece).collect()
    }

    /// Put the columns of a table behind the parts of each.
    pub fn put_table(&self, table: &Table, parts: &mut [Vec<Part>]) -> Result<()> {
        for (c, parts) in table.columns().iter().zip(parts) {
            for from in (0..table.rows()).step_by(ZONE_ROWS) {
                parts.push(self.put(c.piece(from..table.rows().min(from + ZONE_ROWS))?.to_chunk()?)?);
            }
        }
        Ok(())
    }

    /// The table that has the rows of all parts of each column in order. If some are in the file, they stay there, and
    /// text is encoded where `Table::encode_text` would do that.
    pub fn table(self, fields: Vec<Field>, columns: Vec<Vec<Part>>, threads: usize) -> Result<Table> {
        let work = fields.iter().map(|f| f.ty).zip(columns);
        if self.file.into_inner().unwrap_or_else(PoisonError::into_inner).is_none() {
            let columns = parallel::map(work, threads.min(fields.len()), |(ty, parts)| {
                let mut chunks: Vec<_> = parts.into_iter().map(|p| match p.0 {
                    Place::Memory(c) => c,
                    _ => unreachable!("there is no file"),
                }).collect();
                if chunks.is_empty() {
                    chunks.push(Chunk::empty(ty));
                }
                join(chunks)
            });
            return Table::new(Schema::new(fields), columns);
        }
        let mut all = vec![];
        for (ty, parts) in work {
            let mut c = Pieces::of(ty, parts);
            c.coder = c.worth_encoding(threads)?.map(Coder::new);
            all.push(c);
        }
        Pieced::table(Schema::new(fields), all)
    }
}

/// A column that consists of several.
struct Pieces {
    ty: DataType,
    parts: Vec<Place>,
    /// The first row of each, and the end of the last.
    starts: Vec<usize>,
    nulls: bool,
    coder: Option<Coder>,
    zones: OnceLock<Arc<Zones>>,
}

impl Pieces {
    fn new(ty: DataType, mut parts: Vec<Place>, nulls: bool) -> Pieces {
        parts.retain(|p| p.rows() > 0);
        let mut starts = vec![0];
        parts.iter().for_each(|p| starts.push(starts[starts.len() - 1] + p.rows()));
        Pieces { ty, parts, starts, nulls, coder: None, zones: OnceLock::new() }
    }

    fn of(ty: DataType, parts: Vec<Part>) -> Pieces {
        let nulls = parts.iter().any(|p| match &p.0 {
            Place::Memory(c) => c.nulls,
            Place::File(f) => f.nulls,
            Place::Same(_, v, _) => *v == Value::Null,
            Place::Column(c) => c.may_have_nulls(),
        });
        let parts = parts.into_iter().map(|p| match p.0 {
            Place::Memory(c) => Place::Column(bare(c.data.into(), c.nulls.then_some(c.validity), c.len)),
            p => p,
        });
        Pieces::new(ty, parts.collect(), nulls)
    }

    fn rows(&self) -> usize {
        self.starts[self.parts.len()]
    }

    /// Rows of one part, without statistics.
    fn part(&self, i: usize, rows: Range<usize>) -> std::result::Result<Column, LoadError> {
        match &self.parts[i] {
            Place::Column(c) => c.piece(rows),
            Place::Same(ty, v, _) => Ok(same(*ty, v, rows.len())),
            Place::File(f) => f.read(rows).map_err(|e| LoadError { damaged: false, message: e.to_string() }),
            Place::Memory(_) => unreachable!("made a column"),
        }
    }

    fn piece(&self, rows: Range<usize>) -> std::result::Result<Column, LoadError> {
        let first = self.starts.partition_point(|s| *s <= rows.start).max(1) - 1;
        let mut parts = vec![];
        for i in (first..self.parts.len()).take_while(|i| self.starts[*i] < rows.end) {
            let start = self.starts[i];
            let c = self.part(i, rows.start.max(start) - start..rows.end.min(self.starts[i + 1]) - start)?;
            let all = std::iter::once(0..c.len()).collect();
            parts.push((c, all));
        }
        let c = collect(self.ty, &parts, false);
        Ok(match &self.coder {
            Some(coder) => coder.encode(&c),
            None => c,
        })
    }

    /// All rows with statistics. Besides them only a small piece at a time is in memory.
    fn whole(&self) -> std::result::Result<Column, LoadError> {
        let rows = self.rows();
        let mut data = match (self.ty, &self.coder) {
            (DataType::Bool, _) => Plain::Bool(Vec::with_capacity(rows.div_ceil(64))),
            (DataType::Int64, _) => Plain::Int64(Vec::with_capacity(rows)),
            (DataType::Float64, _) => Plain::Float64(Vec::with_capacity(rows)),
            (DataType::Utf8, None) => {
                let mut offsets = Vec::with_capacity(rows + 1);
                offsets.push(0);
                Plain::Utf8 { offsets, bytes: String::new() }
            }
            (DataType::Utf8, Some(_)) => Plain::Bool(vec![]),
        };
        let mut codes: Vec<u32> = Vec::with_capacity(if self.coder.is_some() { rows } else { 0 });
        let (mut validity, mut nulls): (Bits, bool) = (Vec::with_capacity(rows.div_ceil(64)), false);
        for start in (0..rows).step_by(ZONE_ROWS) {
            let c = self.piece(start..rows.min(start + ZONE_ROWS))?;
            // All pieces but the last fill their words.
            match c.validity() {
                Some(v) => validity.extend(v),
                None => validity.extend((0..c.len().div_ceil(64)).map(|w| u64::MAX >> (64 - (c.len() - w * 64).min(64)))),
            }
            nulls |= c.validity().is_some();
            if let ColumnData::Dictionary { codes: more, .. } = c.data() && self.coder.is_some() {
                codes.extend(more.iter());
                continue;
            }
            let chunk = c.to_chunk().map_err(|e| LoadError { damaged: false, message: e.to_string() })?;
            match (&mut data, chunk.data) {
                (Plain::Bool(all), Plain::Bool(more)) => all.extend(more),
                (Plain::Int64(all), Plain::Int64(more)) => all.extend(more),
                (Plain::Float64(all), Plain::Float64(more)) => all.extend(more),
                (Plain::Utf8 { offsets, bytes }, Plain::Utf8 { offsets: o, bytes: b }) => {
                    offsets.extend(o[1..].iter().map(|o| o + bytes.len()));
                    bytes.push_str(&b);
                }
                _ => unreachable!("all pieces have the type of the column"),
            }
        }
        let data = match &self.coder {
            Some(coder) => ColumnData::Dictionary { codes: codes.into(), dictionary: coder.dictionary.clone() },
            None => data.into(),
        };
        Ok(Column::assemble(data, nulls.then_some(validity), rows))
    }

    /// The dictionary, if there are so few texts that it pays.
    fn worth_encoding(&self, threads: usize) -> Result<Option<Dictionary>> {
        let most = max_distinct(self.rows());
        if self.ty != DataType::Utf8 || most == 0 {
            return Ok(None);
        }
        let (all, over) = (Mutex::new(HashSet::<String>::new()), AtomicBool::new(false));
        let done = parallel::map(0..self.parts.len(), threads, |i| {
            for start in (0..self.parts[i].rows()).step_by(ZONE_ROWS) {
                if over.load(Ordering::Relaxed) {
                    break;
                }
                let c = self.part(i, start..self.parts[i].rows().min(start + ZONE_ROWS))?;
                let mine: HashSet<&str> = (0..c.len()).filter_map(|r| c.text(r)).collect();
                let mut all = all.lock().expect("no thread panicked");
                for s in mine {
                    if !all.contains(s) {
                        all.insert(s.into());
                    }
                }
                over.fetch_or(all.len() > most, Ordering::Relaxed);
            }
            Ok::<_, LoadError>(())
        });
        done.into_iter().collect::<std::result::Result<(), _>>()?;
        if over.into_inner() {
            return Ok(None);
        }
        let mut all: Vec<String> = all.into_inner().expect("no thread panicked").into_iter().collect();
        all.sort_unstable();
        Ok(Some(Dictionary::from_sorted(all.iter().map(|s| &**s))))
    }
}

/// Finds the codes of texts.
pub struct Coder {
    dictionary: Dictionary,
    codes: HashMap<String, u32>,
}

impl Coder {
    pub fn new(dictionary: Dictionary) -> Coder {
        let codes = (0..dictionary.len() as u32).map(|c| (dictionary.get(c).to_string(), c)).collect();
        Coder { dictionary, codes }
    }

    pub fn dictionary(&self) -> &Dictionary {
        &self.dictionary
    }

    /// The same texts as codes of this dictionary, which must have them all. Without statistics.
    pub fn encode(&self, c: &Column) -> Column {
        let code = |s: &str| *self.codes.get(s).expect("the dictionary has all texts");
        let codes: Vec<u32> = match c.data() {
            ColumnData::Dictionary { codes, dictionary } if std::ptr::eq(dictionary.bytes(), self.dictionary.bytes()) => codes.to_vec(),
            ColumnData::Dictionary { codes, dictionary } => {
                // A text that is not used need not be known.
                let known: Vec<_> = (0..dictionary.len() as u32).map(|i| self.codes.get(dictionary.get(i))).collect();
                let one = |(r, old): (usize, &u32)| c.text(r).map_or(0, |_| *known[*old as usize].expect("the dictionary has all texts"));
                codes.iter().enumerate().map(one).collect()
            }
            _ => (0..c.len()).map(|r| c.text(r).map_or(0, code)).collect(),
        };
        let data = ColumnData::Dictionary { codes: codes.into(), dictionary: self.dictionary.clone() };
        bare(data, c.validity().map(<[u64]>::to_vec), c.len())
    }
}

/// The columns of a table.
struct Pieced(Vec<Pieces>);

impl Pieced {
    fn table(schema: Schema, columns: Vec<Pieces>) -> Result<Table> {
        let about: Vec<_> = columns.iter().map(|c| (c.ty, c.rows(), c.nulls)).collect();
        let source: Arc<dyn Source> = Arc::new(Pieced(columns));
        let columns = about.into_iter().enumerate().map(|(i, (ty, rows, nulls))| Column::stored(source.clone(), i, ty, rows, nulls));
        Table::new(schema, columns.collect())
    }
}

impl Source for Pieced {
    fn read(&self, column: usize, _: usize) -> std::result::Result<Column, LoadError> {
        self.0[column].whole()
    }
    fn piece(&self, column: usize, rows: Range<usize>) -> std::result::Result<Column, LoadError> {
        self.0[column].piece(rows)
    }
    fn dictionary(&self, column: usize) -> std::result::Result<Option<Dictionary>, LoadError> {
        Ok(self.0[column].coder.as_ref().map(|c| c.dictionary.clone()))
    }
    fn zones(&self, column: usize) -> std::result::Result<Arc<Zones>, LoadError> {
        let c = &self.0[column];
        if let Some(z) = c.zones.get() {
            return Ok(z.clone());
        }
        let mut all = Zones::None;
        if matches!(c.ty, DataType::Int64 | DataType::Float64) {
            for start in (0..c.rows()).step_by(ZONE_ROWS) {
                all.extend(&Zones::of(&c.piece(start..c.rows().min(start + ZONE_ROWS))?));
            }
        }
        Ok(c.zones.get_or_init(|| Arc::new(all)).clone())
    }
    fn keep(&self, room: usize) {
        let parts = self.0.iter().flat_map(|c| &c.parts);
        parts.for_each(|p| if let Place::Column(c) = p { c.keep(room) });
    }
    fn rest(&self, room: usize) {
        let parts = self.0.iter().flat_map(|c| &c.parts);
        parts.for_each(|p| if let Place::Column(c) = p { c.rest(room) });
    }
    fn bytes(&self, column: usize) -> usize {
        let c = &self.0[column];
        if let Some(coder) = &c.coder {
            return 4 * c.rows() + coder.dictionary.heap_bytes();
        }
        let one = |p: &Place| match p {
            Place::Column(c) => c.heap_bytes(),
            Place::File(f) => f.bytes(),
            // What it takes once it is loaded.
            Place::Same(ty, v, n) => match (ty, v) {
                (DataType::Bool, _) => n / 8,
                (_, Value::Utf8(s)) => n * (8 + s.len()),
                _ => n * 8,
            },
            Place::Memory(_) => unreachable!("made a column"),
        };
        c.parts.iter().map(one).sum()
    }
}

fn union(a: &Dictionary, b: &Dictionary) -> Option<Dictionary> {
    let texts = |d: &Dictionary| (0..d.len() as u32).map(|c| d.get(c).to_string()).collect::<Vec<_>>();
    let all: BTreeSet<String> = texts(a).into_iter().chain(texts(b)).collect();
    (all.len() <= MAX_ENTRIES).then(|| Dictionary::from_sorted(all.iter().map(|s| &**s)))
}

fn same(ty: DataType, v: &Value, rows: usize) -> Column {
    Column::from_values(ty, std::iter::repeat_n(v.clone(), rows)).expect("the type was checked")
}

impl Column {
    fn to_chunk(&self) -> Result<Chunk> {
        let wide = self.widen();
        let c = wide.as_ref().unwrap_or(self);
        let data = match c.data() {
            ColumnData::Bool(b) => Plain::Bool(b.clone()),
            ColumnData::Int64(d) => Plain::Int64(d.to_vec()),
            ColumnData::Float64(d) => Plain::Float64(d.to_vec()),
            ColumnData::Utf8 { .. } | ColumnData::Dictionary { .. } => {
                let (mut offsets, mut bytes) = (Vec::with_capacity(c.len() + 1), String::new());
                offsets.push(0);
                for r in 0..c.len() {
                    bytes.push_str(c.text(r).unwrap_or(""));
                    offsets.push(bytes.len());
                }
                Plain::Utf8 { offsets, bytes }
            }
            ColumnData::NarrowInt64(_) | ColumnData::NarrowFloat64(_) => unreachable!("it was widened"),
        };
        let all = || (0..c.len().div_ceil(64)).map(|w| u64::MAX >> (64 - (c.len() - w * 64).min(64))).collect();
        Chunk::from_parts(data, c.validity().map_or_else(all, |v| v.to_vec()), c.len())
    }

    /// A column with nothing but NULLs, which takes no memory if there are many.
    pub fn nulls(ty: DataType, rows: usize) -> Result<Column> {
        Column::same(ty, &Value::Null, rows)
    }

    /// A column with the same value in every row, which takes no memory if there are many.
    pub fn same(ty: DataType, v: &Value, rows: usize) -> Result<Column> {
        if v.data_type().is_some_and(|t| t != ty) {
            return Err(jssdb_types::Error::Storage(format!("a value of another type than {ty}")));
        }
        if rows <= ZONE_ROWS {
            return Ok(same(ty, v, rows));
        }
        let schema = Schema::new(vec![Field::new("nulls", ty, true)]);
        let table = Pieced::table(schema, vec![Pieces::new(ty, vec![Place::Same(ty, v.clone(), rows)], true)])?;
        Ok(table.columns()[0].clone())
    }

    /// A dictionary with all texts of this column: one that it has, together with rows that were added since, or
    /// that of a plain one in memory with few texts.
    pub fn whole_dictionary(&self) -> std::result::Result<Option<Dictionary>, LoadError> {
        if self.data_type() != DataType::Utf8 {
            return Ok(None);
        }
        if !self.is_elsewhere() {
            return Ok(match self.dictionary() {
                Some(d) => Some(d.clone()),
                None => self.dictionary_encode(MAX_ENTRIES).and_then(|c| c.dictionary().cloned()),
            });
        }
        let Some(d) = self.stored_dictionary()? else { return Ok(None) };
        match self.stored_added() {
            None => Ok(Some(d.clone())),
            Some(added) => Ok(added.whole_dictionary()?.and_then(|a| union(d, &a))),
        }
    }
}

impl Table {
    /// The rows of these parts of each column, in memory.
    pub fn of_parts(fields: Vec<Field>, columns: Vec<Vec<Part>>) -> Result<Table> {
        let columns = fields.iter().zip(columns).map(|(f, parts)| Pieces::of(f.ty, parts).whole());
        let columns = columns.collect::<std::result::Result<_, _>>()?;
        Table::new(Schema::new(fields), columns)
    }

    /// Whether some columns would have to be read from a file.
    pub(crate) fn is_elsewhere(&self) -> bool {
        self.columns().iter().any(Column::is_elsewhere)
    }

    /// The rows of this table and then those of `more`, without reading either. The caller has checked that they fit.
    pub(crate) fn followed_by(&self, more: &Table) -> Result<Table> {
        let mut all = vec![];
        for ((f, a), b) in self.schema().fields.iter().zip(self.columns()).zip(more.columns()) {
            let mut c = Pieces::new(f.ty, vec![Place::Column(a.clone()), Place::Column(b.clone())], f.nullable);
            // Not one that nobody has chosen to have.
            let coded = b.stored_dictionary()?.is_some() || a.stored_dictionary()?.is_some() || !a.is_elsewhere() && a.dictionary().is_some();
            if coded && let (Some(a), Some(b)) = (a.whole_dictionary()?, b.whole_dictionary()?) {
                c.coder = union(&a, &b).map(Coder::new);
            }
            all.push(c);
        }
        Pieced::table(self.schema().clone(), all)
    }
}

impl Database {
    /// What a loader may keep in memory: some of what queries may load, see `set_room`.
    pub fn loading_room(&self) -> Room<'_> {
        Room { bytes: self.room() / 3 * 2, dir: self.scratch() }
    }

    /// Whether `table` is one that a loader has left on disk, or has other columns that are not in memory, and is too
    /// large to be read as a whole.
    pub fn is_too_large(&self, table: &Table) -> bool {
        table.is_elsewhere() && table.columns().iter().map(Column::heap_bytes).sum::<usize>() > self.room() / 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loading a column that is in a temporary file gives the same as one that never left the memory.
    #[test]
    fn what_was_in_a_file_loads_as_it_was() {
        let row = |r: usize| {
            let or_null = |n: usize, v: Value| if r.is_multiple_of(n) { Value::Null } else { v };
            vec![
                or_null(7, Value::Bool(r % 3 == 0)),
                Value::Int64(r as i64 * 1_000_003),
                or_null(65_537, Value::Float64(r as f64 / 3.0)),
                or_null(5, Value::Utf8(format!("ä{}", r % 9))),
                Value::Utf8(format!("text {r}")),
            ]
        };
        let types = [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8, DataType::Utf8];
        let fields: Vec<_> = types.iter().enumerate().map(|(i, t)| Field::new(format!("c{i}"), *t, true)).collect();
        for rows in [100, 2 * ZONE_ROWS, 2 * ZONE_ROWS + 77] {
            let [few, much] = [0, usize::MAX].map(|bytes| {
                let spool = Spool::new(Room { bytes, dir: None });
                let mut parts: Vec<Vec<Part>> = types.iter().map(|_| vec![]).collect();
                // Parts that end anywhere.
                for from in (0..rows).step_by(50_001) {
                    let some: Vec<_> = (from..rows.min(from + 50_001)).map(row).collect();
                    spool.put_table(&Table::from_rows(fields.clone(), &some).unwrap(), &mut parts).unwrap();
                }
                spool.table(fields.clone(), parts, 2).unwrap()
            });
            for (a, b) in few.columns().iter().zip(much.columns()) {
                assert!(!a.is_loaded() && b.is_loaded());
                a.load().unwrap();
                assert_eq!((a.len(), a.stats()), (b.len(), b.stats()));
                (0..rows).for_each(|r| assert_eq!(a.get(r), b.get(r), "row {r}"));
            }
        }
    }
}
