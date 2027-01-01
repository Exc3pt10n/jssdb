//! Table statistics: what storage already records, plus a small row sample.

use crate::mix;
use jssdb_jqir::CmpOp;
use jssdb_storage::{Column, ColumnData, Table, ZONE_ROWS, Zones, get_bit, parallel};
use jssdb_types::{Cancel, DataType, Result, Value, canonical_f64, cmp_f64};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

/// Longer strings are cut in the sample, which is used only for estimates.
const SAMPLE_TEXT_BYTES: usize = 256;
/// So many parts of a table are read at most to learn about columns that are too large to be loaded, each as long as a zone.
const PARTS: usize = 32;

#[derive(Clone, Debug)]
pub struct ColumnStatistics {
    /// Whether anything but the type was known, and the sample has values. The values of a column may not be loaded.
    pub known: bool,
    /// Parts of it were to be read, but that failed. There is no point in trying that again for each query.
    pub unreadable: bool,
    pub min: Option<Value>,
    pub max: Option<Value>,
    pub null_fraction: f64,
    /// Exact for dictionary-encoded columns and fully sampled tables; otherwise
    /// estimated from the sample or, after `sketch_distinct`, from all rows.
    pub distinct: f64,
    pub bytes_per_row: f64,
    pub is_text: bool,
    pub dictionary: bool,
    pub zones: Zones,
    /// Mean width of a zone's value range relative to the column's. About one over
    /// the number of zones if sorted, 1 if unclustered or unknown.
    pub zone_width: f64,
}

#[derive(Clone, Debug)]
pub struct TableStatistics {
    /// Of the schema these statistics belong to.
    pub schema_fingerprint: u64,
    pub rows: usize,
    pub columns: Vec<ColumnStatistics>,
    /// Whole rows, picked one per equal stride of the table.
    pub(crate) sample: Vec<Vec<Value>>,
    /// The sample comes from a few parts of the table, see `PARTS`.
    in_parts: bool,
}

/// What collecting statistics for one table cost.
#[derive(Clone, Copy, Debug, Default)]
pub struct CollectionCost {
    pub rows_read: usize,
    pub elapsed: Duration,
}

/// Statistics by table name. They describe the table as it was at `collect`.
#[derive(Clone, Debug)]
pub struct Statistics {
    sample_rows: usize,
    tables: BTreeMap<String, TableStatistics>,
}

impl Default for Statistics {
    fn default() -> Self {
        Statistics::new(1024)
    }
}

impl TableStatistics {
    /// Whether both samples were taken from the same rows, as far as that can be seen.
    fn same_rows(&self, other: &TableStatistics) -> bool {
        let of = |t: &TableStatistics| (t.schema_fingerprint, t.rows, t.in_parts, t.sample.len());
        of(self) == of(other)
    }
}

impl Statistics {
    /// `sample_rows` rows are read per table, at least one and at most 65,536.
    pub fn new(sample_rows: usize) -> Self {
        Statistics { sample_rows: sample_rows.clamp(1, 1 << 16), tables: BTreeMap::new() }
    }

    /// Collect or replace the statistics of one table. Of a column that is not loaded nothing is known, unless
    /// it was known before and the table has the same number of rows.
    pub fn collect(&mut self, name: &str, table: &Table) -> CollectionCost {
        self.collect_for(name, table, &[], &Cancel::new()).expect("nobody cancels it")
    }

    /// The same, but if some of `columns` are not loaded, read a few parts of them.
    pub fn collect_for(&mut self, name: &str, table: &Table, columns: &[usize], cancel: &Cancel) -> Result<CollectionCost> {
        let start = Instant::now();
        let fingerprint = table.schema().fingerprint();
        let before = self.tables.remove(name).filter(|t| t.rows == table.rows() && t.schema_fingerprint == fingerprint);
        // Others may load more of them meanwhile.
        let loaded: Vec<bool> = table.columns().iter().map(Column::is_loaded).collect();
        let (rows, n) = (table.rows(), table.rows().min(self.sample_rows));
        let in_parts = before.as_ref().is_some_and(|t| t.in_parts) || columns.iter().any(|c| !loaded[*c]);
        // What was known from other rows has to be read again, as the sample consists of whole rows.
        let keep = before.as_ref().filter(|t| t.in_parts == in_parts && t.sample.len() == n);
        let was_known = |i: usize| before.as_ref().is_some_and(|t| t.columns[i].known);
        let picked = pick(rows, n, in_parts);
        let one = |(i, c): (usize, &Column)| {
            if loaded[i] {
                let values: Vec<Value> = picked.iter().map(|r| shorten(c.get(*r))).collect();
                return Ok((column(c, &values), values));
            }
            let kept = keep.filter(|t| t.columns[i].known);
            if let Some(t) = kept {
                return Ok((t.columns[i].clone(), t.sample.iter().map(|r| r[i].clone()).collect()));
            }
            // If it cannot be read, the query will say so.
            let wanted = columns.contains(&i) || was_known(i);
            let read = if wanted { stored_column(c, &picked, cancel)? } else { None };
            let nothing = || (ColumnStatistics { unreadable: wanted, ..unknown(c) }, vec![Value::Null; n]);
            Ok(read.unwrap_or_else(nothing))
        };
        let all = table.columns().iter().enumerate().map(one).collect::<Result<Vec<_>>>()?;
        let (columns, values): (Vec<_>, Vec<_>) = all.into_iter().unzip();
        let mut values: Vec<_> = values.into_iter().map(Vec::into_iter).collect();
        let sample = (0..n).map(|_| values.iter_mut().map(|v| v.next().expect("one for each row")).collect()).collect();
        let stats = TableStatistics { schema_fingerprint: fingerprint, rows, columns, sample, in_parts };
        self.tables.insert(name.into(), stats);
        Ok(CollectionCost { rows_read: n, elapsed: start.elapsed() })
    }

