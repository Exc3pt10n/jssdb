//! Cardinality estimates and the plan features derived from them.
//!
//! Scans, filters and projections run on the row sample, which handles any
//! predicate and correlated columns. Above joins and aggregates no sample is
//! left, and textbook formulas over distinct counts and ranges take over.

use crate::cost::PlanFeatures;
use crate::expr::{children, column_op_literal, conjuncts, eval, for_each_column, size};
use crate::mix;
use crate::stats::{Statistics, TableStatistics, distinct_estimate};
use jssdb_jqir::{JoinKind, ArithOp, CmpOp, Expr, FrameFunc, Node, TextFn, ValidatedPlan, WindowFunc};
use jssdb_types::Value;
use std::collections::BTreeMap;

/// Expression nodes evaluated on samples per plan, which bounds planning time.
const SAMPLE_WORK: usize = 4_000_000;
/// Assumed size of a table without statistics.
const UNKNOWN_ROWS: f64 = 1000.0;
/// The vectorized backend keeps only the best rows up to this limit.
const TOP_N: f64 = 10_000.0;

/// Name of the only column of a relation that a semi join uses to drop rows that a join
/// further up would drop anyway. See `reduce.rs`.
pub(crate) const REDUCED: &str = "reduced";

/// How a plan uses one base-table column.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnUse {
    pub table: String,
    pub column: u32,
    /// Compared with a literal in a conjunct of a filter.
    pub filtered: bool,
    /// Alone forms a grouping key.
    pub grouped: bool,
    pub joined: bool,
    pub dictionary: bool,
    /// Fraction of rows matching those conjuncts that zone maps can use; else 1.
    pub selectivity: f64,
    /// Fraction of zones these conjuncts leave to read in the current layout.
    pub read_fraction: f64,
    /// This column's part of all bytes the plan reads.
    pub share: f64,
}

#[derive(Clone, Debug)]
pub struct Estimate {
    /// Rows the plan returns.
    pub rows: f64,
    pub features: PlanFeatures,
    pub uses: Vec<ColumnUse>,
    /// Same for plans that differ only in output names, literal values, order of
    /// commutative operands, and small changes of size. It changes when sizes
    /// change several-fold or a column is dictionary-encoded, so that what was
    /// learned for the old situation is not applied to the new one.
    pub fingerprint: u64,
    /// False if a table had no statistics.
    pub complete: bool,
}

/// `max(a / b, b / a)` with both counts raised to at least one; 1 is perfect.
pub fn q_error(estimated: f64, actual: f64) -> f64 {
    let (a, b) = (estimated.max(1.0), actual.max(1.0));
    (a / b).max(b / a)
}

pub fn estimate(plan: &ValidatedPlan, stats: &Statistics) -> Estimate {
    run(plan, Estimator::new(stats, &plan.plan().tables))
}

/// The work of a backend that reads every zone, even those that cannot match.
pub fn unpruned_features(plan: &ValidatedPlan, stats: &Statistics) -> PlanFeatures {
    run(plan, Estimator { prunes: false, ..Estimator::new(stats, &plan.plan().tables) }).features
}

fn run(plan: &ValidatedPlan, mut est: Estimator) -> Estimate {
    let root = est.walk(plan.root());
    est.touch_all(&root);
    let f = &mut est.features;
    f.output_rows = root.rows;
    f.output_bytes = root.rows * root.cols.iter().map(|c| c.bytes).sum::<f64>();
    let bytes = |s: &Scan, c: usize| s.rows * s.read * s.stats.map_or(8.0, |t| t.columns[c].bytes_per_row);
    for s in &est.scans {
        f.rows_scanned += s.rows * s.read;
        f.bytes_scanned += s.used.keys().map(|c| bytes(s, *c)).sum::<f64>();
    }
    f.selectivity = if f.rows_scanned > 0.0 { (root.rows / f.rows_scanned).min(1.0) } else { 1.0 };
    let total = f.bytes_scanned;
    let mut fingerprint = shape(plan.root());
    est.sizes.push(total);
    for s in &est.sizes {
        fingerprint = mix(fingerprint ^ ((s + 1.0).log2() / 3.0) as u64);
    }
    let mut uses = Vec::new();
    for s in &est.scans {
        for (c, u) in &s.used {
            let dictionary = s.stats.is_some_and(|t| t.columns[*c].dictionary);
            fingerprint = mix(fingerprint ^ u64::from(dictionary));
            uses.push(ColumnUse {
                table: s.table.clone(),
                column: *c as u32,
                dictionary,
                share: if total > 0.0 { (bytes(s, *c) / total).min(1.0) } else { 0.0 },
                ..u.clone()
            });
        }
    }
    Estimate { rows: root.rows, features: est.features, uses, fingerprint, complete: est.complete }
}

