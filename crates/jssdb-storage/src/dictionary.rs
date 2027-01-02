//! Dictionary encoding: an alternative physical representation of utf8 columns.
//! The logical schema, and with it every plan and result, stays the same.

use crate::stored::Values;
use crate::{Buffer, Text, Column, ColumnData, Database, Table, ZONE_ROWS, get_bit, parallel};
use jssdb_types::DataType;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Distinct strings in ascending byte order, so codes compare like the strings.
/// Never empty: a column without values gets the entry "".
#[derive(Clone, Debug)]
pub struct Dictionary {
    pub(crate) offsets: Buffer<usize>,
    pub(crate) bytes: Text,
}

impl Dictionary {
    /// From entries in ascending order without duplicates.
    pub(crate) fn from_sorted<'a>(entries: impl IntoIterator<Item = &'a str>) -> Dictionary {
        let (mut offsets, mut bytes) = (vec![0], String::new());
        for s in entries {
            bytes.push_str(s);
            offsets.push(bytes.len());
        }
        if offsets.len() == 1 {
            offsets.push(0);
        }
        Dictionary { offsets: offsets.into(), bytes: bytes.into() }
    }
    /// Entry `c` is `bytes()[offsets()[c]..offsets()[c + 1]]`.
    pub fn offsets(&self) -> &[usize] {
        &self.offsets
    }
    pub fn bytes(&self) -> &str {
        &self.bytes
    }
    #[inline]
    pub fn get(&self, code: u32) -> &str {
        let c = code as usize;
        &self.bytes[self.offsets[c]..self.offsets[c + 1]]
    }
    pub fn len(&self) -> usize {
        self.offsets.len() - 1
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Codes below the result belong to strings less than `s`; the flag says
    /// whether the result itself is the code of `s`.
    pub fn lower_bound(&self, s: &str) -> (u32, bool) {
        let (mut lo, mut hi) = (0u32, self.len() as u32);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.get(mid) < s { lo = mid + 1 } else { hi = mid }
        }
        (lo, (lo as usize) < self.len() && self.get(lo) == s)
    }
    /// Whether both have the same entries.
    pub(crate) fn is_like(&self, other: &Dictionary) -> bool {
        self.offsets[..] == other.offsets[..] && self.bytes[..] == other.bytes[..]
    }
    pub(crate) fn heap_bytes(&self) -> usize {
        self.offsets.len() * 8 + self.bytes.len()
    }
}

/// Rows that one thread encodes before others help.
const FIRST: usize = 2 * ZONE_ROWS;

/// What one encoding decision cost and saved.
#[derive(Clone, Debug)]
pub struct EncodingReport {
    pub table: String,
    pub column: String,
    pub distinct: usize,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub build_time: Duration,
}

impl Column {
    /// Encode a plain utf8 column. `None` if it is not one, or if it has more
    /// than `max_distinct` values; the scan stops as soon as that is known.
    pub fn dictionary_encode(&self, max_distinct: usize) -> Option<Column> {
        self.encode_on(max_distinct, parallel::available())
    }

