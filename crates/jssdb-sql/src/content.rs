//! What a query yields for a table.

use jssdb_storage::{Column, Table};
use jssdb_types::Value;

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
    pub fn into_rows(self) -> jssdb_types::Result<Vec<Vec<Value>>> {
        match self {
            Content::Rows(rows) => Ok(rows),
            Content::Columns(t) => {
                t.load()?;
                Ok((0..t.rows()).map(|r| t.columns().iter().map(|c: &Column| c.get(r)).collect()).collect())
            }
        }
    }
}
