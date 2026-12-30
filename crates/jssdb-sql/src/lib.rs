//! A limited SQL frontend for queries, changes of rows, and creating and dropping tables. It translates text
//! into JQIR plans, which must still pass `jssdb_jqir::validate`. The supported subset is in `docs/sql.md`.
#![forbid(unsafe_code)]

mod change;
mod compile;
mod define;
mod insert;
mod lexer;
mod load;
mod parser;
mod types;

pub use change::{Change, Replacement};
pub use define::{Define, Defined};
pub use insert::Insert;
pub use load::{Load, Loaded};
pub use parser::{File, Format};

use jssdb_jqir::{Catalog, Plan};
use jssdb_types::{Meaning, Schema, Value};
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
}

impl Query {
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
    /// Creates, replaces or drops a table.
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

/// Translate one statement.
pub fn compile_statement(sql: &str, catalog: &dyn Catalog) -> Result<Statement, SqlError> {
    let fail = |(offset, kind, message)| SqlError::new(sql, offset, kind, message);
    if sql.len() > MAX_SQL_BYTES {
        return Err(fail((0, ErrorKind::TooLarge, format!("more than {MAX_SQL_BYTES} bytes"))));
    }
    let statement = lexer::lex(sql).and_then(|t| parser::parse(sql, t));
    let done = statement.and_then(|s| match s {
        parser::Statement::Select(s) => compile::compile(&s, catalog).map(Statement::Query),
        parser::Statement::Edit(e) => change::compile_change(sql, e, catalog).map(Statement::Change),
        parser::Statement::Insert(i) => insert::compile_insert(i, catalog).map(Statement::Insert),
        parser::Statement::Copy(c) => load::compile_copy(c, catalog).map(Statement::Load),
        parser::Statement::Define(parser::Define { table, pos, action: parser::Action::Create(e, parser::Content::File(f)) }) => {
            load::compile_new(table, pos, e, f, catalog).map(Statement::Load)
        }
        parser::Statement::Define(d) => define::compile_define(d, catalog).map(Statement::Define),
        parser::Statement::Begin { read_only } => Ok(Statement::Begin { read_only }),
        parser::Statement::Commit => Ok(Statement::Commit),
        parser::Statement::Rollback => Ok(Statement::Rollback),
    });
    done.map_err(fail)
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
