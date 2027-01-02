//! The narrow way to the database: SQL text in, rows out. Everything else of the platform goes
//! through here, so that another database could take its place.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, collect, execute_with};
use jssdb_jqir::{AggFunc, Aggregate, ArithOp, CmpOp, Expr, FrameFunc, JoinKind, LongFn, Node, TextFn, ValidatedPlan, WindowFunc, expr_field, node_schema, validate};
use jssdb_optimizer::Planner;
use jssdb_sql::{Content, SqlError, Statement};
use jssdb_storage::{Database, Room, Table};
use jssdb_types::{Cancel, DataType, Error, Field, Meaning, Value};
use std::collections::{BTreeSet, HashMap};

/// A name in SQL. Names of models contain nothing that needs escaping.
pub fn ident(name: &str) -> String {
    format!("\"{name}\"")
}

fn execute_plan(plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> jssdb_types::Result<QueryResult> {
    execute_with(plan, db, Backend::Vectorized(VectorOptions::default()), limits(db), cancel)
}

/// With little memory a query may take less than usual, before it uses temporary files or fails.
fn limits(db: &Database) -> Limits {
    let usual = Limits::default();
    Limits { max_bytes: usual.max_bytes.min((db.room() / 2).max(64 << 20)) }
}

static PLANNER: Planner = Planner::new();

fn message(e: &Error) -> String {
    match e {
        Error::ResourceLimit(m) => format!("dafür reicht der Speicher nicht, den eine Abfrage belegen darf ({m}). Einem Bericht hilft ein Filter, einer Umrechnung weniger Zeilen je Lieferung"),
        e => e.to_string(),
    }
}

/// What people have to do when the model is newer than the data.
pub const LOAD: &str = "Lade die Daten neu, mit 'Modell und Daten laden' auf der Seite (dafür braucht man das Recht zu laden) oder mit 'jssdb app ausfuehren'";

/// Run a query that fits the model. If the data lack a column, they are from before the model was changed.
pub fn query(sql: &str, db: &Database) -> Result<QueryResult, String> {
    query_within(sql, db, &Cancel::new()).map_err(|e| match e.split_once("unknown column '").and_then(|(_, rest)| rest.split_once('\'')) {
        Some((name, _)) => format!("'{name}' fehlt noch in den Daten, weil das Modell seit dem letzten Laden geändert wurde. {LOAD}"),
        None => e,
    })
}

/// Run a query that can be stopped.
pub fn query_within(sql: &str, db: &Database, cancel: &Cancel) -> Result<QueryResult, String> {
    let q = jssdb_sql::compile(sql, db).map_err(|e| e.to_string())?;
    let plan = validate(q.plan.clone(), db).map_err(|e| e.to_string())?;
    let backend = Backend::Vectorized(VectorOptions::default());
    let mut r = PLANNER.execute(&plan, db, backend, limits(db), cancel).map_err(|e| message(&e))?;
    q.strip_hidden(&mut r.schema, &mut r.rows);
    Ok(r)
}

/// What a query yields and reads, without running it.
pub struct Described {
    pub columns: Vec<String>,
    pub tables: Vec<String>,
}

pub fn describe(sql: &str, db: &Database) -> Result<Described, SqlError> {
    let q = jssdb_sql::compile(sql, db)?;
    let tables = q.plan.tables.iter().map(|t| t.0.clone()).collect();
    let mut columns = Vec::new();
    if let Ok(plan) = validate(q.plan.clone(), db) {
        columns = plan.output_schema().fields.iter().map(|f| f.name.clone()).collect();
        columns.truncate(columns.len() - q.hidden);
    }
    Ok(Described { columns, tables })
}

/// The plan of a query. Behind its columns there can be others that only its order needs.
pub fn plan(sql: &str, db: &Database) -> Result<Node, SqlError> {
    Ok(jssdb_sql::compile(sql, db)?.plan.root)
}

/// Columns of tables: the name of the table and that of the column.
pub type Places = BTreeSet<(String, String)>;

/// From which columns a query computes what it yields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origins {
    pub columns: Vec<(String, Places)>,
    /// Those that decide which rows there are, such as in a condition or a join.
    pub rows: Places,
    pub tables: BTreeSet<String>,
}

