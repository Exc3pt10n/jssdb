//! Choose the order of inner joins, and which side of each builds the hash table.
//!
//! A tree of inner joins on equal keys gives the same rows in any order. Between the joins
//! there may be projections that only pick columns and filters that cannot fail. Everything
//! else is a leaf. Keys that are equal through others count as equal too, so leaves can be
//! joined that the query relates only through a third.
//!
//! All ways to join connected leaves are compared by estimated work. As everywhere, the
//! estimates only decide what is faster.

use crate::estimate::{Estimator, Rel};
use crate::expr::{for_each_column, infallible};
use crate::reduce::{Reducer, has_join, map_inputs, rename};
use jssdb_jqir::{Expr, JoinKind, Node, node_width};
use jssdb_types::Result;
use std::collections::{BTreeMap, HashSet};

/// Queries with more leaves keep their order.
const MAX_LEAVES: usize = 12;
/// The same if more sets of leaves than this are connected, which bounds planning time.
const MAX_SETS: usize = 300;
/// A new order must take at most this part of the work of the old one.
const MAX_WORK: f64 = 0.9;

/// Work per row compared with looking one up, fitted to timings of the vectorized backend.
const INSERT_DENSE: f64 = 1.5;
const INSERT_HASHED: f64 = 3.0;
/// A build side that is not simply a table is copied first: per row, and per column of it.
const COPY: f64 = 1.0;
const COPY_COLUMN: f64 = 0.5;
/// Per row that a join returns.
const RETURN: f64 = 0.5;

/// The work of building a hash table over `rel`. `table`: it is a table as it is.
pub(crate) fn build_work(est: &Estimator, rel: &Rel, keys: &[usize], table: bool, columns: usize) -> f64 {
    let dense = matches!(keys, [k] if est.dense(rel, *k));
    let copied = if table { 0.0 } else { COPY + COPY_COLUMN * columns as f64 };
    rel.rows * (if dense { INSERT_DENSE } else { INSERT_HASHED } + copied)
}

/// A table with nothing done to it but picking columns.
pub(crate) fn is_table(n: &Node) -> bool {
    match n {
        Node::Scan { .. } => true,
        Node::Project { exprs, input } => picks(exprs) && is_table(input),
        _ => false,
    }
}

fn picks(exprs: &[(String, Expr)]) -> bool {
    exprs.iter().all(|(_, e)| matches!(e, Expr::Column(_)))
}

/// A set of leaves, one bit each.
type Set = u32;

/// How the query joins the leaves.
enum Shape {
    Leaf(usize),
    Join(Box<Shape>, Box<Shape>),
}

/// Columns are numbered through all leaves.
#[derive(Default)]
struct Tree {
    leaves: Vec<Node>,
    /// The first column of each leaf, and their number.
    starts: Vec<usize>,
    equal: Vec<(usize, usize)>,
    filters: Vec<Expr>,
}

/// The best way found to join a set of leaves.
struct Part {
    rel: Rel,
    cols: Vec<usize>,
    work: f64,
    /// The sides that probe and build; none for a leaf.
    sides: Option<(Set, Set)>,
    /// How many were tried.
    tried: usize,
}

impl Reducer<'_, '_> {
    /// Reorder all trees of joins in `n`, of whose columns those in `used` are read.
    pub fn reorder(&mut self, n: Node, used: &[bool]) -> Result<Node> {
        if !has_join(&n) {
            return Ok(n);
        }
        let mut failed = None;
        let mut below = |n: Node, used: &[bool]| self.reorder(n.clone(), used).unwrap_or_else(|e| {
            failed = Some(e);
            n
        });
        let n = if self::is_tree(&n) {
            map_leaves(n, &mut |leaf| {
                let all = vec![true; node_width(&leaf)];
                below(leaf, &all)
            })
        } else {
            let read: Option<Vec<&Expr>> = match &n {
                Node::Project { exprs, .. } => Some(exprs.iter().map(|(_, e)| e).collect()),
                Node::Aggregate { keys, aggs, .. } => {
                    Some(keys.iter().map(|(_, e)| e).chain(aggs.iter().filter_map(|a| a.arg.as_ref())).collect())
                }
                _ => None,
            };
            let mut columns = HashSet::new();
            read.iter().flatten().for_each(|e| for_each_column(e, &mut |c| _ = columns.insert(c)));
            let all = read.is_none();
            map_inputs(n, &mut |c| {
                let used: Vec<_> = (0..node_width(&c)).map(|i| all || columns.contains(&i)).collect();
                below(c, &used)
            })
        };
        if let Some(e) = failed {
            return Err(e);
        }
        if !is_tree(&n) {
            return Ok(n);
        }
        let mut tree = Tree::default();
        let (shape, cols) = self.flatten(&n, &mut tree)?;
        if !(3..=MAX_LEAVES).contains(&tree.leaves.len()) {
            return Ok(n);
        }
        Ok(self.best_order(&n, &tree, &shape, &cols, used)?.unwrap_or(n))
    }

