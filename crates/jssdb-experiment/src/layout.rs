//! The layouts to choose from, and what it takes to build them.

use jssdb_storage::{Column, ColumnData, Table};
use jssdb_types::{DataType, Error, Field, Result, Schema};
use std::io::BufRead;

fn bad(m: impl Into<String>) -> Error {
    Error::Storage(m.into())
}

/// Each value minus `base`, in the fewest bytes that hold the range.
#[derive(Clone, Debug)]
pub enum Offsets {
    U8(Vec<u8>),
    U16(Vec<u16>),
    U32(Vec<u32>),
}

#[derive(Clone, Debug)]
pub struct Narrow {
    pub base: i64,
    pub offsets: Offsets,
}

impl Narrow {
    /// `None` if the column is no integer column without NULLs or its range needs more than 32 bits.
    pub fn new(c: &Column) -> Option<Narrow> {
        let (ColumnData::Int64(d), None) = (c.data(), c.validity()) else { return None };
        let (base, max) = int_range(c)?;
        fn fit<T: TryFrom<u64>>(d: &[i64], base: i64) -> Vec<T> {
            d.iter().map(|v| T::try_from(v.wrapping_sub(base) as u64).ok().expect("within the range")).collect()
        }
        let offsets = match max.wrapping_sub(base) as u64 {
            0..=0xFF => Offsets::U8(fit(d, base)),
            0x100..=0xFFFF => Offsets::U16(fit(d, base)),
            0x1_0000..=0xFFFF_FFFF => Offsets::U32(fit(d, base)),
            _ => return None,
        };
        Some(Narrow { base, offsets })
    }

    pub fn heap_bytes(&self) -> usize {
        match &self.offsets {
            Offsets::U8(d) => d.len(),
            Offsets::U16(d) => d.len() * 2,
            Offsets::U32(d) => d.len() * 4,
        }
    }
}

/// Smallest and largest value of an integer column that has any.
pub fn int_range(c: &Column) -> Option<(i64, i64)> {
    use jssdb_types::Value::Int64;
    match (&c.stats().min, &c.stats().max) {
        (Some(Int64(a)), Some(Int64(b))) => Some((*a, *b)),
        _ => None,
    }
}

/// Which text columns are dictionary-encoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Text {
    Plain,
    /// The fixed rule of `Table::encode_text`.
    Rule,
    All,
}

impl Text {
    pub const ALL: [Text; 3] = [Text::Rule, Text::Plain, Text::All];
    pub fn name(self) -> &'static str {
        match self {
            Text::Plain => "plain",
            Text::Rule => "rule",
            Text::All => "all",
        }
    }
}

/// Run `f` for every item on up to `threads` threads; results keep their order.
pub fn each<I: Sync, T: Send>(threads: usize, items: &[I], f: impl Fn(&I) -> T + Sync) -> Vec<T> {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    let next = AtomicUsize::new(0);
    let work = || {
        let mut mine = vec![];
        while let Some((i, item)) = Some(next.fetch_add(1, Relaxed)).and_then(|i| Some((i, items.get(i)?))) {
            mine.push((i, f(item)));
        }
        mine
    };
    let parts = jssdb_execution::spread(threads, &|| next.load(Relaxed) < items.len(), &work);
    let mut all: Vec<(usize, T)> = parts.into_iter().flatten().collect();
    all.sort_by_key(|(i, _)| *i);
    all.into_iter().map(|(_, t)| t).collect()
}

/// The table, given with dictionaries by the fixed rule, with text stored as asked.
pub fn with_text(t: &Table, text: Text, threads: usize) -> Result<Table> {
    let columns = each(threads, t.columns(), |c| match text {
        Text::Plain => c.dictionary_decode(),
        Text::Rule => None,
        Text::All => c.dictionary_encode(usize::MAX),
    }.unwrap_or_else(|| c.clone()));
    Table::new(t.schema().clone(), columns)
}

