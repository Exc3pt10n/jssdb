//! Byte encodings shared by table files, the manifest and the log. All
//! integers are little-endian. Nothing read here is trusted: sizes are compared
//! with the bytes really present before memory is reserved for them.

use crate::{Error, Result};
use jssdb_storage::{Column, ColumnData, Dictionary, Table, parallel};
use jssdb_types::{DataType, Schema, Value};
use std::io::{self, Read, Write};

/// Table files carry one checksum per block of this size; the last is shorter.
pub(crate) const BLOCK: usize = 1 << 20;

/// CRC-32C. Detects accidental damage; it does not authenticate anything.
#[doc(hidden)]
pub fn crc32c(bytes: &[u8]) -> u32 {
    const PART: usize = 1 << 20;
    // With the instructions that CPUs have for it.
    if bytes.len() < 4 * PART {
        return crc32c::crc32c(bytes);
    }
    // Large entries of the log. The checksum is the same as in one go.
    let parts = parallel::map(bytes.chunks(PART), parallel::available(), |b| (crc32c::crc32c(b), b.len()));
    parts.into_iter().reduce(|(a, n), (b, len)| (crc32c::crc32c_combine(a, b, len), n + len)).map_or(0, |(crc, _)| crc)
}

pub(crate) fn corrupt<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Corrupt(message.into()))
}

/// A cursor over bytes in memory.
pub(crate) struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    pub fn take(&mut self, n: u64) -> Result<&'a [u8]> {
        let cut = usize::try_from(n).ok().and_then(|n| self.0.split_at_checked(n));
        let Some((head, rest)) = cut else { return corrupt("unexpected end") };
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N as u64)?.try_into().expect("took N bytes"))
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn string(&mut self) -> Result<String> {
        let n = self.u64()?;
        match std::str::from_utf8(self.take(n)?) {
            Ok(s) => Ok(s.into()),
            Err(_) => corrupt("name is not utf8"),
        }
    }
    /// The inverse of `put_list`.
    pub fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        (0..self.u64()?).map(|_| one(self)).collect()
    }
    /// The inverse of `put_value`.
    pub fn value(&mut self) -> Result<Value> {
        Ok(match self.u8()? {
            0 => Value::Null,
            1 => Value::Bool(self.u8()? != 0),
            2 => Value::Int64(self.u64()? as i64),
            3 => Value::Float64(f64::from_bits(self.u64()?)),
            4 => Value::Utf8(self.string()?),
            _ => return corrupt("unknown kind of value"),
        })
    }
}

pub(crate) fn put_string(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u64).to_le_bytes());
    out.extend(s.as_bytes());
}

/// The number of elements and then each of them.
pub(crate) fn put_list<T>(out: &mut Vec<u8>, all: &[T], mut one: impl FnMut(&mut Vec<u8>, &T)) {
    out.extend((all.len() as u64).to_le_bytes());
    all.iter().for_each(|x| one(out, x));
}

pub(crate) fn put_value(out: &mut Vec<u8>, v: &Value) {
    match v {
        Value::Null => out.push(0),
        Value::Bool(b) => out.extend([1, (*b).into()]),
        Value::Int64(n) => {
            out.push(2);
            out.extend(n.to_le_bytes());
        }
        Value::Float64(x) => {
            out.push(3);
            out.extend(x.to_bits().to_le_bytes());
        }
        Value::Utf8(s) => {
            out.push(4);
            put_string(out, s);
        }
    }
}

/// How one column is stored: what must be known, besides type and row count,
/// to compute the sizes of its parts.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Layout {
    pub validity: bool,
    /// Bytes of text (utf8 only), of the dictionary if there is one.
    pub text: u64,
    /// Number of dictionary entries.
    pub entries: Option<u64>,
    /// Bytes in the file if the column is compressed, see `piece.rs`. The log and older files have plain ones.
    pub packed: Option<u64>,
}

