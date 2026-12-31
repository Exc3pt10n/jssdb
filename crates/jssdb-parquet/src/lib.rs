//! Loading Parquet files into tables. The pages are decoded by the `parquet` crate; what the
//! values become is decided here. Nothing is converted if that could lose anything.
#![forbid(unsafe_code)]

mod decode;
mod types;
pub use types::ReadAs;

use decode::Values;
use jssdb_storage::{Part, Room, Spool, Table, parallel};
use jssdb_types::{Error, Field, Result};
use parquet::basic::Compression;
use parquet::file::metadata::{ColumnChunkMetaData, ParquetMetaData, ParquetMetaDataReader};
use std::collections::BTreeMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::ops::Range;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

/// How to load a file. The names must be columns of it.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Columns to leave out.
    pub without: Vec<String>,
    /// Columns to load as another type than the file says.
    pub read_as: Vec<(String, ReadAs)>,
    /// Load all columns of bytes that the file does not call text as utf8.
    pub binary_as_utf8: bool,
}

const MAGIC: &[u8; 4] = b"PAR1";

/// Whether `input` begins and ends like a Parquet file.
pub fn is_parquet(mut input: impl Read + Seek) -> io::Result<bool> {
    let (mut head, mut tail) = ([0; 4], [0; 4]);
    if input.seek(SeekFrom::End(0))? < 12 {
        return Ok(false);
    }
    input.seek(SeekFrom::Start(0))?;
    input.read_exact(&mut head)?;
    input.seek(SeekFrom::End(-4))?;
    input.read_exact(&mut tail)?;
    Ok(&head == MAGIC && &tail == MAGIC)
}

/// Load a file. Columns of types that JSSDB does not have are an error that names all of
/// them. Which value is reported if several are bad does not depend on the thread count.
///
/// Besides the table, this holds one compressed column chunk per thread.
pub fn read_parquet(input: impl Read + Seek + Send, options: &Options) -> Result<Table> {
    read_parquet_in(input, options, Room::default())
}

/// `read_parquet`, but what there is no room for in memory goes to a temporary file. The columns of the table then stay there.
pub fn read_parquet_in(input: impl Read + Seek + Send, options: &Options, room: Room) -> Result<Table> {
    load(input, options, parallel::available(), room)
}

/// `read_parquet` with a chosen thread count, which does not affect the result.
#[doc(hidden)]
pub fn read_parquet_with(input: impl Read + Seek + Send, options: &Options, threads: usize) -> Result<Table> {
    load(input, options, threads, Room::default())
}

fn load(mut input: impl Read + Seek + Send, options: &Options, threads: usize, room: Room) -> Result<Table> {
    let (meta, data_end) = metadata(&mut input)?;
    let columns = columns(&meta, options)?;
    let mut groups = Vec::new();
    let mut rows = 0usize;
    for g in meta.row_groups() {
        let n = usize::try_from(g.num_rows()).map_err(|_| damaged("a row group has no valid size"))?;
        groups.push((g, rows, n));
        rows = rows.checked_add(n).ok_or_else(|| damaged("too many rows"))?;
    }
    if usize::try_from(meta.file_metadata().num_rows()) != Ok(rows) {
        return Err(damaged("the row groups do not add up to the rows of the file"));
    }

    // One piece of work is one column of one row group. They are taken in order and always
    // finished, so the first error is found even if a later one stops the reading.
    let (failed, spool) = (AtomicBool::new(false), Spool::new(room));
    let work = groups.iter().flat_map(|g| columns.iter().map(move |c| (g, c)));
    let work = work.take_while(|_| !failed.load(Ordering::Relaxed)).map(|((group, first, rows), column)| {
        let chunk = group.column(column.leaf);
        let bytes = range(chunk, data_end).and_then(|r| read(&mut input, r));
        (chunk, bytes, column, *first, *rows)
    });
    let decoded = parallel::map(work, threads, |(chunk, bytes, column, first, rows)| {
        let done = bytes.and_then(|(at, bytes)| {
            let decode = || decode::chunk(at, bytes, chunk, rows, &column.values);
            guarded(decode, decode::damaged).map_err(|(row, m)| {
                let row = row.map_or(String::new(), |r| format!(", row {}", first + r + 1));
                Error::Storage(format!("column '{}'{row}: {m}", column.field.name))
            })
        });
        let done = done.and_then(|c| spool.put(c));
        if done.is_err() {
            failed.store(true, Ordering::Relaxed);
        }
        done
    });

    let mut chunks: Vec<Vec<Part>> = columns.iter().map(|_| Vec::with_capacity(groups.len())).collect();
    for (i, chunk) in decoded.into_iter().enumerate() {
        chunks[i % columns.len()].push(chunk?);
    }
    let fields: Vec<Field> = columns.into_iter().map(|c| c.field).collect();
    spool.table(fields, chunks, threads)
}

fn damaged(what: impl std::fmt::Display) -> Error {
    Error::Storage(format!("damaged parquet file: {what}"))
}

/// Run `f`, turning a panic into an error: the `parquet` crate panics on some damaged files.
/// The message of the panic still goes to the standard error output.
fn guarded<T, E>(f: impl FnOnce() -> std::result::Result<T, E>, error: impl FnOnce(&'static str) -> E) -> std::result::Result<T, E> {
    // Everything that `f` changes is dropped with it.
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(error("it cannot be decoded")))
}

