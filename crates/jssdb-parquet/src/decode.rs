//! From the pages of one column chunk to typed values.

use bytes::Bytes;
use jssdb_storage::{Bits, Chunk, Plain};
use jssdb_types::long;
use jssdb_types::time::{MICROS_PER_DAY, format_date, format_timestamp};
use parquet::column::reader::{ColumnReader, ColumnReaderImpl, get_column_reader};
use parquet::data_type::{DataType, Int96};
use parquet::file::metadata::ColumnChunkMetaData;
use parquet::file::reader::{ChunkReader, Length};
use parquet::file::serialized_reader::SerializedPageReader;
use std::io::Cursor;
use std::sync::Arc;

/// Rows decoded in one go.
const BATCH: usize = 8192;

/// How to turn the stored values into those of a JSSDB column.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Values {
    Bool,
    Integer { signed: bool },
    Float,
    Text,
    Date,
    UnsignedDate,
    Timestamp(Unit),
    OldTimestamp,
    Decimal,
    /// A decimal with more than 18 digits.
    Long,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Unit {
    Seconds,
    Millis,
    Micros,
    Nanos,
}

/// What is wrong, and in which row of the chunk if it is a single value.
pub(crate) type Failure = (Option<usize>, String);

/// Decode a column chunk of `rows` rows, stored in `bytes` from position `at` of the file on.
pub(crate) fn chunk(
    at: u64,
    bytes: Vec<u8>,
    meta: &ColumnChunkMetaData,
    rows: usize,
    values: &Values,
) -> Result<Chunk, Failure> {
    let source = Arc::new(Part { at, bytes: bytes.into() });
    let pages = SerializedPageReader::new(source, meta, rows, None).map_err(damaged)?;
    let reader = get_column_reader(meta.column_descr_ptr(), Box::new(pages));
    let (data, validity) = match (values, reader) {
        (Values::Bool, ColumnReader::BoolColumnReader(r)) => {
            let (mut out, mut n) = (Bits::new(), 0);
            let validity = each(r, rows, |v| {
                if n % 64 == 0 {
                    out.push(0);
                }
                out[n / 64] |= u64::from(v.is_some_and(|v| *v)) << (n % 64);
                n += 1;
                Ok(())
            })?;
            (Plain::Bool(out), validity)
        }
        (Values::Float, ColumnReader::DoubleColumnReader(r)) => floats(r, rows, |v| *v)?,
        (Values::Float, ColumnReader::FloatColumnReader(r)) => floats(r, rows, |v| f64::from(*v))?,
        (Values::Text, ColumnReader::ByteArrayColumnReader(r)) => {
            texts(r, rows, |v, text| {
                text.push_str(std::str::from_utf8(v.data()).map_err(|_| "not valid UTF-8")?);
                Ok(())
            })?
        }
        (Values::Long, ColumnReader::ByteArrayColumnReader(r)) => texts(r, rows, |v, text| long(v.data(), text))?,
        (Values::Long, ColumnReader::FixedLenByteArrayColumnReader(r)) => texts(r, rows, |v, text| long(v.data(), text))?,
        (Values::Long, _) => return Err(damaged("a decimal with more than 18 digits in too few bytes")),
        (Values::Decimal, ColumnReader::ByteArrayColumnReader(r)) => integers(r, rows, |v| short(v.data()))?,
        (Values::Decimal, ColumnReader::FixedLenByteArrayColumnReader(r)) => {
            integers(r, rows, |v| short(v.data()))?
        }
        (Values::OldTimestamp, ColumnReader::Int96ColumnReader(r)) => integers(r, rows, old_timestamp)?,
        (Values::Integer { signed: false } | Values::UnsignedDate, ColumnReader::Int32ColumnReader(r)) => {
            let values = *values;
            integers(r, rows, move |v| convert(i64::from(*v as u32), values))?
        }
        (values, ColumnReader::Int32ColumnReader(r)) => integers(r, rows, |v| convert(i64::from(*v), *values))?,
        (values, ColumnReader::Int64ColumnReader(r)) => integers(r, rows, |v| convert(*v, *values))?,
        _ => return Err(damaged("its values are stored in another way than its type says")),
    };
    Chunk::from_parts(data, validity, rows).map_err(|e| (None, e.to_string()))
}