    /// A copy of what is known about some tables, to add to it while others use the original.
    pub fn only<'n>(&self, tables: impl IntoIterator<Item = &'n String>) -> Statistics {
        let one = |n: &String| Some((n.clone(), self.tables.get(n)?.clone()));
        Statistics { sample_rows: self.sample_rows, tables: tables.into_iter().filter_map(one).collect() }
    }

    /// Take over what `other` knows. If it describes the same rows of a table, what is known here stays.
    pub fn learn(&mut self, other: Statistics) {
        for (name, mut new) in other.tables {
            if let Some(old) = self.tables.get(&name).filter(|old| old.same_rows(&new)) {
                // Another query may have read other columns meanwhile. The rows of the sample are the same.
                for (i, c) in old.columns.iter().enumerate().filter(|(_, c)| c.known) {
                    if !new.columns[i].known {
                        new.columns[i] = c.clone();
                        new.sample.iter_mut().zip(&old.sample).for_each(|(n, o)| n[i] = o[i].clone());
                    }
                }
            }
            self.tables.insert(name, new);
        }
    }

    /// Replace sampled distinct counts, which are poor for skewed data, by sketches
    /// over all rows. Reads the whole table, so it costs far more than `collect`,
    /// which must have been called for this table before.
    pub fn sketch_distinct(&mut self, name: &str, table: &Table) -> CollectionCost {
        let start = Instant::now();
        let fingerprint = table.schema().fingerprint();
        let known = self.tables.get_mut(name);
        let Some(t) = known.filter(|t| t.rows == table.rows() && t.schema_fingerprint == fingerprint) else {
            return CollectionCost::default();
        };
        for (c, s) in table.columns().iter().zip(&mut t.columns).filter(|(c, _)| c.is_loaded()) {
            if let Some(d) = sketch(c) {
                s.distinct = d.min(c.len() as f64 - c.stats().null_count as f64);
            }
        }
        CollectionCost { rows_read: table.rows(), elapsed: start.elapsed() }
    }

    pub fn table(&self, name: &str) -> Option<&TableStatistics> {
        self.tables.get(name)
    }
}

fn shorten(v: Value) -> Value {
    match v {
        Value::Utf8(mut s) if s.len() > SAMPLE_TEXT_BYTES => {
            s.truncate(s.floor_char_boundary(SAMPLE_TEXT_BYTES));
            Value::Utf8(s)
        }
        v => v,
    }
}

/// `n` rows of a table in ascending order, a random one of each stride, which is robust to periodic data. Or else a few
/// parts of it are picked in this way, and then rows of these.
fn pick(rows: usize, n: usize, in_parts: bool) -> Vec<usize> {
    let random = |i: usize, of: usize, all: usize| {
        let bound = |i: usize| (i as u128 * all as u128 / of as u128) as usize;
        let (lo, hi) = (bound(i), bound(i + 1));
        lo + (mix(i as u64) % (hi - lo).max(1) as u64) as usize
    };
    let parts = rows.div_ceil(ZONE_ROWS);
    if !in_parts || parts <= PARTS {
        return (0..n).map(|i| random(i, n, rows)).collect();
    }
    let parts = (0..PARTS).flat_map(|p| {
        let start = random(p, PARTS, parts) * ZONE_ROWS;
        let (len, n) = (ZONE_ROWS.min(rows - start), (p + 1) * n / PARTS - p * n / PARTS);
        (0..n).map(move |i| start + random(i, n, len))
    });
    parts.collect()
}

