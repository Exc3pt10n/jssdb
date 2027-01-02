//! Adding rows to the end of a table.

use crate::dictionary::max_distinct;
use crate::stored::Values;
use crate::{Bits, ColumnData, Dictionary, Table, ZONE_ROWS, Zones, bounds, float_bounds, get_bit, int_bounds, parallel, zones};
use jssdb_types::{Error, Result, Value, cmp_f64};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::ops::Range;

pub(crate) fn push_bits(out: &mut Bits, len: usize, more: &[u64], n: usize) {
    out.resize((len + n).div_ceil(64), 0);
    for (i, w) in more.iter().enumerate() {
        out[len / 64 + i] |= w << (len % 64);
        if len % 64 > 0 && w >> (64 - len % 64) != 0 {
            out[len / 64 + i + 1] |= w >> (64 - len % 64);
        }
    }
}

pub(crate) fn all_ones(len: usize) -> Bits {
    (0..len.div_ceil(64)).map(|w| if (w + 1) * 64 <= len { !0 } else { !(!0 << (len % 64)) }).collect()
}

/// Bring the zones up to date after values were added behind the first `old`.
fn extend_zones<'a, T: Copy + 'a>(
    out: &mut Vec<Option<(T, T)>>,
    values: impl Fn(Range<usize>) -> Cow<'a, [T]>,
    len: usize,
    validity: Option<&[u64]>,
    old: usize,
    cmp: impl Fn(T, T) -> Ordering,
    whole: impl Fn(&[T]) -> Option<(T, T)>,
) {
    let full = old.next_multiple_of(ZONE_ROWS);
    if let Some(last) = out.last_mut().filter(|_| old < full)
        && let new = values(old..full.min(len))
        && let Some((lo, hi)) = bounds(old..full.min(len), validity, |r| new[r - old], &cmp)
    {
        // As in `bounds`, the first one of equal values stays.
        *last = Some(last.map_or((lo, hi), |(a, b)| {
            (if cmp(lo, a).is_lt() { lo } else { a }, if cmp(hi, b).is_gt() { hi } else { b })
        }));
    }
    out.extend(zones(values, len, validity, full / ZONE_ROWS, cmp, whole));
}

/// Texts looked up lately in a dictionary. Columns with a dictionary have few values, which come back soon.
struct Lately<'a> {
    dictionary: &'a Dictionary,
    /// What was found for the last text with each `place`.
    found: Vec<(&'a str, (u32, bool))>,
    shift: u32,
}

impl<'a> Lately<'a> {
    /// For about `rows` texts.
    fn new(dictionary: &'a Dictionary, rows: usize) -> Self {
        let places = (4 * dictionary.len()).min(rows / 4).clamp(64, 1 << 17).next_power_of_two();
        Lately { dictionary, found: vec![("", dictionary.lower_bound("")); places], shift: 64 - places.trailing_zeros() }
    }

    fn place(&self, s: &str) -> usize {
        let b = s.as_bytes();
        let word = |w: &[u8; 8]| u64::from_le_bytes(*w);
        let ends = match (b.first_chunk(), b.last_chunk()) {
            (Some(first), Some(last)) => word(first) ^ word(last).rotate_left(29),
            _ => b.iter().fold(0, |all, x| all << 8 | u64::from(*x)),
        };
        ((ends ^ b.len() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> self.shift) as usize
    }

    /// Like `Dictionary::lower_bound`.
    #[inline]
    fn lower_bound(&mut self, s: &'a str) -> (u32, bool) {
        let at = self.place(s);
        if self.found[at].0 != s {
            self.found[at] = (s, self.dictionary.lower_bound(s));
        }
        self.found[at].1
    }
}

impl Values {
    /// The text of a utf8 column; `None` for NULL.
    pub fn text(&self, row: usize) -> Option<&str> {
        if self.validity.as_ref().is_some_and(|v| !get_bit(v, row)) {
            return None;
        }
        Some(match &self.data {
            ColumnData::Utf8 { offsets, bytes } => &bytes[offsets[row]..offsets[row + 1]],
            ColumnData::Dictionary { codes, dictionary } => dictionary.get(codes[row]),
            _ => unreachable!("not a text column"),
        })
    }

    fn is_live(&self, row: usize) -> bool {
        self.validity.as_ref().is_none_or(|v| get_bit(v, row))
    }