struct Scan<'s> {
    table: String,
    stats: Option<&'s TableStatistics>,
    rows: f64,
    read: f64,
    used: BTreeMap<usize, ColumnUse>,
}

#[derive(Clone)]
struct Col {
    /// Index into `Estimator::scans`, and the table column.
    origin: Option<(usize, usize)>,
    distinct: f64,
    /// Distinct values before any filter. A join partner that survives a filter on
    /// its other columns still matches only its own share of the key domain.
    domain: f64,
    /// The values left by a semi join that only anticipates another join. All keys of that
    /// one's other side are among them.
    within: Option<f64>,
    null_fraction: f64,
    /// Numeric range, not finite if unknown.
    lo: f64,
    hi: f64,
    bytes: f64,
    /// Whether a sample, if there is one, has its values.
    sampled: bool,
}

/// What is known about one intermediate result.
pub(crate) struct Rel {
    pub rows: f64,
    cols: Vec<Col>,
    sample: Option<Vec<Vec<Value>>>,
    /// The sample is the whole relation.
    full: bool,
    /// Set while zone maps of this scan still apply to filters above.
    scan: Option<usize>,
}

pub(crate) struct Estimator<'s> {
    stats: &'s Statistics,
    /// The plan's schema dependencies.
    tables: &'s [(String, u64)],
    scans: Vec<Scan<'s>>,
    features: PlanFeatures,
    sizes: Vec<f64>,
    work: usize,
    prunes: bool,
    pub complete: bool,
}

fn number(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Int64(i)) => *i as f64,
        Some(Value::Float64(f)) => *f,
        _ => f64::NAN,
    }
}

fn sort_work(rows: f64, keep: f64) -> f64 {
    rows * (keep.min(rows) + 1.0).log2()
}

impl<'s> Estimator<'s> {
    pub fn new(stats: &'s Statistics, tables: &'s [(String, u64)]) -> Self {
        Estimator {
            stats,
            tables,
            scans: vec![],
            features: PlanFeatures::default(),
            sizes: vec![],
            work: SAMPLE_WORK,
            prunes: true,
            complete: true,
        }
    }

    /// Do the values of a key lie so close that an array can serve as its index?
    pub fn dense(&self, rel: &Rel, c: usize) -> bool {
        let c = &rel.cols[c];
        let number = c.origin.is_some_and(|(s, i)| self.scans[s].stats.is_some_and(|t| matches!(t.columns[i].min, Some(Value::Int64(_)))));
        number && c.hi - c.lo <= 4.0 * rel.rows
    }

    fn walk(&mut self, node: &Node) -> Rel {
        let inputs = match node {
            Node::Scan { .. } => vec![],
            Node::Join { left, right, .. } => vec![self.walk(left), self.walk(right)],
            Node::Union { inputs } => inputs.iter().map(|n| self.walk(n)).collect(),
            Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
            | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => vec![self.walk(input)],
        };
        self.derive(node, inputs)
    }

