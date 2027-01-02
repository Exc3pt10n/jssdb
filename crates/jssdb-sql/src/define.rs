//! `CREATE`, `DROP` and `ALTER` of tables and views. The content of a new table is computed completely before anything
//! is stored, so a table can be replaced by the result of a query that reads it.
//!
//! A view is kept as text and compiled wherever it is used. No statement may take away what a view needs, but
//! programs that change the tables in another way can. Such a view is an error once a query reads it.

use crate::alter::{Alter, compile_alter};
use crate::compile::{compile, compile_all};
use crate::lexer::lex;
use crate::insert::Constants;
use crate::rules::{add_constraints, broken_references, check_table, compile_defaults};
use crate::types::Type;
use crate::parser::{self, Action, Content as Source, IfExists, Of, clip, parse_select};
use crate::{Content, Failure, Query, Res, SqlError, semantic};
use jssdb_jqir::{Catalog, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Object, Table};
use jssdb_types::{Error, Field, Rules, Schema, Value, View};

/// A compiled `CREATE`, `DROP` or `ALTER`.
#[derive(Clone, Debug, PartialEq)]
pub struct Define {
    /// Of a table or view.
    pub name: String,
    action: Plan,
}

#[derive(Clone, Debug, PartialEq)]
enum Plan {
    Drop { kind: Of, if_exists: bool, cascade: bool },
    /// The rules have no defaults yet. Those of the named columns are behind them.
    Empty(IfExists, Schema, Rules, Vec<String>, Constants),
    Query(IfExists, Query),
    View(IfExists, View),
    /// Nothing if there is no such table and that does not matter.
    Alter(Option<Box<Alter>>),
}

/// What a `Define` does.
#[derive(Clone, Debug)]
pub enum Defined {
    /// Nothing, because of `IF EXISTS` or `IF NOT EXISTS`.
    Unchanged,
    /// The table or view, and because of `CASCADE` these views. The tables behind them lose a foreign key.
    Dropped(Vec<String>, Switches),
    /// Nothing has the name yet.
    Created(Object),
    Replaced(Object),
    /// The table as it is now, its new name if it has one, and the views that are dropped with its columns. The tables behind
    /// them have foreign keys that must name it in another way, or are dropped.
    Altered(Object, Option<String>, Vec<String>, Switches),
}

/// What is to get new content, or to be dropped.
pub type Switches = Vec<(String, Option<Object>)>;

/// A database and a few changes of it.
struct Changed<'a> {
    db: &'a Database,
    switches: &'a [(String, Option<Object>)],
}

impl Changed<'_> {
    fn object(&self, name: &str) -> Option<Option<&Object>> {
        self.switches.iter().find(|(n, _)| n == name).map(|(_, o)| o.as_ref())
    }
}

impl Catalog for Changed<'_> {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        match self.object(name) {
            Some(Some(Object::Table(t))) => Some(t.schema()),
            Some(_) => None,
            None => self.db.table_schema(name),
        }
    }
    fn view(&self, name: &str) -> Option<&View> {
        match self.object(name) {
            Some(Some(Object::View(v))) => Some(v),
            Some(_) => None,
            None => self.db.view(name),
        }
    }
}

/// The first view that works now, or is new, and does not work after `switches`, and why.
fn broken_view(db: &Database, switches: &[(String, Option<Object>)]) -> Option<(String, String)> {
    let after = Changed { db, switches };
    let new = switches.iter().filter(|(_, o)| matches!(o, Some(Object::View(_)))).map(|(n, _)| n.as_str());
    let old = db.views().map(|(n, _)| n).filter(|n| after.object(n).is_none());
    old.chain(new).find_map(|name| {
        let (_, _, why) = compile_all(name, &after).err()?;
        // One that is of no use already is in nobody's way.
        (db.view(name).is_none() || compile_all(name, db).is_ok()).then(|| (name.to_string(), why))
    })
}

fn after(db: &Database, switches: &[(String, Option<Object>)]) -> Database {
    let mut after = db.clone();
    switches.iter().for_each(|(n, o)| after.put(n, o.clone()));
    after
}

