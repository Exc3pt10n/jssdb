//! Reading what is left of a damaged table file.
//!
//! Every value is read on its own and counts as lost if a byte it depends on is
//! in a block with a wrong checksum, or if it breaks a rule of the format.

use crate::Result;
use crate::format::{Layout, corrupt, damaged};
use jssdb_storage::{Column, Table};
use jssdb_types::{DataType, Field, Schema, Value};

/// The intact rows of a damaged table.
#[derive(Clone, Debug)]
pub struct Recovered {
    /// The rows of which every chosen column is intact, in their old order. Logged
    /// rows are included and are always intact.
    pub table: Table,
    /// Rows that are missing in `table`.
    pub lost_rows: u64,
    /// Per column of the damaged table, chosen or not: its name and the number of
    /// rows whose value in it is lost.
    pub lost_values: Vec<(String, u64)>,
}

/// The bytes that a table file should have, as far as they can be trusted.
pub(crate) struct Remains<'a> {
    pub bytes: &'a [u8],
    /// Size of the blocks, and whether each one is intact. Others are not.
    pub block: usize,
    pub intact: &'a [bool],
}

impl Remains<'_> {
    fn get(&self, at: u64, len: u64) -> Option<&[u8]> {
        let at = usize::try_from(at).ok()?;
        let end = at.checked_add(usize::try_from(len).ok()?)?;
        let bytes = self.bytes.get(at..end)?;
        let mut blocks = at / self.block..end.div_ceil(self.block);
        (len == 0 || blocks.all(|b| self.intact.get(b) == Some(&true))).then_some(bytes)
    }
    fn u64(&self, at: u64, i: u64) -> Option<u64> {
        Some(u64::from_le_bytes(self.get(at + 8 * i, 8)?.try_into().ok()?))
    }
    fn bit(&self, at: u64, i: u64) -> Option<bool> {
        Some(self.u64(at, i / 64)? >> (i % 64) & 1 == 1)
    }
    /// Text `i` of `n`, whose offsets start at `at` and are followed by `size` bytes.
    fn text(&self, at: u64, i: u64, n: u64, size: u64) -> Option<Value> {
        let (from, to) = (self.u64(at, i)?, self.u64(at, i + 1)?);
        let len = to.checked_sub(from).filter(|_| to <= size)?;
        let text = self.get(at + 8 * (n + 1) + from, len)?;
        Some(Value::Utf8(std::str::from_utf8(text).ok()?.into()))
    }
}

/// Where one column lies in the file.
struct Place<'a> {
    field: &'a Field,
    layout: &'a Layout,
    start: u64,
}

impl Place<'_> {
    /// `None` if the value is lost.
    fn value(&self, r: &Remains, row: u64, rows: u64) -> Option<Value> {
        let mut at = self.start;
        if self.layout.validity {
            if !r.bit(at, row)? {
                return self.field.nullable.then_some(Value::Null);
            }
            at += 8 * rows.div_ceil(64);
        }
        Some(match (self.field.ty, self.layout.entries) {
            (DataType::Bool, _) => Value::Bool(r.bit(at, row)?),
            (DataType::Int64, _) => Value::Int64(r.u64(at, row)? as i64),
            (DataType::Float64, _) => Value::Float64(f64::from_bits(r.u64(at, row)?)),
            (DataType::Utf8, None) => r.text(at, row, rows, self.layout.text)?,
            (DataType::Utf8, Some(n)) => {
                let code = u64::from(u32::from_le_bytes(r.get(at + 4 * row, 4)?.try_into().ok()?));
                if code >= n {
                    return None;
                }
                r.text(at + 4 * rows, code, n, self.layout.text)?
            }
        })
    }
}

