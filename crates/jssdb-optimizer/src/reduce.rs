//! Reduce rows early by what a join will ask for. Two rewrites, for joins on equal keys:
//!
//! - A semi or anti join moves below the joins and groupings under it, to the input that
//!   its columns come from.
//! - One side of a join is restricted to the keys the other side has, with a semi join
//!   against a copy of a cheap part of that other side. The rows it removes would find no
//!   partner. This pays if they would first be grouped, joined or put into a hash table.
//!
//! Rows vanish before the expressions above them are evaluated, so nothing on the way may
//! fail. The copy evaluates only what the plan evaluates anyway. Estimates decide
//! what is worth it, and none of them matters for the result.

use crate::estimate::{Estimator, REDUCED, Rel};
use crate::expr::{children, for_each_column, infallible, map_children};
use jssdb_jqir::{AggFunc, Aggregate, Catalog, Expr, JoinKind, Node, ValidatedPlan, node_schema, node_width};
use jssdb_types::{DataType, Result, Schema};
use std::collections::HashMap;

/// Work per row compared with reading or probing one.
pub(crate) const BUILD: f64 = 4.0;
const GROUP: f64 = 5.0;
/// To ask a set of integers, which needs no index.
const ASK: f64 = 0.25;
const SORT: f64 = 10.0;
/// Per node of an expression, and for a function of texts.
const EXPRESSION: f64 = 0.05;
const TEXT: f64 = 1.0;
/// A copy must save this part of the work of a join and all below it, and this many rows.
const MIN_SAVED: f64 = 0.2;
/// The same for a mere move, which adds nothing.
const MIN_SAVED_MOVED: f64 = 0.02;
const MIN_SAVED_ROWS: f64 = 50_000.0;
/// A source is tried if it has at most this part of all keys.
const MAX_KEPT: f64 = 0.5;
/// Nodes estimated per plan, which bounds planning time.
const MAX_ESTIMATED: usize = 2_000;
/// Key pairs tried per join.
const MAX_PAIRS: usize = 4;

pub(crate) struct Reducer<'a, 's> {
    pub plan: &'a ValidatedPlan,
    pub catalog: &'a dyn Catalog,
    pub est: Estimator<'s>,
    /// Do everything that is legal, choosing by these numbers. For tests.
    pub eager: Option<u64>,
    /// Estimates of parts without joins, by their text.
    known: HashMap<String, (Rel, f64)>,
    left: usize,
}

/// A way down from a node: whether to take the right input at each step.
type Path = Vec<bool>;

impl<'a, 's> Reducer<'a, 's> {
    pub fn new(plan: &'a ValidatedPlan, catalog: &'a dyn Catalog, est: Estimator<'s>, eager: Option<u64>) -> Self {
        Reducer { plan, catalog, est, eager, known: HashMap::new(), left: MAX_ESTIMATED }
    }

    /// Bottom-up, so that a join can use what was reduced below it.
    pub fn node(&mut self, n: Node) -> Result<Node> {
        if !has_join(&n) {
            return Ok(n);
        }
        let mut failed = None;
        let n = map_inputs(n, &mut |c| match self.node(c.clone()) {
            Ok(new) => new,
            Err(e) => {
                failed = Some(e);
                c
            }
        });
        if let Some(e) = failed {
            return Err(e);
        }
        match &n {
            Node::Join { .. } => self.join(n),
            _ => Ok(n),
        }
    }

    pub fn schema(&self, n: &Node) -> Result<Schema> {
        node_schema(n, self.plan, self.catalog)
    }

    /// One of the numbers that decide in tests.
    pub fn pick(&mut self, n: usize) -> Option<usize> {
        let r = self.eager.as_mut()?;
        *r = r.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        Some((*r >> 33) as usize % n.max(1))
    }

    /// An estimate of `n` and of the work it takes, in rows read. `None` once there was
    /// too much to estimate.
    pub fn cost(&mut self, n: &Node) -> Option<(Rel, f64)> {
        let key = (!has_join(n)).then(|| format!("{n:?}"));
        if let Some(found) = key.as_ref().and_then(|k| self.known.get(k)) {
            return Some((found.0.without_sample(), found.1));
        }
        self.left = self.left.checked_sub(1)?;
        let (mut rels, mut work) = (Vec::new(), 0.0);
        for i in inputs(n) {
            let (rel, w) = self.cost(i)?;
            work += w;
            rels.push(rel);
        }
        let rows: Vec<f64> = rels.iter().map(|r| r.rows).collect();
        let rel = self.est.derive(n, rels);
        work += match (n, &rows[..]) {
            (Node::Scan { .. }, _) => rel.rows,
            (Node::Join { kind: JoinKind::Semi | JoinKind::Anti, on, condition: None, left, .. }, [l, r]) if self.is_integer(left, on) => {
                (ASK * l + BUILD * r).min(BUILD * l + r) + ASK * rel.rows
            }
            // The smaller input will be the build side. Other than inner joins mark its rows then.
            (Node::Join { .. }, [l, r]) => l.max(*r) + BUILD * l.min(*r) + rel.rows,
            (Node::Aggregate { keys, .. }, [r]) => if keys.is_empty() { *r } else { GROUP * r },
            (Node::Sort { .. } | Node::Window { .. }, [r]) => SORT * r,
            (Node::Filter { predicate, .. }, [r]) => r * expression(predicate),
            (Node::Project { exprs, .. }, [r]) => r * exprs.iter().map(|(_, e)| expression(e)).sum::<f64>(),
            _ => 0.0,
        };
        if let Some(k) = key {
            self.known.insert(k, (rel.without_sample(), work));
        }
        Some((rel, work))
    }

