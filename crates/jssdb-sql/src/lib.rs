//! A limited SQL frontend for queries, changes of rows, and creating and dropping tables. It translates text
//! into JQIR plans, which must still pass `jssdb_jqir::validate`. The supported subset is in `docs/sql.md`.
#![forbid(unsafe_code)]

mod alter;
mod change;
mod clock;
mod compile;
mod content;
mod define;
mod insert;
mod lexer;
mod load;
mod merge;
mod params;
mod parser;
mod rules;
mod types;

pub use change::{Change, ChangeKind, Replacement};
pub use content::Content;
pub use define::{Define, Defined, Switches, check_views, view_fields};
pub use insert::Insert;
pub use load::{Load, Loaded};
pub use parser::{File, Format};
pub use params::ParamType;
pub use rules::{Delta, check_changes, check_foreign, concerned};

use jssdb_jqir::{Catalog, Plan};
use jssdb_storage::Table;
use jssdb_types::{DataType, Field, Meaning, Schema, Value};
use params::{Inferred, Params};
use std::fmt;

/// Longest accepted query text.
pub const MAX_SQL_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax,
    /// Possibly valid SQL that this frontend does not implement.
    Unsupported,
    /// Unknown or ambiguous names, type errors, misplaced aggregates.
    Semantic,
    TooLarge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SqlError {
    pub kind: ErrorKind,
    pub message: String,
    /// Byte offset into the query, always on a character boundary.
    pub offset: usize,
    /// One-based; the column counts characters.
    pub line: usize,
    pub column: usize,
}

impl SqlError {
    fn new(sql: &str, offset: usize, kind: ErrorKind, message: String) -> Self {
        let before = &sql[..offset];
        let start = before.rfind('\n').map_or(0, |i| i + 1);
        SqlError {
            kind,
            message,
            offset,
            line: before.matches('\n').count() + 1,
            column: before[start..].chars().count() + 1,
        }
    }
}

impl fmt::Display for SqlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self.kind {
            ErrorKind::Syntax => "syntax error",
            ErrorKind::Unsupported => "unsupported",
            ErrorKind::Semantic => "error",
            ErrorKind::TooLarge => "query too large",
        };
        write!(f, "{kind} at line {}, column {}: {}", self.line, self.column, self.message)
    }
}
impl std::error::Error for SqlError {}

/// A compiled query.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub plan: Plan,
    /// Number of trailing output columns that exist only because ORDER BY uses
    /// them. A projection above the sort would lose the order, so the caller
    /// removes them from the result with `strip_hidden`.
    pub hidden: usize,
    /// What the integers in the other output columns stand for. The plan does not know
    /// that, so `strip_hidden` adds it to the schema of the result.
    pub meanings: Vec<Meaning>,
    /// Whether it asks for the current time, so that the same query has another result later without any change of the tables.
    pub clock: bool,
}

impl Query {
    /// `strip_hidden` for a table. All its columns can be NULL then.
    pub(crate) fn strip_columns(&self, t: &Table) -> jssdb_types::Result<Table> {
        let mut schema = t.schema().clone();
        self.strip_hidden(&mut schema, &mut []);
        schema.fields.iter_mut().for_each(|f| f.nullable = true);
        let columns = t.columns()[..schema.fields.len()].to_vec();
        Table::new(schema, columns)
    }

    pub fn strip_hidden(&self, schema: &mut Schema, rows: &mut [Vec<Value>]) {
        let keep = schema.fields.len() - self.hidden;
        schema.fields.truncate(keep);
        schema.fields.iter_mut().zip(&self.meanings).for_each(|(f, m)| f.meaning = *m);
        rows.iter_mut().for_each(|r| r.truncate(keep));
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Query(Query),
    Change(Change),
    Insert(Insert),
    /// Creates, replaces or drops a table or view.
    Define(Define),
    /// Loads a file into a table.
    Load(Load),
    Begin { read_only: bool },
    Commit,
    Rollback,
}

/// Translate one SELECT statement. Names are resolved against `catalog`.
pub fn compile(sql: &str, catalog: &dyn Catalog) -> Result<Query, SqlError> {
    match compile_statement(sql, catalog)? {
        Statement::Query(q) => Ok(q),
        _ => {
            let message = "anything but SELECT, since tables can only be read here".into();
            Err(SqlError::new(sql, 0, ErrorKind::Unsupported, message))
        }
    }
}

/// The table that a SELECT without FROM reads. No statement can name it, and a catalog needs it only for
/// `Environment::postgres`. It has one row, see `one_row`.
pub const ONE_ROW: &str = "";

pub fn one_row() -> Table {
    let field = Field::new("x", DataType::Int64, false);
    Table::from_rows(vec![field], &[vec![Value::Int64(0)]]).expect("one integer")
}

/// What a statement can refer to besides tables.
#[derive(Clone, Copy, Debug, Default)]
pub struct Environment<'a> {
    /// Allow SELECT without FROM, and name columns without an alias as PostgreSQL does.
    pub postgres: bool,
    /// Values of functions without arguments, in lower case. `current_user` and its like are also written without brackets.
    pub constants: &'a [(&'a str, Value)],
}