impl Layout {
    pub fn of(c: &Column) -> Layout {
        let (text, entries) = match c.data() {
            ColumnData::Utf8 { bytes, .. } => (bytes.len() as u64, None),
            ColumnData::Dictionary { dictionary: d, .. } => (d.bytes().len() as u64, Some(d.len() as u64)),
            _ => (0, None),
        };
        Layout { validity: c.validity().is_some(), text, entries, packed: None }
    }

    /// Of a column whose text is written without its dictionary, see `write_plain`.
    pub fn plain(c: &Column) -> Layout {
        let mut l = Layout::of(c);
        if l.entries.take().is_some() {
            l.text = (0..c.len()).map(|r| c.text(r).map_or(0, |s| s.len() as u64)).sum();
        }
        l
    }

    pub fn is_encoded(&self) -> bool {
        self.entries.is_some()
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.validity) | u8::from(self.entries.is_some()) << 1 | u8::from(self.packed.is_some()) << 2);
        out.extend(self.text.to_le_bytes());
        out.extend(self.entries.unwrap_or(0).to_le_bytes());
        out.extend(self.packed.iter().flat_map(|n| n.to_le_bytes()));
    }

    /// `packed` says whether a column may be compressed.
    pub fn get(b: &mut Bytes, ty: DataType, packed: bool) -> Result<Layout> {
        let (flags, text, entries) = (b.u8()?, b.u64()?, b.u64()?);
        let dictionary = flags & 2 != 0;
        let is_text = ty == DataType::Utf8;
        if flags > if packed { 7 } else { 3 } || !is_text && (dictionary || text > 0) || !dictionary && entries > 0 {
            return corrupt("invalid column layout");
        }
        let packed = (flags & 4 != 0).then(|| b.u64()).transpose()?;
        Ok(Layout { validity: flags & 1 != 0, text, entries: dictionary.then_some(entries), packed })
    }

    /// Bytes this column takes in the file; `None` if that overflows.
    pub fn size(&self, ty: DataType, rows: u64) -> Option<u64> {
        self.packed.or_else(|| self.plain_size(ty, rows))
    }

    /// Bytes this column takes if it is not compressed, which is about what it takes in memory.
    pub fn plain_size(&self, ty: DataType, rows: u64) -> Option<u64> {
        let bitmap = rows.div_ceil(64).checked_mul(8)?;
        let offsets = |n: u64| n.checked_add(1)?.checked_mul(8)?.checked_add(self.text);
        let data = match (ty, self.entries) {
            (DataType::Bool, _) => bitmap,
            (DataType::Int64 | DataType::Float64, _) => rows.checked_mul(8)?,
            (DataType::Utf8, None) => offsets(rows)?,
            (DataType::Utf8, Some(n)) => rows.checked_mul(4)?.checked_add(offsets(n)?)?,
        };
        data.checked_add(if self.validity { bitmap } else { 0 })
    }
}

/// Bytes all columns take; `None` if that overflows.
pub(crate) fn total_size(schema: &Schema, layouts: &[Layout], rows: u64) -> Option<u64> {
    let mut sizes = schema.fields.iter().zip(layouts).map(|(f, l)| l.size(f.ty, rows));
    sizes.try_fold(0u64, |sum, s| sum.checked_add(s?))
}

/// Fails unless the columns take exactly `available` bytes. This bounds `rows`
/// and every size in the layouts.
pub(crate) fn check_size(schema: &Schema, layouts: &[Layout], rows: u64, available: u64) -> Result<()> {
    if total_size(schema, layouts, rows) != Some(available) {
        return corrupt("size does not match the described columns");
    }
    Ok(())
}

fn write_array<T: Copy, const N: usize>(out: &mut dyn Write, v: &[T], f: fn(T) -> [u8; N]) -> io::Result<()> {
    let mut buf = Vec::with_capacity(N * v.len().min(8192));
    for chunk in v.chunks(8192) {
        buf.clear();
        chunk.iter().for_each(|x| buf.extend(f(*x)));
        out.write_all(&buf)?;
    }
    Ok(())
}

