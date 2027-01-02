use crate::parser::{Ast, BEFORE, Calendar, Directions, Distance, Edge, Func, Function, HERE, Input, Item, Join, Kind, Pivot, Recursive, Select, Source, Unpivot, Window, WindowCall, clip, for_each_column, parse_select};
use crate::{Query, Res, semantic, too_large, unsupported};
use jssdb_jqir::{AggFunc, Aggregate, ArithOp, CallFn, Catalog, CmpOp, DatePart, Expr, Frame, FrameFunc, FrameUnit, JoinKind, LongFn, MAX_DEPTH, MAX_NODES, Node, Plan, Recursion, Share, SortKey, TextFn, WindowFunc, Windowed, ZoneFn, build};
use crate::lexer::lex;
use crate::params::Inferred;
use crate::types::{Step, Type, Unit};
use jssdb_types::{DataType, Reading, Rounding, Value, View, decimal, long, time};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

/// Bounds total work, including re-binding and the copies BETWEEN and IN make,
/// so that a short query cannot expand exponentially.
const MAX_WORK: usize = 1_000_000;

/// Names and types.
type Columns = Vec<(String, Type)>;

/// Where the columns of subqueries in HAVING start until the grouping has been built.
const LATE: usize = 1 << 32;
/// From here on, columns stand for the results of window functions.
const WINDOW: usize = 1 << 33;
/// The whole partition, whatever the order.
const EVERY_ROW: Frame = Frame { unit: FrameUnit::Rows, from: jssdb_jqir::Edge::First, to: jssdb_jqir::Edge::Last };

/// `SELECT *` from a table or view.
pub fn compile_all(name: &str, catalog: &dyn Catalog) -> Res<Query> {
    compile(&Select::all_of(Input::Table(name.into()), 0), catalog)
}

pub fn compile(select: &Select, catalog: &dyn Catalog) -> Res<Query> {
    let mut c = Compiler::new(catalog);
    let r = c.select(select, None)?;
    let meanings = r.columns.iter().map(|(_, t)| t.meaning()).collect();
    Ok(Query { plan: c.plan(r.node), hidden: r.hidden, meanings, clock: false })
}

/// A query whose first columns have the given types, for a table that gets its rows. Its order stays.
pub fn compile_rows(at: usize, select: &Select, types: &[Type], catalog: &dyn Catalog) -> Res<Plan> {
    let mut c = Compiler::new(catalog);
    let r = c.part(select, None, true)?;
    let n = r.columns.len();
    if n != types.len() {
        return semantic(at, format!("{} columns need a value, but the query has {n}", types.len()));
    }
    let mut exprs = Vec::new();
    for (i, to) in types.iter().enumerate() {
        let ty = (!r.untyped.contains(&i)).then_some(r.columns[i].1);
        exprs.push(c.stored(at, Bound { expr: build::col(i), ty, fallible: false, size: 1, param: None }, *to)?.expr);
    }
    if exprs.iter().enumerate().all(|(i, e)| *e == build::col(i)) {
        return Ok(c.plan(r.node));
    }
    // A projection has no order, so the old columns stay to sort by them again.
    let keys = match &r.node {
        Node::Sort { keys, .. } => Some(keys.clone()),
        Node::Limit { input, .. } => match &**input {
            Node::Sort { keys, .. } => Some(keys.clone()),
            _ => None,
        },
        _ => None,
    };
    if keys.is_some() {
        exprs.extend((0..n + r.hidden).map(build::col));
    }
    let exprs = exprs.into_iter().enumerate().map(|(i, e)| (format!("c{i}"), e)).collect();
    let mut node = Node::Project { exprs, input: r.node.into() };
    if let Some(mut keys) = keys {
        keys.iter_mut().for_each(|k| k.column += n);
        node = node.sort(keys);
    }
    Ok(c.plan(node))
}

/// Constant expressions of the given types, each with its size.
pub fn compile_values(rows: &[(usize, Vec<Ast>)], types: &[Type], catalog: &dyn Catalog) -> Res<Vec<Vec<(Expr, usize)>>> {
    let mut c = Compiler::new(catalog);
    let scope = Scope { tables: vec![], columns: vec![], merged: vec![], parent: None };
    let mut out = Vec::new();
    for (at, row) in rows {
        if row.len() != types.len() {
            return semantic(*at, format!("{} columns need a value, but there are {}", types.len(), row.len()));
        }
        let mut values = Vec::new();
        for (a, to) in row.iter().zip(types) {
            let b = c.bind(a, &mut Context::Rows { scope: &scope, tables: 0, clause: "VALUES" })?;
            let b = c.stored(a.pos, b, *to)?;
            values.push((b.expr, b.size));
        }
        out.push(values);
    }
    Ok(out)
}

/// A compiled SELECT. The node's columns are `columns`, then `hidden` more.
struct Relation {
    node: Node,
    columns: Vec<(String, Type)>,
    hidden: usize,
    /// Columns that are only NULL, whose type is a mere default. See `Compiler::part`.
    untyped: Vec<usize>,
}

struct Column {
    source: usize,
    name: String,
    ty: Type,
    nullable: bool,
    used: bool,
    /// Position in the node being built, once its source has been placed.
    at: usize,
}

/// Columns that USING has made one.
struct Merged {
    /// The source behind which USING stands.
    source: usize,
    name: String,
    /// The value is the first of these columns that is not NULL.
    value: Vec<usize>,
    /// The same for the sources before.
    before: Vec<usize>,
    here: usize,
    /// All columns that the name no longer stands for alone.
    parts: Vec<usize>,
}

struct Scope<'p> {
    tables: Vec<Option<String>>,
    columns: Vec<Column>,
    /// Later ones can contain earlier ones.
    merged: Vec<Merged>,
    /// Of the query around a subquery, whose rows the subquery's WHERE may refer to.
    parent: Option<&'p Scope<'p>>,
}

/// Give the first columns new names.
fn rename(pos: usize, rel: &mut Relation, names: &[String]) -> Res<()> {
    if names.len() > rel.columns.len() {
        return semantic(pos, format!("more column names than the {} columns", rel.columns.len()));
    }
    rel.columns.iter_mut().zip(names).for_each(|((n, _), new)| n.clone_from(new));
    let mut seen = HashSet::new();
    if let Some((n, _)) = rel.columns.iter().find(|(n, _)| !names.is_empty() && !seen.insert(n)) {
        return semantic(pos, format!("column name '{}' is used twice", clip(n)));
    }
    Ok(())
}

/// A plan under construction, with its column names.
struct Rows {
    node: Node,
    names: Vec<String>,
}

/// A subquery used as a value: at most one row for each combination of its keys.
struct Scalar {
    rows: Rows,
    /// Pairs of an expression over the rows around the subquery and a column of `rows`.
    keys: Vec<(Expr, usize)>,
    /// Over the columns of `rows`, which are NULL if there is no row.
    value: Bound,
}

#[derive(Clone)]
struct Bound {
    expr: Expr,
    /// `None` for a NULL literal whose type the context decides.
    ty: Option<Type>,
    /// Contains integer arithmetic, also behind a decimal or date, the only thing that can raise an error.
    fallible: bool,
    size: usize,
    /// A parameter without a value. If it has no type yet, it gets that of its use.
    param: Option<(usize, Inferred)>,
}

impl Bound {
    /// Give a type to a NULL literal or parameter that has none.
    fn adopt(self, ty: Type) -> Bound {
        if let Some((n, types)) = &self.param {
            types.set(*n, ty);
        }
        Bound { expr: null(ty), ty: Some(ty), param: None, ..self }
    }
}

/// Window functions over the same partitions in the same order.
struct Over {
    partition: Vec<Expr>,
    /// With whether it is descending and whether NULL comes first.
    order: Vec<(Expr, bool, bool)>,
    /// Each with its number among all window functions of the query.
    funcs: Vec<(usize, WindowFunc, Option<Expr>)>,
}

impl Over {
    fn exprs(&mut self) -> impl Iterator<Item = &mut Expr> {
        let order = self.order.iter_mut().map(|(e, ..)| e);
        self.partition.iter_mut().chain(order).chain(self.funcs.iter_mut().filter_map(|(_, _, a)| a.as_mut()))
    }
}

/// `Avg` never gets here, since it is a sum and a count.
type Agg = (Func, Vec<Expr>, Type);

/// What column names refer to.
enum Context<'a> {
    /// Rows of the first `tables` sources. The text names the clause.
    Rows { scope: &'a Scope<'a>, tables: usize, clause: &'static str },
    /// Pairs of a row around a subquery, `width` columns wide, and a row of the subquery.
    Both { scope: &'a Scope<'a>, width: usize },
    /// The output of an aggregation: `keys`, then `aggs`.
    Groups { scope: &'a Scope<'a>, keys: &'a [Bound], aggs: &'a mut Vec<Agg> },
}

struct Output {
    name: String,
    /// With an alias.
    named: bool,
    bound: Bound,
}

struct Compiler<'a> {
    catalog: &'a dyn Catalog,
    work: usize,
    /// The subqueries in the expression being bound, by position.
    values: HashMap<usize, Bound>,
    /// What SELECT has named, while QUALIFY is bound.
    aliases: Vec<(String, Bound)>,
    /// The keys of GROUP BY that are names, and which of the different keys they are.
    key_names: Vec<(String, usize)>,
    recursions: Vec<Recursion>,
    /// Table and columns of recursive definitions, by number.
    computed: HashMap<usize, (String, Vec<(String, Type)>)>,
    /// The queries of the views read so far, and how deeply they nest.
    views: HashMap<String, Rc<(Select, usize)>>,
    /// The views being compiled, each read by the one before it.
    open_views: Vec<String>,
}

/// The cost of copying a plan.
fn node_weight(n: &Node) -> usize {
    fn expr(e: &Expr) -> usize {
        1 + match e {
            Expr::Column(_) => 0,
            Expr::Literal(_, v) => weight(v),
            Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => expr(a),
            Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => expr(a) + expr(b),
            Expr::If(c, a, b) => expr(c) + expr(a) + expr(b),
            Expr::Long(_, args) | Expr::Call(_, args) => args.iter().map(expr).sum(),
        }
    }
    let named = |es: &[(String, Expr)]| es.iter().map(|(n, e)| 1 + n.len() / 64 + expr(e)).sum::<usize>();
    1 + match n {
        Node::Scan { columns, .. } => columns.len() / 8,
        Node::Filter { predicate, input } => expr(predicate) + node_weight(input),
        Node::Project { exprs, input } => named(exprs) + node_weight(input),
        Node::Aggregate { keys, aggs, input } => {
            let aggs = aggs.iter().map(|a| 1 + a.args().map(expr).sum::<usize>()).sum::<usize>();
            named(keys) + aggs + node_weight(input)
        }
        Node::Join { on, condition, left, right, .. } => {
            on.len() + condition.as_ref().map_or(0, expr) + node_weight(left) + node_weight(right)
        }
        Node::Union { inputs } => inputs.iter().map(node_weight).sum(),
        Node::Window { partition, order, funcs, input } => partition.len() + order.len() + funcs.len() + node_weight(input),
        Node::Sort { keys, input } => keys.len() + node_weight(input),
        Node::Limit { input, .. } => node_weight(input),
    }
}

fn weight(v: &Value) -> usize {
    if let Value::Utf8(s) = v { 1 + s.len() / 64 } else { 1 }
}

/// Balanced, because plan depth is limited. AND and OR evaluate every operand
/// and are associative, so the shape cannot matter.
fn balanced(mut es: Vec<Expr>, join: fn(Expr, Expr) -> Expr) -> Expr {
    while es.len() > 1 {
        let mut it = es.into_iter();
        let mut half = Vec::new();
        while let Some(a) = it.next() {
            half.push(match it.next() {
                Some(b) => join(a, b),
                None => a,
            });
        }
        es = half;
    }
    es.pop().expect("callers pass at least one expression")
}

/// `Value` equality alone would identify 0.0 with -0.0, and dividing by them differs.
fn same<T: PartialEq + std::fmt::Debug>(a: &T, b: &T) -> bool {
    a == b && format!("{a:?}") == format!("{b:?}")
}

fn conjuncts<'a>(a: &'a Ast, out: &mut Vec<&'a Ast>) {
    match &a.kind {
        Kind::And(v) => v.iter().for_each(|a| conjuncts(a, out)),
        _ => out.push(a),
    }
}

/// The subqueries in an expression, without those inside aggregates or other subqueries.
fn subqueries<'a>(a: &'a Ast, out: &mut Vec<(&'a Ast, &'a Select)>) {
    if !a.has_subquery || matches!(a.kind, Kind::Aggregate(..)) {
        return;
    }
    if let Kind::Scalar(s) | Kind::Exists(s) | Kind::InSelect(_, s) = &a.kind {
        out.push((a, s));
    }
    a.kind.children().into_iter().for_each(|c| subqueries(c, out));
}

/// Only subqueries used as values. One that is read twice, such as in the definition of a window, is computed once.
fn only_values(found: &mut Vec<(&Ast, &Select)>) {
    let mut seen = HashSet::new();
    found.retain(|(a, _)| matches!(a.kind, Kind::Scalar(_)) && seen.insert(a.pos));
}

/// The window functions in an expression, without those inside subqueries.
fn windows<'a>(a: &'a Ast, out: &mut Vec<(usize, &'a Window)>) {
    if !a.has_window {
        return;
    }
    if let Kind::Window(w) = &a.kind {
        out.push((a.pos, w));
    }
    a.kind.children().into_iter().for_each(|c| windows(c, out));
}

/// A column as an item of SELECT.
fn selected(a: &Ast) -> Item {
    let Kind::Column { name, .. } = &a.kind else { unreachable!("only columns") };
    Item::Expr { ast: a.clone(), alias: None, name: name.clone() }
}

fn is_grouped(s: &Select) -> bool {
    let in_items = |i: &Item| matches!(i, Item::Expr { ast, .. } if ast.has_aggregate);
    let filter = s.qualify.as_ref().is_some_and(|a| a.has_aggregate);
    !s.group.is_empty() || s.sets.is_some() || s.having.is_some() || filter || s.items.iter().any(in_items) || s.last().any(|a| a.has_aggregate)
}

/// Whether all but SELECT, FROM and WHERE is missing, apart from grouping. DISTINCT does not
/// count, since it changes neither what EXISTS and IN find nor a single row.
fn is_plain(s: &Select) -> bool {
    let window = |i: &Item| matches!(i, Item::Expr { ast, .. } if ast.has_window);
    !s.items.iter().any(window) && s.on.is_empty() && s.group.is_empty() && s.sets.is_none() && s.having.is_none() && s.qualify.is_none() && s.order.is_empty() && s.limit.is_none() && s.offset == 0
}

fn replace_columns(e: Expr, f: &dyn Fn(usize) -> Expr) -> Expr {
    let g = |x: Box<Expr>| Box::new(replace_columns(*x, f));
    match e {
        Expr::Column(i) => f(i),
        Expr::Literal(..) => e,
        Expr::Arith(op, a, b) => Expr::Arith(op, g(a), g(b)),
        Expr::Compare(op, a, b) => Expr::Compare(op, g(a), g(b)),
        Expr::And(a, b) => Expr::And(g(a), g(b)),
        Expr::Or(a, b) => Expr::Or(g(a), g(b)),
        Expr::Not(a) => Expr::Not(g(a)),
        Expr::IsNull(a) => Expr::IsNull(g(a)),
        Expr::ToF64(a) => Expr::ToF64(g(a)),
        Expr::If(c, a, b) => Expr::If(g(c), g(a), g(b)),
        Expr::Text(t, a) => Expr::Text(t, g(a)),
        Expr::DatePart(p, a) => Expr::DatePart(p, g(a)),
        Expr::Zone(z, a) => Expr::Zone(z, g(a)),
        Expr::Long(w, args) => Expr::Long(w, args.into_iter().map(|a| replace_columns(a, f)).collect()),
        Expr::Call(c, args) => Expr::Call(c, args.into_iter().map(|a| replace_columns(a, f)).collect()),
        Expr::Concat(a, b) => Expr::Concat(g(a), g(b)),
        Expr::ToText(m, a) => Expr::ToText(m, g(a)),
        Expr::FromText(r, a) => Expr::FromText(r, g(a)),
        Expr::Round(r, a) => Expr::Round(r, g(a)),
    }
}

fn moved(b: Bound, by: usize) -> Bound {
    Bound { expr: replace_columns(b.expr, &|i| build::col(i + by)), ..b }
}

impl Rows {
    /// With columns that hold the expressions. Without any expression that is a constant,
    /// so that in a join every row meets every other.
    fn keyed(mut self, exprs: Vec<Expr>) -> (Rows, Vec<usize>) {
        let mut extra = Vec::new();
        let mut at = Vec::new();
        let constant = exprs.is_empty().then(|| build::int(1));
        for e in exprs.into_iter().chain(constant) {
            at.push(match e {
                Expr::Column(i) => i,
                e => {
                    extra.push(e);
                    self.names.len() + extra.len() - 1
                }
            });
        }
        if !extra.is_empty() {
            let mut exprs = columns_in_order(self.names.clone());
            let names = unused(&self.names, extra.len());
            exprs.extend(names.iter().cloned().zip(extra));
            self = Rows { node: Node::Project { exprs, input: self.node.into() }, names: [self.names, names].concat() };
        }
        (self, at)
    }

    /// Under names that `other` does not have.
    fn beside(self, other: &Rows) -> Rows {
        let names = unused(&other.names, self.names.len());
        Rows { node: Node::Project { exprs: columns_in_order(names.clone()), input: self.node.into() }, names }
    }

    /// Append the columns of a subquery. The value then refers to the result.
    fn with(self, s: Scalar) -> (Rows, Bound) {
        let (outer, inner): (Vec<_>, Vec<_>) = s.keys.into_iter().map(|(o, i)| (o, build::col(i))).unzip();
        let (left, l) = self.keyed(outer);
        let (right, r) = s.rows.keyed(inner);
        let right = right.beside(&left);
        let on: Vec<_> = l.into_iter().zip(r).collect();
        let value = moved(s.value, left.names.len());
        let node = left.node.join_as(JoinKind::Left, right.node, &on, None);
        (Rows { node, names: [left.names, right.names].concat() }, value)
    }
}

/// `n` names that are not among `names`.
fn unused(names: &[String], n: usize) -> Vec<String> {
    let taken = |prefix: &str| names.iter().any(|n| n.starts_with(prefix));
    let prefix = (0..).map(|i| format!("q{i}.")).find(|p| !taken(p)).expect("names are finite");
    (0..n).map(|i| format!("{prefix}{i}")).collect()
}

/// Not known of anything but columns of tables and literals.
fn never_null(b: &Bound, scope: &Scope) -> bool {
    match &b.expr {
        Expr::Column(i) => scope.columns.iter().any(|c| c.used && c.at == *i && !c.nullable),
        Expr::Literal(_, v) => *v != Value::Null,
        _ => false,
    }
}

/// For each group the `value` that most rows have. Of several such values it is the smallest, so that
/// results do not change from run to run. Yields the keys and then `name`.
fn mode(keys: &[(String, Expr)], (value, ty): (Expr, Type), name: String, input: Node) -> Node {
    let n = keys.len();
    let found = Aggregate { name: "by".into(), func: AggFunc::Count, arg: Some(value.clone()), by: None };
    let by_value = keys.iter().cloned().chain([("value".to_string(), value)]).collect();
    let values = Node::Aggregate { keys: by_value, aggs: vec![found], input: input.into() };
    let (v, by) = (build::col(n), build::col(n + 1));
    let counts = build::not(build::or(build::is_null(v.clone()), build::is_null(by.clone())));
    let columns = || (0..n).map(|i| (keys[i].0.clone(), build::col(i)));
    // A group stays even if none of its rows count.
    let value = build::if_else(counts.clone(), v, null(ty));
    let used = columns().chain([("value".to_string(), value), ("by".to_string(), by), ("counts".to_string(), counts)]).collect();
    let key = |column, descending| SortKey { column, descending, nulls_first: false };
    let order = vec![key(n + 2, true), key(n + 1, true), key(n, false)];
    let number = Windowed { name: "number".into(), func: WindowFunc::RowNumber, arg: None };
    let first = Node::Project { exprs: used, input: values.into() }
        .window(&(0..n).collect::<Vec<_>>(), order, vec![number])
        .filter(build::cmp(CmpOp::Eq, build::col(n + 3), build::int(1)));
    if n == 0 {
        // One row also without input.
        let only = Aggregate { name, func: AggFunc::Max, arg: Some(build::col(0)), by: None };
        return Node::Aggregate { keys: vec![], aggs: vec![only], input: first.into() };
    }
    let exprs = columns().chain([(name.clone(), build::col(n))]).collect();
    Node::Project { exprs, input: first.into() }
}

/// For each group its texts one after the other, sorted by `order` and then by themselves, so that results do not
/// change from run to run. Yields the keys and then `name`.
fn collect(keys: &[(String, Expr)], text: Expr, order: Vec<Expr>, distinct: bool, to: Directions, name: String, input: Node) -> Node {
    let n = keys.len();
    let sorts = order.len();
    let exprs = keys.iter().cloned().chain([("text".to_string(), text)]);
    let exprs: Vec<_> = exprs.chain(order.into_iter().enumerate().map(|(i, e)| (format!("by{i}"), e))).collect();
    let rows = match distinct {
        true => Node::Aggregate { keys: exprs, aggs: vec![], input: input.into() },
        false => Node::Project { exprs, input: input.into() },
    };
    let key = |i: usize| SortKey { column: n + 1 + i, descending: to.descending >> i & 1 == 1, nulls_first: to.nulls_first >> i & 1 == 1 };
    let last = SortKey { column: n, descending: false, nulls_first: false };
    let all = Windowed { name: "all".into(), func: WindowFunc::Collect, arg: Some(n) };
    let together = rows.window(&(0..n).collect::<Vec<_>>(), (0..sorts).map(key).chain([last]).collect(), vec![all]);
    let only = Aggregate { name, func: AggFunc::Max, arg: Some(build::col(n + 1 + sorts)), by: None };
    Node::Aggregate { keys: (0..n).map(|i| (keys[i].0.clone(), build::col(i))).collect(), aggs: vec![only], input: together.into() }
}

