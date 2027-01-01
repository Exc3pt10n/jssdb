//! `ALTER TABLE`. Its steps are applied to a list of columns, which then says how the new table is made from the old one.
//! Columns that keep their values are taken as they are. If one gets another type, a query reads all of them, so that the
//! rows still fit together.

use crate::compile::compile_rows;
use crate::lexer::lex;
use crate::parser::{AlterStep, clip, parse_select};
use crate::types::Type;
use crate::{Content, Failure, Res, schema_of, semantic};
use jssdb_jqir::{Catalog, Plan, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Error, Field, Schema};

/// Where the values of a column come from.
#[derive(Clone, Debug, PartialEq)]
enum Origin {
    /// The old column with this position.
    Old(usize),
    Nulls,
    /// An expression on the old table, and where it was written.
    Made(usize, String),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Alter {
    /// The table as the statement was compiled for it.
    old: Schema,
    columns: Vec<(Field, Origin)>,
    /// Yields all columns that are not `Nulls`, if the old ones do not do.
    query: Option<Plan>,
    /// A new name for the table.
    pub name: Option<String>,
    /// Drop the views that read a dropped column.
    pub cascade: bool,
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub(crate) fn compile_alter(table: &str, pos: usize, steps: Vec<(usize, AlterStep)>, catalog: &dyn Catalog) -> Res<Alter> {
    let old = schema_of(catalog, table, pos)?.clone();
    let mut a = Alter { columns: vec![], old, query: None, name: None, cascade: false };
    a.columns = a.old.fields.iter().cloned().enumerate().map(|(i, f)| (f, Origin::Old(i))).collect();
    let find = |columns: &[(Field, Origin)], name: &str| columns.iter().position(|(f, _)| f.name == name);
    for (at, step) in steps {
        let known = |columns: &[(Field, Origin)], name: &str| match find(columns, name) {
            Some(i) => Ok(i),
            None => semantic(at, format!("unknown column '{}'", clip(name))),
        };
        match step {
            AlterStep::Add { if_not_exists, name, ty, nullable } => match find(&a.columns, &name) {
                Some(_) if if_not_exists => {}
                Some(_) => return semantic(at, format!("column '{}' exists", clip(&name))),
                None => a.columns.push((Field::new(name, ty.data(), nullable).meaning(ty.meaning()), Origin::Nulls)),
            },
            AlterStep::Drop { if_exists, name, cascade } => {
                if find(&a.columns, &name).is_none() && if_exists {
                    continue;
                }
                a.columns.remove(known(&a.columns, &name)?);
                a.cascade |= cascade;
            }
            AlterStep::Rename(name, to) => {
                let i = known(&a.columns, &name)?;
                if find(&a.columns, &to).is_some() {
                    return semantic(at, format!("column '{}' exists", clip(&to)));
                }
                a.columns[i].0.name = to;
            }
            AlterStep::Type(name, ty, using) => {
                let i = known(&a.columns, &name)?;
                let (f, origin) = &mut a.columns[i];
                let same = Type::of(f.ty, f.meaning) == ty;
                (f.ty, f.meaning) = (ty.data(), ty.meaning());
                match (using, &*origin) {
                    (Some(text), _) => *origin = Origin::Made(at, format!("({text})")),
                    (None, Origin::Old(i)) if !same => *origin = Origin::Made(at, quoted(&a.old.fields[*i].name)),
                    _ => {}
                }
            }
            AlterStep::Nullable(name, yes) => {
                let i = known(&a.columns, &name)?;
                a.columns[i].0.nullable = yes;
            }
            AlterStep::RenameTable(to) => a.name = Some(to).filter(|to| to != table),
        }
    }
    if a.columns.is_empty() {
        return semantic(pos, "a table needs at least one column");
    }
    if let Some(at) = a.columns.iter().find_map(|(_, o)| if let Origin::Made(at, _) = o { Some(*at) } else { None }) {
        let mut types = Vec::new();
        let mut exprs = Vec::new();
        for (f, o) in &a.columns {
            exprs.push(match o {
                Origin::Nulls => continue,
                Origin::Old(i) => quoted(&a.old.fields[*i].name),
                Origin::Made(_, e) => e.clone(),
            });
            types.push(Type::of(f.ty, f.meaning));
        }
        let sql = format!("SELECT {} FROM {}", exprs.join(", "), quoted(table));
        // A position in that text says nothing to whoever wrote the statement.
        let there = |(_, kind, m): Failure| (at, kind, m);
        let (select, _) = lex(&sql).and_then(|t| parse_select(&sql, t, 0)).map_err(there)?;
        a.query = Some(compile_rows(at, &select, &types, catalog).map_err(there)?);
    }
    Ok(a)
}

impl Alter {
    /// Whether only the name changes, or nothing at all.
    fn keeps_columns(&self) -> bool {
        self.columns.len() == self.old.fields.len()
            && self.columns.iter().zip(&self.old.fields).enumerate().all(|(i, ((f, o), old))| f == old && *o == Origin::Old(i))
    }

    pub fn does_nothing(&self) -> bool {
        self.name.is_none() && self.keeps_columns()
    }

    /// Whether the new values depend on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        self.query.iter().any(|p| p.tables.iter().any(|(t, _)| t == name))
    }

    /// The table `name` as it is afterwards.
    pub fn apply<E: From<Error>, R: Into<Content>>(
        &self,
        name: &str,
        db: &Database,
        run: impl FnOnce(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Table, E> {
        let table = db.table(name).filter(|t| *t.schema() == self.old);
        let table = table.ok_or_else(|| Error::Refused(format!("table '{name}' is gone or was changed")))?;
        if self.keeps_columns() {
            return Ok(table.clone());
        }
        let made = match &self.query {
            Some(plan) => {
                let plan = validate(plan.clone(), db)?;
                let made = match run(&plan, db)?.into() {
                    Content::Columns(t) => t,
                    Content::Rows(rows) => Table::from_rows(plan.output_schema().fields.clone(), &rows)?,
                };
                if made.rows() != table.rows() {
                    return Err(Error::Refused("the expression behind USING must yield one value for each row".into()).into());
                }
                Some(made)
            }
            None => None,
        };
        let mut next = 0..;
        let mut columns = Vec::new();
        for (f, origin) in &self.columns {
            columns.push(match (origin, &made) {
                (Origin::Nulls, _) => Column::nulls(f.ty, table.rows())?,
                (_, Some(made)) => made.columns()[next.next().expect("endless")].clone(),
                (Origin::Old(i), None) => table.columns()[*i].clone(),
                (Origin::Made(..), None) => unreachable!("there is a query then"),
            });
        }
        let schema = Schema::new(self.columns.iter().map(|(f, _)| f.clone()).collect());
        let mut new = Table::new(schema, columns).map_err(|e| match e {
            // That is what the rows are like, and no fault of the storage.
            Error::Storage(m) if m.starts_with("NULL in") => Error::Refused(m),
            e => e,
        })?;
        if made.is_some() {
            new.encode_text(name);
            new.narrow_numbers(name);
        }
        Ok(new)
    }
}
