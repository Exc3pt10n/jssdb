//! The narrow way to the database: SQL text in, rows out. Everything else of the platform goes
//! through here, so that another database could take its place.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute_with};
use jssdb_jqir::{ValidatedPlan, validate};
use jssdb_sql::{SqlError, Statement};
use jssdb_storage::{Database, Table};
use jssdb_types::{Cancel, Field, Value};

/// A name in SQL. Names of models contain nothing that needs escaping.
pub fn ident(name: &str) -> String {
    format!("\"{name}\"")
}

fn execute_plan(plan: &ValidatedPlan, db: &Database, cancel: &Cancel) -> jssdb_types::Result<QueryResult> {
    execute_with(plan, db, Backend::Vectorized(VectorOptions::default()), Limits::default(), cancel)
}

/// Run a query.
pub fn query(sql: &str, db: &Database) -> Result<QueryResult, String> {
    query_within(sql, db, &Cancel::new())
}

/// Run a query that can be stopped.
pub fn query_within(sql: &str, db: &Database, cancel: &Cancel) -> Result<QueryResult, String> {
    let q = jssdb_sql::compile(sql, db).map_err(|e| e.to_string())?;
    let plan = validate(q.plan.clone(), db).map_err(|e| e.to_string())?;
    let mut r = execute_plan(&plan, db, cancel).map_err(|e| e.to_string())?;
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

/// The columns that a query yields, or the line of a mistake and what it is.
pub fn output(sql: &str, db: &Database) -> Result<Vec<Field>, (usize, String)> {
    let q = jssdb_sql::compile(sql, db).map_err(|e| (e.line, e.to_string()))?;
    let plan = validate(q.plan.clone(), db).map_err(|e| (1, e.to_string()))?;
    let mut fields = plan.output_schema().fields.clone();
    fields.truncate(fields.len() - q.hidden);
    Ok(fields)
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
    let run = |p: &ValidatedPlan, db: &Database| -> jssdb_types::Result<Vec<Vec<Value>>> { Ok(execute_plan(p, db, &Cancel::new())?.rows) };
    insert(table, columns, sql, db).map_err(|e| e.to_string())?.prepare(db, run).map_err(|e| e.to_string())
}