/// What can be learned about a column without loading it, and its values in some rows, which are in ascending order.
/// Nothing if it cannot be read. Each thread holds the values of one zone meanwhile.
fn stored_column(c: &Column, rows: &[usize], cancel: &Cancel) -> Result<Option<(ColumnStatistics, Vec<Value>)>> {
    let groups = rows.chunk_by(|a, b| a / ZONE_ROWS == b / ZONE_ROWS);
    let read = parallel::map(groups, parallel::available(), |rows| {
        cancel.check()?;
        let start = rows[0] / ZONE_ROWS * ZONE_ROWS;
        let piece = c.piece(start..c.len().min(start + ZONE_ROWS)).ok();
        Ok(piece.map(|p| rows.iter().map(|r| shorten(p.get(r - start))).collect::<Vec<_>>()))
    });
    let Some(values) = read.into_iter().collect::<Result<Option<Vec<_>>>>()? else { return Ok(None) };
    let values = values.concat();
    let all = c.len() as f64;
    let nulls = values.iter().filter(|v| v.is_null()).count() as f64 / values.len().max(1) as f64;
    let mut s = ColumnStatistics { known: true, null_fraction: nulls, ..unknown(c) };
    s.distinct = distinct_estimate(non_null(&values), all * (1.0 - nulls));
    let Ok(dictionary) = c.stored_dictionary() else { return Ok(None) };
    if let Some(d) = dictionary {
        (s.dictionary, s.distinct) = (true, d.len() as f64);
    }
    if c.has_stored_zones() {
        let Ok(all) = c.stored_zones(0..c.len()) else { return Ok(None) };
        for (zones, _) in all {
            s.zones.extend(zones);
        }
        s.zone_width = zone_width(&s.zones);
        (s.min, s.max) = match &s.zones {
            Zones::Int64(z) => z.iter().flatten().copied().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).map(|(a, b)| (Value::Int64(a), Value::Int64(b))),
            Zones::Float64(z) => z.iter().flatten().copied().reduce(|a, b| (a.0.min(b.0), a.1.max(b.1))).map(|(a, b)| (Value::Float64(a), Value::Float64(b))),
            Zones::None => None,
        }.unzip();
        if let (Some(Value::Int64(lo)), Some(Value::Int64(hi))) = (&s.min, &s.max) {
            s.distinct = s.distinct.min((i128::from(*hi) - i128::from(*lo) + 1) as f64);
        }
    }
    s.distinct = s.distinct.min(all);
    Ok(Some((s, values)))
}

fn non_null(sample: &[Value]) -> Vec<&[Value]> {
    sample.chunks(1).filter(|v| !v[0].is_null()).collect()
}

/// Without the values.
fn unknown(c: &Column) -> ColumnStatistics {
    let rows = c.len() as f64;
    ColumnStatistics {
        known: false,
        unreadable: false,
        min: None,
        max: None,
        null_fraction: 0.0,
        distinct: rows,
        bytes_per_row: c.heap_bytes() as f64 / rows.max(1.0),
        is_text: c.data_type() == DataType::Utf8,
        dictionary: false,
        zones: Zones::None,
        zone_width: 1.0,
    }
}

fn column(c: &Column, sample: &[Value]) -> ColumnStatistics {
    let (rows, stats) = (c.len() as f64, c.stats());
    let live = rows - stats.null_count as f64;
    let mut distinct = distinct_estimate(non_null(sample), live);
    match (c.data(), &stats.min, &stats.max) {
        (ColumnData::Dictionary { dictionary, .. }, ..) => distinct = dictionary.len() as f64,
        (_, Some(Value::Int64(lo)), Some(Value::Int64(hi))) => {
            distinct = distinct.min((i128::from(*hi) - i128::from(*lo) + 1) as f64);
        }
        _ => {}
    }
    // Batches, transfers and results hold the plain form of narrow numbers, and so do the costs that were calibrated.
    let bytes = match c.data() {
        ColumnData::NarrowInt64(_) | ColumnData::NarrowFloat64(_) => 8 * (c.len() + c.validity().map_or(0, <[u64]>::len)),
        _ => c.heap_bytes(),
    };
    ColumnStatistics {
        known: true,
        unreadable: false,
        min: stats.min.clone(),
        max: stats.max.clone(),
        null_fraction: if rows > 0.0 { stats.null_count as f64 / rows } else { 0.0 },
        distinct: distinct.min(live),
        bytes_per_row: bytes as f64 / rows.max(1.0),
        is_text: matches!(c.data(), ColumnData::Utf8 { .. } | ColumnData::Dictionary { .. }),
        dictionary: matches!(c.data(), ColumnData::Dictionary { .. }),
        zones: c.zones().clone(),
        zone_width: zone_width(c.zones()),
    }
}