/// Where the columns of a query come from. `None` for a wrong query.
pub fn origins(sql: &str, db: &Database) -> Option<Origins> {
    trace(sql, db).map(|t| t.0)
}

/// How a query deals with the content of columns.
#[derive(Debug, Default)]
pub struct Looks {
    /// Values that it compares columns with, for being equal or not.
    pub values: Vec<(Value, Places)>,
    /// Columns whose order, parts or size matter to it.
    pub inside: Places,
}

pub fn looks(sql: &str, db: &Database) -> Option<Looks> {
    trace(sql, db).map(|t| t.1)
}

fn trace(sql: &str, db: &Database) -> Option<(Origins, Looks)> {
    let q = jssdb_sql::compile(sql, db).ok()?;
    let plan = validate(q.plan.clone(), db).ok()?;
    let mut t = Tracer { db, own: HashMap::new(), rows: Places::new(), looks: Looks::default(), beside: Places::new() };
    for r in &q.plan.recursions {
        let mut all = t.node(&r.first);
        // Each round can only add columns, and there are few of them.
        loop {
            t.own.insert(&r.name, all.clone());
            let mut more = all.clone();
            more.iter_mut().zip(t.node(&r.step)).for_each(|(a, b)| a.extend(b));
            if more == all {
                break;
            }
            all = more;
        }
    }
    let mut found = t.node(&q.plan.root);
    found.truncate(found.len() - q.hidden);
    let names = plan.output_schema().fields.iter().map(|f| f.name.clone());
    let tables = q.plan.tables.iter().map(|t| t.0.clone()).filter(|t| !t.is_empty()).collect();
    Some((Origins { columns: names.zip(found).collect(), rows: t.rows, tables }, Looks { inside: &t.looks.inside - &t.beside, ..t.looks }))
}

/// What a column of a query has of the values of others.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Made {
    /// Columns whose values it takes over, perhaps written in another way.
    pub copied: Places,
    /// Columns whose values are parts of its own, or of which its own are parts.
    pub built: Places,
}

impl Made {
    fn with(mut self, other: Made) -> Made {
        self.copied.extend(other.copied);
        self.built.extend(other.built);
        self
    }

    /// The same, but no longer as it was.
    fn changed(self) -> Made {
        Made { built: &self.copied | &self.built, copied: Places::new() }
    }
}

/// Which columns have the same values in common.
#[derive(Debug, Default)]
pub struct Shared {
    pub columns: Vec<(String, Made)>,
    /// Columns that are compared with each other, or added to each other.
    pub together: Vec<Places>,
}

/// `None` for a wrong query.
pub fn shared(sql: &str, db: &Database) -> Option<Shared> {
    let q = jssdb_sql::compile(sql, db).ok()?;
    let plan = validate(q.plan.clone(), db).ok()?;
    let mut s = Sharer { db, own: HashMap::new(), together: Vec::new() };
    for r in &q.plan.recursions {
        let mut all = s.node(&r.first);
        loop {
            s.own.insert(&r.name, all.clone());
            let more: Vec<Made> = all.iter().cloned().zip(s.node(&r.step)).map(|(a, b)| a.with(b)).collect();
            if more == all {
                break;
            }
            all = more;
        }
    }
    let found = s.node(&q.plan.root);
    let names = plan.output_schema().fields.iter().map(|f| f.name.clone());
    Some(Shared { columns: names.zip(found).take(plan.output_schema().fields.len() - q.hidden).collect(), together: s.together })
}

struct Sharer<'a> {
    db: &'a Database,
    own: HashMap<&'a str, Vec<Made>>,
    together: Vec<Places>,
}

impl<'a> Sharer<'a> {
    fn meet(&mut self, a: &Made, b: &Made) {
        if !a.copied.is_empty() && !b.copied.is_empty() {
            self.together.push(&a.copied | &b.copied);
        }
    }

