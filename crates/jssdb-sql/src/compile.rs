use crate::parser::{Ast, Func, Input, Item, Kind, Order, Select, Source, clip};
use crate::{Query, Res, semantic, too_large, unsupported};
use jssdb_jqir::{AggFunc, Aggregate, ArithOp, Catalog, CmpOp, Expr, JoinKind, MAX_NODES, Node, SortKey, build};
use crate::types::{Type, Unit};
use jssdb_types::{Value, decimal, time};
use std::collections::{BTreeSet, HashSet};

/// Bounds total work, including re-binding and the copies BETWEEN and IN make,
/// so that a short query cannot expand exponentially.
const MAX_WORK: usize = 1_000_000;

pub fn compile(select: &Select, catalog: &dyn Catalog) -> Res<Query> {
    let mut c = Compiler { catalog, work: 0 };
    let r = c.select(select)?;
    let meanings = r.columns.iter().map(|(_, t)| t.meaning()).collect();
    Ok(Query { plan: r.node.into_plan(catalog), hidden: r.hidden, meanings })
}

/// A compiled SELECT. The node's columns are `columns`, then `hidden` more.
struct Relation {
    node: Node,
    columns: Vec<(String, Type)>,
    hidden: usize,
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

struct Scope {
    tables: Vec<Option<String>>,
    columns: Vec<Column>,
}

#[derive(Clone)]
struct Bound {
    expr: Expr,
    /// `None` for a NULL literal whose type the context decides.
    ty: Option<Type>,
    /// Contains integer arithmetic, also behind a decimal or date, the only thing that can raise an error.
    fallible: bool,
    size: usize,
}

/// `Avg` never gets here, since it is a sum and a count.
type Agg = (Func, Option<Expr>, Type);

/// What column names refer to.
enum Context<'a> {
    /// Rows of the first `tables` sources. The text names the clause.
    Rows { scope: &'a Scope, tables: usize, clause: &'static str },
    /// The output of an aggregation: `keys`, then `aggs`.
    Groups { scope: &'a Scope, keys: &'a [Bound], aggs: &'a mut Vec<Agg> },
}

struct Output {
    name: String,
    bound: Bound,
}

struct Compiler<'a> {
    catalog: &'a dyn Catalog,
    work: usize,
}

/// The cost of copying a plan.
fn node_weight(n: &Node) -> usize {
    fn expr(e: &Expr) -> usize {
        1 + match e {
            Expr::Column(_) => 0,
            Expr::Literal(_, v) => weight(v),
            Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) => expr(a),
            Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) => expr(a) + expr(b),
            Expr::If(c, a, b) => expr(c) + expr(a) + expr(b),
        }
    }
    let named = |es: &[(String, Expr)]| es.iter().map(|(n, e)| 1 + n.len() / 64 + expr(e)).sum::<usize>();
    1 + match n {
        Node::Scan { columns, .. } => columns.len() / 8,
        Node::Filter { predicate, input } => expr(predicate) + node_weight(input),
        Node::Project { exprs, input } => named(exprs) + node_weight(input),
        Node::Aggregate { keys, aggs, input } => {
            let aggs = aggs.iter().map(|a| 1 + a.arg.as_ref().map_or(0, expr)).sum::<usize>();
            named(keys) + aggs + node_weight(input)
        }
        Node::Join { on, condition, left, right, .. } => {
            on.len() + condition.as_ref().map_or(0, expr) + node_weight(left) + node_weight(right)
        }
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

fn for_each_column(a: &Ast, f: &mut dyn FnMut(Option<&str>, &str)) {
    if let Kind::Column { table, name } = &a.kind {
        f(table.as_deref(), name);
    }
    a.kind.children().into_iter().for_each(|c| for_each_column(c, f));
}

fn columns_in_order(names: Vec<String>) -> Vec<(String, Expr)> {
    names.into_iter().enumerate().map(|(i, n)| (n, build::col(i))).collect()
}

/// Give every output a distinct name: a repeated `x` becomes `x_1`, `x_2`, ...
fn distinct_names(names: Vec<String>) -> Vec<String> {
    let mut taken: HashSet<String> = names.iter().cloned().collect();
    let mut seen = HashSet::new();
    let mut next = std::collections::HashMap::<String, usize>::new();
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
    /// The source whose LEFT JOIN it belongs to.
    outer: Option<usize>,
    /// The sources it refers to.
    sources: BTreeSet<usize>,
    /// The sources that both sides of an equality refer to, if it may become a join key.
    sides: Option<(BTreeSet<usize>, BTreeSet<usize>)>,
    /// It is a join key.
    used: bool,
    /// It follows from another part and need not be checked if it is no join key.
    implied: bool,
}

impl<'a> Condition<'a> {
    /// Whether one side refers to `source` alone and the other to `placed` ones. A LEFT JOIN
    /// has only its own condition, which no other join may use.
    fn connects(&self, source: usize, left: bool, placed: &BTreeSet<usize>) -> bool {
        let alone = |s: &BTreeSet<usize>| s.len() == 1 && s.contains(&source);
        let before = |s: &BTreeSet<usize>| !s.is_empty() && s.is_subset(placed);
        let here = self.outer == left.then_some(source);
        !self.used && here && self.sides.as_ref().is_some_and(|(a, b)| alone(a) && before(b) || alone(b) && before(a))
    }
    fn operands(&self) -> [&'a Ast; 2] {
        match &self.ast.kind {
            Kind::Compare(_, a, b) => [a, b],
            _ => unreachable!("only equalities have sides"),
        }
    }
}

/// The sources that an expression refers to. Unknown names are reported when it is bound.
fn sources(a: &Ast, scope: &Scope, tables: usize) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    for_each_column(a, &mut |t, n| found.extend(scope.resolve(a.pos, t, n, tables).ok().map(|c| c.source)));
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

impl Scope {
    fn matches<'a>(&'a self, table: Option<&'a str>, name: &'a str, tables: usize) -> impl Iterator<Item = usize> + 'a {
        let hit = move |c: &Column| {
            c.source < tables
                && c.name == name
                && table.is_none_or(|t| self.tables[c.source].as_deref() == Some(t))
        };
        (0..self.columns.len()).filter(move |i| hit(&self.columns[*i]))
    }

    fn resolve(&self, at: usize, table: Option<&str>, name: &str, tables: usize) -> Res<&Column> {
        let mut hits = self.matches(table, name, tables);
        match (hits.next(), hits.next()) {
            (Some(i), None) => Ok(&self.columns[i]),
            (Some(_), Some(_)) => {
                semantic(at, format!("column {} is ambiguous; qualify it", show(table, name)))
            }
            _ => semantic(at, format!("unknown column {}", show(table, name))),
        }
    }
}