/// Distinct tuples among `rows` rows, from a sample of them: the Haas-Stokes
/// "Duj1" estimator, which scales by how many tuples were seen only once.
pub(crate) fn distinct_estimate(mut sample: Vec<&[Value]>, rows: f64) -> f64 {
    let n = sample.len() as f64;
    if n == 0.0 {
        return 0.0;
    }
    let cmp = |a: &&[Value], b: &&[Value]| {
        let mut c = a.iter().zip(*b).map(|(x, y)| x.semantic_cmp(y));
        c.find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
    };
    sample.sort_unstable_by(cmp);
    let (mut d, mut once) = (0.0, 0.0);
    for run in sample.chunk_by(|a, b| cmp(a, b).is_eq()) {
        d += 1.0;
        once += f64::from(u8::from(run.len() == 1));
    }
    if rows <= n {
        return d;
    }
    (n * d / (n - once + once * n / rows)).clamp(d, rows)
}

/// Distinct values from the `K` smallest hashes: if they reach up to a fraction `f`
/// of the hash range, there are about `K / f`. The usual error is a few percent.
fn sketch(c: &Column) -> Option<f64> {
    const K: usize = 1024;
    let hash: Box<dyn Fn(usize) -> u64> = match c.data() {
        ColumnData::Int64(d) => Box::new(|r| mix(d[r] as u64)),
        ColumnData::Float64(d) => Box::new(|r| mix(canonical_f64(d[r]).to_bits())),
        ColumnData::NarrowInt64(n) => Box::new(|r| mix(n.get(r) as u64)),
        ColumnData::NarrowFloat64(d) => Box::new(|r| mix(canonical_f64(d.get(r)).to_bits())),
        ColumnData::Utf8 { offsets, bytes } => Box::new(|r| {
            let text = &bytes.as_bytes()[offsets[r]..offsets[r + 1]];
            text.chunks(8).fold(mix(text.len() as u64), |h, c| {
                mix(h ^ c.iter().fold(0, |w, b| w << 8 | u64::from(*b)))
            })
        }),
        // Few values, or counted already.
        ColumnData::Bool(_) | ColumnData::Dictionary { .. } => return None,
    };
    let mut smallest = BTreeSet::new();
    for r in (0..c.len()).filter(|r| c.validity().is_none_or(|v| get_bit(v, *r))) {
        let h = hash(r);
        let full = smallest.len() == K;
        if (!full || smallest.last().is_some_and(|top| h < *top)) && smallest.insert(h) && full {
            smallest.pop_last();
        }
    }
    match smallest.last() {
        Some(top) if smallest.len() == K => Some((K - 1) as f64 / (*top as f64 / u64::MAX as f64)),
        _ => Some(smallest.len() as f64),
    }
}

fn zone_width(z: &Zones) -> f64 {
    let ranges: Vec<(f64, f64)> = match z {
        Zones::Int64(z) => z.iter().flatten().map(|(a, b)| (*a as f64, *b as f64)).collect(),
        Zones::Float64(z) => z.iter().flatten().copied().collect(),
        Zones::None => vec![],
    };
    let lo = ranges.iter().map(|r| r.0).fold(f64::INFINITY, f64::min);
    let hi = ranges.iter().map(|r| r.1).fold(f64::NEG_INFINITY, f64::max);
    let sum: f64 = ranges.iter().map(|(a, b)| (b - a) / (hi - lo)).sum();
    let mean = sum / ranges.len() as f64;
    if mean.is_finite() { mean.clamp(0.0, 1.0) } else { 1.0 }
}

impl ColumnStatistics {
    /// Fraction of zones that `column op v` cannot rule out.
    pub(crate) fn zones_read(&self, op: CmpOp, v: &Value) -> f64 {
        use std::cmp::Ordering;
        let may = |lo: Ordering, hi: Ordering| match op {
            CmpOp::Eq => lo.is_le() && hi.is_ge(),
            CmpOp::Ne => lo.is_ne() || hi.is_ne(),
            CmpOp::Lt | CmpOp::Le => op.matches(lo),
            CmpOp::Gt | CmpOp::Ge => op.matches(hi),
        };
        let (hits, all) = match (&self.zones, v) {
            (Zones::Int64(z), Value::Int64(v)) => {
                (z.iter().flatten().filter(|(a, b)| may(a.cmp(v), b.cmp(v))).count(), z.len())
            }
            (Zones::Float64(z), Value::Float64(v)) => {
                (z.iter().flatten().filter(|(a, b)| may(cmp_f64(*a, *v), cmp_f64(*b, *v))).count(), z.len())
            }
            _ => return 1.0,
        };
        if all == 0 { 1.0 } else { hits as f64 / all as f64 }
    }
}

impl TableStatistics {
    /// Zones per column, at least one.
    pub(crate) fn zone_count(&self) -> f64 {
        self.rows.div_ceil(ZONE_ROWS).max(1) as f64
    }
}