/// The table with its rows sorted by an integer column, equal keys in their old order.
/// Columns must not hold NULLs.
pub fn sorted(t: &Table, column: usize, threads: usize) -> Result<Table> {
    let key = t.columns().get(column).ok_or_else(|| bad("no such column"))?;
    let ColumnData::Int64(d) = key.data() else { return Err(bad("sort column is not an integer")) };
    if t.columns().iter().any(|c| c.validity().is_some()) {
        return Err(bad("NULLs are not supported"));
    }
    if u32::try_from(t.rows()).is_err() {
        return Err(bad("too many rows"));
    }
    // Cut the key range at sampled values, then sort the parts independently.
    let mut sample: Vec<i64> = (0..t.rows()).step_by((t.rows() / 4096).max(1)).map(|r| d[r]).collect();
    sample.sort_unstable();
    let parts = threads.max(1) * 4;
    let mut cuts: Vec<i64> = (1..parts).filter_map(|p| sample.get(p * sample.len() / parts).copied()).collect();
    cuts.dedup();
    let part = |v: i64| cuts.partition_point(|c| *c <= v);
    let blocks: Vec<usize> = (0..t.rows()).step_by(1 << 18).collect();
    let scattered = each(threads, &blocks, |b| {
        let mut out = vec![Vec::new(); cuts.len() + 1];
        for r in *b..t.rows().min(b + (1 << 18)) {
            out[part(d[r])].push((d[r], r as u32));
        }
        out
    });
    let ids: Vec<usize> = (0..=cuts.len()).collect();
    let order = each(threads, &ids, |p| {
        let mut rows: Vec<(i64, u32)> = scattered.iter().flat_map(|b| b[*p].iter().copied()).collect();
        rows.sort_unstable();
        rows.into_iter().map(|(_, r)| r).collect::<Vec<u32>>()
    });
    drop(scattered);
    let order = order.concat();
    let rows = || order.iter().map(|r| *r as usize);
    let columns = each(threads, t.columns(), |c| {
        let data = match c.data() {
            ColumnData::Int64(d) => ColumnData::Int64(rows().map(|r| d[r]).collect()),
            ColumnData::Float64(d) => ColumnData::Float64(rows().map(|r| d[r]).collect()),
            ColumnData::Dictionary { codes, dictionary } => ColumnData::Dictionary {
                codes: rows().map(|r| codes[r]).collect(),
                dictionary: dictionary.clone(),
            },
            ColumnData::Utf8 { offsets, bytes } => {
                let (mut o, mut b) = (Vec::with_capacity(offsets.len()), String::with_capacity(bytes.len()));
                o.push(0);
                for r in rows() {
                    b.push_str(&bytes[offsets[r]..offsets[r + 1]]);
                    o.push(b.len());
                }
                ColumnData::Utf8 { offsets: o.into(), bytes: b.into() }
            }
            ColumnData::Bool(_) => return Err(bad("bool columns are not supported")),
            ColumnData::NarrowInt64(_) | ColumnData::NarrowFloat64(_) => return Err(bad("narrow columns are not supported")),
        };
        Column::from_parts(data, None, c.len())
    });
    Table::new(t.schema().clone(), columns.into_iter().collect::<Result<_>>()?)
}

