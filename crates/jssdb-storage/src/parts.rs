//! Building columns from raw parts that nobody has checked yet, such as file contents.

use crate::chunks::View;
use crate::{Bits, Column, ColumnData, Dictionary, get_bit};
use jssdb_types::{Error, Result};

pub(crate) fn ensure(ok: bool, message: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Storage(message.into())) }
}

/// `n + 1` ascending offsets that cut all of `bytes` into valid strings.
fn check_offsets(offsets: &[usize], n: usize, bytes: &str) -> Result<()> {
    ensure(n.checked_add(1) == Some(offsets.len()), "wrong number of text offsets")?;
    ensure(offsets[0] == 0 && offsets[n] == bytes.len(), "text offsets do not span the text")?;
    ensure(offsets.is_sorted(), "text offsets decrease")?;
    ensure(offsets.iter().all(|o| bytes.is_char_boundary(*o)), "text offset inside a character")
}

fn check_bits(bits: &[u64], len: usize, what: &str) -> Result<()> {
    ensure(bits.len() == len.div_ceil(64), &format!("wrong {what} length"))?;
    let padding = if len % 64 == 0 { 0 } else { bits[len / 64] >> (len % 64) };
    ensure(padding == 0, &format!("{what} padding is not zero"))
}

/// Check every invariant of plain or encoded values, and count the NULLs.
pub(crate) fn check(data: View, validity: Option<&[u64]>, len: usize) -> Result<usize> {
    if let Some(v) = validity {
        check_bits(v, len, "validity")?;
    }
    let nulls = len - validity.map_or(len, |v| v.iter().map(|w| w.count_ones() as usize).sum());
    let null = |r: &usize| validity.is_some_and(|v| !get_bit(v, *r));
    let blank = |zero: &dyn Fn(usize) -> bool| {
        ensure(nulls == 0 || (0..len).filter(null).all(zero), "NULL slot is not zero")
    };
    match data {
        View::Bool(b) => {
            check_bits(b, len, "bool")?;
            blank(&|r| !get_bit(b, r))?;
        }
        View::Int64(d) => {
            ensure(d.len() == len, "wrong i64 length")?;
            blank(&|r| d[r] == 0)?;
        }
        View::Float64(d) => {
            ensure(d.len() == len, "wrong f64 length")?;
            blank(&|r| d[r].to_bits() == 0)?;
        }
        View::NarrowInt64(n) => {
            ensure(n.len() == len, "wrong number of narrow integers")?;
            blank(&|r| n.get(r) == 0)?;
        }
        View::NarrowFloat64(d) => {
            ensure(d.numbers().len() == len, "wrong number of narrow floats")?;
            blank(&|r| d.numbers().get(r) == 0)?;
        }
        View::Utf8 { offsets, bytes } => {
            check_offsets(offsets, len, bytes)?;
            blank(&|r| offsets[r] == offsets[r + 1])?;
        }
        View::Dictionary { codes, dictionary } => {
            ensure(codes.len() == len, "wrong number of codes")?;
            ensure(codes.iter().all(|c| (*c as usize) < dictionary.len()), "code outside dictionary")?;
            blank(&|r| codes[r] == 0)?;
        }
    }
    Ok(nulls)
}

impl Dictionary {
    pub fn from_parts(offsets: Vec<usize>, bytes: String) -> Result<Dictionary> {
        ensure(offsets.len() >= 2, "empty dictionary")?;
        ensure(u32::try_from(offsets.len()).is_ok(), "dictionary too large")?;
        check_offsets(&offsets, offsets.len() - 1, &bytes)?;
        let d = Dictionary { offsets: offsets.into(), bytes: bytes.into() };
        ensure((1..d.len() as u32).all(|c| d.get(c - 1) < d.get(c)), "dictionary not sorted and unique")?;
        Ok(d)
    }
}

impl Column {
    /// Check every invariant of the representation, then derive statistics and
    /// zones from the values. NULL slots must hold the zero value (code 0 for
    /// dictionaries) and `validity` must be `None` if there is no NULL.
    pub fn from_parts(data: ColumnData, validity: Option<Bits>, len: usize) -> Result<Column> {
        let nulls = check(data.view(), validity.as_deref(), len)?;
        ensure(validity.is_none() || nulls > 0, "validity without a NULL")?;
        Ok(Column::assemble(data, validity, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_every_broken_invariant() {
        let text = |o: &[usize], b: &str| ColumnData::Utf8 { offsets: o.to_vec().into(), bytes: b.into() };
        let dict = |o: &[usize], b: &str| Dictionary::from_parts(o.to_vec(), b.into());
        let codes = |c: &[u32]| ColumnData::Dictionary {
            codes: c.to_vec().into(),
            dictionary: dict(&[0, 1, 2], "ab").unwrap(),
        };
        let some = |v: u64| Some(vec![v]);
        let good = [
            (ColumnData::Bool(vec![0b01]), some(0b01), 2),
            (ColumnData::Bool(vec![]), None, 0),
            (ColumnData::Float64(vec![0.0, -0.0].into()), some(0b10), 2),
            (text(&[0, 2, 2], "é"), some(0b01), 2),
            (text(&[0], ""), None, 0),
            (codes(&[1, 0]), some(0b01), 2),
        ];
        for (data, validity, len) in good {
            Column::from_parts(data, validity, len).unwrap();
        }
        let bad = [
            (ColumnData::Bool(vec![0b100]), None, 2),
            (ColumnData::Bool(vec![0, 0]), None, 2),
            (ColumnData::Bool(vec![0b11]), some(0b01), 2),
            (ColumnData::Int64(vec![1].into()), None, 2),
            (ColumnData::Int64(vec![1, 2].into()), some(0b01), 2),
            (ColumnData::Int64(vec![1, 0].into()), some(0b101), 2),
            (ColumnData::Int64(vec![1, 0].into()), some(0b11), 2),
            (ColumnData::Int64(vec![1, 0].into()), Some(vec![]), 2),
            (ColumnData::Int64(vec![].into()), Some(vec![]), 0),
            (ColumnData::Float64(vec![1.0, -0.0].into()), some(0b01), 2),
            (text(&[0, 1, 2], "é"), None, 2),
            (text(&[0, 2, 1, 3], "abc"), None, 3),
            (text(&[0, 9, 3], "abc"), None, 2),
            (text(&[1, 2, 3], "abc"), None, 2),
            (text(&[0, 1, 2], "abc"), None, 2),
            (text(&[], ""), None, 0),
            (text(&[0, 1, 2], "ab"), some(0b01), 2),
            (text(&[0], ""), None, usize::MAX),
            (codes(&[0, 2]), None, 2),
            (codes(&[0]), None, 2),
            (codes(&[0, 1]), some(0b01), 2),
        ];
        for (i, (data, validity, len)) in bad.into_iter().enumerate() {
            assert!(Column::from_parts(data, validity, len).is_err(), "case {i}");
        }
        for (o, b) in [(&[0][..], ""), (&[], ""), (&[0, 1, 2], "ba"), (&[0, 1, 2], "aa"), (&[0, 1, 2], "é")] {
            assert!(dict(o, b).is_err(), "{o:?} {b}");
        }
    }
}