/// For each group the first of its sorted values with at least this share of them up to it. Yields the keys and then `name`.
/// Numbers have an aggregate for that.
fn quantile(keys: &[(String, Expr)], (value, ty): (Expr, Type), share: Share, name: String, input: Node) -> Node {
    use build::{arith, cmp, col, if_else, int};
    let n = keys.len();
    let all: Vec<_> = (0..n).collect();
    let call = |name: &str, func, arg| Windowed { name: name.into(), func, arg };
    let exprs = keys.iter().cloned().chain([("value".to_string(), value)]).collect();
    let key = SortKey { column: n, descending: false, nulls_first: false };
    // Behind the value, how many there are in the group, and the number of each. NULLs come last.
    let numbered = Node::Project { exprs, input: input.into() }
        .window(&all, vec![key], vec![call("count", WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Count), EVERY_ROW), Some(n)), call("number", WindowFunc::RowNumber, None)]);
    let steps = arith(ArithOp::Mul, col(n + 1), int(share.part));
    let up = arith(ArithOp::Div, arith(ArithOp::Add, steps, int(share.whole - 1)), int(share.whole));
    let place = if share.part == 0 { int(1) } else { up };
    let found = Aggregate { name, func: AggFunc::Max, arg: Some(if_else(cmp(CmpOp::Eq, col(n + 2), place), col(n), null(ty))), by: None };
    Node::Aggregate { keys: (0..n).map(|i| (keys[i].0.clone(), col(i))).collect(), aggs: vec![found], input: numbered.into() }
}

fn together(mut nodes: Vec<Node>) -> Node {
    if nodes.len() == 1 { nodes.remove(0) } else { Node::Union { inputs: nodes } }
}

fn columns_in_order(names: Vec<String>) -> Vec<(String, Expr)> {
    names.into_iter().enumerate().map(|(i, n)| (n, build::col(i))).collect()
}

/// Give every output a distinct name: a repeated `x` becomes `x_1`, `x_2`, ...
fn distinct_names(names: Vec<String>) -> Vec<String> {
    let mut taken: HashSet<String> = names.iter().cloned().collect();
    let mut seen = HashSet::new();
    let mut next = HashMap::<String, usize>::new();
    names
        .into_iter()
        .map(|n| {
            if seen.insert(n.clone()) {
                return n;
            }
            let i = next.entry(n.clone()).or_insert(1);
            loop {
                let candidate = format!("{n}_{i}");
                *i += 1;
                if taken.insert(candidate.clone()) {
                    return candidate;
                }
            }
        })
        .collect()
}

fn show(table: Option<&str>, name: &str) -> String {
    match table {
        Some(t) => format!("'{}.{}'", clip(t), clip(name)),
        None => format!("'{}'", clip(name)),
    }
}

/// One part of the conditions on the joined rows.
struct Condition<'a> {
    ast: &'a Ast,
    /// How many sources it may refer to.
    tables: usize,
    clause: &'static str,
    /// The source whose LEFT, RIGHT or FULL JOIN it belongs to.
    outer: Option<usize>,
    /// The sources it refers to.
    sources: BTreeSet<usize>,
    /// The sources that both sides of an equality refer to, if it may become a join key.
    sides: Option<(BTreeSet<usize>, BTreeSet<usize>)>,
    /// Computing a side of it can fail, so it may only become a key as in `late_key`.
    late: bool,
    /// It is a join key.
    used: bool,
    /// It follows from another part and need not be checked if it is no join key.
    implied: bool,
}

impl<'a> Condition<'a> {
    /// Whether one side refers to `source` alone and the other to `placed` ones. An outer join
    /// has only its own condition, which no other join may use.
    fn connects(&self, source: usize, outer: bool, placed: &BTreeSet<usize>) -> bool {
        !self.late && self.could_connect(source, outer, placed)
    }
    fn could_connect(&self, source: usize, outer: bool, placed: &BTreeSet<usize>) -> bool {
        let alone = |s: &BTreeSet<usize>| s.len() == 1 && s.contains(&source);
        let before = |s: &BTreeSet<usize>| !s.is_empty() && s.is_subset(placed);
        let here = self.outer == outer.then_some(source);
        !self.used && here && self.sides.as_ref().is_some_and(|(a, b)| alone(a) && before(b) || alone(b) && before(a))
    }
    fn operands(&self) -> [&'a Ast; 2] {
        match &self.ast.kind {
            Kind::Compare(_, a, b) => [a, b],
            _ => unreachable!("only equalities have sides"),
        }
    }
}

/// An equality in WHERE that connects `source` with those in `placed`, if computing it can fail and no other connects them.
/// Then every row of one side meets every row of the other, so its sides are computed for all of them anyway, except for those that an
/// earlier part has removed. Returns the equality and the earlier parts, each of which must concern one side alone.
fn late_key(conditions: &[Condition], source: usize, placed: &BTreeSet<usize>) -> Option<(usize, Vec<usize>)> {
    let key = conditions.iter().position(|c| c.late && c.could_connect(source, false, placed))?;
    let here = |s: &usize| *s == source || placed.contains(s);
    let mut before = vec![];
    for (i, c) in conditions[..key].iter().enumerate().filter(|(_, c)| c.outer.is_none() && !c.used && !c.implied) {
        // A table that comes later has to be joined before, so that what concerns it guards the key, too.
        let both = c.sources.contains(&source) && c.sources.len() > 1;
        if c.ast.has_subquery || both || !c.sources.iter().all(here) {
            return None;
        }
        before.push(i);
    }
    Some((key, before))
}

/// The sources that an expression refers to. Unknown names are reported when it is bound.
fn sources(a: &Ast, scope: &Scope, tables: usize) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    for_each_column(a, &mut |t, n| found.extend(scope.resolve(a.pos, t, n, tables).unwrap_or_default().into_iter().map(|i| scope.columns[i].source)));
    found
}

/// Equalities of two columns that occur in every branch of an OR and so hold whenever it does.
fn shared_equalities(a: &Ast) -> Vec<&Ast> {
    let Kind::Or(branches) = &a.kind else { return vec![] };
    let columns = |a: &Ast| -> Option<[(Option<String>, String); 2]> {
        let Kind::Compare(CmpOp::Eq, x, y) = &a.kind else { return None };
        let name = |a: &Ast| match &a.kind {
            Kind::Column { table, name } => Some((table.clone(), name.clone())),
            _ => None,
        };
        let mut both = [name(x)?, name(y)?];
        both.sort();
        Some(both)
    };
    let mut parts = branches.iter().map(|b| {
        let mut parts = Vec::new();
        conjuncts(b, &mut parts);
        parts.into_iter().filter_map(|p| Some((columns(p)?, p))).collect::<Vec<_>>()
    });
    let mut shared = parts.next().unwrap_or_default();
    for p in parts {
        let here: HashSet<_> = p.into_iter().map(|(c, _)| c).collect();
        shared.retain(|(c, _)| here.contains(c));
    }
    shared.into_iter().map(|(_, p)| p).collect()
}

impl Scope<'_> {
    /// Whether an expression refers to its own query and whether to the one around it.
    fn sides(&self, a: &Ast) -> (bool, bool) {
        let (mut own, mut outer) = (false, false);
        for_each_column(a, &mut |t, n| {
            if self.has(t, n, self.tables.len()) {
                own = true;
            } else {
                outer |= self.parent.is_some_and(|p| p.has(t, n, p.tables.len()));
            }
        });
        (own, outer)
    }

    fn matches<'a>(&'a self, table: Option<&'a str>, name: &'a str, tables: usize) -> impl Iterator<Item = usize> + 'a {
        let hit = move |c: &Column| {
            c.source < tables
                && c.name == name
                && table.is_none_or(|t| self.tables[c.source].as_deref() == Some(t))
        };
        (0..self.columns.len()).filter(move |i| hit(&self.columns[*i]))
    }

    /// Those of the first `tables` sources that no later one contains.
    fn merges(&self, tables: usize) -> Vec<&Merged> {
        let mut found: Vec<&Merged> = Vec::new();
        for m in self.merged.iter().rev().filter(|m| m.source < tables) {
            if !found.iter().any(|f| f.parts.contains(&m.here)) {
                found.push(m);
            }
        }
        found
    }

    /// What a name can stand for. Each time it is the first of some columns that is not NULL, and mostly there is only one.
    fn meanings(&self, table: Option<&str>, name: &str, tables: usize) -> Vec<Vec<usize>> {
        let of = |m: &&Merged| m.name == name;
        if let Some(side @ (BEFORE | HERE)) = table {
            let m = self.merged.iter().filter(|m| m.source + 1 == tables).find(of);
            return m.map(|m| if side == HERE { vec![m.here] } else { m.before.clone() }).into_iter().collect();
        }
        let merges = if table.is_none() && !self.merged.is_empty() { self.merges(tables) } else { vec![] };
        let single = self.matches(table, name, tables).filter(|i| !merges.iter().any(|m| m.parts.contains(i))).map(|i| vec![i]);
        merges.iter().copied().filter(of).map(|m| m.value.clone()).chain(single).collect()
    }

    fn has(&self, table: Option<&str>, name: &str, tables: usize) -> bool {
        self.matches(table, name, tables).next().is_some()
    }

    /// Make one column of each pair that USING names.
    fn merge(&mut self, s: &Select) -> Res<()> {
        for (source, src) in s.from.iter().enumerate().filter(|(_, src)| !src.using.is_empty()) {
            let first = (0..source).rev().find(|i| s.from[*i].apart).unwrap_or(0);
            let mut new = Vec::new();
            for (pos, name) in &src.using {
                let lacks = |which: &str| semantic(*pos, format!("USING needs a column '{}' {which}", clip(name)));
                let Some(here) = self.matches(None, name, source + 1).find(|i| self.columns[*i].source == source) else {
                    return lacks("in the table behind JOIN, too");
                };
                let mut before = self.meanings(None, name, source);
                before.retain(|m| self.columns[m[0]].source >= first);
                let before = match before.len() {
                    0 => return lacks("in a table before JOIN, too"),
                    1 => before.remove(0),
                    _ => return semantic(*pos, format!("column '{}' is ambiguous in the tables before JOIN; write ON", clip(name))),
                };
                let value = match src.join {
                    Join::Inner | Join::Left => before.clone(),
                    Join::Right => vec![here],
                    Join::Full => before.iter().copied().chain([here]).collect(),
                };
                let within = self.merges(source).into_iter().find(|m| m.name == *name && m.value == before);
                let parts = within.map_or(before.clone(), |m| m.parts.clone()).into_iter().chain([here]).collect();
                new.push(Merged { source, name: name.clone(), value, before, here, parts });
            }
            for m in new {
                m.before.iter().chain([&m.here]).for_each(|i| self.columns[*i].used = true);
                self.merged.push(m);
            }
        }
        Ok(())
    }

    /// The columns that the name stands for, see `meanings`.
    fn resolve(&self, at: usize, table: Option<&str>, name: &str, tables: usize) -> Res<Vec<usize>> {
        let mut hits = self.meanings(table, name, tables).into_iter();
        match (hits.next(), hits.next()) {
            (Some(found), None) => Ok(found),
            (Some(_), Some(_)) => {
                semantic(at, format!("column {} is ambiguous; qualify it", show(table, name)))
            }
            _ => {
                let mut around = std::iter::successors(self.parent, |p| p.parent);
                if around.any(|p| p.has(table, name, p.tables.len())) {
                    let m = "of an outer query; only WHERE may refer to it, and only one level up";
                    return unsupported(at, format!("here the column {} {m}", show(table, name)));
                }
                semantic(at, format!("unknown column {}", show(table, name)))
            }
        }
    }
}

impl<'a> Compiler<'a> {
    fn new(catalog: &'a dyn Catalog) -> Compiler<'a> {
        Compiler {
            catalog, work: 0, values: HashMap::new(), aliases: vec![], key_names: vec![], recursions: vec![], computed: HashMap::new(),
            views: HashMap::new(), open_views: vec![],
        }
    }
}

impl Compiler<'_> {
    fn spend(&mut self, at: usize, n: usize) -> Res<()> {
        self.work += n;
        if self.work > MAX_WORK { too_large(at, "query needs too much work to compile") } else { Ok(()) }
    }

    /// FROM and WHERE. Returns also the parts of WHERE that refer to the query around this one.
    /// The rows have the columns that SELECT names only if `selected`.
    fn rows<'s, 'p>(&mut self, s: &'s Select, parent: Option<&'p Scope<'p>>, selected: bool) -> Res<(Rows, Scope<'p>, Vec<&'s Ast>)> {
        let mut scope = Scope { tables: vec![], columns: vec![], merged: vec![], parent };
        let mut inputs = Vec::new();
        for src in &s.from {
            inputs.push(self.open(src, &mut scope)?);
        }
        scope.merge(s)?;
        self.mark_used(s, &mut scope, selected)?;
        let (rows, correlated) = self.join(s, inputs, &mut scope)?;
        Ok((rows, scope, correlated))
    }

    fn select(&mut self, s: &Select, parent: Option<&Scope>) -> Res<Relation> {
        self.part(s, parent, false)
    }

    /// Give the columns of all parts common types and the names of the first part.
    fn aligned(&mut self, pos: usize, parts: &[Select], what: &str, parent: Option<&Scope>) -> Res<(Vec<Node>, Columns)> {
        let mut all = Vec::new();
        for s in parts {
            self.spend(pos, 1)?;
            all.push(self.part(s, parent, true)?);
        }
        let width = all[0].columns.len();
        if let Some(r) = all.iter().find(|r| r.columns.len() != width) {
            return semantic(pos, format!("the parts of {what} have {width} and {} columns", r.columns.len()));
        }
        self.spend(pos, width * all.len())?;
        let of = |r: &Relation, c: usize| {
            let ty = (!r.untyped.contains(&c)).then_some(r.columns[c].1);
            Bound { expr: build::col(c), ty, fallible: false, size: 1, param: None }
        };
        let mut common = Vec::new();
        for c in 0..width {
            let columns: Vec<_> = all.iter().map(|r| of(r, c)).collect();
            common.push(typed(pos, common_type(pos, &columns)?)?);
        }
        let columns: Vec<_> = all[0].columns.iter().zip(&common).map(|((n, _), t)| (n.clone(), t.ty.expect("typed"))).collect();
        let mut nodes = Vec::new();
        for r in all {
            let mut exprs = Vec::new();
            for (c, to) in common.iter().enumerate() {
                let (b, ..) = unify(pos, of(&r, c), to.clone())?;
                exprs.push((columns[c].0.clone(), b.expr));
            }
            let same = r.hidden == 0 && exprs.iter().enumerate().all(|(i, (_, e))| *e == build::col(i));
            nodes.push(if same { r.node } else { Node::Project { exprs, input: r.node.into() } });
        }
        Ok((nodes, columns))
    }

    fn union(&mut self, pos: usize, parts: &[Select], distinct: usize, parent: Option<&Scope>) -> Res<Relation> {
        let (mut nodes, columns) = self.aligned(pos, parts, "a UNION", parent)?;
        let names = || columns.iter().map(|(n, _)| n.clone()).collect();
        if distinct > 0 {
            let rest = nodes.split_off(distinct);
            let keys = columns_in_order(names());
            nodes = vec![Node::Aggregate { keys, aggs: vec![], input: together(nodes).into() }];
            nodes.extend(rest);
        }
        Ok(Relation { node: together(nodes), columns, hidden: 0, untyped: vec![] })
    }

    /// INTERSECT and EXCEPT. All rows go into one grouping, which also takes NULLs as equal, with the
    /// number of their part. Equal rows of one part are numbered for ALL, so that each has its counterpart.
    fn compared(&mut self, pos: usize, parts: &[Select], except: bool, all: bool, parent: Option<&Scope>) -> Res<Relation> {
        let (mut nodes, columns) = self.aligned(pos, parts, if except { "an EXCEPT" } else { "an INTERSECT" }, parent)?;
        let width = columns.len();
        self.spend(pos, width * nodes.len())?;
        let mut names: Vec<_> = columns.iter().map(|(n, _)| n.clone()).collect();
        let extra = unused(&names, 4);
        if except {
            let rest = nodes.split_off(1);
            nodes.push(together(rest));
        }
        if all {
            let partition: Vec<_> = (0..width).collect();
            let number = Windowed { name: extra[0].clone(), func: WindowFunc::RowNumber, arg: None };
            nodes = nodes.into_iter().map(|n| n.window(&partition, vec![], vec![number.clone()])).collect();
            names.push(extra[0].clone());
        }
        let count = nodes.len();
        let part = names.len();
        let tagged = |(i, n): (usize, Node)| {
            let mut exprs = columns_in_order(names.clone());
            exprs.push((extra[1].clone(), build::int(i as i64)));
            Node::Project { exprs, input: n.into() }
        };
        let mut node = together(nodes.into_iter().enumerate().map(tagged).collect());
        let keys = columns_in_order(names.clone());
        let find = |name: &String, func| Aggregate { name: name.clone(), func, arg: Some(build::col(part)), by: None };
        let (aggs, keep) = if except {
            (vec![find(&extra[2], AggFunc::Max)], build::cmp(CmpOp::Eq, build::col(part), build::int(0)))
        } else if count == 2 {
            let aggs = vec![find(&extra[2], AggFunc::Min), find(&extra[3], AggFunc::Max)];
            (aggs, build::cmp(CmpOp::Lt, build::col(part), build::col(part + 1)))
        } else {
            let mut keys = keys.clone();
            keys.push((extra[1].clone(), build::col(part)));
            node = Node::Aggregate { keys, aggs: vec![], input: node.into() };
            let aggs = vec![Aggregate { name: extra[2].clone(), func: AggFunc::Count, arg: None, by: None }];
            (aggs, build::cmp(CmpOp::Eq, build::col(part), build::int(count as i64)))
        };
        node = Node::Aggregate { keys, aggs, input: node.into() }.filter(keep);
        names.truncate(width);
        node = Node::Project { exprs: columns_in_order(names), input: node.into() };
        Ok(Relation { node, columns, hidden: 0, untyped: vec![] })
    }

    /// A scan of what a recursive definition has computed.
    fn computed(&self, number: usize) -> Relation {
        let (name, columns) = &self.computed[&number];
        // The columns are filled in by `place`.
        Relation { node: build::scan(name, &[]), columns: columns.clone(), hidden: 0, untyped: vec![] }
    }

    fn recursion(&mut self, pos: usize, r: &Recursive) -> Res<Relation> {
        if self.computed.contains_key(&r.number) {
            return Ok(self.computed(r.number));
        }
        let first = self.part(&r.first, None, true)?;
        if let Some(c) = first.untyped.first() {
            let name = clip(&first.columns[*c].0);
            return semantic(pos, format!("'{name}' is NULL in the first part of a recursive definition and needs a type there; write CAST(NULL AS BIGINT) or similar"));
        }
        let mut columns = first.columns.clone();
        if r.columns.len() > columns.len() {
            return semantic(pos, format!("more column names than the {} columns", columns.len()));
        }
        columns.iter_mut().zip(&r.columns).for_each(|((n, _), new)| n.clone_from(new));
        let name = format!("jssdb recursion {}", r.number);
        self.computed.insert(r.number, (name.clone(), columns.clone()));
        let step = self.part(&r.step, None, true)?;
        if step.columns.len() != columns.len() {
            return semantic(pos, format!("the parts of a UNION have {} and {} columns", columns.len(), step.columns.len()));
        }
        self.spend(pos, columns.len() * 2)?;
        let (mut firsts, mut steps) = (Vec::new(), Vec::new());
        for (i, (n, to)) in columns.iter().enumerate() {
            let bound = |ty: Option<Type>| Bound { expr: build::col(i), ty, fallible: false, size: 1, param: None };
            let ty = (!step.untyped.contains(&i)).then_some(step.columns[i].1);
            let common = common_type(pos, &[bound(Some(*to)), bound(ty)])?;
            if common.ty != Some(*to) {
                return semantic(pos, format!("'{}' has another type in the recursive part than in the first; write CAST in one of them", clip(n)));
            }
            steps.push((format!("c{i}"), unify(pos, bound(ty), common)?.0.expr));
            firsts.push((format!("c{i}"), build::col(i)));
        }
        self.recursions.push(Recursion {
            name,
            distinct: r.distinct,
            first: Node::Project { exprs: firsts, input: first.node.into() },
            step: Node::Project { exprs: steps, input: step.node.into() },
        });
        Ok(self.computed(r.number))
    }

    /// The plan with what the statement computes before.
    fn plan(self, root: Node) -> Plan {
        let mut plan = root.into_plan(self.catalog);
        for r in &self.recursions {
            let parts = [&r.first, &r.step].map(|n| n.clone().into_plan(self.catalog).tables);
            for t in parts.into_iter().flatten() {
                if !plan.tables.contains(&t) {
                    plan.tables.push(t);
                }
            }
        }
        plan.tables.retain(|(t, _)| !self.recursions.iter().any(|r| r.name == *t));
        plan.recursions = self.recursions;
        plan
    }

