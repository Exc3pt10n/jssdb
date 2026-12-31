//! `DELETE` and `UPDATE`. Both become a query that finds the rows by their number and
//! computes their new values, so conditions and expressions mean the same as in `SELECT`.

use crate::compile::compile;
use crate::parser::{Ast, Edit, Input, Item, Join, Kind, Select, Source, clip, for_each_column};
use crate::types::Type;
use crate::{Query, Res, semantic, unsupported};
use jssdb_jqir::{Catalog, Plan, ValidatedPlan, validate};
use jssdb_storage::{Column, ColumnData, Database, Table};
use jssdb_types::{DataType, Error, Field, Schema, Value};
use std::collections::BTreeSet;
use std::ops::Range;

/// Rows searched at once. What a statement needs besides its result depends on this and
/// not on the size of the table.
const PIECE: usize = 1 << 20;

/// A compiled `DELETE` or `UPDATE` of one table.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub table: String,
    /// The columns that get new values. Empty for `DELETE`.
    pub columns: Vec<usize>,
    /// The query's input: these columns, then one with row numbers.
    reads: Vec<usize>,
    numbers: String,
    /// Of the whole table.
    schema: Schema,
    /// Yields the number of each row to change, then the new values of `columns`.
    plan: Plan,
}

/// The effect of a `Change`: rows to take out and rows to add instead.
#[derive(Clone, Debug)]
pub struct Replacement {
    /// Ascending ranges that are not empty, do not overlap and do not touch.
    pub removed: Vec<Range<usize>>,
    pub added: Table,
}

impl Replacement {
    /// Number of rows deleted or changed.
    pub fn rows(&self) -> usize {
        self.removed.iter().map(Range::len).sum()
    }
}

/// A catalog with one table.
pub(crate) struct One<'a>(pub &'a str, pub Schema);

impl Catalog for One<'_> {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        (name == self.0).then_some(&self.1)
    }
}

pub(crate) fn compile_change(sql: &str, edit: Edit, catalog: &dyn Catalog) -> Res<Change> {
    let Edit { table, alias, pos, set, filter } = edit;
    let Some(schema) = catalog.table_schema(&table) else {
        return semantic(pos, format!("unknown table '{}'", clip(&table)));
    };
    let fields = &schema.fields;
    let mut numbers = "row number".to_string();
    while sql.contains(&numbers) || fields.iter().any(|f| f.name == numbers) {
        numbers.push('+');
    }
    let mut used = BTreeSet::new();
    for a in set.iter().map(|(_, _, a)| a).chain(&filter) {
        // The query sees the table in pieces, and no other table.
        if a.has_subquery {
            return unsupported(a.pos, "subqueries in DELETE and UPDATE");
        }
        if a.has_window {
            return semantic(a.pos, "window functions are not allowed in DELETE and UPDATE");
        }
        for_each_column(a, &mut |_, name| {
            used.insert(name.to_string());
        });
    }
    let reads: Vec<usize> = (0..fields.len()).filter(|i| used.contains(&fields[*i].name)).collect();
    let mut input: Vec<Field> = reads.iter().map(|i| fields[*i].clone()).collect();
    input.push(Field::new(&numbers, DataType::Int64, false));

    let item = |ast, name: &str| Item::Expr { ast, alias: None, name: name.into() };
    let number = Ast::leaf(pos, Kind::Column { table: None, name: numbers.clone() });
    let mut items = vec![item(number, &numbers)];
    let mut columns = Vec::new();
    for (at, name, value) in set {
        let Some(i) = schema.index_of(&name) else {
            return semantic(at, format!("unknown column '{}'", clip(&name)));
        };
        if columns.contains(&i) {
            return semantic(at, format!("column '{}' is set twice", clip(&name)));
        }
        if value.has_aggregate {
            return semantic(value.pos, "aggregates are not allowed in SET");
        }
        columns.push(i);
        items.push(item(value.stored(Type::of(fields[i].ty, fields[i].meaning)), &name));
    }
    let from = vec![Source {
        input: Input::Table(table.clone()),
        name: Some(alias.unwrap_or_else(|| table.clone())),
        columns: vec![],
        pos,
        on: None,
        join: Join::Inner,
    }];
    let (group, having, order, limit, offset) = (vec![], None, vec![], None, 0);
    let select = Select { distinct: false, items, from, filter, group, having, order, limit, offset };
    let Query { plan, .. } = compile(&select, &One(&table, Schema::new(input)))?;
    Ok(Change { table, columns, reads, numbers, schema: schema.clone(), plan })
}

impl Change {
    /// Find the rows to change and their new values. `run` executes a plan on a database, one
    /// piece of the table at a time, and returns the rows of the result in any order.
    /// Fails if the new values break a rule of the table, such as NOT NULL.
    pub fn prepare<E: From<Error>>(
        &self,
        table: &Table,
        mut run: impl FnMut(&ValidatedPlan, &Database) -> Result<Vec<Vec<Value>>, E>,
    ) -> Result<Replacement, E> {
        if *table.schema() != self.schema {
            return Err(Error::Validation(format!("table '{}' was changed", self.table)).into());
        }
        table.load_columns(&self.reads)?;
        let mut removed: Vec<Range<usize>> = Vec::new();
        let mut added = table.select(&[])?;
        // Counted from the start of a piece, so that all pieces share them.
        let numbers = (0..table.rows().min(PIECE) as i64).collect();
        let numbers = Column::from_parts(ColumnData::Int64(numbers), None, table.rows().min(PIECE))?;
        for from in (0..table.rows()).step_by(PIECE) {
            let piece = from..table.rows().min(from + PIECE);
            let mut fields = Vec::new();
            let mut columns = Vec::new();
            for i in &self.reads {
                fields.push(table.schema().fields[*i].clone());
                columns.push(table.columns()[*i].slice(piece.clone())?);
            }
            fields.push(Field::new(&self.numbers, DataType::Int64, false));
            columns.push(numbers.slice(0..piece.len())?);
            let mut db = Database::default();
            db.insert(&self.table, Table::new(Schema::new(fields), columns)?);
            let mut rows = run(&validate(self.plan.clone(), &db)?, &db)?;
            drop(db);

            let number = |r: &Vec<Value>| if let Some(Value::Int64(n)) = r.first() { from + *n as usize } else { usize::MAX };
            rows.sort_unstable_by_key(number);
            let mut found: Vec<Range<usize>> = Vec::new();
            for n in rows.iter().map(number) {
                match found.last_mut() {
                    Some(l) if l.end == n => l.end += 1,
                    _ => found.push(n..n.saturating_add(1)),
                }
            }
            if !self.columns.is_empty() {
                let old = table.select(&found)?;
                let mut columns = old.columns().to_vec();
                for (i, c) in self.columns.iter().enumerate() {
                    let values = rows.iter_mut().map(|r| std::mem::replace(&mut r[i + 1], Value::Null));
                    columns[*c] = Column::from_values(table.schema().fields[*c].ty, values)?;
                }
                added.append(&Table::new(table.schema().clone(), columns)?)?;
            }
            // A range may go on in the next piece.
            if let (Some(l), Some(f)) = (removed.last_mut(), found.first())
                && l.end == f.start
            {
                l.end = f.end;
                found.remove(0);
            }
            removed.append(&mut found);
        }
        table.check_remove(&removed)?;
        Ok(Replacement { removed, added })
    }
}
