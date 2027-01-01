//! Which rows of a query depend on which rows of a table it reads, so that a table which was
//! computed from others can follow their changes without being computed as a whole.
//!
//! The idea: a query result is split by some of its columns, here called its key. If those are
//! columns of the changed table that the query only passes on, then the rows of the result with a
//! certain key depend on no other rows of that table than those with the same key. So the keys that
//! occur in changed rows are the only ones whose rows can differ, and to compute these the other
//! rows of the changed table are not needed.

use crate::database;
use jssdb_jqir::{Expr, JoinKind, Node};
use jssdb_storage::{ColumnData, Database, Table, get_bit};
use jssdb_types::{DataType, Result, Value};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// A value of a key. Keys hold no floating-point numbers.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Part {
    Number(i64),
    Text(String),
    Bool(bool),
    Other,
}

pub fn part(v: &Value) -> Part {
    match v {
        Value::Int64(n) => Part::Number(*n),
        Value::Utf8(s) => Part::Text(s.clone()),
        Value::Bool(b) => Part::Bool(*b),
        _ => Part::Other,
    }
}

fn key(t: &Table, columns: &[usize], row: usize) -> Vec<Part> {
    columns.iter().map(|c| part(&t.columns()[*c].get(row))).collect()
}

/// The keys of all rows.
pub fn keys(t: &Table, columns: &[usize]) -> Result<HashSet<Vec<Part>>> {
    const AT_ONCE: usize = 1 << 16;
    // There can be far more rows than keys, so neither the columns nor room for all rows are taken.
    let mut all = HashSet::new();
    for from in (0..t.rows()).step_by(AT_ONCE) {
        let rows = from..t.rows().min(from + AT_ONCE);
        let some = t.read_rows(columns, std::slice::from_ref(&rows))?;
        for r in 0..rows.len() {
            all.insert(some.iter().map(|c| part(&c.get(r))).collect());
        }
    }
    Ok(all)
}

/// The rows whose key is one of `wanted`.
pub fn rows_with(t: &Table, columns: &[usize], wanted: &HashSet<Vec<Part>>) -> Result<Vec<Range<usize>>> {
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    t.load_columns(columns)?;
    let mut fits = vec![true; t.rows()];
    for (i, c) in columns.iter().enumerate() {
        let column = &t.columns()[*c];
        let mut numbers = HashSet::new();
        let mut texts = HashSet::new();
        let (mut empty, mut bools) = (false, [false; 2]);
        for k in wanted {
            match &k[i] {
                Part::Number(n) => _ = numbers.insert(*n),
                Part::Text(s) => _ = texts.insert(s.as_str()),
                Part::Bool(b) => bools[usize::from(*b)] = true,
                Part::Other => empty = true,
            }
        }
        let valid = |r: usize| column.validity().is_none_or(|v| get_bit(v, r));
        let mut check = |is: &dyn Fn(usize) -> bool| {
            for (r, f) in fits.iter_mut().enumerate().filter(|(_, f)| **f) {
                *f = if valid(r) { is(r) } else { empty };
            }
        };
        match column.data() {
            ColumnData::Dictionary { codes, dictionary } => {
                let is: Vec<bool> = (0..dictionary.len()).map(|c| texts.contains(dictionary.get(c as u32))).collect();
                check(&|r| is[codes[r] as usize]);
            }
            ColumnData::Utf8 { offsets, bytes } => check(&|r| texts.contains(&bytes[offsets[r]..offsets[r + 1]])),
            ColumnData::Bool(b) => check(&|r| bools[usize::from(get_bit(b, r))]),
            data => {
                const PIECE: usize = 1 << 13;
                for from in (0..t.rows()).step_by(PIECE) {
                    let rows = from..t.rows().min(from + PIECE);
                    if !fits[rows.clone()].contains(&true) {
                        continue;
                    }
                    let Some(values) = data.integers(rows.clone()) else {
                        // Floating-point numbers are never in a key.
                        fits[rows].fill(false);
                        continue;
                    };
                    for (r, v) in rows.zip(values.iter()) {
                        fits[r] = fits[r] && if valid(r) { numbers.contains(v) } else { empty };
                    }
                }
            }
        }
    }
    let mut out: Vec<Range<usize>> = Vec::new();
    for r in (0..t.rows()).filter(|r| fits[*r]) {
        // Every column fits, but perhaps to different keys.
        if columns.len() > 1 && !wanted.contains(&key(t, columns, r)) {
            continue;
        }
        match out.last_mut() {
            Some(last) if last.end == r => last.end += 1,
            _ => out.push(r..r + 1),
        }
    }
    Ok(out)
}

/// For each output column of a node the column of the changed table, or `None`, with which this holds
/// for every value `v`: the rows of the output that have `v` there are the same if all rows of the
/// changed table are left out that do not have `v` in theirs. No list means that the node does not
/// read the changed table; then it holds for whatever column one likes.
type Passed = Option<Vec<Option<usize>>>;