/// Read a CSV of integers and text without NULLs, straight into typed columns. The
/// header names the columns; those in `text` are text. Quoted fields may span lines.
pub fn load_csv(mut from: impl BufRead, text: &[&str]) -> Result<Table> {
    let mut line = Vec::new();
    from.read_until(b'\n', &mut line).map_err(|e| bad(e.to_string()))?;
    let header = String::from_utf8(line).map_err(|e| bad(e.to_string()))?;
    let names: Vec<&str> = header.trim_end().split(',').map(|n| n.trim_matches('"')).collect();
    let fields: Vec<Field> = names
        .iter()
        .map(|n| Field::new(*n, if text.contains(n) { DataType::Utf8 } else { DataType::Int64 }, false))
        .collect();
    let mut data: Vec<ColumnData> = fields
        .iter()
        .map(|f| match f.ty {
            DataType::Utf8 => ColumnData::Utf8 { offsets: vec![0].into(), bytes: String::new().into() },
            _ => ColumnData::Int64(vec![].into()),
        })
        .collect();
    let (mut record, mut value, mut rows) = (Vec::new(), Vec::new(), 0usize);
    loop {
        record.clear();
        // An odd number of quotes means that a quoted field goes on in the next line.
        let mut quotes = 0;
        loop {
            let start = record.len();
            let n = from.read_until(b'\n', &mut record).map_err(|e| bad(e.to_string()))?;
            quotes += record[start..].iter().filter(|b| **b == b'"').count();
            if n == 0 || quotes % 2 == 0 {
                break;
            }
        }
        if quotes % 2 == 1 {
            return Err(bad("unterminated quote"));
        }
        if record.is_empty() {
            break;
        }
        let end = record.strip_suffix(b"\n").map_or(record.len(), <[u8]>::len);
        let end = record[..end].strip_suffix(b"\r").map_or(end, <[u8]>::len);
        let (record, mut at) = (&record[..end], 0);
        for (i, column) in data.iter_mut().enumerate() {
            value.clear();
            if record.get(at) == Some(&b'"') {
                at += 1;
                loop {
                    match record.get(at..) {
                        Some([b'"', b'"', ..]) => (value.push(b'"'), at += 2).1,
                        Some([b'"', ..]) => break at += 1,
                        Some([b, ..]) => (value.push(*b), at += 1).1,
                        _ => return Err(bad(format!("row {rows}: broken quoting"))),
                    }
                }
            } else {
                let len = record[at..].iter().position(|b| *b == b',').unwrap_or(record.len() - at);
                value.extend_from_slice(&record[at..at + len]);
                at += len;
            }
            let last = i + 1 == names.len();
            if if last { at != record.len() } else { record.get(at) != Some(&b',') } {
                return Err(bad(format!("row {rows}: wrong number of fields")));
            }
            at += 1;
            let s = std::str::from_utf8(&value).map_err(|e| bad(format!("row {rows}: {e}")))?;
            match column {
                ColumnData::Int64(d) => {
                    d.push(s.parse().map_err(|_| bad(format!("row {rows}, {}: '{s}' is no integer", names[i])))?);
                }
                ColumnData::Utf8 { offsets, bytes } => {
                    bytes.push_str(s);
                    offsets.push(bytes.len());
                }
                _ => unreachable!("only two types are loaded"),
            }
        }
        rows += 1;
    }
    let columns = data.into_iter().map(|d| Column::from_parts(d, None, rows)).collect::<Result<_>>()?;
    Table::new(Schema::new(fields), columns)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Value;

    #[test]
    fn csv_with_quotes_and_newlines() {
        let t = load_csv("a,s,b\n1,x,-2\n3,\"q\"\"r,\ns\",4\n5,,6".as_bytes(), &["s"]).unwrap();
        assert_eq!(t.rows(), 3);
        assert_eq!(t.columns()[1].get(1), Value::Utf8("q\"r,\ns".into()));
        assert_eq!(t.columns()[1].get(2), Value::Utf8(String::new()));
        assert_eq!(t.columns()[2].get(0), Value::Int64(-2));
        for broken in ["a\n1,2\n", "a,b\n1\n", "a\nx\n", "a\n\"1\n", "a\n\"1\"2\n", "a\n\n"] {
            assert!(load_csv(broken.as_bytes(), &[]).is_err(), "{broken:?}");
        }
    }

    #[test]
    fn narrow_keeps_extreme_ranges() {
        let c = |v: &[i64]| Column::from_values(DataType::Int64, v.iter().map(|v| Value::Int64(*v))).unwrap();
        assert!(matches!(Narrow::new(&c(&[-5, 250])).unwrap().offsets, Offsets::U8(d) if d == [0, 255]));
        assert!(matches!(Narrow::new(&c(&[-5, 251])).unwrap().offsets, Offsets::U16(d) if d == [0, 256]));
        assert!(Narrow::new(&c(&[i64::MIN, i64::MAX])).is_none());
        assert!(Narrow::new(&c(&[])).is_none());
    }
}
