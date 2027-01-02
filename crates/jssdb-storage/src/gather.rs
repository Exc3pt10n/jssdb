//! Rows of several columns in any order.

use crate::stored::Values;
use crate::{Bits, Column, ColumnData, get_bit, parallel, ZONE_ROWS};
use jssdb_types::{DataType, Error, Result};

/// Rows of a few columns of one type, numbered through all of them.
struct From<'a> {
    columns: Vec<&'a Values>,
    /// The first row of each.
    starts: Vec<usize>,
}

impl From<'_> {
    #[inline]
    fn place(&self, row: u32) -> (usize, usize) {
        let row = row as usize;
        if self.starts.len() == 1 {
            return (0, row);
        }
        let of = self.starts.partition_point(|s| *s <= row) - 1;
        (of, row - self.starts[of])
    }

    fn bits(&self, rows: &[u32], one: impl Fn(usize, usize) -> bool) -> Bits {
        let word = |w: &[u32]| {
            w.iter().enumerate().fold(0, |bits, (i, r)| {
                let (of, row) = self.place(*r);
                bits | u64::from(one(of, row)) << i
            })
        };
        rows.chunks(64).map(word).collect()
    }
}

impl Column {
    /// The rows `rows` of these columns in this order, numbered from the first row of the first column to the last of the last.
    pub fn gather(ty: DataType, columns: &[&Column], rows: &[u32]) -> Result<Column> {
        if let Some(c) = columns.iter().find(|c| c.data_type() != ty) {
            return Err(Error::Storage(format!("a column of type {} instead of {ty}", c.data_type())));
        }
        columns.iter().try_for_each(|c| c.load())?;
        let all = columns.iter().map(|c| c.len()).sum::<usize>();
        if let [one] = columns && rows.len() == all && rows.iter().enumerate().all(|(i, r)| i == *r as usize) {
            return Ok(Column::clone(one));
        }
        if rows.iter().any(|r| *r as usize >= all) {
            return Err(Error::Storage(format!("a row outside of {all} rows")));
        }
        // None is empty, so that the last one that begins at most at a row has it.
        let columns: Vec<&Values> = columns.iter().filter(|c| !c.is_empty()).map(|c| &***c).collect();
        let starts = columns.iter().scan(0, |n, c| Some(std::mem::replace(n, *n + c.len))).collect();
        let from = From { columns, starts };
        let nulls = from.columns.iter().any(|c| c.validity.is_some());
        let valid = |of: usize, row| from.columns[of].validity.as_ref().is_none_or(|v| get_bit(v, row));
        let validity = nulls.then(|| from.bits(rows, valid)).filter(|v| v.iter().map(|w| w.count_ones() as usize).sum::<usize>() < rows.len());
        let data = match ty {
            DataType::Bool => ColumnData::Bool(from.bits(rows, |of, row| {
                let ColumnData::Bool(b) = &from.columns[of].data else { unreachable!("a bool column") };
                get_bit(b, row)
            })),
            DataType::Int64 => {
                let all: Vec<_> = from.columns.iter().map(|c| c.data.integers(0..c.len).expect("integers")).collect();
                ColumnData::Int64(rows.iter().map(|r| from.place(*r)).map(|(of, row)| all[of][row]).collect())
            }
            DataType::Float64 => {
                let all: Vec<_> = from.columns.iter().map(|c| c.data.floats(0..c.len).expect("floats")).collect();
                ColumnData::Float64(rows.iter().map(|r| from.place(*r)).map(|(of, row)| all[of][row]).collect())
            }
            DataType::Utf8 => {
                let text = |r: &u32| {
                    let (of, row) = from.place(*r);
                    from.columns[of].text(row).unwrap_or("")
                };
                let mut bytes = String::with_capacity(rows.iter().map(|r| text(r).len()).sum());
                let mut offsets = Vec::with_capacity(rows.len() + 1);
                offsets.push(0);
                for r in rows {
                    bytes.push_str(text(r));
                    offsets.push(bytes.len());
                }
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
        };
        Ok(Column::assemble(data, validity, rows.len()))
    }
}

/// Do something for several columns of `rows` rows, on several threads if that is worth it.
pub fn each_column<T: Send, R: Send>(columns: Vec<T>, rows: usize, f: impl Fn(T) -> Result<R> + Sync) -> Result<Vec<R>> {
    let threads = if rows < ZONE_ROWS / 8 { 1 } else { parallel::available().min(columns.len()) };
    parallel::map(columns.into_iter(), threads, f).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Value;

    #[test]
    fn rows_from_several_columns() {
        let value = |ty, n: i64| match ty {
            _ if n % 5 == 0 => Value::Null,
            DataType::Bool => Value::Bool(n % 2 == 0),
            DataType::Int64 => Value::Int64(n * 1_000_003),
            DataType::Float64 => Value::Float64(n as f64 / 8.0),
            DataType::Utf8 => Value::Utf8("ä".repeat(n as usize % 3)),
        };
        for ty in [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8] {
            let column = |r: std::ops::Range<i64>| Column::from_values(ty, r.map(|n| value(ty, n))).unwrap();
            let (a, b, c) = (column(0..70), column(70..70), column(70..300));
            let c = c.narrow().or_else(|| c.dictionary_encode(9)).unwrap_or(c);
            for step in [1, 7, 299] {
                let rows: Vec<u32> = (0..300).map(|i| i * step % 300).filter(|r| r % 5 != 1).collect();
                let got = Column::gather(ty, &[&a, &b, &c], &rows).unwrap();
                let want = Column::from_values(ty, rows.iter().map(|r| value(ty, i64::from(*r)))).unwrap();
                assert_eq!(format!("{:?}", *got), format!("{:?}", *want));
            }
            assert!(Column::gather(ty, &[&a, &c], &[300]).is_err());
            assert!(Column::gather(ty, &[&b], &[]).unwrap().is_empty());
            assert!(Column::gather(ty, &[], &[]).unwrap().is_empty());
            let same: Vec<u32> = (0..70).collect();
            assert!(std::sync::Arc::ptr_eq(Column::gather(ty, &[&a], &same).unwrap().identity(), a.identity()));
        }
        assert!(Column::gather(DataType::Bool, &[&Column::from_values(DataType::Int64, []).unwrap()], &[]).is_err());
    }
}