    /// A SELECT. In a UNION (`united`), a NULL may leave its type to the other parts.
    fn part(&mut self, s: &Select, parent: Option<&Scope>, united: bool) -> Res<Relation> {
        let (mut rows, scope, correlated) = self.rows(s, parent, true)?;
        if let Some(part) = correlated.first() {
            return unsupported(part.pos, "a reference to an outer query from this kind of subquery");
        }
        let scope = &scope;
        let all = s.from.len();

        let grouped = is_grouped(s);
        let (mut keys, mut places) = (Vec::new(), Vec::new());
        for g in &s.group {
            let k = self.group_key(g, s, scope)?;
            self.spend(g.pos, k.size + keys.len() / 8)?;
            places.push(keys.iter().position(|x: &Bound| same(&x.expr, &k.expr)).unwrap_or(keys.len()));
            if places.last() == Some(&keys.len()) {
                keys.push(k);
            }
        }
        // The same expression can stand in the text several times.
        let sets: Option<Vec<BTreeSet<usize>>> = s.sets.as_ref().map(|all| all.iter().map(|set| set.iter().map(|i| places[*i]).collect()).collect());
        // Subqueries used as values are joined to the rows, or to the groups if there are any.
        let items = s.items.iter().filter_map(|i| match i { Item::Expr { ast, .. } => Some(ast), Item::Star { .. } => None });
        let mut found = Vec::new();
        items.chain(&s.having).chain(s.qualify.as_deref()).chain(s.last()).for_each(|a| subqueries(a, &mut found));
        only_values(&mut found);
        let mut late = Vec::new();
        if grouped {
            late = self.late(&found, scope)?;
        } else {
            for (a, q) in &found {
                let (joined, value) = rows.with(self.scalar(a.pos, q, scope)?);
                rows = joined;
                self.values.insert(a.pos, value);
            }
        }
        let mut aggs = Vec::new();
        let named = s.group.iter().zip(&places).filter_map(|(g, i)| if let Kind::Column { table: None, name } = &g.kind { Some((name.clone(), *i)) } else { None });
        self.key_names = named.collect();
        let mut ctx = if grouped {
            Context::Groups { scope, keys: &keys, aggs: &mut aggs }
        } else {
            Context::Rows { scope, tables: all, clause: "SELECT" }
        };
        let items = s.items.iter().filter_map(|i| match i { Item::Expr { ast, .. } => Some(ast), Item::Star { .. } => None });
        let mut calls = Vec::new();
        items.chain(s.qualify.as_deref()).chain(s.last()).for_each(|a| windows(a, &mut calls));
        let mut over = Vec::new();
        for (pos, w) in &calls {
            let value = self.window(*pos, w, &mut ctx, &mut over)?;
            self.values.insert(*pos, value);
        }
        let mut outputs = self.outputs(s, scope, &mut ctx, united)?;
        let untyped = (0..outputs.len()).filter(|i| outputs[*i].bound.ty.is_none()).collect();
        let visible = outputs.len();
        // Bound before the ORDER BY keys only to report errors in reading order.
        let mut having = Vec::new();
        if let Some(h) = &s.having {
            having = self.predicates(h, &mut ctx)?;
        }
        let mut qualify = Vec::new();
        if let Some(q) = &s.qualify {
            if calls.is_empty() {
                return semantic(q.pos, "QUALIFY without a window function; write WHERE or HAVING");
            }
            self.aliases = outputs.iter().filter(|o| o.named).map(|o| (o.name.clone(), o.bound.clone())).collect();
            let bound = self.predicates(q, &mut ctx);
            self.aliases.clear();
            qualify = bound?;
        }
        let on = s.on.iter().map(|a| self.order_key(a, "DISTINCT ON", visible, &mut outputs, &mut ctx)).collect::<Res<Vec<_>>>()?;
        let mut sort = Vec::new();
        for o in &s.order {
            let column = self.order_key(&o.ast, "ORDER BY", visible, &mut outputs, &mut ctx)?;
            if s.distinct && column >= visible {
                return semantic(o.ast.pos, "with SELECT DISTINCT, ORDER BY can only use what is selected");
            }
            sort.push(SortKey { column, descending: o.descending, nulls_first: o.nulls_first });
        }

        found.iter().map(|(a, _)| a.pos).chain(calls.iter().map(|c| c.0)).for_each(|pos| {
            self.values.remove(&pos);
        });

        // Groups differ in their keys, so rows that contain all of them are distinct already.
        let repeats = !grouped || sets.is_some() || (0..keys.len()).any(|i| !outputs.iter().any(|o| o.bound.expr == build::col(i)));
        if grouped {
            if keys.is_empty() && aggs.is_empty() {
                aggs.push((Func::Plain(AggFunc::Count), vec![], Type::Int64));
            }
            let sets = sets.unwrap_or_else(|| vec![(0..keys.len()).collect()]);
            let names = (0..keys.len()).map(|i| format!("k{i}")).chain((0..aggs.len()).map(|i| format!("a{i}"))).collect();
            rows = Rows { node: self.sets(s, sets, keys, aggs, scope, rows.node)?, names };
            let width = rows.names.len();
            for l in late {
                rows = rows.with(l).0;
            }
            let settled = |i: usize| build::col(if i >= LATE { i - LATE + width } else { i });
            let settled = |i: usize| if i >= WINDOW { build::col(i) } else { settled(i) };
            let settle = |e: &mut Expr| *e = replace_columns(std::mem::replace(e, build::int(0)), &settled);
            having.iter_mut().chain(&mut qualify).chain(outputs.iter_mut().map(|o| &mut o.bound)).for_each(|b| settle(&mut b.expr));
            over.iter_mut().flat_map(Over::exprs).for_each(settle);
            rows.node = apply_filters(having, rows.node);
        }
        if !over.is_empty() {
            let place;
            (rows, place) = apply_windows(rows, over);
            let settled = |i: usize| build::col(if i >= WINDOW { place[i - WINDOW] } else { i });
            outputs.iter_mut().map(|o| &mut o.bound).chain(&mut qualify).for_each(|b| b.expr = replace_columns(b.expr.clone(), &settled));
            rows.node = apply_filters(qualify, rows.node);
        }
        let mut node = rows.node;
        let columns: Vec<_> = distinct_names(outputs.iter().map(|o| o.name.clone()).collect())
            .into_iter()
            .zip(&outputs)
            .map(|(n, o)| (n, o.bound.ty.unwrap_or(Type::Int64)))
            .collect();
        let exprs = columns.iter().map(|(n, _)| n.clone()).zip(outputs.into_iter().map(|o| o.bound.expr));
        node = if s.distinct && repeats {
            Node::Aggregate { keys: exprs.collect(), aggs: vec![], input: node.into() }
        } else {
            Node::Project { exprs: exprs.collect(), input: node.into() }
        };
        let hidden = columns.len() - visible;
        if !on.is_empty() {
            let names: Vec<_> = columns.iter().map(|(n, _)| n.clone()).collect();
            let number = Windowed { name: unused(&names, 1).remove(0), func: WindowFunc::RowNumber, arg: None };
            let first = build::cmp(CmpOp::Eq, build::col(names.len()), build::int(1));
            node = Node::Project { exprs: columns_in_order(names), input: node.window(&on, sort.clone(), vec![number]).filter(first).into() };
        }
        // With no keys the sort orders by all columns, which makes LIMIT deterministic.
        if !sort.is_empty() || s.limit.is_some() || s.offset > 0 {
            node = Node::Sort { keys: sort, input: node.into() };
        }
        if s.limit.is_some() || s.offset > 0 {
            node = node.slice(s.offset, s.limit.unwrap_or(u64::MAX));
        }
        Ok(Relation { node, columns: columns.into_iter().take(visible).collect(), hidden, untyped })
    }