    /// Describe `node`'s output given its inputs' descriptions.
    pub fn derive(&mut self, node: &Node, mut inputs: Vec<Rel>) -> Rel {
        self.features.operators += 1.0;
        if let Node::Union { .. } = node {
            let rel = self.union(inputs);
            self.sizes.push(rel.rows);
            return rel;
        }
        let second = if inputs.len() > 1 { inputs.pop() } else { None };
        let rel = match (node, inputs.pop(), second) {
            (Node::Scan { table, columns }, ..) => self.scan(table, columns),
            (Node::Filter { predicate, .. }, Some(r), _) => self.filter(predicate, r),
            (Node::Project { exprs, .. }, Some(r), _) => {
                let (cols, sample) = self.project(exprs, &r);
                Rel { cols, sample, scan: None, ..r }
            }
            (Node::Aggregate { keys, aggs, .. }, Some(r), _) => {
                aggs.iter().flat_map(|a| a.args()).for_each(|e| self.reads(e, &r));
                self.features.aggregate_rows += r.rows * aggs.len().max(1) as f64;
                if !keys.is_empty() {
                    self.features.grouped_rows += r.rows;
                }
                self.aggregate(keys, aggs.len(), &r)
            }
            (Node::Join { kind, on, condition, right, .. }, Some(l), Some(r)) => {
                if let Some(c) = condition {
                    // Judged by the number of probes, not of pairs.
                    self.features.expression_rows += l.rows * size(c) as f64;
                    for_each_column(c, &mut |i| {
                        let n = l.cols.len();
                        if i < n { self.touch(&l, i) } else { self.touch(&r, i - n) };
                    });
                }
                let reduces = matches!(&**right, Node::Project { exprs, .. } if exprs.len() == 1 && exprs[0].0 == REDUCED);
                self.join(*kind, on, reduces, l, r)
            }
            (Node::Window { partition, funcs, .. }, Some(mut r), _) => {
                self.touch_all(&r);
                self.features.sort_work += sort_work(r.rows, r.rows);
                self.features.aggregate_rows += r.rows * funcs.len() as f64;
                let parts = partition.iter().map(|c| r.cols[*c].distinct.max(1.0)).product::<f64>().min(r.rows);
                for w in funcs {
                    let new = |distinct: f64| Col {
                        origin: None,
                        distinct,
                        domain: distinct,
                        within: None,
                        null_fraction: 0.0,
                        lo: f64::NAN,
                        hi: f64::NAN,
                        bytes: 8.0,
                        sampled: false,
                    };
                    let col = match (w.func, w.arg) {
                        (WindowFunc::Lag(_) | WindowFunc::Lead(_) | WindowFunc::Framed(FrameFunc::First(_) | FrameFunc::Last(_) | FrameFunc::Nth(_), _), Some(c)) => Col { origin: None, ..r.cols[c].clone() },
                        (WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank, _) => {
                            new(if parts > 0.0 { r.rows / parts } else { 0.0 })
                        }
                        // As if each text had the same share.
                        (WindowFunc::Collect, Some(c)) => Col { null_fraction: 1.0 - parts / r.rows.max(1.0), bytes: r.cols[c].bytes * r.rows / parts.max(1.0), ..new(parts) },
                        _ => new(r.rows),
                    };
                    r.cols.push(col);
                }
                // The sample has no values for the new columns.
                Rel { sample: None, scan: None, full: false, ..r }
            }
            (Node::Sort { .. }, Some(r), _) => {
                self.touch_all(&r);
                self.features.sort_work += sort_work(r.rows, r.rows);
                Rel { scan: None, ..r }
            }
            (Node::Limit { count, skip, .. }, Some(r), _) => {
                let (count, skip) = (*count as f64, *skip as f64);
                if count + skip <= TOP_N {
                    self.features.sort_work += sort_work(r.rows, count + skip) - sort_work(r.rows, r.rows);
                }
                let left = (r.rows - skip).max(0.0);
                resized(r, count.min(left), None, false)
            }
            _ => unreachable!("every other node has inputs"),
        };
        self.sizes.push(rel.rows);
        rel
    }

    /// All inputs are read as a whole. No sample is left, since those of the inputs stand
    /// for different numbers of rows.
    fn union(&mut self, inputs: Vec<Rel>) -> Rel {
        inputs.iter().for_each(|r| self.touch_all(r));
        let rows: f64 = inputs.iter().map(|r| r.rows).sum();
        let mean = |c: usize, f: fn(&Col) -> f64| {
            let total: f64 = inputs.iter().map(|r| f(&r.cols[c]) * r.rows).sum();
            if rows > 0.0 { total / rows } else { 0.0 }
        };
        // Inputs mostly draw on the same values, unless their ranges are known to differ.
        let distinct = |c: usize, f: fn(&Col) -> f64| {
            let mut all: Vec<&Col> = inputs.iter().map(|r| &r.cols[c]).collect();
            all.sort_by(|a, b| a.lo.total_cmp(&b.lo));
            let largest = all.iter().map(|c| f(c)).fold(0.0, f64::max);
            let apart = all.windows(2).all(|w| w[0].hi < w[1].lo);
            if apart { all.iter().map(|c| f(c)).sum() } else { largest }
        };
        // A bound that is unknown for one input is unknown for all.
        let bound = |c: usize, f: fn(&Col) -> f64, g: fn(f64, f64) -> f64| {
            let all = inputs.iter().map(|r| f(&r.cols[c]));
            all.reduce(|a, b| if a.is_nan() || b.is_nan() { f64::NAN } else { g(a, b) }).unwrap_or(f64::NAN)
        };
        let col = |c| Col {
            origin: None,
            distinct: distinct(c, |c| c.distinct),
            domain: distinct(c, |c| c.domain),
            within: None,
            null_fraction: mean(c, |c| c.null_fraction),
            lo: bound(c, |c| c.lo, f64::min),
            hi: bound(c, |c| c.hi, f64::max),
            bytes: mean(c, |c| c.bytes),
            sampled: false,
        };
        let cols = (0..inputs.first().map_or(0, |r| r.cols.len())).map(col).collect();
        Rel { rows, cols, sample: None, full: false, scan: None }
    }

