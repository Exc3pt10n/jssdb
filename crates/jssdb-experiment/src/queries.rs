//! The workloads: the queries on `hits`, read from a file, and two controls.

use jssdb_storage::{Column, ColumnData, Table};
use jssdb_types::{DataType, Field, Result, Schema};

pub struct Query {
    pub name: String,
    pub sql: String,
    /// The original text for DuckDB, as far as the results can be compared: with ties
    /// broken like JSSDB does, dates as day numbers, and `OFFSET n` turned into a higher limit.
    pub original: String,
}

/// Text columns of the table `hits`; all others are integers. See `benchmarks/experiment/prepare.sql`.
pub const HITS_TEXT: [&str; 4] = ["Title", "URL", "MobilePhoneModel", "SearchPhrase"];
/// Columns that a layout may be sorted by.
pub const HITS_SORTS: [&str; 5] = ["CounterID", "EventDate", "UserID", "RegionID", "ClientIP"];

/// Read the queries on `hits`: per line a name, the text for JSSDB and the text for DuckDB, separated by
/// tabs. They derive from ClickBench, whose license forbids commercial use, so they are not in
/// this repository. `docs/experiments/joint-choice.md` says how they were made.
pub fn load(file: &str) -> std::result::Result<Vec<Query>, String> {
    let line = |(i, l): (usize, &str)| match l.split('\t').collect::<Vec<_>>()[..] {
        [name, sql, original] => Ok(Query { name: name.into(), sql: sql.into(), original: original.into() }),
        _ => Err(format!("line {}: expected a name and two queries", i + 1)),
    };
    file.lines().enumerate().filter(|(_, l)| !l.is_empty() && !l.starts_with('#')).map(line).collect()
}

fn controls(queries: &[(&str, &str)]) -> Vec<Query> {
    queries.iter().map(|(n, q)| Query { name: n.to_string(), sql: q.to_string(), original: String::new() }).collect()
}

/// Joint must win by at least 10%: sorting by `a` helps the filters with any kernel. Sorting by `u`
/// helps the grouping more than that, but only with the kernel that uses the order.
pub fn positive() -> Vec<Query> {
    controls(&[
        ("group", "SELECT u, COUNT(*) AS c, SUM(w) FROM control GROUP BY u ORDER BY c DESC LIMIT 10"),
        ("filter1", "SELECT SUM(w) FROM control WHERE a < 5000"),
        ("filter2", "SELECT SUM(w), COUNT(*) FROM control WHERE a >= 400000 AND a < 410000"),
        ("filter3", "SELECT SUM(w + v) FROM control WHERE a >= 990000"),
        ("filter4", "SELECT SUM(w), SUM(v) FROM control WHERE a >= 200000 AND a < 220000"),
        ("filter5", "SELECT COUNT(*) FROM control WHERE a >= 700000 AND a < 710000 AND v = 3"),
        ("filter6", "SELECT SUM(w * v) FROM control WHERE a >= 600000 AND a < 610000"),
    ])
}

/// Joint must stay below 2%: nothing here depends on layout and kernel at once.
pub fn negative() -> Vec<Query> {
    controls(&[
        ("sum1", "SELECT SUM(w) FROM control"),
        ("sum2", "SELECT SUM(w * 3 + v), SUM(v), COUNT(*) FROM control"),
        ("filter1", "SELECT SUM(w) FROM control WHERE a < 5000"),
        ("filter2", "SELECT SUM(w * v) FROM control WHERE a < 500000"),
        ("filter3", "SELECT COUNT(*) FROM control WHERE v <> 3"),
    ])
}

pub const CONTROL_SORTS: [&str; 2] = ["a", "u"];

/// The table of both controls: a filter column, a key with about five rows per value, a small key and a value.
pub fn control(rows: usize) -> Result<Table> {
    let random = |r: usize, stream: u64| {
        let mut z = (r as u64).wrapping_add(stream << 40).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    };
    let below = |stream: u64, n: u64| (0..rows).map(|r| (random(r, stream) % n) as i64).collect::<Vec<i64>>();
    let users = (rows as u64 / 5).max(1);
    // Spread over the whole range, so that no kernel can use the key as an index.
    let u = below(2, users).into_iter().map(|u| (random(u as usize, 9) >> 2) as i64).collect();
    let data = [("a", below(1, 1_000_000)), ("u", u), ("v", below(3, 10)), ("w", below(4, 1000))];
    let fields = data.iter().map(|(n, _)| Field::new(*n, DataType::Int64, false)).collect();
    let columns = data.into_iter().map(|(_, d)| Column::from_parts(ColumnData::Int64(d.into()), None, rows));
    Table::new(Schema::new(fields), columns.collect::<Result<_>>()?)
}