    /// The value of a window function, whose columns count from `WINDOW` until they are placed.
    fn window(&mut self, pos: usize, w: &Window, ctx: &mut Context, over: &mut Vec<Over>) -> Res<Bound> {
        let mut bind = |a: &Ast| {
            let b = self.bind(a, ctx)?;
            typed(a.pos, b)
        };
        let partition = w.over.partition.iter().map(|a| Ok(bind(a)?.expr)).collect::<Res<Vec<_>>>()?;
        let (mut order, mut first) = (Vec::new(), None);
        for o in &w.over.order {
            if let Kind::Literal(_) = o.ast.kind {
                return unsupported(o.ast.pos, "a constant in the ORDER BY of a window");
            }
            let key = bind(&o.ast)?;
            first = first.or(key.ty);
            order.push((key.expr, o.descending, o.nulls_first));
        }
        let arg = w.arg.as_ref().map(&mut bind).transpose()?;
        let default = w.default.as_ref().map(|a| self.bind(a, ctx)).transpose()?;
        let frame = w.over.frame.map(|f| frame(f, first)).transpose()?;
        self.spend(pos, 1 + over.iter().map(|o| 1 + o.funcs.len()).sum::<usize>())?;
        let id = over.iter().map(|o| o.funcs.len()).sum::<usize>();
        let known = over.iter().position(|o| same(&o.partition, &partition) && same(&o.order, &order));
        let at = known.unwrap_or_else(|| {
            over.push(Over { partition, order, funcs: vec![] });
            over.len() - 1
        });
        let funcs = &mut over[at].funcs;
        let mut next = id;
        let mut add = |func, arg: Option<Expr>, ty| {
            funcs.push((next, func, arg));
            next += 1;
            Bound { expr: build::col(WINDOW + next - 1), ty: Some(ty), fallible: false, size: 1, param: None }
        };
        let int = |n| literal(Value::Int64(n));
        let op = |op, a: &Bound, b: &Bound| arith(pos, op, a.clone(), b.clone());
        let all = WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Count), EVERY_ROW);
        use ArithOp::{Add, Div, Mul, Sub};
        match w.func {
            WindowCall::Own(f) => {
                let ty = arg.as_ref().map_or(Type::Int64, |b| b.ty.expect("typed"));
                let value = add(f, arg.map(|b| b.expr), ty);
                let Some(default) = default else { return Ok(value) };
                // There is such a row if so many are before or behind this one.
                let number = add(WindowFunc::RowNumber, None, Type::Int64);
                let distance = |n: u64| int(i64::try_from(n).unwrap_or(i64::MAX));
                let missing = match f {
                    WindowFunc::Lead(n) => {
                        let behind = op(Sub, &add(all, None, Type::Int64), &number)?;
                        compare(pos, CmpOp::Lt, behind, distance(n))?
                    }
                    WindowFunc::Lag(n) => compare(pos, CmpOp::Le, number, distance(n))?,
                    _ => unreachable!("others have no default"),
                };
                choose(pos, vec![missing], vec![default, value])
            }
            WindowCall::Ntile(parts) => {
                let before = op(Sub, &add(WindowFunc::RowNumber, None, Type::Int64), &int(1))?;
                let count = add(all, None, Type::Int64);
                // The first parts have one row more.
                let small = op(Div, &count, &int(parts))?;
                let large = op(Add, &small, &int(1))?;
                let more = op(Sub, &count, &op(Mul, &small, &int(parts))?)?;
                let rows = op(Mul, &more, &large)?;
                let early = op(Add, &op(Div, &before, &large)?, &int(1))?;
                let late = op(Add, &op(Add, &op(Div, &op(Sub, &before, &rows)?, &small)?, &more)?, &int(1))?;
                choose(pos, vec![compare(pos, CmpOp::Lt, before, rows)?], vec![early, late])
            }
            WindowCall::PercentRank => {
                let rank = to_f64(op(Sub, &add(WindowFunc::Rank, None, Type::Int64), &int(1))?);
                let others = op(Sub, &add(all, None, Type::Int64), &int(1))?;
                let alone = compare(pos, CmpOp::Eq, others.clone(), int(0))?;
                let share = arith(pos, Div, rank, to_f64(others))?;
                choose(pos, vec![alone], vec![literal(Value::Float64(0.0)), share])
            }
            WindowCall::CumeDist => {
                let here = add(WindowFunc::Aggregate(AggFunc::Count), None, Type::Int64);
                arith(pos, Div, to_f64(here), to_f64(add(all, None, Type::Int64)))
            }
            WindowCall::Framed(f) => {
                let x = arg.expect("the parser wants one");
                let peers = Frame { unit: FrameUnit::Range, from: jssdb_jqir::Edge::First, to: jssdb_jqir::Edge::Near(0) };
                Ok(add(WindowFunc::Framed(f, frame.unwrap_or(peers)), Some(x.expr), x.ty.expect("typed")))
            }
            WindowCall::Aggregate(func) => self.aggregate_of(pos, func, arg, &mut |f, arg, ty| {
                let Func::Plain(f) = f else { unreachable!("the parser refuses DISTINCT") };
                let call = match frame {
                    None => WindowFunc::Aggregate(f),
                    Some(Frame { unit, from: jssdb_jqir::Edge::First, to: jssdb_jqir::Edge::Near(0) }) => {
                        if unit == FrameUnit::Rows { WindowFunc::Running(f) } else { WindowFunc::Aggregate(f) }
                    }
                    Some(frame) => WindowFunc::Framed(FrameFunc::Aggregate(f), frame),
                };
                add(call, arg, ty)
            }),
        }
    }

    /// Group `input` by each set of keys and put the results one below the other. Keys that are not in the set are NULL.
    fn sets(&mut self, s: &Select, sets: Vec<BTreeSet<usize>>, keys: Vec<Bound>, aggs: Vec<Agg>, scope: &Scope, input: Node) -> Res<Node> {
        let grouping = |a: &Agg| a.0 == Func::Grouping;
        if let [only] = &sets[..] && only.len() == keys.len() && !aggs.iter().any(grouping) {
            return self.grouping(s, keys, aggs, scope, input);
        }
        let pos = s.group.first().map_or(0, |g| g.pos);
        self.spend(pos, (node_weight(&input) + keys.len() + aggs.len()).saturating_mul(sets.len()))?;
        let mut parts = Vec::new();
        for set in sets {
            let own: Vec<Bound> = set.iter().map(|i| keys[*i].clone()).collect();
            let mut computed: Vec<Agg> = aggs.iter().filter(|a| !grouping(a)).cloned().collect();
            if own.is_empty() && computed.is_empty() {
                computed.push((Func::Plain(AggFunc::Count), vec![], Type::Int64));
            }
            let node = self.grouping(s, own, computed, scope, input.clone())?;
            let key = |(i, k): (usize, &Bound)| match set.iter().position(|x| *x == i) {
                Some(at) => build::col(at),
                None => null(k.ty.expect("keys are typed")),
            };
            let mut exprs: Vec<_> = keys.iter().enumerate().map(key).collect();
            let mut next = set.len();
            for a in &aggs {
                exprs.push(if grouping(a) {
                    let missing = |e: &Expr| matches!(e, Expr::Column(i) if !set.contains(i));
                    build::int(a.1.iter().fold(0, |bits, e| bits * 2 + i64::from(missing(e))))
                } else {
                    next += 1;
                    build::col(next - 1)
                });
            }
            let names = (0..keys.len()).map(|i| format!("k{i}")).chain((0..aggs.len()).map(|i| format!("a{i}")));
            parts.push(Node::Project { exprs: names.zip(exprs).collect(), input: node.into() });
        }
        Ok(together(parts))
    }

    /// Group `input`. The output has the columns `k0`, `k1`, ... and then `a0`, `a1`, ...
    ///
    /// JQIR cannot count distinct values. Each such count is a grouping of its own, first
    /// by the keys and the value and then by the keys. Joining these groupings puts their
    /// columns side by side: all of them have the same groups.
    fn grouping(&mut self, s: &Select, keys: Vec<Bound>, aggs: Vec<Agg>, scope: &Scope, input: Node) -> Res<Node> {
        let named = |i: usize| format!("k{i}");
        let own_keys: Vec<_> = keys.iter().enumerate().map(|(i, k)| (named(i), k.expr.clone())).collect();
        let key_columns: Vec<_> = (0..keys.len()).map(|i| (named(i), build::col(i))).collect();
        let total = aggs.len();
        // Each part has the keys and then some of the aggregates.
        let mut parts: Vec<(Node, Vec<usize>)> = Vec::new();
        let (mut plain, mut at) = (Vec::new(), Vec::new());
        let mut others = Vec::new();
        for (i, (func, mut args, ty)) in aggs.into_iter().enumerate() {
            let name = format!("a{i}");
            match func {
                Func::Plain(func) => plain.push(Aggregate { name, func, arg: args.pop(), by: None }),
                Func::ArgMax | Func::ArgMin => {
                    let by = args.pop().expect("two arguments");
                    plain.push(build::arg_best(&name, func == Func::ArgMax, args.remove(0), by));
                }
                _ => {
                    others.push((i, func, args, ty));
                    continue;
                }
            }
            at.push(i);
        }
        let copies = others.len() + usize::from(!plain.is_empty() || others.is_empty());
        if copies > 1 {
            let pos = s.items.iter().map(|i| match i { Item::Star { pos, .. } => *pos, Item::Expr { ast, .. } => ast.pos });
            self.spend(pos.min().unwrap_or(0), node_weight(&input).saturating_mul(copies))?;
        }
        for (i, func, mut args, ty) in others {
            let name = format!("a{i}");
            let node = match func {
                Func::Distinct(func) => {
                    let by_value = own_keys.iter().cloned().chain([("value".to_string(), args.remove(0))]).collect();
                    let over = Aggregate { name, func, arg: Some(build::col(keys.len())), by: None };
                    let values = Node::Aggregate { keys: by_value, aggs: vec![], input: input.clone().into() };
                    Node::Aggregate { keys: key_columns.clone(), aggs: vec![over], input: values.into() }
                }
                Func::Collect { distinct, order } => collect(&own_keys, args.remove(0), args, distinct, order, name, input.clone()),
                Func::Quantile(share) => quantile(&own_keys, (args.remove(0), ty), share, name, input.clone()),
                Func::Mode => mode(&own_keys, (args.remove(0), ty), name, input.clone()),
                _ => unreachable!("plain"),
            };
            parts.push((node, vec![i]));
        }
        if parts.is_empty() || !plain.is_empty() {
            parts.insert(0, (Node::Aggregate { keys: own_keys, aggs: plain, input: input.into() }, at));
        }
        if parts.len() == 1 {
            return Ok(parts.remove(0).0);
        }

        // NULL equals nothing in a join, so a key that may be NULL becomes two that are not.
        let mut on = Vec::new();
        for (i, k) in keys.iter().enumerate() {
            let is = |c: &&Column| matches!(k.expr, Expr::Column(at) if at == c.at && c.used);
            if scope.columns.iter().find(is).is_some_and(|c| !c.nullable) {
                on.push(build::col(i));
                continue;
            }
            let zero = match k.ty.expect("keys are typed") {
                Type::Bool => build::boolean(false),
                Type::Int64 | Type::Date | Type::Timestamp | Type::Instant | Type::Decimal(_) => build::int(0),
                Type::Float64 => build::float(0.0),
                Type::Utf8 | Type::Long(_) => build::text(""),
            };
            on.push(build::is_null(build::col(i)));
            on.push(build::if_else(build::is_null(build::col(i)), zero, build::col(i)));
        }
        if on.is_empty() {
            on.push(build::int(1));
        }
        let mut place = vec![0; total];
        let mut width = 0;
        let mut joined: Option<Node> = None;
        for (p, (node, at)) in parts.into_iter().enumerate() {
            // Columns to join by, then the aggregates, and in the first part the keys.
            let mut exprs = on.clone();
            exprs.extend((0..at.len()).map(|i| build::col(keys.len() + i)));
            at.iter().enumerate().for_each(|(i, a)| place[*a] = width + on.len() + i);
            if p == 0 {
                exprs.extend((0..keys.len()).map(build::col));
            }
            let columns = exprs.len();
            let exprs = exprs.into_iter().enumerate().map(|(i, e)| (format!("p{p}.{i}"), e)).collect();
            let node = Node::Project { exprs, input: node.into() };
            joined = Some(match joined {
                None => node,
                Some(left) => {
                    let pairs: Vec<_> = (0..on.len()).map(|i| (i, i)).collect();
                    left.join(node, &pairs)
                }
            });
            if p == 0 {
                // Remember where the keys are.
                place.extend(columns - keys.len()..columns);
            }
            width += columns;
        }
        let names = (0..keys.len()).map(named).chain((0..total).map(|i| format!("a{i}")));
        let from = place[total..].iter().chain(&place[..total]).map(|c| build::col(*c));
        Ok(Node::Project { exprs: names.zip(from).collect(), input: joined.expect("two or more parts").into() })
    }

    /// The columns of a source, apart from those that are used otherwise.
    fn others(&mut self, pos: usize, source: &Source, used: &dyn Fn(&str) -> bool) -> Res<Vec<Ast>> {
        let mut scope = Scope { tables: vec![], columns: vec![], merged: vec![], parent: None };
        self.open(source, &mut scope)?;
        let names = scope.columns.into_iter().map(|c| c.name).filter(|n| !used(n));
        Ok(names.map(|name| Ast::leaf(pos, Kind::Column { table: None, name })).collect())
    }

    fn pivot(&mut self, pos: usize, p: &Pivot, parent: Option<&Scope>) -> Res<Relation> {
        let group = match &p.group {
            Some(g) => g.clone(),
            None => self.others(pos, &p.source, &|n| p.used.iter().any(|u| u == n))?,
        };
        let items = group.iter().map(selected).chain(p.items.iter().cloned()).collect();
        self.select(&Select { items, from: vec![p.source.clone()], group, ..Select::default() }, parent)
    }

    fn unpivot(&mut self, pos: usize, u: &Unpivot, parent: Option<&Scope>) -> Res<Relation> {
        let others = self.others(pos, &u.source, &|n| u.columns.iter().any(|c| c.1 == n))?;
        let mut parts = Vec::new();
        for (at, column, label) in &u.columns {
            self.spend(*at, others.len())?;
            let value = Ast::leaf(*at, Kind::Column { table: None, name: column.clone() });
            let filter = (!u.nulls).then(|| Ast::of(*at, Kind::Not(Ast::of(*at, Kind::IsNull(value.clone().into())).into())));
            let named = |ast, name: &String| Item::Expr { ast, alias: Some(name.clone()), name: name.clone() };
            let own = [named(Ast::leaf(*at, Kind::Literal(Value::Utf8(label.clone()))), &u.name), named(value, &u.value)];
            let items = others.iter().map(selected).chain(own).collect();
            parts.push(Select { items, from: vec![u.source.clone()], filter, ..Select::default() });
        }
        self.union(pos, &parts, 0, parent)
    }

    /// The rows of a view. What is wrong with it is reported where it is used.
    fn view(&mut self, pos: usize, name: &str, view: &View) -> Res<Relation> {
        if self.open_views.iter().any(|v| v == name) {
            return semantic(pos, format!("the view '{}' reads itself", clip(name)));
        }
        let within = |(_, kind, m): crate::Failure| (pos, kind, format!("view '{}': {m}", clip(name)));
        let parsed = match self.views.get(name) {
            Some(p) => p.clone(),
            None => {
                self.spend(pos, view.sql.len() / 16)?;
                // No text has so many definitions.
                let first = (self.views.len() + 1) << 32;
                let parsed = Rc::new(lex(&view.sql).and_then(|t| parse_select(&view.sql, t, first)).map_err(within)?);
                self.views.insert(name.into(), parsed.clone());
                parsed
            }
        };
        self.open_views.push(name.into());
        // Counted as if all were one text.
        if self.open_views.iter().map(|v| 1 + self.views[v].1).sum::<usize>() > MAX_DEPTH {
            return too_large(pos, format!("views that nest deeper than {MAX_DEPTH} levels"));
        }
        let mut rel = self.select(&parsed.0, None).map_err(within)?;
        self.open_views.pop();
        rename(pos, &mut rel, &view.columns).map_err(within)?;
        Ok(rel)
    }

    /// Compile a source and add its columns to the scope.
    fn open(&mut self, src: &Source, scope: &mut Scope) -> Res<Relation> {
        let source = scope.tables.len();
        self.spend(src.pos, 1 + source / 8)?;
        if src.name.is_some() && scope.tables.contains(&src.name) {
            let name = clip(src.name.as_deref().unwrap_or_default());
            return semantic(src.pos, format!("table name '{name}' is used twice; add an alias"));
        }
        let mut nullable = Vec::new();
        let mut rel = match &src.input {
            Input::Subquery(s) => self.select(s, scope.parent)?,
            Input::Union { parts, distinct } => self.union(src.pos, parts, *distinct, scope.parent)?,
            Input::Compared { parts, except, all } => self.compared(src.pos, parts, *except, *all, scope.parent)?,
            Input::Pivot(p) => self.pivot(src.pos, p, scope.parent)?,
            Input::Unpivot(u) => self.unpivot(src.pos, u, scope.parent)?,
            Input::Recursive(r) => self.recursion(src.pos, r)?,
            Input::Working(number) => self.computed(*number),
            Input::Table(t) => {
                if let Some(schema) = self.catalog.table_schema(t) {
                    let columns = schema.fields.iter().map(|f| (f.name.clone(), Type::of(f.ty, f.meaning))).collect();
                    nullable = schema.fields.iter().map(|f| f.nullable).collect();
                    // The columns are filled in by `place`.
                    Relation { node: build::scan(t, &[]), columns, hidden: 0, untyped: vec![] }
                } else if let Some(v) = self.catalog.view(t) {
                    self.view(src.pos, t, v)?
                } else {
                    return semantic(src.pos, format!("unknown table '{}'", clip(t)));
                }
            }
        };
        self.spend(src.pos, rel.columns.len())?;
        rename(src.pos, &mut rel, &src.columns)?;
        scope.tables.push(src.name.clone());
        scope.columns.extend(rel.columns.iter().enumerate().map(|(i, (name, ty))| Column {
            source,
            name: name.clone(),
            ty: *ty,
            // Not known of a subquery.
            nullable: nullable.get(i).copied().unwrap_or(true),
            used: false,
            at: 0,
        }));
        Ok(rel)
    }

    /// Resolution errors are ignored here; binding reports them with a position.
    fn mark_used(&mut self, s: &Select, scope: &mut Scope, selected: bool) -> Res<()> {
        let mut asts: Vec<&Ast> = Vec::new();
        for item in s.items.iter().filter(|_| selected) {
            match item {
                Item::Star { table, pos } => {
                    self.spend(*pos, scope.columns.len())?;
                    let Scope { tables, columns, .. } = &mut *scope;
                    for c in columns {
                        c.used |= table.is_none() || tables[c.source] == *table;
                    }
                }
                Item::Expr { ast, .. } => asts.push(ast),
            }
        }
        asts.extend(s.from.iter().filter_map(|f| f.on.as_ref()));
        asts.extend(s.filter.iter().chain(&s.group).chain(&s.having).chain(s.qualify.as_deref()));
        asts.extend(s.last());
        for a in asts {
            let mut names = Vec::new();
            let mut add = |a: &Ast| for_each_column(a, &mut |t, n| names.push((t.map(str::to_string), n.to_string())));
            add(a);
            // What a subquery's WHERE names may belong to this query.
            let mut inner = Vec::new();
            subqueries(a, &mut inner);
            inner.iter().filter_map(|(_, s)| s.filter.as_ref()).for_each(&mut add);
            for (t, n) in names {
                self.spend(a.pos, 1 + scope.columns.len() / 16)?;
                let hits: Vec<_> = scope.matches(t.as_deref(), &n, scope.tables.len()).collect();
                hits.into_iter().for_each(|i| scope.columns[i].used = true);
            }
        }
        // A relation needs at least one column, for example under COUNT(*).
        for source in 0..scope.tables.len() {
            if !scope.columns.iter().any(|c| c.source == source && c.used)
                && let Some(c) = scope.columns.iter_mut().find(|c| c.source == source)
            {
                c.used = true;
            }
        }
        Ok(())
    }

    /// Keep the used columns of one source, under names unique across sources.
    fn place(&self, source: usize, rel: Relation, scope: &mut Scope) -> (Node, Vec<String>) {
        let alone = scope.tables.len() == 1;
        let own = scope.columns.iter_mut().filter(|c| c.source == source).enumerate();
        let mut kept = Vec::new();
        let mut names = Vec::new();
        for (i, c) in own.filter(|(_, c)| c.used) {
            c.at = kept.len();
            kept.push(i);
            names.push(if alone { c.name.clone() } else { format!("{source}.{}", c.name) });
        }
        let node = match rel.node {
            Node::Scan { table, .. } => {
                let scan = Node::Scan { table, columns: kept };
                if alone {
                    return (scan, names);
                }
                Node::Project { exprs: columns_in_order(names.clone()), input: scan.into() }
            }
            node => {
                let exprs = names.iter().cloned().zip(kept.into_iter().map(build::col)).collect();
                Node::Project { exprs, input: node.into() }
            }
        };
        (node, names)
    }

    /// Join all sources and apply the conditions of ON and WHERE. For inner joins these mean
    /// the same, so an equality between two sources becomes a join key wherever it stands.
    /// Sources are joined in the order written, but one that no key connects waits for others.
    /// A LEFT JOIN only needs the sources its own condition refers to. It commutes with the inner
    /// joins that do not refer to its columns, and all others come later. A RIGHT or FULL JOIN
    /// commutes with nothing: all sources before it are joined first, and only by their ON.
    fn join<'s>(&mut self, s: &'s Select, inputs: Vec<Relation>, scope: &mut Scope) -> Res<(Rows, Vec<&'s Ast>)> {
        let (mut conditions, correlated) = self.conditions(s, scope)?;
        let mut waiting: Vec<_> = inputs.into_iter().enumerate().rev().collect();
        let (first, rel) = waiting.pop().expect("the parser requires a source");
        let (mut left, mut left_names) = self.place(first, rel, scope);
        let mut placed = BTreeSet::from([first]);
        while let Some((first, _)) = waiting.last() {
            // The next join that must wait for all sources before it.
            let barrier = (*first..s.from.len()).find(|i| matches!(s.from[*i].join, Join::Right | Join::Full));
            let ready = |c: &Condition| barrier.is_none_or(|b| c.clause == "ON" && c.tables <= b);
            if let Some(b) = barrier.filter(|b| b == first) {
                let mut filters = Vec::new();
                for c in conditions.iter_mut().filter(|c| ready(c) && !c.used && !c.implied) {
                    filters.push(self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?);
                    c.used = true;
                }
                left = apply_filters(filters, left);
                // Those that only followed from others are done with as well.
                conditions.retain(|c| !(c.implied && ready(c)));
                debug_assert!(placed.len() == b);
            }
            self.spend(s.from[0].pos, waiting.len() * (1 + conditions.len()) / 8)?;
            let connected = |i: usize| match s.from[i].join {
                _ if barrier.is_some_and(|b| i >= b) => false,
                Join::Inner => conditions.iter().any(|c| ready(c) && c.connects(i, false, &placed)),
                _ => conditions.iter().filter(|c| c.outer == Some(i)).all(|c| c.sources.iter().all(|x| *x == i || placed.contains(x))),
            };
            let late = |i: usize| match s.from[i].join {
                Join::Inner if barrier.is_none() && correlated.is_empty() => late_key(&conditions, i, &placed),
                _ => None,
            };
            let next = waiting.iter().rposition(|(i, _)| connected(*i));
            let next = next.or_else(|| waiting.iter().rposition(|(i, _)| late(*i).is_some())).unwrap_or(waiting.len() - 1);
            let late = if connected(waiting[next].0) { None } else { late(waiting[next].0) };
            let (source, rel) = waiting.remove(next);
            let (mut right, mut right_names) = self.place(source, rel, scope);
            // Until the join is built, `at` is relative to the side a column is on.
            let mut on = Vec::new();
            let (mut left_extra, mut right_extra) = (Vec::new(), Vec::new());
            let index = |e: Expr, width: usize, extra: &mut Vec<Expr>| match e {
                Expr::Column(i) => i,
                e => {
                    extra.push(e);
                    width + extra.len() - 1
                }
            };
            let join = s.from[source].join;
            let outer = join != Join::Inner;
            if let Some((key, before)) = late {
                for i in before {
                    let c = &mut conditions[i];
                    let p = self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?;
                    let side = if c.sources.contains(&source) { &mut right } else { &mut left };
                    *side = apply_filters(vec![p], std::mem::replace(side, build::scan("", &[])));
                    c.used = true;
                }
                conditions[key].late = false;
            }
            for c in conditions.iter_mut().filter(|c| c.connects(source, outer, &placed)) {
                if !outer && !barrier.is_none_or(|b| c.clause == "ON" && c.tables <= b) {
                    continue;
                }
                let [a, b] = c.operands();
                let swapped = c.sides.as_ref().is_some_and(|(a, _)| a.contains(&source));
                let (l, r) = if swapped { (b, a) } else { (a, b) };
                let mut ctx = Context::Rows { scope, tables: c.tables, clause: c.clause };
                let (l, r) = (self.bind(l, &mut ctx)?, self.bind(r, &mut ctx)?);
                let (l, r, _) = comparable(c.ast.pos, l, r)?;
                on.push((
                    index(l.expr, left_names.len(), &mut left_extra),
                    index(r.expr, right_names.len(), &mut right_extra),
                ));
                c.used = true;
            }
            // The rest of the condition of an outer join. What concerns only the side whose rows
            // are dropped without a match, and cannot fail, may as well remove them before.
            let mut rest = Vec::new();
            for c in conditions.iter_mut().filter(|c| c.outer == Some(source) && !c.used && !c.implied) {
                c.used = true;
                let dropped = match join {
                    Join::Right => !c.sources.contains(&source),
                    Join::Full => false,
                    _ => c.sources.iter().all(|x| *x == source),
                };
                if dropped {
                    let p = self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?;
                    if !p.fallible {
                        let side = if join == Join::Right { &mut left } else { &mut right };
                        *side = std::mem::replace(side, build::scan("", &[])).filter(p.expr);
                        continue;
                    }
                }
                rest.push((c.ast, c.tables));
            }
            if on.is_empty() {
                // Every row meets every other.
                let l = index(build::int(1), left_names.len(), &mut left_extra);
                on.push((l, index(build::int(1), right_names.len(), &mut right_extra)));
            }
            // Computed keys become extra columns. No source column starts with "on".
            let extend = |node: Node, names: &mut Vec<String>, extra: Vec<Expr>, side: &str| {
                if extra.is_empty() {
                    return node;
                }
                let mut exprs = columns_in_order(names.clone());
                for (i, e) in extra.into_iter().enumerate() {
                    names.push(format!("on{source}.{side}{i}"));
                    exprs.push((format!("on{source}.{side}{i}"), e));
                }
                Node::Project { exprs, input: node.into() }
            };
            left = extend(left, &mut left_names, left_extra, "l");
            right = extend(right, &mut right_names, right_extra, "r");
            let widths = (left_names.len(), right_names.len());
            for c in scope.columns.iter_mut() {
                if c.source == source {
                    c.at += widths.0;
                    c.nullable |= matches!(join, Join::Left | Join::Full);
                } else if placed.contains(&c.source) {
                    c.nullable |= matches!(join, Join::Right | Join::Full);
                }
            }
            left_names.append(&mut right_names);
            placed.insert(source);
            let bind = |(a, tables): (&Ast, usize)| self.bool(a, &mut Context::Rows { scope, tables, clause: "ON" });
            let rest = rest.into_iter().map(bind).collect::<Res<Vec<_>>>()?;
            let condition = (!rest.is_empty()).then(|| chain(rest, build::and).expr);
            left = match join {
                Join::Inner => left.join(right, &on),
                Join::Left => left.join_as(JoinKind::Left, right, &on, condition),
                Join::Right | Join::Full => {
                    // The same join with its sides exchanged.
                    let turned = |i: usize| if i < widths.0 { i + widths.1 } else { i - widths.0 };
                    let back: Vec<_> = on.iter().map(|(l, r)| (*r, *l)).collect();
                    let turned_condition = condition.clone().map(|c| replace_columns(c, &|i| build::col(turned(i))));
                    if join == Join::Right {
                        left_names.rotate_left(widths.0);
                        scope.columns.iter_mut().filter(|c| placed.contains(&c.source)).for_each(|c| c.at = turned(c.at));
                        right.join_as(JoinKind::Left, left, &back, turned_condition)
                    } else {
                        // A left join, and then the rows of the right side that found no match.
                        self.spend(s.from[source].pos, node_weight(&left) + node_weight(&right))?;
                        let unmatched = right.clone().join_as(JoinKind::Anti, left.clone(), &back, turned_condition);
                        let matched = left.join_as(JoinKind::Left, right, &on, condition);
                        let (mut names, mut both, mut alone) = (Vec::new(), Vec::new(), Vec::new());
                        for c in scope.columns.iter_mut().filter(|c| c.used && placed.contains(&c.source)) {
                            let name = left_names[c.at].clone();
                            both.push((name.clone(), build::col(c.at)));
                            alone.push((name.clone(), if c.source == source { build::col(turned(c.at)) } else { null(c.ty) }));
                            c.at = names.len();
                            names.push(name);
                        }
                        left_names = names;
                        let project = |exprs, input: Node| Node::Project { exprs, input: input.into() };
                        project(both, matched).union(project(alone, unmatched))
                    }
                }
            };
        }
        let mut rows = Rows { node: left, names: left_names };
        let mut filters = Vec::new();
        for c in conditions.iter().filter(|c| !c.used && !c.implied) {
            if c.ast.has_subquery && c.clause == "WHERE" {
                rows.node = apply_filters(std::mem::take(&mut filters), rows.node);
                rows = self.subquery_condition(c.ast, rows, scope, &mut filters)?;
            } else {
                filters.push(self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?);
            }
        }
        rows.node = apply_filters(filters, rows.node);
        Ok((rows, correlated))
    }

    /// The parts of ON, in the order of the sources, and then those of WHERE, except for those
    /// that refer to the query around, which come separately.
    fn conditions<'s>(&mut self, s: &'s Select, scope: &Scope) -> Res<(Vec<Condition<'s>>, Vec<&'s Ast>)> {
        let (mut out, mut correlated) = (Vec::new(), Vec::new());
        let ons = s.from.iter().enumerate().filter_map(|(i, f)| Some((f.on.as_ref()?, i + 1, "ON")));
        for (ast, tables, clause) in ons.chain(s.filter.iter().map(|f| (f, s.from.len(), "WHERE"))) {
            let mut parts = Vec::new();
            conjuncts(ast, &mut parts);
            for p in parts {
                if clause == "WHERE" && scope.sides(p).1 {
                    correlated.push(p);
                    continue;
                }
                let shared = if s.from.len() > 1 { shared_equalities(p) } else { vec![] };
                self.spend(p.pos, 1 + shared.len())?;
                let outer = (clause == "ON" && s.from[tables - 1].join != Join::Inner).then_some(tables - 1);
                let new = |ast, implied| {
                    let sources = sources(ast, scope, tables);
                    Condition { ast, tables, clause, outer, sources, sides: None, late: false, used: false, implied }
                };
                out.push(new(p, false));
                out.extend(shared.into_iter().map(|p| new(p, true)));
            }
        }
        if s.from.len() == 1 {
            return Ok((out, correlated));
        }
        for c in out.iter_mut().filter(|c| !c.ast.has_subquery) {
            let Kind::Compare(CmpOp::Eq, a, b) = &c.ast.kind else { continue };
            let mut ctx = Context::Rows { scope, tables: c.tables, clause: c.clause };
            // Errors are reported when the condition is used.
            let Ok(bound) = self.bind(c.ast, &mut ctx) else { continue };
            // A key is computed for all rows of its side, but WHERE promises that a part
            // sees only rows that passed those before it.
            c.late = bound.fallible && c.clause == "WHERE";
            c.sides = Some((sources(a, scope, c.tables), sources(b, scope, c.tables)));
        }
        Ok((out, correlated))
    }

    /// Apply a part of WHERE that contains subqueries. What a filter can check is left to `filters`.
    fn subquery_condition(&mut self, a: &Ast, mut rows: Rows, scope: &Scope, filters: &mut Vec<Bound>) -> Res<Rows> {
        let mut found = Vec::new();
        subqueries(a, &mut found);
        only_values(&mut found);
        for (at, s) in &found {
            let (joined, value) = rows.with(self.scalar(at.pos, s, scope)?);
            rows = joined;
            self.values.insert(at.pos, value);
        }
        let (test, negated) = match &a.kind {
            Kind::Not(x) => (&**x, true),
            _ => (a, false),
        };
        match &test.kind {
            Kind::Exists(s) => rows = self.semi_join(test.pos, negated, None, s, rows, scope, filters)?,
            Kind::InSelect(x, s) => rows = self.semi_join(test.pos, negated, Some(x), s, rows, scope, filters)?,
            _ => {
                let mut ctx = Context::Rows { scope, tables: scope.tables.len(), clause: "WHERE" };
                filters.push(self.bool(a, &mut ctx)?);
            }
        }
        for (at, _) in found {
            self.values.remove(&at.pos);
        }
        Ok(rows)
    }

    /// Subqueries used as values that are to be joined to the groups. Until then their columns
    /// count from `LATE`.
    fn late(&mut self, found: &[(&Ast, &Select)], scope: &Scope) -> Res<Vec<Scalar>> {
        let (mut late, mut at) = (Vec::new(), LATE);
        for (a, s) in found {
            let q = self.scalar(a.pos, s, scope)?;
            if !q.keys.is_empty() {
                return unsupported(a.pos, "a reference from a subquery outside WHERE to the rows of a query with groups");
            }
            // Without keys `Rows::with` adds a constant to both sides.
            self.values.insert(a.pos, moved(q.value.clone(), at + 1));
            at += q.rows.names.len() + 2;
            late.push(q);
        }
        Ok(late)
    }

    /// A pair of expressions that a correlated part compares for equality: one over the rows
    /// around the subquery and one over its own.
    fn correlation(&mut self, a: &Ast, scope: &Scope) -> Res<Option<(Bound, Bound)>> {
        let Kind::Compare(CmpOp::Eq, x, y) = &a.kind else { return Ok(None) };
        let swapped = match (scope.sides(x), scope.sides(y)) {
            _ if a.has_subquery => return Ok(None),
            ((false, true), (true, false)) => false,
            ((true, false), (false, true)) => true,
            _ => return Ok(None),
        };
        let parent = scope.parent.expect("the part refers to it");
        let context = |scope| Context::Rows { scope, tables: scope.tables.len(), clause: "WHERE" };
        let (first, second) = if swapped { (scope, parent) } else { (parent, scope) };
        let (x, y) = (self.bind(x, &mut context(first))?, self.bind(y, &mut context(second))?);
        let (x, y, _) = comparable(a.pos, x, y)?;
        Ok(Some(if swapped { (y, x) } else { (x, y) }))
    }

    /// The only output of a subquery.
    fn only<T>(&self, pos: usize, mut outputs: Vec<T>) -> Res<T> {
        match (outputs.pop(), outputs.len()) {
            (Some(o), 0) => Ok(o),
            (_, n) => semantic(pos, format!("this subquery must have one column, not {}", n + 1)),
        }
    }

    /// A subquery used as a value, seen from the rows of `outer`. If it refers to them, it is
    /// computed once for each value it compares them with, not once for each row.
    fn scalar(&mut self, pos: usize, s: &Select, outer: &Scope) -> Res<Scalar> {
        self.spend(pos, 1)?;
        let one_row = is_grouped(s) && s.group.is_empty() && s.sets.is_none();
        if !(one_row && is_plain(s)) {
            let without_from = matches!(&s.from[..], [one] if !one.input.is_named());
            if !one_row && !without_from && s.limit.is_none_or(|n| n > 1) {
                return unsupported(pos, "a subquery that may return several rows as a value");
            }
            let r = self.select(s, Some(outer))?;
            let names = unused(&[], r.columns.len() + r.hidden);
            let (_, ty) = self.only(pos, r.columns)?;
            let value = Bound { expr: build::col(0), ty: Some(ty), fallible: false, size: 1, param: None };
            return Ok(Scalar { rows: Rows { node: r.node, names }, keys: vec![], value });
        }
        let (rows, scope, correlated) = self.rows(s, Some(outer), true)?;
        let (mut keys, mut own) = (Vec::new(), Vec::new());
        for part in correlated {
            let Some((theirs, ours)) = self.correlation(part, &scope)? else {
                return unsupported(part.pos, "a subquery used as a value that refers to an outer query by more than equalities");
            };
            keys.push((theirs.expr, own.len()));
            own.push(ours);
        }
        // Without the keys, because a column is no aggregate just because it is compared.
        let mut aggs = Vec::new();
        let outputs = self.outputs(s, &scope, &mut Context::Groups { scope: &scope, keys: &[], aggs: &mut aggs }, false)?;
        let value = self.only(pos, outputs)?.bound;
        self.copies(pos, &value, 4)?;
        let n = own.len();
        // Where nothing matches there is no group, but a count is 0.
        let counts: Vec<_> = aggs.iter().map(|(f, ..)| matches!(f, Func::Distinct(AggFunc::Count) | Func::Plain(AggFunc::Count))).collect();
        let expr = replace_columns(value.expr, &|i| match counts[i] {
            true => build::if_else(build::is_null(build::col(n + i)), build::int(0), build::col(n + i)),
            false => build::col(n + i),
        });
        let names = unused(&[], n + aggs.len());
        let node = self.grouping(s, own, aggs, &scope, rows.node)?;
        Ok(Scalar { rows: Rows { node, names }, keys, value: Bound { expr, size: value.size * 4, ..value } })
    }

    /// `[NOT] EXISTS (s)`, or `x [NOT] IN (s)`: the rows with a match in the subquery, or those
    /// without one.
    #[allow(clippy::too_many_arguments)]
    fn semi_join(
        &mut self,
        pos: usize,
        negated: bool,
        x: Option<&Ast>,
        s: &Select,
        rows: Rows,
        outer: &Scope,
        filters: &mut Vec<Bound>,
    ) -> Res<Rows> {
        self.spend(pos, 1)?;
        let mut pairs = Vec::new();
        let mut others = Vec::new();
        let (inner, scope, y) = if is_plain(s) && !is_grouped(s) {
            // EXISTS does not look at what is selected.
            let (inner, scope, correlated) = self.rows(s, Some(outer), x.is_some())?;
            for part in correlated {
                match self.correlation(part, &scope)? {
                    Some(p) => pairs.push(p),
                    None => others.push(part),
                }
            }
            let all = s.from.len();
            let outputs = self.outputs(s, &scope, &mut Context::Rows { scope: &scope, tables: all, clause: "SELECT" }, false)?;
            let y = x.map(|_| self.only(pos, outputs)).transpose()?.map(|o| o.bound);
            (inner, scope, y)
        } else {
            let r = self.select(s, Some(outer))?;
            let names = unused(&[], r.columns.len() + r.hidden);
            let y = x.map(|_| self.only(pos, r.columns)).transpose()?;
            let y = y.map(|(_, ty)| Bound { expr: build::col(0), ty: Some(ty), fallible: false, size: 1, param: None });
            (Rows { node: r.node, names }, Scope { tables: vec![], columns: vec![], merged: vec![], parent: None }, y)
        };
        // `x NOT IN (s)` is NULL and not true if x is NULL or a value of s is, unless s is empty.
        let mut unknown = None;
        let mut counts = None;
        if let (Some(x), Some(y)) = (x, y) {
            let x = self.bind(x, &mut Context::Rows { scope: outer, tables: outer.tables.len(), clause: "WHERE" })?;
            let (x, y, _) = comparable(pos, x, y)?;
            let certain = !negated || never_null(&x, outer) && never_null(&y, &scope);
            if !certain && !(pairs.is_empty() && others.is_empty()) {
                self.copies(pos, &x, 2)?;
                self.copies(pos, &y, 2)?;
                unknown = Some((x, y));
            } else {
                if !certain {
                    self.copies(pos, &x, 2)?;
                    self.spend(pos, node_weight(&inner.node))?;
                    let count = |name: &str, arg| Aggregate { name: name.into(), func: AggFunc::Count, arg, by: None };
                    let aggs = vec![count("n", None), count("c", Some(y.expr.clone()))];
                    let node = Node::Aggregate { keys: vec![], aggs, input: inner.node.clone().into() };
                    counts = Some((node, x.clone()));
                }
                pairs.push((x, y));
            }
        }
        let (theirs, ours): (Vec<_>, Vec<_>) = pairs.into_iter().map(|(a, b)| (a.expr, b.expr)).unzip();
        let (left, l) = rows.keyed(theirs);
        let (right, r) = inner.keyed(ours);
        let on: Vec<_> = l.into_iter().zip(r).collect();
        let width = left.names.len();
        let mut conditions = Vec::new();
        for part in others {
            conditions.push(self.bool(part, &mut Context::Both { scope: &scope, width })?);
        }
        if let Some((x, y)) = unknown {
            let y = moved(y, width);
            let null = |b: &Bound| Bound { expr: build::is_null(b.expr.clone()), ty: Some(Type::Bool), size: b.size + 1, fallible: b.fallible, param: None };
            conditions.push(chain(vec![null(&x), null(&y), compare(pos, CmpOp::Eq, x, y)?], build::or));
        }
        let condition = (!conditions.is_empty()).then(|| chain(conditions, build::and).expr);
        let kind = if negated { JoinKind::Anti } else { JoinKind::Semi };
        let right = right.beside(&left);
        let mut rows = Rows { node: left.node.join_as(kind, right.node, &on, condition), names: left.names };
        if let Some((node, x)) = counts {
            let n = Bound { expr: build::col(0), ty: Some(Type::Int64), fallible: false, size: 1, param: None };
            let (joined, n) = rows.with(Scalar { rows: Rows { node, names: vec!["n".into(), "c".into()] }, keys: vec![], value: n });
            rows = joined;
            let c = moved(n.clone(), 1);
            let empty = build::cmp(CmpOp::Eq, n.expr.clone(), build::int(0));
            let known = build::and(build::not(build::is_null(x.expr.clone())), build::cmp(CmpOp::Eq, n.expr, c.expr));
            filters.push(Bound { expr: build::or(empty, known), ty: Some(Type::Bool), size: x.size + 9, ..x });
        }
        Ok(rows)
    }

    fn group_key(&mut self, g: &Ast, s: &Select, scope: &Scope) -> Res<Bound> {
        let rows = |clause| Context::Rows { scope, tables: s.from.len(), clause };
        let item = |c: &mut Self, ast: &Ast| {
            if ast.has_aggregate {
                return semantic(g.pos, "GROUP BY refers to an output that contains an aggregate");
            }
            let b = c.bind(ast, &mut rows("GROUP BY"))?;
            typed(ast.pos, b)
        };
        if let Kind::Literal(Value::Int64(n)) = &g.kind {
            return match usize::try_from(*n).ok().and_then(|n| s.items.get(n.checked_sub(1)?)) {
                Some(Item::Star { .. }) => unsupported(g.pos, "GROUP BY position with *"),
                Some(_) if s.items.iter().any(|i| matches!(i, Item::Star { .. })) => {
                    unsupported(g.pos, "GROUP BY position with *")
                }
                Some(Item::Expr { ast, .. }) => item(self, ast),
                None => semantic(g.pos, format!("GROUP BY position {n} is out of range")),
            };
        }
        let Kind::Column { table: None, name } = &g.kind else {
            let b = self.bind(g, &mut rows("GROUP BY"))?;
            return typed(g.pos, b);
        };
        self.spend(g.pos, 1 + (s.items.len() + scope.columns.len()) / 16)?;
        let mut found = None;
        for i in &s.items {
            let Item::Expr { ast, alias: Some(a), .. } = i else { continue };
            if a != name {
                continue;
            }
            // An aggregate cannot be a key, so a column of that name is meant.
            if ast.has_aggregate && scope.has(None, name, s.from.len()) {
                continue;
            }
            let b = item(self, ast)?;
            if found.as_ref().is_some_and(|f: &Bound| !same(&f.expr, &b.expr)) {
                return semantic(g.pos, format!("GROUP BY '{}' matches several outputs", clip(name)));
            }
            found = Some(b);
        }
        match found {
            None => self.bind(g, &mut rows("GROUP BY")),
            Some(f) if !scope.has(None, name, s.from.len()) => Ok(f),
            Some(f) => {
                let column = self.bind(g, &mut rows("GROUP BY"))?;
                if same(&column.expr, &f.expr) {
                    return Ok(f);
                }
                let m = "is both a column and a different output; qualify the column or rename the output";
                semantic(g.pos, format!("GROUP BY '{}' {m}", clip(name)))
            }
        }
    }

    /// `untyped` allows NULLs without a type.
    fn outputs(&mut self, s: &Select, scope: &Scope, ctx: &mut Context, untyped: bool) -> Res<Vec<Output>> {
        let mut out = Vec::new();
        for item in &s.items {
            match item {
                Item::Expr { ast, name, alias } => {
                    let b = self.bind(ast, ctx)?;
                    let bound = if untyped { b } else { typed(ast.pos, b)? };
                    out.push(Output { name: name.clone(), named: alias.is_some(), bound });
                }
                Item::Star { table, pos } => {
                    if table.is_some() && !scope.tables.contains(table) {
                        let t = clip(table.as_deref().unwrap_or_default());
                        return semantic(*pos, format!("unknown table '{t}'"));
                    }
                    // A merged column stands where the first of its parts does.
                    let merges = if table.is_none() { scope.merges(scope.tables.len()) } else { vec![] };
                    for (i, c) in scope.columns.iter().enumerate() {
                        if table.is_none() || scope.tables[c.source] == *table {
                            let merged = merges.iter().find(|m| m.parts.contains(&i));
                            if merged.is_some_and(|m| m.parts[0] != i) {
                                continue;
                            }
                            let bound = self.first(*pos, merged.map_or(&[i], |m| &m.value), scope, ctx)?;
                            out.push(Output { name: c.name.clone(), named: false, bound });
                        }
                    }
                }
            }
            if out.len() > MAX_NODES {
                return too_large(0, format!("more than {MAX_NODES} output columns"));
            }
        }
        Ok(out)
    }

    /// The output column to sort by, added as a hidden one if there is none yet.
    fn order_key(&mut self, ast: &Ast, clause: &str, visible: usize, outputs: &mut Vec<Output>, ctx: &mut Context) -> Res<usize> {
        let pos = ast.pos;
        self.spend(pos, 1 + outputs.len() / 8)?;
        if let Kind::Literal(Value::Int64(n)) = &ast.kind {
            return match usize::try_from(*n) {
                Ok(n) if (1..=visible).contains(&n) => Ok(n - 1),
                _ => semantic(pos, format!("{clause} position {n} is out of range")),
            };
        }
        if let Kind::Column { table: None, name } = &ast.kind {
            let mut hits = (0..visible).filter(|i| outputs[*i].name == *name);
            if let Some(first) = hits.next() {
                if hits.all(|i| same(&outputs[i].bound.expr, &outputs[first].bound.expr)) {
                    return Ok(first);
                }
                return semantic(pos, format!("{clause} '{}' matches several outputs", clip(name)));
            }
        }
        let b = self.bind(ast, ctx)?;
        let bound = typed(pos, b)?;
        if let Some(i) = outputs.iter().position(|x| same(&x.bound.expr, &bound.expr)) {
            return Ok(i);
        }
        outputs.push(Output { name: "order".into(), named: false, bound });
        Ok(outputs.len() - 1)
    }

    fn predicates(&mut self, a: &Ast, ctx: &mut Context) -> Res<Vec<Bound>> {
        let mut parts = Vec::new();
        conjuncts(a, &mut parts);
        parts.into_iter().map(|p| self.bool(p, ctx)).collect()
    }

    fn bool(&mut self, a: &Ast, ctx: &mut Context) -> Res<Bound> {
        let b = self.bind(a, ctx)?;
        match b.ty {
            None => Ok(b.adopt(Type::Bool)),
            Some(Type::Bool) => Ok(b),
            Some(t) => semantic(a.pos, format!("expected a condition, found {t}")),
        }
    }

    /// The first of these columns that is not NULL, seen from the current context.
    fn first(&mut self, pos: usize, found: &[usize], scope: &Scope, ctx: &mut Context) -> Res<Bound> {
        if let [one] = found {
            return self.column(pos, &scope.columns[*one], ctx);
        }
        let mut rows = Context::Rows { scope, tables: scope.tables.len(), clause: "SELECT" };
        let all = found.iter().map(|i| self.column(pos, &scope.columns[*i], &mut rows)).collect::<Res<Vec<_>>>()?;
        let there = |b: &Bound| Bound { expr: build::not(build::is_null(b.expr.clone())), ty: Some(Type::Bool), size: 3, ..b.clone() };
        let b = choose(pos, all[..all.len() - 1].iter().map(there).collect(), all)?;
        self.spend(pos, b.size)?;
        let Context::Groups { keys, .. } = ctx else { return Ok(b) };
        match keys.iter().position(|k| same(&k.expr, &b.expr)) {
            Some(i) => Ok(Bound { expr: build::col(i), size: 1, ..b }),
            None => semantic(pos, format!("column '{}' must appear in GROUP BY or inside an aggregate", clip(&scope.columns[found[0]].name))),
        }
    }

    /// A column of the rows below, seen from the current context.
    fn column(&mut self, pos: usize, c: &Column, ctx: &mut Context) -> Res<Bound> {
        self.spend(pos, 1)?;
        let b = Bound { expr: build::col(c.at), ty: Some(c.ty), fallible: false, size: 1, param: None };
        match ctx {
            Context::Rows { .. } | Context::Both { .. } => Ok(b),
            Context::Groups { keys, .. } => {
                self.spend(pos, keys.len() / 8)?;
                match keys.iter().position(|k| same(&k.expr, &b.expr)) {
                    Some(i) => Ok(Bound { expr: build::col(i), ..b }),
                    None => {
                        let m = "must appear in GROUP BY or inside an aggregate";
                        semantic(pos, format!("column '{}' {m}", clip(&c.name)))
                    }
                }
            }
        }
    }

    fn bind(&mut self, a: &Ast, ctx: &mut Context) -> Res<Bound> {
        let pos = a.pos;
        self.spend(pos, 1)?;
        // An expression equal to a grouping key denotes that key.
        if let Context::Groups { scope, keys, .. } = ctx
            && !a.has_aggregate
            && !a.has_subquery
            && !keys.is_empty()
            && !matches!(a.kind, Kind::Column { .. })
        {
            let mut rows = Context::Rows { scope, tables: scope.tables.len(), clause: "SELECT" };
            let b = self.bind(a, &mut rows)?;
            self.spend(pos, keys.len() / 8)?;
            if let Some(i) = keys.iter().position(|k| same(&k.expr, &b.expr)) {
                return Ok(Bound { expr: build::col(i), ty: b.ty, fallible: false, size: 1, param: None });
            }
        }
        let new = |ty, expr, parts: &[&Bound]| Bound {
            expr,
            ty: Some(ty),
            fallible: parts.iter().any(|b| b.fallible),
            size: 1 + parts.iter().map(|b| b.size).sum::<usize>(),
            param: None,
        };
        Ok(match &a.kind {
            Kind::Column { table, name } => {
                let (scope, tables) = match ctx {
                    Context::Both { scope, width } => {
                        let here = scope.has(table.as_deref(), name, scope.tables.len());
                        let (from, by) = match scope.parent {
                            Some(p) if !here => (p, 0),
                            _ => (*scope, *width),
                        };
                        self.spend(pos, 1 + from.columns.len() / 16)?;
                        let found = from.resolve(pos, table.as_deref(), name, from.tables.len())?;
                        return Ok(moved(self.first(pos, &found, from, ctx)?, by));
                    }
                    Context::Rows { scope, tables, .. } => (*scope, *tables),
                    Context::Groups { scope, .. } => (*scope, scope.tables.len()),
                };
                self.spend(pos, scope.columns.len() / 16)?;
                if table.is_none() && !self.aliases.is_empty() && !scope.has(None, name, tables) {
                    self.spend(pos, 1 + self.aliases.len() / 8)?;
                    let mut hits = self.aliases.iter().filter(|a| a.0 == *name).map(|a| a.1.clone());
                    if let (Some(b), None) = (hits.next(), hits.next()) {
                        self.spend(pos, b.size)?;
                        return Ok(b);
                    }
                }
                let found = scope.resolve(pos, table.as_deref(), name, tables)?;
                self.first(pos, &found, scope, ctx)?
            }
            Kind::Literal(v) => {
                let size = weight(v);
                self.spend(pos, size)?;
                let ty = v.data_type().map(Type::from);
                let expr = Expr::Literal(ty.unwrap_or(Type::Int64).data(), v.clone());
                Bound { expr, ty, fallible: false, size, param: None }
            }
            Kind::Value(v, ty) => {
                let size = weight(v);
                self.spend(pos, size)?;
                Bound { expr: Expr::Literal(ty.data(), v.clone()), ty: Some(*ty), fallible: false, size, param: None }
            }
            Kind::Default => return unsupported(pos, "DEFAULT as a part of an expression"),
            Kind::Param(n, types) => {
                let b = literal(Value::Null);
                match types.get(*n) {
                    Some(t) => Bound { expr: null(t), ty: Some(t), ..b },
                    None => Bound { param: Some((*n, types.clone())), ..b },
                }
            }
            Kind::Neg(x) => {
                let x = self.bind(x, ctx)?;
                match x.ty {
                    // 0 - x would turn 0.0 into +0.0 instead of -0.0.
                    Some(Type::Float64) => {
                        arith(pos, ArithOp::Mul, literal(Value::Float64(-1.0)), x)?
                    }
                    Some(t @ (Type::Date | Type::Timestamp | Type::Instant)) => return semantic(pos, format!("arithmetic on {t}")),
                    _ => arith(pos, ArithOp::Sub, literal(Value::Int64(0)), x)?,
                }
            }
            Kind::Arith(op, x, y) => {
                let (x, y) = (self.bind(x, ctx)?, self.bind(y, ctx)?);
                arith(pos, *op, x, y)?
            }
            Kind::Compare(op, x, y) => {
                let (x, y) = (self.bind(x, ctx)?, self.bind(y, ctx)?);
                compare(pos, *op, x, y)?
            }
            Kind::And(v) | Kind::Or(v) => {
                let parts = v.iter().map(|p| self.bool(p, ctx)).collect::<Res<Vec<_>>>()?;
                let join = if matches!(a.kind, Kind::And(_)) { build::and } else { build::or };
                chain(parts, join)
            }
            Kind::Not(x) => {
                let x = self.bool(x, ctx)?;
                new(Type::Bool, build::not(x.expr.clone()), &[&x])
            }
            Kind::IsNull(x) => {
                let x = self.bind(x, ctx)?;
                new(Type::Bool, build::is_null(x.expr.clone()), &[&x])
            }
            Kind::Between(v) => {
                let [x, low, high] = &**v;
                let x = self.bind(x, ctx)?;
                let (low, high) = (self.bind(low, ctx)?, self.bind(high, ctx)?);
                self.copies(pos, &x, 2)?;
                let above = compare(pos, CmpOp::Ge, x.clone(), low)?;
                let below = compare(pos, CmpOp::Le, x, high)?;
                chain(vec![above, below], build::and)
            }
            Kind::In(x, list) => {
                let x = self.bind(x, ctx)?;
                self.copies(pos, &x, list.len())?;
                let parts = list
                    .iter()
                    .map(|v| {
                        let v = self.bind(v, ctx)?;
                        compare(pos, CmpOp::Eq, x.clone(), v)
                    })
                    .collect::<Res<Vec<_>>>()?;
                chain(parts, build::or)
            }
            Kind::TryCast(x, to) => {
                let x = self.bind(x, ctx)?;
                match x.ty {
                    Some(Type::Utf8) if *to != Type::Utf8 => from_text(x, *to, false),
                    None | Some(Type::Utf8) => self.cast(pos, x, *to)?,
                    Some(from) => return unsupported(pos, format!("TRY_CAST from {from}, only from text")),
                }
            }
            Kind::Round(x, places) => {
                let (x, done) = self.rounded(pos, x, *places, ctx)?;
                if done {
                    return Ok(x);
                }
                match x.ty {
                    // Literals such as 2.675 are exact decimals.
                    Some(Type::Float64) if constant(&x.expr).is_none() => {
                        Bound { expr: build::round(Rounding::Places(*places), x.expr), size: x.size + 1, param: None, ..x }
                    }
                    Some(Type::Long(_)) => self.cast(pos, x, Type::Long(*places))?,
                    None | Some(Type::Int64 | Type::Float64 | Type::Decimal(_)) => self.cast(pos, x, Type::Decimal(*places))?,
                    Some(t) => return semantic(pos, format!("ROUND needs a number, found {t}")),
                }
            }
            Kind::Sqrt(x) => {
                let b = self.bind(x, ctx)?;
                if let Some(t @ (Type::Utf8 | Type::Bool | Type::Date | Type::Timestamp | Type::Instant)) = b.ty {
                    return semantic(pos, format!("SQRT needs a number, found {t}"));
                }
                let b = self.cast(pos, b, Type::Float64)?;
                Bound { expr: build::round(Rounding::Root, b.expr), size: b.size + 1, param: None, ..b }
            }
            Kind::Stored(x, to) => {
                let x = self.bind(x, ctx)?;
                self.stored(pos, x, *to)?
            }
            Kind::Cast(x, to) => {
                let x = match to {
                    Type::Decimal(places) => match self.rounded(pos, x, *places, ctx)? {
                        (x, true) => return Ok(x),
                        (x, false) => x,
                    },
                    _ => self.bind(x, ctx)?,
                };
                let x = self.cast(pos, x, *to)?;
                if *to == Type::Float64 { binary(x) } else { x }
            }
            Kind::Case(operand, whens, other) => self.case(pos, operand.as_deref(), whens, other.as_deref(), ctx)?,
            Kind::Coalesce(values) => {
                let values = values.iter().map(|v| self.bind(v, ctx)).collect::<Res<Vec<_>>>()?;
                let mut conditions = Vec::new();
                for v in &values[..values.len() - 1] {
                    self.copies(pos, v, 1)?;
                    conditions.push(new(Type::Bool, build::not(build::is_null(v.expr.clone())), &[v]));
                }
                choose(pos, conditions, values)?
            }
            Kind::Concat(parts, null) => {
                let mut texts = Vec::new();
                for p in parts {
                    let x = self.bind(p, ctx)?;
                    let x = self.cast(pos, x, Type::Utf8)?;
                    texts.push(if *null {
                        x
                    } else {
                        self.copies(pos, &x, 1)?;
                        let missing = new(Type::Bool, build::is_null(x.expr.clone()), &[&x]);
                        choose(pos, vec![missing], vec![literal(Value::Utf8(String::new())), x])?
                    });
                }
                Bound { ty: Some(Type::Utf8), ..chain(texts, build::concat) }
            }
            Kind::NullIf(both) => {
                let [a, b] = &**both;
                let (a, b) = (self.bind(a, ctx)?, self.bind(b, ctx)?);
                self.copies(pos, &a, 1)?;
                let equal = compare(pos, CmpOp::Eq, a.clone(), b)?;
                choose(pos, vec![equal], vec![literal(Value::Null), a])?
            }
            Kind::Text(f, x) => {
                let x = self.bind(x, ctx)?;
                let e = match x.ty {
                    None => x.clone().adopt(Type::Utf8).expr,
                    Some(Type::Utf8) => x.expr.clone(),
                    Some(t) => return semantic(pos, format!("a text function or LIKE needs utf8, found {t}")),
                };
                new(f.output().into(), build::text_fn(f.clone(), e), &[&x])
            }
            Kind::Now(v, ty) => Bound { ty: Some(*ty), ..literal(Value::Int64(*v)) },
            Kind::Func(f, args) => {
                let args = args.iter().map(|x| self.bind(x, ctx)).collect::<Res<Vec<_>>>()?;
                self.function(pos, *f, args)?
            }
            Kind::Shift { from, months, days, micros } => {
                let x = self.bind(from, ctx)?;
                self.shift(pos, x, *months, *days, *micros)?
            }
            Kind::DatePart(part, x) => {
                let x = self.bind(x, ctx)?;
                self.date_part(pos, *part, x)?
            }
            Kind::Begin(part, x) => {
                let x = self.bind(x, ctx)?;
                let ty = if x.ty == Some(Type::Instant) { Type::Instant } else { Type::Timestamp };
                let day = self.date_part(pos, *part, x)?;
                Bound { ty: Some(ty), ..to_timestamp(pos, day)? }
            }
            Kind::Zone(zone, x) => {
                let x = match self.bind(x, ctx)? {
                    x if x.ty.is_none() => x.adopt(Type::Instant),
                    x if x.ty == Some(Type::Utf8) && matches!(x.expr, Expr::Literal(..)) => parse_time(pos, x, Type::Instant)?,
                    x if x.ty == Some(Type::Date) => to_timestamp(pos, x)?,
                    x => x,
                };
                let to_utc = match x.ty {
                    Some(Type::Instant) => false,
                    Some(Type::Timestamp) => true,
                    _ => return semantic(pos, format!("AT TIME ZONE needs a timestamp, found {}", x.ty.unwrap_or(Type::Utf8))),
                };
                let zone = ZoneFn { zone: *zone, to_utc };
                let ty = if to_utc { Type::Instant } else { Type::Timestamp };
                match x.expr {
                    Expr::Literal(_, Value::Int64(t)) => Bound { ty: Some(ty), ..literal(Value::Int64(zone.of(t))) },
                    _ => new(ty, build::zone(zone, x.expr.clone()), &[&x]),
                }
            }
            Kind::Epoch(x) => {
                let micros = match &x.kind {
                    Kind::Arith(ArithOp::Sub, a, b) => {
                        let (a, b) = (self.bind(a, ctx)?, self.bind(b, ctx)?);
                        if [&a, &b].iter().any(|x| !matches!(x.ty, None | Some(Type::Date | Type::Timestamp | Type::Instant))) {
                            return semantic(pos, format!("EPOCH needs a point in time or the difference of two; {}", crate::parser::BETWEEN_TIMES));
                        }
                        arith(pos, ArithOp::Sub, micros(pos, a)?, micros(pos, b)?)?
                    }
                    _ => micros(pos, self.bind(x, ctx)?)?,
                };
                arith(pos, ArithOp::Div, to_f64(micros), literal(Value::Float64(time::MICROS_PER_SECOND as f64)))?
            }
            Kind::DateDiff(step, ends) => {
                let mut at = |x: &Ast| {
                    let x = self.bind(x, ctx)?;
                    let of = |part, days: &Bound| new(Type::Int64, build::date_part(part, days.expr.clone()), &[days]);
                    let int = |v| literal(Value::Int64(v));
                    let is_date = x.ty == Some(Type::Date);
                    let x = if is_date { x } else { micros(pos, x)? };
                    let mut whole = |x: Bound, unit| {
                        self.copies(pos, &x, 3)?;
                        whole_units(pos, x, unit)
                    };
                    if let Step::Time(unit) = step {
                        return match (unit, is_date) {
                            (Unit::Day, true) => Ok(Bound { ty: Some(Type::Int64), ..x }),
                            (_, true) => arith(pos, ArithOp::Mul, Bound { ty: Some(Type::Int64), ..x }, int(time::MICROS_PER_DAY / unit.micros())),
                            _ => whole(x, *unit),
                        };
                    }
                    let days = if is_date { x } else { whole(x, Unit::Day)? };
                    // Seven days each, whatever day of the week it is, as in DuckDB.
                    if *step == Step::Week {
                        return Ok(Bound { ty: Some(Type::Int64), ..days });
                    }
                    self.copies(pos, &days, 2)?;
                    let year = of(DatePart::Year, &days);
                    let months = |year| arith(pos, ArithOp::Add, arith(pos, ArithOp::Mul, year, int(12))?, of(DatePart::Month, &days));
                    match step {
                        Step::Year => Ok(year),
                        Step::Month => months(year),
                        // January of the year 0 is the month 1.
                        _ => arith(pos, ArithOp::Div, arith(pos, ArithOp::Add, months(year)?, int(2))?, int(3)),
                    }
                };
                let (from, to) = (at(&ends[0])?, at(&ends[1])?);
                let between = arith(pos, ArithOp::Sub, to, from)?;
                if *step == Step::Week { arith(pos, ArithOp::Div, between, literal(Value::Int64(7)))? } else { between }
            }
            Kind::Extract(unit, x) | Kind::Trunc(unit, x) => {
                let x = self.bind(x, ctx)?;
                let x = match x.ty {
                    Some(Type::Date) => to_timestamp(pos, x)?,
                    Some(Type::Timestamp | Type::Instant) => x,
                    None => x.adopt(Type::Timestamp),
                    Some(t) => return semantic(pos, format!("expected a date or timestamp, found {t}")),
                };
                let ty = x.ty;
                self.copies(pos, &x, 6)?;
                let whole = whole_units(pos, x.clone(), *unit)?;
                let int = |v| literal(Value::Int64(v));
                if matches!(a.kind, Kind::Trunc(..)) {
                    Bound { ty, ..arith(pos, ArithOp::Mul, whole, int(unit.micros()))? }
                } else {
                    let larger = if *unit == Unit::Hour { Unit::Day } else if *unit == Unit::Minute { Unit::Hour } else { Unit::Minute };
                    let before = arith(pos, ArithOp::Mul, whole_units(pos, x, larger)?, int(larger.micros() / unit.micros()))?;
                    arith(pos, ArithOp::Sub, whole, before)?
                }
            }
            Kind::Scalar(_) => {
                let Some(b) = self.values.get(&pos).cloned() else {
                    return unsupported(pos, "a subquery as a value anywhere but in SELECT, WHERE, HAVING and ORDER BY");
                };
                self.spend(pos, b.size)?;
                b
            }
            Kind::Exists(_) | Kind::InSelect(..) => {
                return unsupported(pos, "EXISTS or IN with a subquery anywhere but as a whole part of WHERE, joined by AND");
            }
            Kind::Aggregate(func, arg) => self.aggregate(pos, *func, arg, ctx)?,
            Kind::Window(_) => match self.values.get(&pos).cloned() {
                Some(b) => {
                    self.spend(pos, b.size)?;
                    b
                }
                None => return semantic(pos, "window functions are only allowed in SELECT, QUALIFY and ORDER BY"),
            },
        })
    }

    /// Binds what is to be rounded, and whether it is rounded already, which a division of decimals is.
    fn rounded(&mut self, pos: usize, x: &Ast, places: u8, ctx: &mut Context) -> Res<(Bound, bool)> {
        let Kind::Arith(ArithOp::Div, a, b) = &x.kind else { return Ok((self.bind(x, ctx)?, false)) };
        // The division may be a grouping key itself; then its parts are out of reach.
        if matches!(ctx, Context::Groups { keys, .. } if !keys.is_empty()) && !x.has_aggregate && !x.has_subquery {
            let whole = self.bind(x, ctx)?;
            if matches!(whole.expr, Expr::Column(_)) {
                return Ok((whole, false));
            }
        }
        let (a, b) = (self.bind(a, ctx)?, self.bind(b, ctx)?);
        if is_number(&a) && is_number(&b) && (is_decimal(&a) || is_decimal(&b)) && let (Some(a), Some(b)) = (as_decimal(&a), as_decimal(&b)) {
            return Ok((self.quotient(pos, a, b, places)?, true));
        }
        Ok((arith(x.pos, ArithOp::Div, a, b)?, false))
    }

    /// A division of decimals that is rounded anyway, on integers. An f64 in between would not be exact.
    fn quotient(&mut self, pos: usize, (a, i): (Bound, u8), (b, j): (Bound, u8), to: u8) -> Res<Bound> {
        let int = |v| literal(Value::Int64(v));
        let whole = |b: Bound| Bound { ty: Some(Type::Int64), ..b };
        let shift = |b: Bound, places: u8| match places {
            0 => Ok(whole(b)),
            n if n > decimal::MAX_SCALE => unsupported(pos, "a division with that many decimal places"),
            n => arith(pos, ArithOp::Mul, whole(b), int(decimal::power(n))),
        };
        let (up, down) = (j + to, i);
        let (a, b) = (shift(a, up.saturating_sub(down))?, shift(b, down.saturating_sub(up))?);
        self.copies(pos, &a, 3)?;
        self.copies(pos, &b, 4)?;
        let whole = arith(pos, ArithOp::Div, a.clone(), b.clone())?;
        let rest = arith(pos, ArithOp::Sub, a, arith(pos, ArithOp::Mul, whole.clone(), b.clone())?)?;
        let half = arith(pos, ArithOp::Div, arith(pos, ArithOp::Mul, rest, int(2))?, b)?;
        Ok(Bound { ty: Some(Type::Decimal(to)), ..arith(pos, ArithOp::Add, whole, half)? })
    }

    /// A value for a column of a table. A text is read as another type only where the query asks for it.
    fn stored(&mut self, pos: usize, x: Bound, to: Type) -> Res<Bound> {
        let x = written(x);
        let text = x.ty == Some(Type::Utf8) && to != Type::Utf8;
        let loses = match (x.ty, to) {
            (Some(Type::Float64), Type::Decimal(to)) => rescaled(&x, to).is_none(),
            (Some(Type::Float64), Type::Long(to)) => as_decimal(&x).is_none_or(|(_, scale)| scale > to),
            (Some(Type::Float64 | Type::Decimal(_) | Type::Long(_)), Type::Int64) => true,
            _ => false,
        };
        if let (true, Some(from)) = (loses, x.ty) {
            return unsupported(pos, format!("a value that may lose decimal places without CAST or ROUND, that is CAST from {from} to {to}"));
        }
        let x = self.cast(pos, x, to)?;
        if text && !matches!(x.expr, Expr::Literal(..)) {
            return unsupported(pos, format!("a text for a column of type {to} without CAST, that is CAST from utf8 to {to}"));
        }
        Ok(x)
    }

    /// A number from the day of a date or timestamp, or the first day of its week, month and so on.
    fn date_part(&mut self, pos: usize, part: DatePart, x: Bound) -> Res<Bound> {
        let days = match x.ty {
            Some(Type::Date) => x,
            None => x.adopt(Type::Date),
            Some(Type::Timestamp | Type::Instant) => {
                self.copies(pos, &x, 3)?;
                whole_units(pos, x, Unit::Day)?
            }
            Some(t) => return semantic(pos, format!("expected a date or timestamp, found {t}")),
        };
        let ty = if matches!(part, DatePart::Year | DatePart::Month | DatePart::Day) { Type::Int64 } else { Type::Date };
        Ok(Bound { ty: Some(ty), expr: build::date_part(part, days.expr), fallible: days.fallible, size: days.size + 1, param: None })
    }

    fn function(&mut self, pos: usize, f: Function, args: Vec<Bound>) -> Res<Bound> {
        use ArithOp::{Add, Div, Mul, Sub};
        let only = |args: Vec<Bound>| args.into_iter().next().expect("counted by the parser");
        let number = |x: Bound| match x.ty {
            None => Ok(x.adopt(Type::Int64)),
            _ if is_number(&x) => Ok(exact(x)),
            Some(t) => semantic(pos, format!("expected a number, found {t}")),
        };
        let text = |x: Bound| match x.ty {
            None => Ok(x.adopt(Type::Utf8)),
            Some(Type::Utf8) => Ok(x),
            Some(t) => semantic(pos, format!("expected a text, found {t}; write CAST(x AS VARCHAR)")),
        };
        let count = |x: Bound| match x.ty {
            None => Ok(x.adopt(Type::Int64)),
            Some(Type::Int64) => Ok(x),
            Some(t) => semantic(pos, format!("expected an integer, found {t}")),
        };
        Ok(match f {
            Function::Call(f) => {
                let mut fitting = Vec::new();
                for (x, ty) in args.into_iter().zip(f.inputs()) {
                    fitting.push(match ty {
                        DataType::Utf8 => text(x)?,
                        DataType::Int64 => count(x)?,
                        _ => {
                            let x = number(x)?;
                            self.cast(pos, x, Type::Float64)?
                        }
                    });
                }
                call(f, fitting, f.output().into())
            }
            Function::Abs => {
                let x = number(only(args))?;
                self.copies(pos, &x, 2)?;
                if x.ty == Some(Type::Float64) {
                    // Of both zeros it is the positive one.
                    let zero = literal(Value::Float64(0.0));
                    choose(pos, vec![compare(pos, CmpOp::Le, x.clone(), zero.clone())?], vec![arith(pos, Sub, zero, x.clone())?, x])?
                } else {
                    choose(pos, vec![compare(pos, CmpOp::Lt, x.clone(), int(0))?], vec![arith(pos, Sub, int(0), x.clone())?, x])?
                }
            }
            Function::Sign => {
                let x = number(only(args))?;
                self.copies(pos, &x, 2)?;
                let conditions = [CmpOp::Gt, CmpOp::Lt, CmpOp::Eq].map(|op| compare(pos, op, x.clone(), int(0)));
                choose(pos, conditions.into_iter().collect::<Res<_>>()?, vec![int(1), int(-1), int(0), literal(Value::Null)])?
            }
            Function::Mod => {
                let mut both = args.into_iter().map(number);
                let (a, b) = (both.next().expect("counted by the parser")?, both.next().expect("counted by the parser")?);
                let (a, b, ty) = unify(pos, a, b)?;
                match ty {
                    Type::Float64 => call(CallFn::Mod, vec![a, b], ty),
                    Type::Long(_) => return unsupported(pos, "the rest of a division with more than 18 digits; CAST both operands to fewer"),
                    _ => {
                        self.copies(pos, &a, 1)?;
                        self.copies(pos, &b, 1)?;
                        let whole = |x: Bound| Bound { ty: Some(Type::Int64), ..x };
                        let (a, b) = (whole(a), whole(b));
                        let times = arith(pos, Mul, arith(pos, Div, a.clone(), b.clone())?, b)?;
                        Bound { ty: Some(ty), ..arith(pos, Sub, a, times)? }
                    }
                }
            }
            Function::Floor | Function::Ceil | Function::Trunc => {
                let x = number(only(args))?;
                match x.ty {
                    Some(Type::Float64) => {
                        let f = if f == Function::Floor { CallFn::Floor } else if f == Function::Ceil { CallFn::Ceil } else { CallFn::Trunc };
                        call(f, vec![x], Type::Float64)
                    }
                    Some(Type::Decimal(scale @ 1..)) => {
                        self.copies(pos, &x, 3)?;
                        let x = Bound { ty: Some(Type::Int64), ..x };
                        let divided = |x| arith(pos, Div, x, int(decimal::power(scale)));
                        let whole = divided(x.clone())?;
                        // One towards 0 first, then the division, which also goes there, leaves out the integers.
                        let (op, by) = if f == Function::Floor { (CmpOp::Lt, 1) } else { (CmpOp::Gt, -1) };
                        let out = if f == Function::Trunc {
                            whole
                        } else {
                            let beyond = compare(pos, op, x.clone(), int(0))?;
                            let away = arith(pos, Sub, divided(arith(pos, Add, x, int(by))?)?, int(by))?;
                            choose(pos, vec![beyond], vec![away, whole])?
                        };
                        Bound { ty: Some(Type::Decimal(0)), ..out }
                    }
                    Some(Type::Long(1..)) => {
                        self.copies(pos, &x, 4)?;
                        let near = self.cast(pos, x.clone(), Type::Long(0))?;
                        self.copies(pos, &near, 4)?;
                        let corrected = |op, by: i64| {
                            let beyond = compare(pos, op, near.clone(), x.clone())?;
                            choose(pos, vec![beyond], vec![arith(pos, Add, near.clone(), int(by))?, near.clone()])
                        };
                        match f {
                            Function::Floor => corrected(CmpOp::Gt, -1)?,
                            Function::Ceil => corrected(CmpOp::Lt, 1)?,
                            _ => choose(pos, vec![compare(pos, CmpOp::Lt, x.clone(), int(0))?], vec![corrected(CmpOp::Lt, 1)?, corrected(CmpOp::Gt, -1)?])?,
                        }
                    }
                    _ => x,
                }
            }
            Function::Greatest | Function::Least => {
                let common = common_type(pos, &args)?;
                if common.ty.is_none() {
                    return Ok(only(args));
                }
                let args = args.into_iter().map(|x| unify(pos, x, common.clone()).map(|(x, ..)| x)).collect::<Res<Vec<_>>>()?;
                let op = if f == Function::Greatest { CmpOp::Ge } else { CmpOp::Le };
                let missing = |x: &Bound| Bound { expr: build::is_null(x.expr.clone()), ty: Some(Type::Bool), size: x.size + 1, param: None, ..*x };
                let mut conditions = Vec::new();
                for (i, x) in args[..args.len() - 1].iter().enumerate() {
                    let later = &args[i + 1..];
                    // None of those before it has won, so one of these is beyond them.
                    let mut parts = Vec::new();
                    for y in later {
                        self.copies(pos, x, 1)?;
                        self.copies(pos, y, 2)?;
                        parts.push(chain(vec![missing(y), compare(pos, op, x.clone(), y.clone())?], build::or));
                    }
                    if later.len() > 1 {
                        let there = missing(x);
                        parts.push(Bound { expr: build::not(there.expr), ..there });
                    }
                    conditions.push(chain(parts, build::and));
                }
                choose(pos, conditions, args)?
            }
            Function::Contains | Function::StartsWith | Function::EndsWith => {
                let mut both = args.into_iter().map(text);
                let (s, part) = (both.next().expect("counted by the parser")?, both.next().expect("counted by the parser")?);
                if let Expr::Literal(_, Value::Utf8(p)) = &part.expr && !p.contains(['%', '_', '\\']) {
                    let pattern = match f {
                        Function::Contains => format!("%{p}%"),
                        Function::StartsWith => format!("{p}%"),
                        _ => format!("%{p}"),
                    };
                    return Ok(Bound { expr: build::text_fn(TextFn::like(&pattern), s.expr), ty: Some(Type::Bool), size: s.size + 1, ..s });
                }
                if f == Function::Contains {
                    return compare(pos, CmpOp::Gt, call(CallFn::Position, vec![s, part], Type::Int64), int(0));
                }
                self.copies(pos, &part, 1)?;
                let length = call(CallFn::Length, vec![part.clone()], Type::Int64);
                let end = call(if f == Function::StartsWith { CallFn::Left } else { CallFn::Right }, vec![s, length], Type::Utf8);
                compare(pos, CmpOp::Eq, end, part)?
            }
            Function::AddMonths => {
                let mut both = args.into_iter();
                let (x, by) = (both.next().expect("counted by the parser"), count(both.next().expect("counted by the parser"))?);
                self.later(pos, x, by)?
            }
            Function::LastDay => {
                let first = self.date_part(pos, DatePart::MonthStart, only(args))?;
                let next = self.later(pos, first, int(1))?;
                moved_by(pos, next, -1)?
            }
            Function::Calendar(part) => {
                let x = only(args);
                let x = match x.ty {
                    Some(Type::Date) => x,
                    _ => {
                        let x = Bound { ty: Some(Type::Timestamp), ..micros(pos, x)? };
                        self.cast(pos, x, Type::Date)?
                    }
                };
                self.copies(pos, &x, 4)?;
                let of = |part, x: &Bound| Bound { expr: build::date_part(part, x.expr.clone()), ty: Some(Type::Int64), size: x.size + 1, param: None, ..*x };
                let days = Bound { ty: Some(Type::Int64), ..x };
                let week = of(DatePart::WeekStart, &days);
                let thursday = arith(pos, Add, week.clone(), int(3))?;
                let since = |x: Bound, start: Bound| arith(pos, Sub, x, start);
                match part {
                    Calendar::Quarter => arith(pos, Div, arith(pos, Add, of(DatePart::Month, &days), int(2))?, int(3))?,
                    Calendar::WeekYear => of(DatePart::Year, &thursday),
                    Calendar::Week => {
                        let start = of(DatePart::YearStart, &thursday);
                        arith(pos, Add, arith(pos, Div, since(thursday, start)?, int(7))?, int(1))?
                    }
                    Calendar::Weekday => arith(pos, Add, since(days, week)?, int(1))?,
                    // Sunday is the first day of a week that begins one day earlier.
                    Calendar::FromSunday => {
                        let next = arith(pos, Add, days, int(1))?;
                        let start = of(DatePart::WeekStart, &next);
                        since(next, start)?
                    }
                    Calendar::YearDay => {
                        let start = of(DatePart::YearStart, &days);
                        arith(pos, Add, since(days, start)?, int(1))?
                    }
                }
            }
        })
    }

    /// A date or timestamp so many months later.
    fn later(&mut self, pos: usize, x: Bound, months: Bound) -> Res<Bound> {
        let (x, ty) = match x.ty {
            Some(t @ (Type::Date | Type::Timestamp | Type::Instant)) => (x, t),
            None => (x.adopt(Type::Date), Type::Date),
            Some(t) => return semantic(pos, format!("expected a date or timestamp, found {t}")),
        };
        if let (Expr::Literal(_, Value::Int64(v)), Expr::Literal(_, Value::Int64(by))) = (&x.expr, &months.expr) {
            let day = if ty == Type::Date { 1 } else { time::MICROS_PER_DAY };
            return match time::add_months(v.div_euclid(day), *by) {
                Some(d) => Ok(Bound { ty: Some(ty), ..int(d * day + v.rem_euclid(day)) }),
                None => semantic(pos, "the date leaves the years 0001 to 9999"),
            };
        }
        if ty == Type::Date {
            return Ok(call(CallFn::AddMonths, vec![x, months], ty));
        }
        self.copies(pos, &x, 6)?;
        let day = int(time::MICROS_PER_DAY);
        let days = whole_units(pos, x.clone(), Unit::Day)?;
        let midnight = arith(pos, ArithOp::Mul, days.clone(), day.clone())?;
        let rest = arith(pos, ArithOp::Sub, Bound { ty: Some(Type::Int64), ..x }, midnight)?;
        let moved = arith(pos, ArithOp::Mul, call(CallFn::AddMonths, vec![days, months], Type::Int64), day)?;
        Ok(Bound { ty: Some(ty), ..arith(pos, ArithOp::Add, moved, rest)? })
    }

    fn shift(&mut self, pos: usize, x: Bound, months: i64, days: i64, micros: i64) -> Res<Bound> {
        let x = match x.ty {
            None => x.adopt(if micros == 0 { Type::Date } else { Type::Timestamp }),
            Some(Type::Date) if micros != 0 => to_timestamp(pos, x)?,
            Some(Type::Date | Type::Timestamp | Type::Instant) => x,
            Some(t) => return semantic(pos, format!("expected a date or timestamp before INTERVAL, found {t}")),
        };
        if matches!(x.expr, Expr::Literal(_, Value::Null)) {
            return Ok(x);
        }
        let x = if months == 0 { x } else { self.later(pos, x, int(months))? };
        // One of the two is 0.
        let by = if x.ty == Some(Type::Date) { Some(days) } else { days.checked_mul(time::MICROS_PER_DAY).map(|d| d + micros) };
        match by {
            Some(by) => moved_by(pos, x, by),
            None => semantic(pos, "the INTERVAL is too long"),
        }
    }

    fn cast(&mut self, pos: usize, x: Bound, to: Type) -> Res<Bound> {
        Ok(match (x.ty, to) {
            (None, to) => x.adopt(to),
            (Some(from), to) if from == to => x,
            (Some(Type::Int64 | Type::Decimal(_) | Type::Long(_)), Type::Float64) => to_f64(x),
            (Some(Type::Float64), Type::Long(to)) if as_decimal(&x).is_none() => wide(LongFn::FromF64(to), vec![x], Type::Long(to)),
            (Some(Type::Int64 | Type::Float64 | Type::Decimal(_) | Type::Long(_)), Type::Long(to)) => {
                let (x, from) = as_long(x).expect("an exact number");
                places(x, from, to)
            }
            (Some(Type::Long(from)), Type::Decimal(to)) => wide(LongFn::ToI64, vec![places(x, from, to)], Type::Decimal(to)),
            (Some(Type::Long(from)), Type::Int64) => wide(LongFn::ToI64, vec![places(x, from, 0)], Type::Int64),
            (Some(Type::Utf8), Type::Long(to)) => match &x.expr {
                Expr::Literal(_, Value::Utf8(s)) if let Some(v) = long::parse_rounded(s.trim_matches(' '), to) => long_literal(v, to),
                _ => from_text(x, Type::Long(to), true),
            },
            (Some(from), Type::Decimal(to)) => match (rescaled(&x, to), from) {
                (Some(x), _) => x,
                (None, Type::Int64) => rescale(pos, x, 0, to)?,
                (None, Type::Decimal(from)) if from < to => rescale(pos, x, from, to)?,
                (None, Type::Decimal(from)) => {
                    self.copies(pos, &x, 3)?;
                    rounded(pos, x, from - to, to)?
                }
                (None, Type::Utf8) => from_text(x, Type::Decimal(to), true),
                (None, Type::Float64) => match constant(&x.expr) {
                    Some((v, scale)) if scale > to => rounded(pos, literal(Value::Int64(v)), scale - to, to)?,
                    _ => to_integer(x, Rounding::Decimal(to), Type::Decimal(to)),
                },
                _ => return unsupported(pos, format!("this CAST from {from} to {}", Type::Decimal(to))),
            },
            (Some(Type::Float64), Type::Int64) if constant(&x.expr).is_none() => to_integer(x, Rounding::Whole, to),
            (Some(Type::Float64 | Type::Decimal(_)), Type::Int64) => {
                let whole = match x.ty {
                    Some(Type::Decimal(0)) => x,
                    _ => self.cast(pos, x, Type::Decimal(0))?,
                };
                Bound { ty: Some(to), ..whole }
            }
            (Some(Type::Utf8), Type::Date | Type::Timestamp | Type::Instant) if matches!(x.expr, Expr::Literal(..)) => {
                parse_time(pos, x, to)?
            }
            (Some(Type::Utf8), to) => from_text(x, to, true),
            (Some(from), Type::Utf8) => {
                Bound { ty: Some(Type::Utf8), size: x.size + 1, expr: build::to_text(from.meaning(), x.expr), ..x }
            }
            (Some(Type::Date), Type::Timestamp | Type::Instant) => Bound { ty: Some(to), ..to_timestamp(pos, x)? },
            // Without AT TIME ZONE, UTC is meant.
            (Some(Type::Timestamp | Type::Instant), Type::Timestamp | Type::Instant) => Bound { ty: Some(to), ..x },
            (Some(Type::Timestamp | Type::Instant), Type::Date) => {
                self.copies(pos, &x, 3)?;
                Bound { ty: Some(Type::Date), ..whole_units(pos, x, Unit::Day)? }
            }
            (Some(from), to) => return unsupported(pos, format!("CAST from {from} to {to}")),
        })
    }

    /// The results get one type: NULL adopts that of the others, and i64 next to
    /// f64 is converted.
    fn case(
        &mut self,
        pos: usize,
        operand: Option<&Ast>,
        whens: &[(Ast, Ast)],
        other: Option<&Ast>,
        ctx: &mut Context,
    ) -> Res<Bound> {
        let operand = operand.map(|x| self.bind(x, ctx)).transpose()?;
        if let Some(x) = &operand {
            self.copies(pos, x, whens.len())?;
        }
        let mut conditions = Vec::new();
        let mut results = Vec::new();
        for (when, then) in whens {
            conditions.push(match &operand {
                None => self.bool(when, ctx)?,
                Some(x) => {
                    let when = self.bind(when, ctx)?;
                    compare(pos, CmpOp::Eq, x.clone(), when)?
                }
            });
            results.push(self.bind(then, ctx)?);
        }
        results.push(match other {
            Some(e) => self.bind(e, ctx)?,
            None => literal(Value::Null),
        });
        choose(pos, conditions, results)
    }

    fn aggregate(&mut self, pos: usize, func: Func, args: &[Ast], ctx: &mut Context) -> Res<Bound> {
        let (scope, keys, aggs) = match ctx {
            Context::Groups { scope, keys, aggs } if func == Func::Grouping => {
                let mut found = Vec::new();
                for a in args {
                    let name = if let Kind::Column { table: None, name } = &a.kind { self.key_names.iter().find(|k| k.0 == *name) } else { None };
                    let at = match name {
                        Some(k) => Some(k.1),
                        None => {
                            let b = self.bind(a, &mut Context::Rows { scope, tables: scope.tables.len(), clause: "GROUPING" })?;
                            keys.iter().position(|k| same(&k.expr, &b.expr))
                        }
                    };
                    let Some(at) = at else { return semantic(a.pos, "GROUPING needs what stands in GROUP BY") };
                    found.push(build::col(at));
                }
                let i = aggs.iter().position(|a| a.0 == func && same(&a.1, &found)).unwrap_or(aggs.len());
                if i == aggs.len() {
                    aggs.push((func, found, Type::Int64));
                }
                return Ok(Bound { expr: build::col(keys.len() + i), ty: Some(Type::Int64), fallible: false, size: 1, param: None });
            }
            Context::Groups { scope, keys, aggs } => (*scope, keys.len(), aggs),
            Context::Both { .. } => return semantic(pos, "aggregates are not allowed in WHERE"),
            Context::Rows { clause, .. } => {
                return semantic(pos, format!("aggregates are not allowed in {clause}"));
            }
        };
        let mut bound = Vec::new();
        for a in args {
            let mut rows = Context::Rows { scope, tables: scope.tables.len(), clause: "an aggregate" };
            let b = self.bind(a, &mut rows)?;
            bound.push(typed(a.pos, b)?);
        }
        self.spend(pos, 1 + aggs.len() / 4)?;
        let mut add = |func: Func, args: Vec<Expr>, ty: Type| {
            let i = aggs.iter().position(|(f, a, _)| *f == func && same(a, &args)).unwrap_or_else(|| {
                aggs.push((func, args, ty));
                aggs.len() - 1
            });
            Bound { expr: build::col(keys + i), ty: Some(ty), fallible: false, size: 1, param: None }
        };
        match func {
            Func::Quantile(share @ Share { between: true, .. }) => {
                let x = bound.remove(0);
                if !is_number(&x) {
                    let m = format!("cannot interpolate between two values of type {}; QUANTILE_DISC(x, 0.5) takes one of them", x.ty.expect("typed"));
                    return semantic(pos, m);
                }
                Ok(add(Func::Plain(AggFunc::Quantile(share)), vec![to_f64(x).expr], Type::Float64))
            }
            Func::Quantile(share) if matches!(bound[0].ty.expect("typed").data(), DataType::Int64 | DataType::Float64) => {
                let x = bound.remove(0);
                Ok(add(Func::Plain(AggFunc::Quantile(share)), vec![x.expr], x.ty.expect("typed")))
            }
            Func::Spread { sample, root } => {
                let x = match bound.remove(0) {
                    x if is_long(&x) => to_f64(x),
                    x => x,
                };
                let places = match x.ty {
                    Some(Type::Int64 | Type::Float64) => 0,
                    Some(Type::Decimal(places)) => places,
                    t => return semantic(pos, format!("a standard deviation or variance needs numbers, found {}", t.expect("typed"))),
                };
                let whole = Bound { ty: Some(if places > 0 { Type::Int64 } else { x.ty.expect("typed") }), ..x };
                let count = add(Func::Plain(AggFunc::Count), vec![whole.expr.clone()], Type::Int64);
                let squares = add(Func::Plain(AggFunc::Squares), vec![whole.expr], Type::Float64);
                let by = if sample { build::arith(ArithOp::Sub, count.expr.clone(), build::int(1)) } else { count.expr.clone() };
                let mut by = build::to_f64(by);
                if places > 0 {
                    let one = decimal::power(places) as f64;
                    by = build::arith(ArithOp::Mul, by, build::float(one * one));
                }
                let mut value = build::arith(ArithOp::Div, squares.expr, by);
                if root {
                    value = build::round(Rounding::Root, value);
                }
                // One value says nothing about a sample.
                let enough = build::cmp(CmpOp::Gt, count.expr, build::int(i64::from(sample)));
                let expr = build::if_else(enough, value, null(Type::Float64));
                Ok(Bound { expr, ty: Some(Type::Float64), fallible: false, size: 16, param: None })
            }
            Func::Collect { distinct, .. } => {
                let args: Vec<_> = bound.into_iter().map(|b| b.expr).collect();
                if distinct && !args[1..].is_empty() {
                    let with_filter = if let Expr::If(_, x, _) = &args[0] { x } else { &args[0] };
                    let Expr::Concat(_, text) = with_filter else { unreachable!("with a separator") };
                    // The text of a number sorts in another way than the number, but each has only one.
                    let own = matches!(&**text, Expr::ToText(_, x) if same(&**x, &args[1])) || same(&**text, &args[1]);
                    if !own || args.len() > 2 {
                        return semantic(pos, "with DISTINCT the values can only be sorted by themselves");
                    }
                }
                Ok(add(func, args, Type::Utf8))
            }
            Func::ArgMax | Func::ArgMin | Func::Mode | Func::Quantile(_) => {
                let ty = bound[0].ty.expect("typed");
                Ok(add(func, bound.into_iter().map(|b| b.expr).collect(), ty))
            }
            Func::Avg if let [x] = &*bound && is_long(x) => {
                let x = bound.remove(0);
                let count = add(Func::Plain(AggFunc::Count), vec![x.expr.clone()], Type::Int64);
                let sum = add(Func::Plain(AggFunc::LongSum), vec![x.expr], x.ty.expect("typed"));
                arith(pos, ArithOp::Div, to_f64(sum), to_f64(count))
            }
            Func::Plain(AggFunc::Sum) if let [x] = &*bound && is_long(x) => {
                let x = bound.remove(0);
                Ok(add(Func::Plain(AggFunc::LongSum), vec![x.expr], x.ty.expect("typed")))
            }
            _ => self.aggregate_of(pos, func, bound.pop(), &mut |f, arg, ty| add(f, arg.into_iter().collect(), ty)),
        }
    }

    /// An aggregate of `arg` made of those that `add` can compute.
    fn aggregate_of(
        &mut self,
        pos: usize,
        func: Func,
        arg: Option<Bound>,
        add: &mut dyn FnMut(Func, Option<Expr>, Type) -> Bound,
    ) -> Res<Bound> {
        let numeric = |b: &Bound| match b.ty {
            Some(t) if !matches!(t, Type::Int64 | Type::Float64 | Type::Decimal(_) | Type::Long(_)) => {
                semantic(pos, format!("cannot sum or average {t}"))
            }
            _ => Ok(()),
        };
        Ok(match (func, arg) {
            (Func::AvgDistinct | Func::Distinct(AggFunc::Sum), Some(Bound { ty: Some(Type::Long(_)), .. })) => {
                return unsupported(pos, "SUM and AVG with DISTINCT of decimals with more than 18 digits; write SELECT DISTINCT in a subquery");
            }
            (Func::Plain(AggFunc::Sum), Some(x)) if let Some(ty @ Type::Long(_)) = x.ty => {
                self.copies(pos, &x, 4)?;
                let part = |n| add(Func::Plain(AggFunc::Sum), Some(build::long(LongFn::Part(n), vec![x.expr.clone()])), Type::Int64);
                wide(LongFn::Join, [0, 1, 2, 3].map(part).into(), ty)
            }
            (Func::Avg, Some(x)) if matches!(x.ty, Some(Type::Long(_))) => {
                let count = add(Func::Plain(AggFunc::Count), Some(x.expr.clone()), Type::Int64);
                let sum = self.aggregate_of(pos, Func::Plain(AggFunc::Sum), Some(x), add)?;
                arith(pos, ArithOp::Div, to_f64(sum), to_f64(count))?
            }
            (Func::Avg | Func::AvgDistinct, Some(x)) => {
                numeric(&x)?;
                self.copies(pos, &x, 2)?;
                let of = |f| if func == Func::Avg { Func::Plain(f) } else { Func::Distinct(f) };
                let count = add(of(AggFunc::Count), Some(x.expr.clone()), Type::Int64);
                let (x, scale) = match x.ty {
                    Some(Type::Float64) => (x, 0),
                    Some(Type::Decimal(scale)) => (to_f64(Bound { ty: Some(Type::Int64), ..x }), scale),
                    _ => (to_f64(x), 0),
                };
                let sum = add(of(AggFunc::Sum), Some(x.expr), Type::Float64);
                let mut count = to_f64(count);
                if scale > 0 {
                    count = arith(pos, ArithOp::Mul, count, literal(Value::Float64(decimal::power(scale) as f64)))?;
                }
                // For no input the sum is NULL, and so is the quotient.
                arith(pos, ArithOp::Div, sum, count)?
            }
            (Func::Plain(f) | Func::Distinct(f), Some(x)) => {
                if f == AggFunc::Sum {
                    numeric(&x)?;
                }
                let ty = if f == AggFunc::Count { Type::Int64 } else { x.ty.expect("typed") };
                add(func, Some(x.expr), ty)
            }
            (_, Some(_)) => unreachable!("not made of others"),
            (_, None) => add(Func::Plain(AggFunc::Count), None, Type::Int64),
        })
    }

    /// Account for duplicating an expression before doing it.
    fn copies(&mut self, at: usize, x: &Bound, n: usize) -> Res<()> {
        self.spend(at, x.size.saturating_mul(n))
    }
}