    fn scan(&mut self, table: &str, columns: &[usize]) -> Rel {
        // Statistics of a table since replaced by one of another shape are useless.
        let current = |t: &&TableStatistics| {
            self.tables.iter().any(|(n, f)| n == table && *f == t.schema_fingerprint)
        };
        let stats = self.stats.table(table).filter(current);
        self.complete &= stats.is_some();
        let rows = stats.map_or(UNKNOWN_ROWS, |t| t.rows as f64);
        let id = self.scans.len();
        self.scans.push(Scan { table: table.into(), stats, rows, read: 1.0, used: BTreeMap::new() });
        let col = |c: &usize| {
            let origin = Some((id, *c));
            match stats.map(|t| &t.columns[*c]) {
                Some(s) => Col {
                    origin,
                    distinct: s.distinct,
                    domain: s.distinct,
                    within: None,
                    null_fraction: s.null_fraction,
                    lo: number(s.min.as_ref()),
                    hi: number(s.max.as_ref()),
                    bytes: s.bytes_per_row,
                    sampled: s.known,
                },
                None => Col { origin, ..unknown(rows) },
            }
        };
        let pick = |r: &Vec<Value>| columns.iter().map(|c| r[*c].clone()).collect();
        Rel {
            rows,
            cols: columns.iter().map(col).collect(),
            sample: stats.map(|t| t.sample.iter().map(pick).collect()),
            full: stats.is_some_and(|t| t.sample.len() == t.rows),
            scan: stats.map(|_| id),
        }
    }

    /// Record that the plan reads output column `c` of `rel`.
    fn touch(&mut self, rel: &Rel, c: usize) -> Option<&mut ColumnUse> {
        let (scan, column) = rel.cols[c].origin?;
        Some(self.scans[scan].used.entry(column).or_insert_with(|| ColumnUse {
            table: String::new(),
            column: 0,
            filtered: false,
            grouped: false,
            joined: false,
            dictionary: false,
            selectivity: 1.0,
            read_fraction: 1.0,
            share: 0.0,
        }))
    }

    fn touch_all(&mut self, rel: &Rel) {
        for c in 0..rel.cols.len() {
            self.touch(rel, c);
        }
    }

    fn reads(&mut self, e: &Expr, rel: &Rel) {
        self.features.expression_rows += rel.rows * size(e) as f64;
        for_each_column(e, &mut |c| {
            self.touch(rel, c);
        });
    }

    fn may_sample(&mut self, rel: &Rel, e: &Expr) -> bool {
        let work = rel.sample.as_ref().map_or(0, Vec::len) * size(e);
        let ok = rel.sample.is_some() && work <= self.work && is_sampled(e, rel);
        if ok {
            self.work -= work;
        }
        ok
    }