fn each_piece(rows: usize, f: impl FnMut(std::ops::Range<usize>) -> io::Result<()>) -> io::Result<()> {
    (0..rows).step_by(8192).map(|r| r..rows.min(r + 8192)).try_for_each(f)
}

/// Validity words if present, then bool words, values, or (codes and) text offsets and text.
pub(crate) fn write_column(c: &Column, out: &mut dyn Write) -> io::Result<()> {
    write_array(out, c.validity().unwrap_or(&[]), u64::to_le_bytes)?;
    write_values(c, out)
}

/// Like `write_column`, but text never has a dictionary. This is what `Layout::plain` describes.
pub(crate) fn write_plain(c: &Column, out: &mut dyn Write) -> io::Result<()> {
    if !matches!(c.data(), ColumnData::Dictionary { .. }) {
        return write_column(c, out);
    }
    write_array(out, c.validity().unwrap_or(&[]), u64::to_le_bytes)?;
    let text = |r| c.text(r).unwrap_or("").as_bytes();
    out.write_all(&0u64.to_le_bytes())?;
    let (mut end, mut buf) = (0u64, Vec::new());
    each_piece(c.len(), |rows| {
        buf.clear();
        for r in rows {
            end += text(r).len() as u64;
            buf.extend(end.to_le_bytes());
        }
        out.write_all(&buf)
    })?;
    each_piece(c.len(), |rows| {
        buf.clear();
        rows.for_each(|r| buf.extend_from_slice(text(r)));
        out.write_all(&buf)
    })
}

fn write_values(c: &Column, out: &mut dyn Write) -> io::Result<()> {
    let text = |out: &mut dyn Write, offsets: &[usize], bytes: &str| {
        write_array(out, offsets, |o| (o as u64).to_le_bytes())?;
        out.write_all(bytes.as_bytes())
    };
    match c.data() {
        ColumnData::Bool(b) => write_array(out, b, u64::to_le_bytes),
        ColumnData::Int64(d) => write_array(out, d, i64::to_le_bytes),
        // Through the bits, so that NaN payloads survive.
        ColumnData::Float64(d) => write_array(out, d, |x| x.to_bits().to_le_bytes()),
        // Files always hold the plain form, so older versions can read them.
        ColumnData::NarrowInt64(_) => each_piece(c.len(), |r| {
            write_array(out, &c.data().integers(r).expect("integers"), i64::to_le_bytes)
        }),
        ColumnData::NarrowFloat64(_) => each_piece(c.len(), |r| {
            write_array(out, &c.data().floats(r).expect("floats"), |x| x.to_bits().to_le_bytes())
        }),
        ColumnData::Utf8 { offsets, bytes } => text(out, offsets, bytes),
        ColumnData::Dictionary { codes, dictionary: d } => {
            write_array(out, codes, u32::to_le_bytes)?;
            text(out, d.offsets(), d.bytes())
        }
    }
}

pub(crate) fn reserve<T>(n: u64) -> Result<Vec<T>> {
    let mut v = Vec::new();
    match usize::try_from(n).map(|n| v.try_reserve_exact(n)) {
        Ok(Ok(())) => Ok(v),
        _ => Err(Error::Io("not enough memory".into())),
    }
}

/// With room for `more` further values.
pub(crate) fn read_array<T, const N: usize>(r: &mut dyn Read, n: u64, more: u64, f: fn([u8; N]) -> T) -> Result<Vec<T>> {
    let mut out = reserve(n.saturating_add(more))?;
    let mut buf = [[0u8; N]; 1024];
    while (out.len() as u64) < n {
        let part = &mut buf[..(n - out.len() as u64).min(1024) as usize];
        r.read_exact(part.as_flattened_mut())?;
        out.extend(part.iter().map(|b| f(*b)));
    }
    Ok(out)
}

