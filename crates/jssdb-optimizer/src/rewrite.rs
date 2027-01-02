//! Logical rewrites. Errors are observable, so a rewrite may neither evaluate a
//! fallible expression on more rows nor on fewer. Only i64 arithmetic is fallible
//! inside expressions, and a sum over i64 when it finishes.

use crate::estimate::{Estimator, Rel};
use crate::expr::{
    balanced, children, conjuncts, eval, for_each_column, infallible, map_children, same, substitute,
    substituted_size,
};
use crate::reduce::{Reducer, has_join};
use crate::reorder::{build_work, is_table};
use crate::stats::Statistics;
use crate::strict::Strict;
use crate::sums::simplify;
use jssdb_jqir::{
    Aggregate, Catalog, CmpOp, Expr, JoinKind, Node, Plan, ValidatedPlan, expr_field, node_schema, node_width, validate,
};
use jssdb_types::{DataType, Field, Result, Schema, Value};

/// Largest predicate that moving it below a projection may create.
const MAX_PUSHED_SIZE: usize = 256;
/// Rows are reduced early only if a table has so many.
const MIN_REDUCED: usize = 20_000;
/// Swap join inputs only if that is estimated to be faster by this factor.
const SWAP_FACTOR: f64 = 1.2;

/// Fold constants, push filters down, drop useless sorts, reduce rows before they are
/// grouped or joined and put the smaller join input on the right, where it becomes the hash table. The result has the same
/// output schema and is validated again. If anything goes wrong, the original plan
/// is returned.
pub fn rewrite(plan: &ValidatedPlan, catalog: &dyn Catalog, stats: &Statistics) -> ValidatedPlan {
    run(plan, catalog, stats, None)
}

/// Like `rewrite`, but with every reduction that is legal, however little it saves. If there
/// are several, `seed` decides. For tests.
pub fn rewrite_eagerly(plan: &ValidatedPlan, catalog: &dyn Catalog, stats: &Statistics, seed: u64) -> ValidatedPlan {
    run(plan, catalog, stats, Some(seed))
}

fn run(plan: &ValidatedPlan, catalog: &dyn Catalog, stats: &Statistics, eager: Option<u64>) -> ValidatedPlan {
    let tables = &plan.plan().tables;
    let worthwhile = |(t, _): &(String, u64)| stats.table(t).is_some_and(|t| t.rows >= MIN_REDUCED);
    let reducible = eager.is_some() || tables.iter().any(worthwhile) && tables.iter().all(|(t, _)| stats.table(t).is_some());
    // Reducing and restoring column order after a swap deepen the plan, possibly too much.
    for (reduce, swap) in [(true, true), (false, true), (false, false)] {
        if reduce && !reducible {
            continue;
        }
        let r = Rewriter { plan, catalog };
        let root = Strict { plan, catalog }.node(plan.root().clone(), vec![]).and_then(|n| r.node(&n, true)).and_then(|root| {
            let mut reducer = Reducer::new(plan, catalog, Estimator::new(stats, tables), eager);
            let root = if reduce {
                let all = vec![true; node_width(&root)];
                let root = reducer.reorder(root, &all)?;
                reducer.node(root)?
            } else {
                root
            };
            let root = simplify(root, &reducer)?;
            if !swap {
                return Ok(root);
            }
            let (root, _) = r.swap_joins(root, &mut reducer)?;
            Ok(merge_projections(root))
        }).and_then(|root| r.widen(root, plan.output_schema()));
        let Ok(mut root) = root else { continue };
        let ordered = |n: &Node| matches!(n, Node::Sort { .. } | Node::Limit { .. });
        if ordered(&root) && !ordered(plan.root()) {
            // An always-true filter was all that made the result unordered.
            root = root.filter(Expr::Literal(DataType::Bool, Value::Bool(true)));
        }
        let new = validate(Plan { root, ..plan.plan().clone() }, catalog);
        if let Ok(new) = new
            && new.output_schema() == plan.output_schema()
        {
            return new;
        }
    }
    plan.clone()
}

struct Rewriter<'a> {
    plan: &'a ValidatedPlan,
    catalog: &'a dyn Catalog,
}