    fn filter(&mut self, p: &Expr, mut rel: Rel) -> Rel {
        let input_rows = rel.rows;
        let mut parts = Vec::new();
        conjuncts(p, &mut parts);
        // The backend prunes only below predicates free of any arithmetic.
        let scan = rel.scan.filter(|_| self.prunes && !has_arithmetic(p));
        for part in parts {
            let Some((c, op, v)) = column_op_literal(part).filter(|(.., v)| !v.is_null()) else { continue };
            let prunable = scan.map(|s| (s, self.selectivity(part, &rel)));
            let Some(u) = self.touch(&rel, c) else { continue };
            u.filtered = true;
            let Some((s, selectivity)) = prunable else { continue };
            let Some((_, column)) = rel.cols[c].origin else { continue };
            let read = self.scans[s].stats.map_or(1.0, |t| t.columns[column].zones_read(op, v));
            let u = self.touch(&rel, c).expect("found above");
            u.selectivity = u.selectivity.min(selectivity);
            u.read_fraction = u.read_fraction.min(read);
            self.scans[s].read = self.scans[s].read.min(read);
        }
        // Rows of skipped zones cost nothing and cannot pass.
        let read = scan.map_or(f64::INFINITY, |s| self.scans[s].rows * self.scans[s].read);
        rel.rows = input_rows.min(read);
        self.reads(p, &rel);
        rel.rows = input_rows;
        let selectivity = self.selectivity(p, &rel);
        let selectivity = selectivity.min(read / input_rows.max(1.0));
        let sampled = self.may_sample(&rel, p);
        let pass = |r: &Vec<Value>| matches!(eval(p, r), Some(Value::Bool(true)));
        let sample = rel.sample.take().filter(|_| sampled);
        let full = rel.full && sampled;
        let sample = sample.map(|s| s.into_iter().filter(pass).collect::<Vec<_>>());
        // Nothing can be learned from an empty sample unless it is complete.
        let sample = sample.filter(|s| full || !s.is_empty());
        Rel { scan, ..resized(rel, f64::INFINITY, sample, full) }.scaled(selectivity)
    }

    /// Estimated fraction of rows for which `e` is true.
    fn selectivity(&mut self, e: &Expr, rel: &Rel) -> f64 {
        let guess = guess(e, rel);
        if !self.may_sample(rel, e) {
            return guess;
        }
        let sample = rel.sample.as_ref().expect("checked");
        let hits = sample.iter().filter(|r| matches!(eval(e, r), Some(Value::Bool(true)))).count() as f64;
        let n = sample.len() as f64;
        if rel.full {
            return hits / n.max(1.0);
        }
        let smoothed = (hits + 0.5) / (n + 1.0);
        if hits == 0.0 { smoothed.min(guess) } else { smoothed }
    }

    fn project(&mut self, exprs: &[(String, Expr)], rel: &Rel) -> (Vec<Col>, Option<Vec<Vec<Value>>>) {
        let mut keep = rel.sample.is_some();
        for (_, e) in exprs {
            if !matches!(e, Expr::Column(_)) {
                self.reads(e, rel);
            }
            keep &= !is_sampled(e, rel) || self.may_sample(rel, e);
        }
        let row = |r: &Vec<Value>| exprs.iter().map(|(_, e)| eval(e, r).unwrap_or(Value::Null)).collect();
        let sample: Option<Vec<Vec<Value>>> =
            rel.sample.as_ref().filter(|_| keep).map(|s| s.iter().map(row).collect());
        let col = |(i, (_, e)): (usize, &(String, Expr))| {
            if let Expr::Column(c) = e {
                return rel.cols[*c].clone();
            }
            let mut refs = 1.0;
            for_each_column(e, &mut |c| refs *= rel.cols[c].distinct.max(1.0) + 1.0);
            let mut col = Col { distinct: rel.rows.min(refs), sampled: is_sampled(e, rel), ..unknown(rel.rows) };
            if let Some(s) = sample.as_ref().filter(|_| col.sampled) {
                let live: Vec<_> = s.iter().map(|r| &r[i..=i]).filter(|v| !v[0].is_null()).collect();
                col.null_fraction = 1.0 - live.len() as f64 / s.len().max(1) as f64;
                col.distinct = distinct_estimate(live, rel.rows).min(col.distinct);
            }
            col.domain = col.distinct;
            col
        };
        (exprs.iter().enumerate().map(col).collect(), sample)
    }

    fn aggregate(&mut self, keys: &[(String, Expr)], aggs: usize, rel: &Rel) -> Rel {
        if let [(_, Expr::Column(c))] = keys
            && let Some(u) = self.touch(rel, *c)
        {
            u.grouped = true;
        }
        for (_, e) in keys {
            for_each_column(e, &mut |c| {
                self.touch(rel, c);
            });
        }
        let (mut cols, sample) = self.project(keys, rel);
        // NULL forms a group of its own.
        let per_key = |c: &Col| c.distinct + f64::from(u8::from(c.null_fraction > 0.0));
        let product = cols.iter().map(per_key).product::<f64>().min(rel.rows);
        let groups = match sample {
            _ if keys.is_empty() => 1.0,
            Some(s) if (keys.len() > 1 || rel.full) && cols.iter().all(|c| c.sampled) => {
                let seen = distinct_estimate(s.iter().map(Vec::as_slice).collect(), rel.rows);
                let largest = cols.iter().map(per_key).fold(0.0, f64::max).min(product);
                if rel.full { seen } else { seen.clamp(largest, product) }
            }
            _ => product,
        };
        self.features.groups += groups;
        cols.extend(std::iter::repeat_n(unknown(groups), aggs));
        let base = Rel { rows: groups, cols, sample: None, full: false, scan: None };
        resized(base, groups, None, false)
    }