/// Fails if a view would no longer work after `switches`, or a foreign key would lack the key that it refers to.
pub fn check_views(db: &Database, switches: &[(String, Option<Object>)]) -> Result<(), Error> {
    match broken_view(db, switches) {
        // The message names the view.
        Some((_, why)) => Err(Error::Refused(format!("that would break a view: {why}"))),
        None => match broken_references(db, &after(db, switches)).first() {
            Some((table, key)) => Err(Error::Refused(format!("that would break the foreign key '{key}' of table '{table}'"))),
            None => Ok(()),
        },
    }
}

/// The columns of a view. Fails if it does not work.
pub fn view_fields(name: &str, catalog: &dyn Catalog) -> Result<Vec<Field>, SqlError> {
    let q = compile_all(name, catalog).map_err(|(at, kind, m)| SqlError::new("", at, kind, m))?;
    let plan = validate(q.plan.clone(), catalog).map_err(|e| SqlError::new("", 0, crate::ErrorKind::Semantic, e.to_string()))?;
    let mut schema = plan.output_schema().clone();
    q.strip_hidden(&mut schema, &mut []);
    Ok(schema.fields)
}

fn kind_of(name: &str, catalog: &dyn Catalog) -> Option<Of> {
    let view = || catalog.view(name).map(|_| Of::View);
    catalog.table_schema(name).map(|_| Of::Table).or_else(view)
}

/// Fails if the name belongs to something of the other kind.
pub(crate) fn check_kind(catalog: &dyn Catalog, name: &str, kind: Of) -> Result<(), Error> {
    match kind_of(name, catalog) {
        Some(k) if k != kind => Err(Error::Refused(format!("'{}' is a {}", clip(name), k.word()))),
        _ => Ok(()),
    }
}

/// Whether the name is still free for what is to be created, or that does not matter.
pub(crate) fn may_create(pos: usize, name: &str, kind: Of, e: IfExists, catalog: &dyn Catalog) -> Res<()> {
    match kind_of(name, catalog) {
        Some(k) if k != kind || e == IfExists::Fail => semantic(pos, format!("{} '{}' exists", k.word(), clip(name))),
        _ => Ok(()),
    }
}

pub(crate) fn compile_define(d: parser::Define, catalog: &dyn Catalog) -> Res<Define> {
    let parser::Define { name, pos, action } = d;
    let create = |kind, if_exists| may_create(pos, &name, kind, if_exists, catalog).map(|()| if_exists);
    let action = match action {
        Action::Drop { kind, if_exists, cascade } => match kind_of(&name, catalog) {
            None if !if_exists => return semantic(pos, format!("unknown {} '{}'", kind.word(), clip(&name))),
            Some(k) if k != kind => {
                return semantic(pos, format!("'{}' is a {}; write DROP {}", clip(&name), k.word(), k.word().to_uppercase()));
            }
            _ => Plan::Drop { kind, if_exists, cascade },
        },
        Action::Create(_, Source::File(_)) => unreachable!("compiled as Load"),
        Action::Create(e, Source::Select(s)) => Plan::Query(create(Of::Table, e)?, compile(&s, catalog)?),
        Action::Create(e, Source::Columns(columns, others)) => {
            let (mut schema, mut rules, mut with, mut defaults) = (Schema::default(), Rules::default(), vec![], vec![]);
            let mut constraints = Vec::new();
            let create = create(Of::Table, e)?;
            for c in columns {
                if schema.index_of(&c.name).is_some() {
                    return semantic(c.pos, format!("column '{}' is named twice", clip(&c.name)));
                }
                if let Some(d) = c.default {
                    with.push(c.name.clone());
                    defaults.push((d, Type::of(c.ty.data(), c.ty.meaning())));
                }
                schema.fields.push(Field::new(c.name, c.ty.data(), c.nullable).meaning(c.ty.meaning()));
                constraints.extend(c.constraints);
            }
            constraints.extend(others);
            add_constraints(&name, &mut schema.fields, &mut rules, constraints, catalog)?;
            Plan::Empty(create, schema, rules, with, compile_defaults(defaults, catalog)?)
        }
        Action::View(e, at, view) => {
            create(Of::View, e)?;
            // As it will be read later: without parameters and the settings of a connection.
            let there = |(pos, kind, m): Failure| (at + pos, kind, m);
            let (select, _) = lex(&view.sql).and_then(|t| parse_select(&view.sql, t, 0)).map_err(there)?;
            let columns = compile(&select, catalog).map_err(there)?.meanings.len();
            if view.columns.len() > columns {
                return semantic(pos, format!("more column names than the {columns} columns"));
            }
            Plan::View(e, view)
        }
        Action::Alter { if_exists: true, .. } if kind_of(&name, catalog).is_none() => Plan::Alter(None),
        Action::Alter { steps, .. } => {
            let alter = compile_alter(&name, pos, steps, catalog)?;
            if let Some(k) = alter.name.as_ref().and_then(|n| kind_of(n, catalog)) {
                return semantic(pos, format!("{} '{}' exists", k.word(), clip(alter.name.as_deref().unwrap_or_default())));
            }
            Plan::Alter(Some(alter.into()))
        }
    };
    Ok(Define { name, action })
}