    /// The codes and the dictionary, if looking at all entries is less work than looking at all rows.
    fn few_entries(&self) -> Option<(&[u32], &Dictionary)> {
        match &self.data {
            ColumnData::Dictionary { codes, dictionary } if dictionary.len() <= self.len => Some((codes, dictionary)),
            _ => None,
        }
    }

    /// The codes of these texts in a dictionary that has all of them, and 0 for NULL.
    fn codes_in(&self, dictionary: &Dictionary) -> Vec<u32> {
        if let Some((codes, own)) = self.few_entries() {
            // Entries that no row has may be missing. Nobody asks for their rank.
            let rank: Vec<u32> = match own.is_like(dictionary) {
                true => (0..own.len() as u32).collect(),
                false => (0..own.len() as u32).map(|c| dictionary.lower_bound(own.get(c)).0).collect(),
            };
            return codes.iter().enumerate().map(|(r, c)| if self.is_live(r) { rank[*c as usize] } else { 0 }).collect();
        }
        let mut lately = Lately::new(dictionary, self.len);
        (0..self.len).map(|r| self.text(r).map_or(0, |s| lately.lower_bound(s).0)).collect()
    }

    /// This text column with a dictionary that also covers `more`. If that has
    /// too many entries for `Table::encode_text` and saves no memory, in plain form.
    fn widen_dictionary(&self, more: &Values) -> Option<ColumnData> {
        let ColumnData::Dictionary { codes, dictionary } = &self.data else { return None };
        // Without any value the only entry is a placeholder.
        let known = if self.stats.min.is_some() { dictionary.len() as u32 } else { 0 };
        let is_new = |s: &&str| known == 0 || !dictionary.lower_bound(s).1;
        let new: BTreeSet<&str> = match more.few_entries() {
            Some((_, d)) if known > 0 && d.is_like(dictionary) => return None,
            Some((codes, d)) => {
                let mut used = vec![false; d.len()];
                codes.iter().enumerate().filter(|(r, _)| more.is_live(*r)).for_each(|(_, c)| used[*c as usize] = true);
                used.iter().zip(0..).filter(|(used, _)| **used).map(|(_, c)| d.get(c)).filter(is_new).collect()
            }
            None => {
                let mut lately = Lately::new(dictionary, more.len);
                let mut new = BTreeSet::new();
                let mut last = None;
                for s in (0..more.len).filter_map(|r| more.text(r)) {
                    if last.replace(s) != Some(s) && (known == 0 || !lately.lower_bound(s).1) {
                        new.insert(s);
                    }
                }
                new
            }
        };
        if new.is_empty() {
            return None;
        }
        let distinct = known as usize + new.len();
        if distinct > max_distinct(self.len + more.len) {
            let text = |c: &Values| (0..c.len).filter_map(|r| c.text(r)).map(|s| s.len() as u128).sum::<u128>();
            let rows = (self.len + more.len) as u128;
            let new_text: usize = new.iter().map(|s| s.len()).sum();
            let encoded = rows * 4 + (distinct as u128 + 1) * 8 + (dictionary.bytes().len() + new_text) as u128;
            if (rows + 1) * 8 + text(self) + text(more) <= encoded || distinct >= u32::MAX as usize {
                return self.plain_text();
            }
        }
        let mut entries: Vec<&str> = (0..known).map(|c| dictionary.get(c)).chain(new).collect();
        entries.sort_unstable();
        let merged = Dictionary::from_sorted(entries);
        let rank: Vec<u32> = (0..known).map(|c| merged.lower_bound(dictionary.get(c)).0).collect();
        let codes = codes.iter().enumerate().map(|(r, c)| if self.is_live(r) { rank[*c as usize] } else { 0 });
        Some(ColumnData::Dictionary { codes: codes.collect(), dictionary: merged })
    }

    /// Whether `more` rows can probably be appended without copying all others.
    pub(crate) fn has_room(&self, more: usize) -> bool {
        match &self.data {
            ColumnData::Bool(_) => true,
            ColumnData::Int64(d) => d.has_room(more),
            ColumnData::Float64(d) => d.has_room(more),
            ColumnData::NarrowInt64(n) => n.codes.has_room(more),
            ColumnData::NarrowFloat64(d) => d.numbers.codes.has_room(more),
            ColumnData::Utf8 { offsets, .. } => offsets.has_room(more),
            ColumnData::Dictionary { codes, .. } => codes.has_room(more),
        }
    }