impl Rewriter<'_> {
    fn schema(&self, n: &Node) -> Result<Schema> {
        node_schema(n, self.plan, self.catalog)
    }

    /// What the condition of a join refers to.
    fn both(&self, left: &Node, right: &Node) -> Result<Schema> {
        let (l, r) = (self.schema(left)?, self.schema(right)?);
        Ok(Schema::new(l.fields.into_iter().chain(r.fields).collect()))
    }

    /// Let columns be NULL that no longer can be, so that the output keeps its schema.
    fn widen(&self, n: Node, want: &Schema) -> Result<Node> {
        Ok(match n {
            Node::Sort { keys, input } => Node::Sort { keys, input: self.widen(*input, want)?.into() },
            Node::Limit { count, skip, input } => Node::Limit { count, skip, input: self.widen(*input, want)?.into() },
            n => {
                let now = self.schema(&n)?;
                let differs = |(a, b): (&Field, &Field)| b.nullable && !a.nullable;
                if !now.fields.iter().zip(&want.fields).any(differs) {
                    return Ok(n);
                }
                let one = |(i, (a, b)): (usize, (&Field, &Field))| {
                    let (yes, null) = (Expr::Literal(DataType::Bool, Value::Bool(true)), Expr::Literal(a.ty, Value::Null));
                    let e = Expr::Column(i);
                    (a.name.clone(), if differs((a, b)) { Expr::If(yes.into(), e.into(), null.into()) } else { e })
                };
                let exprs = now.fields.iter().zip(&want.fields).enumerate().map(one).collect();
                Node::Project { exprs, input: n.into() }
            }
        })
    }

    /// `keep_order` is set at the root and below a limit.
    fn node(&self, n: &Node, keep_order: bool) -> Result<Node> {
        Ok(match n {
            Node::Scan { .. } => n.clone(),
            Node::Filter { predicate, input } => {
                let s = self.schema(input)?;
                let predicate = fold(predicate, &s);
                let input = self.node(input, false)?;
                if infallible(&predicate, &s) {
                    self.push(input, split(&predicate))?
                } else {
                    input.filter(predicate)
                }
            }
            Node::Project { exprs, input } => {
                let s = self.schema(input)?;
                Node::Project { exprs: fold_named(exprs, &s), input: self.node(input, false)?.into() }
            }
            Node::Aggregate { keys, aggs, input } => {
                let s = self.schema(input)?;
                let agg = |a: &Aggregate| {
                    let arg = a.arg.as_ref().map(|e| fold_field(e, &s));
                    Aggregate { name: a.name.clone(), func: a.func, arg }
                };
                let aggs = aggs.iter().map(agg).collect();
                Node::Aggregate { keys: fold_named(keys, &s), aggs, input: self.node(input, false)?.into() }
            }
            Node::Join { kind, on, condition, left, right } => {
                let condition = match condition {
                    None => None,
                    Some(c) => Some(fold(c, &self.both(left, right)?)),
                };
                Node::Join {
                    kind: *kind,
                    on: on.clone(),
                    condition,
                    left: self.node(left, false)?.into(),
                    right: self.node(right, false)?.into(),
                }
            }
            Node::Union { inputs } => {
                Node::Union { inputs: inputs.iter().map(|n| self.node(n, false)).collect::<Result<_>>()? }
            }
            Node::Window { partition, order, funcs, input } => {
                self.node(input, false)?.window(partition, order.clone(), funcs.clone())
            }
            // Order is lost above anything but a limit.
            Node::Sort { input, .. } if !keep_order => self.node(input, false)?,
            Node::Sort { keys, input } => self.node(input, false)?.sort(keys.clone()),
            Node::Limit { count, skip, input } => self.node(input, true)?.slice(*skip, *count),
        })
    }

    /// Equivalent to filtering `n` by all of `preds`, none of which can fail.
    /// Moving them below `n` is legal only if nothing passed on the way can fail,
    /// because the rows they remove would have reached it.
    fn push(&self, n: Node, preds: Vec<Expr>) -> Result<Node> {
        if preds.is_empty() {
            return Ok(n);
        }
        match n {
            Node::Filter { predicate, input } if infallible(&predicate, &self.schema(&input)?) => {
                let mut all = split(&predicate);
                // What follows from a predicate that stays above a join is derived again when
                // another one is pushed there.
                for p in preds {
                    if !all.iter().any(|q| same(&p, q)) {
                        all.push(p);
                    }
                }
                self.push(*input, all)
            }
            Node::Project { exprs, input } => {
                let s = self.schema(&input)?;
                if !exprs.iter().all(|(_, e)| infallible(e, &s)) {
                    return Ok(filter_all(Node::Project { exprs, input }, preds));
                }
                let with: Vec<Expr> = exprs.iter().map(|(_, e)| e.clone()).collect();
                let small = |p: &Expr| substituted_size(p, &with) <= MAX_PUSHED_SIZE;
                let (below, above): (Vec<_>, Vec<_>) = preds.into_iter().partition(small);
                let below = below.iter().flat_map(|p| split(&fold(&substitute(p, &with), &s))).collect();
                let input = self.push(*input, below)?.into();
                Ok(filter_all(Node::Project { exprs, input }, above))
            }
            Node::Join { kind, on, condition, left, right } => {
                let width = self.schema(&left)?.fields.len();
                if let Some(c) = &condition
                    && !infallible(c, &self.both(&left, &right)?)
                {
                    return Ok(filter_all(Node::Join { kind, on, condition, left, right }, preds));
                }
                let (mut l, mut r, mut above) = (vec![], vec![], vec![]);
                for p in preds {
                    let (mut in_left, mut in_right) = (false, false);
                    for_each_column(&p, &mut |c| if c < width { in_left = true } else { in_right = true });
                    match (in_left, in_right) {
                        (true, true) => {
                            if kind == JoinKind::Inner && is_key(&p, &on, width) {
                                continue;
                            }
                            // The rows that `p` keeps satisfy these too.
                            l.extend(weaker(&p, &|c| c < width).iter().flat_map(split));
                            if kind != JoinKind::Left {
                                let of_right = weaker(&p, &|c| c >= width);
                                r.extend(of_right.iter().flat_map(|p| split(&shift_down(p, width))));
                            }
                            above.push(p);
                        }
                        // Rows of a left join with NULL on the right would stay.
                        (false, true) if kind == JoinKind::Left => above.push(p),
                        (false, true) => r.push(shift_down(&p, width)),
                        _ => l.push(p),
                    }
                }
                let (left, right) = (self.push(*left, l)?.into(), self.push(*right, r)?.into());
                Ok(filter_all(Node::Join { kind, on, condition, left, right }, above))
            }
            Node::Union { inputs } => {
                let push = |n| self.push(n, preds.clone());
                Ok(Node::Union { inputs: inputs.into_iter().map(push).collect::<Result<_>>()? })
            }
            n => Ok(filter_all(n, preds)),
        }
    }

    /// Bottom-up, so that each join sees estimates of its final inputs.
    fn swap_joins(&self, n: Node, known: &mut Reducer) -> Result<(Node, Rel)> {
        if !has_join(&n) {
            let rel = known.joinless(&n);
            return Ok((n, rel));
        }
        let mut inputs = Vec::new();
        let mut sub = |n: Box<Node>| -> Result<Box<Node>> {
            let (n, rel) = self.swap_joins(*n, known)?;
            inputs.push(rel);
            Ok(n.into())
        };
        let n = match n {
            Node::Scan { .. } => n,
            Node::Filter { predicate, input } => Node::Filter { predicate, input: sub(input)? },
            Node::Project { exprs, input } => Node::Project { exprs, input: sub(input)? },
            Node::Aggregate { keys, aggs, input } => Node::Aggregate { keys, aggs, input: sub(input)? },
            Node::Union { inputs } => {
                Node::Union { inputs: inputs.into_iter().map(|n| Ok(*sub(n.into())?)).collect::<Result<_>>()? }
            }
            Node::Window { partition, order, funcs, input } => {
                Node::Window { partition, order, funcs, input: sub(input)? }
            }
            Node::Sort { keys, input } => Node::Sort { keys, input: sub(input)? },
            Node::Limit { count, skip, input } => Node::Limit { count, skip, input: sub(input)? },
            Node::Join { kind, on, condition, left, right } => {
                Node::Join { kind, on, condition, left: sub(left)?, right: sub(right)? }
            }
        };
        let swap = match (&n, &inputs[..]) {
            (Node::Join { on, left, right, .. }, [l, r]) => {
                let (a, b): (Vec<_>, Vec<_>) = on.iter().copied().unzip();
                let work = |rel, keys: &[usize], n: &Node| build_work(&known.est, rel, keys, is_table(n), node_width(n));
                (work(l, &a, left) + r.rows) * SWAP_FACTOR < work(r, &b, right) + l.rows
            }
            _ => false,
        };
        let rel = known.est.derive(&n, inputs);
        match n {
            Node::Join { kind: JoinKind::Inner, on, left, right, .. } if swap && known.est.complete => {
                let (l, r) = (self.schema(&left)?.fields, self.schema(&right)?.fields);
                let (left_at, right_at) = (r.len()..r.len() + l.len(), 0..r.len());
                let names = l.into_iter().chain(r).map(|f| f.name);
                let exprs = names.zip(left_at.chain(right_at).map(Expr::Column)).collect();
                let on = on.into_iter().map(|(a, b)| (b, a)).collect();
                let join = Node::Join { kind: JoinKind::Inner, on, condition: None, left: right, right: left };
                Ok((Node::Project { exprs, input: join.into() }, rel))
            }
            n => Ok((n, rel)),
        }
    }
}

