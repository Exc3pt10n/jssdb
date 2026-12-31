//! Find parts of a plan that occur more than once, so that they can be computed once.
//!
//! A `WITH` that is used twice is compiled twice, and restricting a join copies parts too.

use crate::estimate::Estimator;
use crate::reduce::{BUILD, Reducer, inputs};
use crate::stats::Statistics;
use jssdb_jqir::{Catalog, Node, ValidatedPlan, node_width};
use std::collections::HashMap;

/// A result is kept as rows and read again, which must cost less than computing it.
const MAX_ROWS: f64 = 200_000.0;
const MIN_WORK: f64 = 100_000.0;
/// Larger plans would take too long to compare.
const MAX_NODES: usize = 1_000;

/// The largest parts of a plan that occur more than once, take some work and yield few rows.
/// Usually called with a rewritten plan.
pub fn repeated(plan: &ValidatedPlan, catalog: &dyn Catalog, stats: &Statistics) -> Vec<Node> {
    find(plan, catalog, Some(stats))
}

/// All of them, however little it saves. For tests.
pub fn repeated_eagerly(plan: &ValidatedPlan, catalog: &dyn Catalog) -> Vec<Node> {
    find(plan, catalog, None)
}

fn find(plan: &ValidatedPlan, catalog: &dyn Catalog, stats: Option<&Statistics>) -> Vec<Node> {
    let mut scans = Vec::new();
    plan.root().each_scan(&mut |table, _| scans.push(table));
    scans.sort_unstable();
    if !plan.plan().recursions.is_empty() || scans.windows(2).all(|w| w[0] != w[1]) {
        return vec![];
    }
    let mut left = MAX_NODES;
    let mut texts = HashMap::new();
    if !count(plan.root(), &mut texts, &mut left) {
        return vec![];
    }
    let none = Statistics::default();
    let mut reducer = Reducer::new(plan, catalog, Estimator::new(stats.unwrap_or(&none), &plan.plan().tables), None);
    let mut pays = |n: &Node| {
        stats.is_none()
            || reducer.cost(n).is_some_and(|(rel, work)| {
                rel.rows <= MAX_ROWS && work >= MIN_WORK + BUILD * rel.rows * node_width(n).max(1) as f64
            })
    };
    let mut found = Vec::new();
    pick(plan.root(), &texts, &mut pays, &mut found);
    // One of them may be left if the others lie within a larger part.
    let times = |n: &Node| found.iter().filter(|f| *f == n).count();
    let twice: Vec<bool> = found.iter().map(|n| times(n) > 1).collect();
    let mut out: Vec<Node> = Vec::new();
    for (n, twice) in found.into_iter().zip(twice) {
        if twice && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Parts that only read, drop or compute from single rows are cheap again.
fn gathers(n: &Node) -> bool {
    matches!(n, Node::Aggregate { .. } | Node::Join { .. } | Node::Window { .. }) || inputs(n).into_iter().any(gathers)
}

fn count(n: &Node, out: &mut HashMap<String, usize>, left: &mut usize) -> bool {
    let Some(l) = left.checked_sub(1) else { return false };
    *left = l;
    if gathers(n) {
        *out.entry(format!("{n:?}")).or_default() += 1;
    }
    inputs(n).into_iter().all(|i| count(i, out, left))
}

fn pick(n: &Node, texts: &HashMap<String, usize>, pays: &mut impl FnMut(&Node) -> bool, out: &mut Vec<Node>) {
    if gathers(n) && texts.get(&format!("{n:?}")).is_some_and(|t| *t > 1) && pays(n) {
        out.push(n.clone());
    } else {
        inputs(n).into_iter().for_each(|i| pick(i, texts, pays, out));
    }
}