fn passed(n: &Node, changed: &str) -> Passed {
    let plain = |exprs: &[(String, Expr)], from: Vec<Option<usize>>| {
        exprs.iter().map(|(_, e)| if let Expr::Column(c) = e { from[*c] } else { None }).collect::<Vec<_>>()
    };
    match n {
        Node::Scan { table, columns } => (table == changed).then(|| columns.iter().map(|c| Some(*c)).collect()),
        Node::Filter { input, .. } | Node::Sort { input, .. } => passed(input, changed),
        Node::Project { exprs, input } => passed(input, changed).map(|from| plain(exprs, from)),
        Node::Aggregate { keys, aggs, input } => {
            // All rows of a group have the same key.
            passed(input, changed).map(|from| plain(keys, from).into_iter().chain(aggs.iter().map(|_| None)).collect())
        }
        Node::Window { partition, funcs, input, .. } => passed(input, changed).map(|from| {
            // A function sees its whole partition, so only what is the same in all of it can split the rows.
            let whole = from.iter().enumerate().map(|(i, c)| c.filter(|_| partition.contains(&i)));
            whole.chain(funcs.iter().map(|_| None)).collect()
        }),
        // Which rows are among the first depends on all the others.
        Node::Limit { input, .. } => passed(input, changed).map(|from| vec![None; from.len()]),
        Node::Union { inputs } => {
            let all: Vec<_> = inputs.iter().filter_map(|i| passed(i, changed)).collect();
            let first = all.first()?;
            Some((0..first.len()).map(|c| first[c].filter(|_| all.iter().all(|a| a[c] == first[c]))).collect())
        }
        Node::Join { kind, on, left, right, .. } => {
            let (l, r) = (passed(left, changed), passed(right, changed));
            if l.is_none() && r.is_none() {
                return None;
            }
            // Columns that are equal in every pair, if both sides allow the same column there.
            let equal = |a: usize, b: usize| match (&l, &r) {
                (Some(l), Some(r)) => l[a].filter(|_| l[a] == r[b]),
                (Some(l), None) => l[a],
                (None, r) => r.as_ref().and_then(|r| r[b]),
            };
            let (wide, wide_right) = (jssdb_jqir::node_width(left), jssdb_jqir::node_width(right));
            let of_left = |a: usize| {
                let alone = if r.is_none() { l.as_ref().and_then(|l| l[a]) } else { None };
                alone.or_else(|| on.iter().filter(|p| p.0 == a).find_map(|p| equal(p.0, p.1)))
            };
            let of_right = |b: usize| {
                // The right side of a left join also has rows with NULL that belong to left rows.
                if *kind != JoinKind::Inner {
                    return None;
                }
                let alone = if l.is_none() { r.as_ref().and_then(|r| r[b]) } else { None };
                alone.or_else(|| on.iter().filter(|p| p.1 == b).find_map(|p| equal(p.0, p.1)))
            };
            let mut out: Vec<_> = (0..wide).map(of_left).collect();
            if matches!(kind, JoinKind::Inner | JoinKind::Left) {
                out.extend((0..wide_right).map(of_right));
            }
            Some(out)
        }
    }
}

/// Rows that a run took out of a table and put into it.
pub struct Delta {
    pub removed: Table,
    pub added: Table,
}

/// What has to be computed of a table that follows others.
pub struct Affected {
    /// The rows that are no longer sure.
    pub places: Vec<Range<usize>>,
    /// All that is needed to compute them anew.
    pub input: Database,
    /// Columns of the table, and the values in them that rows from `input` count for.
    key: Vec<usize>,
    wanted: HashSet<Vec<Part>>,
}

impl Affected {
    /// The rows of a result computed from `input` that belong into the table.
    pub fn counted(&self, t: &Table) -> Result<Table> {
        t.select(&rows_with(t, &self.key, &self.wanted)?)
    }
}

/// How the table `old`, filled by `sql` with `columns`, can follow the changes of the tables it reads.
/// `None` if that is not possible or not worth it, or if a table cannot be read, which computing
/// everything will then report. Only the first `may_split`
/// columns of `old` may be its key.
pub fn affected(sql: &str, columns: &[String], old: &Table, may_split: usize, deltas: &HashMap<&str, &Delta>, db: &Database) -> Option<Affected> {
    if deltas.is_empty() || database::adds_floats(sql, db) {
        return None;
    }
    let root = database::plan(sql, db).ok()?;
    let from: Vec<(&str, &Delta, Vec<Option<usize>>)> = deltas.iter().map(|(t, d)| Some((*t, *d, passed(&root, t)?))).collect::<Option<_>>()?;
    // Column of the table, and for each changed table the column that it comes from.
    let mut key: Vec<(usize, Vec<usize>)> = Vec::new();
    for (at, name) in columns.iter().enumerate() {
        // Some only say which row counts, and are not stored.
        let Some(own) = old.schema().index_of(name) else { continue };
        let field = &old.schema().fields[own];
        let same = |(t, _, p): &(&str, &Delta, Vec<Option<usize>>)| {
            let c = p[at]?;
            let f = db.table(t)?.schema().fields.get(c)?;
            // Otherwise the value may have been converted on its way.
            (f.ty == field.ty && f.meaning == field.meaning).then_some(c)
        };
        if own < may_split && field.ty != DataType::Float64 && let Some(sources) = from.iter().map(same).collect::<Option<Vec<_>>>() {
            key.push((own, sources));
        }
    }
    if key.is_empty() {
        return None;
    }
    let mut wanted = HashSet::new();
    for (i, (_, d, _)) in from.iter().enumerate() {
        let of: Vec<_> = key.iter().map(|k| k.1[i]).collect();
        wanted.extend(keys(&d.removed, &of).ok()?);
        wanted.extend(keys(&d.added, &of).ok()?);
    }
    let mut input = db.clone();
    let (mut all, mut needed) = (0, 0);
    for (i, (name, ..)) in from.iter().enumerate() {
        let t = db.table(name)?;
        let of: Vec<_> = key.iter().map(|k| k.1[i]).collect();
        let some = t.select(&rows_with(t, &of, &wanted).ok()?).ok()?;
        all += t.rows();
        needed += some.rows();
        input.insert(*name, some);
    }
    // Then it is faster to compute everything.
    if needed > all / 2 {
        return None;
    }
    let key: Vec<_> = key.into_iter().map(|k| k.0).collect();
    Some(Affected { places: rows_with(old, &key, &wanted).ok()?, input, key, wanted })
}