/// Absorb projections that only rename, reorder or drop columns into a projection,
/// aggregate or filter-free parent, which then reads the right column directly.
fn merge_projections(n: Node) -> Node {
    let plain = |exprs: &[(String, Expr)]| exprs.iter().all(|(_, e)| matches!(e, Expr::Column(_)));
    let below = |input: Box<Node>| -> (Option<Vec<Expr>>, Box<Node>) {
        match merge_projections(*input) {
            Node::Project { exprs, input } if plain(&exprs) => {
                (Some(exprs.into_iter().map(|(_, e)| e).collect()), input)
            }
            n => (None, n.into()),
        }
    };
    let through = |exprs: Vec<(String, Expr)>, with: &Option<Vec<Expr>>| match with {
        Some(w) => exprs.into_iter().map(|(n, e)| (n, substitute(&e, w))).collect(),
        None => exprs,
    };
    match n {
        Node::Scan { .. } => n,
        Node::Project { exprs, input } => {
            let (with, input) = below(input);
            Node::Project { exprs: through(exprs, &with), input }
        }
        Node::Aggregate { keys, mut aggs, input } => {
            let (with, input) = below(input);
            if let Some(w) = &with {
                aggs.iter_mut().for_each(|a| a.arg = a.arg.as_ref().map(|e| substitute(e, w)));
            }
            Node::Aggregate { keys: through(keys, &with), aggs, input }
        }
        Node::Filter { predicate, input } => Node::Filter { predicate, input: merge_projections(*input).into() },
        Node::Union { inputs } => Node::Union { inputs: inputs.into_iter().map(merge_projections).collect() },
        Node::Window { partition, order, funcs, input } => {
            Node::Window { partition, order, funcs, input: merge_projections(*input).into() }
        }
        Node::Sort { keys, input } => Node::Sort { keys, input: merge_projections(*input).into() },
        Node::Limit { count, skip, input } => Node::Limit { count, skip, input: merge_projections(*input).into() },
        Node::Join { kind, on, condition, left, right } => Node::Join {
            kind,
            on,
            condition,
            left: merge_projections(*left).into(),
            right: merge_projections(*right).into(),
        },
    }
}

