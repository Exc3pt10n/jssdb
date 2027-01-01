//! `ALTER TABLE`. Its steps are applied to a list of columns, which then says how the new table is made from the old one.
//! Columns that keep their values are taken as they are. If one gets another type, a query reads all of them, so that the
//! rows still fit together.

use crate::compile::compile_rows;
use crate::insert::Constants;
use crate::lexer::lex;
use crate::parser::{AlterStep, Ast, ColumnDef, Constraint, clip, parse_select};
use crate::rules::{add_constraints, check_columns, compile_checks, compile_defaults, rename_in_check};
use crate::types::Type;
use crate::{Content, Failure, Res, schema_of, semantic};
use jssdb_jqir::{Catalog, Plan, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Object, Table};
use jssdb_types::{Error, Field, Rules, Schema, Value};

/// Where the values of a column come from.
#[derive(Clone, Debug, PartialEq)]
enum Origin {
    /// The old column with this position.
    Old(usize),
    /// Every row gets the default that the column was added with.
    New(Option<Default>),
    /// An expression on the old table, and where it was written.
    Made(usize, String),
}

#[derive(Clone, Debug, PartialEq)]
enum Default {
    Known(Value),
    /// The position in `Alter::defaults`.
    Given(usize),
}

#[derive(Clone, Debug, PartialEq)]
struct NewColumn {
    field: Field,
    origin: Origin,
    default: Option<Default>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Alter {
    /// The table as the statement was compiled for it.
    old: Schema,
    old_rules: Rules,
    columns: Vec<NewColumn>,
    /// One value each.
    defaults: Vec<Constants>,
    /// Without the defaults.
    rules: Rules,
    /// Constraints that no row was checked for.
    added: Vec<String>,
    /// Old and new names of columns, one change after the other.
    renamed: Vec<(String, String)>,
    /// Yields all columns that are not `New`, if the old ones do not do.
    query: Option<Plan>,
    /// A new name for the table.
    pub name: Option<String>,
    /// Drop the views and foreign keys that need something dropped.
    pub cascade: bool,
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Applies the steps.
struct Steps<'a> {
    table: &'a str,
    catalog: &'a dyn Catalog,
    a: Alter,
}

impl Steps<'_> {
    fn find(&self, name: &str) -> Option<usize> {
        self.a.columns.iter().position(|c| c.field.name == name)
    }

    fn known(&self, at: usize, name: &str) -> Res<usize> {
        match self.find(name) {
            Some(i) => Ok(i),
            None => semantic(at, format!("unknown column '{}'", clip(name))),
        }
    }

    fn type_of(&self, i: usize) -> Type {
        let f = &self.a.columns[i].field;
        Type::of(f.ty, f.meaning)
    }

    fn default(&mut self, i: usize, value: Option<Ast>) -> Res<()> {
        self.a.columns[i].default = match value {
            Some(v) => {
                let value = compile_defaults(vec![(v, self.type_of(i))], self.catalog)?;
                self.a.defaults.push(value);
                Some(Default::Given(self.a.defaults.len() - 1))
            }
            None => None,
        };
        Ok(())
    }

    fn constraints(&mut self, all: Vec<Constraint>) -> Res<()> {
        let mut fields: Vec<_> = self.a.columns.iter().map(|c| c.field.clone()).collect();
        let added = add_constraints(self.table, &mut fields, &mut self.a.rules, all, self.catalog)?;
        self.a.columns.iter_mut().zip(fields).for_each(|(c, f)| c.field = f);
        self.a.added.extend(added);
        Ok(())
    }

    fn add(&mut self, at: usize, c: ColumnDef) -> Res<()> {
        let ColumnDef { name, ty, nullable, default, constraints, .. } = c;
        if self.find(&name).is_some() {
            return semantic(at, format!("column '{}' exists", clip(&name)));
        }
        let field = Field::new(name, ty.data(), nullable).meaning(ty.meaning());
        self.a.columns.push(NewColumn { field, origin: Origin::New(None), default: None });
        let i = self.a.columns.len() - 1;
        self.default(i, default)?;
        self.a.columns[i].origin = Origin::New(self.a.columns[i].default.clone());
        self.constraints(constraints)
    }

