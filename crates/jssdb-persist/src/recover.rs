//! Reading what is left of a damaged table file.
//!
//! Every value is read on its own and counts as lost if a byte it depends on is
//! in a block with a wrong checksum, or if it breaks a rule of the format. In a compressed column
//! that concerns all values of a piece.

use crate::Result;
use crate::format::{Bytes, Layout, corrupt, damaged};
use crate::piece::{self, Index, Pieces, index_size, pieces};
use jssdb_storage::{Column, ColumnData, Dictionary, Table, ZONE_ROWS};
use jssdb_types::{DataType, Field, Schema};
use std::ops::Range;

/// The intact rows of a damaged table. Rows are counted from 0 as they were before the
/// damage: those of the file and then those of the log, without the ones it removes.
#[derive(Clone, Debug)]
pub struct Recovered {
    /// The rows in which every chosen column is intact, in their old order.
    /// Rows in the log are always intact.
    pub table: Table,
    /// The rows that are missing in `table`, ascending and not adjacent.
    pub lost: Vec<Range<u64>>,
    /// Every column of the damaged table, chosen or not, and the rows whose
    /// value in it is lost.
    pub columns: Vec<(Field, Vec<Range<u64>>)>,
}

impl Recovered {
    pub fn lost_rows(&self) -> u64 {
        count(&self.lost)
    }
}

/// Number of rows in ranges that do not overlap.
pub fn count(ranges: &[Range<u64>]) -> u64 {
    ranges.iter().map(|r| r.end - r.start).sum()
}

/// The bytes that a table file should have, as far as they can be trusted.
pub(crate) struct Remains {
    pub bytes: Vec<u8>,
    /// Size of the blocks, and whether each one is intact. Others are not.
    pub block: usize,
    pub intact: Vec<bool>,
}

/// One value as it is stored.
enum Slot<'a> {
    Null,
    /// A bool, or the bits of a number.
    Word(u64),
    Text(&'a str),
    /// Of a dictionary entry that is intact.
    Code(u32),
}

impl Slot<'_> {
    fn word(&self) -> u64 {
        if let Slot::Word(w) = self { *w } else { 0 }
    }
    /// Whether this may stand in the place of a NULL.
    fn is_blank(&self) -> bool {
        matches!(self, Slot::Null | Slot::Word(0) | Slot::Text("") | Slot::Code(0))
    }
}

impl Remains {
    fn get(&self, at: u64, len: u64) -> Option<&[u8]> {
        let at = usize::try_from(at).ok()?;
        let end = at.checked_add(usize::try_from(len).ok()?)?;
        if len == 0 {
            return Some(&[]);
        }
        let bytes = self.bytes.get(at..end)?;
        (at / self.block..end.div_ceil(self.block)).all(|b| self.intact.get(b) == Some(&true)).then_some(bytes)
    }
    /// The bytes from `at` to `end`, or to the first broken block.
    fn run(&self, at: u64, end: u64) -> &[u8] {
        let clip = |n: u64| usize::try_from(n).unwrap_or(usize::MAX).min(self.bytes.len());
        let (at, end) = (clip(at), clip(end));
        let broken = (at / self.block..end.div_ceil(self.block)).find(|b| self.intact.get(*b) != Some(&true));
        let end = broken.map_or(end, |b| end.min(b * self.block)).max(at);
        &self.bytes[at..end]
    }
    fn u64(&self, at: u64, i: u64) -> Option<u64> {
        Some(u64::from_le_bytes(self.get(at + 8 * i, 8)?.try_into().ok()?))
    }
    /// Bit `i` of `n`.
    fn bit(&self, at: u64, i: u64, n: u64) -> Option<bool> {
        let word = self.u64(at, i / 64)?;
        let padded = i / 64 == n / 64 && word >> (n % 64) != 0;
        (!padded).then_some(word >> (i % 64) & 1 == 1)
    }
    /// Text `i` of `n`, whose offsets start at `at` and are followed by `size` bytes.
    fn text(&self, at: u64, i: u64, n: u64, size: u64) -> Option<&str> {
        let (from, to) = (self.u64(at, i)?, self.u64(at, i + 1)?);
        if from > to || to > size || i == 0 && from != 0 || i + 1 == n && to != size {
            return None;
        }
        std::str::from_utf8(self.get(at + 8 * (n + 1) + from, to - from)?).ok()
    }
}

/// One column in the file.
struct Place<'a> {
    file: &'a Remains,
    field: &'a Field,
    layout: &'a Layout,
    rows: u64,
    start: u64,
}

