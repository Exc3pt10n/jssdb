//! Byte encodings shared by table files, the manifest and the log. All
//! integers are little-endian. Nothing read here is trusted: sizes are compared
//! with the bytes really present before memory is reserved for them.

use crate::{Error, Result};
use jssdb_storage::{Coder, Column, ColumnData, Dictionary, Table, ZONE_ROWS, parallel};
use jssdb_types::{DataType, Schema};
use std::io::{self, Read, Write};

/// Table files carry one checksum per block of this size; the last is shorter.
pub(crate) const BLOCK: usize = 1 << 20;

const CRC_TABLES: [[u32; 256]; 8] = {
    let mut t = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if c & 1 == 1 { c >> 1 ^ 0x82f6_3b78 } else { c >> 1 };
            bit += 1;
        }
        t[0][i] = c;
        i += 1;
    }
    let mut i = 0;
    while i < 256 * 7 {
        let c = t[i / 256][i % 256];
        t[i / 256 + 1][i % 256] = c >> 8 ^ t[0][(c & 0xff) as usize];
        i += 1;
    }
    t
};

/// CRC-32C. Detects accidental damage; it does not authenticate anything.
#[doc(hidden)]
pub fn crc32c(bytes: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let (chunks, rest) = bytes.as_chunks::<8>();
    let mut c = !0u32;
    for b in chunks {
        let x = u64::from_le_bytes(*b) ^ u64::from(c);
        c = (0..8).fold(0, |acc, i| acc ^ t[7 - i][(x >> (8 * i) & 0xff) as usize]);
    }
    !rest.iter().fold(c, |c, b| c >> 8 ^ t[0][((c ^ u32::from(*b)) & 0xff) as usize])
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
}

pub(crate) fn put_string(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u64).to_le_bytes());
    out.extend(s.as_bytes());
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
}

impl Layout {
    pub fn of(c: &Column) -> Layout {
        let (text, entries) = match c.data() {
            ColumnData::Utf8 { bytes, .. } => (bytes.len() as u64, None),
            ColumnData::Dictionary { dictionary: d, .. } => (d.bytes().len() as u64, Some(d.len() as u64)),
            _ => (0, None),
        };
        Layout { validity: c.validity().is_some(), text, entries }
    }

    pub fn is_encoded(&self) -> bool {
        self.entries.is_some()
    }

    pub fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.validity) | u8::from(self.entries.is_some()) << 1);
        out.extend(self.text.to_le_bytes());
        out.extend(self.entries.unwrap_or(0).to_le_bytes());
    }

    pub fn get(b: &mut Bytes, ty: DataType) -> Result<Layout> {
        let (flags, text, entries) = (b.u8()?, b.u64()?, b.u64()?);
        let dictionary = flags & 2 != 0;
        let is_text = ty == DataType::Utf8;
        if flags > 3 || !is_text && (dictionary || text > 0) || !dictionary && entries > 0 {
            return corrupt("invalid column layout");
        }
        Ok(Layout { validity: flags & 1 != 0, text, entries: dictionary.then_some(entries) })
    }

    /// Bytes this column takes; `None` if that overflows.
    pub fn size(&self, ty: DataType, rows: u64) -> Option<u64> {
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

/// `write_column` for a column that is not loaded, without loading it. Returns its layout.
pub(crate) fn write_in_pieces(c: &Column, out: &mut dyn Write) -> Result<Layout> {
    let threads = parallel::available();
    // Pass on what `f` makes of each piece, in order.
    fn pass<T: Send>(c: &Column, threads: usize, f: impl Fn(&Column) -> T + Sync, mut take: impl FnMut(T) -> io::Result<()>) -> Result<()> {
        let pieces: Vec<_> = (0..c.len()).step_by(ZONE_ROWS).map(|at| at..c.len().min(at + ZONE_ROWS)).collect();
        for some in pieces.chunks(4 * threads) {
            for done in parallel::map(some.iter(), threads, |r| c.piece((*r).clone()).map(|p| f(&p))) {
                take(done?)?;
            }
        }
        Ok(())
    }
    let bytes = |p: &Column| {
        let mut v = Vec::new();
        match p.data() {
            ColumnData::Dictionary { codes, .. } => write_array(&mut v, codes, u32::to_le_bytes),
            _ => write_values(p, &mut v),
        }
        .expect("nothing fails in memory");
        v
    };
    let coder = c.whole_dictionary()?.map(Coder::new);

    let (mut validity, mut any) = (Vec::new(), false);
    if c.may_have_nulls() {
        pass(c, threads, |p| (p.len(), p.validity().map(<[u64]>::to_vec)), |(n, v)| {
            any |= v.is_some();
            // All pieces but the last fill their words.
            validity.extend(v.unwrap_or_else(|| (0..n.div_ceil(64)).map(|w| !0 >> (64 - (n - 64 * w).min(64))).collect()));
            Ok(())
        })?;
        if any {
            write_array(out, &validity, u64::to_le_bytes)?;
        }
    }
    let (mut text, mut entries) = (0, None);
    match coder {
        Some(coder) => {
            pass(c, threads, |p| bytes(&coder.encode(p)), |b| out.write_all(&b))?;
            let d = coder.dictionary();
            write_array(out, d.offsets(), |o| (o as u64).to_le_bytes())?;
            out.write_all(d.bytes().as_bytes())?;
            (text, entries) = (d.bytes().len() as u64, Some(d.len() as u64));
        }
        None if c.data_type() == DataType::Utf8 => {
            write_array(out, &[0u64], u64::to_le_bytes)?;
            // The ends of the texts, counted from the beginning of the piece.
            let ends = |p: &Column| {
                let mut at = 0;
                let one = |r| {
                    at += p.text(r).map_or(0, str::len) as u64;
                    at
                };
                (0..p.len()).map(one).collect::<Vec<u64>>()
            };
            pass(c, threads, ends, |mut e| {
                e.iter_mut().for_each(|e| *e += text);
                text = e.last().copied().unwrap_or(text);
                write_array(out, &e, u64::to_le_bytes)
            })?;
            let texts = |p: &Column| (0..p.len()).filter_map(|r| p.text(r)).collect::<String>();
            pass(c, threads, texts, |t| out.write_all(t.as_bytes()))?;
        }
        None => pass(c, threads, bytes, |b| out.write_all(&b))?,
    }
    Ok(Layout { validity: any, text, entries })
}

fn reserve<T>(n: u64) -> Result<Vec<T>> {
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