    /// Take constraints away, and with them the foreign keys of this table that need them.
    fn remove(&mut self, at: usize, cascade: bool, what: &str, names: &[String]) -> Res<()> {
        let r = &mut self.a.rules;
        r.checks.retain(|c| !names.contains(&c.name));
        r.keys.retain(|k| !names.contains(&k.name));
        r.foreign.retain(|f| !names.contains(&f.name));
        let (table, keys) = (self.table, &r.keys);
        let lost = |f: &jssdb_types::Foreign| f.table == table && !keys.iter().any(|k| k.columns.len() == f.to.len() && k.columns.iter().all(|c| f.to.contains(c)));
        if let Some(f) = r.foreign.iter().find(|f| lost(f)).filter(|_| !cascade) {
            return semantic(at, format!("the foreign key '{}' needs {what}; write CASCADE to drop both", clip(&f.name)));
        }
        r.foreign.retain(|f| !lost(f));
        Ok(())
    }

    fn step(&mut self, at: usize, step: AlterStep) -> Res<()> {
        match step {
            AlterStep::Add { if_not_exists: true, column } if self.find(&column.name).is_some() => {}
            AlterStep::Add { column, .. } => self.add(at, column)?,
            AlterStep::Drop { if_exists: true, name, .. } if self.find(&name).is_none() => {}
            AlterStep::Drop { name, cascade, .. } => {
                let i = self.known(at, &name)?;
                let r = &self.a.rules;
                let checks = r.checks.iter().filter(|c| check_columns(&c.sql).contains(&name)).map(|c| &c.name);
                let keys = r.keys.iter().filter(|k| k.columns.contains(&name)).map(|k| &k.name);
                let foreign = r.foreign.iter().filter(|f| f.columns.contains(&name)).map(|f| &f.name);
                let users: Vec<String> = checks.chain(keys).chain(foreign).cloned().collect();
                if let Some(c) = users.first().filter(|_| !cascade) {
                    return semantic(at, format!("the constraint '{}' needs column '{}'; write CASCADE to drop both", clip(c), clip(&name)));
                }
                self.a.columns.remove(i);
                self.a.cascade |= cascade;
                self.remove(at, cascade, "this column", &users)?;
            }
            AlterStep::Rename(name, to) => {
                let i = self.known(at, &name)?;
                if self.find(&to).is_some() {
                    return semantic(at, format!("column '{}' exists", clip(&to)));
                }
                self.a.columns[i].field.name = to.clone();
                let r = &mut self.a.rules;
                r.checks.iter_mut().for_each(|c| c.sql = rename_in_check(&c.sql, &name, &to));
                let own = self.table;
                let lists = r.keys.iter_mut().map(|k| &mut k.columns);
                let lists = lists.chain(r.foreign.iter_mut().flat_map(|f| [Some(&mut f.columns), (f.table == own).then_some(&mut f.to)]).flatten());
                lists.flatten().filter(|c| **c == name).for_each(|c| *c = to.clone());
                self.a.renamed.push((name, to));
            }
            AlterStep::Type(name, ty, using) => {
                let i = self.known(at, &name)?;
                let same = self.type_of(i) == ty;
                if !same && self.a.columns[i].default.is_some() {
                    return semantic(at, format!("column '{}' has a default of the old type; drop that first", clip(&name)));
                }
                if !same && let Some(f) = self.a.rules.foreign.iter().find(|f| f.columns.contains(&name) || f.table == self.table && f.to.contains(&name)) {
                    return semantic(at, format!("the foreign key '{}' needs column '{}' as it is; drop that first", clip(&f.name), clip(&name)));
                }
                if let Some(k) = self.a.rules.keys.iter().find(|k| k.columns.contains(&name)).filter(|_| ty == Type::Float64) {
                    return semantic(at, format!("the key '{}' cannot have a column of type DOUBLE", clip(&k.name)));
                }
                let NewColumn { field: f, origin, .. } = &mut self.a.columns[i];
                (f.ty, f.meaning) = (ty.data(), ty.meaning());
                match (using, &*origin) {
                    (Some(text), _) => *origin = Origin::Made(at, format!("({text})")),
                    (None, Origin::Old(i)) if !same => *origin = Origin::Made(at, quoted(&self.a.old.fields[*i].name)),
                    _ => {}
                }
            }
            AlterStep::Nullable(name, yes) => {
                let i = self.known(at, &name)?;
                if yes && self.a.rules.keys.iter().any(|k| k.primary && k.columns.contains(&name)) {
                    return semantic(at, format!("column '{}' is part of the primary key", clip(&name)));
                }
                self.a.columns[i].field.nullable = yes;
            }
            AlterStep::Default(name, value) => {
                let i = self.known(at, &name)?;
                self.default(i, value)?;
            }
            AlterStep::AddConstraint(c) => self.constraints(vec![c])?,
            AlterStep::DropConstraint { if_exists, name, cascade } => {
                if !self.a.rules.names().any(|n| n == name) {
                    return if if_exists { Ok(()) } else { semantic(at, format!("unknown constraint '{}'", clip(&name))) };
                }
                self.a.cascade |= cascade;
                self.remove(at, cascade, "this constraint", &[name])?;
            }
            AlterStep::RenameTable(to) => self.a.name = Some(to).filter(|to| to != self.table),
        }
        Ok(())
    }
}

