//! When queries use the codes of texts that `Column::code_text` makes, and when it does.

use crate::memory::Memory;
use jssdb_jqir::{AggFunc, Expr, JoinKind, Node};
use jssdb_storage::{Column, Database};
use jssdb_types::{Cancel, Result};

/// A column of a table, by name and position.
pub(crate) type Place<'p> = (&'p str, usize);

/// The columns that a plan groups by and reads otherwise only in ways that codes do not slow down. Makes codes for
/// those by which queries have grouped for long. Whoever cannot make them runs without.
pub(crate) fn prepare<'p>(plan: &'p Node, db: &Database, threads: usize, memory: &Memory, cancel: &Cancel) -> Result<Vec<Place<'p>>> {
    let mut uses = Uses::default();
    uses.add(plan);
    let Uses { mut grouped, slow } = uses;
    grouped.sort_unstable();
    grouped.dedup();
    grouped.retain(|c| !slow.contains(c));
    for c in columns(&grouped, db) {
        let Some(making) = c.wants_codes(threads) else { continue };
        let cancel_making = match cancel.time_left() {
            None => cancel.clone(),
            // The query itself must still have twice the time that any needed so far, and as much as making the codes may take.
            Some(left) => {
                let most = left.saturating_sub(2 * making.query) / 2;
                if 2 * making.time > most {
                    continue;
                }
                cancel.with_timeout(most)
            }
        };
        // Never at the expense of other columns, which would have to be read again.
        let room = db.room();
        if making.bytes <= room / 4 && db.releasable_bytes().saturating_add(making.bytes) <= room && memory.has_plenty(making.bytes)
            // The query itself does not hold anything yet.
            && c.code_text(threads, memory.limit(), &cancel_making).is_err()
        {
            cancel.check()?;
        }
    }
    Ok(grouped)
}

/// Those that exist.
pub(crate) fn columns<'a>(places: &[Place], db: &'a Database) -> impl Iterator<Item = &'a Column> {
    places.iter().filter_map(|(table, i)| db.table(table)?.columns().get(*i))
}

/// What a plan does with the columns of its tables.
#[derive(Default)]
struct Uses<'p> {
    grouped: Vec<Place<'p>>,
    /// Read in a way for which plain text is better: every other use would look up the text of each row in a large dictionary.
    slow: Vec<Place<'p>>,
}

impl<'p> Uses<'p> {
    fn add(&mut self, n: &'p Node) {
        match n {
            Node::Scan { .. } => {}
            Node::Filter { predicate, input } => {
                self.expr(predicate, input);
                self.add(input);
            }
            Node::Project { exprs, input } => {
                exprs.iter().filter(|(_, e)| !matches!(e, Expr::Column(_))).for_each(|(_, e)| self.expr(e, input));
                self.add(input);
            }
            Node::Aggregate { keys, aggs, input } => {
                for (_, e) in keys {
                    match e {
                        Expr::Column(c) => origin(input, *c, true, &mut |t, i| self.grouped.push((t, i))),
                        _ => self.expr(e, input),
                    }
                }
                for a in aggs {
                    match (&a.func, &a.arg) {
                        // Does not look at the text.
                        (AggFunc::Count, None | Some(Expr::Column(_))) => {}
                        _ => a.args().for_each(|e| self.expr(e, input)),
                    }
                }
                self.add(input);
            }
            Node::Join { on, condition, left, right, .. } => {
                for (l, r) in on {
                    self.slow(left, *l);
                    self.slow(right, *r);
                }
                if let Some(e) = condition {
                    self.expr_of(e, &mut |s, c| match c.checked_sub(width(left)) {
                        None => s.slow(left, c),
                        Some(c) => s.slow(right, c),
                    });
                }
                self.add(left);
                self.add(right);
            }
            Node::Union { inputs } => inputs.iter().for_each(|i| self.add(i)),
            Node::Window { partition, order, funcs, input } => {
                let all = partition.iter().copied().chain(order.iter().map(|k| k.column)).chain(funcs.iter().filter_map(|f| f.arg));
                all.for_each(|c| self.slow(input, c));
                self.add(input);
            }
            Node::Sort { keys, input } => {
                // Groups are sorted faster by codes, single rows are not.
                keys.iter().for_each(|k| origin(input, k.column, false, &mut |t, i| self.slow.push((t, i))));
                self.add(input);
            }
            Node::Limit { input, .. } => self.add(input),
        }
    }

    fn slow(&mut self, input: &'p Node, c: usize) {
        origin(input, c, true, &mut |t, i| self.slow.push((t, i)));
    }

    fn expr(&mut self, e: &Expr, input: &'p Node) {
        self.expr_of(e, &mut |s, c| s.slow(input, c));
    }

    /// Call `slow` for the columns in an expression that are not only compared with a constant or NULL.
    fn expr_of(&mut self, e: &Expr, slow: &mut dyn FnMut(&mut Self, usize)) {
        match e {
            Expr::Column(c) => slow(self, *c),
            Expr::Literal(..) => {}
            Expr::Compare(_, a, b) if matches!((&**a, &**b), (Expr::Column(_), Expr::Literal(..)) | (Expr::Literal(..), Expr::Column(_))) => {}
            Expr::IsNull(a) if matches!(**a, Expr::Column(_)) => {}
            Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => {
                self.expr_of(a, slow);
                self.expr_of(b, slow);
            }
            Expr::If(c, a, b) => [c, a, b].into_iter().for_each(|e| self.expr_of(e, slow)),
            Expr::Long(_, args) | Expr::Call(_, args) => args.iter().for_each(|e| self.expr_of(e, slow)),
            Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a)
            | Expr::FromText(_, a) | Expr::Round(_, a) => self.expr_of(a, slow),
        }
    }
}

/// Where a column of a node comes from. Through a grouping only if `groups` is set.
fn origin<'p>(n: &'p Node, c: usize, groups: bool, f: &mut dyn FnMut(&'p str, usize)) {
    let mut through = |e: Option<&(String, Expr)>, input: &'p Node| if let Some((_, Expr::Column(c))) = e { origin(input, *c, groups, f) };
    match n {
        Node::Scan { table, columns, .. } => if let Some(i) = columns.get(c) { f(table, *i) },
        Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => origin(input, c, groups, f),
        Node::Project { exprs, input } => through(exprs.get(c), input),
        Node::Aggregate { keys, input, .. } => if groups { through(keys.get(c), input) },
        Node::Window { input, .. } => if c < width(input) { origin(input, c, groups, f) },
        Node::Join { left, right, .. } => match c.checked_sub(width(left)) {
            None => origin(left, c, groups, f),
            Some(c) => origin(right, c, groups, f),
        },
        Node::Union { inputs } => inputs.iter().for_each(|i| origin(i, c, groups, f)),
    }
}

/// The number of columns.
fn width(n: &Node) -> usize {
    match n {
        Node::Scan { columns, .. } => columns.len(),
        Node::Project { exprs, .. } => exprs.len(),
        Node::Aggregate { keys, aggs, .. } => keys.len() + aggs.len(),
        Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => width(input),
        Node::Window { input, funcs, .. } => width(input) + funcs.len(),
        Node::Join { left, kind: JoinKind::Semi | JoinKind::Anti, .. } => width(left),
        Node::Join { left, right, .. } => width(left) + width(right),
        Node::Union { inputs } => inputs.first().map_or(0, width),
    }
}