impl Define {
    /// What PostgreSQL answers.
    pub fn tag(&self) -> &'static str {
        match self.action {
            Plan::Drop { kind: Of::Table, .. } => "DROP TABLE",
            Plan::Drop { kind: Of::View, .. } => "DROP VIEW",
            Plan::Empty(..) | Plan::Query(..) => "CREATE TABLE",
            Plan::View(..) => "CREATE VIEW",
            Plan::Alter(_) => "ALTER TABLE",
        }
    }

    /// Whether the new content depends on what is in the table `name`.
    pub fn reads(&self, name: &str) -> bool {
        match &self.action {
            Plan::Query(_, q) => q.plan.tables.iter().any(|(t, _)| t == name),
            // What is behind USING may read others, too.
            Plan::Alter(Some(a)) => self.name == name || a.reads(name),
            _ => false,
        }
    }

    /// Compute the new content of the table. `run` executes a plan on a database and returns the rows
    /// of the result in their order. Fails if the statement no longer fits the tables of `db`, or would take away
    /// what a view needs.
    ///
    /// All columns of a table made by a query can be NULL, whatever the query says, so that later
    /// rows fit, too.
    pub fn prepare<E: From<Error>, R: Into<Content>>(
        &self,
        db: &Database,
        mut run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    ) -> Result<Defined, E> {
        let name = &self.name;
        let found = kind_of(name, db);
        let (kind, if_exists) = match &self.action {
            Plan::Drop { kind, if_exists, cascade } => {
                check_kind(db, name, *kind)?;
                return match found {
                    Some(_) => {
                        let (views, others) = self.dropped(db, vec![(name.clone(), None)], *cascade)?;
                        Ok(Defined::Dropped(views, others))
                    }
                    None if *if_exists => Ok(Defined::Unchanged),
                    None => Err(Error::Refused(format!("no {} '{name}'", kind.word())).into()),
                };
            }
            Plan::Empty(e, ..) | Plan::Query(e, _) => (Of::Table, *e),
            Plan::View(e, _) => (Of::View, *e),
            Plan::Alter(None) => return Ok(Defined::Unchanged),
            Plan::Alter(Some(a)) if a.does_nothing() => return Ok(Defined::Unchanged),
            Plan::Alter(Some(a)) => {
                if let Some((k, to)) = a.name.as_ref().and_then(|n| Some((kind_of(n, db)?, n))) {
                    return Err(Error::Refused(format!("{} '{to}' exists", k.word())).into());
                }
                let table = Object::from(a.apply(name, db, &mut run)?);
                let mut others = a.followers(name, db);
                let changed = Defined::Altered(table.clone(), a.name.clone(), vec![], others.clone());
                let mut views = vec![];
                if a.cascade {
                    let (gone, more) = self.dropped(db, changed.switches(name), true)?;
                    others.retain(|(n, _)| more.iter().all(|(m, _)| m != n));
                    (views, others) = (gone, [others, more].concat());
                }
                let changed = Defined::Altered(table, a.name.clone(), views, others);
                let switches = changed.switches(name);
                check_views(db, &switches)?;
                let now = a.name.as_ref().unwrap_or(name);
                check_table(&after(db, &switches), now, |c| a.is_open(c), a.changes_values(), run)?;
                return Ok(changed);
            }
        };
        check_kind(db, name, kind)?;
        match if_exists {
            IfExists::Keep if found.is_some() => return Ok(Defined::Unchanged),
            IfExists::Fail if found.is_some() => return Err(Error::Refused(format!("{} '{name}' exists", kind.word())).into()),
            _ => {}
        }
        let object = match &self.action {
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
                table.into()
            }
            Plan::Empty(_, schema, rules, with, defaults) => {
                let values = defaults.compute(&mut run)?.into_iter().flatten();
                let defaults = with.iter().cloned().zip(values).filter(|(_, v)| !v.is_null()).collect();
                Table::from_rows(schema.fields.clone(), &[])?.with_rules(Rules { defaults, ..rules.clone() }).into()
            }
            Plan::View(_, v) => Object::View(v.clone()),
            Plan::Drop { .. } | Plan::Alter(_) => unreachable!("returned above"),
        };
        let defined = if found.is_some() { Defined::Replaced(object) } else { Defined::Created(object) };
        let switches = defined.switches(name);
        check_views(db, &switches)?;
        if found.is_some() {
            // Others may refer to rows that are gone.
            check_table(&after(db, &switches), name, |_| false, true, run)?;
        }
        Ok(defined)
    }

    /// The views that do not survive `switches`, and the tables that lose a foreign key to something dropped.
    fn dropped(&self, db: &Database, mut switches: Switches, cascade: bool) -> Result<(Vec<String>, Switches), Error> {
        let known = switches.len();
        while let Some((view, _)) = broken_view(db, &switches) {
            if !cascade {
                return Err(Error::Refused(format!("the view '{view}' needs '{}'; drop it first, or write CASCADE to drop both", self.name)));
            }
            switches.push((view, None));
        }
        let now = after(db, &switches);
        let mut others = Switches::new();
        for (table, key) in broken_references(db, &now) {
            if !cascade {
                let m = format!("the foreign key '{key}' of table '{table}' needs '{}'; drop it first, or write CASCADE to drop both", self.name);
                return Err(Error::Refused(m));
            }
            let earlier = others.iter().position(|(n, _)| *n == table).map(|i| others.remove(i));
            let t = match earlier {
                Some((_, Some(Object::Table(t)))) => t,
                _ => now.table(&table).expect("it has a foreign key").clone(),
            };
            let mut rules = t.rules().map_or(Rules::default(), |r| Rules::clone(r));
            rules.foreign.retain(|f| f.name != key);
            others.push((table, Some(t.with_rules(rules).into())));
        }
        Ok((switches.into_iter().skip(known).map(|(n, _)| n).collect(), others))
    }
}

impl Defined {
    /// What to store for a statement about `name`.
    pub fn switches(&self, name: &str) -> Switches {
        match self {
            Defined::Unchanged => vec![],
            Defined::Dropped(views, others) => {
                let gone = std::iter::once(name).chain(views.iter().map(|v| &**v)).map(|n| (n.to_string(), None));
                gone.chain(others.iter().cloned()).collect()
            }
            Defined::Created(o) | Defined::Replaced(o) => vec![(name.into(), Some(o.clone()))],
            Defined::Altered(o, to, views, others) => {
                let old = to.iter().map(|_| (name.to_string(), None));
                let new = (to.as_deref().unwrap_or(name).to_string(), Some(o.clone()));
                old.chain([new]).chain(views.iter().map(|v| (v.clone(), None))).chain(others.iter().cloned()).collect()
            }
        }
    }

    /// What has happened, in one word.
    pub fn done(&self) -> &'static str {
        match self {
            Defined::Unchanged => "unchanged",
            Defined::Dropped(..) => "dropped",
            Defined::Created(_) => "created",
            Defined::Replaced(_) => "replaced",
            Defined::Altered(..) => "altered",
        }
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