    /// Whether a join has one key, and that is an integer.
    fn is_integer(&self, left: &Node, on: &[(usize, usize)]) -> bool {
        matches!(on, [(l, _)] if self.schema(left).is_ok_and(|s| s.fields[*l].ty == DataType::Int64))
    }

    /// The estimate of a part without joins.
    pub fn joinless(&mut self, n: &Node) -> Rel {
        self.left = MAX_ESTIMATED;
        self.cost(n).expect("no plan has so many nodes in a row").0
    }

    /// The cheapest of some plans if it is clearly cheaper than `now`.
    fn cheapest(&mut self, now: &Node, others: Vec<Node>, min_saved: f64) -> Option<Node> {
        if self.eager.is_some() {
            let i = self.pick(others.len())?;
            return others.into_iter().nth(i);
        }
        let (_, before) = self.cost(now)?;
        let mut best: Option<(Node, f64)> = None;
        for n in others {
            let (_, work) = self.cost(&n)?;
            if best.as_ref().is_none_or(|b| work < b.1) {
                best = Some((n, work));
            }
        }
        best.filter(|(_, w)| before - w > (min_saved * before).max(MIN_SAVED_ROWS)).map(|b| b.0)
    }

    fn join(&mut self, n: Node) -> Result<Node> {
        let n = match self.sunk(&n)? {
            // Not at the top any more, and the way there leads only through its former input.
            Some((path, new)) => return change(new, &path, &mut |j| self.sides(j)),
            None => n,
        };
        self.sides(n)
    }

    /// A semi or anti join further down, if that saves work, and where it is.
    fn sunk(&mut self, n: &Node) -> Result<Option<(Path, Node)>> {
        let Node::Join { kind: kind @ (JoinKind::Semi | JoinKind::Anti), on, condition, left, right } = n else {
            return Ok(None);
        };
        let width = node_width(left);
        let mut cols: Vec<usize> = on.iter().map(|(l, _)| *l).collect();
        if let Some(c) = condition {
            let both = self.schema(left)?.fields.into_iter().chain(self.schema(right)?.fields).collect();
            // Below, it sees rows that the joins above may drop.
            if !infallible(c, &Schema::new(both)) {
                return Ok(None);
            }
            for_each_column(c, &mut |i| if i < width { cols.push(i) });
        }
        let (mut paths, mut plans) = (Vec::new(), Vec::new());
        for (path, to) in self.places(left, &cols)? {
            let at = |i: usize| to[cols.iter().position(|c| *c == i).expect("collected above")];
            let plan = change((**left).clone(), &path, &mut |target| {
                let new_width = node_width(&target);
                let moved = |i: usize| if i < width { at(i) } else { i - width + new_width };
                Ok(Node::Join {
                    kind: *kind,
                    on: on.iter().map(|(l, r)| (at(*l), *r)).collect(),
                    condition: condition.as_ref().map(|c| rename(c, &moved)),
                    left: target.into(),
                    right: right.clone(),
                })
            })?;
            paths.push(path);
            plans.push(plan);
        }
        if plans.is_empty() {
            return Ok(None);
        }
        let Some(best) = self.cheapest(n, plans.clone(), MIN_SAVED_MOVED) else { return Ok(None) };
        let i = plans.iter().position(|p| format!("{p:?}") == format!("{best:?}")).expect("one of them");
        Ok(Some((paths.swap_remove(i), best)))
    }

