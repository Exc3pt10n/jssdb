//! Which rows of a query depend on which rows of a table it reads, so that a table which was
//! computed from others can follow their changes without being computed as a whole.
//!
//! The idea: a query result is split by some of its columns, here called its key. If those are
//! columns of the changed table that the query only passes on, or computed from such columns, then
//! the rows of the result with a certain key depend on no other rows of that table than those with
//! the same key. So the keys that occur in changed rows are the only ones whose rows can differ, and
//! to compute these the other rows of the changed table are not needed.

use crate::database;
use crate::steps::ranges;
use jssdb_jqir::{Expr, JoinKind, Node};
use jssdb_optimizer::{children, for_each_column, substitute, substituted_size};
use jssdb_storage::{ColumnData, Database, Table, get_bit, parallel};
use jssdb_types::{DataType, Result, Schema, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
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

/// For each output column of a node an expression over the columns of the changed table, or `None`, with which this
/// holds for every value `v`: the rows of the output that have `v` there are the same if all rows of the changed table
/// are left out for which the expression is not `v`. No list means that the node does not read the changed table; then
/// it holds for whatever expression one likes.
///
/// It also holds for what is computed from such columns alone: whoever leaves out rows with another `f(v)` leaves out
/// none with `v`.
type Passed = Option<Vec<Option<Expr>>>;

/// Larger expressions are not worth computing for all rows, and could double with each step.
const MAX_SIZE: usize = 200;

/// `e` over the changed table, if it takes nothing from elsewhere.
fn over(e: &Expr, from: &[Option<Expr>]) -> Option<Expr> {
    /// Equal floating-point numbers, 0.0 and -0.0, can yield different results, so there must be none.
    fn exact(e: &Expr) -> bool {
        let here = match e {
            Expr::Literal(t, _) => *t != DataType::Float64,
            Expr::FromText(r, _) => r.ty != DataType::Float64,
            Expr::ToF64(_) | Expr::Round(..) | Expr::Long(..) => false,
            _ => true,
        };
        here && children(e).into_iter().all(exact)
    }
    let (mut reads, mut all) = (false, true);
    for_each_column(e, &mut |c| {
        reads = true;
        all &= from[c].is_some();
    });
    if !reads || !all || !exact(e) {
        return None;
    }
    let with: Vec<Expr> = from.iter().map(|f| f.clone().unwrap_or(Expr::Literal(DataType::Int64, Value::Null))).collect();
    (substituted_size(e, &with) <= MAX_SIZE).then(|| substitute(e, &with))
}

fn passed(n: &Node, changed: &str, db: &Database) -> Passed {
    let plain = |exprs: &[(String, Expr)], from: Vec<Option<Expr>>| exprs.iter().map(|(_, e)| over(e, &from)).collect::<Vec<_>>();
    match n {
        Node::Scan { table, columns } => (table == changed).then(|| {
            let is_exact = |c: &usize| db.table(table).is_some_and(|t| t.columns()[*c].data_type() != DataType::Float64);
            columns.iter().map(|c| is_exact(c).then_some(Expr::Column(*c))).collect()
        }),
        Node::Filter { input, .. } | Node::Sort { input, .. } => passed(input, changed, db),
        Node::Project { exprs, input } => passed(input, changed, db).map(|from| plain(exprs, from)),
        Node::Aggregate { keys, aggs, input } => {
            // All rows of a group have the same key.
            passed(input, changed, db).map(|from| plain(keys, from).into_iter().chain(aggs.iter().map(|_| None)).collect())
        }
        Node::Window { partition, funcs, input, .. } => passed(input, changed, db).map(|from| {
            // A function sees its whole partition, so only what is the same in all of it can split the rows.
            let whole = from.into_iter().enumerate().map(|(i, c)| c.filter(|_| partition.contains(&i)));
            whole.chain(funcs.iter().map(|_| None)).collect()
        }),
        // Which rows are among the first depends on all the others.
        Node::Limit { input, .. } => passed(input, changed, db).map(|from| vec![None; from.len()]),
        Node::Union { inputs } => {
            let all: Vec<_> = inputs.iter().filter_map(|i| passed(i, changed, db)).collect();
            let first = all.first()?;
            Some((0..first.len()).map(|c| first[c].clone().filter(|_| all.iter().all(|a| a[c] == first[c]))).collect())
        }
        Node::Join { kind, on, left, right, .. } => {
            let (l, r) = (passed(left, changed, db), passed(right, changed, db));
            if l.is_none() && r.is_none() {
                return None;
            }
            // Columns that are equal in every pair, if both sides allow the same column there.
            let equal = |a: usize, b: usize| match (&l, &r) {
                (Some(l), Some(r)) => l[a].clone().filter(|_| l[a] == r[b]),
                (Some(l), None) => l[a].clone(),
                (None, r) => r.as_ref().and_then(|r| r[b].clone()),
            };
            let (wide, wide_right) = (jssdb_jqir::node_width(left), jssdb_jqir::node_width(right));
            let of_left = |a: usize| {
                let alone = if r.is_none() { l.as_ref().and_then(|l| l[a].clone()) } else { None };
                alone.or_else(|| on.iter().filter(|p| p.0 == a).find_map(|p| equal(p.0, p.1)))
            };
            let of_right = |b: usize| {
                // The right side of a left join also has rows with NULL that belong to left rows.
                if *kind != JoinKind::Inner {
                    return None;
                }
                let alone = if l.is_none() { r.as_ref().and_then(|r| r[b].clone()) } else { None };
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

/// The values of expressions over some rows of a table.
fn computed(t: &Table, exprs: &[Expr], rows: &Range<usize>) -> Result<Table> {
    let mut used = BTreeSet::new();
    exprs.iter().for_each(|e| for_each_column(e, &mut |c| _ = used.insert(c)));
    let used: Vec<usize> = used.into_iter().collect();
    let fields = used.iter().map(|c| t.schema().fields[*c].clone()).collect();
    let piece = Table::new(Schema::new(fields), t.read_rows(&used, std::slice::from_ref(rows))?)?;
    let mut places = vec![Expr::Column(0); t.columns().len()];
    used.iter().enumerate().for_each(|(i, c)| places[*c] = Expr::Column(i));
    database::each_row(piece, exprs.iter().map(|e| substitute(e, &places)).collect())
}

/// The columns, if the expressions are nothing else.
fn columns_of(exprs: &[Expr]) -> Option<Vec<usize>> {
    exprs.iter().map(|e| if let Expr::Column(c) = e { Some(*c) } else { None }).collect()
}

const AT_ONCE: usize = 1 << 16;

/// Apply `f` to the values of expressions, some thousand rows at a time, and say where these begin.
fn in_pieces<R: Send>(t: &Table, exprs: &[Expr], f: impl Fn(Table, usize) -> Result<R> + Sync) -> Result<Vec<R>> {
    let all = (0..t.rows()).step_by(AT_ONCE).map(|from| from..t.rows().min(from + AT_ONCE));
    parallel::map(all, parallel::available(), |rows| f(computed(t, exprs, &rows)?, rows.start)).into_iter().collect()
}

/// What `keys` says of the values of these expressions.
fn keys_of(t: &Table, exprs: &[Expr]) -> Result<HashSet<Vec<Part>>> {
    if let Some(columns) = columns_of(exprs) {
        return keys(t, &columns);
    }
    let all: Vec<usize> = (0..exprs.len()).collect();
    Ok(in_pieces(t, exprs, |piece, _| keys(&piece, &all))?.into_iter().flatten().collect())
}

/// The rows for which the values of these expressions are in `wanted`.
fn rows_where(t: &Table, exprs: &[Expr], wanted: &HashSet<Vec<Part>>) -> Result<Vec<Range<usize>>> {
    if let Some(columns) = columns_of(exprs) {
        return rows_with(t, &columns, wanted);
    }
    let all: Vec<usize> = (0..exprs.len()).collect();
    let found = in_pieces(t, exprs, |piece, from| {
        Ok(rows_with(&piece, &all, wanted)?.into_iter().map(|r| r.start + from..r.end + from).collect::<Vec<_>>())
    })?;
    Ok(found.into_iter().flatten().collect())
}

/// What has to be computed of a table that follows others.
pub struct Affected {
    /// The rows that are no longer sure.
    pub places: Vec<Range<usize>>,
    passes: Vec<Pass>,
}

/// Some of the rows that are no longer sure.
struct Pass {
    /// The tables whose changes it deals with.
    changed: Vec<String>,
    /// All that is needed to compute them anew.
    input: Database,
    /// Columns of the table, and the values in them that rows from `input` count for.
    key: Vec<usize>,
    /// Where they are in the query.
    places: Vec<usize>,
    wanted: HashSet<Vec<Part>>,
}

impl Pass {
    /// Leave out what does not count of the other tables, too. What holds for a changed table holds for each one: the rows
    /// that count need only those rows of it that have the same values, in as many columns of the key as come from it.
    fn leave_out(&mut self, root: &Node, db: &Database) -> Option<()> {
        let mut tables = BTreeSet::new();
        root.each_scan(&mut |t, _| _ = tables.insert(t));
        for name in tables.into_iter().filter(|t| !self.changed.iter().any(|c| c == t)).collect::<Vec<_>>() {
            let from = passed(root, name, db)?;
            let of: Vec<(usize, Expr)> = self.places.iter().enumerate().filter_map(|(i, at)| Some((i, from[*at].clone()?))).collect();
            if of.is_empty() {
                continue;
            }
            let wanted = self.wanted.iter().map(|k| of.iter().map(|(i, _)| k[*i].clone()).collect()).collect();
            let t = db.table(name)?;
            let rows = rows_where(t, &of.into_iter().map(|o| o.1).collect::<Vec<_>>(), &wanted).ok()?;
            if rows.iter().map(Range::len).sum::<usize>() <= t.rows() / 2 {
                self.input.insert(name, t.select(&rows).ok()?);
            }
        }
        Some(())
    }
}

impl Affected {
    /// The rows that take the place of those in `places`, where `compute` runs the query.
    pub fn rows(&self, compute: impl Fn(&Database) -> std::result::Result<Table, String>) -> std::result::Result<Table, String> {
        let mut all: Option<Table> = None;
        for (i, pass) in self.passes.iter().enumerate() {
            let t = compute(&pass.input)?;
            let mut counted = rows_with(&t, &pass.key, &pass.wanted).map_err(|e| e.to_string())?;
            for before in &self.passes[..i] {
                // That pass has them already.
                let known = rows_with(&t, &before.key, &before.wanted).map_err(|e| e.to_string())?;
                let known: HashSet<usize> = known.into_iter().flatten().collect();
                counted = ranges(counted.into_iter().flatten().filter(|r| !known.contains(r)));
            }
            let some = t.select(&counted).map_err(|e| e.to_string())?;
            match &mut all {
                Some(all) => all.append(&some).map_err(|e| e.to_string())?,
                None => all = Some(some),
            }
        }
        all.ok_or_else(|| "nichts zu berechnen".into())
    }
}

/// How the table `old`, filled by `sql` with `columns`, can follow the changes of the tables it reads.
/// `None` if that is not possible or not worth it, or if a table cannot be read, which computing
/// everything will then report. Only the first `may_split`
/// columns of `old` may be its key, and at most `most` of its rows may be concerned.
///
/// If one key fits to all changed tables, one pass computes what its values need. Otherwise the tables can be
/// thought of as changing one after the other. Each change concerns only rows with certain values in a key of its
/// own, so a row that is in none of these sets is as before. The others are computed from the present tables, set by set.
pub fn affected(sql: &str, columns: &[String], old: &Table, may_split: usize, deltas: &HashMap<&str, &Delta>, db: &Database, most: usize) -> Option<Affected> {
    if deltas.is_empty() || database::adds_floats(sql, db) {
        return None;
    }
    let root = database::plan(sql, db).ok()?;
    let fields = database::output(sql, db).ok()?;
    let mut from: Vec<(&str, &Delta, Vec<Option<Expr>>)> = deltas.iter().map(|(t, d)| Some((*t, *d, passed(&root, t, db)?))).collect::<Option<_>>()?;
    from.sort_unstable_by_key(|f| f.0);
    // Where a column of the table is in the query, if it can be in a key.
    let mut places = Vec::new();
    for (at, name) in columns.iter().enumerate() {
        // Some only say which row counts, and are not stored.
        let Some(own) = old.schema().index_of(name) else { continue };
        let (field, comes) = (&old.schema().fields[own], fields.get(at)?);
        // Otherwise the value is converted on its way.
        if own < may_split && field.ty != DataType::Float64 && comes.ty == field.ty && comes.meaning == field.meaning {
            places.push((own, at));
        }
    }
    let common: Vec<_> = places.iter().copied().filter(|p| from.iter().all(|f| f.2[p.1].is_some())).collect();
    let mut passes = match pass(&from, &common, db) {
        Some((p, _)) => vec![p],
        None if from.len() == 1 => return None,
        None => {
            let mut scans: BTreeMap<&str, usize> = BTreeMap::new();
            root.each_scan(&mut |t, _| *scans.entry(t).or_default() += db.table(t).map_or(0, Table::rows));
            let all: usize = scans.values().sum();
            let (mut passes, mut read) = (Vec::new(), 0);
            for f in &from {
                let own: Vec<_> = places.iter().copied().filter(|p| f.2[p.1].is_some()).collect();
                let (p, needed) = pass(std::slice::from_ref(f), &own, db)?;
                read += all - scans.get(f.0)? + needed;
                // Each pass reads the other tables as a whole.
                if read > all.saturating_mul(2) {
                    return None;
                }
                passes.push(p);
            }
            passes
        }
    };
    let mut gone = BTreeSet::new();
    for p in &passes {
        gone.extend(rows_with(old, &p.key, &p.wanted).ok()?.into_iter().flatten().take(most + 1));
    }
    if gone.len() > most {
        return None;
    }
    passes.iter_mut().try_for_each(|p| p.leave_out(&root, db))?;
    Some(Affected { places: ranges(gone), passes })
}

/// What these changed tables demand, if the key consists of these columns, and how many rows of them it needs. `None` if
/// it is faster to compute everything.
fn pass(from: &[(&str, &Delta, Vec<Option<Expr>>)], key: &[(usize, usize)], db: &Database) -> Option<(Pass, usize)> {
    if key.is_empty() {
        return None;
    }
    let of = |f: &(&str, &Delta, Vec<Option<Expr>>)| key.iter().map(|k| f.2[k.1].clone()).collect::<Option<Vec<Expr>>>();
    let mut wanted = HashSet::new();
    for f in from {
        wanted.extend(keys_of(&f.1.removed, &of(f)?).ok()?);
        wanted.extend(keys_of(&f.1.added, &of(f)?).ok()?);
    }
    let mut input = db.clone();
    let (mut all, mut needed) = (0, 0);
    let mut found = Vec::new();
    for f in from {
        let t = db.table(f.0)?;
        let rows = rows_where(t, &of(f)?, &wanted).ok()?;
        all += t.rows();
        needed += rows.iter().map(Range::len).sum::<usize>();
        found.push((f.0, t, rows));
    }
    if needed > all / 2 {
        return None;
    }
    for (name, t, rows) in found {
        input.insert(name, t.select(&rows).ok()?);
    }
    let changed = from.iter().map(|f| f.0.to_string()).collect();
    Some((Pass { changed, input, key: key.iter().map(|k| k.0).collect(), places: key.iter().map(|k| k.1).collect(), wanted }, needed))
}