    fn of(&mut self, e: &Expr, from: &[Made]) -> Made {
        match e {
            Expr::Column(c) => from.get(*c).cloned().unwrap_or_default(),
            Expr::Literal(..) => Made::default(),
            Expr::Text(TextFn::Pad { .. }, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::ToF64(a) | Expr::Round(_, a) => self.of(a, from),
            Expr::Text(_, a) => self.of(a, from).changed(),
            Expr::Concat(a, b) => self.of(a, from).with(self.of(b, from)).changed(),
            Expr::Arith(op, a, b) => {
                let (a, b) = (self.of(a, from), self.of(b, from));
                let sum = matches!(op, ArithOp::Add | ArithOp::Sub);
                if sum {
                    self.meet(&a, &b);
                }
                // A product of two figures is another one, but one with a fixed number is the same in another unit.
                if sum || a == Made::default() || b == Made::default() { a.with(b) } else { a.with(b).changed() }
            }
            // As the same with fewer digits above.
            Expr::Long(LongFn::Add | LongFn::Sub | LongFn::Mul, args) => {
                let (a, b) = (self.of(&args[0], from), self.of(&args[1], from));
                let sum = !matches!(e, Expr::Long(LongFn::Mul, _));
                if sum {
                    self.meet(&a, &b);
                }
                if sum || a == Made::default() || b == Made::default() { a.with(b) } else { a.with(b).changed() }
            }
            Expr::Long(_, args) => args.iter().map(|a| self.of(a, from)).reduce(Made::with).unwrap_or_default(),
            Expr::Compare(_, a, b) => {
                let (a, b) = (self.of(a, from), self.of(b, from));
                self.meet(&a, &b);
                Made::default()
            }
            Expr::And(a, b) | Expr::Or(a, b) => {
                self.of(a, from);
                self.of(b, from);
                Made::default()
            }
            Expr::Not(a) | Expr::IsNull(a) | Expr::DatePart(_, a) | Expr::Zone(_, a) => {
                self.of(a, from);
                Made::default()
            }
            Expr::If(a, b, c) => {
                self.of(a, from);
                self.of(b, from).with(self.of(c, from))
            }
        }
    }

    fn node(&mut self, n: &Node) -> Vec<Made> {
        match n {
            Node::Scan { table, columns } => {
                if let Some(own) = self.own.get(table.as_str()) {
                    return columns.iter().map(|c| own.get(*c).cloned().unwrap_or_default()).collect();
                }
                let fields = self.db.table(table).map_or(&[][..], |t| &t.schema().fields);
                let one = |c: &usize| fields.get(*c).map(|f| (table.clone(), f.name.clone())).into_iter().collect();
                columns.iter().map(|c| Made { copied: one(c), built: Places::new() }).collect()
            }
            Node::Filter { predicate, input } => {
                let from = self.node(input);
                self.of(predicate, &from);
                from
            }
            Node::Project { exprs, input } => {
                let from = self.node(input);
                exprs.iter().map(|(_, e)| self.of(e, &from)).collect()
            }
            Node::Aggregate { keys, aggs, input } => {
                let from = self.node(input);
                let mut out: Vec<Made> = keys.iter().map(|(_, e)| self.of(e, &from)).collect();
                for a in aggs {
                    let made = a.arg.as_ref().map_or_else(Made::default, |e| self.of(e, &from));
                    a.by.iter().for_each(|e| drop(self.of(e, &from)));
                    out.push(if a.func == AggFunc::Count { Made::default() } else { made });
                }
                out
            }
            Node::Join { kind, on, condition, left, right } => {
                let mut from = self.node(left);
                let wide = from.len();
                from.extend(self.node(right));
                for (l, r) in on {
                    self.meet(&from[*l].clone(), &from[wide + r].clone());
                }
                if let Some(c) = condition {
                    self.of(c, &from);
                }
                if matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                    from.truncate(wide);
                }
                from
            }
            Node::Union { inputs } => {
                let mut all = inputs.iter().map(|i| self.node(i)).collect::<Vec<_>>().into_iter();
                let first = all.next().unwrap_or_default();
                all.fold(first, |out, o| out.into_iter().zip(o).map(|(a, b)| a.with(b)).collect())
            }
            Node::Window { funcs, input, .. } => {
                let mut from = self.node(input);
                for f in funcs {
                    let counts = matches!(f.func, WindowFunc::RowNumber | WindowFunc::Rank | WindowFunc::DenseRank
                        | WindowFunc::Aggregate(AggFunc::Count) | WindowFunc::Running(AggFunc::Count)
                        | WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Count), _));
                    from.push(f.arg.filter(|_| !counts).map_or_else(Made::default, |c| from[c].clone()));
                }
                from
            }
            Node::Sort { input, .. } | Node::Limit { input, .. } => self.node(input),
        }
    }
}