pub(crate) fn compile_alter(table: &str, pos: usize, steps: Vec<(usize, AlterStep)>, catalog: &dyn Catalog) -> Res<Alter> {
    let old = schema_of(catalog, table, pos)?.clone();
    let old_rules = catalog.rules(table).cloned().unwrap_or_default();
    let known = |f: &Field| old_rules.default_of(&f.name).cloned().map(Default::Known);
    let columns = old.fields.iter().enumerate();
    let columns = columns.map(|(i, f)| NewColumn { field: f.clone(), origin: Origin::Old(i), default: known(f) }).collect();
    let rules = Rules { defaults: vec![], ..old_rules.clone() };
    let (defaults, added, renamed) = (vec![], vec![], vec![]);
    let a = Alter { old, old_rules, columns, defaults, rules, added, renamed, query: None, name: None, cascade: false };
    let mut s = Steps { table, catalog, a };
    for (at, step) in steps {
        s.step(at, step)?;
    }
    let mut a = s.a;
    if let Some(to) = &a.name {
        a.rules.foreign.iter_mut().filter(|f| f.table == table).for_each(|f| f.table = to.clone());
    }
    if a.columns.is_empty() {
        return semantic(pos, "a table needs at least one column");
    }
    if !a.renamed.is_empty() {
        let fields: Vec<Field> = a.columns.iter().map(|c| c.field.clone()).collect();
        compile_checks(&a.rules.checks, &fields, pos)?;
    }
    if let Some(at) = a.columns.iter().find_map(|c| if let Origin::Made(at, _) = &c.origin { Some(*at) } else { None }) {
        let mut types = Vec::new();
        let mut exprs = Vec::new();
        for c in &a.columns {
            exprs.push(match &c.origin {
                Origin::New(_) => continue,
                Origin::Old(i) => quoted(&a.old.fields[*i].name),
                Origin::Made(_, e) => e.clone(),
            });
            types.push(Type::of(c.field.ty, c.field.meaning));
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
    /// Whether the columns are the old ones, whatever they get by default.
    fn keeps_columns(&self) -> bool {
        let same = |(i, (c, old)): (usize, (&NewColumn, &Field))| c.field == *old && c.origin == Origin::Old(i);
        self.columns.len() == self.old.fields.len() && self.columns.iter().zip(&self.old.fields).enumerate().all(same)
    }

    pub fn does_nothing(&self) -> bool {
        let old = |c: &NewColumn| self.old_rules.default_of(&c.field.name).cloned().map(Default::Known) == c.default;
        let rules = Rules { defaults: vec![], ..self.old_rules.clone() };
        self.name.is_none() && self.keeps_columns() && self.rules == rules && self.columns.iter().all(old)
    }

    /// Whether the new values depend on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        self.query.iter().any(|p| p.tables.iter().any(|(t, _)| t == name))
    }

    /// Whether the rows were not checked for this constraint.
    pub fn is_open(&self, constraint: &str) -> bool {
        self.query.is_some() || self.added.iter().any(|c| c == constraint)
    }

    /// Whether keys can have other values than before.
    pub fn changes_values(&self) -> bool {
        self.query.is_some()
    }

    /// The tables whose foreign keys name what has got another name now.
    pub fn followers(&self, name: &str, db: &Database) -> Vec<(String, Option<Object>)> {
        let mut all = Vec::new();
        for (child, t) in db.tables().filter(|(n, _)| *n != name) {
            let Some(rules) = t.rules().filter(|r| r.foreign.iter().any(|f| f.table == name)) else { continue };
            let mut rules = Rules::clone(rules);
            for f in rules.foreign.iter_mut().filter(|f| f.table == name) {
                for (old, new) in &self.renamed {
                    f.to.iter_mut().filter(|c| *c == old).for_each(|c| *c = new.clone());
                }
                f.table = self.name.as_deref().unwrap_or(name).into();
            }
            if rules != **t.rules().expect("just seen") {
                all.push((child.to_string(), Some(t.clone().with_rules(rules).into())));
            }
        }
        all
    }

    /// The table `name` as it is afterwards, with its rules, which are not checked yet.
    pub fn apply<E: From<Error>, R: Into<Content>>(
        &self,
        name: &str,
        db: &Database,
        run: &mut impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Table, E> {
        let table = db.table(name).filter(|t| *t.schema() == self.old && t.rules().map_or(self.old_rules.is_empty(), |r| **r == self.old_rules));
        let table = table.ok_or_else(|| Error::Refused(format!("table '{name}' is gone or was changed")))?;
        let mut given = Vec::new();
        for d in &self.defaults {
            given.push(d.compute(&mut *run)?.into_iter().flatten().next().unwrap_or(Value::Null));
        }
        let value = |d: &Option<Default>| match d {
            None => Value::Null,
            Some(Default::Known(v)) => v.clone(),
            Some(Default::Given(i)) => given[*i].clone(),
        };
        let defaults = self.columns.iter().map(|c| (c.field.name.clone(), value(&c.default))).filter(|(_, v)| !v.is_null()).collect();
        let rules = Rules { defaults, ..self.rules.clone() };
        if self.keeps_columns() {
            return Ok(table.clone().with_rules(rules));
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
        for c in &self.columns {
            columns.push(match (&c.origin, &made) {
                (Origin::New(d), _) => Column::same(c.field.ty, &value(d), table.rows())?,
                (_, Some(made)) => made.columns()[next.next().expect("endless")].clone(),
                (Origin::Old(i), None) => table.columns()[*i].clone(),
                (Origin::Made(..), None) => unreachable!("there is a query then"),
            });
        }
        let schema = Schema::new(self.columns.iter().map(|c| c.field.clone()).collect());
        let mut new = Table::new(schema, columns).map_err(|e| match e {
            // That is what the rows are like, and no fault of the storage.
            Error::Storage(m) if m.starts_with("NULL in") => Error::Refused(m),
            e => e,
        })?;
        if made.is_some() {
            new.encode_text(name);
            new.narrow_numbers(name);
        }
        Ok(new.with_rules(rules))
    }
}