    /// Restrict the sides of a join to each other's keys.
    fn sides(&mut self, mut n: Node) -> Result<Node> {
        for to_right in [true, false] {
            let Node::Join { kind, on, left, right, .. } = &n else { return Ok(n) };
            // Left rows without a partner stay in the result of the other kinds.
            if !to_right && !matches!(kind, JoinKind::Inner | JoinKind::Semi) {
                continue;
            }
            let (from, to) = if to_right { (left, right) } else { (right, left) };
            let mut plans = Vec::new();
            for (l, r) in on.iter().take(MAX_PAIRS) {
                let (a, b) = if to_right { (*l, *r) } else { (*r, *l) };
                let mut found = Vec::new();
                sources(from, a, &mut found);
                let Some((source, c)) = self.best_source(found, to) else { continue };
                let keys = Node::Project { exprs: vec![(REDUCED.into(), Expr::Column(c))], input: source.clone().into() };
                // At its top the join itself would do the same for the side that probes.
                let top = to_right.then(|| (vec![], vec![b]));
                for (path, cols) in top.into_iter().chain(self.places(to, &[b])?) {
                    let mut again = false;
                    let side = change((**to).clone(), &path, &mut |target| {
                        again = matches!(&target, Node::Join { kind: JoinKind::Semi, on, right, .. }
                            if on[..] == [(cols[0], 0)] && format!("{right:?}") == format!("{keys:?}"));
                        Ok(target.join_as(JoinKind::Semi, keys.clone(), &[(cols[0], 0)], None))
                    })?;
                    if !again {
                        plans.push(with_side(&n, side, to_right));
                    }
                }
            }
            if !plans.is_empty()
                && let Some(best) = self.cheapest(&n, plans, MIN_SAVED)
            {
                n = best;
            }
        }
        Ok(n)
    }

    /// The part of the other side whose keys are few and cheap to get.
    fn best_source<'n>(&mut self, found: Vec<(&'n Node, usize)>, to: &Node) -> Option<(&'n Node, usize)> {
        if self.eager.is_some() {
            let i = self.pick(found.len())?;
            return found.get(i).copied();
        }
        let mut best: Option<((&Node, usize), f64)> = None;
        let (rel, work) = self.cost(to)?;
        let all = work + BUILD * rel.rows;
        for (n, c) in found {
            let (rel, work) = self.cost(n)?;
            let kept = rel.keys_kept(c);
            let score = work + kept * all;
            if kept <= MAX_KEPT && best.as_ref().is_none_or(|b| score < b.1) {
                best = Some(((n, c), score));
            }
        }
        best.map(|b| b.0)
    }

    /// Where a semi join on `cols` of `n` may move: below each join and grouping on the
    /// way to where the columns come from, with the columns they are there.
    fn places(&self, n: &Node, cols: &[usize]) -> Result<Vec<(Path, Vec<usize>)>> {
        let (mut n, mut path, mut cols) = (n, vec![], cols.to_vec());
        let mut out = Vec::new();
        while let Some((right, below)) = self.below(n, &cols)? {
            path.push(right);
            cols = below;
            if matches!(n, Node::Join { .. } | Node::Aggregate { .. }) {
                out.push((path.clone(), cols.clone()));
            }
            n = inputs(n)[usize::from(right)];
        }
        Ok(out)
    }

    /// The input of `n` that has all of `cols`, and which these are there, if removing rows
    /// by them there has the same effect as above `n` and hides no error.
    fn below(&self, n: &Node, cols: &[usize]) -> Result<Option<(bool, Vec<usize>)>> {
        let plain = |exprs: &[(String, Expr)]| {
            let column = |c: &usize| match exprs.get(*c) {
                Some((_, Expr::Column(i))) => Some(*i),
                _ => None,
            };
            cols.iter().map(column).collect::<Option<Vec<_>>>()
        };
        Ok(match n {
            Node::Filter { predicate, input } if infallible(predicate, &self.schema(input)?) => Some((false, cols.to_vec())),
            Node::Project { exprs, input } => {
                let s = self.schema(input)?;
                plain(exprs).filter(|_| exprs.iter().all(|(_, e)| infallible(e, &s))).map(|c| (false, c))
            }
            // Whole groups vanish.
            Node::Aggregate { keys, aggs, input } => {
                let s = self.schema(input)?;
                let safe = keys.iter().all(|(_, e)| infallible(e, &s)) && aggs.iter().all(|a| self.never_fails(a, input, &s));
                plain(keys).filter(|_| safe).map(|c| (false, c))
            }
            Node::Join { kind, condition, left, right, .. } => {
                let width = node_width(left);
                if let Some(c) = condition {
                    let both = self.schema(left)?.fields.into_iter().chain(self.schema(right)?.fields).collect();
                    if !infallible(c, &Schema::new(both)) {
                        return Ok(None);
                    }
                }
                if cols.iter().all(|c| *c < width) {
                    Some((false, cols.to_vec()))
                } else if *kind == JoinKind::Inner && cols.iter().all(|c| *c >= width) {
                    Some((true, cols.iter().map(|c| c - width).collect()))
                } else {
                    None
                }
            }
            _ => None,
        })
    }

    /// A sum over i64 can overflow, unless even all rows of the table together cannot.
    pub fn never_fails(&self, a: &Aggregate, input: &Node, s: &Schema) -> bool {
        let Some(e) = &a.arg else { return true };
        let whole = |e: &Expr| matches!(jssdb_jqir::expr_field(e, s), Ok((DataType::Int64, _)));
        let bounded = |e: &Expr| match e {
            Expr::Column(c) => self.largest_sum(input, *c).is_some_and(|m| m <= i64::MAX as u128),
            _ => false,
        };
        a.args().all(|e| infallible(e, s)) && a.func != AggFunc::LongSum && (a.func != AggFunc::Sum || !whole(e) || bounded(e))
    }

    /// Bounds the size of the sum of any rows of a column, if each row of its table occurs at most once.
    pub fn largest_sum(&self, n: &Node, c: usize) -> Option<u128> {
        match n {
            Node::Scan { table, columns } => self.catalog.largest_sum(table, columns[c]),
            Node::Filter { input, .. } => self.largest_sum(input, c),
            Node::Project { exprs, input } => match exprs[c].1 {
                Expr::Column(i) => self.largest_sum(input, i),
                _ => None,
            },
            Node::Join { kind: JoinKind::Semi | JoinKind::Anti, left, .. } => self.largest_sum(left, c),
            _ => None,
        }
    }
}

