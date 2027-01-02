//! Averages of integers and decimals add up integers.
//!
//! AVG divides the sum of the values as floats by their number. Such sums are exact before they are rounded, so adding up
//! the integers and turning only the result into a float gives the same bits, if no integer on the way is too long for a
//! float. That is faster, and often the same query asks for the sum of the integers anyway.

use crate::expr::same;
use crate::reduce::{Reducer, inputs, map_inputs};
use jssdb_jqir::{AggFunc, Aggregate, Expr, Node, node_width};
use jssdb_types::Result;

/// Every integer up to here is a float, too.
const EXACT: u128 = 1 << 53;

/// Whether a plan that reads one table has a sum that `simplify` may make faster.
pub(crate) fn has_averages(n: &Node) -> bool {
    let sum = |a: &Aggregate| a.func == AggFunc::Sum && matches!(&a.arg, Some(Expr::ToF64(e)) if matches!(**e, Expr::Column(_)));
    matches!(n, Node::Aggregate { aggs, .. } if aggs.iter().any(sum)) || inputs(n).into_iter().any(has_averages)
}

/// Add up integers where that is the same, and compute what is the same only once.
pub(crate) fn simplify(n: Node, r: &Reducer) -> Result<Node> {
    let mut failed = None;
    let n = map_inputs(n, &mut |c| match simplify(c.clone(), r) {
        Ok(new) => new,
        Err(e) => {
            failed = Some(e);
            c
        }
    });
    if let Some(e) = failed {
        return Err(e);
    }
    let Node::Aggregate { keys, aggs, input } = n else { return Ok(n) };
    let schema = r.schema(&input)?;
    let integers = |e: &Expr| matches!(e, Expr::Column(c) if r.largest_sum(&input, *c).is_some_and(|m| m <= EXACT));
    // For each old aggregate the place of the new one, and whether it is to be a float.
    let (mut new, mut from): (Vec<Aggregate>, Vec<(usize, bool)>) = (vec![], vec![]);
    for a in &aggs {
        let mut a = a.clone();
        let mut float = false;
        match (a.func, a.arg.take()) {
            (AggFunc::Sum, Some(Expr::ToF64(e))) if integers(&e) => (a.arg, float) = (Some(*e), true),
            // Without NULLs, counting values is counting rows.
            (AggFunc::Count, Some(Expr::Column(c))) if !schema.fields[c].nullable => {}
            (_, arg) => a.arg = arg,
        }
        let equal = |a: &Option<Expr>, b: &Option<Expr>| match (a, b) {
            (Some(x), Some(y)) => same(x, y),
            (x, y) => x.is_none() && y.is_none(),
        };
        // Whoever adds a field to aggregates must compare it here.
        let alike = |b: &Aggregate| {
            let Aggregate { name: _, func, arg, by } = b;
            *func == a.func && equal(arg, &a.arg) && equal(by, &a.by)
        };
        let known = new.iter().position(alike);
        from.push((known.unwrap_or(new.len()), float));
        if known.is_none() {
            new.push(a);
        }
    }
    if from.iter().enumerate().all(|(i, f)| *f == (i, false)) {
        return Ok(Node::Aggregate { keys, aggs: new, input });
    }
    let width = keys.len();
    let name = |i: usize| if i < width { keys[i].0.clone() } else { aggs[i - width].name.clone() };
    let value = |i: usize| {
        let Some((place, float)) = i.checked_sub(width).map(|i| from[i]) else { return Expr::Column(i) };
        let sum = Expr::Column(width + place);
        if float { Expr::ToF64(sum.into()) } else { sum }
    };
    let exprs = (0..width + aggs.len()).map(|i| (name(i), value(i))).collect();
    let n = Node::Aggregate { keys, aggs: new, input };
    debug_assert!(node_width(&n) <= width + aggs.len());
    Ok(Node::Project { exprs, input: n.into() })
}