    /// Append a column of the same type.
    pub(crate) fn append(&mut self, more: &Values) {
        if let Some(data) = self.widen_dictionary(more).or_else(|| self.refit_numbers(more)) {
            self.data = data;
        }
        if self.validity.is_some() || more.validity.is_some() {
            let v = self.validity.get_or_insert_with(|| all_ones(self.len));
            match &more.validity {
                Some(m) => push_bits(v, self.len, m, more.len),
                None => push_bits(v, self.len, &all_ones(more.len), more.len),
            }
        }
        let done = self.extend_narrow(more);
        match (&mut self.data, &more.data) {
            _ if done => {}
            (ColumnData::Bool(a), ColumnData::Bool(b)) => push_bits(a, self.len, b, more.len),
            (ColumnData::Int64(a), b) => a.extend_from_slice(&b.integers(0..more.len).expect("types were checked")),
            (ColumnData::Float64(a), b) => a.extend_from_slice(&b.floats(0..more.len).expect("types were checked")),
            (ColumnData::Utf8 { offsets, bytes }, _) => {
                let (mut ends, mut text) = (Vec::with_capacity(more.len), String::new());
                for r in 0..more.len {
                    text.push_str(more.text(r).unwrap_or(""));
                    ends.push(bytes.len() + text.len());
                }
                bytes.push_str(&text);
                offsets.extend_from_slice(&ends);
            }
            (ColumnData::Dictionary { codes, dictionary }, _) => {
                codes.extend_from_slice(&more.codes_in(dictionary));
            }
            _ => unreachable!("types were checked"),
        }
        let live = self.validity.as_deref();
        let (data, len) = (&self.data, self.len + more.len);
        match &mut self.zones {
            Zones::Int64(z) => {
                let values = |r| data.integers(r).expect("integers");
                extend_zones(z, values, len, live, self.len, |a, b| a.cmp(&b), int_bounds);
            }
            Zones::Float64(z) => {
                let values = |r| data.floats(r).expect("floats");
                extend_zones(z, values, len, live, self.len, cmp_f64, float_bounds);
            }
            Zones::None => {}
        }
        self.len += more.len;
        self.stats.null_count += more.stats.null_count;
        let replace = |old: &mut Option<Value>, new: &Option<Value>, wanted: Ordering| {
            if let Some(n) = new
                && old.as_ref().is_none_or(|o| n.semantic_cmp(o) == wanted)
            {
                *old = Some(n.clone());
            }
        };
        replace(&mut self.stats.min, &more.stats.min, Ordering::Less);
        replace(&mut self.stats.max, &more.stats.max, Ordering::Greater);
    }
}

impl Table {
    /// Whether `append` would accept `more`: the same column names and types in
    /// the same order, and no NULL where this table does not allow it.
    pub fn check_append(&self, more: &Table) -> Result<()> {
        let (a, b) = (&self.schema.fields, &more.schema.fields);
        if a.len() != b.len() || a.iter().zip(b).any(|(a, b)| a.name != b.name || (a.ty, a.meaning) != (b.ty, b.meaning)) {
            return Err(Error::Storage("appended rows have a different schema".into()));
        }
        match a.iter().zip(&more.columns).find(|(f, c)| !f.nullable && c.has_nulls().unwrap_or(false)) {
            Some((f, _)) => Err(Error::Storage(format!("NULL in non-nullable column '{}'", f.name))),
            None => Ok(()),
        }
    }

