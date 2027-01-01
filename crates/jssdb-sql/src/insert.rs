//! `INSERT`. The new rows are computed completely before any of them is stored, so the query may
//! read the table itself.

use crate::change::{One, rows_with};
use crate::compile::{compile_rows, compile_values};
use crate::parser::{self, Ast, InsertFrom, Kind, clip};
use crate::rules::default_value;
use crate::types::Type;
use crate::{Content, Res, schema_of, semantic};
use jssdb_jqir::{Catalog, Expr, Node, Plan, ValidatedPlan, build, validate};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Error, Field, Schema, Value};

/// Values computed by one plan: at most this many, and nodes of about this number.
const PLAN_VALUES: usize = 256;
const PLAN_NODES: usize = 4096;
/// Name of the table with one row from which values are computed.
const ONE: &str = "one";

/// A compiled `INSERT`.
#[derive(Clone, Debug, PartialEq)]
pub struct Insert {
    pub table: String,
    schema: Schema,
    /// The columns that get a value. The others get their default.
    columns: Vec<usize>,
    from: From,
}

#[derive(Clone, Debug, PartialEq)]
enum From {
    /// Yields `columns` and possibly more columns behind them.
    Query(Plan),
    /// Rows of `columns`.
    Values(Constants),
}

/// Rows of values that need no table.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Constants {
    rows: Vec<Vec<Value>>,
    /// Each yields one row, with the values for these rows and columns.
    plans: Vec<(Plan, Vec<(usize, usize)>)>,
}

fn one_row() -> Vec<Field> {
    vec![Field::new("x", DataType::Int64, false)]
}

/// Where the columns are that get a value. Each of the others must have a default or allow NULL.
pub(crate) fn named_columns(catalog: &dyn Catalog, table: &str, pos: usize, names: Option<&[(usize, String)]>, schema: &Schema) -> Res<Vec<usize>> {
    let Some(names) = names else { return Ok((0..schema.fields.len()).collect()) };
    let mut columns = Vec::new();
    for (at, name) in names {
        match schema.index_of(name) {
            None => return semantic(*at, format!("unknown column '{}'", clip(name))),
            Some(i) if columns.contains(&i) => return semantic(*at, format!("column '{}' is named twice", clip(name))),
            Some(i) => columns.push(i),
        }
    }
    let missing = |i: usize, f: &Field| !f.nullable && !columns.contains(&i) && default_value(catalog, table, &f.name).is_null();
    if let Some((_, f)) = schema.fields.iter().enumerate().find(|(i, f)| missing(*i, f)) {
        return semantic(pos, format!("column '{}' needs a value, since it cannot be NULL", clip(&f.name)));
    }
    Ok(columns)
}

pub(crate) fn compile_insert(insert: parser::Insert, catalog: &dyn Catalog) -> Res<Insert> {
    let parser::Insert { table, pos, columns: names, from } = insert;
    let schema = schema_of(catalog, &table, pos)?;
    let columns = named_columns(catalog, &table, pos, names.as_deref(), schema)?;
    let types: Vec<_> = columns.iter().map(|i| Type::of(schema.fields[*i].ty, schema.fields[*i].meaning)).collect();
    let from = match from {
        InsertFrom::Select(at, s) => From::Query(compile_rows(at, &s, &types, catalog)?),
        InsertFrom::Values(mut rows) => {
            let mut defaults = Vec::new();
            for (r, (_, row)) in rows.iter_mut().enumerate() {
                for (c, a) in row.iter_mut().enumerate().filter(|(_, a)| matches!(a.kind, Kind::Default)) {
                    *a = Ast::leaf(a.pos, Kind::Literal(Value::Null));
                    defaults.push((r, c));
                }
            }
            let mut rows = compile_values(&rows, &types, catalog)?;
            for (r, c) in defaults {
                let f = &schema.fields[columns[c]];
                rows[r][c] = (Expr::Literal(f.ty, default_value(catalog, &table, &f.name)), 1);
            }
            From::Values(Constants::new(rows))
        }
    };
    Ok(Insert { table, schema: schema.clone(), columns, from })
}

impl Constants {
    /// Take literals as they are and collect everything else in plans. The numbers are the sizes of the expressions.
    pub fn new(rows: Vec<Vec<(Expr, usize)>>) -> Constants {
        let mut plans = Vec::new();
        let (mut exprs, mut places, mut nodes) = (Vec::new(), Vec::new(), 0);
        let catalog = One(ONE, Schema::new(one_row()));
        let plan = |exprs: Vec<Expr>| {
            let exprs = exprs.into_iter().enumerate().map(|(i, e)| (format!("v{i}"), e)).collect();
            Node::Project { exprs, input: build::scan(ONE, &[0]).into() }.into_plan(&catalog)
        };
        let mut known = Vec::with_capacity(rows.len());
        for (r, row) in rows.into_iter().enumerate() {
            let mut values = Vec::with_capacity(row.len());
            for (c, (e, size)) in row.into_iter().enumerate() {
                values.push(match e {
                    Expr::Literal(_, v) => v,
                    e => {
                        if !exprs.is_empty() && (exprs.len() == PLAN_VALUES || nodes + size > PLAN_NODES) {
                            plans.push((plan(std::mem::take(&mut exprs)), std::mem::take(&mut places)));
                            nodes = 0;
                        }
                        exprs.push(e);
                        places.push((r, c));
                        nodes += size;
                        Value::Null
                    }
                });
            }
            known.push(values);
        }
        if !exprs.is_empty() {
            plans.push((plan(exprs), places));
        }
        Constants { rows: known, plans }
    }

    pub fn compute<E: std::convert::From<Error>, R: Into<Content>>(
        &self,
        mut run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Vec<Vec<Value>>, E> {
        let mut rows = self.rows.clone();
        let mut one = Database::default();
        one.insert(ONE, Table::from_rows(one_row(), &[vec![Value::Int64(0)]])?);
        for (plan, places) in &self.plans {
            let values = run(&validate(plan.clone(), &one)?, &one)?.into().into_rows()?.pop().unwrap_or_default();
            places.iter().zip(values).for_each(|((r, c), v)| rows[*r][*c] = v);
        }
        Ok(rows)
    }
}

impl Insert {
    /// Whether the rows depend on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        matches!(&self.from, From::Query(p) if p.tables.iter().any(|(t, _)| t == name))
    }

    /// Compute the rows to add, with all columns of the table. `run` executes a plan on a
    /// database and returns the rows of the result. Fails if a row breaks a rule of the
    /// table, such as NOT NULL.
    pub fn prepare<E: std::convert::From<Error>, R: Into<Content>>(
        &self,
        db: &Database,
        mut run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Table, E> {
        let schema = db.table_schema(&self.table).filter(|s| **s == self.schema);
        let schema = schema.ok_or_else(|| Error::Validation(format!("table '{}' is gone or was changed", self.table)))?;
        let rows = match &self.from {
            From::Query(plan) => match run(&validate(plan.clone(), db)?, db)?.into() {
                Content::Rows(rows) => rows,
                Content::Columns(t) => {
                    let one = |(i, f): (usize, &Field)| match self.columns.iter().position(|c| *c == i) {
                        Some(from) => Ok(t.columns()[from].clone()),
                        None => Column::same(f.ty, &default_value(db, &self.table, &f.name), t.rows()),
                    };
                    let columns = schema.fields.iter().enumerate().map(one).collect::<Result<_, _>>()?;
                    return Ok(Table::new(schema.clone(), columns)?);
                }
            },
            From::Values(c) => c.compute(run)?,
        };
        Ok(rows_with(db, &self.table, schema, &self.columns, rows)?)
    }
}