/// Parts of `n` with a column that has at least all values of column `c`, NULL aside.
fn sources<'n>(n: &'n Node, c: usize, out: &mut Vec<(&'n Node, usize)>) {
    if !matches!(n, Node::Project { .. } | Node::Scan { .. }) || out.is_empty() {
        out.push((n, c));
    }
    match n {
        Node::Filter { input, .. } if has_join(input) => sources(input, c, out),
        Node::Sort { input, .. } => sources(input, c, out),
        Node::Project { exprs, input } | Node::Aggregate { keys: exprs, input, .. } => {
            if let Some((_, Expr::Column(i))) = exprs.get(c) {
                sources(input, *i, out);
            }
        }
        Node::Join { kind, on, left, right, .. } => {
            let width = node_width(left);
            if c >= width {
                sources(right, c - width, out);
            } else {
                sources(left, c, out);
            }
            // The key on the other side has the same values.
            if matches!(kind, JoinKind::Inner | JoinKind::Semi) {
                for (l, r) in on.iter().take(MAX_PAIRS) {
                    if *l == c {
                        sources(right, *r, out);
                    } else if *kind == JoinKind::Inner && r + width == c {
                        sources(left, *l, out);
                    }
                }
            }
        }
        _ => {}
    }
}

fn expression(e: &Expr) -> f64 {
    let own = match e {
        Expr::Column(_) | Expr::Literal(..) => 0.0,
        Expr::Text(..) => TEXT,
        _ => EXPRESSION,
    };
    own + children(e).into_iter().map(expression).sum::<f64>()
}

pub(crate) fn rename(e: &Expr, to: &impl Fn(usize) -> usize) -> Expr {
    match e {
        Expr::Column(c) => Expr::Column(to(*c)),
        _ => map_children(e, &mut |c| rename(c, to)),
    }
}

fn with_side(join: &Node, side: Node, to_right: bool) -> Node {
    let mut n = join.clone();
    if let Node::Join { left, right, .. } = &mut n {
        *(if to_right { right } else { left }) = side.into();
    }
    n
}

pub(crate) fn inputs(n: &Node) -> Vec<&Node> {
    match n {
        Node::Scan { .. } => vec![],
        Node::Join { left, right, .. } => vec![left, right],
        Node::Union { inputs } => inputs.iter().collect(),
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
        | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => vec![input],
    }
}

pub(crate) fn map_inputs(mut n: Node, f: &mut impl FnMut(Node) -> Node) -> Node {
    let mut replace = |n: &mut Node| *n = f(std::mem::replace(n, Node::Union { inputs: vec![] }));
    match &mut n {
        Node::Scan { .. } => {}
        Node::Join { left, right, .. } => {
            replace(left);
            replace(right);
        }
        Node::Union { inputs } => inputs.iter_mut().for_each(replace),
        Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
        | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => replace(input),
    }
    n
}

/// Replace the node at the end of `path`.
fn change(mut n: Node, path: &[bool], f: &mut dyn FnMut(Node) -> Result<Node>) -> Result<Node> {
    let mut at = &mut n;
    for right in path {
        at = match at {
            Node::Join { left, right: r, .. } => if *right { r } else { left },
            Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. } => input,
            _ => unreachable!("paths lead through these only"),
        };
    }
    *at = f(std::mem::replace(at, Node::Union { inputs: vec![] }))?;
    Ok(n)
}

pub(crate) fn has_join(n: &Node) -> bool {
    matches!(n, Node::Join { .. }) || inputs(n).into_iter().any(has_join)
}