/// Conjuncts apply left to right: one that can fail sees only rows that passed all
/// earlier ones. Those that cannot fail share a filter with their predecessors,
/// which gives the same result with fewer nodes.
/// The frame of a plan. `by` is the type of the first key in the order.
fn frame(f: crate::parser::Frame, by: Option<Type>) -> Res<Frame> {
    use jssdb_jqir::Edge as To;
    let steps = |d: Distance| match (f.unit, d, by) {
        (FrameUnit::Rows | FrameUnit::Groups, Distance::Number(n, _), _) => Ok(n),
        (_, Distance::Number(n, 0), Some(Type::Int64)) => Ok(n),
        (_, Distance::Number(n, scale), Some(Type::Decimal(to))) if scale <= to => {
            n.checked_mul(decimal::power(to - scale)).map_or_else(|| unsupported(f.pos, "RANGE with a distance that large"), Ok)
        }
        (_, Distance::Micros(n), Some(Type::Timestamp | Type::Instant)) => Ok(n),
        (_, Distance::Micros(n), Some(Type::Date)) if n % time::MICROS_PER_DAY == 0 => Ok(n / time::MICROS_PER_DAY),
        (_, _, Some(Type::Float64)) => unsupported(f.pos, "RANGE with a distance in the order of an f64; write CAST(x AS DECIMAL(18, 2)) or similar in ORDER BY"),
        (_, Distance::Number(..), Some(Type::Date | Type::Timestamp | Type::Instant)) => semantic(f.pos, "RANGE over dates and timestamps needs a distance such as INTERVAL '7' DAY"),
        (_, Distance::Number(..), Some(Type::Int64 | Type::Decimal(_))) => semantic(f.pos, "RANGE with a distance that has more decimal places than the values in ORDER BY"),
        (_, Distance::Micros(_), Some(Type::Date)) => semantic(f.pos, "RANGE over dates needs a distance in whole days"),
        (_, _, by) => semantic(f.pos, format!("RANGE with such a distance in the order of {}", by.map_or("nothing".into(), |t| t.to_string()))),
    };
    let edge = |e| {
        Ok(match e {
            Edge::First => To::First,
            Edge::Current => To::Near(0),
            Edge::Before(d) => To::Near(-steps(d)?),
            Edge::After(d) => To::Near(steps(d)?),
            Edge::Last => To::Last,
        })
    };
    Ok(Frame { unit: f.unit, from: edge(f.from)?, to: edge(f.to)? })
}

