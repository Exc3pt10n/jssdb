//! Columns that are loaded in pieces, on several threads, and joined at the end.

use crate::append::push_bits;
use crate::parts::check;
use crate::{Bits, Column, ColumnData};
use jssdb_types::{DataType, Error, Result};

/// Some successive rows of a column, without the statistics that a `Column` has.
pub struct Chunk {
    pub(crate) data: ColumnData,
    pub(crate) validity: Bits,
    pub(crate) nulls: bool,
    pub(crate) len: usize,
}

impl Chunk {
    pub(crate) fn empty(ty: DataType) -> Chunk {
        Chunk { data: ColumnData::empty(ty), validity: vec![], nulls: false, len: 0 }
    }

    /// Check values like `Column::from_parts`, except that `validity` is needed in any case.
    /// Dictionaries are refused, since those of several chunks would differ.
    pub fn from_parts(data: ColumnData, validity: Bits, len: usize) -> Result<Chunk> {
        if matches!(data, ColumnData::Dictionary { .. }) {
            return Err(Error::Storage("a chunk cannot have a dictionary".into()));
        }
        let nulls = check(&data, Some(&validity), len)? > 0;
        let mut chunk = Chunk { data, validity, nulls, len };
        chunk.shrink();
        Ok(chunk)
    }

    /// Chunks wait for the end of the file, so they should not hold spare memory.
    pub(crate) fn shrink(&mut self) {
        self.validity.shrink_to_fit();
        match &mut self.data {
            ColumnData::Bool(b) => b.shrink_to_fit(),
            ColumnData::Int64(d) => d.shrink_to_fit(),
            ColumnData::Float64(d) => d.shrink_to_fit(),
            ColumnData::Utf8 { offsets, bytes } => {
                offsets.shrink_to_fit();
                bytes.shrink_to_fit();
            }
            ColumnData::Dictionary { .. } => {}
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
        return Column::assemble(p.data, p.nulls.then_some(p.validity), p.len);
    }
    let rows: usize = parts.iter().map(|p| p.len).sum();
    let nulls = parts.iter().any(|p| p.nulls);
    let text = |p: &Chunk| if let ColumnData::Utf8 { bytes, .. } = &p.data { bytes.len() } else { 0 };
    let text: usize = parts.iter().map(text).sum();
    let mut data = ColumnData::empty(parts[0].data.data_type());
    match &mut data {
        ColumnData::Bool(b) => b.reserve_exact(rows.div_ceil(64)),
        ColumnData::Int64(d) => d.reserve_exact(rows),
        ColumnData::Float64(d) => d.reserve_exact(rows),
        ColumnData::Utf8 { offsets, bytes } => {
            offsets.reserve_exact(rows);
            bytes.reserve_exact(text);
        }
        ColumnData::Dictionary { .. } => {}
    }
    let (mut validity, mut len) = (Bits::with_capacity(if nulls { rows.div_ceil(64) } else { 0 }), 0);
    for p in parts {
        if nulls {
            push_bits(&mut validity, len, &p.validity, p.len);
        }
        match (&mut data, p.data) {
            (ColumnData::Bool(a), ColumnData::Bool(b)) => push_bits(a, len, &b, p.len),
            (ColumnData::Int64(a), ColumnData::Int64(b)) => a.extend(b),
            (ColumnData::Float64(a), ColumnData::Float64(b)) => a.extend(b),
            (ColumnData::Utf8 { offsets, bytes }, ColumnData::Utf8 { offsets: o, bytes: b }) => {
                let base = bytes.len();
                offsets.extend(o[1..].iter().map(|o| base + o));
                bytes.push_str(&b);
            }
            _ => unreachable!("chunks of a column have one type"),
        }
        len += p.len;
    }
    Column::assemble(data, nulls.then_some(validity), len)
}