    /// Add the rows of `more` at the end, or change nothing and fail. Clone the
    /// table first to keep the old version.
    ///
    /// A dictionary-encoded column becomes plain when new strings give it more
    /// distinct values than `encode_text` allows and plain takes no more memory.
    /// Strings new to the dictionary cost a pass over the whole column; everything else costs
    /// amortised time proportional to `more`. That holds for a clone, too, which shares the values with the
    /// table it comes from: only bitmaps are copied, that is one bit per row of a bool column or one with NULLs. If the
    /// table and its clone are both appended to, the second one has to copy all values once.
    ///
    /// A table without rows takes over the columns of `more` if they are long, and gives them the forms that a new table has.
    ///
    /// If columns of `more` are not in memory, they stay where they are, and the table refers to them.
    pub fn append(&mut self, more: &Table) -> Result<()> {
        self.check_append(more)?;
        if more.is_elsewhere() {
            let new = self.followed_by(more)?;
            *self = Table { rules: self.rules.take(), ..new };
            return Ok(());
        }
        if self.rows == 0 && more.rows >= ZONE_ROWS {
            self.columns = more.columns.clone();
            self.rows = more.rows;
            self.encode_text("");
            self.narrow_numbers("");
            return Ok(());
        }
        let threads = if self.columns.iter().all(|c| !c.is_loaded() || c.has_room(more.rows)) { 1 } else { self.copy_threads() };
        parallel::map(self.columns.iter_mut().zip(&more.columns), threads, |(a, b)| a.append(b));
        self.rows += more.rows;
        Ok(())
    }

    pub fn append_rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        self.append(&Table::from_rows(self.schema.fields.clone(), rows)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Column, Database};
    use jssdb_types::{DataType, Field};

    #[test]
    fn texts_looked_up_lately_are_found_again() {
        let text = |i: usize| match i % 7 {
            0 => "x".repeat(i % 40),
            1 => format!("{:08}", i / 7 * 2),
            2 => format!("a longer text with {}", i / 7),
            // Alike in the first and the last 8 bytes.
            3 => format!("same start {} same end", i / 7),
            4 => String::new(),
            _ => format!("{}", i / 7),
        };
        let all: BTreeSet<String> = (0..3000).filter(|i| i % 3 > 0).map(text).collect();
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        let d = Dictionary::from_sorted(all);
        let asked: Vec<String> = (0..40_000).map(|i| text(i * 131 % 3100)).collect();
        for rows in [1, 4_000, 1 << 20] {
            let mut lately = Lately::new(&d, rows);
            asked.iter().for_each(|s| assert_eq!(lately.lower_bound(s), d.lower_bound(s), "{s}"));
        }
    }

    fn next(seed: &mut u64) -> usize {
        *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (*seed >> 40) as usize
    }

    fn row(s: &mut u64, words: usize) -> Vec<Value> {
        let floats = [f64::NAN, -f64::NAN, f64::from_bits(0x7ff8_0000_0000_0abc), -0.0, 0.0, 1.5, f64::INFINITY];
        let row = [
            Value::Bool(next(s) % 2 == 0),
            Value::Int64(next(s) as i64 - (1 << 23)),
            Value::Float64(floats[next(s) % floats.len()]),
            Value::Utf8(["", "é", "b", "日本", "a", "Z"][next(s) % 6].repeat(next(s) % words)),
            Value::Int64(7),
        ];
        let null = |s: &mut u64, i| i < 4 && next(s) % 5 == 0;
        row.into_iter().enumerate().map(|(i, v)| if null(s, i) { Value::Null } else { v }).collect()
    }

    fn fields() -> Vec<Field> {
        use DataType::*;
        let types = [Bool, Int64, Float64, Utf8, Int64];
        types.iter().enumerate().map(|(i, t)| Field::new(format!("c{i}"), *t, i < 4)).collect()
    }

    fn encoded(t: &Table) -> Table {
        let c = t.columns.iter().map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
        Table::new(t.schema.clone(), c.collect()).unwrap()
    }

    /// `t` must equal a table built from `rows` at once in all but representation.
    fn check(t: &Table, rows: &[Vec<Value>]) {
        let want = Table::from_rows(fields(), rows).unwrap();
        assert_eq!(t.rows, want.rows);
        for (a, b) in t.columns.iter().zip(&want.columns) {
            assert_eq!(format!("{:?} {:?}", a.stats, a.zones), format!("{:?} {:?}", b.stats, b.zones));
            assert_eq!((&a.validity, a.len), (&b.validity, b.len));
            Column::from_parts(a.data.clone(), a.validity.clone(), a.len).unwrap();
            for r in 0..a.len {
                match (a.get(r), b.get(r)) {
                    (Value::Float64(x), Value::Float64(y)) => assert_eq!(x.to_bits(), y.to_bits()),
                    (x, y) => assert_eq!(x, y),
                }
            }
        }
    }