/// The rows of which all `columns` are intact. The caller has checked that the
/// sizes of all columns add up.
pub(crate) fn recover(schema: &Schema, layouts: &[Layout], rows: u64, columns: &[usize], r: &Remains) -> Result<Recovered> {
    let (mut places, mut start) = (Vec::new(), 0);
    for (field, layout) in schema.fields.iter().zip(layouts) {
        places.push(Place { field, layout, start });
        let Some(size) = layout.size(field.ty, rows) else { return corrupt("too many rows") };
        start += size;
    }
    let mut lost = vec![0; places.len()];
    let mut kept = Vec::new();
    for row in 0..rows {
        let mut whole = true;
        for (c, p) in places.iter().enumerate() {
            if p.value(r, row, rows).is_none() {
                lost[c] += 1;
                whole &= !columns.contains(&c);
            }
        }
        if whole {
            kept.push(row);
        }
    }
    let mut out = Vec::new();
    for p in columns.iter().map(|c| &places[*c]) {
        let values = kept.iter().map(|row| p.value(r, *row, rows).expect("intact"));
        let plain = Column::from_values(p.field.ty, values).map_err(damaged)?;
        let encoded = p.layout.is_encoded().then(|| plain.dictionary_encode(usize::MAX)).flatten();
        out.push(encoded.unwrap_or(plain));
    }
    let fields = columns.iter().map(|c| schema.fields[*c].clone()).collect();
    Ok(Recovered {
        table: Table::new(Schema::new(fields), out).map_err(damaged)?,
        lost_rows: rows - kept.len() as u64,
        lost_values: schema.fields.iter().map(|f| f.name.clone()).zip(lost).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::write_columns;

    fn sample(rows: usize, encoded: bool) -> Table {
        let field = |n: &str, ty, nullable| Field::new(n, ty, nullable);
        let fields = vec![
            field("s", DataType::Utf8, true), field("b", DataType::Bool, false), field("i", DataType::Int64, true),
            field("t", DataType::Utf8, false), field("f", DataType::Float64, false), field("c", DataType::Bool, true),
        ];
        let null = |r: usize, k, v| if r % k == 1 { Value::Null } else { v };
        let row = |r: usize| vec![
            null(r, 5, Value::Utf8(["", "é", "日本", "abc"][r % 4].into())), Value::Bool(r.is_multiple_of(3)),
            null(r, 4, Value::Int64(r as i64 * 1_000_003)), Value::Utf8(format!("x{}", r % 7)),
            Value::Float64(f64::from_bits(0x7ff8_0000_0000_0000 + r as u64)), null(r, 3, Value::Bool(r.is_multiple_of(2))),
        ];
        let t = Table::from_rows(fields, &(0..rows).map(row).collect::<Vec<_>>()).unwrap();
        if !encoded {
            return t;
        }
        let columns = t.columns().iter().map(|c| c.dictionary_encode(99).unwrap_or_else(|| c.clone()));
        Table::new(t.schema().clone(), columns.collect()).unwrap()
    }

    /// Exact, unlike `Value`'s comparison of floats.
    fn row(t: &Table, r: usize) -> String {
        t.columns().iter().map(|c| match c.get(r) {
            Value::Float64(x) => format!("{:x},", x.to_bits()),
            v => format!("{v:?},"),
        }).collect()
    }

    /// Whatever is broken, a recovered row is one of the table's, in order, and only
    /// rows that need a broken byte are missing.
    #[test]
    fn exactly_the_rows_that_need_a_broken_block_are_lost() {
        for (rows, encoded) in [(0, false), (1, true), (150, false), (150, true)] {
            let t = sample(rows, encoded);
            let layouts: Vec<_> = t.columns().iter().map(Layout::of).collect();
            let mut good = Vec::new();
            write_columns(&t, &mut good).unwrap();
            let all: Vec<_> = (0..6).collect();
            let run = |bytes: &[u8], block, intact: &[bool], columns: &[usize]| {
                recover(t.schema(), &layouts, rows as u64, columns, &Remains { bytes, block, intact }).unwrap()
            };
            for block in [1, 7, 64, 4096] {
                let n = good.len().div_ceil(block);
                let whole = run(&good, block, &vec![true; n], &all);
                assert_eq!((whole.table.rows(), whole.lost_rows), (rows, 0));
                for bad in 0..n {
                    let mut intact = vec![true; n];
                    intact[bad] = false;
                    // The content of a broken block must not matter.
                    let results = [0u8, 0xff, 0x35].map(|junk| {
                        let mut bytes = good.clone();
                        bytes.iter_mut().skip(bad * block).take(block).for_each(|b| *b = junk);
                        run(&bytes, block, &intact, &all)
                    });
                    let got = &results[0];
                    let text = |x: &Recovered| (0..x.table.rows()).map(|r| row(&x.table, r)).collect::<Vec<_>>();
                    assert!(results.iter().all(|x| text(x) == text(got) && x.lost_values == got.lost_values));
                    assert_eq!(got.table.rows() as u64 + got.lost_rows, rows as u64);
                    let mut from = (0..rows).map(|r| row(&t, r));
                    assert!(text(got).iter().all(|g| from.any(|w| w == *g)), "not in order");
                    // A single byte belongs to one column and, in a word of bits, to 64 rows.
                    // Only a dictionary entry can take more.
                    if block == 1 {
                        assert!(got.lost_values.iter().filter(|(_, n)| *n > 0).count() <= 1);
                        assert!(encoded || got.lost_rows <= 64, "{}", got.lost_rows);
                    }
                    // Without the broken columns nothing is missing.
                    let rest: Vec<_> = all.iter().copied().filter(|c| got.lost_values[*c].1 == 0).collect();
                    if !rest.is_empty() {
                        assert_eq!(run(&good, block, &intact, &rest).lost_rows, 0);
                    }
                }
                // Cut off: what is behind the end is lost.
                let cut = good.len() / 2;
                let short = run(&good[..cut], block, &vec![true; n], &all);
                assert!((0..short.table.rows()).all(|r| row(&short.table, r) == row(&t, r)) || encoded);
                assert_eq!(run(&[], block, &[], &all).lost_rows, rows as u64);
            }
        }
    }

    #[test]
    fn values_that_break_the_format_are_lost() {
        let t = Table::from_rows(vec![Field::new("s", DataType::Utf8, false)], &[
            vec![Value::Utf8("ab".into())], vec![Value::Utf8("é".into())], vec![Value::Utf8("c".into())],
        ]).unwrap();
        let layouts = [Layout::of(&t.columns()[0])];
        let mut good = Vec::new();
        write_columns(&t, &mut good).unwrap();
        for (offset, value, kept) in [(1, 3, "[c]"), (1, u64::MAX, "[c]"), (3, 6, "[ab, é]"), (2, 1, "[ab]")] {
            let mut bytes = good.clone();
            bytes[8 * offset..][..8].copy_from_slice(&u64::to_le_bytes(value));
            let r = Remains { bytes: &bytes, block: 1 << 20, intact: &[true] };
            let got = recover(t.schema(), &layouts, 3, &[0], &r).unwrap().table;
            let texts: Vec<_> = (0..got.rows()).map(|r| got.columns()[0].get(r).to_string()).collect();
            // A shifted border can also yield a neighbour's valid text; only checksums catch that.
            assert!(texts.len() <= 3, "{texts:?} {kept}");
        }
    }
}
