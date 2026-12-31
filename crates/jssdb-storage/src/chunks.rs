//! Columns that are loaded in pieces, on several threads, and joined at the end.

use crate::append::push_bits;
use crate::parts::check;
use crate::{Bits, Column, ColumnData, Decimals, Dictionary, Narrow};
use jssdb_types::{DataType, Error, Result};

/// Values of a column under construction. NULL slots hold a zero value.
pub enum Plain {
    Bool(Bits),
    Int64(Vec<i64>),
    Float64(Vec<f64>),
    /// As in `ColumnData`.
    Utf8 { offsets: Vec<usize>, bytes: String },
}

impl Plain {
    /// No rows.
    pub(crate) fn empty(ty: DataType) -> Plain {
        match ty {
            DataType::Bool => Plain::Bool(vec![]),
            DataType::Int64 => Plain::Int64(vec![]),
            DataType::Float64 => Plain::Float64(vec![]),
            DataType::Utf8 => Plain::Utf8 { offsets: vec![0], bytes: String::new() },
        }
    }

    pub(crate) fn data_type(&self) -> DataType {
        match self {
            Plain::Bool(_) => DataType::Bool,
            Plain::Int64(_) => DataType::Int64,
            Plain::Float64(_) => DataType::Float64,
            Plain::Utf8 { .. } => DataType::Utf8,
        }
    }

    pub(crate) fn view(&self) -> View<'_> {
        match self {
            Plain::Bool(b) => View::Bool(b),
            Plain::Int64(d) => View::Int64(d),
            Plain::Float64(d) => View::Float64(d),
            Plain::Utf8 { offsets, bytes } => View::Utf8 { offsets, bytes },
        }
    }
}

impl From<Plain> for ColumnData {
    /// Copies nothing.
    fn from(p: Plain) -> ColumnData {
        match p {
            Plain::Bool(b) => ColumnData::Bool(b),
            Plain::Int64(d) => ColumnData::Int64(d.into()),
            Plain::Float64(d) => ColumnData::Float64(d.into()),
            Plain::Utf8 { offsets, bytes } => ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() },
        }
    }
}

/// Values, whether they are finished or not.
pub(crate) enum View<'a> {
    Bool(&'a [u64]),
    Int64(&'a [i64]),
    Float64(&'a [f64]),
    Utf8 { offsets: &'a [usize], bytes: &'a str },
    Dictionary { codes: &'a [u32], dictionary: &'a Dictionary },
    NarrowInt64(&'a Narrow),
    NarrowFloat64(&'a Decimals),
}

/// Some successive rows of a column, without the statistics that a `Column` has.
pub struct Chunk {
    pub(crate) data: Plain,
    pub(crate) validity: Bits,
    pub(crate) nulls: bool,
    pub(crate) len: usize,
}

impl Chunk {
    pub(crate) fn empty(ty: DataType) -> Chunk {
        Chunk { data: Plain::empty(ty), validity: vec![], nulls: false, len: 0 }
    }

    /// Check values like `Column::from_parts`, except that `validity` is needed in any case.
    pub fn from_parts(data: Plain, validity: Bits, len: usize) -> Result<Chunk> {
        let nulls = check(data.view(), Some(&validity), len)? > 0;
        let mut chunk = Chunk { data, validity, nulls, len };
        chunk.shrink();
        Ok(chunk)
    }

    pub(crate) fn bytes(&self) -> usize {
        let values = match &self.data {
            Plain::Bool(b) => 8 * b.len(),
            Plain::Int64(d) => 8 * d.len(),
            Plain::Float64(d) => 8 * d.len(),
            Plain::Utf8 { offsets, bytes } => 8 * offsets.len() + bytes.len(),
        };
        8 * self.validity.len() + values
    }

    /// Chunks wait for the end of the file, so they should not hold spare memory.
    pub(crate) fn shrink(&mut self) {
        self.validity.shrink_to_fit();
        match &mut self.data {
            Plain::Bool(b) => b.shrink_to_fit(),
            Plain::Int64(d) => d.shrink_to_fit(),
            Plain::Float64(d) => d.shrink_to_fit(),
            Plain::Utf8 { offsets, bytes } => {
                offsets.shrink_to_fit();
                bytes.shrink_to_fit();
            }
        }
    }
}

impl Column {
    /// A column of type `ty` with the rows of all chunks in order.
    pub fn from_chunks(ty: DataType, mut chunks: Vec<Chunk>) -> Result<Column> {
        if chunks.iter().any(|c| c.data.data_type() != ty) {
            return Err(Error::Storage(format!("a chunk of a {ty} column has another type")));
        }
        if chunks.is_empty() {
            chunks.push(Chunk::empty(ty));
        }
        Ok(join(chunks))
    }
}

/// Join the chunks of one column, of which there is at least one, freeing each as soon as it is copied.
pub(crate) fn join(mut parts: Vec<Chunk>) -> Column {
    if parts.len() == 1 {
        let p = parts.remove(0);
        return Column::assemble(p.data.into(), p.nulls.then_some(p.validity), p.len);
    }
    let rows: usize = parts.iter().map(|p| p.len).sum();
    let nulls = parts.iter().any(|p| p.nulls);
    let text = |p: &Chunk| if let Plain::Utf8 { bytes, .. } = &p.data { bytes.len() } else { 0 };
    let text: usize = parts.iter().map(text).sum();
    let mut data = Plain::empty(parts[0].data.data_type());
    match &mut data {
        Plain::Bool(b) => b.reserve_exact(rows.div_ceil(64)),
        Plain::Int64(d) => d.reserve_exact(rows),
        Plain::Float64(d) => d.reserve_exact(rows),
        Plain::Utf8 { offsets, bytes } => {
            offsets.reserve_exact(rows);
            bytes.reserve_exact(text);
        }
    }
    let (mut validity, mut len) = (Bits::with_capacity(if nulls { rows.div_ceil(64) } else { 0 }), 0);
    for p in parts {
        if nulls {
            push_bits(&mut validity, len, &p.validity, p.len);
        }
        match (&mut data, p.data) {
            (Plain::Bool(a), Plain::Bool(b)) => push_bits(a, len, &b, p.len),
            (Plain::Int64(a), Plain::Int64(b)) => a.extend(b),
            (Plain::Float64(a), Plain::Float64(b)) => a.extend(b),
            (Plain::Utf8 { offsets, bytes }, Plain::Utf8 { offsets: o, bytes: b }) => {
                let base = bytes.len();
                offsets.extend(o[1..].iter().map(|o| base + o));
                bytes.push_str(&b);
            }
            _ => unreachable!("chunks of a column have one type"),
        }
        len += p.len;
    }
    Column::assemble(data.into(), nulls.then_some(validity), len)
}
