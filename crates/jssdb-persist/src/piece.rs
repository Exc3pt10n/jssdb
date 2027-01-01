//! Compressed columns in table files. Each piece of `ZONE_ROWS` rows is compressed on its own, so that it can be read alone.
//!
//! ```text
//! column     pieces, dictionary if there is one, index
//! piece      bits (which values are not NULL), values
//! values     bits, integers, floats, texts, or integers for the codes of a dictionary
//! dictionary texts, for each `ZONE_ROWS` entries
//! index      for each piece: end counted from the beginning of the column, whether it has bounds, smallest and
//!            largest value of a number column as 8 bytes each
//! ```
//!
//! See `pack.rs` for the parts. A NULL has any value here, and zero as soon as it is read.

use crate::{Error, Result};
use crate::format::{Bytes, Layout, corrupt, damaged, reserve};
use crate::pack::{self, Texts};
use jssdb_storage::{Coder, Column, ColumnData, Dictionary, ZONE_ROWS, Zones, parallel, spare_codes, spare_floats, spare_integers};
use jssdb_types::DataType;
use std::borrow::Cow;
use std::io::Write;
use std::ops::Range;

/// Bytes per piece in the index.
const INDEX: u64 = 25;

pub(crate) fn pieces(rows: usize) -> impl Iterator<Item = Range<usize>> + Clone {
    (0..rows).step_by(ZONE_ROWS).map(move |at| at..rows.min(at + ZONE_ROWS))
}

pub(crate) fn index_size(rows: u64) -> u64 {
    rows.div_ceil(ZONE_ROWS as u64) * INDEX
}

/// Smallest and largest value of a zone, as bits.
fn bounds(z: &Zones, i: usize) -> Option<(u64, u64)> {
    match z {
        Zones::Int64(z) => z[i].map(|(a, b)| (a as u64, b as u64)),
        Zones::Float64(z) => z[i].map(|(a, b)| (a.to_bits(), b.to_bits())),
        Zones::None => None,
    }
}

/// Where the pieces of a column are, and what the values in them lie between.
#[derive(Debug)]
pub(crate) struct Index {
    /// Beginning with 0, so there is one more than pieces.
    pub ends: Vec<u64>,
    pub zones: Zones,
}

impl Index {
    /// `before` is what the column takes without its index.
    pub fn read(ty: DataType, bytes: &[u8], before: u64) -> Result<Index> {
        let (mut b, mut ends, mut all) = (Bytes(bytes), vec![0], Vec::new());
        while !b.0.is_empty() {
            let (end, flag, lo, hi) = (b.u64()?, b.u8()?, b.u64()?, b.u64()?);
            if end <= ends[ends.len() - 1] || end > before || flag > 1 {
                return corrupt("invalid index of a column");
            }
            ends.push(end);
            all.push((flag == 1).then_some((lo, hi)));
        }
        let zones = match ty {
            DataType::Int64 => Zones::Int64(all.iter().map(|z| z.map(|(a, b)| (a as i64, b as i64))).collect()),
            DataType::Float64 => Zones::Float64(all.iter().map(|z| z.map(|(a, b)| (f64::from_bits(a), f64::from_bits(b)))).collect()),
            _ => Zones::None,
        };
        Ok(Index { ends, zones })
    }

    /// Whether a column that was read has these zones.
    pub fn fits(&self, c: &Column) -> bool {
        (0..self.ends.len() - 1).all(|i| bounds(&self.zones, i) == bounds(c.zones(), i))
    }
}

/// Numbers in which each NULL is replaced by the value before it, which compresses best.
fn filled<T: Copy + Default>(mut v: Cow<[T]>, valid: impl Fn(usize) -> bool, nulls: bool) -> Cow<[T]> {
    if nulls {
        let v = v.to_mut();
        let mut last = (0..v.len()).find(|i| valid(*i)).map_or(T::default(), |i| v[i]);
        for (i, x) in v.iter_mut().enumerate() {
            if valid(i) { last = *x } else { *x = last }
        }
    }
    v
}