pub(crate) fn read_text(r: &mut dyn Read, n: u64, more: u64, bytes: u64) -> Result<(Vec<usize>, String)> {
    // An offset that does not fit usize cannot be valid; MAX is rejected later.
    let offsets = read_array(r, n + 1, more, |b| usize::try_from(u64::from_le_bytes(b)).unwrap_or(usize::MAX))?;
    let mut text = reserve(bytes)?;
    r.take(bytes).read_to_end(&mut text)?;
    match String::from_utf8(text) {
        Ok(s) => Ok((offsets, s)),
        Err(_) => corrupt("text is not utf8"),
    }
}

/// Read one column in its plain form, with room for `more` further rows. The caller has passed `check_size`.
pub(crate) fn read_column(ty: DataType, l: &Layout, rows: u64, more: u64, r: &mut dyn Read) -> Result<Column> {
    let Ok(len) = usize::try_from(rows) else { return corrupt("too many rows") };
    let words = rows.div_ceil(64);
    let validity = l.validity.then(|| read_array(r, words, 0, u64::from_le_bytes)).transpose()?;
    let data = match (ty, l.entries) {
        (DataType::Bool, _) => ColumnData::Bool(read_array(r, words, 0, u64::from_le_bytes)?),
        (DataType::Int64, _) => ColumnData::Int64(read_array(r, rows, more, i64::from_le_bytes)?.into()),
        (DataType::Float64, _) => {
            ColumnData::Float64(read_array(r, rows, more, |b| f64::from_bits(u64::from_le_bytes(b)))?.into())
        }
        (DataType::Utf8, None) => {
            let (offsets, bytes) = read_text(r, rows, more, l.text)?;
            ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
        }
        (DataType::Utf8, Some(entries)) => {
            let codes = read_array(r, rows, more, u32::from_le_bytes)?.into();
            let (offsets, bytes) = read_text(r, entries, 0, l.text)?;
            let dictionary = Dictionary::from_parts(offsets, bytes).map_err(damaged)?;
            ColumnData::Dictionary { codes, dictionary }
        }
    };
    Column::from_parts(data, validity, len).map_err(damaged)
}

/// Read all columns of a log entry. The caller has passed `check_size`.
pub(crate) fn read_columns(schema: &Schema, layouts: &[Layout], rows: u64, r: &mut dyn Read) -> Result<Table> {
    let columns = schema.fields.iter().zip(layouts).map(|(f, l)| read_column(f.ty, l, rows, 0, r));
    Table::new(schema.clone(), columns.collect::<Result<_>>()?).map_err(damaged)
}

/// Content that breaks a rule of the storage layer.
pub(crate) fn damaged(e: jssdb_types::Error) -> Error {
    Error::Corrupt(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Value;

    #[test]
    fn a_checksum_on_several_threads_is_the_same() {
        let bytes: Vec<u8> = (0..(5u32 << 20) + 77).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        for n in [4 << 20, (4 << 20) + 1, (5 << 20) - 1, bytes.len()] {
            assert_eq!(crc32c(&bytes[..n]), crc32c::crc32c(&bytes[..n]), "{n} bytes");
        }
    }

    /// The bytes in the log must not depend on whether a column has a dictionary.
    #[test]
    fn plain_text_from_a_dictionary() {
        for rows in [0, 1, 63, 20_000] {
            for every in [2, 7, usize::MAX] {
                let text = |r: usize| if r % every == 1 { Value::Null } else { Value::Utf8(["", "ä", "abc", "日本"][r * 7 % 4].into()) };
                let c = Column::from_values(DataType::Utf8, (0..rows).map(text)).unwrap();
                let coded = c.dictionary_encode(9).unwrap();
                let [want, got] = [&c, &coded].map(|c| {
                    let (mut out, l) = (vec![], Layout::plain(c));
                    l.put(&mut out);
                    let head = out.len();
                    write_plain(c, &mut out).unwrap();
                    assert_eq!((out.len() - head) as u64, l.size(DataType::Utf8, rows as u64).unwrap());
                    out
                });
                assert_eq!(got, want);
                let mut before = vec![];
                Layout::of(&c).put(&mut before);
                write_column(&c, &mut before).unwrap();
                assert_eq!(got, before);
            }
        }
    }
}
