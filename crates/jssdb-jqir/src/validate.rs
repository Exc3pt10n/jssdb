use crate::*;
use jssdb_types::{Error, Field, Meaning, decimal::MAX_SCALE, Result, Rounding};

/// A plan that passed validation. The only way to build one is `validate`, and
/// executors accept nothing else, so no component can bypass the checks.
#[derive(Clone, Debug)]
pub struct ValidatedPlan {
    plan: Plan,
    schema: Schema,
}

impl ValidatedPlan {
    pub fn root(&self) -> &Node {
        &self.plan.root
    }
    pub fn plan(&self) -> &Plan {
        &self.plan
    }
    pub fn output_schema(&self) -> &Schema {
        &self.schema
    }
    /// Re-check schema dependencies: the catalog may have changed since.
    pub fn check_dependencies(&self, catalog: &dyn Catalog) -> Result<()> {
        check_tables(&self.plan, catalog)
    }
}

fn bad<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Validation(m.into()))
}

fn check_tables(plan: &Plan, catalog: &dyn Catalog) -> Result<()> {
    for (name, fp) in &plan.tables {
        let Some(s) = catalog.table_schema(name) else {
            return bad(format!("unknown table '{name}'"));
        };
        if s.fingerprint() != *fp {
            return bad(format!(
                "schema of '{name}' changed: plan expects {fp:016x}, table has {:016x}",
                s.fingerprint()
            ));
        }
    }
    Ok(())
}

pub fn validate(plan: Plan, catalog: &dyn Catalog) -> Result<ValidatedPlan> {
    check_tables(&plan, catalog)?;
    let mut v = Checker { catalog, tables: &plan.tables, recursions: vec![], count: 0 };
    for r in &plan.recursions {
        let known = plan.tables.iter().map(|t| &t.0).chain(v.recursions.iter().map(|r| &r.0)).any(|n| *n == r.name);
        if known || catalog.table_schema(&r.name).is_some() {
            return bad(format!("'{}' already is a table", r.name));
        }
        let mut schema = v.node(&r.first, 0)?;
        schema.fields.iter_mut().for_each(|f| f.nullable = true);
        let types = |s: &Schema| s.fields.iter().map(|f| f.ty).collect::<Vec<_>>();
        let first = types(&schema);
        v.recursions.push((r.name.clone(), schema));
        if types(&v.node(&r.step, 0)?) != first {
            return bad(format!("the two parts of '{}' have different columns", r.name));
        }
    }
    let schema = v.node(&plan.root, 0)?;
    Ok(ValidatedPlan { schema, plan })
}

struct Checker<'a> {
    catalog: &'a dyn Catalog,
    tables: &'a [(String, u64)],
    recursions: Vec<(String, Schema)>,
    count: usize,
}