pub(crate) fn damaged(e: impl std::fmt::Display) -> Failure {
    (None, format!("damaged or not supported: {e}"))
}

/// Call `put` for every row, with `None` for NULL. Returns which rows are not NULL.
fn each<T: DataType>(
    mut reader: ColumnReaderImpl<T>,
    rows: usize,
    mut put: impl FnMut(Option<&T::T>) -> Result<(), String>,
) -> Result<Bits, Failure> {
    let mut validity = Bits::new();
    let (mut levels, mut values) = (Vec::new(), Vec::new());
    let mut row = 0;
    let mut one = |value: Option<&T::T>| {
        if row % 64 == 0 {
            validity.push(0);
        }
        validity[row / 64] |= u64::from(value.is_some()) << (row % 64);
        put(value).map_err(|m| (Some(row), m))?;
        row += 1;
        Ok::<_, Failure>(())
    };
    let mut left = rows;
    while left > 0 {
        levels.clear();
        values.clear();
        let (n, _, _) =
            reader.read_records(left.min(BATCH), Some(&mut levels), None, &mut values).map_err(damaged)?;
        if n == 0 || n > left {
            return Err(damaged(format!("{} of {rows} rows", rows - left)));
        }
        left -= n;
        if values.len() == n {
            values.iter().try_for_each(|v| one(Some(v)))?;
            continue;
        }
        let mut present = values.iter();
        if levels.len() != n || levels.iter().filter(|l| **l > 0).count() != values.len() {
            return Err(damaged("the number of NULLs is wrong"));
        }
        levels.iter().try_for_each(|l| one(if *l > 0 { present.next() } else { None }))?;
    }
    values.clear();
    match reader.read_records(1, Some(&mut levels), None, &mut values).map_err(damaged)? {
        (0, _, _) => Ok(validity),
        _ => Err(damaged(format!("more than {rows} rows"))),
    }
}

fn floats<T: DataType>(
    reader: ColumnReaderImpl<T>,
    rows: usize,
    get: impl Fn(&T::T) -> f64,
) -> Result<(Plain, Bits), Failure> {
    let mut out = Vec::new();
    let validity = each(reader, rows, |v| {
        out.push(v.map_or(0.0, &get));
        Ok(())
    })?;
    Ok((Plain::Float64(out), validity))
}

fn texts<T: DataType>(
    reader: ColumnReaderImpl<T>,
    rows: usize,
    put: impl Fn(&T::T, &mut String) -> Result<(), String>,
) -> Result<(Plain, Bits), Failure> {
    let (mut offsets, mut bytes) = (vec![0], String::new());
    let validity = each(reader, rows, |v| {
        v.map_or(Ok(()), |v| put(v, &mut bytes))?;
        offsets.push(bytes.len());
        Ok(())
    })?;
    Ok((Plain::Utf8 { offsets, bytes }, validity))
}

fn integers<T: DataType>(
    reader: ColumnReaderImpl<T>,
    rows: usize,
    get: impl Fn(&T::T) -> Result<i64, String>,
) -> Result<(Plain, Bits), Failure> {
    let mut out = Vec::new();
    let validity = each(reader, rows, |v| {
        out.push(v.map_or(Ok(0), &get)?);
        Ok(())
    })?;
    Ok((Plain::Int64(out), validity))
}

/// From a stored integer, which was widened according to its sign.
#[inline]
fn convert(v: i64, values: Values) -> Result<i64, String> {
    match values {
        Values::Integer { signed: false } if v < 0 => Err(format!("{} does not fit into i64", v as u64)),
        Values::Date | Values::UnsignedDate => date(v),
        Values::Timestamp(unit) => {
            let micros = match unit {
                Unit::Seconds => v.checked_mul(1_000_000),
                Unit::Millis => v.checked_mul(1000),
                Unit::Micros => Some(v),
                Unit::Nanos if v % 1000 != 0 => {
                    return Err(format!("{v} nanoseconds are not a whole number of microseconds"));
                }
                Unit::Nanos => Some(v / 1000),
            };
            timestamp(micros)
        }
        _ => Ok(v),
    }
}