/// Some rows of a column in memory, the first of which begins a word of bits. `coded` says whether a dictionary
/// is written for the column. Without the right one nobody could read the piece, so any other is an error.
fn encode(c: &Column, rows: Range<usize>, coded: bool) -> Result<Vec<u8>> {
    if coded != matches!(c.data(), ColumnData::Dictionary { .. }) {
        return Err(Error::Io("a text column mixes codes and plain text, which is a mistake in this program".into()));
    }
    let (words, n, mut out) = (rows.start / 64..rows.end.div_ceil(64), rows.len(), Vec::new());
    match c.validity() {
        None => out.push(1),
        Some(v) => pack::put_bits(&mut out, &v[words.clone()], n),
    }
    let nulls = out[0] != 1;
    let valid = |i: usize| c.validity().is_none_or(|v| v[(rows.start + i) / 64] >> ((rows.start + i) % 64) & 1 == 1);
    match c.data() {
        ColumnData::Bool(b) => pack::put_bits(&mut out, &b[words], n),
        ColumnData::Int64(_) | ColumnData::NarrowInt64(_) => {
            let v = c.data().integers(rows.clone()).expect("integers");
            pack::put_integers(&mut out, &filled(v, valid, nulls));
        }
        ColumnData::Float64(_) | ColumnData::NarrowFloat64(_) => {
            let v = c.data().floats(rows.clone()).expect("floats");
            pack::put_floats(&mut out, &filled(v, valid, nulls));
        }
        ColumnData::Utf8 { offsets, bytes } => {
            pack::put_texts(&mut out, Texts { offsets: &offsets[rows.start..=rows.end], bytes });
        }
        ColumnData::Dictionary { codes, .. } => {
            let v: Vec<i64> = codes[rows.clone()].iter().map(|c| i64::from(*c)).collect();
            pack::put_integers(&mut out, &filled(v.into(), valid, nulls));
        }
    }
    Ok(out)
}

/// Write a column and return its layout. One that is not loaded is read in pieces and never in memory as a whole.
pub(crate) fn write_packed(c: &Column, out: &mut dyn Write) -> Result<Layout> {
    // Asked only once, because a query may load the column meanwhile, and then it can have another form.
    let loaded = c.is_loaded();
    // Asking for the threads takes longer than writing a small table.
    let threads = if c.len() > ZONE_ROWS { parallel::available() } else { 1 };
    let coder = if loaded { None } else { c.whole_dictionary()?.map(Coder::new) };
    let dictionary = if loaded { c.dictionary() } else { coder.as_ref().map(Coder::dictionary) };
    let one = |r: &Range<usize>| -> Result<_> {
        let i = r.start / ZONE_ROWS;
        // Texts together with their number, to know what they take in memory.
        let (p, rows) = if loaded { (Cow::Borrowed(c), r.clone()) } else { (Cow::Owned(c.piece(r.clone())?), 0..r.len()) };
        let numbers = matches!(c.data_type(), DataType::Int64 | DataType::Float64);
        let bounds = match () {
            () if !numbers => None,
            () if loaded => bounds(c.zones(), i),
            () => bounds(&Zones::of(&p), 0),
        };
        let p = match (&coder, p.data()) {
            (Some(d), _) => Cow::Owned(d.encode(&p)),
            // The rows in the file have a dictionary, but with those added since there are too many texts for one.
            (None, ColumnData::Dictionary { .. }) if dictionary.is_none() => Cow::Owned(p.piece(0..p.len())?),
            _ => p,
        };
        let text = if let ColumnData::Utf8 { offsets, .. } = p.data() { offsets[rows.end] - offsets[rows.start] } else { 0 };
        let nulls = p.validity().is_some();
        Ok((encode(&p, rows, dictionary.is_some())?, bounds, text as u64, nulls))
    };
    let (mut at, mut index, mut text, mut validity) = (0u64, Vec::new(), 0, false);
    let all: Vec<_> = pieces(c.len()).collect();
    for some in all.chunks(4 * threads) {
        // One after the other is faster for small tables.
        for piece in parallel::map(some.iter(), threads.min(some.len()), one) {
            let (bytes, bounds, more, nulls) = piece?;
            out.write_all(&bytes)?;
            at += bytes.len() as u64;
            text += more;
            validity |= nulls;
            index.extend(at.to_le_bytes());
            index.push(bounds.is_some().into());
            let (lo, hi) = bounds.unwrap_or_default();
            index.extend(lo.to_le_bytes());
            index.extend(hi.to_le_bytes());
        }
    }
    if let Some(d) = dictionary {
        // In pieces as well, so that a few bytes never stand for any number of entries.
        for r in pieces(d.len()) {
            let mut bytes = Vec::new();
            pack::put_texts(&mut bytes, Texts { offsets: &d.offsets()[r.start..=r.end], bytes: d.bytes() });
            out.write_all(&bytes)?;
            at += bytes.len() as u64;
        }
        text = d.bytes().len() as u64;
    }
    out.write_all(&index)?;
    Ok(Layout { validity, text, entries: dictionary.map(|d| d.len() as u64), packed: Some(at + index.len() as u64) })
}