/// The columns of a query that computes each row from one row of the only table it reads, in the same
/// order: with the column of the table where it only passes that on. `None` for all other queries.
pub fn row_by_row(sql: &str, db: &Database) -> Option<Vec<(String, Option<String>)>> {
    fn node(n: &Node, db: &Database) -> Option<Vec<Option<String>>> {
        match n {
            Node::Scan { table, columns } => {
                let fields = &db.table(table)?.schema().fields;
                Some(columns.iter().map(|c| fields.get(*c).map(|f| f.name.clone())).collect())
            }
            Node::Filter { input, .. } => node(input, db),
            Node::Project { exprs, input } => {
                let from = node(input, db)?;
                Some(exprs.iter().map(|(_, e)| if let Expr::Column(c) = e { from.get(*c)?.clone() } else { None }).collect())
            }
            _ => None,
        }
    }
    let q = jssdb_sql::compile(sql, db).ok()?;
    if !q.plan.recursions.is_empty() {
        return None;
    }
    let found = node(&q.plan.root, db)?;
    let plan = validate(q.plan, db).ok()?;
    Some(plan.output_schema().fields.iter().map(|f| f.name.clone()).zip(found).collect())
}

struct Tracer<'a> {
    db: &'a Database,
    /// Tables that the query computes by itself.
    own: HashMap<&'a str, Vec<Places>>,
    rows: Places,
    looks: Looks,
    /// Columns by which windows are divided.
    beside: Places,
}

impl<'a> Tracer<'a> {
    /// Remember what an expression does with columns of these origins, and return its own.
    fn of(&mut self, e: &Expr, from: &[Places]) -> Places {
        match e {
            Expr::Column(_) | Expr::Literal(..) => {}
            Expr::Compare(CmpOp::Eq | CmpOp::Ne, a, b) => {
                for (one, other) in [(a, b), (b, a)] {
                    if let Expr::Literal(_, v) = &**other {
                        self.looks.values.push((v.clone(), of(one, from)));
                    }
                }
                self.of(a, from);
                self.of(b, from);
            }
            Expr::Compare(_, a, b) | Expr::Arith(_, a, b) => {
                let both = &self.of(a, from) | &self.of(b, from);
                self.looks.inside.extend(both);
            }
            Expr::Long(f, args) => {
                let all: Vec<Places> = args.iter().map(|a| self.of(a, from)).collect();
                if matches!(f, LongFn::Add | LongFn::Sub | LongFn::Mul | LongFn::Down(_)) {
                    self.looks.inside.extend(all.into_iter().flatten());
                }
            }
            // Zeros in front and digits that become a number do not depend on which digits these are.
            Expr::Text(TextFn::Pad { .. }, a) => drop(self.of(a, from)),
            Expr::FromText(r, a) if r.ty == DataType::Int64 && r.meaning == Meaning::Plain => drop(self.of(a, from)),
            Expr::Text(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => {
                let all = self.of(a, from);
                self.looks.inside.extend(all);
            }
            Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) => drop(self.of(a, from)),
            Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => [a, b].into_iter().for_each(|e| drop(self.of(e, from))),
            Expr::If(a, b, c) => [a, b, c].into_iter().for_each(|e| drop(self.of(e, from))),
        }
        of(e, from)
    }