/// Days within the years 0001 to 9999, which are those that can be written.
const DAYS: std::ops::Range<i64> = -719_162..2_932_897;

fn date(days: i64) -> Result<i64, String> {
    let error = || format!("{days} days since 1970 are outside {} to {}", format_date(DAYS.start), format_date(DAYS.end - 1));
    if DAYS.contains(&days) { Ok(days) } else { Err(error()) }
}

fn timestamp(micros: Option<i64>) -> Result<i64, String> {
    let (first, end) = (DAYS.start * MICROS_PER_DAY, DAYS.end * MICROS_PER_DAY);
    let error = || format!("the time is outside {} to {}", format_timestamp(first), format_timestamp(end - 1));
    micros.filter(|t| (first..end).contains(t)).ok_or_else(error)
}

/// The time of day in nanoseconds in the first eight bytes, then the Julian day.
fn old_timestamp(v: &Int96) -> Result<i64, String> {
    let [low, high, day] = v.data() else { return Err("not 12 bytes".into()) };
    let nanos = (u64::from(*high) << 32 | u64::from(*low)) as i64;
    if nanos % 1000 != 0 {
        return Err(format!("{nanos} nanoseconds are not a whole number of microseconds"));
    }
    let days = i64::from(*day) - 2_440_588;
    timestamp(days.checked_mul(MICROS_PER_DAY).and_then(|t| t.checked_add(nanos / 1000)))
}

/// A two's complement number of any length.
fn big_endian<const N: usize>(bytes: &[u8]) -> Option<[u8; N]> {
    let sign = if bytes.first()? & 0x80 == 0 { 0 } else { 0xff };
    let (extra, last) = bytes.split_at(bytes.len().saturating_sub(N));
    let mut out = [sign; N];
    out[N - last.len()..].copy_from_slice(last);
    if extra.iter().any(|b| *b != sign) || (out[0] ^ sign) & 0x80 != 0 {
        return None;
    }
    Some(out)
}

fn short(bytes: &[u8]) -> Result<i64, String> {
    big_endian(bytes).map(i64::from_be_bytes).ok_or_else(|| "the decimal is empty or has more than 18 digits".into())
}

fn long(bytes: &[u8], text: &mut String) -> Result<(), String> {
    let v = big_endian(bytes).map(i128::from_be_bytes).and_then(|v| long::checked(v).ok());
    text.push_str(&long::encode(v.ok_or("the decimal is empty or has more than 38 digits")?));
    Ok(())
}

/// A stretch of a file, addressed by positions in the file.
struct Part {
    at: u64,
    bytes: Bytes,
}

impl Part {
    fn from(&self, start: u64) -> parquet::errors::Result<Bytes> {
        let skip = start.checked_sub(self.at).and_then(|s| usize::try_from(s).ok());
        let skip = skip.filter(|s| *s <= self.bytes.len());
        skip.map(|s| self.bytes.slice(s..)).ok_or_else(|| outside().into())
    }
}

fn outside() -> std::io::Error {
    std::io::Error::other("a page lies outside its column")
}

impl Length for Part {
    fn len(&self) -> u64 {
        self.at + self.bytes.len() as u64
    }
}

impl ChunkReader for Part {
    type T = Cursor<Bytes>;

    fn get_read(&self, start: u64) -> parquet::errors::Result<Self::T> {
        self.from(start).map(Cursor::new)
    }

    fn get_bytes(&self, start: u64, length: usize) -> parquet::errors::Result<Bytes> {
        let rest = self.from(start)?;
        if length <= rest.len() { Ok(rest.slice(..length)) } else { Err(outside().into()) }
    }
}