pub(crate) fn dictionary(l: &Layout, bytes: &[u8]) -> Result<Dictionary> {
    let Some(n) = l.entries.and_then(|n| usize::try_from(n).ok()).filter(|n| u32::try_from(*n).is_ok()) else {
        return corrupt("invalid size of a dictionary");
    };
    let (mut b, mut offsets, mut text) = (Bytes(bytes), vec![0], Vec::new());
    for r in pieces(n) {
        pack::texts(&mut b, r.len(), &mut offsets, &mut text)?;
        if text.len() as u64 > l.text {
            return corrupt("invalid size of a dictionary");
        }
    }
    if !b.0.is_empty() || text.len() as u64 != l.text {
        return corrupt("invalid size of a dictionary");
    }
    let Ok(text) = String::from_utf8(text) else { return corrupt("text is not utf8") };
    Dictionary::from_parts(offsets, text).map_err(damaged)
}

enum Data {
    Bool(Vec<u64>),
    Int64(Vec<i64>),
    Float64(Vec<f64>),
    Text(Vec<usize>, Vec<u8>),
    Codes(Vec<u32>),
}

/// Texts for which room is made without having seen any.
const ROOM: u64 = 16 << 20;

/// Puts pieces together. All but the last must have a multiple of 64 rows.
pub(crate) struct Pieces {
    data: Data,
    validity: Vec<u64>,
    nulls: bool,
    len: usize,
    /// Bytes of all texts, as the file says.
    text: u64,
}

impl Pieces {
    /// With room for so many rows, and for `text` bytes of text if those are not too many.
    pub fn new(ty: DataType, encoded: bool, rows: u64, text: u64) -> Result<Pieces> {
        let data = match ty {
            DataType::Bool => Data::Bool(reserve(rows.div_ceil(64))?),
            DataType::Int64 => Data::Int64(reserve(rows)?),
            DataType::Float64 => Data::Float64(reserve(rows)?),
            DataType::Utf8 if encoded => Data::Codes(reserve(rows)?),
            DataType::Utf8 => {
                let mut offsets = reserve(rows.saturating_add(1))?;
                offsets.push(0);
                Data::Text(offsets, reserve(text.min(ROOM))?)
            }
        };
        Ok(Pieces { data, validity: Vec::new(), nulls: false, len: 0, text })
    }

    /// The same, but with the memory of an earlier piece, if this thread has a spare one.
    pub fn reusing(ty: DataType, encoded: bool) -> Result<Pieces> {
        let mut p = Pieces::new(ty, encoded, 0, 0)?;
        match &mut p.data {
            Data::Int64(v) => *v = spare_integers(),
            Data::Float64(v) => *v = spare_floats(),
            Data::Codes(v) => *v = spare_codes(),
            Data::Bool(_) | Data::Text(..) => {}
        }
        Ok(p)
    }