impl<'a> Place<'a> {
    /// Where the part behind the validity bits starts.
    fn data(&self) -> u64 {
        self.start + if self.layout.validity { 8 * self.rows.div_ceil(64) } else { 0 }
    }

    /// `None` if the value is lost.
    fn slot(&self, row: u64) -> Option<Slot<'a>> {
        if self.layout.validity && !self.file.bit(self.start, row, self.rows)? {
            // A NULL is known even if the place for its value is lost.
            let blank = self.value(row).is_none_or(|v| v.is_blank());
            return (self.field.nullable && blank).then_some(Slot::Null);
        }
        self.value(row)
    }

    fn value(&self, row: u64) -> Option<Slot<'a>> {
        let (file, at) = (self.file, self.data());
        Some(match (self.field.ty, self.layout.entries) {
            (DataType::Bool, _) => Slot::Word(file.bit(at, row, self.rows)?.into()),
            (DataType::Int64 | DataType::Float64, _) => Slot::Word(file.u64(at, row)?),
            (DataType::Utf8, None) => Slot::Text(file.text(at, row, self.rows, self.layout.text)?),
            (DataType::Utf8, Some(_)) => {
                let code = u32::from_le_bytes(file.get(at + 4 * row, 4)?.try_into().ok()?);
                self.entry(code)?;
                Slot::Code(code)
            }
        })
    }

    fn entry(&self, code: u32) -> Option<&'a str> {
        let (n, at) = (self.layout.entries?, self.data() + 4 * self.rows);
        if u64::from(code) < n { self.file.text(at, code.into(), n, self.layout.text) } else { None }
    }

    fn lost(&self) -> Vec<Range<u64>> {
        let mut lost: Vec<Range<u64>> = Vec::new();
        for row in (0..self.rows).filter(|r| self.slot(*r).is_none()) {
            match lost.last_mut() {
                Some(l) if l.end == row => l.end += 1,
                _ => lost.push(row..row + 1),
            }
        }
        lost
    }

    /// The column with only the rows `kept`, which must be intact, in the same
    /// representation. A dictionary keeps only the entries that are used.
    fn gather(&self, kept: impl Iterator<Item = u64> + Clone) -> Result<Column> {
        let slots = || kept.clone().map(|r| self.slot(r).expect("intact"));
        let bits = |f: fn(&Slot) -> bool| {
            let (mut words, mut n) = (Vec::new(), 0usize);
            for s in slots() {
                if n % 64 == 0 {
                    words.push(0u64);
                }
                words[n / 64] |= u64::from(f(&s)) << (n % 64);
                n += 1;
            }
            (words, n)
        };
        let (valid, len) = bits(|s| !matches!(s, Slot::Null));
        let nulls = valid.iter().map(|w| w.count_ones() as usize).sum::<usize>() < len;
        let data = match (self.field.ty, self.layout.entries) {
            (DataType::Bool, _) => ColumnData::Bool(bits(|s| s.word() == 1).0),
            (DataType::Int64, _) => ColumnData::Int64(slots().map(|s| s.word() as i64).collect()),
            (DataType::Float64, _) => ColumnData::Float64(slots().map(|s| f64::from_bits(s.word())).collect()),
            (DataType::Utf8, None) => {
                let (offsets, bytes) = join(slots().map(|s| if let Slot::Text(t) = s { t } else { "" }));
                ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }
            }
            (DataType::Utf8, Some(_)) => {
                let code = |s| if let Slot::Code(c) = s { Some(c) } else { None };
                let mut used: Vec<u32> = slots().filter_map(code).collect();
                used.sort_unstable();
                used.dedup();
                let rank = |c| used.binary_search(&c).expect("collected above") as u32;
                let codes = slots().map(|s| code(s).map_or(0, rank)).collect();
                let (mut offsets, bytes) = join(used.iter().map(|c| self.entry(*c).expect("intact")));
                if used.is_empty() {
                    // A dictionary has at least one entry.
                    offsets.push(0);
                }
                ColumnData::Dictionary { codes, dictionary: Dictionary::from_parts(offsets, bytes).map_err(damaged)? }
            }
        };
        Column::from_parts(data, nulls.then_some(valid), len).map_err(damaged)
    }
}

fn join<'a>(texts: impl Iterator<Item = &'a str>) -> (Vec<usize>, String) {
    let (mut offsets, mut bytes) = (vec![0], String::new());
    for t in texts {
        bytes.push_str(t);
        offsets.push(bytes.len());
    }
    (offsets, bytes)
}

/// What is left of a compressed column, by pieces.
struct Packed<'a> {
    field: &'a Field,
    encoded: bool,
    rows: u64,
    pieces: Vec<Option<Column>>,
}