    /// The origins of each column that a node yields.
    fn node(&mut self, n: &Node) -> Vec<Places> {
        match n {
            Node::Scan { table, columns } => {
                if let Some(own) = self.own.get(table.as_str()) {
                    return columns.iter().map(|c| own.get(*c).cloned().unwrap_or_default()).collect();
                }
                let fields = self.db.table(table).map_or(&[][..], |t| &t.schema().fields);
                columns.iter().map(|c| fields.get(*c).map(|f| (table.clone(), f.name.clone())).into_iter().collect()).collect()
            }
            Node::Filter { predicate, input } => {
                let from = self.node(input);
                let found = self.of(predicate, &from);
                self.rows.extend(found);
                from
            }
            Node::Project { exprs, input } => {
                let from = self.node(input);
                exprs.iter().map(|(_, e)| self.of(e, &from)).collect()
            }
            Node::Aggregate { keys, aggs, input } => {
                let from = self.node(input);
                let mut out: Vec<Places> = keys.iter().map(|(_, e)| self.of(e, &from)).collect();
                // What is greatest or least besides says something about these values, too.
                out.extend(aggs.iter().map(|a| a.args().flat_map(|e| self.of(e, &from)).collect::<Places>()));
                out
            }
            Node::Join { kind, on, condition, left, right } => {
                let mut from = self.node(left);
                let wide = from.len();
                from.extend(self.node(right));
                for i in on.iter().flat_map(|(l, r)| [*l, wide + r]) {
                    self.rows.extend(from[i].iter().cloned());
                }
                if let Some(c) = condition {
                    let found = self.of(c, &from);
                    self.rows.extend(found);
                }
                if matches!(kind, JoinKind::Semi | JoinKind::Anti) {
                    from.truncate(wide);
                }
                from
            }
            Node::Union { inputs } => {
                let mut all = inputs.iter().map(|i| self.node(i)).collect::<Vec<_>>().into_iter();
                let mut out = all.next().unwrap_or_default();
                all.for_each(|o| out.iter_mut().zip(o).for_each(|(a, b)| a.extend(b)));
                out
            }
            Node::Window { partition, order, funcs, input } => {
                let mut from = self.node(input);
                // They decide which row a value comes from, but are no part of it.
                self.beside.extend(partition.iter().flat_map(|c| from[*c].clone()));
                let frame: Vec<usize> = partition.iter().copied().chain(order.iter().map(|k| k.column)).collect();
                for f in funcs {
                    let new = frame.iter().copied().chain(f.arg).flat_map(|c| from[c].clone()).collect();
                    from.push(new);
                }
                from
            }
            Node::Sort { input, .. } => self.node(input),
            Node::Limit { input, .. } => {
                let from = self.node(input);
                if let Node::Sort { keys, .. } = &**input {
                    keys.iter().for_each(|k| self.rows.extend(from[k.column].iter().cloned()));
                }
                from
            }
        }
    }
}

/// The origins of an expression over columns with these ones.
fn of(e: &Expr, from: &[Places]) -> Places {
    match e {
        Expr::Column(c) => from.get(*c).cloned().unwrap_or_default(),
        Expr::Literal(..) => Places::new(),
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => of(a, from),
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => &of(a, from) | &of(b, from),
        Expr::If(a, b, c) => &(&of(a, from) | &of(b, from)) | &of(c, from),
        Expr::Long(_, args) => args.iter().flat_map(|a| of(a, from)).collect(),
    }
}

/// Whether a query adds up floating-point numbers. The last digits of such a sum depend on the
/// order, so parts of the result cannot be computed separately. Also true for a wrong query.
pub fn adds_floats(sql: &str, db: &Database) -> bool {
    let Some(plan) = plan(sql, db).ok().and_then(|root| validate(root.into_plan(db), db).ok()) else { return true };
    fn within(n: &Node, plan: &ValidatedPlan, db: &Database) -> bool {
        let whole = |input: &Node, e: &Expr| {
            node_schema(input, plan, db).and_then(|s| expr_field(e, &s)).is_ok_and(|f| f.0 != DataType::Float64)
        };
        match n {
            Node::Scan { .. } => false,
            Node::Aggregate { aggs, input, .. } => {
                let adds = |a: &Aggregate| a.func == AggFunc::Sum && a.arg.as_ref().is_some_and(|e| !whole(input, e));
                aggs.iter().any(adds) || within(input, plan, db)
            }
            Node::Window { funcs, input, .. } => {
                let sum = |f: WindowFunc| matches!(f, WindowFunc::Aggregate(AggFunc::Sum) | WindowFunc::Running(AggFunc::Sum)
                    | WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Sum), _));
                funcs.iter().any(|f| sum(f.func) && f.arg.is_some_and(|c| !whole(input, &Expr::Column(c)))) || within(input, plan, db)
            }
            Node::Join { left, right, .. } => within(left, plan, db) || within(right, plan, db),
            Node::Union { inputs } => inputs.iter().any(|i| within(i, plan, db)),
            Node::Filter { input, .. } | Node::Project { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => within(input, plan, db),
        }
    }
    within(plan.root(), &plan, db)
}