/// The conjuncts of `p` that are not simply true, those that all branches of an OR share
/// included. Nothing in `p` may fail, because one of several equal parts remains.
fn split(p: &Expr) -> Vec<Expr> {
    let mut parts = Vec::new();
    conjuncts(p, &mut parts);
    let parts = parts.into_iter().filter(|e| !is_bool(e, true));
    parts.flat_map(|e| factor(e).unwrap_or_else(|| vec![e.clone()])).collect()
}

/// `(a and b) or (a and c)` as `a` and `b or c`, which also agree where something is NULL.
/// `None` if the branches share nothing.
fn factor(e: &Expr) -> Option<Vec<Expr>> {
    fn branches<'a>(e: &'a Expr, out: &mut Vec<Vec<&'a Expr>>) {
        if let Expr::Or(a, b) = e {
            branches(a, out);
            branches(b, out);
        } else {
            let mut parts = Vec::new();
            conjuncts(e, &mut parts);
            out.push(parts);
        }
    }
    if !matches!(e, Expr::Or(..)) {
        return None;
    }
    let mut all = Vec::new();
    branches(e, &mut all);
    let mut shared: Vec<&Expr> = Vec::new();
    for p in all.iter().min_by_key(|b| b.len())? {
        if !shared.iter().any(|q| same(p, q)) {
            shared.push(p);
        }
    }
    for b in &all {
        shared.retain(|p| b.iter().any(|q| same(p, q)));
    }
    if shared.is_empty() {
        return None;
    }
    let mut out: Vec<Expr> = shared.iter().flat_map(|p| split(p)).collect();
    let mut rest = Vec::new();
    for b in all {
        let own: Vec<Expr> = b.into_iter().filter(|p| !shared.iter().any(|q| same(p, q))).cloned().collect();
        if own.is_empty() {
            // This branch is just what all share.
            return Some(out);
        }
        rest.push(balanced(&own, Expr::And));
    }
    out.push(balanced(&rest, Expr::Or));
    Some(out)
}