fn unreadable(e: io::Error) -> Error {
    Error::Storage(format!("cannot read parquet file: {e}"))
}

/// The bytes in `range`, whose end must have been compared with the length of the file.
fn read(input: &mut (impl Read + Seek), range: Range<u64>) -> Result<(u64, Vec<u8>)> {
    let wanted = range.end - range.start;
    let mut bytes = Vec::new();
    input.seek(SeekFrom::Start(range.start)).map_err(unreadable)?;
    bytes.reserve_exact(usize::try_from(wanted).map_err(|_| damaged("a part is too large"))?);
    let n = input.take(wanted).read_to_end(&mut bytes).map_err(unreadable)?;
    if n as u64 == wanted { Ok((range.start, bytes)) } else { Err(damaged("it became shorter")) }
}

/// What the end of the file says about the rest, and where the rest ends.
fn metadata(input: &mut (impl Read + Seek)) -> Result<(ParquetMetaData, u64)> {
    let length = input.seek(SeekFrom::End(0)).map_err(unreadable)?;
    if length < 12 {
        return Err(Error::Storage("not a parquet file, or cut off".into()));
    }
    let (_, tail) = read(input, length - 8..length)?;
    if &tail[4..] == b"PARE" {
        return Err(Error::Storage("encrypted parquet files are not supported".into()));
    }
    if &tail[4..] != MAGIC {
        return Err(Error::Storage("not a parquet file, or cut off".into()));
    }
    let size = u64::from(u32::from_le_bytes([tail[0], tail[1], tail[2], tail[3]]));
    let start = (length - 8).checked_sub(size).filter(|s| *s >= 4);
    let start = start.ok_or_else(|| damaged("the metadata is longer than the file"))?;
    let (_, bytes) = read(input, start..length - 8)?;
    let decode = || ParquetMetaDataReader::decode_metadata(&bytes).map_err(damaged);
    Ok((guarded(decode, damaged)?, start))
}

/// Where a column chunk is.
fn range(chunk: &ColumnChunkMetaData, data_end: u64) -> Result<Range<u64>> {
    let start = u64::try_from(chunk.dictionary_page_offset().unwrap_or(chunk.data_page_offset()));
    let (Ok(start), Ok(length)) = (start, u64::try_from(chunk.compressed_size())) else {
        return Err(damaged("a column has a negative position or size"));
    };
    match start.checked_add(length) {
        Some(end) if end <= data_end => Ok(start..end),
        _ => Err(damaged("a column lies outside the file")),
    }
}

/// A column to load.
struct Source {
    field: Field,
    /// Its position among the columns that hold values.
    leaf: usize,
    values: Values,
}

fn columns(meta: &ParquetMetaData, options: &Options) -> Result<Vec<Source>> {
    let schema = meta.file_metadata().schema_descr();
    let roots = schema.root_schema().get_fields();
    let named = |n: &String| roots.iter().any(|r| r.name() == n);
    if let Some(n) = options.without.iter().chain(options.read_as.iter().map(|(n, _)| n)).find(|n| !named(n)) {
        return Err(Error::Storage(format!("there is no column '{n}'")));
    }
    let mut first_leaf = vec![None; roots.len()];
    for leaf in 0..schema.num_columns() {
        first_leaf[schema.get_column_root_idx(leaf)].get_or_insert(leaf);
    }
    let mut out = Vec::new();
    let mut refused = BTreeMap::<String, Vec<&str>>::new();
    for (root, leaf) in roots.iter().zip(first_leaf) {
        let name = root.name();
        if options.without.iter().any(|n| n == name) {
            continue;
        }
        let mut read_as = options.read_as.iter().filter(|(n, _)| n == name).map(|(_, r)| *r);
        let wanted = read_as.next();
        if read_as.next().is_some() {
            return Err(Error::Storage(format!("two types were given for column '{name}'")));
        }
        let ty = types::of(root, wanted, options.binary_as_utf8).and_then(|t| {
            let mut codecs = meta.row_groups().iter().filter_map(|g| Some(g.column(leaf?).compression()));
            codecs.try_for_each(supported).map(|()| t)
        });
        match (ty, leaf) {
            (Ok((ty, meaning, values)), Some(leaf)) => {
                let field = Field::new(name, ty, root.is_optional()).meaning(meaning);
                out.push(Source { field, leaf, values });
            }
            (Ok(_), None) => return Err(damaged(format!("column '{name}' has no values"))),
            (Err(why), _) => refused.entry(why).or_default().push(name),
        }
    }
    if !refused.is_empty() {
        let list: Vec<_> = refused.iter().map(|(why, names)| format!("\n  {}: {why}", names.join(", "))).collect();
        return Err(Error::Storage(format!(
            "these columns cannot be loaded as they are:{}\n\
             with 'jssdb import', --without COLUMN leaves a column out, --as COLUMN=TYPE loads it as another type",
            list.concat()
        )));
    }
    if out.is_empty() {
        return Err(Error::Storage("no column to load".into()));
    }
    Ok(out)
}

fn supported(codec: Compression) -> std::result::Result<(), String> {
    match codec {
        Compression::UNCOMPRESSED
        | Compression::SNAPPY
        | Compression::GZIP(_)
        | Compression::ZSTD(_)
        | Compression::LZ4
        | Compression::LZ4_RAW => Ok(()),
        c => Err(format!("compressed with {c}, which is not supported")),
    }
}