    /// `dictionary_encode` on up to `threads` threads, which do not affect the result.
    fn encode_on(&self, max_distinct: usize, threads: usize) -> Option<Column> {
        let ColumnData::Utf8 { offsets, bytes } = &self.data else { return None };
        let most = max_distinct.min(u32::MAX as usize);
        let text = |r: usize| {
            let live = self.validity.as_ref().is_none_or(|v| get_bit(v, r));
            live.then(|| &bytes[offsets[r]..offsets[r + 1]])
        };
        // The first rows show whether it is worth it. Most texts of the others are among theirs.
        let first = if threads > 1 && self.len >= 2 * FIRST { FIRST } else { self.len };
        let mut ids: HashMap<&str, u32> = HashMap::new();
        let mut codes = Vec::with_capacity(first);
        for r in 0..first {
            let Some(s) = text(r) else {
                codes.push(0);
                continue;
            };
            let fresh = ids.len() as u32;
            codes.push(*ids.entry(s).or_insert(fresh));
            if ids.len() > most {
                return None;
            }
        }
        // Each piece numbers the texts that it is the first to see behind the known ones.
        let (known, too_many) = (ids.len(), AtomicBool::new(false));
        let size = (self.len - first).div_ceil(threads.max(1)).max(ZONE_ROWS);
        let pieces = (first..self.len).step_by(size).map(|r| r..self.len.min(r + size));
        let found = parallel::map(pieces, threads, |rows| {
            let (mut own, mut new): (HashMap<&str, u32>, Vec<&str>) = Default::default();
            let mut codes = Vec::with_capacity(rows.len());
            for r in rows {
                let code = text(r).map_or(0, |s| {
                    ids.get(s).copied().unwrap_or_else(|| {
                        *own.entry(s).or_insert_with(|| {
                            new.push(s);
                            (known + new.len() - 1) as u32
                        })
                    })
                });
                codes.push(code);
                if known + new.len() > most || r % 1024 == 0 && too_many.load(Ordering::Relaxed) {
                    too_many.store(true, Ordering::Relaxed);
                    return None;
                }
            }
            Some((codes, new))
        });
        let found: Vec<_> = found.into_iter().collect::<Option<_>>()?;
        // One number for each text of all pieces.
        let mut pieces = vec![(codes, vec![])];
        for (codes, new) in found {
            let one = |s| {
                let fresh = ids.len() as u32;
                *ids.entry(s).or_insert(fresh)
            };
            pieces.push((codes, new.into_iter().map(one).collect()));
            if ids.len() > most {
                return None;
            }
        }
        // Renumber from first appearance to sorted order.
        let mut sorted: Vec<(&str, u32)> = ids.into_iter().collect();
        sorted.sort_unstable();
        let mut rank = vec![0u32; sorted.len()];
        sorted.iter().enumerate().for_each(|(new, (_, old))| rank[*old as usize] = new as u32);
        let dictionary = Dictionary::from_sorted(sorted.iter().map(|(s, _)| *s));
        let mut codes = vec![0u32; self.len];
        let mut rest = &mut codes[..];
        let mut work = vec![];
        for (r, (from, new)) in std::iter::once(0).chain((first..self.len).step_by(size)).zip(&pieces) {
            let (to, more) = std::mem::take(&mut rest).split_at_mut(from.len());
            rest = more;
            work.push((r, from, new, to));
        }
        parallel::map(work.into_iter(), threads.min(pieces.len()), |(start, from, new, to)| {
            for (i, (to, c)) in to.iter_mut().zip(from).enumerate() {
                if text(start + i).is_some() {
                    let c = *c as usize;
                    *to = rank[if c < known { c } else { new[c - known] as usize }];
                }
            }
        });
        let data = ColumnData::Dictionary { codes: codes.into(), dictionary };
        Some(self.with(data))
    }

    /// The plain form of a dictionary-encoded column; `None` for any other.
    pub fn dictionary_decode(&self) -> Option<Column> {
        self.plain_text().map(|data| self.with(data))
    }
}

impl Values {
    pub(crate) fn plain_text(&self) -> Option<ColumnData> {
        let ColumnData::Dictionary { .. } = &self.data else { return None };
        let (mut offsets, mut bytes) = (vec![0], String::new());
        for r in 0..self.len {
            bytes.push_str(self.text(r).unwrap_or(""));
            offsets.push(bytes.len());
        }
        Some(ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() })
    }

    /// A column with the same values in another representation.
    pub(crate) fn with(&self, data: ColumnData) -> Column {
        let (validity, stats, zones) = (self.validity.clone(), self.stats.clone(), self.zones.clone());
        Column::own(Values { data, validity, len: self.len, stats, zones, coded: Default::default() })
    }
}

/// Most distinct values worth encoding in a column of `rows` rows.
pub(crate) fn max_distinct(rows: usize) -> usize {
    (rows / 16).min(1 << 16)
}

impl Table {
    /// Dictionary-encode utf8 columns that have at least 16 rows per distinct
    /// value, at most 65,536 distinct values, and get smaller by it. Columns that are as in their file and not
    /// loaded are left out, as they were encoded when they were written.
    pub fn encode_text(&mut self, name: &str) -> Vec<EncodingReport> {
        self.encode_within(name, &mut { usize::MAX })
    }

    /// `encode_text`, but changed columns are loaded for it only while they take no more than `left` bytes in all.
    fn encode_within(&mut self, name: &str, left: &mut usize) -> Vec<EncodingReport> {
        let mut is_text = |c: &Column| c.ty == DataType::Utf8 && c.is_due(left) && matches!(c.data, ColumnData::Utf8 { .. });
        let text: Vec<bool> = self.columns.iter().map(&mut is_text).collect();
        // Long columns are encoded one after the other, each on all threads, and others side by side.
        let threads = if self.rows < ZONE_ROWS || self.rows >= 2 * FIRST { 1 } else { parallel::available().min(text.iter().filter(|t| **t).count()) };
        let encoded = parallel::map(self.columns.iter().zip(text), threads, |(c, is_text)| {
            if !is_text {
                return None;
            }
            let start = Instant::now();
            Some((c.dictionary_encode(max_distinct(self.rows))?, start.elapsed()))
        });
        let mut reports = Vec::new();
        for ((field, column), new) in self.schema.fields.iter().zip(&mut self.columns).zip(encoded) {
            let Some((new, build_time)) = new else { continue };
            let (bytes_before, bytes_after) = (column.heap_bytes(), new.heap_bytes());
            let ColumnData::Dictionary { dictionary, .. } = &new.data else { continue };
            if bytes_after >= bytes_before {
                continue;
            }
            reports.push(EncodingReport {
                table: name.into(),
                column: field.name.clone(),
                distinct: dictionary.len(),
                bytes_before,
                bytes_after,
                build_time,
            });
            *column = new;
        }
        reports
    }
}