/// What expressions over the columns of a table yield for each of its rows, in their order. For few rows at a time.
pub fn each_row(t: Table, exprs: Vec<Expr>) -> jssdb_types::Result<Table> {
    let root = Node::Scan { table: "t".into(), columns: (0..t.columns().len()).collect() };
    let exprs = exprs.into_iter().enumerate().map(|(i, e)| (format!("c{i}"), e)).collect();
    let mut db = Database::default();
    db.insert("t", t);
    let plan = validate(Node::Project { exprs, input: root.into() }.into_plan(&db), &db)?;
    let room = Room { bytes: usize::MAX, dir: None };
    collect(&plan, &db, VectorOptions::default().with_threads(1), limits(&db), room, &Cancel::new())
}

/// The columns that a query yields, or the line of a mistake and what it is.
pub fn output(sql: &str, db: &Database) -> Result<Vec<Field>, (usize, String)> {
    let q = jssdb_sql::compile(sql, db).map_err(|e| (e.line, e.to_string()))?;
    let plan = validate(q.plan.clone(), db).map_err(|e| (1, e.to_string()))?;
    let mut schema = plan.output_schema().clone();
    q.strip_hidden(&mut schema, &mut []);
    Ok(schema.fields)
}

/// `INSERT INTO table (columns) sql`, with positions of errors counted in `sql`.
fn insert(table: &str, columns: &[String], sql: &str, db: &Database) -> Result<jssdb_sql::Insert, SqlError> {
    let names: Vec<_> = columns.iter().map(|c| ident(c)).collect();
    let head = format!("INSERT INTO {} ({})\n", ident(table), names.join(", "));
    match jssdb_sql::compile_statement(&(head.clone() + sql), db) {
        Ok(Statement::Insert(i)) => Ok(i),
        Ok(_) => unreachable!("the text begins with INSERT"),
        Err(e) => Err(SqlError { line: e.line.saturating_sub(1).max(1), offset: e.offset.saturating_sub(head.len()), ..e }),
    }
}

/// Whether the rows of `sql` fit into the table.
pub fn check_insert(table: &str, columns: &[String], sql: &str, db: &Database) -> Result<(), SqlError> {
    insert(table, columns, sql, db).map(|_| ())
}

/// The rows that `sql` yields, with the columns and types of `table`.
pub fn rows_for(table: &str, columns: &[String], sql: &str, db: &Database) -> Result<Table, String> {
    rows_within(table, columns, sql, db, db.loading_room())
}

/// Like `rows_for`. If there are too many to have them all at once, those that do not fit into `room` go to a temporary file.
pub fn rows_within(table: &str, columns: &[String], sql: &str, db: &Database, room: Room) -> Result<Table, String> {
    let run = |p: &ValidatedPlan, db: &Database| match execute_plan(p, db, &Cancel::new()) {
        Err(Error::ResourceLimit(_)) => {
            collect(p, db, VectorOptions::default(), limits(db), room, &Cancel::new()).map(Content::Columns)
        }
        r => r.map(|r| r.rows.into()),
    };
    insert(table, columns, sql, db).map_err(|e| e.to_string())?.prepare(db, run).map_err(|e| message(&e))
}

#[cfg(test)]
mod improved {
    use super::*;