/// Compute the window functions. Returns also where the column of each is.
fn apply_windows(mut rows: Rows, over: Vec<Over>) -> (Rows, Vec<usize>) {
    let mut place = vec![0; over.iter().map(|o| o.funcs.len()).sum()];
    // All expressions become columns first, so that no window sees the results of another in them.
    let mut exprs: Vec<Expr> = Vec::new();
    let mut at = |e: &Expr| {
        exprs.iter().position(|x| same(x, e)).unwrap_or_else(|| {
            exprs.push(e.clone());
            exprs.len() - 1
        })
    };
    let mut specs = Vec::new();
    for o in over {
        let partition: Vec<_> = o.partition.iter().map(&mut at).collect();
        let order: Vec<_> = o.order.iter().map(|(e, d, n)| (at(e), *d, *n)).collect();
        let funcs: Vec<_> = o.funcs.into_iter().map(|(id, f, arg)| (id, f, arg.as_ref().map(&mut at))).collect();
        specs.push((partition, order, funcs));
    }
    let mut columns = Vec::new();
    if !exprs.is_empty() {
        (rows, columns) = rows.keyed(exprs);
    }
    for (partition, order, funcs) in specs {
        let names = unused(&rows.names, funcs.len());
        let key = |(c, descending, nulls_first): (usize, bool, bool)| SortKey { column: columns[c], descending, nulls_first };
        let mut calls = Vec::new();
        for (name, (id, func, arg)) in names.iter().zip(funcs) {
            place[id] = rows.names.len() + calls.len();
            calls.push(Windowed { name: name.clone(), func, arg: arg.map(|c| columns[c]) });
        }
        let partition: Vec<_> = partition.into_iter().map(|c| columns[c]).collect();
        rows.node = rows.node.window(&partition, order.into_iter().map(key).collect(), calls);
        rows.names.extend(names);
    }
    (rows, place)
}