    /// Decode a piece at the beginning of `b`.
    pub fn add(&mut self, b: &mut Bytes, rows: usize) -> Result<()> {
        let valid = pack::bits(b, rows)?;
        let start = self.len;
        self.len += rows;
        let null = |i: &usize| valid[i / 64] >> (i % 64) & 1 == 0;
        let nulls = valid.iter().map(|w| w.count_ones() as usize).sum::<usize>() < rows;
        fn clear<T: Default>(v: &mut [T], nulls: bool, null: impl Fn(&usize) -> bool) {
            if nulls {
                (0..v.len()).filter(null).for_each(|i| v[i] = T::default());
            }
        }
        match &mut self.data {
            Data::Bool(v) => v.extend(pack::bits(b, rows)?),
            Data::Int64(v) => {
                pack::integers(b, rows, v, |x| x)?;
                clear(&mut v[start..], nulls, null);
            }
            Data::Float64(v) => {
                pack::floats(b, rows, v)?;
                clear(&mut v[start..], nulls, null);
            }
            Data::Text(offsets, bytes) => pack::texts(b, rows, offsets, bytes)?,
            Data::Codes(v) => {
                // What is no u32 is no code of any dictionary.
                pack::integers(b, rows, v, |x| u32::try_from(x).unwrap_or(u32::MAX))?;
                clear(&mut v[start..], nulls, null);
            }
        }
        self.nulls |= nulls;
        self.validity.extend(valid);
        Ok(())
    }

    /// Add the rows of `more`, a column of the same kind. For texts, `new` was told how many bytes there are.
    pub fn append(&mut self, more: Pieces) -> Result<()> {
        match (&mut self.data, more.data) {
            (Data::Bool(v), Data::Bool(m)) => v.extend(m),
            (Data::Int64(v), Data::Int64(m)) => v.extend(m),
            (Data::Float64(v), Data::Float64(m)) => v.extend(m),
            (Data::Codes(v), Data::Codes(m)) => v.extend(m),
            (Data::Text(offsets, bytes), Data::Text(o, m)) => {
                let (len, room) = (bytes.len() as u64, bytes.capacity() as u64);
                if len + m.len() as u64 > self.text {
                    return corrupt("wrong size of texts");
                }
                if len + m.len() as u64 > room {
                    // Much more at once, but not all that the file only claims to have.
                    let more = (8 * len).max(ROOM).max(m.len() as u64).min(self.text - len);
                    bytes.try_reserve_exact(more as usize).map_err(|_| Error::Io("not enough memory".into()))?;
                }
                offsets.extend(o[1..].iter().map(|o| o + len as usize));
                bytes.extend(m);
            }
            _ => unreachable!("columns of different kinds"),
        }
        self.nulls |= more.nulls;
        self.validity.extend(more.validity);
        self.len += more.len;
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn text(&self) -> u64 {
        if let Data::Text(_, b) = &self.data { b.len() as u64 } else { 0 }
    }

    /// The parts of a column, for one of the functions that check them.
    pub fn finish(self, dictionary: Option<Dictionary>) -> Result<(ColumnData, Option<Vec<u64>>, usize)> {
        let data = match (self.data, dictionary) {
            (Data::Bool(v), _) => ColumnData::Bool(v),
            (Data::Int64(v), _) => ColumnData::Int64(v.into()),
            (Data::Float64(v), _) => ColumnData::Float64(v.into()),
            (Data::Text(offsets, bytes), _) => {
                let Ok(bytes) = String::from_utf8(bytes) else { return corrupt("text is not utf8") };
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
            (Data::Codes(codes), Some(dictionary)) => ColumnData::Dictionary { codes: codes.into(), dictionary },
            (Data::Codes(_), None) => return corrupt("no dictionary"),
        };
        Ok((data, self.nulls.then_some(self.validity), self.len))
    }
}
