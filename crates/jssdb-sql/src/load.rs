//! `COPY table FROM 'file'` and `CREATE TABLE table AS FROM 'file'`. Reading the file is up to the
//! caller, who has to decide which files a statement may name.

use crate::define::{check_views, check_kind};
use crate::parser::{self, File, IfExists, Of};
use crate::{Res, schema_of};
use jssdb_jqir::Catalog;
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Error, Result, Schema, Value};

/// A compiled statement that loads a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    pub table: String,
    pub file: File,
    into: Into,
    /// The defaults of the table, by column.
    defaults: Vec<(String, Value)>,
}

#[derive(Clone, Debug, PartialEq)]
enum Into {
    /// The table with this schema.
    Existing(Schema),
    New(IfExists),
}

/// What a `Load` does to its table.
#[derive(Clone, Debug)]
pub enum Loaded {
    /// Rows to add, with all columns of the table.
    Added(Table),
    Created(Table),
    Replaced(Table),
    /// Nothing, because of `IF NOT EXISTS`.
    Unchanged,
}

pub(crate) fn compile_copy(c: parser::Copy, catalog: &dyn Catalog) -> Res<Load> {
    let parser::Copy { table, pos, file } = c;
    let schema = schema_of(catalog, &table, pos)?;
    let defaults = catalog.rules(&table).map_or(vec![], |r| r.defaults.clone());
    Ok(Load { into: Into::Existing(schema.clone()), table, file, defaults })
}

pub(crate) fn compile_new(table: String, pos: usize, e: IfExists, file: File, catalog: &dyn Catalog) -> Res<Load> {
    crate::define::may_create(pos, &table, Of::Table, e, catalog)?;
    Ok(Load { table, file, into: Into::New(e), defaults: vec![] })
}

impl Load {
    /// The schema of the table that gets the rows, unless the file makes a new one.
    pub fn types(&self) -> Option<&Schema> {
        match &self.into {
            Into::Existing(s) => Some(s),
            Into::New(_) => None,
        }
    }

    fn default_of(&self, column: &str) -> &Value {
        self.defaults.iter().find(|(c, _)| c == column).map_or(&Value::Null, |(_, v)| v)
    }

    /// Whether the file has to be read at all.
    pub fn is_needed(&self, db: &Database) -> bool {
        self.into != Into::New(IfExists::Keep) || db.table(&self.table).is_none()
    }

    /// Give the content of the file the columns of the table, in their order. Columns that the file
    /// lacks get their default, or NULL. Fails if it has others, or other types.
    pub fn fit(&self, content: Table) -> Result<Table> {
        let mut content = content;
        let Some(schema) = self.types() else {
            content.encode_text(&self.table);
            content.narrow_numbers(&self.table);
            return Ok(content);
        };
        let bad = |m: String| Err(Error::Storage(m));
        for f in &content.schema().fields {
            match schema.index_of(&f.name).map(|i| &schema.fields[i]) {
                None => return bad(format!("table '{}' has no column '{}', but the file has", self.table, f.name)),
                Some(t) if (t.ty, t.meaning) != (f.ty, f.meaning) => {
                    return bad(format!("column '{}' is {} in the file and {} in the table", f.name, f.type_name(), t.type_name()));
                }
                Some(_) => {}
            }
        }
        let mut columns = Vec::new();
        for f in &schema.fields {
            columns.push(match content.schema().index_of(&f.name) {
                Some(i) => content.columns()[i].clone(),
                None => Column::same(f.ty, self.default_of(&f.name), content.rows())?,
            });
        }
        // Checks NOT NULL.
        Table::new(schema.clone(), columns)
    }

    /// What to do with the result of `fit`. Fails if the statement no longer fits the tables of `db`.
    pub fn place(&self, db: &Database, content: Table) -> Result<Loaded> {
        if matches!(self.into, Into::New(_)) {
            check_kind(db, &self.table, Of::Table)?;
        }
        let old = db.table(&self.table);
        match (&self.into, old) {
            (Into::Existing(s), Some(t)) if t.schema() == s => Ok(Loaded::Added(content)),
            (Into::Existing(_), _) => Err(Error::Validation(format!("table '{}' is gone or was changed", self.table))),
            (Into::New(_), None) => Ok(Loaded::Created(content)),
            (Into::New(IfExists::Replace), Some(_)) => {
                check_views(db, &[(self.table.clone(), Some(content.clone().into()))])?;
                Ok(Loaded::Replaced(content))
            }
            (Into::New(IfExists::Keep), Some(_)) => Ok(Loaded::Unchanged),
            (Into::New(IfExists::Fail), Some(_)) => Err(Error::Validation(format!("table '{}' exists", self.table))),
        }
    }
}