    fn join(&mut self, kind: JoinKind, on: &[(usize, usize)], reduces: bool, mut l: Rel, mut r: Rel) -> Rel {
        let mut factors = Vec::new();
        // At most this part of the left rows can have a match.
        let mut most = 1.0f64;
        for (a, b) in on {
            for (rel, c) in [(&l, *a), (&r, *b)] {
                if let Some(u) = self.touch(rel, c) {
                    u.joined = true;
                }
            }
            let (x, y) = (&l.cols[*a], &r.cols[*b]);
            let live = (1.0 - x.null_fraction) * (1.0 - y.null_fraction);
            let domain = x.within.or(y.within).unwrap_or(x.domain.max(y.domain)).max(1.0);
            factors.push(live / domain);
            most = most.min(live * y.distinct / domain);
        }
        // Several keys are usually correlated: each further one counts less.
        factors.sort_unstable_by(f64::total_cmp);
        let damped = factors.iter().enumerate().map(|(i, f)| f.powf(0.5f64.powi(i as i32)));
        let rows = l.rows * r.rows * damped.product::<f64>().min(1.0);
        // Chance that a left row has a match, if the matches are spread evenly.
        let hit = if l.rows > 0.0 { (rows / l.rows).min(most) } else { 0.0 };
        self.features.probe_rows += l.rows;
        self.features.build_rows += r.rows;
        let rows = match kind {
            JoinKind::Inner => rows,
            JoinKind::Left => rows.max(l.rows),
            JoinKind::Semi => l.rows * hit,
            JoinKind::Anti => l.rows * (1.0 - hit),
        };
        self.features.join_output_rows += rows;
        for (a, b) in on {
            let domain = l.cols[*a].domain.max(r.cols[*b].domain);
            l.cols[*a].within = reduces.then_some(domain * hit);
            r.cols[*b].within = None;
        }
        match kind {
            JoinKind::Inner => {}
            JoinKind::Left => r.cols.iter_mut().for_each(|c| c.null_fraction = 1.0 - (1.0 - c.null_fraction) * hit),
            JoinKind::Semi | JoinKind::Anti => r.cols.clear(),
        }
        let cols = l.cols.into_iter().chain(r.cols).collect();
        resized(Rel { rows, cols, sample: None, full: false, scan: None }, rows, None, false)
    }
}

fn unknown(rows: f64) -> Col {
    Col { origin: None, distinct: rows, domain: rows, within: None, null_fraction: 0.0, lo: f64::NAN, hi: f64::NAN, bytes: 8.0, sampled: false }
}

/// Cap the row count at `rows`, and distinct counts with it.
fn resized(mut rel: Rel, rows: f64, sample: Option<Vec<Vec<Value>>>, full: bool) -> Rel {
    rel.rows = rel.rows.min(rows);
    rel.cols.iter_mut().for_each(|c| c.distinct = c.distinct.min(rel.rows));
    Rel { sample, full, ..rel }
}

impl Rel {
    /// The same without the sample, which is slow to copy.
    pub fn without_sample(&self) -> Rel {
        Rel { rows: self.rows, cols: self.cols.clone(), sample: None, full: false, scan: self.scan }
    }

    /// The part of all values of a column that is left.
    pub fn keys_kept(&self, c: usize) -> f64 {
        self.cols[c].distinct / self.cols[c].domain.max(1.0)
    }

    /// Keep a random fraction of the rows.
    fn scaled(mut self, fraction: f64) -> Rel {
        for c in self.cols.iter_mut().filter(|c| c.distinct > 0.0) {
            // Chance that at least one of a value's rows survives.
            let survives = 1.0 - (1.0 - fraction).powf(self.rows / c.distinct);
            c.distinct = (c.distinct * survives).min(self.rows * fraction);
        }
        self.rows *= fraction;
        self
    }
}

