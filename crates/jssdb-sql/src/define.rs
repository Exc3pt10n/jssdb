//! `CREATE TABLE` and `DROP TABLE`. The content of a new table is computed completely before anything
//! is stored, so a table can be replaced by the result of a query that reads it.

use crate::compile::compile;
use crate::parser::{self, Action, Content as Source, IfExists, clip};
use crate::{Content, Query, Res, semantic};
use jssdb_jqir::{Catalog, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Error, Field, Schema, Value};

/// A compiled `CREATE TABLE` or `DROP TABLE`.
#[derive(Clone, Debug, PartialEq)]
pub struct Define {
    pub table: String,
    action: Plan,
}

#[derive(Clone, Debug, PartialEq)]
enum Plan {
    Drop { if_exists: bool },
    Empty(IfExists, Schema),
    Query(IfExists, Query),
}

/// What a `Define` does to its table.
#[derive(Clone, Debug)]
pub enum Defined {
    /// Nothing, because of `IF EXISTS` or `IF NOT EXISTS`.
    Unchanged,
    Dropped,
    /// There is no such table yet.
    Created(Table),
    Replaced(Table),
}

pub(crate) fn compile_define(d: parser::Define, catalog: &dyn Catalog) -> Res<Define> {
    let parser::Define { table, pos, action } = d;
    let exists = catalog.table_schema(&table).is_some();
    let create = |if_exists| match exists && if_exists == IfExists::Fail {
        true => semantic(pos, format!("table '{}' exists", clip(&table))),
        false => Ok(if_exists),
    };
    let action = match action {
        Action::Drop(false) if !exists => return semantic(pos, format!("unknown table '{}'", clip(&table))),
        Action::Drop(if_exists) => Plan::Drop { if_exists },
        Action::Create(_, Source::File(_)) => unreachable!("compiled as Load"),
        Action::Create(e, Source::Select(s)) => Plan::Query(create(e)?, compile(&s, catalog)?),
        Action::Create(e, Source::Columns(columns)) => {
            let mut schema = Schema::default();
            for (at, name, ty, nullable) in columns {
                if schema.index_of(&name).is_some() {
                    return semantic(at, format!("column '{}' is named twice", clip(&name)));
                }
                schema.fields.push(Field::new(name, ty.data(), nullable).meaning(ty.meaning()));
            }
            Plan::Empty(create(e)?, schema)
        }
    };
    Ok(Define { table, action })
}

impl Define {
    /// Whether this is a `DROP TABLE`.
    pub fn drops(&self) -> bool {
        matches!(self.action, Plan::Drop { .. })
    }

    /// Whether the new content depends on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        matches!(&self.action, Plan::Query(_, q) if q.plan.tables.iter().any(|(t, _)| t == name))
    }

    /// Compute the new content of the table. `run` executes a plan on a database and returns the rows
    /// of the result in their order. Fails if the statement no longer fits the tables of `db`.
    ///
    /// All columns of a table made by a query can be NULL, whatever the query says, so that later
    /// rows fit, too.
    pub fn prepare<E: From<Error>, R: Into<Content>>(
        &self,
        db: &Database,
        run: impl FnOnce(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Defined, E> {
        let name = &self.table;
        let exists = db.table(name).is_some();
        let if_exists = match &self.action {
            Plan::Drop { .. } if exists => return Ok(Defined::Dropped),
            Plan::Drop { if_exists: true } => return Ok(Defined::Unchanged),
            Plan::Drop { .. } => return Err(Error::Validation(format!("no table '{name}'")).into()),
            Plan::Empty(e, _) | Plan::Query(e, _) => *e,
        };
        match if_exists {
            IfExists::Keep if exists => return Ok(Defined::Unchanged),
            IfExists::Fail if exists => return Err(Error::Validation(format!("table '{name}' exists")).into()),
            _ => {}
        }
        let table = match &self.action {
            Plan::Query(_, q) => {
                let plan = validate(q.plan.clone(), db)?;
                let mut table = match run(&plan, db)?.into() {
                    Content::Rows(mut rows) => {
                        let mut schema = plan.output_schema().clone();
                        q.strip_hidden(&mut schema, &mut rows);
                        schema.fields.iter_mut().for_each(|f| f.nullable = true);
                        from_rows(schema, rows)?
                    }
                    Content::Columns(t) => q.strip_columns(&t)?,
                };
                table.encode_text(name);
                table.narrow_numbers(name);
                table
            }
            Plan::Empty(_, schema) => Table::from_rows(schema.fields.clone(), &[])?,
            Plan::Drop { .. } => unreachable!("returned above"),
        };
        Ok(if exists { Defined::Replaced(table) } else { Defined::Created(table) })
    }
}

/// Like `Table::from_rows`, but without copying texts.
fn from_rows(schema: Schema, mut rows: Vec<Vec<Value>>) -> Result<Table, Error> {
    let mut columns = Vec::new();
    for (i, f) in schema.fields.iter().enumerate() {
        let values = rows.iter_mut().map(|r| std::mem::replace(&mut r[i], Value::Null));
        columns.push(Column::from_values(f.ty, values)?);
    }
    Table::new(schema, columns)
}