impl Checker<'_> {
    fn enter(&mut self, depth: usize) -> Result<()> {
        self.count += 1;
        if depth > MAX_DEPTH {
            return bad(format!("plan deeper than {MAX_DEPTH}"));
        }
        if self.count > MAX_NODES {
            return bad(format!("plan has more than {MAX_NODES} nodes"));
        }
        Ok(())
    }

    fn named(&mut self, es: &[(String, Expr)], input: &Schema) -> Result<Vec<Field>> {
        es.iter()
            .map(|(n, e)| {
                let (ty, nullable) = self.expr(e, input, 0)?;
                Ok(Field::new(n.clone(), ty, nullable))
            })
            .collect()
    }

    fn node(&mut self, n: &Node, depth: usize) -> Result<Schema> {
        self.enter(depth)?;
        let schema = match n {
            Node::Scan { table, columns } => {
                let own = self.recursions.iter().find(|(n, _)| n == table).map(|r| &r.1);
                if own.is_none() && !self.tables.iter().any(|(t, _)| t == table) {
                    return bad(format!("table '{table}' is not a declared dependency"));
                }
                let Some(s) = own.or_else(|| self.catalog.table_schema(table)) else {
                    return bad(format!("unknown table '{table}'"));
                };
                let mut fields = Vec::with_capacity(columns.len());
                for c in columns {
                    match s.fields.get(*c) {
                        Some(f) => fields.push(Field::new(f.name.clone(), f.ty, f.nullable)),
                        None => return bad(format!("table '{table}' has no column {c}")),
                    }
                }
                Schema::new(fields)
            }
            Node::Filter { predicate, input } => {
                let s = self.node(input, depth + 1)?;
                let (ty, _) = self.expr(predicate, &s, 0)?;
                if ty != DataType::Bool {
                    return bad(format!("filter predicate has type {ty}, expected bool"));
                }
                s
            }
            Node::Project { exprs, input } => {
                let s = self.node(input, depth + 1)?;
                Schema::new(self.named(exprs, &s)?)
            }
            Node::Aggregate { keys, aggs, input } => {
                let s = self.node(input, depth + 1)?;
                if aggs.is_empty() && keys.is_empty() {
                    return bad("aggregate needs at least one key or aggregate");
                }
                let mut fields = self.named(keys, &s)?;
                for a in aggs {
                    if a.by.is_some() && !matches!(a.func, AggFunc::ArgMin | AggFunc::ArgMax) {
                        return bad(format!("{} has one argument", a.func.name()));
                    }
                    let (ty, nullable) = match (&a.arg, a.func) {
                        (None, AggFunc::Count) => (DataType::Int64, false),
                        (None, f) => return bad(format!("{} needs an argument", f.name())),
                        (Some(e), f) => {
                            let (ty, nullable) = self.expr(e, &s, 0)?;
                            // A global aggregate over no rows yields NULL.
                            let nullable = nullable || keys.is_empty();
                            match (f, ty) {
                                (AggFunc::Count, _) => (DataType::Int64, false),
                                (AggFunc::ArgMin | AggFunc::ArgMax, _) => {
                                    let Some(by) = &a.by else { return bad(format!("{} needs two arguments", f.name())) };
                                    (ty, self.expr(by, &s, 0)?.1 || nullable)
                                }
                                (AggFunc::Sum, DataType::Bool | DataType::Utf8) => {
                                    return bad(format!("cannot sum {ty}"));
                                }
                                (AggFunc::LongSum, ty) if ty != DataType::Utf8 => return bad(format!("{} needs decimals as texts, found {ty}", f.name())),
                                (AggFunc::Squares | AggFunc::Quantile(_), DataType::Bool | DataType::Utf8) => {
                                    return bad(format!("{} needs numbers, found {ty}", f.name()));
                                }
                                (AggFunc::Quantile(s), _) if !s.is_valid() => return bad("a share is not from 0 to 1"),
                                (AggFunc::Quantile(s), DataType::Int64) if s.between => return bad("only f64 have values between them"),
                                (AggFunc::Squares, _) => (DataType::Float64, nullable),
                                _ => (ty, nullable),
                            }
                        }
                    };
                    fields.push(Field::new(a.name.clone(), ty, nullable));
                }
                Schema::new(fields)
            }
            Node::Join { kind, on, condition, left, right } => {
                let (l, r) = (self.node(left, depth + 1)?, self.node(right, depth + 1)?);
                if on.is_empty() {
                    return bad("join needs at least one key pair");
                }
                for (a, b) in on {
                    match (l.fields.get(*a), r.fields.get(*b)) {
                        (Some(x), Some(y)) if x.ty == y.ty => {}
                        (Some(x), Some(y)) => {
                            return bad(format!("cannot join {} with {}", x.ty, y.ty));
                        }
                        _ => return bad(format!("join key ({a} {b}) out of range")),
                    }
                }
                let width = l.fields.len();
                let mut both = Schema::new(l.fields.into_iter().chain(r.fields).collect());
                if let Some(c) = condition {
                    if *kind == JoinKind::Inner {
                        return bad("the condition of an inner join belongs in a filter above it");
                    }
                    let (ty, _) = self.expr(c, &both, 0)?;
                    if ty != DataType::Bool {
                        return bad(format!("join condition has type {ty}, expected bool"));
                    }
                }
                match kind {
                    JoinKind::Inner => {}
                    JoinKind::Left => both.fields[width..].iter_mut().for_each(|f| f.nullable = true),
                    JoinKind::Semi | JoinKind::Anti => both.fields.truncate(width),
                }
                both
            }
            Node::Union { inputs } => {
                if inputs.len() < 2 {
                    return bad("union needs at least two inputs");
                }
                let mut all = self.node(&inputs[0], depth + 1)?;
                for n in &inputs[1..] {
                    let s = self.node(n, depth + 1)?;
                    if s.fields.len() != all.fields.len() {
                        return bad(format!("cannot unite {} columns with {}", all.fields.len(), s.fields.len()));
                    }
                    for (a, b) in all.fields.iter_mut().zip(s.fields) {
                        if a.ty != b.ty {
                            return bad(format!("cannot unite {} with {}", a.ty, b.ty));
                        }
                        a.nullable |= b.nullable;
                    }
                }
                all
            }
            Node::Window { partition, order, funcs, input } => {
                let mut s = self.node(input, depth + 1)?;
                let width = s.fields.len();
                if let Some(c) = partition.iter().chain(order.iter().map(|k| &k.column)).find(|c| **c >= width) {
                    return bad(format!("window column {c} out of range"));
                }
                if funcs.is_empty() {
                    return bad("window needs at least one function");
                }
                for w in funcs {
                    self.enter(depth)?;
                    let arg = match w.arg.map(|c| s.fields[..width].get(c)) {
                        Some(None) => return bad("window argument out of range"),
                        Some(Some(f)) => Some((f.ty, f.nullable)),
                        None => None,
                    };
                    use WindowFunc::*;
                    if let Framed(func, Frame { unit, from, to }) = w.func {
                        if from == Edge::Last || to == Edge::First {
                            return bad("a frame cannot begin at the last row or end at the first");
                        }
                        if func == FrameFunc::Nth(0) {
                            return bad("the rows of a frame are counted from 1");
                        }
                        let far = [from, to].iter().any(|e| matches!(e, Edge::Near(n) if *n != 0));
                        let by = || order.iter().map(|k| s.fields[k.column].ty).eq([DataType::Int64]);
                        if unit == FrameUnit::Range && far && !by() {
                            return bad("a distance in a range needs an order by one i64");
                        }
                    }
                    if let Aggregate(f) | Running(f) | Framed(FrameFunc::Aggregate(f), _) = w.func
                        && !AggFunc::ALL.contains(&f)
                    {
                        return bad(format!("{} is no window function", f.name()));
                    }
                    let (ty, nullable) = match (w.func, arg) {
                        (Framed(FrameFunc::Aggregate(AggFunc::Count), _), _) => (DataType::Int64, false),
                        (RowNumber | Rank | DenseRank, None) => (DataType::Int64, false),
                        (RowNumber | Rank | DenseRank, Some(_)) => return bad("a ranking function has no argument"),
                        (Aggregate(AggFunc::Count) | Running(AggFunc::Count), _) => (DataType::Int64, false),
                        (_, None) => return bad("window function needs an argument"),
                        (Collect, Some((ty, _))) if ty != DataType::Utf8 => return bad(format!("cannot collect {ty}, only utf8")),
                        (Lag(_) | Lead(_) | Collect, Some((ty, _))) => (ty, true),
                        (Aggregate(AggFunc::Sum) | Running(AggFunc::Sum) | Framed(FrameFunc::Aggregate(AggFunc::Sum), _), Some((ty @ (DataType::Bool | DataType::Utf8), _))) => {
                            return bad(format!("cannot sum {ty}"));
                        }
                        (Aggregate(_) | Running(_), Some(a)) => a,
                        // The frame can be empty.
                        (Framed(..), Some((ty, _))) => (ty, true),
                    };
                    s.fields.push(Field::new(w.name.clone(), ty, nullable));
                }
                Schema::new(s.fields)
            }
            Node::Sort { keys, input } => {
                let s = self.node(input, depth + 1)?;
                if let Some(k) = keys.iter().find(|k| k.column >= s.fields.len()) {
                    return bad(format!("sort key {} out of range", k.column));
                }
                s
            }
            Node::Limit { input, .. } => {
                if !matches!(**input, Node::Sort { .. }) {
                    return bad("limit must sit directly above sort: rows are otherwise unordered");
                }
                self.node(input, depth + 1)?
            }
        };
        if schema.fields.is_empty() {
            return bad("a relation needs at least one column");
        }
        for (i, f) in schema.fields.iter().enumerate() {
            let repeated = schema.fields[..i].iter().any(|g| g.name == f.name);
            if repeated {
                return bad(format!("duplicate column name '{}'", f.name));
            }
        }
        Ok(schema)
    }

    fn expr(&mut self, e: &Expr, input: &Schema, depth: usize) -> Result<(DataType, bool)> {
        self.enter(depth)?;
        let mut sub = |e: &Expr| self.expr(e, input, depth + 1);
        Ok(match e {
            Expr::Column(i) => match input.fields.get(*i) {
                Some(f) => (f.ty, f.nullable),
                None => return bad(format!("column ${i} out of range")),
            },
            Expr::Literal(ty, v) => match v.data_type() {
                None => (*ty, true),
                Some(t) if t == *ty => (*ty, false),
                Some(t) => return bad(format!("literal of type {t} declared as {ty}")),
            },
            Expr::Arith(op, a, b) => {
                let ((ta, na), (tb, nb)) = (sub(a)?, sub(b)?);
                if ta != tb || !matches!(ta, DataType::Int64 | DataType::Float64) {
                    return bad(format!("cannot {} {ta} and {tb}", op.name()));
                }
                (ta, na || nb)
            }
            Expr::Compare(op, a, b) => {
                let ((ta, na), (tb, nb)) = (sub(a)?, sub(b)?);
                if ta != tb {
                    return bad(format!("cannot compare ({}) {ta} with {tb}", op.name()));
                }
                (DataType::Bool, na || nb)
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                let ((ta, na), (tb, nb)) = (sub(a)?, sub(b)?);
                if ta != DataType::Bool || tb != DataType::Bool {
                    return bad(format!("and/or need bool operands, found {ta} and {tb}"));
                }
                (DataType::Bool, na || nb)
            }
            Expr::Not(a) => match sub(a)? {
                (DataType::Bool, n) => (DataType::Bool, n),
                (t, _) => return bad(format!("not needs bool, found {t}")),
            },
            Expr::IsNull(a) => {
                sub(a)?;
                (DataType::Bool, false)
            }
            Expr::ToF64(a) => match sub(a)? {
                (DataType::Int64, n) => (DataType::Float64, n),
                (t, _) => return bad(format!("to-f64 needs i64, found {t}")),
            },
            Expr::If(c, a, b) => {
                let (tc, _) = sub(c)?;
                let ((ta, na), (tb, nb)) = (sub(a)?, sub(b)?);
                if tc != DataType::Bool || ta != tb {
                    return bad(format!("if needs a bool and two equal types, found {tc}, {ta} and {tb}"));
                }
                (ta, na || nb)
            }
            Expr::DatePart(p, a) => match sub(a)? {
                (DataType::Int64, n) => (DataType::Int64, n),
                (t, _) => return bad(format!("{} needs i64, found {t}", p.name())),
            },
            Expr::Long(f, args) => {
                let found = args.iter().map(&mut sub).collect::<Result<Vec<_>>>()?;
                if !found.iter().map(|(t, _)| t).eq(f.inputs()) {
                    return bad(format!("{} needs other operands", f.name()));
                }
                (f.output(), found.iter().any(|(_, n)| *n))
            }
            Expr::Call(f, args) => {
                let found = args.iter().map(&mut sub).collect::<Result<Vec<_>>>()?;
                if !found.iter().map(|(t, _)| t).eq(f.inputs()) {
                    return bad(format!("{} needs other operands", f.name()));
                }
                (f.output(), found.iter().any(|(_, n)| *n))
            }
            Expr::Zone(_, a) => match sub(a)? {
                (DataType::Int64, n) => (DataType::Int64, n),
                (t, _) => return bad(format!("a time zone needs i64, found {t}")),
            },
            Expr::Concat(a, b) => match (sub(a)?, sub(b)?) {
                ((DataType::Utf8, na), (DataType::Utf8, nb)) => (DataType::Utf8, na || nb),
                ((ta, _), (tb, _)) => return bad(format!("concat needs utf8 operands, found {ta} and {tb}")),
            },
            Expr::ToText(m, a) => match sub(a)? {
                (DataType::Utf8, n) if matches!(m, Meaning::Long(s) if *s <= jssdb_types::long::MAX_DIGITS) => (DataType::Utf8, n),
                _ if matches!(m, Meaning::Long(_)) => return bad("long-to-text needs utf8 and at most 38 places"),
                (DataType::Utf8, _) => return bad("to-text of a text"),
                (t, _) if t != DataType::Int64 && *m != Meaning::Plain => {
                    return bad(format!("{} needs i64, found {t}", m.type_name(DataType::Int64)));
                }
                _ if matches!(m, Meaning::Decimal(s) if *s > MAX_SCALE) => return bad("too many decimal places"),
                (_, n) => (DataType::Utf8, n),
            },
            Expr::FromText(r, a) => match sub(a)? {
                (DataType::Utf8, n) if r.ty == DataType::Utf8 && matches!(r.meaning, Meaning::Long(s) if s <= jssdb_types::long::MAX_DIGITS) => (r.ty, n || !r.strict),
                _ if matches!(r.meaning, Meaning::Long(_)) => return bad("text-to-long needs utf8 and at most 38 places"),
                _ if r.ty == DataType::Utf8 || (r.ty != DataType::Int64 && r.meaning != Meaning::Plain) => {
                    return bad("a text is read as a bool, i64 or f64");
                }
                _ if matches!(r.meaning, Meaning::Decimal(s) if s > MAX_SCALE) => return bad("too many decimal places"),
                (DataType::Utf8, n) => (r.ty, n || !r.strict),
                (t, _) => return bad(format!("reading a text needs utf8, found {t}")),
            },
            Expr::Round(Rounding::Places(p) | Rounding::Decimal(p), _) if *p > MAX_SCALE => return bad("too many decimal places"),
            Expr::Round(r, a) => match sub(a)? {
                (DataType::Float64, n) => (r.output(), n),
                (t, _) => return bad(format!("rounding and square roots need f64, found {t}")),
            },
            Expr::Text(f, a) => match sub(a)? {
                (DataType::Utf8, n) => (f.output(), n),
                (t, _) => return bad(format!("a text function needs utf8, found {t}")),
            },
        })
    }
}