    /// 30,000 sales of 50 products, of which `shift` have no master data.
    fn sales(shift: i64) -> Database {
        let table = |names: [&str; 3], rows: i64, row: &dyn Fn(i64) -> [Value; 3]| {
            let fields = names.iter().zip(row(1)).map(|(n, v)| {
                let text = matches!(v, Value::Utf8(_));
                Field::new(*n, if text { DataType::Utf8 } else { DataType::Int64 }, true)
            });
            let rows: Vec<Vec<Value>> = (0..rows).map(|i| row(i).to_vec()).collect();
            Table::from_rows(fields.collect(), &rows).unwrap()
        };
        let int = Value::Int64;
        let mut db = Database::default();
        db.insert("sales", table(["product", "country", "amount"], 30_000, &|i| {
            [if i % 11 == 0 { Value::Null } else { int(i * 7 % 50) }, int(i % 13), int(i)]
        }));
        db.insert("products", table(["id", "class", "weight"], 50 - shift, &|i| {
            [int(i + shift), Value::Utf8(format!("K{}", i % 4)), if i % 5 == 0 { Value::Null } else { int(i) }]
        }));
        db.insert("countries", table(["id", "name", "region"], 10, &|i| [int(i), Value::Utf8(format!("L{i}")), int(i % 3)]));
        db
    }

    #[test]
    fn a_part_that_is_used_twice_is_computed_once() {
        let db = sales(3);
        let sql = "WITH m AS (SELECT product, country, SUM(amount) AS total FROM sales GROUP BY product, country) \
            SELECT a.product, a.total, b.total AS other FROM m AS a LEFT JOIN m AS b ON b.product = a.product AND b.country = 2 \
            WHERE a.country = 1 ORDER BY a.product, a.total";
        let plan = validate(jssdb_sql::compile(sql, &db).unwrap().plan, &db).unwrap();
        let (better, parts) = PLANNER.improve(&plan, &db, &Cancel::new()).unwrap();
        assert_eq!(parts.len(), 1);
        let want = execute_plan(&plan, &db, &Cancel::new()).unwrap().rows;
        assert!(want.len() > 40);
        assert_eq!(execute_plan(&better, &db, &Cancel::new()).unwrap().rows, want);
        assert_eq!(query(sql, &db).unwrap().rows, want);
    }