    /// Take a tree apart. Returns the numbers of its columns.
    fn flatten(&self, n: &Node, out: &mut Tree) -> Result<(Shape, Vec<usize>)> {
        match n {
            Node::Join { on, left, right, .. } if is_tree(n) => {
                let ((l, mut cols), (r, more)) = (self.flatten(left, out)?, self.flatten(right, out)?);
                out.equal.extend(on.iter().map(|(a, b)| (cols[*a], more[*b])));
                cols.extend(more);
                return Ok((Shape::Join(l.into(), r.into()), cols));
            }
            Node::Project { exprs, input } if is_tree(n) => {
                let (shape, cols) = self.flatten(input, out)?;
                let one = |(_, e): &(String, Expr)| match e {
                    Expr::Column(c) => cols[*c],
                    _ => unreachable!("only picks columns"),
                };
                return Ok((shape, exprs.iter().map(one).collect()));
            }
            Node::Filter { predicate, input } if is_tree(n) && infallible(predicate, &self.schema(input)?) => {
                let (shape, cols) = self.flatten(input, out)?;
                out.filters.push(rename(predicate, &|c| cols[c]));
                return Ok((shape, cols));
            }
            _ => {}
        }
        let start = out.starts.last().map_or(0, |s| s + node_width(out.leaves.last().expect("has a start")));
        out.starts.push(start);
        out.leaves.push(n.clone());
        Ok((Shape::Leaf(out.leaves.len() - 1), (start..start + node_width(n)).collect()))
    }

