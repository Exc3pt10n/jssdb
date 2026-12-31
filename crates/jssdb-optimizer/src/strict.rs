//! Turn left joins into inner ones where the rows that differ vanish later anyway.
//!
//! A left row without a partner gets NULL on the right. If a filter above, or the key of
//! another inner join, is never true for such a row, an inner join gives the same result.
//! Filters can then move to the right input, and the join can take part in reordering.

use crate::expr::{children, conjuncts, for_each_column, infallible, substitute, substituted_size};
use crate::reduce::rename;
use jssdb_jqir::{Catalog, Expr, JoinKind, Node, ValidatedPlan, node_schema, node_width};
use jssdb_types::{Result, Schema, Value};

/// Knowledge beyond this is dropped, which bounds planning time.
const MAX_KNOWN: usize = 64;
const MAX_SIZE: usize = 256;

pub(crate) struct Strict<'a> {
    pub plan: &'a ValidatedPlan,
    pub catalog: &'a dyn Catalog,
}

impl Strict<'_> {
    fn schema(&self, n: &Node) -> Result<Schema> {
        node_schema(n, self.plan, self.catalog)
    }

    /// `known` is true for all rows of `n` that matter: others may be left out, and nothing
    /// can fail between here and where they vanish.
    pub fn node(&self, n: Node, mut known: Vec<Expr>) -> Result<Node> {
        known.truncate(MAX_KNOWN);
        let none = |n: Box<Node>| -> Result<Box<Node>> { Ok(self.node(*n, vec![])?.into()) };
        Ok(match n {
            Node::Scan { .. } => n,
            Node::Filter { predicate, input } => {
                if infallible(&predicate, &self.schema(&input)?) {
                    let mut parts = vec![];
                    conjuncts(&predicate, &mut parts);
                    known.extend(parts.into_iter().cloned());
                } else {
                    known.clear();
                }
                Node::Filter { predicate, input: self.node(*input, known)?.into() }
            }
            Node::Project { exprs, input } => {
                let s = self.schema(&input)?;
                let with: Vec<Expr> = exprs.iter().map(|(_, e)| e.clone()).collect();
                let below = if with.iter().all(|e| infallible(e, &s)) {
                    known.iter().filter(|e| substituted_size(e, &with) <= MAX_SIZE).map(|e| substitute(e, &with)).collect()
                } else {
                    vec![]
                };
                Node::Project { exprs, input: self.node(*input, below)?.into() }
            }
            Node::Join { kind, on, condition, left, right } => self.join(kind, on, condition, *left, *right, known)?,
            Node::Union { inputs } => {
                Node::Union { inputs: inputs.into_iter().map(|n| self.node(n, known.clone())).collect::<Result<_>>()? }
            }
            Node::Sort { keys, input } => Node::Sort { keys, input: self.node(*input, known)?.into() },
            // Every row counts, or could fail.
            Node::Aggregate { keys, aggs, input } => Node::Aggregate { keys, aggs, input: none(input)? },
            Node::Window { partition, order, funcs, input } => Node::Window { partition, order, funcs, input: none(input)? },
            Node::Limit { count, skip, input } => Node::Limit { count, skip, input: none(input)? },
        })
    }

    fn join(&self, mut kind: JoinKind, on: Vec<(usize, usize)>, mut condition: Option<Expr>, left: Node, right: Node, known: Vec<Expr>) -> Result<Node> {
        let width = node_width(&left);
        if let Some(c) = &condition {
            let both = self.schema(&left)?.fields.into_iter().chain(self.schema(&right)?.fields).collect();
            if !infallible(c, &Schema::new(both)) {
                return Ok(Node::Join { kind, on, condition, left: self.node(left, vec![])?.into(), right: self.node(right, vec![])?.into() });
            }
        }
        let mut filter = None;
        if kind == JoinKind::Left && known.iter().any(|e| never(e, true, &|c| c >= width)) {
            kind = JoinKind::Inner;
            filter = condition.take();
        }
        // NULL never equals anything.
        let key = |c: usize| Expr::Not(Expr::IsNull(Expr::Column(c).into()).into());
        let (mut l, mut r): (Vec<Expr>, Vec<Expr>) = (vec![], on.iter().map(|(_, b)| key(*b)).collect());
        if matches!(kind, JoinKind::Inner | JoinKind::Semi) {
            l.extend(on.iter().map(|(a, _)| key(*a)));
        }
        for e in known.into_iter().chain(filter.clone()) {
            let (mut in_left, mut in_right) = (false, false);
            for_each_column(&e, &mut |c| if c < width { in_left = true } else { in_right = true });
            if !in_right {
                l.push(e);
            } else if !in_left && kind == JoinKind::Inner {
                r.push(rename(&e, &|c| c - width));
            }
        }
        let n = Node::Join { kind, on, condition, left: self.node(left, l)?.into(), right: self.node(right, r)?.into() };
        Ok(match filter {
            Some(f) => n.filter(f),
            None => n,
        })
    }
}

/// Is `e` surely NULL if the columns in `gone` are?
fn is_null(e: &Expr, gone: &impl Fn(usize) -> bool) -> bool {
    match e {
        Expr::Column(c) => gone(*c),
        Expr::Literal(_, v) => v.is_null(),
        Expr::IsNull(_) => false,
        // False and NULL is false.
        Expr::And(a, b) | Expr::Or(a, b) => is_null(a, gone) && is_null(b, gone),
        Expr::If(c, a, b) => {
            let (a, b) = (is_null(a, gone), is_null(b, gone));
            a && b || b && never(c, true, gone)
        }
        _ => children(e).into_iter().any(|c| is_null(c, gone)),
    }
}

/// Is `e` surely not `value` if the columns in `gone` are NULL?
fn never(e: &Expr, value: bool, gone: &impl Fn(usize) -> bool) -> bool {
    let one = |e: &Expr| never(e, value, gone);
    is_null(e, gone)
        || match e {
            Expr::Literal(_, Value::Bool(b)) => *b != value,
            Expr::Not(a) => never(a, !value, gone),
            Expr::IsNull(a) => !value && is_null(a, gone),
            Expr::And(a, b) if value => one(a) || one(b),
            Expr::Or(a, b) if !value => one(a) || one(b),
            Expr::And(a, b) | Expr::Or(a, b) => one(a) && one(b),
            Expr::If(c, a, b) => (one(a) || never(c, true, gone)) && one(b),
            _ => false,
        }
}