impl<'a> Packed<'a> {
    /// The column takes `size` bytes, which are not less than those of its index.
    fn read(file: &Remains, field: &'a Field, l: &Layout, rows: u64, start: u64, size: u64) -> Result<Packed<'a>> {
        let Ok(len) = usize::try_from(rows) else { return corrupt("too many rows") };
        let before = size - index_size(rows);
        let index = file.get(start + before, index_size(rows)).and_then(|b| Index::read(field.ty, b, before).ok());
        // Decoding ends where a piece ends, so without the index all up to the first damage can be found.
        let mut rest = Bytes(file.run(start, start + before));
        let whole = rest.0.len() as u64;
        let mut lost = false;
        let mut decoded = Vec::new();
        for (i, r) in pieces(len).enumerate() {
            let mut one = Pieces::new(field.ty, l.is_encoded(), 0, 0)?;
            let ok = match &index {
                Some(x) => file.get(start + x.ends[i], x.ends[i + 1] - x.ends[i]).is_some_and(|b| {
                    let mut b = Bytes(b);
                    one.add(&mut b, r.len()).is_ok() && b.0.is_empty()
                }),
                None => {
                    lost = lost || one.add(&mut rest, r.len()).is_err();
                    !lost
                }
            };
            decoded.push(ok.then_some(one));
        }
        let dictionary = l.entries.and_then(|_| {
            let from = match &index {
                Some(x) => x.ends[x.ends.len() - 1],
                None => (!lost).then(|| whole - rest.0.len() as u64)?,
            };
            piece::dictionary(l, file.get(start + from, before - from)?).ok()
        });
        let finish = |p: Pieces| {
            let (data, validity, n) = p.finish(dictionary.clone()).ok()?;
            let c = Column::piece_from_parts(data, validity, n, 0..n).ok()?;
            (field.nullable || c.validity().is_none()).then_some(c)
        };
        Ok(Packed { field, encoded: l.is_encoded(), rows, pieces: decoded.into_iter().map(|p| p.and_then(finish)).collect() })
    }

    fn lost(&self) -> Vec<Range<u64>> {
        let size = ZONE_ROWS as u64;
        let lost = self.pieces.iter().enumerate().filter(|(_, p)| p.is_none());
        union(lost.map(|(i, _)| i as u64 * size..self.rows.min((i as u64 + 1) * size)).collect())
    }

    fn gather(&self, kept: impl Iterator<Item = u64>) -> Result<Column> {
        let value = |r: u64| self.pieces[r as usize / ZONE_ROWS].as_ref().expect("intact").get(r as usize % ZONE_ROWS);
        let c = Column::from_values(self.field.ty, kept.map(value)).map_err(damaged)?;
        Ok(if self.encoded { c.dictionary_encode(usize::MAX).unwrap_or(c) } else { c })
    }
}

enum Found<'a> {
    Plain(Place<'a>),
    Packed(Packed<'a>),
}

/// All rows that are in any of the ranges.
fn union(mut ranges: Vec<Range<u64>>) -> Vec<Range<u64>> {
    ranges.sort_unstable_by_key(|r| r.start);
    let mut out: Vec<Range<u64>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(l) if r.start <= l.end => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// The rows in which all of `chosen`, some columns of `schema`, are intact. The
/// caller has checked that the sizes of all columns add up.
pub(crate) fn recover(
    schema: &Schema,
    layouts: &[Layout],
    rows: u64,
    chosen: &[usize],
    file: &Remains,
) -> Result<Recovered> {
    let (mut places, mut start) = (Vec::new(), 0);
    for (field, layout) in schema.fields.iter().zip(layouts) {
        let Some(size) = layout.size(field.ty, rows) else { return corrupt("too many rows") };
        places.push(match layout.packed {
            None => Found::Plain(Place { file, field, layout, rows, start }),
            Some(_) if size < index_size(rows) => return corrupt("a column is smaller than its index"),
            Some(_) => Found::Packed(Packed::read(file, field, layout, rows, start, size)?),
        });
        start += size;
    }
    let columns: Vec<_> = places.iter().zip(&schema.fields).map(|(p, f)| match p {
        Found::Plain(p) => (f.clone(), p.lost()),
        Found::Packed(p) => (f.clone(), p.lost()),
    }).collect();
    let lost = union(chosen.iter().flat_map(|c| columns[*c].1.clone()).collect());
    // The gaps between the lost ranges.
    let starts = std::iter::once(0).chain(lost.iter().map(|l| l.end));
    let ends = lost.iter().map(|l| l.start).chain([rows]);
    let kept = starts.zip(ends).flat_map(|(a, b)| a..b);
    let out = chosen.iter().map(|c| match &places[*c] {
        Found::Plain(p) => p.gather(kept.clone()),
        Found::Packed(p) => p.gather(kept.clone()),
    }).collect::<Result<_>>()?;
    let table = Table::new(select(schema, chosen), out).map_err(damaged)?;
    Ok(Recovered { table, lost, columns })
}

pub(crate) fn select(schema: &Schema, chosen: &[usize]) -> Schema {
    Schema::new(chosen.iter().map(|c| schema.fields[*c].clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::write_column;

    fn write_columns(t: &Table, out: &mut dyn std::io::Write) -> std::io::Result<()> {
        t.columns().iter().try_for_each(|c| write_column(c, out))
    }
    use jssdb_types::Value;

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
        let columns = t.columns().iter().map(|c| c.dictionary_encode(99).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
        Table::new(t.schema().clone(), columns.collect()).unwrap()
    }

    /// Exact, unlike `Value`'s comparison of floats.
    fn row(t: &Table, r: usize) -> String {
        t.columns().iter().map(|c| match c.get(r) {
            Value::Float64(x) => format!("{:x},", x.to_bits()),
            v => format!("{v:?},"),
        }).collect()
    }

    /// Exactly the rows that need a broken block are lost.
    fn break_every_block(rows: usize, encoded: bool) {
        let t = sample(rows, encoded);
        let layouts: Vec<_> = t.columns().iter().map(Layout::of).collect();
        let mut good = Vec::new();
        write_columns(&t, &mut good).unwrap();
        let all: Vec<_> = (0..6).collect();
        let run = |bytes: &[u8], block, intact: &[bool], columns: &[usize]| {
            let file = Remains { bytes: bytes.to_vec(), block, intact: intact.to_vec() };
            recover(t.schema(), &layouts, rows as u64, columns, &file).unwrap()
        };
        let text = |x: &Recovered| (0..x.table.rows()).map(|r| row(&x.table, r)).collect::<Vec<_>>();
        // Where every value lies, worked out from the table instead of the file.
        let mut needs: Vec<Vec<Vec<Range<usize>>>> = Vec::new();
        let mut at = 0;
        for c in t.columns() {
            let words = 8 * rows.div_ceil(64);
            let valid = c.validity().map(|_| at);
            let start = at + valid.map_or(0, |_| words);
            let entry = |start: usize, offsets: &[usize], i: usize| {
                let text = start + 8 * offsets.len();
                [start + 8 * i..start + 8 * i + 16, text + offsets[i]..text + offsets[i + 1]]
            };
            needs.push((0..rows).map(|r| {
                let bits = |at: usize| at + r / 64 * 8..at + r / 64 * 8 + 8;
                let mut n: Vec<_> = valid.map(bits).into_iter().collect();
                match c.data() {
                    _ if c.get(r).is_null() => {}
                    ColumnData::Bool(_) => n.push(bits(start)),
                    ColumnData::Int64(_) | ColumnData::Float64(_) | ColumnData::NarrowInt64(_) | ColumnData::NarrowFloat64(_) => n.push(start + 8 * r..start + 8 * r + 8),
                    ColumnData::Utf8 { offsets, .. } => n.extend(entry(start, offsets, r)),
                    ColumnData::Dictionary { codes, dictionary: d } => {
                        n.push(start + 4 * r..start + 4 * r + 4);
                        n.extend(entry(start + 4 * rows, d.offsets(), codes[r] as usize));
                    }
                }
                n.retain(|n| !n.is_empty());
                n
            }).collect());
            at += Layout::of(c).size(c.data_type(), rows as u64).unwrap() as usize;
        }
        assert_eq!(at, good.len());
        // The result must be this, whatever the broken blocks hold.
        let verify = |bytes: &[u8], block: usize, intact: &[bool], chosen: &[usize]| {
            let got = run(bytes, block, intact, chosen);
            let ok = |c: usize, r: usize| {
                needs[c][r].iter().all(|n| n.end <= bytes.len() && (n.start / block..=(n.end - 1) / block).all(|b| intact[b]))
            };
            let listed = |ranges: &[Range<u64>]| {
                assert!(ranges.iter().all(|r| r.start < r.end) && ranges.windows(2).all(|w| w[0].end < w[1].start));
                ranges.iter().cloned().flatten().map(|r| r as usize).collect::<Vec<_>>()
            };
            for (c, (field, lost)) in got.columns.iter().enumerate() {
                assert_eq!(*field, t.schema().fields[c]);
                assert_eq!(listed(lost), (0..rows).filter(|r| !ok(c, *r)).collect::<Vec<_>>());
            }
            let (kept, lost): (Vec<usize>, Vec<usize>) =
                (0..rows).partition(|r| chosen.iter().all(|c| ok(*c, *r)));
            assert_eq!(listed(&got.lost), lost);
            assert_eq!(got.lost_rows(), lost.len() as u64);
            let columns = chosen.iter().map(|c| t.columns()[*c].clone()).collect();
            let part = Table::new(select(t.schema(), chosen), columns).unwrap();
            assert_eq!(text(&got), kept.iter().map(|r| row(&part, *r)).collect::<Vec<_>>());
            for (a, b) in got.table.columns().iter().zip(part.columns()) {
                // Files hold numbers in plain form, so that is what comes back.
                let b = b.widen().unwrap_or_else(|| b.clone());
                assert_eq!(std::mem::discriminant(a.data()), std::mem::discriminant(b.data()));
            }
        };
        for block in [1, 7, 64, 4096] {
            let n = good.len().div_ceil(block);
            verify(&good, block, &vec![true; n], &all);
            verify(&[], block, &vec![false; n], &all);
            verify(&good[..good.len() / 2], block, &vec![true; n], &all);
            for bad in 0..n {
                let mut intact = vec![true; n];
                intact[bad] = false;
                // Its content must not matter.
                for junk in [0u8, 0xff, 0x35] {
                    let mut bytes = good.clone();
                    bytes.iter_mut().skip(bad * block).take(block).for_each(|b| *b = junk);
                    verify(&bytes, block, &intact, &all);
                }
                verify(&good, block, &intact, &[bad % 6]);
                verify(&good, block, &intact, &[0, 2, 5]);
                // Several broken blocks.
                intact.iter_mut().skip(bad % 3).step_by(3 + bad % 11).for_each(|b| *b = false);
                verify(&good, block, &intact, &all);
            }
        }
    }

    #[test]
    fn broken_blocks() {
        break_every_block(0, false);
        break_every_block(1, true);
        break_every_block(150, false);
    }

    #[test]
    fn broken_blocks_with_dictionaries() {
        break_every_block(150, true);
    }

    /// Damage that no checksum shows.
    #[test]
    fn values_that_break_the_format_are_lost() {
        let texts = ["ab", "é", "c"].map(|s| vec![Value::Utf8(s.into())]);
        let t = Table::from_rows(vec![Field::new("s", DataType::Utf8, false)], &texts).unwrap();
        let encoded = Table::new(t.schema().clone(), vec![t.columns()[0].dictionary_encode(9).unwrap()]).unwrap();
        let ints = vec![vec![Value::Int64(5)], vec![Value::Null], vec![Value::Int64(6)]];
        let ints = Table::from_rows(vec![Field::new("i", DataType::Int64, true)], &ints).unwrap();
        let put = |t: &Table, at: usize, new: &[u8]| {
            let mut bytes = Vec::new();
            write_columns(t, &mut bytes).unwrap();
            bytes[at..at + new.len()].copy_from_slice(new);
            let file = Remains { bytes, block: 1 << 20, intact: vec![true] };
            recover(t.schema(), &[Layout::of(&t.columns()[0])], 3, &[0], &file).map(|got| {
                let c = &got.table.columns()[0];
                (0..c.len()).map(|r| c.get(r).to_string()).collect::<Vec<_>>().join(" ")
            })
        };
        // Offsets are 0, 2, 4, 5 and the text is "abéc".
        for (offset, value, kept) in [
            (0, 1, "é c"), (1, 3, "c"), (1, u64::MAX, "c"), (2, 1, "ab béc"), (2, 3, "ab"), (3, 6, "ab é"), (3, 4, "ab é"),
        ] {
            let got = put(&t, 8 * offset, &value.to_le_bytes());
            assert_eq!(got.unwrap(), kept, "offset {offset} = {value}");
        }
        // Codes are 0, 2, 1 and the entries "ab", "c", "é".
        assert_eq!(put(&encoded, 4, &3u32.to_le_bytes()).unwrap(), "ab c");
        assert!(put(&encoded, 12 + 32, b"zz").is_err(), "not sorted");
        // A validity word, then 5, 0, 6.
        assert_eq!(put(&ints, 0, &[0b101]).unwrap(), "5 NULL 6");
        assert_eq!(put(&ints, 0, &[0b1101]).unwrap(), "", "padding");
        assert_eq!(put(&ints, 16, &[1]).unwrap(), "5 6", "a NULL with a value");
    }
}