    fn best_order(&mut self, n: &Node, tree: &Tree, shape: &Shape, out: &[usize], used: &[bool]) -> Result<Option<Node>> {
        let Some(keys) = tree.keys() else { return Ok(None) };
        let all: Set = (1 << tree.leaves.len()) - 1;
        // Where the columns of each filter come from.
        let from: Vec<Set> = tree.filters.iter().map(|f| tree.set_of(f)).collect();
        let mut parts = BTreeMap::new();
        for (i, leaf) in tree.leaves.iter().enumerate() {
            let Some((rel, _)) = self.cost(leaf) else { return Ok(None) };
            let cols = (tree.starts[i]..tree.starts[i] + node_width(leaf)).collect();
            parts.insert(1 << i, Part { rel, cols, work: 0.0, sides: None, tried: 0 });
        }
        if !self.est.complete {
            return Ok(None);
        }
        let read: HashSet<usize> = out.iter().zip(used).filter(|(_, u)| **u).map(|(c, _)| *c).collect();
        for size in 2..=tree.leaves.len() as u32 {
            let sets: Vec<Set> = parts.keys().copied().collect();
            for (a, b) in sets.iter().flat_map(|a| sets.iter().map(move |b| (*a, *b))) {
                if a & b != 0 || a.count_ones() + b.count_ones() != size {
                    continue;
                }
                let on = pairs(&keys, &parts[&a].cols, &parts[&b].cols);
                if on.is_empty() {
                    continue;
                }
                if !parts.contains_key(&(a | b)) {
                    if parts.len() == MAX_SETS {
                        return Ok(None);
                    }
                    let (l, r) = (&parts[&a], &parts[&b]);
                    let cols: Vec<_> = l.cols.iter().chain(&r.cols).copied().collect();
                    let join = Node::Join { kind: JoinKind::Inner, on, condition: None, left: nothing(), right: nothing() };
                    let mut rel = self.est.derive(&join, vec![l.rel.without_sample(), r.rel.without_sample()]);
                    for f in tree.filters_at(&from, a, b) {
                        let predicate = rename(f, &|c| place(&cols, c));
                        rel = self.est.derive(&Node::Filter { predicate, input: nothing() }, vec![rel]);
                    }
                    parts.insert(a | b, Part { rel, cols, work: f64::INFINITY, sides: None, tried: 0 });
                }
                let work = parts[&a].work + parts[&b].work + self.join_work(tree, &keys, &from, &read, &parts, a, b);
                let tried = parts[&(a | b)].tried;
                let take = match self.pick(tried + 1) {
                    Some(random) => random == 0,
                    None => work < parts[&(a | b)].work,
                };
                let part = parts.get_mut(&(a | b)).expect("just made");
                part.tried += 1;
                if take || part.sides.is_none() {
                    (part.work, part.sides) = (work, Some((a, b)));
                }
            }
        }
        let Some(best) = parts.get(&all) else { return Ok(None) };
        // Whoever joins without keys has no work to compare with.
        let now = self.work_of(tree, &keys, &from, &read, &parts, shape).map_or(f64::INFINITY, |w| w.1);
        if self.eager.is_none() && best.work > now * MAX_WORK {
            return Ok(None);
        }
        let mut names = HashSet::new();
        for leaf in &tree.leaves {
            names.extend(self.schema(leaf)?.fields.into_iter().map(|f| f.name));
        }
        // Projections between the joins may have made names unique.
        let unique = names.len() == tree.leaves.iter().map(node_width).sum::<usize>();
        let (joined, cols) = tree.build(&parts, &keys, &from, unique, all);
        let fields = self.schema(n)?.fields;
        let exprs = fields.into_iter().zip(out).map(|(f, c)| (f.name, Expr::Column(place(&cols, *c)))).collect();
        Ok(Some(Node::Project { exprs, input: joined.into() }))
    }

    /// The work of joining two parts, `b` being the build side, without what it takes to
    /// get them.
    #[allow(clippy::too_many_arguments)]
    fn join_work(&self, tree: &Tree, keys: &[Vec<usize>], from: &[Set], read: &HashSet<usize>, parts: &BTreeMap<Set, Part>, a: Set, b: Set) -> f64 {
        let (l, r) = (&parts[&a], &parts[&b]);
        let on: Vec<_> = pairs(keys, &l.cols, &r.cols).into_iter().map(|p| p.1).collect();
        let table = b.count_ones() == 1 && is_table(&tree.leaves[b.trailing_zeros() as usize]);
        let outside = |c: usize| tree.leaf_of(c) & b == 0;
        let needed = |c: &&usize| {
            read.contains(c)
                || keys.iter().any(|k| k.contains(c) && k.iter().any(|o| outside(*o)))
                || tree.filters.iter().zip(from).any(|(f, s)| s & !b != 0 && mentions(f, **c))
        };
        let columns = r.cols.iter().filter(needed).count();
        l.rel.rows + build_work(&self.est, &r.rel, &on, table, columns) + RETURN * parts[&(a | b)].rel.rows
    }

    /// The work of the order in the query, each join building on its better side.
    #[allow(clippy::too_many_arguments)]
    fn work_of(&self, tree: &Tree, keys: &[Vec<usize>], from: &[Set], read: &HashSet<usize>, parts: &BTreeMap<Set, Part>, s: &Shape) -> Option<(Set, f64)> {
        let (l, r) = match s {
            Shape::Leaf(i) => return Some((1 << i, 0.0)),
            Shape::Join(l, r) => (l, r),
        };
        let (a, x) = self.work_of(tree, keys, from, read, parts, l)?;
        let (b, y) = self.work_of(tree, keys, from, read, parts, r)?;
        if !parts.contains_key(&a) || !parts.contains_key(&b) || !parts.contains_key(&(a | b)) {
            return None;
        }
        let one = |a, b| self.join_work(tree, keys, from, read, parts, a, b);
        Some((a | b, x + y + one(a, b).min(one(b, a))))
    }
}