/// Whether the sample of `rel`, if there is one, has all columns that `e` reads.
fn is_sampled(e: &Expr, rel: &Rel) -> bool {
    let mut all = true;
    for_each_column(e, &mut |c| all &= rel.cols[c].sampled);
    all
}

pub(crate) fn has_arithmetic(e: &Expr) -> bool {
    matches!(e, Expr::Arith(..)) || children(e).into_iter().any(has_arithmetic)
}

/// Selectivity without a sample, assuming independence and uniform values.
fn guess(e: &Expr, rel: &Rel) -> f64 {
    let equal = |a: &Expr, b: &Expr| {
        let info = |e: &Expr| match e {
            Expr::Column(c) => (rel.cols[*c].distinct.max(1.0), 1.0 - rel.cols[*c].null_fraction),
            Expr::Literal(..) => (1.0, 1.0),
            _ => (10.0, 1.0),
        };
        let ((da, la), (db, lb)) = (info(a), info(b));
        (la * lb / da.max(db), la * lb)
    };
    let p = match e {
        Expr::Literal(_, v) => f64::from(u8::from(matches!(v, Value::Bool(true)))),
        Expr::And(a, b) => guess(a, rel) * guess(b, rel),
        Expr::Or(a, b) => {
            let (a, b) = (guess(a, rel), guess(b, rel));
            a + b - a * b
        }
        Expr::Not(a) => 1.0 - guess(a, rel),
        Expr::IsNull(a) => match **a {
            Expr::Column(c) => rel.cols[c].null_fraction,
            _ => 0.1,
        },
        Expr::Compare(_, a, b) if [a, b].iter().any(|e| matches!(&***e, Expr::Literal(_, Value::Null))) => 0.0,
        Expr::Compare(op, a, b) => {
            let (eq, live) = equal(a, b);
            let range = column_op_literal(e).and_then(|(c, op, v)| {
                let (lo, hi, v) = (rel.cols[c].lo, rel.cols[c].hi, number(Some(v)));
                let below = (v - lo) / (hi - lo);
                let outside = v < lo || v > hi;
                if lo.is_finite() && hi.is_finite() && outside && op == CmpOp::Eq {
                    return Some(0.0);
                }
                let below = below.is_finite().then(|| below.clamp(0.0, 1.0))?;
                match op {
                    CmpOp::Lt | CmpOp::Le => Some(below * live),
                    CmpOp::Gt | CmpOp::Ge => Some((1.0 - below) * live),
                    _ => None,
                }
            });
            range.unwrap_or(match op {
                CmpOp::Eq => eq,
                CmpOp::Ne => live - eq,
                _ => live / 3.0,
            })
        }
        Expr::Text(..) => 0.1,
        _ => 0.5,
    };
    if p.is_finite() { p.clamp(0.0, 1.0) } else { 0.5 }
}

fn hash(tag: u64, parts: &[u64]) -> u64 {
    parts.iter().fold(mix(tag), |h, p| mix(h ^ p))
}

fn hash_text(s: &str) -> u64 {
    s.bytes().fold(mix(s.len() as u64), |h, b| mix(h ^ u64::from(b)))
}

fn shape_expr(e: &Expr) -> u64 {
    let mut kids: Vec<u64> = children(e).into_iter().map(shape_expr).collect();
    let (tag, commutes) = match e {
        Expr::Column(i) => (hash(1, &[*i as u64]), false),
        Expr::Literal(t, v) => (hash(2, &[*t as u64, u64::from(v.is_null())]), false),
        Expr::Arith(op, ..) => (hash(3, &[*op as u64]), matches!(op, ArithOp::Add | ArithOp::Mul)),
        Expr::Compare(op, ..) => {
            let flip = matches!(op, CmpOp::Gt | CmpOp::Ge);
            if flip {
                kids.reverse();
            }
            let op = if flip { op.flip() } else { *op };
            (hash(4, &[op as u64]), matches!(op, CmpOp::Eq | CmpOp::Ne))
        }
        Expr::And(..) => (5, true),
        Expr::Or(..) => (6, true),
        Expr::Not(_) => (7, false),
        Expr::IsNull(_) => (8, false),
        Expr::ToF64(_) => (9, false),
        Expr::If(..) => (10, false),
        // Patterns are like literals.
        Expr::Text(f, _) => match f {
            TextFn::ByteLength => (11, false),
            TextFn::Like(_) => (12, false),
            TextFn::Lower => (16, false),
            TextFn::Upper => (17, false),
            TextFn::Replace(_) => (13, false),
            TextFn::Substring { .. } => (15, false),
            TextFn::Pad { .. } => (24, false),
        },
        Expr::Concat(..) => (21, false),
        Expr::ToText(..) => (22, false),
        Expr::FromText(..) => (23, false),
        Expr::Round(..) => (25, false),
        Expr::Call(f, _) => (hash(28, &[*f as u64]), false),
        Expr::Long(f, _) => (hash(27, &[f.kind().into(), f.number().unwrap_or(0).into()]), false),
        Expr::Zone(z, _) => (hash(26, &[hash_text(z.zone.name()), z.to_utc.into()]), false),
        Expr::DatePart(p, _) => (hash(14, &[*p as u64]), false),
    };
    if commutes {
        kids.sort_unstable();
    }
    hash(tag, &kids)
}

