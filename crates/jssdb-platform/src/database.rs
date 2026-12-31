//! The narrow way to the database: SQL text in, rows out. Everything else of the platform goes
//! through here, so that another database could take its place.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, collect, execute_with, share};
use jssdb_jqir::{AggFunc, Aggregate, Expr, JoinKind, Node, ValidatedPlan, WindowFunc, expr_field, node_schema, validate};
use jssdb_optimizer::{Statistics, repeated, rewrite};
use jssdb_sql::{Content, SqlError, Statement};
use jssdb_storage::{Database, Room, Table};
use jssdb_types::{Cancel, DataType, Error, Field};
use std::collections::{BTreeSet, HashMap};
use std::sync::{PoisonError, RwLock};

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

/// Smaller tables are joined in less time than it takes to find a better way.
const MIN_ROWS: usize = 20_000;

/// What is known about tables, by name. It only decides how fast a query is, so it may be out of
/// date or belong to a table of the same name in another project.
static STATISTICS: RwLock<Option<Statistics>> = RwLock::new(None);

/// A faster plan with the same result, if the query joins large tables, and parts that occur in it
/// more than once. Other queries gain nothing.
fn improve(plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> jssdb_types::Result<Option<(ValidatedPlan, Vec<Node>)>> {
    let mut large = false;
    plan.root().each_scan(&mut |table, _| large |= db.table(table).is_some_and(|t| t.rows() >= MIN_ROWS));
    if !large || !plan.plan().recursions.is_empty() || !joins(plan.root()) {
        return Ok(None);
    }
    // Nothing is known about columns that are not loaded.
    if !db.load_within(plan.root(), cancel)?.is_empty() {
        return Ok(None);
    }
    let outdated = |s: &Option<Statistics>| {
        let mut out = Vec::new();
        plan.root().each_scan(&mut |name, columns| {
            let Some(t) = db.table(name) else { return };
            let fits = s.as_ref().and_then(|s| s.table(name)).is_some_and(|s| {
                s.schema_fingerprint == t.schema().fingerprint()
                    && s.rows.abs_diff(t.rows()) <= s.rows / 10
                    && columns.iter().all(|c| s.columns.get(*c).is_some_and(|c| c.known))
            });
            if !fits {
                out.push(name.to_string());
            }
        });
        out
    };
    let mut known = STATISTICS.read().unwrap_or_else(PoisonError::into_inner);
    let missing = outdated(&known);
    if !missing.is_empty() {
        drop(known);
        let mut all = STATISTICS.write().unwrap_or_else(PoisonError::into_inner);
        let s = all.get_or_insert_default();
        for name in missing {
            if let Some(t) = db.table(&name) {
                s.collect(&name, t);
            }
        }
        drop(all);
        known = STATISTICS.read().unwrap_or_else(PoisonError::into_inner);
    }
    Ok(known.as_ref().map(|s| {
        let better = rewrite(plan, db, s);
        let parts = repeated(&better, db, s);
        (better, parts)
    }))
}

fn joins(n: &Node) -> bool {
    match n {
        Node::Join { .. } => true,
        Node::Scan { .. } => false,
        Node::Union { inputs } => inputs.iter().any(joins),
        Node::Filter { input, .. }
        | Node::Project { input, .. }
        | Node::Aggregate { input, .. }
        | Node::Window { input, .. }
        | Node::Sort { input, .. }
        | Node::Limit { input, .. } => joins(input),
    }
}

fn run_shared(plan: &ValidatedPlan, parts: &[Node], db: &Database, cancel: &Cancel) -> jssdb_types::Result<QueryResult> {
    let backend = Backend::Vectorized(VectorOptions::default());
    match share(plan, parts, db, backend, limits(db), cancel)? {
        Some(p) => match execute_with(&p.plan, &p.db, backend, p.limits, cancel) {
            // Without what is kept there is more room.
            Err(Error::ResourceLimit(_)) => execute_plan(plan, db, cancel),
            done => done,
        },
        None => execute_plan(plan, db, cancel),
    }
}

fn message(e: &Error) -> String {
    match e {
        Error::ResourceLimit(m) => format!("dafür reicht der Speicher nicht, den eine Abfrage belegen darf ({m}). Einem Bericht hilft ein Filter, einer Umrechnung weniger Zeilen je Lieferung"),
        e => e.to_string(),
    }
}

/// Run a query.
pub fn query(sql: &str, db: &Database) -> Result<QueryResult, String> {
    query_within(sql, db, &Cancel::new())
}

/// Run a query that can be stopped.
pub fn query_within(sql: &str, db: &Database, cancel: &Cancel) -> Result<QueryResult, String> {
    let q = jssdb_sql::compile(sql, db).map_err(|e| e.to_string())?;
    let plan = validate(q.plan.clone(), db).map_err(|e| e.to_string())?;
    let better = improve(&plan, db, cancel).map_err(|e| e.to_string())?;
    let mut r = match better.map(|(p, parts)| run_shared(&p, &parts, db, cancel)) {
        // The plan may take more memory than the one that was asked for.
        None | Some(Err(Error::ResourceLimit(_))) => execute_plan(&plan, db, cancel),
        Some(r) => r,
    }
    .map_err(|e| message(&e))?;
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
    let q = jssdb_sql::compile(sql, db).ok()?;
    let plan = validate(q.plan.clone(), db).ok()?;
    let mut t = Tracer { db, own: HashMap::new(), rows: Places::new() };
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
    Some(Origins { columns: names.zip(found).collect(), rows: t.rows, tables })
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
}

impl<'a> Tracer<'a> {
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
                self.rows.extend(of(predicate, &from));
                from
            }
            Node::Project { exprs, input } => {
                let from = self.node(input);
                exprs.iter().map(|(_, e)| of(e, &from)).collect()
            }
            Node::Aggregate { keys, aggs, input } => {
                let from = self.node(input);
                let values = aggs.iter().map(|a| a.arg.as_ref().map_or_else(Places::new, |e| of(e, &from)));
                keys.iter().map(|(_, e)| of(e, &from)).chain(values).collect()
            }
            Node::Join { kind, on, condition, left, right } => {
                let mut from = self.node(left);
                let wide = from.len();
                from.extend(self.node(right));
                for i in on.iter().flat_map(|(l, r)| [*l, wide + r]) {
                    self.rows.extend(from[i].iter().cloned());
                }
                self.rows.extend(condition.iter().flat_map(|c| of(c, &from)));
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
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => of(a, from),
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => &of(a, from) | &of(b, from),
        Expr::If(a, b, c) => &(&of(a, from) | &of(b, from)) | &of(c, from),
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
                let sum = |f: WindowFunc| matches!(f, WindowFunc::Aggregate(AggFunc::Sum) | WindowFunc::Running(AggFunc::Sum));
                funcs.iter().any(|f| sum(f.func) && f.arg.is_some_and(|c| !whole(input, &Expr::Column(c)))) || within(input, plan, db)
            }
            Node::Join { left, right, .. } => within(left, plan, db) || within(right, plan, db),
            Node::Union { inputs } => inputs.iter().any(|i| within(i, plan, db)),
            Node::Filter { input, .. } | Node::Project { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => within(input, plan, db),
        }
    }
    within(plan.root(), &plan, db)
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
    use jssdb_types::Value;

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
        let (better, parts) = improve(&plan, &db, &Cancel::new()).unwrap().unwrap();
        assert_eq!(parts.len(), 1);
        let want = execute_plan(&plan, &db, &Cancel::new()).unwrap().rows;
        assert!(want.len() > 40);
        assert_eq!(run_shared(&better, &parts, &db, &Cancel::new()).unwrap().rows, want);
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
                let (better, _) = improve(&plan, &db, &Cancel::new()).unwrap().unwrap();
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
    }
}
