//! Group one side of a join before the join, where the query groups by the key of the join anyway:
//!
//! `SELECT s.customer, c.name, SUM(s.amount) FROM s JOIN c ON s.customer = c.customer GROUP BY s.customer, c.name`
//!
//! Then only one row per customer looks for its partner and for its group by the name, and grouping by a number
//! alone is much faster than by a number and a text. The grouping above stays and adds up what was added up below, so
//! it does not matter how many partners a row has.

use crate::expr::for_each_column;
use crate::reduce::{Reducer, map_inputs, rename};
use jssdb_jqir::{AggFunc, Aggregate, Expr, JoinKind, Node, node_width};
use jssdb_types::{DataType, Result};

/// Fewer rows are joined fast enough.
const MIN_ROWS: f64 = 100_000.0;
/// At least so many rows must become one, by the estimate.
const MIN_ROWS_PER_GROUP: f64 = 4.0;

impl Reducer<'_, '_> {
    /// From the top, so that what moved below one join can move below the next.
    pub fn group_early(&mut self, n: Node) -> Result<Node> {
        let n = self.below_join(&n)?.unwrap_or(n);
        let mut failed = None;
        let n = map_inputs(n, &mut |c| {
            self.group_early(c).unwrap_or_else(|e| {
                failed = Some(e);
                Node::Union { inputs: vec![] }
            })
        });
        failed.map_or(Ok(n), Err)
    }

    fn below_join(&mut self, n: &Node) -> Result<Option<Node>> {
        let Node::Aggregate { keys, aggs, input } = n else { return Ok(None) };
        let Node::Join { kind: kind @ (JoinKind::Inner | JoinKind::Left), on, condition: None, left, right } = &**input else {
            return Ok(None);
        };
        if aggs.iter().any(|a| !matches!(a.func, AggFunc::Count | AggFunc::Sum | AggFunc::Min | AggFunc::Max)) {
            return Ok(None);
        }
        for from_right in [false, true] {
            if from_right && *kind == JoinKind::Left {
                continue;
            }
            let side = if from_right { right } else { left };
            let (wide, width) = (node_width(left), node_width(side));
            // Where a column of the join is in this side, and where one of this side is in the join.
            let own = |c: usize| if from_right { c.checked_sub(wide) } else { (c < wide).then_some(c) };
            let all_own = |e: &Expr| {
                let mut all = true;
                for_each_column(e, &mut |c| all &= own(c).is_some());
                all
            };
            if !aggs.iter().flat_map(|a| a.args()).all(all_own) {
                continue;
            }
            // Each key of the join is a key above, so there are not more groups below than above.
            let joined: Vec<usize> = on.iter().map(|(l, r)| if from_right { *r } else { *l }).collect();
            let plain = |c: &usize| keys.iter().any(|(_, e)| matches!(e, Expr::Column(k) if own(*k) == Some(*c)));
            if !joined.iter().all(plain) {
                continue;
            }
            let mut used = joined.clone();
            keys.iter().for_each(|(_, e)| for_each_column(e, &mut |c| used.extend(own(c))));
            used.sort_unstable();
            used.dedup();
            let s = self.schema(side)?;
            // -0 and 0 would become one value before an expression could tell them apart.
            if used.iter().any(|c| s.fields[*c].ty == DataType::Float64) {
                continue;
            }
            let below: Vec<Aggregate> = aggs.iter().map(|a| a.map(|e| rename(e, &|c| own(c).expect("checked above")))).collect();
            // A part of a sum could overflow where the whole does not, or for rows without a partner. And the sum of
            // rounded sums of f64 is not the rounded sum.
            let exact = |a: &Aggregate| {
                let float = |e: &Expr| matches!(jssdb_jqir::expr_field(e, &s), Ok((DataType::Float64, _)));
                self.never_fails(a, side, &s) && !(a.func == AggFunc::Sum && a.args().any(float))
            };
            if !below.iter().all(exact) {
                continue;
            }
            let (groups, sums) = (used.len(), below.len());
            let early = Node::Aggregate {
                keys: used.iter().map(|c| (format!("early key {c}"), Expr::Column(*c))).collect(),
                aggs: below.into_iter().enumerate().map(|(i, a)| Aggregate { name: format!("early {i}"), ..a }).collect(),
                input: side.clone(),
            };
            if !self.pays(side, &early) {
                continue;
            }
            // Positions in the new join.
            let other = if from_right { 0 } else { groups + sums };
            let start = if from_right { wide } else { 0 };
            let place = |c: usize| match own(c) {
                Some(c) => start + used.iter().position(|u| *u == c).expect("collected above"),
                None => if from_right { c } else { c - width + other },
            };
            let on = on.iter().map(|(l, r)| if from_right { (*l, place(wide + r) - wide) } else { (place(*l), *r) }).collect();
            let (left, right) = if from_right { (left.clone(), early.into()) } else { (early.into(), right.clone()) };
            let again = |(i, a): (usize, &Aggregate)| Aggregate {
                name: a.name.clone(),
                func: if a.func == AggFunc::Count { AggFunc::Sum } else { a.func },
                arg: Some(Expr::Column(start + groups + i)),
                by: None,
            };
            return Ok(Some(Node::Aggregate {
                keys: keys.iter().map(|(n, e)| (n.clone(), rename(e, &place))).collect(),
                aggs: aggs.iter().enumerate().map(again).collect(),
                input: Node::Join { kind: *kind, on, condition: None, left, right }.into(),
            }));
        }
        Ok(None)
    }

    fn pays(&mut self, rows: &Node, groups: &Node) -> bool {
        if let Some(choice) = self.pick(2) {
            return choice == 0;
        }
        let Some((before, _)) = self.cost(rows) else { return false };
        before.rows >= MIN_ROWS && self.cost(groups).is_some_and(|(after, _)| after.rows * MIN_ROWS_PER_GROUP <= before.rows)
    }
}