fn sort_keys(keys: &[jssdb_jqir::SortKey]) -> u64 {
    let key = |k: &jssdb_jqir::SortKey| {
        (k.column as u64) << 2 | u64::from(k.descending) << 1 | u64::from(k.nulls_first)
    };
    hash(19, &keys.iter().map(key).collect::<Vec<_>>())
}

fn shape(n: &Node) -> u64 {
    let exprs = |es: &[(String, Expr)]| hash(20, &es.iter().map(|(_, e)| shape_expr(e)).collect::<Vec<_>>());
    match n {
        Node::Scan { table, columns } => {
            let columns: Vec<u64> = columns.iter().map(|c| *c as u64).collect();
            hash(10, &[hash_text(table), hash(11, &columns)])
        }
        Node::Filter { predicate, input } => hash(12, &[shape_expr(predicate), shape(input)]),
        Node::Project { exprs: es, input } => hash(13, &[exprs(es), shape(input)]),
        Node::Aggregate { keys, aggs, input } => {
            let agg = |a: &jssdb_jqir::Aggregate| hash(u64::from(a.func.tag()), &[a.arg.as_ref().map_or(0, shape_expr), a.by.as_ref().map_or(0, shape_expr)]);
            let aggs: Vec<u64> = aggs.iter().map(agg).collect();
            hash(14, &[exprs(keys), hash(15, &aggs), shape(input)])
        }
        Node::Join { kind, on, condition, left, right } => {
            let on: Vec<u64> = on.iter().flat_map(|(a, b)| [*a as u64, *b as u64]).collect();
            let inner = hash(16, &[hash(17, &on), shape(left), shape(right)]);
            match kind {
                JoinKind::Inner => inner,
                kind => hash(22, &[*kind as u64, condition.as_ref().map_or(0, shape_expr), inner]),
            }
        }
        Node::Union { inputs } => hash(23, &inputs.iter().map(shape).collect::<Vec<_>>()),
        Node::Window { partition, order, funcs, input } => {
            let partition: Vec<u64> = partition.iter().map(|c| *c as u64).collect();
            let func = |w: &jssdb_jqir::Windowed| {
                let kind = match w.func {
                    WindowFunc::RowNumber => 0,
                    WindowFunc::Rank => 1,
                    WindowFunc::DenseRank => 2,
                    WindowFunc::Lag(_) => 3,
                    WindowFunc::Lead(_) => 4,
                    WindowFunc::Aggregate(f) => 8 + u64::from(f.tag()),
                    WindowFunc::Running(f) => 16 + u64::from(f.tag()),
                    WindowFunc::Framed(FrameFunc::Aggregate(f), _) => 32 + u64::from(f.tag()),
                    WindowFunc::Collect => 48,
                    WindowFunc::Framed(FrameFunc::First(_), _) => 5,
                    WindowFunc::Framed(FrameFunc::Last(_), _) => 6,
                    WindowFunc::Framed(FrameFunc::Nth(_), _) => 7,
                };
                hash(kind, &[w.arg.map_or(0, |c| c as u64 + 1)])
            };
            let funcs: Vec<u64> = funcs.iter().map(func).collect();
            hash(24, &[hash(25, &partition), sort_keys(order), hash(26, &funcs), shape(input)])
        }
        Node::Sort { keys, input } => hash(18, &[sort_keys(keys), shape(input)]),
        // The count matters only through the estimated size, like a literal.
        Node::Limit { input, .. } => hash(21, &[shape(input)]),
    }
}