impl Database {
    /// Apply `Table::encode_text` to every table. Changed columns that are not loaded are left out where they would
    /// take more than a quarter of the room.
    pub fn encode_text(&mut self) -> Vec<EncodingReport> {
        let mut left = self.room() / 4;
        self.tables.iter_mut().flat_map(|(n, t)| Arc::make_mut(t).encode_within(n, &mut left)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Value;

    fn column(values: &[Option<&str>]) -> Column {
        let v = values.iter().map(|v| v.map_or(Value::Null, |s| Value::Utf8(s.into())));
        Column::from_values(DataType::Utf8, v).unwrap()
    }

    #[test]
    fn round_trips_in_sorted_order() {
        let cases: [&[Option<&str>]; 4] = [
            &[Some("b"), None, Some(""), Some("é"), Some("b"), Some("Z"), None],
            &[None, None],
            &[],
            &[Some("only")],
        ];
        for values in cases {
            let plain = column(values);
            let coded = plain.dictionary_encode(100).unwrap();
            assert_eq!(coded.data_type(), DataType::Utf8);
            assert_eq!((coded.len(), coded.stats()), (plain.len(), plain.stats()));
            (0..plain.len()).for_each(|r| assert_eq!(plain.get(r), coded.get(r)));
            let content = |c: &Column| format!("{:?} {:?} {} {:?} {:?}", c.data, c.validity, c.len, c.stats, c.zones);
            assert_eq!(content(&coded.dictionary_decode().unwrap()), content(&plain));
            let ColumnData::Dictionary { dictionary: d, .. } = coded.data() else { panic!() };
            assert!(!d.is_empty());
            assert!((1..d.len() as u32).all(|c| d.get(c - 1) < d.get(c)));
        }
    }

    /// Long columns are encoded on several threads, which must not show.
    #[test]
    fn threads_do_not_change_the_codes() {
        type Text<'a> = &'a dyn Fn(usize) -> Option<String>;
        let rows = FIRST + 3 * ZONE_ROWS + 17;
        let make = |text: Text| {
            let (mut offsets, mut bytes, mut validity, mut nulls) = (vec![0], String::new(), vec![0u64; rows.div_ceil(64)], false);
            for r in 0..rows {
                let text = text(r);
                nulls |= text.is_none();
                if let Some(s) = text {
                    bytes.push_str(&s);
                    validity[r / 64] |= 1 << (r % 64);
                }
                offsets.push(bytes.len());
            }
            Column::from_parts(ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() }, nulls.then_some(validity), rows).unwrap()
        };
        // Texts that come back, also such that only later rows have, one behind the other, none at all.
        let cases: [(Text, usize); 4] = [
            (&|r| (r % 7 > 0).then(|| format!("{}", r * 7919 % 300)), 300),
            (&|r| Some(format!("{}", if r < FIRST { r % 10 } else { r % 1000 })), 1000),
            (&|r| (r % 3 > 0).then(|| format!("{}", r / 500)), rows / 500 + 1),
            (&|_| None, 1),
        ];
        for (text, distinct) in cases {
            let c = make(text);
            let one = c.encode_on(usize::MAX, 1).unwrap();
            let ColumnData::Dictionary { codes, dictionary } = one.data() else { panic!() };
            assert_eq!(dictionary.len(), distinct);
            assert!((0..rows).all(|r| one.get(r) == c.get(r)));
            for threads in [2, 3, 16] {
                let many = c.encode_on(distinct, threads).unwrap();
                let ColumnData::Dictionary { codes: found, dictionary: d } = many.data() else { panic!() };
                assert!(d.is_like(dictionary) && found[..] == codes[..], "{threads} threads");
                assert_eq!(many.stats(), c.stats());
                assert!(distinct == 1 || c.encode_on(distinct - 1, threads).is_none());
            }
        }
    }

    #[test]
    fn lower_bound_and_limits() {
        let c = column(&[Some("b"), Some("d")]);
        let coded = c.dictionary_encode(2).unwrap();
        let ColumnData::Dictionary { dictionary: d, .. } = coded.data() else { panic!() };
        let want = [("a", (0, false)), ("b", (0, true)), ("c", (1, false)), ("d", (1, true)), ("e", (2, false))];
        want.iter().for_each(|(s, w)| assert_eq!(d.lower_bound(s), *w));
        assert!(c.dictionary_encode(1).is_none());
        assert!(coded.dictionary_encode(10).is_none(), "already encoded");
    }
}
