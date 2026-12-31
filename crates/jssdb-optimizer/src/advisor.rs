//! Workload-driven layout advice: dictionary-encode a text column, or sort a table
//! by a column so that zone maps can skip most of it. Both keep the bag of rows, so
//! no result can change. The advice is data; `apply` carries it out.

use crate::stats::{Statistics, TableStatistics};
use crate::telemetry::TelemetryLog;
use jssdb_storage::{Column, ColumnData, Table, Zones};
use jssdb_types::{DataType, Error, Result};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    DictionaryEncode { table: String, column: usize },
    SortTable { table: String, column: usize },
}

impl Action {
    pub fn table(&self) -> &str {
        match self {
            Action::DictionaryEncode { table, .. } | Action::SortTable { table, .. } => table,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recommendation {
    pub action: Action,
    /// Predicted time saved if the logged workload ran once more.
    pub benefit_ns: f64,
    pub build_cost_ns: f64,
    /// Memory for the new representation, needed at least until the old is dropped.
    pub new_bytes: f64,
}

/// The cost figures are UNCALIBRATED PLACEHOLDERS. Set them from measurements, such
/// as `EncodingReport::build_time`.
#[derive(Clone, Copy, Debug)]
pub struct AdvisorConfig {
    /// Total size of all representations recommended at one time.
    pub storage_budget_bytes: f64,
    /// Benefit must exceed build cost by this factor.
    pub margin: f64,
    /// Consecutive evaluations, each on new records, that must agree.
    pub confirmations: u32,
    /// New records before an evaluation counts.
    pub new_records: u64,
    /// Records after sorting a table before sorting it differently is considered.
    pub cooldown_records: u64,
    pub encode_ns_per_row: f64,
    pub sort_ns_per_step: f64,
    pub copy_ns_per_value: f64,
    /// Part of a column's scan time that integer codes save.
    pub dictionary_saving: f64,
    /// Part of a query's time that shrinks with the zones it reads.
    pub scan_fraction: f64,
}

impl Default for AdvisorConfig {
    fn default() -> Self {
        AdvisorConfig {
            storage_budget_bytes: 1e9,
            margin: 2.0,
            confirmations: 2,
            new_records: 16,
            cooldown_records: 256,
            encode_ns_per_row: 60.0,
            sort_ns_per_step: 5.0,
            copy_ns_per_value: 40.0,
            dictionary_saving: 0.4,
            scan_fraction: 0.5,
        }
    }
}

/// Keeps the memory that stops the advice from alternating.
#[derive(Clone, Debug)]
pub struct Advisor {
    config: AdvisorConfig,
    streaks: BTreeMap<Action, u32>,
    evaluated_at: Option<u64>,
    /// Log position before which a table is not sorted again.
    cooldown: BTreeMap<String, u64>,
}

/// Fewer zones than this are not worth sorting for.
const MIN_ZONES: f64 = 4.0;

impl Advisor {
    pub fn new(config: AdvisorConfig) -> Self {
        Advisor { config, streaks: BTreeMap::new(), evaluated_at: None, cooldown: BTreeMap::new() }
    }

    /// Advice for the logged workload, best first. `stats` must describe the tables
    /// as they are now. At most one sort order is recommended per table.
    pub fn advise(&mut self, log: &TelemetryLog, stats: &Statistics) -> Vec<Recommendation> {
        let c = self.config;
        let mut found = self.evaluate(log, stats);
        found.retain(|r| {
            let cooling = self.cooldown.get(r.action.table()).is_some_and(|until| log.seen() < *until);
            let sorts = matches!(r.action, Action::SortTable { .. });
            r.benefit_ns > c.margin * r.build_cost_ns && !(sorts && cooling)
        });
        found.sort_by(|a, b| {
            let net = |r: &Recommendation| r.benefit_ns - r.build_cost_ns;
            net(b).total_cmp(&net(a)).then_with(|| a.action.cmp(&b.action))
        });
        let mut sorted = Vec::new();
        found.retain(|r| {
            let Action::SortTable { table, .. } = &r.action else { return true };
            let first = !sorted.contains(table);
            sorted.push(table.clone());
            first
        });
        if self.evaluated_at.is_none_or(|at| log.seen() >= at.saturating_add(c.new_records)) {
            self.evaluated_at = Some(log.seen());
            let old = std::mem::take(&mut self.streaks);
            let streak = |r: &Recommendation| old.get(&r.action).copied().unwrap_or(0) + 1;
            self.streaks = found.iter().map(|r| (r.action.clone(), streak(r))).collect();
        }
        let mut left = c.storage_budget_bytes;
        found.retain(|r| {
            let confirmed = self.streaks.get(&r.action).is_some_and(|s| *s >= c.confirmations);
            let take = confirmed && r.new_bytes <= left;
            left -= if take { r.new_bytes } else { 0.0 };
            take
        });
        found
    }

    /// Tell the advisor that advice was carried out.
    pub fn applied(&mut self, action: &Action, log: &TelemetryLog) {
        self.streaks.remove(action);
        if let Action::SortTable { table, .. } = action {
            self.streaks.retain(|a, _| !matches!(a, Action::SortTable { table: t, .. } if t == table));
            self.cooldown.insert(table.clone(), log.seen().saturating_add(self.config.cooldown_records));
        }
    }

    fn evaluate(&self, log: &TelemetryLog, stats: &Statistics) -> Vec<Recommendation> {
        let c = &self.config;
        let mut benefit: BTreeMap<Action, f64> = BTreeMap::new();
        // Sort columns compete per table: gather each query's view of the table first.
        let mut views: BTreeMap<&str, Vec<View>> = BTreeMap::new();
        for r in log.records() {
            let mut here: BTreeMap<&str, View> = BTreeMap::new();
            for u in &r.uses {
                let known = stats.table(&u.table).and_then(|t| Some((t, t.columns.get(u.column as usize)?)));
                let Some((_, column)) = known else { continue };
                let encodes = column.is_text && !column.dictionary && !u.dictionary;
                if encodes && (u.filtered || u.grouped) {
                    let action = Action::DictionaryEncode { table: u.table.clone(), column: u.column as usize };
                    *benefit.entry(action).or_default() += r.execute_ns as f64 * u.share * c.dictionary_saving;
                }
                let v = here.entry(&u.table).or_insert(View { full_ns: 0.0, read: 1.0, filters: vec![] });
                v.full_ns += r.execute_ns as f64 * u.share * c.scan_fraction;
                v.read = v.read.min(u.read_fraction);
                if u.filtered && u.selectivity < 1.0 {
                    v.filters.push((u.column as usize, u.selectivity));
                }
            }
            for (t, mut v) in here {
                // Undo the pruning at the time, to compare layouts on equal terms.
                let zones = stats.table(t).map_or(1.0, TableStatistics::zone_count);
                v.full_ns /= v.read.max(1.0 / zones);
                views.entry(t).or_default().push(v);
            }
        }
        for (table, views) in &views {
            let Some(t) = stats.table(table).filter(|t| t.zone_count() >= MIN_ZONES) else { continue };
            let step = 1.0 / t.zone_count();
            // Matching rows of a clustered column fill their share of the zones, plus
            // the width of one zone.
            let read = |v: &View, width: &dyn Fn(usize) -> f64| {
                v.filters.iter().map(|(c, s)| (s + width(*c)).min(1.0)).fold(1.0, f64::min)
            };
            let now = |c: usize| t.columns[c].zone_width;
            let mut columns: Vec<usize> = views.iter().flat_map(|v| v.filters.iter().map(|f| f.0)).collect();
            columns.sort_unstable();
            columns.dedup();
            for column in columns {
                let numeric = !matches!(t.columns[column].zones, Zones::None);
                if !numeric || now(column) <= 2.0 * step {
                    continue;
                }
                // Sorting by one column is assumed to destroy any other clustering.
                let then = |c: usize| if c == column { step } else { 1.0 };
                let saved: f64 = views.iter().map(|v| v.full_ns * (read(v, &now) - read(v, &then))).sum();
                benefit.insert(Action::SortTable { table: table.to_string(), column }, saved);
            }
        }
        let recommend = |(action, benefit_ns): (Action, f64)| {
            let t = stats.table(action.table())?;
            let rows = t.rows as f64;
            let (build_cost_ns, new_bytes) = match &action {
                Action::DictionaryEncode { column, .. } => {
                    let s = &t.columns[*column];
                    // The same rule as `Table::encode_text`.
                    let limit = (rows / 16.0).min(65_536.0);
                    let new = 4.0 * rows + s.distinct * (s.bytes_per_row + 8.0);
                    if s.distinct > limit || new >= rows * s.bytes_per_row {
                        return None;
                    }
                    (rows * c.encode_ns_per_row, new)
                }
                Action::SortTable { .. } => {
                    let sort = rows * rows.max(2.0).log2() * c.sort_ns_per_step;
                    let bytes: f64 = t.columns.iter().map(|c| c.bytes_per_row).sum();
                    (sort + rows * t.columns.len() as f64 * c.copy_ns_per_value, rows * bytes)
                }
            };
            Some(Recommendation { action, benefit_ns, build_cost_ns, new_bytes })
        };
        benefit.into_iter().filter_map(recommend).collect()
    }
}

/// One query's use of one table.
struct View {
    /// Scan time if nothing were pruned.
    full_ns: f64,
    /// Fraction of zones read at the time.
    read: f64,
    /// Column and fraction of rows its filter keeps.
    filters: Vec<(usize, f64)>,
}

/// The table in the recommended layout, with the same schema and bag of rows. `None`
/// if the column turns out to be unsuitable for a dictionary. Collect statistics
/// again after replacing the table.
pub fn apply(action: &Action, table: &Table) -> Result<Option<Table>> {
    match action {
        Action::SortTable { column, .. } => cluster_table(table, *column).map(Some),
        Action::DictionaryEncode { column, .. } => {
            let mut columns = table.columns().to_vec();
            let Some(c) = columns.get_mut(*column) else { return Err(no_column(*column)) };
            c.load()?;
            let Some(new) = c.dictionary_encode((table.rows() / 16).min(1 << 16)) else { return Ok(None) };
            *c = new;
            Table::new(table.schema().clone(), columns).map(Some)
        }
    }
}

fn no_column(c: usize) -> Error {
    Error::Storage(format!("table has no column {c}"))
}

/// Copy a table with its rows sorted by one column, NULLs last. Dictionary-encoded
/// columns and narrow columns stay so.
pub fn cluster_table(table: &Table, column: usize) -> Result<Table> {
    table.load()?;
    let key = table.columns().get(column).ok_or_else(|| no_column(column))?;
    let mut order: Vec<usize> = (0..table.rows()).collect();
    match key.data() {
        data if let (Some(d), None) = (data.integers(0..table.rows()), key.validity()) => order.sort_by_key(|r| d[*r]),
        _ => {
            let values: Vec<_> = order.iter().map(|r| key.get(*r)).collect();
            order.sort_by(|a, b| values[*a].semantic_cmp(&values[*b]));
        }
    }
    let copy = |(c, f): (&Column, &jssdb_types::Field)| -> Result<Column> {
        let new = Column::from_values(f.ty, order.iter().map(|r| c.get(*r)))?;
        let coded = f.ty == DataType::Utf8 && matches!(c.data(), ColumnData::Dictionary { .. });
        if matches!(c.data(), ColumnData::NarrowInt64(_) | ColumnData::NarrowFloat64(_)) {
            return Ok(new.narrow().unwrap_or(new));
        }
        Ok(if coded { new.dictionary_encode(usize::MAX).unwrap_or(new) } else { new })
    };
    let columns = table.columns().iter().zip(&table.schema().fields).map(copy).collect::<Result<_>>()?;
    Table::new(table.schema().clone(), columns)
}