    #[test]
    fn appending_equals_building_at_once() {
        let (mut kept, mut fell_back) = (0, 0);
        for seed in 0..200u64 {
            let s = &mut (seed * 7919 + 1);
            let words = 2 + next(s) % 3;
            let mut rows: Vec<_> = (0..[0, 1, 64, 500][next(s) % 4]).map(|_| row(s, words)).collect();
            let mut t = Table::from_rows(fields(), &rows).unwrap();
            if seed % 4 > 0 {
                t = encoded(&t);
            }
            for _ in 0..4 {
                let batch: Vec<_> = (0..next(s) % 140).map(|_| row(s, words)).collect();
                let more = Table::from_rows(fields(), &batch).unwrap();
                let (before, old) = (t.clone(), rows.clone());
                let was = matches!(t.columns[3].data, ColumnData::Dictionary { .. });
                t.append(&if seed % 2 == 0 { encoded(&more) } else { more }).unwrap();
                rows.extend(batch);
                check(&t, &rows);
                check(&before, &old);
                let is = matches!(t.columns[3].data, ColumnData::Dictionary { .. });
                kept += usize::from(was && is);
                fell_back += usize::from(was && !is);
            }
        }
        assert!(kept > 50 && fell_back > 3, "{kept} {fell_back}");
    }

    /// A table without rows takes over long columns, but keeps its own fields and rules.
    #[test]
    fn many_rows_for_an_empty_table() {
        let s = &mut 9;
        let rows: Vec<_> = (0..ZONE_ROWS + 50).map(|_| row(s, 2)).collect();
        let more = Table::from_rows(fields(), &rows).unwrap();
        let mut wanted = fields();
        wanted.iter_mut().for_each(|f| f.nullable = true);
        let empty = Table::from_rows(wanted.clone(), &[]).unwrap();
        for more in [encoded(&more), more] {
            let (mut t, old) = (empty.clone(), more.clone());
            t.append(&more).unwrap();
            assert_eq!(t.schema().fields, wanted);
            check(&t, &rows);
            assert!(matches!(t.columns[3].data, ColumnData::Dictionary { .. }));
            t.append(&Table::from_rows(fields(), &rows[..70]).unwrap()).unwrap();
            check(&t, &[&rows[..], &rows[..70]].concat());
            check(&old, &rows);
        }
        let strict = fields().into_iter().map(|f| Field { nullable: false, ..f }).collect();
        assert!(Table::from_rows(strict, &[]).unwrap().append(&Table::from_rows(fields(), &rows).unwrap()).is_err());
    }

    #[test]
    fn zones_across_boundaries() {
        let s = &mut 5;
        let mut rows: Vec<_> = (0..ZONE_ROWS - 3).map(|_| row(s, 2)).collect();
        let mut t = encoded(&Table::from_rows(fields(), &rows).unwrap());
        for n in [2, 1, 1, ZONE_ROWS + 5] {
            let batch: Vec<_> = (0..n).map(|_| row(s, 2)).collect();
            t.append_rows(&batch).unwrap();
            rows.extend(batch);
        }
        check(&t, &rows);
    }

    #[test]
    fn rejected_appends_change_nothing() {
        let mut t = Table::from_rows(fields(), &[row(&mut 3, 2)]).unwrap();
        let before = format!("{t:?}");
        assert!(t.append_rows(&[vec![Value::Null; 5]]).is_err());
        assert!(t.append_rows(&[vec![Value::Null; 4]]).is_err());
        let mut renamed = fields();
        renamed[1].name = "x".into();
        assert!(t.append(&Table::from_rows(renamed, &[]).unwrap()).is_err());
        assert_eq!(format!("{t:?}"), before);
    }

    /// Any ascending ranges below `rows`, some adjacent.
    fn ranges(s: &mut u64, rows: usize, step: usize) -> Vec<std::ops::Range<usize>> {
        let (mut out, mut at) = (Vec::new(), 0);
        loop {
            let from = at + next(s) % step;
            at = from + 1 + next(s) % step;
            if at > rows {
                return out;
            }
            out.push(from..at);
        }
    }