impl Tree {
    /// The sets of columns that must be equal. `None` if one leaf has two of a set, which no
    /// join would compare.
    fn keys(&self) -> Option<Vec<Vec<usize>>> {
        let mut sets: Vec<Vec<usize>> = Vec::new();
        for (a, b) in &self.equal {
            let mut new = vec![*a, *b];
            sets.retain_mut(|s| {
                let same = s.contains(a) || s.contains(b);
                if same {
                    new.append(s);
                }
                !same
            });
            new.sort_unstable();
            new.dedup();
            sets.push(new);
        }
        let apart = |s: &Vec<usize>| s.iter().map(|c| self.leaf_of(*c)).collect::<HashSet<_>>().len() == s.len();
        sets.iter().all(apart).then_some(sets)
    }

    fn leaf_of(&self, column: usize) -> Set {
        1 << (self.starts.partition_point(|s| *s <= column) - 1)
    }

    fn set_of(&self, f: &Expr) -> Set {
        let mut s = 0;
        for_each_column(f, &mut |c| s |= self.leaf_of(c));
        s
    }

    /// The filters that joining two sets makes possible.
    fn filters_at<'t>(&'t self, from: &'t [Set], a: Set, b: Set) -> impl Iterator<Item = &'t Expr> {
        // Those that read a single leaf, or nothing, are applied by its first join.
        let single = |s: Set, side: Set| s.count_ones() <= 1 && side.count_ones() == 1 && (s == side || s == 0 && side & 1 != 0);
        let now = move |s: Set| s & !(a | b) == 0 && (s & a != 0 && s & b != 0 || single(s, a) || single(s, b));
        self.filters.iter().zip(from).filter(move |(_, s)| now(**s)).map(|(f, _)| f)
    }

    fn build(&self, parts: &BTreeMap<Set, Part>, keys: &[Vec<usize>], from: &[Set], unique: bool, set: Set) -> (Node, Vec<usize>) {
        let part = &parts[&set];
        let Some((a, b)) = part.sides else {
            let leaf = self.leaves[set.trailing_zeros() as usize].clone();
            if unique {
                return (leaf, part.cols.clone());
            }
            let exprs = part.cols.iter().enumerate().map(|(i, c)| (format!("c{c}"), Expr::Column(i))).collect();
            return (Node::Project { exprs, input: leaf.into() }, part.cols.clone());
        };
        let (left, mut cols) = self.build(parts, keys, from, unique, a);
        let (right, more) = self.build(parts, keys, from, unique, b);
        let mut n = left.join(right, &pairs(keys, &cols, &more));
        cols.extend(more);
        for f in self.filters_at(from, a, b) {
            n = n.filter(rename(f, &|c| place(&cols, c)));
        }
        (n, cols)
    }
}

/// The columns to join on, as places in both lists.
fn pairs(keys: &[Vec<usize>], left: &[usize], right: &[usize]) -> Vec<(usize, usize)> {
    let one = |k: &Vec<usize>| Some((left.iter().position(|c| k.contains(c))?, right.iter().position(|c| k.contains(c))?));
    keys.iter().filter_map(one).collect()
}

fn place(cols: &[usize], c: usize) -> usize {
    cols.iter().position(|x| *x == c).expect("no column is lost")
}

fn mentions(e: &Expr, column: usize) -> bool {
    let mut found = false;
    for_each_column(e, &mut |c| found |= c == column);
    found
}

fn nothing() -> Box<Node> {
    Node::Union { inputs: vec![] }.into()
}

/// An inner join, maybe below projections and filters that can be taken apart.
fn is_tree(n: &Node) -> bool {
    match n {
        Node::Join { kind: JoinKind::Inner, condition: None, .. } => true,
        Node::Project { exprs, input } => picks(exprs) && is_tree(input),
        Node::Filter { input, .. } => is_tree(input),
        _ => false,
    }
}

fn map_leaves(n: Node, f: &mut dyn FnMut(Node) -> Node) -> Node {
    if is_tree(&n) { map_inputs(n, &mut |c| map_leaves(c, f)) } else { f(n) }
}
