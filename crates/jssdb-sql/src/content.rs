//! What a query yields for a table.

use jssdb_storage::{Column, Table};
use jssdb_types::{Result, Schema, Value};

/// The rows of a result in their order.
#[derive(Clone, Debug)]
pub enum Content {
    Rows(Vec<Vec<Value>>),
    /// For those that are too many for `Rows`. The table need not be in memory.
    Columns(Table),
}

impl From<Vec<Vec<Value>>> for Content {
    fn from(rows: Vec<Vec<Value>>) -> Content {
        Content::Rows(rows)
    }
}

impl Content {
    /// `schema` is that of the result.
    pub fn into_table(self, schema: &Schema) -> Result<Table> {
        match self {
            Content::Rows(rows) => Table::from_rows(schema.fields.clone(), &rows),
            Content::Columns(t) => Ok(t),
        }
    }
    pub fn into_rows(self) -> Result<Vec<Vec<Value>>> {
        match self {
            Content::Rows(rows) => Ok(rows),
            Content::Columns(t) => {
                t.load()?;
                Ok((0..t.rows()).map(|r| t.columns().iter().map(|c: &Column| c.get(r)).collect()).collect())
            }
        }
    }
}