fn apply_filters(parts: Vec<Bound>, mut node: Node) -> Node {
    let mut stages: Vec<Vec<Expr>> = Vec::new();
    for p in parts {
        match stages.last_mut() {
            Some(s) if !p.fallible => s.push(p.expr),
            _ => stages.push(vec![p.expr]),
        }
    }
    for s in stages {
        node = node.filter(balanced(s, build::and));
    }
    node
}

fn literal(v: Value) -> Bound {
    let ty = v.data_type().map(Type::from);
    Bound { expr: Expr::Literal(ty.unwrap_or(Type::Int64).data(), v), ty, fallible: false, size: 1, param: None }
}

fn null(ty: Type) -> Expr {
    build::null(ty.data())
}

/// Turn a text literal into a date or timestamp.
fn to_integer(x: Bound, how: Rounding, ty: Type) -> Bound {
    Bound { expr: build::round(how, x.expr), ty: Some(ty), fallible: true, size: x.size + 1, param: None }
}

/// `TRY_CAST` gives NULL for a text that is no such value, `CAST` fails.
fn from_text(x: Bound, ty: Type, strict: bool) -> Bound {
    let reading = Reading { ty: ty.data(), meaning: ty.meaning(), strict };
    Bound { expr: build::from_text(reading, x.expr), ty: Some(ty), fallible: x.fallible || strict, size: x.size + 1, param: None }
}

fn parse_time(at: usize, b: Bound, ty: Type) -> Res<Bound> {
    let Expr::Literal(_, Value::Utf8(s)) = &b.expr else {
        return Ok(Bound { expr: null(ty), ty: Some(ty), ..b });
    };
    let (v, form) = match ty {
        Type::Date => (time::parse_date(s), "YYYY-MM-DD"),
        Type::Instant => (time::parse_instant(s), "YYYY-MM-DD HH:MM:SS+HH:MM"),
        _ => (time::parse_timestamp(s), "YYYY-MM-DD HH:MM:SS"),
    };
    match v {
        Some(v) => Ok(Bound { ty: Some(ty), ..literal(Value::Int64(v)) }),
        None => semantic(at, format!("'{}' is not a {ty} of the form {form}", clip(s))),
    }
}

/// The same with a fixed number of days or microseconds, whichever `b` counts.
fn moved_by(at: usize, b: Bound, by: i64) -> Res<Bound> {
    let ty = b.ty;
    if by == 0 {
        return Ok(b);
    }
    let x = Bound { ty: Some(Type::Int64), ..b };
    let moved = match x.expr {
        Expr::Literal(_, Value::Int64(v)) if v.checked_add(by).is_some() => literal(Value::Int64(v + by)),
        _ => arith(at, ArithOp::Add, x, literal(Value::Int64(by)))?,
    };
    Ok(Bound { ty, ..moved })
}

/// Computed at once if the operands are constants. What fails then fails only if a row needs it.
fn call(f: CallFn, args: Vec<Bound>, ty: Type) -> Bound {
    let known = args.iter().map(|a| if let Expr::Literal(_, v) = &a.expr { Some(v.clone()) } else { None }).collect::<Option<Vec<_>>>();
    // Long results would be copied with the plan.
    match known.map(|v| f.apply(&v)) {
        Some(Ok(Value::Null)) => return Bound { expr: null(ty), ty: Some(ty), ..literal(Value::Null) },
        Some(Ok(v)) if weight(&v) <= 1 + args.iter().map(|a| a.size).sum::<usize>() => return Bound { ty: Some(ty), size: weight(&v), ..literal(v) },
        _ => {}
    }
    let size = 1 + args.iter().map(|a| a.size).sum::<usize>();
    let fallible = f.can_fail() || args.iter().any(|a| a.fallible);
    Bound { expr: build::call(f, args.into_iter().map(|a| a.expr).collect()), ty: Some(ty), fallible, size, param: None }
}

/// A literal such as 2.5 as the exact decimal it is.
fn exact(b: Bound) -> Bound {
    match b.ty {
        Some(Type::Float64) => as_decimal(&b).map_or(b, |(x, _)| x),
        _ => b,
    }
}

fn int(v: i64) -> Bound {
    literal(Value::Int64(v))
}


fn to_timestamp(at: usize, b: Bound) -> Res<Bound> {
    let days = Bound { ty: Some(Type::Int64), ..b };
    let micros = match days.expr {
        Expr::Literal(_, Value::Int64(d)) if d.checked_mul(time::MICROS_PER_DAY).is_some() => {
            literal(Value::Int64(d * time::MICROS_PER_DAY))
        }
        _ => arith(at, ArithOp::Mul, days, literal(Value::Int64(time::MICROS_PER_DAY)))?,
    };
    Ok(Bound { ty: Some(Type::Timestamp), ..micros })
}