impl Environment<'_> {
    fn constant(&self, name: &str) -> Option<&Value> {
        self.constants.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }
}

/// Translate one statement.
pub fn compile_statement(sql: &str, catalog: &dyn Catalog) -> Result<Statement, SqlError> {
    compile_with(sql, catalog, &Environment::default(), &[])
}

/// Like `compile_statement`, for a statement with the parameters `$1`, `$2` and so on.
pub fn compile_with(
    sql: &str,
    catalog: &dyn Catalog,
    env: &Environment,
    params: &[(ParamType, Value)],
) -> Result<Statement, SqlError> {
    translate(sql, catalog, env, Params::Known(params))
}

/// The types of all parameters, as far as they are not declared, and the statement with NULL in
/// their place. It is good for finding out the columns of the result, not for being executed.
/// With values, a column can turn from a decimal into f64 or back, or have other decimal places.
pub fn describe(
    sql: &str,
    catalog: &dyn Catalog,
    env: &Environment,
    declared: &[Option<ParamType>],
) -> Result<(Statement, Vec<ParamType>), SqlError> {
    let types = Inferred::new(declared);
    let statement = translate(sql, catalog, env, Params::Infer(types.clone()))?;
    Ok((statement, types.types()))
}

fn translate(sql: &str, catalog: &dyn Catalog, env: &Environment, params: Params) -> Result<Statement, SqlError> {
    let (mut done, clock) = clock::with_clock(|| translate_now(sql, catalog, env, params));
    if let Ok(Statement::Query(q)) = &mut done {
        q.clock = clock;
    }
    done
}

fn translate_now(sql: &str, catalog: &dyn Catalog, env: &Environment, params: Params) -> Result<Statement, SqlError> {
    let fail = |(offset, kind, message)| SqlError::new(sql, offset, kind, message);
    if sql.len() > MAX_SQL_BYTES {
        return Err(fail((0, ErrorKind::TooLarge, format!("more than {MAX_SQL_BYTES} bytes"))));
    }
    let statement = lexer::lex(sql).and_then(|t| parser::parse(sql, t, env, params));
    let done = statement.and_then(|s| match s {
        parser::Statement::Select(s) => compile::compile(&s, catalog).map(Statement::Query),
        parser::Statement::Edit(e) => change::compile_change(sql, e, catalog).map(Statement::Change),
        parser::Statement::Merge(m) => merge::compile_merge(sql, m, catalog).map(Statement::Change),
        parser::Statement::Insert(i) => insert::compile_insert(i, catalog).map(Statement::Insert),
        parser::Statement::Copy(c) => load::compile_copy(c, catalog).map(Statement::Load),
        parser::Statement::Define(parser::Define { name, pos, action: parser::Action::Create(e, parser::Content::File(f)) }) => {
            load::compile_new(name, pos, e, f, catalog).map(Statement::Load)
        }
        parser::Statement::Define(d) => define::compile_define(d, catalog).map(Statement::Define),
        parser::Statement::Begin { read_only } => Ok(Statement::Begin { read_only }),
        parser::Statement::Commit => Ok(Statement::Commit),
        parser::Statement::Rollback => Ok(Statement::Rollback),
    });
    done.map_err(fail)
}

/// The schema of a table that a statement is to change.
fn schema_of<'a>(catalog: &'a dyn Catalog, table: &str, pos: usize) -> Res<&'a Schema> {
    match catalog.table_schema(table) {
        Some(s) => Ok(s),
        None if catalog.view(table).is_some() => {
            semantic(pos, format!("'{}' is a view; only the tables it reads can be changed", parser::clip(table)))
        }
        None => semantic(pos, format!("unknown table '{}'", parser::clip(table))),
    }
}

/// Offset, kind and message; `compile` adds line and column.
type Failure = (usize, ErrorKind, String);
type Res<T> = Result<T, Failure>;

fn syntax<T>(at: usize, m: impl Into<String>) -> Res<T> {
    Err((at, ErrorKind::Syntax, m.into()))
}
fn unsupported<T>(at: usize, m: impl Into<String>) -> Res<T> {
    Err((at, ErrorKind::Unsupported, m.into()))
}
fn semantic<T>(at: usize, m: impl Into<String>) -> Res<T> {
    Err((at, ErrorKind::Semantic, m.into()))
}
fn too_large<T>(at: usize, m: impl Into<String>) -> Res<T> {
    Err((at, ErrorKind::TooLarge, m.into()))
}
