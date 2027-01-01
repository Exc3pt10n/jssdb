//! Queries of PostgreSQL's system tables, with which drivers and tools find out what tables, columns and types there are.
//!
//! They have their own small interpreter instead of going through JSSDB's planner. They use types, functions and forms of SQL
//! that nobody needs for the analysis of data, over some thousand rows at most.

mod compile;
mod parse;
mod regex;
mod run;
mod tables;
mod types;

use super::Column;
use super::settings::Settings;
use super::wire::{Problem, Res};
use jssdb_storage::Database;
use jssdb_types::{Field, Value};
use std::cell::OnceCell;
use std::collections::BTreeMap;

pub use run::Change;
pub use types::{V, write};

/// What the system tables tell about.
pub struct Context<'a> {
    db: &'a Database,
    /// The numbers of the tables and views.
    tables: BTreeMap<&'a str, i64>,
    /// The columns of the views, once somebody asks.
    views: OnceCell<Vec<(String, Vec<Field>)>>,
    user: &'a str,
    database: &'a str,
    constants: &'a [(&'static str, Value)],
    settings: &'a Settings,
    writable: bool,
}

impl<'a> Context<'a> {
    pub fn new(db: &'a Database, constants: &'a [(&'static str, Value)], settings: &'a Settings, writable: bool) -> Context<'a> {
        let text = |name| constants.iter().find_map(|(n, v)| if let Value::Utf8(s) = v { (*n == name).then_some(s.as_str()) } else { None });
        let tables = tables::numbered(db.tables().map(|(n, _)| n).chain(db.views().map(|(n, _)| n)));
        let (user, database) = (text("current_user").unwrap_or_default(), text("current_database").unwrap_or_default());
        Context { db, tables, views: OnceCell::new(), user, database, constants, settings, writable }
    }

    /// Each view with its columns. One that does not work has none.
    fn views(&self) -> &[(String, Vec<Field>)] {
        self.views.get_or_init(|| self.db.views().map(|(n, _)| (n.into(), jssdb_sql::view_fields(n, self.db).unwrap_or_default())).collect())
    }
}

/// Whether a query is one of system tables. Whatever else is wrong with it is found out later.
pub fn concerns(sql: &str) -> bool {
    let Ok(toks) = parse::lex(sql) else { return false };
    let names = parse::Names::of(&toks);
    let system = |(schema, name): &(Option<String>, String)| match schema.as_deref() {
        Some("pg_catalog" | "information_schema") => true,
        Some(_) => false,
        None => tables::find(None, name).is_some(),
    };
    names.tables.iter().any(system) || (names.tables.is_empty() && names.others.iter().any(|n| compile::is_system_name(n)))
}

fn columns(plan: &compile::Plan) -> Vec<Column> {
    let known = |ty| if ty == types::UNKNOWN { types::TEXT } else { ty };
    plan.columns.iter().map(|(name, ty)| {
        let oid = known(*ty);
        Column { name: name.clone(), oid, size: types::by_oid(oid).map_or(-1, |t| t.len), modifier: -1 }
    }).collect()
}

/// The types of the parameters and the columns of the result. In `declared`, 0 leaves a type to the query.
pub fn describe(sql: &str, context: &Context, declared: &[u32]) -> Res<(Vec<u32>, Vec<Column>)> {
    let q = parse::parse(parse::lex(sql)?)?;
    let (plan, params) = compile::Compiler::new(context, declared).compile(&q)?;
    if let Some(p) = params.iter().find(|p| types::by_oid(**p).is_none()) {
        return Err(Problem::unsupported(format!("parameters of the type with the number {p}")));
    }
    Ok((params, columns(&plan)))
}

/// What a query returns, and the settings that it wants to change.
pub struct Answer {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<V>>,
    pub changes: Vec<Change>,
}

/// `check` is called now and then and fails when the query is to stop.
pub fn run(sql: &str, context: &Context, params: &[(u32, V)], check: &dyn Fn() -> Res<()>) -> Res<Answer> {
    let q = parse::parse(parse::lex(sql)?)?;
    let declared: Vec<u32> = params.iter().map(|p| p.0).collect();
    let values: Vec<V> = params.iter().map(|p| p.1.clone()).collect();
    let (plan, _) = compile::Compiler::new(context, &declared).compile(&q)?;
    let run = run::Run {
        context, params: &values, check, changes: Default::default(), last: Default::default(),
        steps: Default::default(), bytes: Default::default(), tables: Default::default(), plans: Default::default(), regexes: Default::default(), indexes: Default::default(),
    };
    let rows = run.result(&plan)?;
    Ok(Answer { columns: columns(&plan), rows, changes: run.changes.into_inner() })
}

/// The value of a parameter.
pub fn read(b: &[u8], oid: u32, binary: bool, context: &Context) -> Res<V> {
    if binary {
        return types::read_binary(b, oid);
    }
    let s = std::str::from_utf8(b).map_err(|_| Problem::new("22021", "text that is not UTF-8"))?;
    run::cast(&types::text(s), types::UNKNOWN, oid, context)
}