    #[test]
    fn removing_and_selecting_equal_building_from_the_rest() {
        for seed in 0..300u64 {
            let s = &mut (seed * 104_729 + 1);
            let words = 2 + next(s) % 3;
            let n = [0, 1, 64, 65, 500][next(s) % 5];
            let mut rows: Vec<_> = (0..n).map(|_| row(s, words)).collect();
            let mut t = Table::from_rows(fields(), &rows).unwrap();
            if seed % 3 > 0 {
                t = encoded(&t);
            }
            for _ in 0..3 {
                let step = [1, 3, 90, 1000][next(s) % 4];
                let gone = ranges(s, rows.len(), step);
                let (out, kept): (Vec<_>, Vec<_>) =
                    rows.iter().cloned().enumerate().partition(|(r, _)| gone.iter().any(|g| g.contains(r)));
                let plain = |v: Vec<(usize, Vec<Value>)>| v.into_iter().map(|(_, r)| r).collect::<Vec<_>>();
                check(&t.select(&gone).unwrap(), &plain(out));
                let (old, before) = (t.clone(), rows);
                t.remove(&gone).unwrap();
                rows = plain(kept);
                check(&t, &rows);
                check(&old, &before);
                // No text that is gone stays in a dictionary.
                if let ColumnData::Dictionary { codes, dictionary } = &t.columns[3].data {
                    let live = (0..t.rows).filter(|r| t.columns[3].text(*r).is_some()).map(|r| codes[r]);
                    assert_eq!(dictionary.len(), live.collect::<BTreeSet<_>>().len().max(1));
                }
                let more: Vec<_> = (0..next(s) % 40).map(|_| row(s, words)).collect();
                t.append_rows(&more).unwrap();
                rows.extend(more.iter().cloned());
                check(&t, &rows);
                // Both at once, in place and beside a snapshot, which stays as it is.
                let more = Table::from_rows(fields(), &more).unwrap();
                for shared in [false, true] {
                    let mut db = Database::default();
                    db.insert("t", old.clone());
                    let snapshot = shared.then(|| db.clone());
                    db.replace_rows("t", &gone, &more).unwrap();
                    check(db.table("t").unwrap(), &rows);
                    snapshot.iter().for_each(|d| check(d.table("t").unwrap(), &before));
                }
            }
        }
    }

    /// Changes of changes that nobody has read yet, with snapshots in between, some of which are read at once on several threads.
    #[test]
    fn many_changes_before_anybody_reads() {
        let (mut noted, mut done) = (0, 0);
        for seed in 0..300u64 {
            let s = &mut (seed * 7_368_787 + 1);
            let words = 2 + next(s) % 3;
            let mut rows: Vec<_> = (0..[3, 65, 200, 900][next(s) % 4]).map(|_| row(s, words)).collect();
            let mut t = Table::from_rows(fields(), &rows).unwrap();
            if seed % 3 > 0 {
                t = encoded(&t);
            }
            let mut snapshots = vec![];
            for _ in 0..8 {
                let step = [3, 90, 300][next(s) % 3];
                let gone = ranges(s, rows.len(), step);
                // Mostly few, at random places.
                let gone: Vec<_> = gone.into_iter().filter(|_| next(s) % 8 == 0).collect();
                let batch: Vec<_> = (0..next(s) % 60 * (next(s) % 2)).map(|_| row(s, words)).collect();
                let more = Table::from_rows(fields(), &batch).unwrap();
                let more = if next(s) % 2 == 0 { encoded(&more) } else { more };
                if next(s) % 3 > 0 {
                    snapshots.push((t.clone(), rows.clone()));
                }
                let mut db = Database::default();
                db.insert("t", t);
                db.replace_rows("t", &gone, &more).unwrap();
                t = db.remove("t").unwrap();
                rows = rows.into_iter().enumerate().filter(|(r, _)| !gone.iter().any(|g| g.contains(r))).map(|(_, r)| r).chain(batch).collect();
                let unread = t.columns.iter().filter(|c| !c.is_loaded()).count();
                (noted, done) = (noted + unread, done + 5 - unread);
                // Some rows, without the others.
                let step = [1, 7, 90][next(s) % 3];
                let some = ranges(s, rows.len(), step);
                let want: Vec<_> = some.iter().flat_map(|r| rows[r.clone()].iter().cloned()).collect();
                let got = Table::new(t.schema.clone(), t.read_rows(&[0, 1, 2, 3, 4], &some).unwrap()).unwrap();
                check(&got, &want);
                for (c, piece) in t.columns.iter().zip(0..) {
                    for r in some.iter().take(2) {
                        let got = c.piece(r.clone()).unwrap();
                        assert!(r.clone().enumerate().all(|(i, r)| format!("{:?}", got.get(i)) == format!("{:?}", rows[r][piece])));
                    }
                }
                assert_eq!(t.columns.iter().filter(|c| !c.is_loaded()).count(), unread, "seed {seed}");
                if next(s) % 3 == 0 {
                    t.columns[next(s) % 5].load().unwrap();
                }
                if next(s) % 6 == 0 {
                    check(&t, &rows);
                }
            }
            let (one, two) = (t.clone(), t.clone());
            std::thread::scope(|scope| {
                scope.spawn(|| check(&one, &rows));
                scope.spawn(|| check(&two, &rows));
                for (t, rows) in &snapshots {
                    scope.spawn(move || check(t, rows));
                }
            });
            assert!(t.columns.iter().all(Column::is_loaded), "clones share what was put together");
        }
        assert!(noted > 2000 && done > 500, "{noted} {done}");
    }