/// The microseconds of a date or timestamp since 1970.
fn micros(at: usize, x: Bound) -> Res<Bound> {
    let x = match x.ty {
        Some(Type::Date) => to_timestamp(at, x)?,
        Some(Type::Timestamp | Type::Instant) => x,
        None => x.adopt(Type::Timestamp),
        Some(t) => return semantic(at, format!("expected a date or timestamp, found {t}")),
    };
    Ok(Bound { ty: Some(Type::Int64), ..x })
}

/// How many whole units a timestamp is after 1970, rounded down also before it.
fn whole_units(at: usize, b: Bound, unit: Unit) -> Res<Bound> {
    let int = |v| literal(Value::Int64(v));
    let x = Bound { ty: Some(Type::Int64), ..b };
    if matches!(x.expr, Expr::Literal(_, Value::Null)) {
        return Ok(x);
    }
    let divided = |x| arith(at, ArithOp::Div, x, int(unit.micros()));
    let before = compare(at, CmpOp::Lt, x.clone(), int(0))?;
    let below = arith(at, ArithOp::Sub, divided(arith(at, ArithOp::Add, x.clone(), int(1))?)?, int(1))?;
    let above = divided(x)?;
    let size = 1 + before.size + below.size + above.size;
    Ok(Bound { expr: build::if_else(before.expr, below.expr, above.expr), ty: Some(Type::Int64), fallible: true, size, param: None })
}

fn typed(at: usize, b: Bound) -> Res<Bound> {
    match b.ty {
        Some(_) => Ok(b),
        None if b.param.is_some() => Ok(b.adopt(Type::Utf8)),
        None => semantic(at, "NULL needs a type here; write CAST(NULL AS BIGINT) or similar"),
    }
}

/// What tells `CAST(2.675 AS DOUBLE)` from the literal 2.675: adding it changes no f64.
const NOTHING: f64 = -0.0;

/// A constant that somebody wants as an f64, which computes and rounds like one in a column.
fn binary(b: Bound) -> Bound {
    if constant(&b.expr).is_none() {
        return b;
    }
    Bound { expr: build::arith(ArithOp::Add, b.expr, build::float(NOTHING)), size: b.size + 2, param: None, ..b }
}

/// The constant that `binary` was given.
fn written(b: Bound) -> Bound {
    match b.expr {
        Expr::Arith(ArithOp::Add, x, y) if is_nothing(&y) => Bound { expr: *x, size: b.size - 2, ..b },
        expr => Bound { expr, ..b },
    }
}

fn is_nothing(e: &Expr) -> bool {
    matches!(e, Expr::Literal(_, Value::Float64(v)) if v.to_bits() == NOTHING.to_bits())
}

/// The exact value of a numeric constant, as an integer and a scale without trailing zeros.
/// The f64 of a literal such as 0.05 shows as the digits it was written with, and sums,
/// differences and products of literals are computed anew: 0.06 - 0.01 is 0.05 here.
fn constant(e: &Expr) -> Option<(i64, u8)> {
    let shortest = |mut v: i64, mut scale: u8| {
        while scale > 0 && v % 10 == 0 {
            (v, scale) = (v / 10, scale - 1);
        }
        (v, scale)
    };
    match e {
        Expr::Literal(_, Value::Int64(v)) => Some((*v, 0)),
        Expr::Literal(_, Value::Float64(v)) => {
            let text = v.to_string();
            let scale = text.split_once('.').map_or(0, |(_, places)| places.len());
            let scale = u8::try_from(scale).ok().filter(|s| *s <= decimal::MAX_SCALE)?;
            Some(shortest(decimal::parse(&text, scale)?, scale))
        }
        Expr::Arith(_, _, b) if is_nothing(b) => None,
        Expr::Arith(op, a, b) => {
            let ((a, i), (b, j)) = (constant(a)?, constant(b)?);
            if *op == ArithOp::Mul {
                let scale = i + j;
                return (scale <= decimal::MAX_SCALE).then_some(shortest(a.checked_mul(b)?, scale));
            }
            let scale = i.max(j);
            let (a, b) = (scale_up(a, scale - i)?, scale_up(b, scale - j)?);
            let v = match op {
                ArithOp::Add => a.checked_add(b)?,
                ArithOp::Sub => a.checked_sub(b)?,
                _ => return None,
            };
            Some(shortest(v, scale))
        }
        _ => None,
    }
}

fn scale_up(v: i64, places: u8) -> Option<i64> {
    v.checked_mul(decimal::power(places))
}

/// A constant or text literal as a decimal of this scale, if it is one exactly.
fn rescaled(b: &Bound, to: u8) -> Option<Bound> {
    let v = match (&b.expr, b.ty) {
        (Expr::Literal(_, Value::Utf8(s)), Some(Type::Utf8)) => decimal::parse(s, to)?,
        (e, Some(Type::Int64 | Type::Float64)) => {
            let (v, scale) = constant(e)?;
            scale_up(v, to.checked_sub(scale)?)?
        }
        _ => return None,
    };
    Some(Bound { ty: Some(Type::Decimal(to)), ..literal(Value::Int64(v)) })
}

/// Integers of one scale as those of a larger one.
fn rescale(at: usize, b: Bound, from: u8, to: u8) -> Res<Bound> {
    let ty = Some(Type::Decimal(to));
    if from == to {
        return Ok(Bound { ty, ..b });
    }
    if let Expr::Literal(_, Value::Int64(v)) = &b.expr
        && let Some(v) = scale_up(*v, to - from)
    {
        return Ok(Bound { ty, ..literal(Value::Int64(v)) });
    }
    let x = Bound { ty: Some(Type::Int64), ..b };
    Ok(Bound { ty, ..arith(at, ArithOp::Mul, x, literal(Value::Int64(decimal::power(to - from))))? })
}

/// Integers without their last digits, as a decimal of scale `to`. A half is rounded away from zero.
fn rounded(at: usize, b: Bound, digits: u8, to: u8) -> Res<Bound> {
    let int = |v| literal(Value::Int64(v));
    let (x, power) = (Bound { ty: Some(Type::Int64), ..b }, decimal::power(digits));
    let whole = arith(at, ArithOp::Div, x.clone(), int(power))?;
    // At most 18 digits are cut off, so twice the rest still fits.
    let rest = arith(at, ArithOp::Sub, x, arith(at, ArithOp::Mul, whole.clone(), int(power))?)?;
    let up = arith(at, ArithOp::Div, arith(at, ArithOp::Mul, rest, int(2))?, int(power))?;
    Ok(Bound { ty: Some(Type::Decimal(to)), ..arith(at, ArithOp::Add, whole, up)? })
}

/// The integer and the scale of an operand that meets a decimal; `None` if it is an f64
/// that is not an exact constant.
fn as_decimal(b: &Bound) -> Option<(Bound, u8)> {
    match b.ty? {
        Type::Decimal(scale) => Some((b.clone(), scale)),
        Type::Int64 | Type::Float64 if let Some((v, scale)) = constant(&b.expr) => {
            Some((Bound { ty: Some(Type::Decimal(scale)), ..literal(Value::Int64(v)) }, scale))
        }
        Type::Int64 => Some((Bound { ty: Some(Type::Decimal(0)), ..b.clone() }, 0)),
        _ => None,
    }
}

fn is_decimal(b: &Bound) -> bool {
    matches!(b.ty, Some(Type::Decimal(_)))
}

fn is_number(b: &Bound) -> bool {
    matches!(b.ty, Some(Type::Int64 | Type::Float64 | Type::Decimal(_) | Type::Long(_)))
}

fn is_long(b: &Bound) -> bool {
    matches!(b.ty, Some(Type::Long(_)))
}

fn long_literal(v: i128, scale: u8) -> Bound {
    Bound { ty: Some(Type::Long(scale)), ..literal(Value::Utf8(long::encode(v))) }
}

/// Computed at once if the operands are constants. What fails then fails only if a row needs it.
fn wide(f: LongFn, args: Vec<Bound>, ty: Type) -> Bound {
    let known = args.iter().map(|a| if let Expr::Literal(_, v) = &a.expr { Some(v.clone()) } else { None }).collect::<Option<Vec<_>>>();
    match known.map(|v| f.apply(&v)) {
        Some(Ok(Value::Null)) => Bound { expr: null(ty), ty: Some(ty), ..literal(Value::Null) },
        Some(Ok(v)) => Bound { ty: Some(ty), ..literal(v) },
        _ => {
            let size = 1 + args.iter().map(|a| a.size).sum::<usize>();
            Bound { expr: build::long(f, args.into_iter().map(|a| a.expr).collect()), ty: Some(ty), fallible: true, size, param: None }
        }
    }
}

/// A number as a decimal with up to 38 digits, and its scale. `None` for an f64 that is not an exact constant.
fn as_long(b: Bound) -> Option<(Bound, u8)> {
    if let Some(Type::Long(scale)) = b.ty {
        return Some((b, scale));
    }
    let (x, scale) = as_decimal(&b)?;
    Some((wide(LongFn::Of, vec![Bound { ty: Some(Type::Int64), ..x }], Type::Long(scale)), scale))
}

/// A long decimal of the scale `from` with another one.
fn places(b: Bound, from: u8, to: u8) -> Bound {
    match from.cmp(&to) {
        std::cmp::Ordering::Less => wide(LongFn::Up(to - from), vec![b], Type::Long(to)),
        std::cmp::Ordering::Equal => b,
        std::cmp::Ordering::Greater => wide(LongFn::Down(from - to), vec![b], Type::Long(to)),
    }
}

/// Two numbers, one of them a long decimal, as such ones with the larger scale, or as f64 if one is an f64.
fn unify_longs(a: Bound, b: Bound) -> (Bound, Bound, Type) {
    match (as_long(a.clone()), as_long(b.clone())) {
        (Some((x, i)), Some((y, j))) => {
            let to = i.max(j);
            (places(x, i, to), places(y, j, to), Type::Long(to))
        }
        _ => (to_f64(a), to_f64(b), Type::Float64),
    }
}

/// A product of decimals that may have more than 18 digits.
fn long_product(at: usize, a: Bound, b: Bound) -> Res<Bound> {
    let constant = [&a, &b].iter().any(|x| matches!(x.expr, Expr::Literal(..)));
    let (Some((x, i)), Some((y, j))) = (as_long(a.clone()), as_long(b.clone())) else {
        return arith(at, ArithOp::Mul, to_f64(a), to_f64(b));
    };
    match i + j {
        scale if scale <= long::MAX_DIGITS => Ok(wide(LongFn::Mul, vec![x, y], Type::Long(scale))),
        // Someone wrote more digits than can count.
        _ if constant => arith(at, ArithOp::Mul, to_f64(a), to_f64(b)),
        scale => unsupported(at, format!("a product with {scale} decimal places; CAST an operand to DOUBLE or to fewer places")),
    }
}

/// Two numbers, one of them a decimal, with a common type: a decimal of the larger scale, or
/// f64 if one is an f64, or a constant that has no place in such a decimal.
fn unify_decimals(at: usize, a: Bound, b: Bound) -> Res<(Bound, Bound, Type)> {
    if let (Some((x, i)), Some((y, j))) = (as_decimal(&a), as_decimal(&b)) {
        let scale = i.max(j);
        let fits = |b: &Bound, from: u8| match &b.expr {
            Expr::Literal(_, Value::Int64(v)) => scale_up(*v, scale - from).is_some(),
            _ => true,
        };
        if fits(&x, i) && fits(&y, j) {
            return Ok((rescale(at, x, i, scale)?, rescale(at, y, j, scale)?, Type::Decimal(scale)));
        }
    }
    Ok((to_f64(a), to_f64(b), Type::Float64))
}

/// The type `unify_decimals` would give to all of these numbers and NULLs at once.
fn common_decimal(all: &[Bound]) -> Type {
    let typed = all.iter().filter(|b| b.ty.is_some());
    if all.iter().any(is_long) {
        let scales = typed.map(|b| as_long(b.clone()).map(|(_, s)| s)).collect::<Option<Vec<_>>>();
        return scales.map_or(Type::Float64, |s| Type::Long(s.into_iter().max().unwrap_or(0)));
    }
    let Some(all) = typed.map(as_decimal).collect::<Option<Vec<_>>>() else { return Type::Float64 };
    let scale = all.iter().map(|(_, s)| *s).max().unwrap_or(0);
    let fits = |(b, from): &(Bound, u8)| match &b.expr {
        Expr::Literal(_, Value::Int64(v)) => scale_up(*v, scale - from).is_some(),
        _ => true,
    };
    if all.iter().all(fits) { Type::Decimal(scale) } else { Type::Float64 }
}

/// `*` and `/` where one operand is a decimal. A quotient is an f64.
fn scale_decimals(at: usize, op: ArithOp, a: Bound, b: Bound) -> Res<Bound> {
    let (Some((x, i)), Some((y, j))) = (as_decimal(&a), as_decimal(&b)) else {
        return arith(at, op, to_f64(a), to_f64(b));
    };
    let int = |b: Bound| Bound { ty: Some(Type::Int64), ..b };
    let (x, y) = (int(x), int(y));
    if op == ArithOp::Mul {
        let scale = i + j;
        if scale > decimal::MAX_SCALE {
            return long_product(at, a, b);
        }
        return Ok(Bound { ty: Some(Type::Decimal(scale)), ..arith(at, op, x, y)? });
    }
    // Dividing the integers and moving the point on one side only rounds less often.
    let shift = |b: Bound, places: u8| match places {
        0 => Ok(b),
        n => arith(at, ArithOp::Mul, b, literal(Value::Float64(decimal::power(n) as f64))),
    };
    let (x, y) = (shift(to_f64(x), j.saturating_sub(i))?, shift(to_f64(y), i.saturating_sub(j))?);
    arith(at, op, x, y)
}

/// Of an i64, f64 or decimal.
fn to_f64(b: Bound) -> Bound {
    match b.ty {
        Some(Type::Float64) => return b,
        Some(Type::Long(scale)) => return wide(LongFn::ToF64(scale), vec![b], Type::Float64),
        Some(Type::Decimal(scale)) => {
            let x = to_f64(Bound { ty: Some(Type::Int64), ..b });
            let one = decimal::power(scale) as f64;
            return match x.expr {
                Expr::Literal(_, Value::Float64(v)) => literal(Value::Float64(v / one)),
                e => Bound { expr: build::arith(ArithOp::Div, e, build::float(one)), size: x.size + 2, ..x },
            };
        }
        _ => {}
    }
    let expr = match b.expr {
        Expr::Literal(_, Value::Int64(v)) => build::float(v as f64),
        e => build::to_f64(e),
    };
    Bound { expr, ty: Some(Type::Float64), fallible: b.fallible, size: b.size + 1, param: None }
}

/// Give both operands one type: NULL adopts the other side's, i64 meeting f64 and dates
/// meeting timestamps are converted, and a text literal meeting either of those is parsed.
fn unify(at: usize, a: Bound, b: Bound) -> Res<(Bound, Bound, Type)> {
    use Type::{Date, Float64, Instant, Int64, Timestamp, Utf8};
    let null = Bound::adopt;
    Ok(match (a.ty, b.ty) {
        (None, None) => (null(a, Int64), null(b, Int64), Int64),
        (None, Some(t)) => (null(a, t), b, t),
        (Some(t), None) => (a, null(b, t), t),
        (Some(Int64), Some(Float64)) => (to_f64(a), b, Float64),
        (Some(Float64), Some(Int64)) => (a, to_f64(b), Float64),
        (Some(x), Some(y)) if x == y => (a, b, x),
        _ if (is_long(&a) || is_long(&b)) && is_number(&a) && is_number(&b) => unify_longs(a, b),
        _ if (is_decimal(&a) || is_decimal(&b)) && is_number(&a) && is_number(&b) => unify_decimals(at, a, b)?,
        (Some(Date), Some(Timestamp)) => (to_timestamp(at, a)?, b, Timestamp),
        (Some(Timestamp), Some(Date)) => (a, to_timestamp(at, b)?, Timestamp),
        // A timestamp next to a point in time is one in UTC.
        (Some(Timestamp), Some(Instant)) | (Some(Instant), Some(Timestamp)) => (Bound { ty: Some(Instant), ..a }, Bound { ty: Some(Instant), ..b }, Instant),
        (Some(Date), Some(Instant)) => (Bound { ty: Some(Instant), ..to_timestamp(at, a)? }, b, Instant),
        (Some(Instant), Some(Date)) => (a, Bound { ty: Some(Instant), ..to_timestamp(at, b)? }, Instant),
        (Some(Utf8), Some(t @ (Date | Timestamp | Instant))) if matches!(a.expr, Expr::Literal(..)) => (parse_time(at, a, t)?, b, t),
        (Some(t @ (Date | Timestamp | Instant)), Some(Utf8)) if matches!(b.expr, Expr::Literal(..)) => (a, parse_time(at, b, t)?, t),
        (Some(x), Some(y)) => return semantic(at, format!("cannot combine {x} with {y}")),
    })
}

fn arith(at: usize, op: ArithOp, a: Bound, b: Bound) -> Res<Bound> {
    use Type::{Date, Int64};
    // Days are added to and subtracted from dates like integers.
    let int = |b: Bound| Bound { ty: Some(Int64), ..b };
    match (a.ty, op, b.ty) {
        (Some(Date), ArithOp::Add | ArithOp::Sub, Some(Int64)) | (Some(Int64), ArithOp::Add, Some(Date)) => {
            return Ok(Bound { ty: Some(Date), ..arith(at, op, int(a), int(b))? });
        }
        (Some(Date), ArithOp::Sub, Some(Date)) => return arith(at, op, int(a), int(b)),
        (Some(Date | Type::Timestamp | Type::Instant), ArithOp::Sub, Some(Date | Type::Timestamp | Type::Instant)) => {
            return unsupported(at, format!("the difference of two timestamps alone; {}", crate::parser::BETWEEN_TIMES));
        }
        (_, ArithOp::Mul, _) if (is_long(&a) || is_long(&b)) && is_number(&a) && is_number(&b) => return long_product(at, a, b),
        (_, ArithOp::Mul | ArithOp::Div, _) if (is_decimal(&a) || is_decimal(&b)) && is_number(&a) && is_number(&b) => {
            return scale_decimals(at, op, a, b);
        }
        _ => {}
    }
    let (a, b, ty) = unify(at, a, b)?;
    if op == ArithOp::Div && matches!(ty, Type::Decimal(_) | Type::Long(_)) {
        return arith(at, op, to_f64(a), to_f64(b));
    }
    if let Type::Long(_) = ty {
        return Ok(wide(if op == ArithOp::Add { LongFn::Add } else { LongFn::Sub }, vec![a, b], ty));
    }
    if !matches!(ty, Type::Int64 | Type::Float64 | Type::Decimal(_)) {
        return semantic(at, format!("arithmetic on {ty}"));
    }
    let fallible = ty != Type::Float64 || a.fallible || b.fallible;
    let size = a.size + b.size + 1;
    Ok(Bound { expr: build::arith(op, a.expr, b.expr), ty: Some(ty), fallible, size, param: None })
}

/// The first of the `results` whose condition holds, else the last one, which has none.
fn choose(pos: usize, conditions: Vec<Bound>, results: Vec<Bound>) -> Res<Bound> {
    let common = common_type(pos, &results)?;
    let mut results = results.into_iter().rev().map(|r| match common.ty {
        Some(_) => unify(pos, r, common.clone()).map(|(r, ..)| r),
        None => Ok(r),
    });
    let mut out = results.next().expect("there is always a default")?;
    for (c, r) in conditions.into_iter().rev().zip(results) {
        let r = r?;
        out = Bound {
            fallible: c.fallible || r.fallible || out.fallible,
            size: 1 + c.size + r.size + out.size,
            param: None,
            expr: build::if_else(c.expr, r.expr, out.expr),
            ty: common.ty,
        };
    }
    Ok(out)
}

/// An operand of the type that all of these get if they stand for the same thing. It has none if all are NULL.
fn common_type(pos: usize, results: &[Bound]) -> Res<Bound> {
    let mut common = literal(Value::Null);
    for r in results {
        // Literals stay, because a text may turn out to be a date.
        let sample = match r.expr {
            Expr::Literal(..) => Bound { param: None, ..r.clone() },
            _ => Bound { expr: build::col(0), ty: r.ty, fallible: false, size: 1, param: None },
        };
        if common.ty.is_some() || r.ty.is_some() {
            let (a, b, ty) = unify(pos, common, sample)?;
            // A literal must not hide that something else decided on f64.
            let kept = if matches!(a.expr, Expr::Literal(..)) { b } else { a };
            common = Bound { ty: Some(ty), ..kept };
        }
    }
    if results.iter().any(|b| is_decimal(b) || is_long(b)) {
        // Pairs do not settle this: one result may need more places than all others.
        common = Bound { expr: build::col(0), ty: Some(common_decimal(results)), fallible: false, size: 1, param: None };
    }
    Ok(common)
}

/// As `unify`, for values that are only compared: none is too large for the places of the other.
fn comparable(at: usize, a: Bound, b: Bound) -> Res<(Bound, Bound, Type)> {
    if (is_long(&a) || is_long(&b)) && let (Some((x, i)), Some((y, j))) = (is_number(&a).then(|| as_long(a.clone())).flatten(), is_number(&b).then(|| as_long(b.clone())).flatten()) {
        let to = Type::Long(i.max(j));
        let up = |x: Bound, by: u8| if by == 0 { x } else { wide(LongFn::UpTo(by), vec![x], to) };
        return Ok((up(x, j.saturating_sub(i)), up(y, i.saturating_sub(j)), to));
    }
    unify(at, a, b)
}

fn compare(at: usize, op: CmpOp, a: Bound, b: Bound) -> Res<Bound> {
    let (a, b, _) = comparable(at, a, b)?;
    // Both have one type now, and only a plain constant is compared with the bounds of a block.
    let (a, b) = (written(a), written(b));
    let (fallible, size) = (a.fallible || b.fallible, a.size + b.size + 1);
    Ok(Bound { expr: build::cmp(op, a.expr, b.expr), ty: Some(Type::Bool), fallible, size, param: None })
}

fn chain(parts: Vec<Bound>, join: fn(Expr, Expr) -> Expr) -> Bound {
    let fallible = parts.iter().any(|p| p.fallible);
    let size = parts.iter().map(|p| p.size + 1).sum();
    let expr = balanced(parts.into_iter().map(|p| p.expr).collect(), join);
    Bound { expr, ty: Some(Type::Bool), fallible, size, param: None }
}