/// A condition on the columns `of` alone that holds wherever `e` does, if there is one.
fn weaker(e: &Expr, of: &impl Fn(usize) -> bool) -> Option<Expr> {
    match e {
        Expr::And(a, b) => match (weaker(a, of), weaker(b, of)) {
            (Some(a), Some(b)) => Some(Expr::And(a.into(), b.into())),
            (a, b) => a.or(b),
        },
        Expr::Or(a, b) => Some(Expr::Or(weaker(a, of)?.into(), weaker(b, of)?.into())),
        _ => {
            let (mut some, mut all) = (false, true);
            for_each_column(e, &mut |c| (some, all) = (true, all && of(c)));
            (some && all).then(|| e.clone())
        }
    }
}

/// Whether `p` compares two keys of a join, which are equal in all its rows.
fn is_key(p: &Expr, on: &[(usize, usize)], width: usize) -> bool {
    let Expr::Compare(CmpOp::Eq, a, b) = p else { return false };
    let (Expr::Column(a), Expr::Column(b)) = (&**a, &**b) else { return false };
    on.iter().any(|(l, r)| (*l, r + width) == (*a.min(b), *a.max(b)))
}

fn filter_all(n: Node, preds: Vec<Expr>) -> Node {
    if preds.is_empty() { n } else { n.filter(balanced(&preds, Expr::And)) }
}

fn shift_down(e: &Expr, by: usize) -> Expr {
    match e {
        Expr::Column(c) => Expr::Column(c - by),
        _ => map_children(e, &mut |c| shift_down(c, by)),
    }
}

fn is_bool(e: &Expr, b: bool) -> bool {
    matches!(e, Expr::Literal(_, Value::Bool(x)) if *x == b)
}

fn fold_named(exprs: &[(String, Expr)], input: &Schema) -> Vec<(String, Expr)> {
    exprs.iter().map(|(n, e)| (n.clone(), fold_field(e, input))).collect()
}

/// Fold an expression that defines an output column. Folding may prove it not
/// nullable, which would change the schema; then it stays as it was.
fn fold_field(e: &Expr, input: &Schema) -> Expr {
    let new = fold(e, input);
    if expr_field(&new, input) == expr_field(e, input) { new } else { e.clone() }
}

/// Simplify without changing the value or whether evaluation fails. An operand is
/// dropped only if it is infallible; a constant that would fail stays.
fn fold(e: &Expr, input: &Schema) -> Expr {
    let e = map_children(e, &mut |c| fold(c, input));
    let literal = |e: &Expr| matches!(e, Expr::Literal(..));
    let null = |e: &Expr| matches!(e, Expr::Literal(_, Value::Null));
    let safe = |e: &Expr| infallible(e, input);
    let kids = children(&e);
    if !kids.is_empty()
        && kids.iter().all(|c| literal(c))
        && let (Some(v), Ok((ty, _))) = (eval(&e, &[]), expr_field(&e, input))
    {
        return Expr::Literal(ty, v);
    }
    match &e {
        Expr::And(a, b) | Expr::Or(a, b) => {
            let absorbing = matches!(e, Expr::Or(..));
            for (x, y) in [(a, b), (b, a)] {
                if is_bool(x, !absorbing) {
                    return (**y).clone();
                }
                if is_bool(x, absorbing) && safe(y) {
                    return (**x).clone();
                }
            }
        }
        Expr::Not(a) => match &**a {
            Expr::Not(x) => return (**x).clone(),
            // Comparison is a total order, NaN included, so this is exact.
            Expr::Compare(op, x, y) => return Expr::Compare(negated(*op), x.clone(), y.clone()),
            _ => {}
        },
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) => {
            if ((null(a) && safe(b)) || (null(b) && safe(a)))
                && let Ok((ty, _)) = expr_field(&e, input)
            {
                return Expr::Literal(ty, Value::Null);
            }
        }
        // The branch not chosen would not have been evaluated either.
        Expr::If(c, a, b) if literal(c) => return if is_bool(c, true) { &**a } else { &**b }.clone(),
        Expr::IsNull(a) if safe(a) => {
            if let Ok((_, false)) = expr_field(a, input) {
                return Expr::Literal(DataType::Bool, Value::Bool(false));
            }
        }
        _ => {}
    }
    e
}

fn negated(op: CmpOp) -> CmpOp {
    match op {
        CmpOp::Eq => CmpOp::Ne,
        CmpOp::Ne => CmpOp::Eq,
        CmpOp::Lt => CmpOp::Ge,
        CmpOp::Le => CmpOp::Gt,
        CmpOp::Gt => CmpOp::Le,
        CmpOp::Ge => CmpOp::Lt,
    }
}