    #[test]
    fn slices_equal_building_from_their_rows() {
        let s = &mut 11;
        let rows: Vec<_> = (0..2 * ZONE_ROWS + 10).map(|_| row(s, 2)).collect();
        let plain = Table::from_rows(fields(), &rows).unwrap();
        let ranges = [0..0, 0..rows.len(), 3..70, 0..ZONE_ROWS, 5..ZONE_ROWS + 5, ZONE_ROWS..rows.len(), ZONE_ROWS..2 * ZONE_ROWS + 1];
        for t in [&encoded(&plain), &plain] {
            for r in &ranges {
                let columns = t.columns.iter().map(|c| c.slice(r.clone()).unwrap()).collect();
                let mut piece = Table::new(t.schema.clone(), columns).unwrap();
                check(&piece, &rows[r.clone()]);
                piece.append_rows(&rows[..2]).unwrap();
                check(&piece, &[&rows[r.clone()], &rows[..2]].concat());
            }
            assert!(t.columns[1].slice(1..rows.len() + 1).is_err());
            check(t, &rows);
        }
    }

    #[test]
    fn fast_bounds_equal_comparing_one_by_one() {
        let s = &mut 21;
        let some = [0.0, -0.0, 1.5, -2.5, f64::INFINITY, f64::NEG_INFINITY, f64::NAN, -f64::NAN];
        for _ in 0..5000 {
            let (n, kinds) = (next(s) % 40, 1 + next(s) % some.len());
            let skip = next(s) % some.len();
            let v: Vec<f64> = (0..n).map(|_| some[(skip + next(s) % kinds) % some.len()]).collect();
            let bits = |b: Option<(f64, f64)>| b.map(|(a, b)| (a.to_bits(), b.to_bits()));
            assert_eq!(bits(float_bounds(&v)), bits(bounds(0..n, None, |r| v[r], cmp_f64)), "{v:?}");
        }
    }

    #[test]
    fn removing_from_a_table_of_several_zones() {
        let s = &mut 9;
        let mut rows: Vec<_> = (0..2 * ZONE_ROWS + 10).map(|_| row(s, 2)).collect();
        let mut t = encoded(&Table::from_rows(fields(), &rows).unwrap());
        t.remove(&[5..6, ZONE_ROWS - 1..ZONE_ROWS + 70]).unwrap();
        rows.drain(ZONE_ROWS - 1..ZONE_ROWS + 70);
        rows.remove(5);
        check(&t, &rows);
    }

    #[test]
    #[allow(clippy::reversed_empty_ranges, clippy::single_range_in_vec_init)]
    fn invalid_ranges_change_nothing() {
        let mut t = Table::from_rows(fields(), &[row(&mut 3, 2), row(&mut 4, 2)]).unwrap();
        let before = format!("{t:?}");
        for bad in [vec![0..3], vec![1..1], vec![1..0], vec![1..2, 0..1], vec![0..2, 1..2], vec![5..6]] {
            assert!(t.remove(&bad).is_err() && t.select(&bad).is_err(), "{bad:?}");
        }
        assert_eq!(format!("{t:?}"), before);
    }
}