    #[test]
    fn reports_over_master_data_stay_the_same() {
        let star = |filter: &str| {
            format!(
                "SELECT class, name, SUM(amount) AS total, SUM(weight) AS w, COUNT(*) AS n FROM (SELECT s.*, p.class, p.weight, c.name, c.region \
                 FROM sales AS s LEFT JOIN products AS p ON p.id = s.product LEFT JOIN countries AS c ON c.id = s.country) AS b \
                 {filter} GROUP BY class, name ORDER BY class, name"
            )
        };
        let filters = ["", "WHERE class = 'K1'", "WHERE class = 'K1' AND region = 2", "WHERE weight IS NULL", "WHERE region = 1 OR class IS NULL",
            "WHERE name IN ('L2', 'L3') AND country < 5", "WHERE class = 'nothing'"];
        // What is known about the first tables is wrong for the others, which have the same names.
        for shift in [0, 20, 49, 3] {
            let db = sales(shift);
            for f in filters {
                let plan = validate(jssdb_sql::compile(&star(f), &db).unwrap().plan, &db).unwrap();
                let (better, _) = PLANNER.improve(&plan, &db, &Cancel::new()).unwrap();
                assert_eq!(better.output_schema(), plan.output_schema());
                let run = |p| execute_plan(p, &db, &Cancel::new()).unwrap().rows;
                assert_eq!(run(&better), run(&plan), "{f}");
                assert_eq!(query(&star(f), &db).unwrap().rows, run(&plan), "{f}");
                // Only this one asks for both of the tables.
                let both = f.contains("region = 2");
                assert_eq!(jssdb_jqir::print(better.plan()).contains("left-join"), !both, "{f}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_are_traced_to_their_origins() {
        let mut db = Database::default();
        for (table, columns) in [("a", ["k", "x", "y"]), ("b", ["k", "z", "w"])] {
            let fields = columns.map(|c| Field::new(c, DataType::Int64, true)).to_vec();
            db.insert(table, Table::from_rows(fields, &[]).unwrap());
        }
        let show = |p: &Places| p.iter().map(|(t, c)| format!("{t}.{c}")).collect::<Vec<_>>().join(" ");
        let trace = |sql: &str| {
            let o = origins(sql, &db).unwrap();
            let columns = o.columns.iter().map(|(n, p)| format!("{n}: {}", show(p))).collect::<Vec<_>>().join(", ");
            format!("{columns} | {}", show(&o.rows))
        };
        for (sql, want) in [
            ("SELECT k, SUM(x + 1) AS s FROM a WHERE y > 0 GROUP BY k", "k: a.k, s: a.x | a.y"),
            ("SELECT a.k, a.x, b.z FROM a LEFT JOIN b ON b.k = a.k ORDER BY a.y", "k: a.k, x: a.x, z: b.z | a.k b.k"),
            ("SELECT x AS u FROM a UNION ALL SELECT z FROM b", "u: a.x b.z | "),
            ("SELECT k, CASE WHEN x = 1 THEN y ELSE 0 END AS c FROM a", "k: a.k, c: a.x a.y | "),
            ("SELECT k, ROW_NUMBER() OVER (PARTITION BY x ORDER BY y) AS n FROM a", "k: a.k, n: a.x a.y | "),
            ("SELECT k FROM a WHERE k IN (SELECT k FROM b WHERE w = 1)", "k: a.k | a.k b.k b.w"),
            ("WITH RECURSIVE r AS (SELECT k, x FROM a UNION SELECT r.k, b.z FROM r JOIN b ON b.k = r.x) SELECT k, x FROM r", "k: a.k, x: a.x b.z | a.x b.k b.z"),
        ] {
            assert_eq!(trace(sql), want, "{sql}");
        }
        assert_eq!(origins("SELECT nothing FROM a", &db), None);

        let look = |sql: &str| {
            let l = looks(sql, &db).unwrap();
            let values: Vec<_> = l.values.iter().map(|(v, p)| format!("{v}={}", show(p))).collect();
            format!("{} | {}", values.join(" "), show(&l.inside))
        };
        assert_eq!(look("SELECT k FROM a WHERE x = 7 AND y IN (1, 2) AND k > 5"), "7=a.x 1=a.y 2=a.y | a.k");
        assert_eq!(look("SELECT CASE WHEN x <> 3 THEN y * 100 END AS c FROM a"), "3=a.x | a.y");
        assert_eq!(look("SELECT a.k FROM a LEFT JOIN b ON b.k = a.k AND b.z = 4 WHERE CAST(a.x AS TEXT) LIKE '1%'"), "4=b.z | a.x");
        let share = |sql: &str| {
            let s = shared(sql, &db).unwrap();
            let columns: Vec<_> = s.columns.iter().map(|(n, m)| format!("{n}={}/{}", show(&m.copied), show(&m.built))).collect();
            format!("{} | {}", columns.join(" "), s.together.iter().map(show).collect::<Vec<_>>().join(", "))
        };
        assert_eq!(share("SELECT a.k, b.z AS t FROM a JOIN b ON b.k = a.k WHERE a.x = b.z"), "k=a.k/ t=b.z/ | a.k b.k, a.x b.z");
        assert_eq!(share("SELECT LPAD(CAST(k AS TEXT), 8, '0') AS l, CAST(x AS TEXT) || '-' || CAST(y AS TEXT) AS m, x * y AS p, x * 100 AS h, x - y AS d FROM a"),
            "l=a.k/ m=/a.x a.y p=/a.x a.y h=a.x/ d=a.x a.y/ | a.x a.y");
        assert_eq!(share("SELECT CASE WHEN x = 1 THEN k ELSE y END AS c, COUNT(x) AS n, SUM(x) AS s FROM a GROUP BY 1"), "c=a.k a.y/ n=/ s=a.x/ | ");
        assert_eq!(share("SELECT k FROM a WHERE x IN (SELECT z FROM b) UNION ALL SELECT z FROM b"), "k=a.k b.z/ | a.x b.z");
        // Neither zeros in front nor dividing a window depend on which values these are.
        assert_eq!(look("SELECT LPAD(CAST(k AS TEXT), 8, '0') AS l, SUM(y) OVER (PARTITION BY x ORDER BY k) AS s FROM a"), " | ");
    }
}