impl Compiler<'_> {
    fn spend(&mut self, at: usize, n: usize) -> Res<()> {
        self.work += n;
        if self.work > MAX_WORK { too_large(at, "query needs too much work to compile") } else { Ok(()) }
    }

    fn select(&mut self, s: &Select) -> Res<Relation> {
        let mut scope = Scope { tables: vec![], columns: vec![] };
        let mut inputs = Vec::new();
        for src in &s.from {
            inputs.push(self.open(src, &mut scope)?);
        }
        self.mark_used(s, &mut scope)?;
        let mut node = self.join(s, inputs, &mut scope)?;
        let scope = &scope;
        let all = s.from.len();

        let in_items = |i: &Item| matches!(i, Item::Expr { ast, .. } if ast.has_aggregate);
        let grouped = !s.group.is_empty()
            || s.having.is_some()
            || s.items.iter().any(in_items)
            || s.order.iter().any(|o| o.ast.has_aggregate);
        let mut keys = Vec::new();
        for g in &s.group {
            let k = self.group_key(g, s, scope)?;
            self.spend(g.pos, k.size + keys.len() / 8)?;
            if !keys.iter().any(|x: &Bound| same(&x.expr, &k.expr)) {
                keys.push(k);
            }
        }
        let mut aggs = Vec::new();
        let mut ctx = if grouped {
            Context::Groups { scope, keys: &keys, aggs: &mut aggs }
        } else {
            Context::Rows { scope, tables: all, clause: "SELECT" }
        };
        let mut outputs = self.outputs(s, scope, &mut ctx)?;
        let visible = outputs.len();
        // Bound before the ORDER BY keys only to report errors in reading order.
        let having = s.having.as_ref().map(|h| self.predicates(h, &mut ctx)).transpose()?;
        let mut sort = Vec::new();
        for o in &s.order {
            let column = self.order_key(o, visible, &mut outputs, &mut ctx)?;
            sort.push(SortKey { column, descending: o.descending, nulls_first: o.nulls_first });
        }

        if grouped {
            if keys.is_empty() && aggs.is_empty() {
                aggs.push((Func::Plain(AggFunc::Count), None, Type::Int64));
            }
            node = self.grouping(s, keys, aggs, scope, node)?;
        }
        if let Some(h) = having {
            node = apply_filters(h, node);
        }
        let columns: Vec<_> = distinct_names(outputs.iter().map(|o| o.name.clone()).collect())
            .into_iter()
            .zip(&outputs)
            .map(|(n, o)| (n, o.bound.ty.expect("outputs are typed")))
            .collect();
        let exprs = columns.iter().map(|(n, _)| n.clone()).zip(outputs.into_iter().map(|o| o.bound.expr));
        node = Node::Project { exprs: exprs.collect(), input: node.into() };
        let hidden = columns.len() - visible;
        // With no keys the sort orders by all columns, which makes LIMIT deterministic.
        if !sort.is_empty() || s.limit.is_some() || s.offset > 0 {
            node = Node::Sort { keys: sort, input: node.into() };
        }
        if s.limit.is_some() || s.offset > 0 {
            node = node.slice(s.offset, s.limit.unwrap_or(u64::MAX));
        }
        Ok(Relation { node, columns: columns.into_iter().take(visible).collect(), hidden })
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
        let mut distinct = Vec::new();
        for (i, (func, arg, _)) in aggs.into_iter().enumerate() {
            if let Func::Plain(func) = func {
                plain.push(Aggregate { name: format!("a{i}"), func, arg });
                at.push(i);
            } else {
                distinct.push((i, arg.expect("the parser requires an argument")));
            }
        }
        let copies = distinct.len() + usize::from(!plain.is_empty() || distinct.is_empty());
        if copies > 1 {
            let pos = s.items.iter().map(|i| match i { Item::Star { pos, .. } => *pos, Item::Expr { ast, .. } => ast.pos });
            self.spend(pos.min().unwrap_or(0), node_weight(&input).saturating_mul(copies))?;
        }
        for (i, arg) in distinct {
            let by_value = own_keys.iter().cloned().chain([("value".to_string(), arg)]).collect();
            let count = Aggregate { name: format!("a{i}"), func: AggFunc::Count, arg: Some(build::col(keys.len())) };
            let values = Node::Aggregate { keys: by_value, aggs: vec![], input: input.clone().into() };
            let node = Node::Aggregate { keys: key_columns.clone(), aggs: vec![count], input: values.into() };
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
                Type::Int64 | Type::Date | Type::Timestamp | Type::Decimal(_) => build::int(0),
                Type::Float64 => build::float(0.0),
                Type::Utf8 => build::text(""),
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
            Input::Subquery(s) => self.select(s)?,
            Input::Table(t) => {
                let Some(schema) = self.catalog.table_schema(t) else {
                    return semantic(src.pos, format!("unknown table '{}'", clip(t)));
                };
                let columns = schema.fields.iter().map(|f| (f.name.clone(), Type::of(f.ty, f.meaning))).collect();
                nullable = schema.fields.iter().map(|f| f.nullable).collect();
                // The columns are filled in by `place`.
                Relation { node: build::scan(t, &[]), columns, hidden: 0 }
            }
        };
        self.spend(src.pos, rel.columns.len())?;
        if src.columns.len() > rel.columns.len() {
            return semantic(src.pos, format!("more column names than the {} columns", rel.columns.len()));
        }
        rel.columns.iter_mut().zip(&src.columns).for_each(|((n, _), new)| n.clone_from(new));
        let mut seen = HashSet::new();
        if let Some((n, _)) = rel.columns.iter().find(|(n, _)| !src.columns.is_empty() && !seen.insert(n)) {
            return semantic(src.pos, format!("column name '{}' is used twice", clip(n)));
        }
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
    fn mark_used(&mut self, s: &Select, scope: &mut Scope) -> Res<()> {
        let mut asts: Vec<&Ast> = Vec::new();
        for item in &s.items {
            match item {
                Item::Star { table, pos } => {
                    self.spend(*pos, scope.columns.len())?;
                    let Scope { tables, columns } = &mut *scope;
                    for c in columns {
                        c.used |= table.is_none() || tables[c.source] == *table;
                    }
                }
                Item::Expr { ast, .. } => asts.push(ast),
            }
        }
        asts.extend(s.from.iter().filter_map(|f| f.on.as_ref()));
        asts.extend(s.filter.iter().chain(&s.group).chain(&s.having));
        asts.extend(s.order.iter().map(|o| &o.ast));
        for a in asts {
            let mut names = Vec::new();
            for_each_column(a, &mut |t, n| names.push((t.map(str::to_string), n.to_string())));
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
    /// joins that do not refer to its columns, and all others come later.
    fn join(&mut self, s: &Select, inputs: Vec<Relation>, scope: &mut Scope) -> Res<Node> {
        let mut conditions = self.conditions(s, scope)?;
        let mut waiting: Vec<_> = inputs.into_iter().enumerate().rev().collect();
        let (first, rel) = waiting.pop().expect("the parser requires a source");
        let (mut left, mut left_names) = self.place(first, rel, scope);
        let mut placed = BTreeSet::from([first]);
        while !waiting.is_empty() {
            self.spend(s.from[0].pos, waiting.len() * (1 + conditions.len()) / 8)?;
            let connected = |i: usize| match s.from[i].left {
                false => conditions.iter().any(|c| c.connects(i, false, &placed)),
                true => conditions.iter().filter(|c| c.outer == Some(i)).all(|c| c.sources.iter().all(|x| *x == i || placed.contains(x))),
            };
            let next = waiting.iter().rposition(|(i, _)| connected(*i)).unwrap_or(waiting.len() - 1);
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
            let outer = s.from[source].left;
            for c in conditions.iter_mut().filter(|c| c.connects(source, outer, &placed)) {
                let [a, b] = c.operands();
                let swapped = c.sides.as_ref().is_some_and(|(a, _)| a.contains(&source));
                let (l, r) = if swapped { (b, a) } else { (a, b) };
                let mut ctx = Context::Rows { scope, tables: c.tables, clause: c.clause };
                let (l, r) = (self.bind(l, &mut ctx)?, self.bind(r, &mut ctx)?);
                let (l, r, _) = unify(c.ast.pos, l, r)?;
                on.push((
                    index(l.expr, left_names.len(), &mut left_extra),
                    index(r.expr, right_names.len(), &mut right_extra),
                ));
                c.used = true;
            }
            // The rest of the condition of a LEFT JOIN. What concerns only the joined table and
            // cannot fail may as well remove its rows before.
            let mut rest = Vec::new();
            for c in conditions.iter_mut().filter(|c| c.outer == Some(source) && !c.used && !c.implied) {
                c.used = true;
                if c.sources.iter().all(|x| *x == source) {
                    let p = self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?;
                    if !p.fallible {
                        right = right.filter(p.expr);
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
            for c in scope.columns.iter_mut().filter(|c| c.source == source) {
                c.at += left_names.len();
                c.nullable |= outer;
            }
            left_names.append(&mut right_names);
            left = if outer {
                let bind = |(a, tables): (&Ast, usize)| self.bool(a, &mut Context::Rows { scope, tables, clause: "ON" });
                let rest = rest.into_iter().map(bind).collect::<Res<Vec<_>>>()?;
                let condition = (!rest.is_empty()).then(|| chain(rest, build::and).expr);
                left.join_as(JoinKind::Left, right, &on, condition)
            } else {
                left.join(right, &on)
            };
            placed.insert(source);
        }
        let mut filters = Vec::new();
        for c in conditions.iter().filter(|c| !c.used && !c.implied) {
            filters.push(self.bool(c.ast, &mut Context::Rows { scope, tables: c.tables, clause: c.clause })?);
        }
        Ok(apply_filters(filters, left))
    }

    /// The parts of ON, in the order of the sources, and then those of WHERE.
    fn conditions<'s>(&mut self, s: &'s Select, scope: &Scope) -> Res<Vec<Condition<'s>>> {
        let mut out = Vec::new();
        let ons = s.from.iter().enumerate().filter_map(|(i, f)| Some((f.on.as_ref()?, i + 1, "ON")));
        for (ast, tables, clause) in ons.chain(s.filter.iter().map(|f| (f, s.from.len(), "WHERE"))) {
            let mut parts = Vec::new();
            conjuncts(ast, &mut parts);
            for p in parts {
                let shared = if s.from.len() > 1 { shared_equalities(p) } else { vec![] };
                self.spend(p.pos, 1 + shared.len())?;
                let outer = (clause == "ON" && s.from[tables - 1].left).then_some(tables - 1);
                let new = |ast, implied| {
                    let sources = sources(ast, scope, tables);
                    Condition { ast, tables, clause, outer, sources, sides: None, used: false, implied }
                };
                out.push(new(p, false));
                out.extend(shared.into_iter().map(|p| new(p, true)));
            }
        }
        if s.from.len() == 1 {
            return Ok(out);
        }
        for c in &mut out {
            let Kind::Compare(CmpOp::Eq, a, b) = &c.ast.kind else { continue };
            let mut ctx = Context::Rows { scope, tables: c.tables, clause: c.clause };
            // Errors are reported when the condition is used.
            let Ok(bound) = self.bind(c.ast, &mut ctx) else { continue };
            // A key is computed for all rows of its side, but WHERE promises that a part
            // sees only rows that passed those before it.
            if bound.fallible && c.clause == "WHERE" {
                continue;
            }
            c.sides = Some((sources(a, scope, c.tables), sources(b, scope, c.tables)));
        }
        Ok(out)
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
            if ast.has_aggregate && scope.matches(None, name, s.from.len()).next().is_some() {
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
            Some(f) if scope.matches(None, name, s.from.len()).next().is_none() => Ok(f),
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

    fn outputs(&mut self, s: &Select, scope: &Scope, ctx: &mut Context) -> Res<Vec<Output>> {
        let mut out = Vec::new();
        for item in &s.items {
            match item {
                Item::Expr { ast, name, .. } => {
                    let b = self.bind(ast, ctx)?;
                    out.push(Output { name: name.clone(), bound: typed(ast.pos, b)? });
                }
                Item::Star { table, pos } => {
                    if table.is_some() && !scope.tables.contains(table) {
                        let t = clip(table.as_deref().unwrap_or_default());
                        return semantic(*pos, format!("unknown table '{t}'"));
                    }
                    for c in &scope.columns {
                        if table.is_none() || scope.tables[c.source] == *table {
                            let bound = self.column(*pos, c, ctx)?;
                            out.push(Output { name: c.name.clone(), bound });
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
    fn order_key(&mut self, o: &Order, visible: usize, outputs: &mut Vec<Output>, ctx: &mut Context) -> Res<usize> {
        let pos = o.ast.pos;
        self.spend(pos, 1 + outputs.len() / 8)?;
        if let Kind::Literal(Value::Int64(n)) = &o.ast.kind {
            return match usize::try_from(*n) {
                Ok(n) if (1..=visible).contains(&n) => Ok(n - 1),
                _ => semantic(pos, format!("ORDER BY position {n} is out of range")),
            };
        }
        if let Kind::Column { table: None, name } = &o.ast.kind {
            let mut hits = (0..visible).filter(|i| outputs[*i].name == *name);
            if let Some(first) = hits.next() {
                if hits.all(|i| same(&outputs[i].bound.expr, &outputs[first].bound.expr)) {
                    return Ok(first);
                }
                return semantic(pos, format!("ORDER BY '{}' matches several outputs", clip(name)));
            }
        }
        let b = self.bind(&o.ast, ctx)?;
        let bound = typed(pos, b)?;
        if let Some(i) = outputs.iter().position(|x| same(&x.bound.expr, &bound.expr)) {
            return Ok(i);
        }
        outputs.push(Output { name: "order".into(), bound });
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
            None => Ok(Bound { expr: null(Type::Bool), ty: Some(Type::Bool), ..b }),
            Some(Type::Bool) => Ok(b),
            Some(t) => semantic(a.pos, format!("expected a condition, found {t}")),
        }
    }

    /// A column of the rows below, seen from the current context.
    fn column(&mut self, pos: usize, c: &Column, ctx: &mut Context) -> Res<Bound> {
        self.spend(pos, 1)?;
        let b = Bound { expr: build::col(c.at), ty: Some(c.ty), fallible: false, size: 1 };
        match ctx {
            Context::Rows { .. } => Ok(b),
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
            && !keys.is_empty()
            && !matches!(a.kind, Kind::Column { .. })
        {
            let mut rows = Context::Rows { scope, tables: scope.tables.len(), clause: "SELECT" };
            let b = self.bind(a, &mut rows)?;
            self.spend(pos, keys.len() / 8)?;
            if let Some(i) = keys.iter().position(|k| same(&k.expr, &b.expr)) {
                return Ok(Bound { expr: build::col(i), ty: b.ty, fallible: false, size: 1 });
            }
        }
        let new = |ty, expr, parts: &[&Bound]| Bound {
            expr,
            ty: Some(ty),
            fallible: parts.iter().any(|b| b.fallible),
            size: 1 + parts.iter().map(|b| b.size).sum::<usize>(),
        };
        Ok(match &a.kind {
            Kind::Column { table, name } => {
                let (scope, tables) = match ctx {
                    Context::Rows { scope, tables, .. } => (*scope, *tables),
                    Context::Groups { scope, .. } => (*scope, scope.tables.len()),
                };
                self.spend(pos, scope.columns.len() / 16)?;
                let c = scope.resolve(pos, table.as_deref(), name, tables)?;
                self.column(pos, c, ctx)?
            }
            Kind::Literal(v) => {
                let size = weight(v);
                self.spend(pos, size)?;
                let ty = v.data_type().map(Type::from);
                let expr = Expr::Literal(ty.unwrap_or(Type::Int64).data(), v.clone());
                Bound { expr, ty, fallible: false, size }
            }
            Kind::Neg(x) => {
                let x = self.bind(x, ctx)?;
                match x.ty {
                    // 0 - x would turn 0.0 into +0.0 instead of -0.0.
                    Some(Type::Float64) => {
                        arith(pos, ArithOp::Mul, literal(Value::Float64(-1.0)), x)?
                    }
                    Some(t @ (Type::Date | Type::Timestamp)) => return semantic(pos, format!("arithmetic on {t}")),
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
            Kind::Cast(x, to) => {
                let x = self.bind(x, ctx)?;
                match (x.ty, *to) {
                    (None, to) => new(to, null(to), &[]),
                    (Some(from), to) if from == to => x,
                    (Some(Type::Int64 | Type::Decimal(_)), Type::Float64) => to_f64(x),
                    (Some(from), Type::Decimal(to)) => match (rescaled(&x, to), from) {
                        (Some(x), _) => x,
                        (None, Type::Int64) => rescale(pos, x, 0, to)?,
                        (None, Type::Decimal(from)) if from < to => rescale(pos, x, from, to)?,
                        _ => return unsupported(pos, format!("this CAST from {from} to {}", Type::Decimal(to))),
                    },
                    (Some(Type::Utf8), Type::Date | Type::Timestamp) if matches!(x.expr, Expr::Literal(..)) => {
                        parse_time(pos, x, *to)?
                    }
                    (Some(Type::Date), Type::Timestamp) => to_timestamp(pos, x)?,
                    (Some(Type::Timestamp), Type::Date) => {
                        self.copies(pos, &x, 3)?;
                        Bound { ty: Some(Type::Date), ..whole_units(pos, x, Unit::Day)? }
                    }
                    (Some(from), to) => return unsupported(pos, format!("CAST from {from} to {to}")),
                }
            }
            Kind::Case(operand, whens, other) => self.case(pos, operand.as_deref(), whens, other.as_deref(), ctx)?,
            Kind::Text(f, x) => {
                let x = self.bind(x, ctx)?;
                let e = match x.ty {
                    None => null(Type::Utf8),
                    Some(Type::Utf8) => x.expr.clone(),
                    Some(t) => return semantic(pos, format!("a text function or LIKE needs utf8, found {t}")),
                };
                new(f.output().into(), build::text_fn(f.clone(), e), &[&x])
            }
            Kind::Shift { from, months, days } => {
                let x = self.bind(from, ctx)?;
                shift(pos, x, *months, *days)?
            }
            Kind::DatePart(part, x) => {
                let x = self.bind(x, ctx)?;
                let days = match x.ty {
                    Some(Type::Date) | None => x,
                    Some(Type::Timestamp) => {
                        self.copies(pos, &x, 3)?;
                        whole_units(pos, x, Unit::Day)?
                    }
                    Some(t) => return semantic(pos, format!("expected a date or timestamp, found {t}")),
                };
                new(Type::Int64, build::date_part(*part, days.expr.clone()), &[&days])
            }
            Kind::Extract(unit, x) | Kind::Trunc(unit, x) => {
                let x = self.bind(x, ctx)?;
                let x = match x.ty {
                    Some(Type::Date) => to_timestamp(pos, x)?,
                    Some(Type::Timestamp) => x,
                    None => Bound { ty: Some(Type::Timestamp), ..x },
                    Some(t) => return semantic(pos, format!("expected a date or timestamp, found {t}")),
                };
                self.copies(pos, &x, 6)?;
                let whole = whole_units(pos, x.clone(), *unit)?;
                let int = |v| literal(Value::Int64(v));
                if matches!(a.kind, Kind::Trunc(..)) {
                    Bound { ty: Some(Type::Timestamp), ..arith(pos, ArithOp::Mul, whole, int(unit.micros()))? }
                } else {
                    let larger = if *unit == Unit::Hour { Unit::Day } else if *unit == Unit::Minute { Unit::Hour } else { Unit::Minute };
                    let before = arith(pos, ArithOp::Mul, whole_units(pos, x, larger)?, int(larger.micros() / unit.micros()))?;
                    arith(pos, ArithOp::Sub, whole, before)?
                }
            }
            Kind::Aggregate(func, arg) => self.aggregate(pos, *func, arg.as_deref(), ctx)?,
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
        // One operand of the common type decides the type of every result.
        let mut common = literal(Value::Null);
        for r in &results {
            // Literals stay, because a text may turn out to be a date.
            let sample = match r.expr {
                Expr::Literal(..) => r.clone(),
                _ => Bound { expr: build::col(0), ty: r.ty, fallible: false, size: 1 },
            };
            if common.ty.is_some() || r.ty.is_some() {
                let (a, b, ty) = unify(pos, common, sample)?;
                // A literal must not hide that something else decided on f64.
                let kept = if matches!(a.expr, Expr::Literal(..)) { b } else { a };
                common = Bound { ty: Some(ty), ..kept };
            }
        }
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
                expr: build::if_else(c.expr, r.expr, out.expr),
                ty: common.ty,
            };
        }
        Ok(out)
    }

    fn aggregate(&mut self, pos: usize, func: Func, arg: Option<&Ast>, ctx: &mut Context) -> Res<Bound> {
        let (scope, keys, aggs) = match ctx {
            Context::Groups { scope, keys, aggs } => (*scope, keys.len(), aggs),
            Context::Rows { clause, .. } => {
                return semantic(pos, format!("aggregates are not allowed in {clause}"));
            }
        };
        let arg = match arg {
            None => None,
            Some(a) => {
                let mut rows = Context::Rows { scope, tables: scope.tables.len(), clause: "an aggregate" };
                let b = self.bind(a, &mut rows)?;
                Some(typed(a.pos, b)?)
            }
        };
        self.spend(pos, 1 + aggs.len() / 4)?;
        let mut add = |func: Func, arg: Option<Expr>, ty: Type| {
            let i = aggs.iter().position(|(f, a, _)| *f == func && same(a, &arg)).unwrap_or_else(|| {
                aggs.push((func, arg, ty));
                aggs.len() - 1
            });
            Bound { expr: build::col(keys + i), ty: Some(ty), fallible: false, size: 1 }
        };
        let numeric = |b: &Bound| match b.ty {
            Some(t) if !matches!(t, Type::Int64 | Type::Float64 | Type::Decimal(_)) => {
                semantic(pos, format!("cannot sum or average {t}"))
            }
            _ => Ok(()),
        };
        Ok(match (func, arg) {
            (Func::Avg, Some(x)) => {
                numeric(&x)?;
                self.copies(pos, &x, 2)?;
                let count = add(Func::Plain(AggFunc::Count), Some(x.expr.clone()), Type::Int64);
                let (x, scale) = match x.ty {
                    Some(Type::Float64) => (x, 0),
                    Some(Type::Decimal(scale)) => (to_f64(Bound { ty: Some(Type::Int64), ..x }), scale),
                    _ => (to_f64(x), 0),
                };
                let sum = add(Func::Plain(AggFunc::Sum), Some(x.expr), Type::Float64);
                let mut count = to_f64(count);
                if scale > 0 {
                    count = arith(pos, ArithOp::Mul, count, literal(Value::Float64(decimal::power(scale) as f64)))?;
                }
                // For no input the sum is NULL, and so is the quotient.
                arith(pos, ArithOp::Div, sum, count)?
            }
            (Func::Plain(f), Some(x)) => {
                if f == AggFunc::Sum {
                    numeric(&x)?;
                }
                let ty = if f == AggFunc::Count { Type::Int64 } else { x.ty.expect("typed") };
                add(func, Some(x.expr), ty)
            }
            (Func::CountDistinct, Some(x)) => add(func, Some(x.expr), Type::Int64),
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
    Bound { expr: Expr::Literal(ty.unwrap_or(Type::Int64).data(), v), ty, fallible: false, size: 1 }
}

fn null(ty: Type) -> Expr {
    build::null(ty.data())
}

/// Turn a text literal into a date or timestamp.
fn parse_time(at: usize, b: Bound, ty: Type) -> Res<Bound> {
    let Expr::Literal(_, Value::Utf8(s)) = &b.expr else {
        return Ok(Bound { expr: null(ty), ty: Some(ty), ..b });
    };
    let (v, form) = match ty {
        Type::Date => (time::parse_date(s), "YYYY-MM-DD"),
        _ => (time::parse_timestamp(s), "YYYY-MM-DD HH:MM:SS"),
    };
    match v {
        Some(v) => Ok(Bound { ty: Some(ty), ..literal(Value::Int64(v)) }),
        None => semantic(at, format!("'{}' is not a {ty} of the form {form}", clip(s))),
    }
}

/// Months can only be added to constants: their length depends on the date.
fn shift(at: usize, b: Bound, months: i64, days: i64) -> Res<Bound> {
    let (ty, day) = match b.ty {
        Some(t @ Type::Date) => (t, 1),
        Some(t @ Type::Timestamp) => (t, time::MICROS_PER_DAY),
        None => (Type::Date, 1),
        Some(t) => return semantic(at, format!("expected a date or timestamp before INTERVAL, found {t}")),
    };
    let x = match b.expr {
        Expr::Literal(_, Value::Int64(v)) if months != 0 => {
            let (date, rest) = (v.div_euclid(day), v.rem_euclid(day));
            match time::add_months(date, months) {
                Some(d) => literal(Value::Int64(d * day + rest)),
                None => return semantic(at, "the date leaves the years 0001 to 9999"),
            }
        }
        Expr::Literal(_, Value::Null) => return Ok(Bound { expr: null(ty), ty: Some(ty), ..b }),
        _ if months != 0 => return unsupported(at, "adding months or years to anything but a constant date"),
        expr => Bound { expr, ty: Some(Type::Int64), ..b },
    };
    if days == 0 {
        return Ok(Bound { ty: Some(ty), ..x });
    }
    // At most 2^31 days, which are fewer than 2^63 microseconds.
    let by = days * day;
    let moved = match x.expr {
        Expr::Literal(_, Value::Int64(v)) if v.checked_add(by).is_some() => literal(Value::Int64(v + by)),
        _ => arith(at, ArithOp::Add, x, literal(Value::Int64(by)))?,
    };
    Ok(Bound { ty: Some(ty), ..moved })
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
    Ok(Bound { expr: build::if_else(before.expr, below.expr, above.expr), ty: Some(Type::Int64), fallible: true, size })
}

fn typed(at: usize, b: Bound) -> Res<Bound> {
    match b.ty {
        Some(_) => Ok(b),
        None => semantic(at, "NULL needs a type here; write CAST(NULL AS BIGINT) or similar"),
    }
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
        (Expr::Literal(_, Value::Utf8(s)), _) => decimal::parse(s, to)?,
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
    matches!(b.ty, Some(Type::Int64 | Type::Float64 | Type::Decimal(_)))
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
            return unsupported(at, format!("a product with {scale} decimal places; CAST an operand to DOUBLE"));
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
    Bound { expr, ty: Some(Type::Float64), fallible: b.fallible, size: b.size + 1 }
}

/// Give both operands one type: NULL adopts the other side's, i64 meeting f64 and dates
/// meeting timestamps are converted, and a text literal meeting either of those is parsed.
fn unify(at: usize, a: Bound, b: Bound) -> Res<(Bound, Bound, Type)> {
    use Type::{Date, Float64, Int64, Timestamp, Utf8};
    let null = |b: Bound, t| Bound { expr: null(t), ty: Some(t), ..b };
    Ok(match (a.ty, b.ty) {
        (None, None) => (null(a, Int64), null(b, Int64), Int64),
        (None, Some(t)) => (null(a, t), b, t),
        (Some(t), None) => (a, null(b, t), t),
        (Some(Int64), Some(Float64)) => (to_f64(a), b, Float64),
        (Some(Float64), Some(Int64)) => (a, to_f64(b), Float64),
        (Some(x), Some(y)) if x == y => (a, b, x),
        _ if (is_decimal(&a) || is_decimal(&b)) && is_number(&a) && is_number(&b) => unify_decimals(at, a, b)?,
        (Some(Date), Some(Timestamp)) => (to_timestamp(at, a)?, b, Timestamp),
        (Some(Timestamp), Some(Date)) => (a, to_timestamp(at, b)?, Timestamp),
        (Some(Utf8), Some(t @ (Date | Timestamp))) if matches!(a.expr, Expr::Literal(..)) => (parse_time(at, a, t)?, b, t),
        (Some(t @ (Date | Timestamp)), Some(Utf8)) if matches!(b.expr, Expr::Literal(..)) => (a, parse_time(at, b, t)?, t),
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
        (_, ArithOp::Mul | ArithOp::Div, _) if (is_decimal(&a) || is_decimal(&b)) && is_number(&a) && is_number(&b) => {
            return scale_decimals(at, op, a, b);
        }
        _ => {}
    }
    let (a, b, ty) = unify(at, a, b)?;
    if op == ArithOp::Div && matches!(ty, Type::Decimal(_)) {
        return arith(at, op, to_f64(a), to_f64(b));
    }
    if !matches!(ty, Type::Int64 | Type::Float64 | Type::Decimal(_)) {
        return semantic(at, format!("arithmetic on {ty}"));
    }
    let fallible = ty != Type::Float64 || a.fallible || b.fallible;
    let size = a.size + b.size + 1;
    Ok(Bound { expr: build::arith(op, a.expr, b.expr), ty: Some(ty), fallible, size })
}

fn compare(at: usize, op: CmpOp, a: Bound, b: Bound) -> Res<Bound> {
    let (a, b, _) = unify(at, a, b)?;
    let (fallible, size) = (a.fallible || b.fallible, a.size + b.size + 1);
    Ok(Bound { expr: build::cmp(op, a.expr, b.expr), ty: Some(Type::Bool), fallible, size })
}

fn chain(parts: Vec<Bound>, join: fn(Expr, Expr) -> Expr) -> Bound {
    let fallible = parts.iter().any(|p| p.fallible);
    let size = parts.iter().map(|p| p.size + 1).sum();
    let expr = balanced(parts.into_iter().map(|p| p.expr).collect(), join);
    Bound { expr, ty: Some(Type::Bool), fallible, size }
}