/// Type and nullability of an expression over `input`.
pub fn expr_field(e: &Expr, input: &Schema) -> Result<(DataType, bool)> {
    struct Empty;
    impl Catalog for Empty {
        fn table_schema(&self, _: &str) -> Option<&Schema> { None }
    }
    Checker { catalog: &Empty, tables: &[], recursions: vec![], count: 0 }.expr(e, input, 0)
}

/// Number of output columns.
pub fn node_width(n: &Node) -> usize {
    match n {
        Node::Scan { columns, .. } => columns.len(),
        Node::Project { exprs, .. } => exprs.len(),
        Node::Aggregate { keys, aggs, .. } => keys.len() + aggs.len(),
        Node::Join { kind: JoinKind::Semi | JoinKind::Anti, left, .. } => node_width(left),
        Node::Join { left, right, .. } => node_width(left) + node_width(right),
        Node::Union { inputs } => inputs.first().map_or(0, node_width),
        Node::Window { funcs, input, .. } => node_width(input) + funcs.len(),
        Node::Filter { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => node_width(input),
    }
}

/// Output schema of a sub-plan of an already validated plan.
pub fn node_schema(n: &Node, plan: &ValidatedPlan, catalog: &dyn Catalog) -> Result<Schema> {
    let mut c = Checker { catalog, tables: &plan.plan.tables, recursions: vec![], count: 0 };
    for r in &plan.plan.recursions {
        let mut schema = c.node(&r.first, 0)?;
        schema.fields.iter_mut().for_each(|f| f.nullable = true);
        c.recursions.push((r.name.clone(), schema));
    }
    c.node(n, 0)
}
