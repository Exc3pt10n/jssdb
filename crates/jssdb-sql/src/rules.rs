//! What tables demand of their rows: conditions, keys and foreign keys. NOT NULL is not among it, since every table checks that
//! itself.
//!
//! A statement is checked as a whole, once it is known which rows it takes out and which it adds, and before anything is stored.
//! The rows that were there before fit, so only those changes have to be looked at, together with the rows of the tables that
//! have the same values. Queries find these, so that they use all threads and skip what cannot match.

use crate::change::One;
use crate::compile::{compile, compile_values};
use crate::insert::Constants;
use crate::lexer::lex;
use crate::parser::{Ast, Constraint, Demand, Kind, clip, clock_in, parse_check, parse_select};
use crate::types::Type;
use crate::{Content, Failure, Res, schema_of, semantic, unsupported};
use jssdb_jqir::{Catalog, ValidatedPlan, validate};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Check, DataType, Error, Field, Foreign, Key, Rules, Schema, Value};
use std::ops::Range;

/// Names of tables in the queries below. A statement can hardly have them, and they hide only tables that no such query reads.
const ROWS: &str = "\u{1}rows";
const NEW: &str = "\u{1}new";
const GONE: &str = "\u{1}gone";
const OTHER: &str = "\u{1}other";
const OTHER_NEW: &str = "\u{1}other new";
const OTHER_GONE: &str = "\u{1}other gone";

/// The value that a column gets if an `INSERT` does not name it, or says `DEFAULT`.
pub(crate) fn default_value(catalog: &dyn Catalog, table: &str, column: &str) -> Value {
    catalog.rules(table).and_then(|r| r.default_of(column)).cloned().unwrap_or(Value::Null)
}

// Definitions

/// Add constraints to a table that has the columns `fields`.
pub(crate) fn add_constraints(
    table: &str,
    fields: &mut [Field],
    rules: &mut Rules,
    mut constraints: Vec<Constraint>,
    catalog: &dyn Catalog,
) -> Res<Vec<String>> {
    // A foreign key may need a key of the same table, whatever comes first in the text.
    constraints.sort_by_key(|c| match c.demand {
        Demand::Key(..) => 0,
        Demand::Check(..) => 1,
        Demand::Foreign { .. } => 2,
    });
    let mut added = Vec::new();
    for Constraint { pos, name, demand } in constraints {
        let position = |(at, name): &(usize, String), fields: &[Field]| match fields.iter().position(|f| f.name == *name) {
            Some(i) => Ok(i),
            None => semantic(*at, format!("unknown column '{}'", clip(name))),
        };
        let columns_of = |columns: &[(usize, String)], fields: &[Field]| {
            let mut found = Vec::new();
            for c in columns {
                let i = position(c, fields)?;
                if found.contains(&i) {
                    return semantic(c.0, format!("column '{}' is named twice", clip(&c.1)));
                }
                if fields[i].ty == DataType::Float64 {
                    return unsupported(c.0, "DOUBLE in a key, since such numbers are only nearly equal; write DECIMAL");
                }
                found.push(i);
            }
            Ok(found)
        };
        // As PostgreSQL calls them.
        let listed = |columns: &[(usize, String)]| columns.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join("_");
        let wanted = match &demand {
            Demand::Key(_, true) => format!("{table}_pkey"),
            Demand::Key(columns, false) => format!("{table}_{}_key", listed(columns)),
            Demand::Check(_, sql) => {
                let mut used = check_columns(sql);
                used.dedup();
                if let [one] = &used[..] { format!("{table}_{one}_check") } else { format!("{table}_check") }
            }
            Demand::Foreign { columns, .. } => format!("{table}_{}_fkey", listed(columns)),
        };
        let taken = |n: &str| rules.names().any(|x| x == n);
        let name = match name {
            Some(n) if taken(&n) => return semantic(pos, format!("constraint '{}' exists", clip(&n))),
            Some(n) => n,
            None => (0..).map(|i| if i == 0 { wanted.clone() } else { format!("{wanted}{i}") }).find(|n| !taken(n)).expect("endless"),
        };
        match demand {
            Demand::Key(columns, primary) => {
                let found = columns_of(&columns, fields)?;
                if primary {
                    if rules.keys.iter().any(|k| k.primary) {
                        return semantic(pos, format!("table '{}' has a primary key already", clip(table)));
                    }
                    found.iter().for_each(|i| fields[*i].nullable = false);
                }
                let columns = columns.into_iter().map(|c| c.1).collect();
                rules.keys.push(Key { name: name.clone(), columns, primary });
            }
            Demand::Check(at, sql) => {
                compile_check(&sql, fields).map_err(|(_, kind, m)| (at, kind, m))?;
                if parse_check(&sql).is_ok_and(|a| clock_in(&a).is_some()) {
                    return unsupported(at, "the current time in CHECK, since rows that fulfil it now might not do so later");
                }
                rules.checks.push(Check { name: name.clone(), sql });
            }
            Demand::Foreign { columns, table: (at, target), to } => {
                let found = columns_of(&columns, fields)?;
                let (there, keys) = if target == table {
                    (&*fields, &*rules.keys)
                } else {
                    (&*schema_of(catalog, &target, at)?.fields, catalog.rules(&target).map_or(&[][..], |r| &r.keys))
                };
                let to = match keys.iter().find(|k| k.primary) {
                    _ if !to.is_empty() => to,
                    Some(k) => k.columns.iter().map(|c| (at, c.clone())).collect(),
                    None => return semantic(at, format!("table '{}' has no primary key; name the columns of a UNIQUE", clip(&target))),
                };
                let others = columns_of(&to, there)?;
                if others.len() != found.len() {
                    return semantic(at, format!("{} columns refer to {}", found.len(), others.len()));
                }
                for (a, b) in found.iter().zip(&others) {
                    let (a, b) = (&fields[*a], &there[*b]);
                    if (a.ty, a.meaning) != (b.ty, b.meaning) {
                        return semantic(at, format!("column '{}' is {} and '{}' is {}", clip(&a.name), a.type_name(), clip(&b.name), b.type_name()));
                    }
                }
                let to: Vec<String> = to.into_iter().map(|c| c.1).collect();
                if !keys.iter().any(|k| same_columns(&k.columns, &to)) {
                    return semantic(at, format!("these columns of '{}' are no primary key and not UNIQUE", clip(&target)));
                }
                let columns = columns.into_iter().map(|c| c.1).collect();
                rules.foreign.push(Foreign { name: name.clone(), columns, table: target, to });
            }
        }
        added.push(name);
    }
    Ok(added)
}

fn same_columns(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().all(|c| b.contains(c))
}

/// A query that yields rows for which the condition is false.
fn compile_check(sql: &str, fields: &[Field]) -> Res<crate::Query> {
    let text = format!("SELECT 1 AS wrong FROM \"{ROWS}\" WHERE NOT ({sql}) LIMIT 1");
    let (select, _) = lex(&text).and_then(|t| parse_select(&text, t, 0))?;
    compile(&select, &One(ROWS, Schema::new(fields.to_vec())))
}

/// The columns that a condition names.
pub(crate) fn check_columns(sql: &str) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(a) = parse_check(sql) {
        crate::parser::for_each_column(&a, &mut |_, n| names.push(n.to_string()));
    }
    names
}

/// A condition after a column got another name. Only the parser knows which words are columns: the same word can be a type,
/// or a part as in `EXTRACT(year FROM d)`.
pub(crate) fn rename_in_check(sql: &str, old: &str, new: &str) -> String {
    fn find(a: &Ast, old: &str, places: &mut Vec<usize>) {
        if matches!(&a.kind, Kind::Column { table: None, name } if name == old) {
            places.push(a.pos);
        }
        a.kind.children().into_iter().for_each(|c| find(c, old, places));
    }
    let mut places = Vec::new();
    let (Ok(a), Ok(tokens)) = (parse_check(sql), lex(sql)) else { return sql.into() };
    find(&a, old, &mut places);
    let quoted = format!("\"{}\"", new.replace('"', "\"\""));
    let (mut out, mut done) = (String::new(), 0);
    for t in tokens.iter().filter(|t| places.contains(&t.pos)) {
        out.push_str(&sql[done..t.pos]);
        out.push_str(&quoted);
        done = t.end;
    }
    out + &sql[done..]
}

/// Whether all conditions still work with these columns.
pub(crate) fn compile_checks(checks: &[Check], fields: &[Field], at: usize) -> Res<()> {
    for c in checks {
        let wrong = |(_, _, m): Failure| semantic::<()>(at, format!("the constraint '{}' would not work any more: {m}", clip(&c.name)));
        compile_check(&c.sql, fields).map(drop).or_else(wrong)?;
    }
    Ok(())
}

/// Compute what stands behind `DEFAULT` for columns with these types.
pub(crate) fn compile_defaults(defaults: Vec<(Ast, Type)>, catalog: &dyn Catalog) -> Res<Constants> {
    let (mut row, mut types) = (Vec::new(), Vec::new());
    for (a, ty) in defaults {
        if a.has_subquery {
            return unsupported(a.pos, "subqueries in DEFAULT");
        }
        if let Some(at) = clock_in(&a) {
            return unsupported(at, "the current time in DEFAULT, which is one value for all rows; write it in INSERT");
        }
        row.push(a);
        types.push(ty);
    }
    let at = row.first().map_or(0, |a| a.pos);
    Ok(Constants::new(compile_values(&[(at, row)], &types, catalog)?))
}

// Tables that refer to each other

/// Whether the columns that a foreign key of `table` names are there, and a key on the others.
fn fits(f: &Foreign, table: &str, catalog: &dyn Catalog) -> bool {
    let types = |table: &str, columns: &[String]| -> Option<Vec<_>> {
        let schema = catalog.table_schema(table)?;
        columns.iter().map(|c| schema.index_of(c).map(|i| (schema.fields[i].ty, schema.fields[i].meaning))).collect()
    };
    let (here, there) = (types(table, &f.columns), types(&f.table, &f.to));
    here.is_some() && here == there && catalog.rules(&f.table).is_some_and(|r| r.keys.iter().any(|k| same_columns(&k.columns, &f.to)))
}

/// The foreign keys that fit now, or are new, and do not fit `after`, with their tables.
pub(crate) fn broken_references(db: &Database, after: &Database) -> Vec<(String, String)> {
    let mut broken = Vec::new();
    for (table, t) in after.tables() {
        for f in t.rules().iter().flat_map(|r| &r.foreign) {
            let old = db.table(table).and_then(|t| t.rules()?.foreign.iter().find(|o| *o == f));
            if !fits(f, table, after) && old.is_none_or(|f| fits(f, table, db)) {
                broken.push((table.to_string(), f.name.clone()));
            }
        }
    }
    broken
}

/// The tables that must be known to check a change of `table`: itself, those it refers to, and those that refer to it. None if
/// there is nothing to check.
pub fn concerned(db: &Database, table: &str) -> Vec<String> {
    let mut all = Vec::new();
    if let Some(r) = db.rules(table).filter(|r| r.has_constraints()) {
        all.push(table.to_string());
        all.extend(r.foreign.iter().map(|f| f.table.clone()));
    }
    let refer = db.tables().filter(|(_, t)| t.rules().is_some_and(|r| r.foreign.iter().any(|f| f.table == table)));
    all.extend(refer.map(|(n, _)| n.to_string()));
    if !all.is_empty() {
        all.push(table.into());
    }
    all.sort();
    all.dedup();
    all
}

// Checks of rows

/// What happens to a table that is not stored yet: rows that are taken out, by their position, and rows that are added.
#[derive(Clone, Copy, Debug)]
pub struct Delta<'a> {
    pub table: &'a str,
    pub removed: &'a [Range<usize>],
    pub added: &'a Table,
}

/// Fails if the tables of `db` would break a rule after `changes`, of which there is at most one for each table. `run` executes a
/// plan on a database.
pub fn check_changes<E: From<Error>, R: Into<Content>>(
    db: &Database,
    changes: &[Delta],
    run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
) -> Result<(), E> {
    let mut c = Checker { db, changes, run };
    for d in changes {
        let Some(t) = db.table(d.table) else { continue };
        if let Some(rules) = t.rules().filter(|_| d.added.rows() > 0) {
            c.conditions(d.table, rules, d.added)?;
            for k in &rules.keys {
                c.unique(d, t, k)?;
            }
            for f in &rules.foreign {
                c.refers(d.table, f)?;
            }
        }
        if d.removed.is_empty() {
            continue;
        }
        for (child, t) in db.tables() {
            for f in t.rules().iter().flat_map(|r| &r.foreign).filter(|f| f.table == d.table) {
                c.is_not_needed(d, child, f)?;
            }
        }
    }
    Ok(())
}

/// Check all rows of a table: those constraints for which `which` is true, and the foreign keys of others that refer to it.
pub(crate) fn check_table<E: From<Error>, R: Into<Content>>(
    db: &Database,
    table: &str,
    which: impl Fn(&str) -> bool,
    referred: bool,
    run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
) -> Result<(), E> {
    let Some(t) = db.table(table) else { return Ok(()) };
    let mut c = Checker { db, changes: &[], run };
    if let Some(r) = t.rules() {
        let some = Rules { checks: r.checks.iter().filter(|c| which(&c.name)).cloned().collect(), ..Rules::default() };
        c.conditions(table, &some, t)?;
        for k in r.keys.iter().filter(|k| which(&k.name)) {
            c.is_unique(t, k)?;
        }
        for f in r.foreign.iter().filter(|f| which(&f.name)) {
            c.all_refer(table, f)?;
        }
    }
    for (child, t) in db.tables().filter(|(n, _)| referred && *n != table) {
        for f in t.rules().iter().flat_map(|r| &r.foreign).filter(|f| f.table == table) {
            c.all_refer(child, f)?;
        }
    }
    Ok(())
}

/// Check the foreign keys of a table and those that refer to it, with all rows. For a table that is new as a whole.
pub fn check_foreign<E: From<Error>, R: Into<Content>>(
    db: &Database,
    table: &str,
    run: impl FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
) -> Result<(), E> {
    let own = |name: &str| db.rules(table).is_some_and(|r| r.foreign.iter().any(|f| f.name == name));
    check_table(db, table, own, true, run)
}

struct Checker<'a, F> {
    db: &'a Database,
    changes: &'a [Delta<'a>],
    run: F,
}

fn positions(t: &Table, columns: &[String]) -> Result<Vec<usize>, Error> {
    let find = |c: &String| t.schema().index_of(c).ok_or_else(|| Error::Refused(format!("there is no column '{c}' any more")));
    columns.iter().map(find).collect()
}

/// A table with the columns k0, k1 and so on. What the numbers stand for does not matter for comparing them.
fn plain(fields: &[Field], columns: Vec<Column>) -> Result<Table, Error> {
    let fields = fields.iter().enumerate().map(|(i, f)| Field::new(format!("k{i}"), f.ty, true)).collect();
    Table::new(Schema::new(fields), columns)
}

fn part(t: &Table, columns: &[usize]) -> Result<Table, Error> {
    let fields: Vec<_> = columns.iter().map(|i| t.schema().fields[*i].clone()).collect();
    plain(&fields, columns.iter().map(|i| t.columns()[*i].clone()).collect())
}

fn rows_of(t: &Table, columns: &[usize], rows: &[Range<usize>]) -> Result<Table, Error> {
    let fields: Vec<_> = columns.iter().map(|i| t.schema().fields[*i].clone()).collect();
    plain(&fields, t.read_rows(columns, rows)?)
}

/// `k0, k1` with something before and behind each.
fn each(n: usize, by: &str, f: impl Fn(String) -> String) -> String {
    (0..n).map(|i| f(format!("k{i}"))).collect::<Vec<_>>().join(by)
}

fn equal(n: usize, a: &str, b: &str) -> String {
    each(n, " AND ", |k| format!("{a}.{k} = {b}.{k}"))
}

/// A condition that holds for every value of `t`, so that a scan for them can skip the rest.
fn within(alias: &str, t: &Table) -> String {
    let mut out = String::new();
    for (i, c) in t.columns().iter().enumerate().filter(|(_, c)| c.is_loaded()) {
        let literal = |v: &Value| match v {
            // The smallest number cannot be written.
            Value::Int64(n) if *n > i64::MIN => Some(n.to_string()),
            Value::Utf8(s) if s.len() < 1000 => Some(format!("'{}'", s.replace('\'', "''"))),
            _ => None,
        };
        if let (Some(a), Some(b)) = (c.stats().min.as_ref().and_then(literal), c.stats().max.as_ref().and_then(literal)) {
            out += &if a == b { format!(" AND {alias}.k{i} = {a}") } else { format!(" AND {alias}.k{i} BETWEEN {a} AND {b}") };
        }
    }
    out
}

/// The values of a key as a message shows them.
fn shown(t: &Table, columns: &[usize], row: &[Value]) -> String {
    let fields = columns.iter().map(|i| &t.schema().fields[*i]);
    let names = fields.clone().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ");
    let values = fields.zip(row).map(|(f, v)| clip(&f.show(v)).to_string()).collect::<Vec<_>>().join(", ");
    format!("({names}) = ({values})")
}

impl<F> Checker<'_, F> {
    fn change(&self, table: &str) -> Option<&Delta<'_>> {
        self.changes.iter().find(|d| d.table == table)
    }

    fn table(&self, name: &str) -> Result<&Table, Error> {
        self.db.table(name).ok_or_else(|| Error::Refused(format!("table '{name}' is needed for a foreign key, but it is not there")))
    }

    /// The first row of a query on these tables.
    fn first<E: From<Error>, R: Into<Content>>(&mut self, tables: Vec<(&str, Table)>, sql: &str) -> Result<Option<Vec<Value>>, E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        // A clone has the settings for the use of memory.
        let mut db = self.db.clone();
        tables.into_iter().for_each(|(n, t)| db.insert(n, t));
        let wrong = |(_, _, m): Failure| Error::Validation(format!("a check of rows: {m}"));
        let query = lex(sql).and_then(|t| parse_select(sql, t, 0)).and_then(|(s, _)| compile(&s, &db)).map_err(wrong)?;
        let rows = (self.run)(&validate(query.plan, &db)?, &db)?.into().into_rows()?;
        Ok(rows.into_iter().next())
    }

    fn conditions<E: From<Error>, R: Into<Content>>(&mut self, table: &str, rules: &Rules, rows: &Table) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        for c in &rules.checks {
            let query = compile_check(&c.sql, &rows.schema().fields).map_err(|(_, _, m)| Error::Refused(format!("the check constraint '{}' does not work: {m}", c.name)))?;
            let mut db = self.db.clone();
            db.insert(ROWS, rows.clone());
            if !(self.run)(&validate(query.plan, &db)?, &db)?.into().into_rows()?.is_empty() {
                return Err(Error::Refused(format!("a row of '{table}' violates the check constraint '{}': {}", c.name, clip(&c.sql))).into());
            }
        }
        Ok(())
    }

    /// Whether no two rows of a table have the same key.
    fn is_unique<E: From<Error>, R: Into<Content>>(&mut self, t: &Table, k: &Key) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        let (n, columns) = (k.columns.len(), positions(t, &k.columns)?);
        let (names, filled) = (each(n, ", ", |k| k), each(n, " AND ", |k| format!("{k} IS NOT NULL")));
        let sql = format!("SELECT {names} FROM \"{ROWS}\" WHERE {filled} GROUP BY {names} HAVING count(*) > 1 LIMIT 1");
        match self.first(vec![(ROWS, part(t, &columns)?)], &sql)? {
            Some(row) => Err(twice(t, &columns, &row, k).into()),
            None => Ok(()),
        }
    }

    /// Whether the added rows have keys that neither another of them nor one that stays has.
    fn unique<E: From<Error>, R: Into<Content>>(&mut self, d: &Delta, t: &Table, k: &Key) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        if d.added.rows() > 1 {
            self.is_unique(d.added, k)?;
        }
        let (n, columns) = (k.columns.len(), positions(t, &k.columns)?);
        let new = part(d.added, &columns)?;
        let range = within("t", &new);
        let mut tables = vec![(ROWS, part(t, &columns)?), (NEW, new)];
        let (mut gone, mut stays) = (String::new(), String::new());
        if !d.removed.is_empty() {
            tables.push((GONE, rows_of(t, &columns, d.removed)?));
            gone = format!(" LEFT JOIN \"{GONE}\" g ON {}", equal(n, "t", "g"));
            stays = " AND g.k0 IS NULL".into();
        }
        let names = each(n, ", ", |k| format!("t.{k}"));
        let sql = format!("SELECT {names} FROM \"{ROWS}\" t JOIN \"{NEW}\" n ON {}{gone} WHERE t.k0 IS NOT NULL{range}{stays} LIMIT 1", equal(n, "t", "n"));
        match self.first(tables, &sql)? {
            Some(row) => Err(twice(t, &columns, &row, k).into()),
            None => Ok(()),
        }
    }

    /// Whether the added rows of `child` refer to rows that are there afterwards.
    fn refers<E: From<Error>, R: Into<Content>>(&mut self, child: &str, f: &Foreign) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        let (Some(d), t, parent) = (self.change(child), self.table(child)?, self.table(&f.table)?) else { return Ok(()) };
        let (n, columns, to) = (f.columns.len(), positions(t, &f.columns)?, positions(parent, &f.to)?);
        let new = part(d.added, &columns)?;
        let range = within("p", &new);
        let mut tables = vec![(NEW, new), (OTHER, part(parent, &to)?)];
        let (mut gone, mut stays, mut more) = (String::new(), String::new(), String::new());
        if let Some(d) = self.change(&f.table) {
            if !d.removed.is_empty() {
                tables.push((OTHER_GONE, rows_of(parent, &to, d.removed)?));
                gone = format!(" LEFT JOIN \"{OTHER_GONE}\" g ON {}", equal(n, "p", "g"));
                stays = " AND g.k0 IS NULL".into();
            }
            if d.added.rows() > 0 {
                tables.push((OTHER_NEW, part(d.added, &to)?));
                more = format!(" UNION ALL SELECT {} FROM \"{OTHER_NEW}\"", each(n, ", ", |k| k));
            }
        }
        let list = |a: &str| each(n, ", ", |k| format!("{a}.{k}"));
        let sql = format!(
            "SELECT {} FROM \"{NEW}\" n LEFT JOIN (SELECT {} FROM \"{OTHER}\" p JOIN (SELECT DISTINCT {} FROM \"{NEW}\") x ON {}{gone} \
             WHERE p.k0 IS NOT NULL{range}{stays}{more}) m ON {} WHERE {} AND m.k0 IS NULL LIMIT 1",
            list("n"), list("p"), each(n, ", ", |k| k), equal(n, "p", "x"), equal(n, "n", "m"), each(n, " AND ", |k| format!("n.{k} IS NOT NULL")),
        );
        let parent = parent.clone();
        match self.first(tables, &sql)? {
            Some(row) => Err(missing(&parent, &to, &row, f).into()),
            None => Ok(()),
        }
    }

    /// Whether all rows of `child` refer to rows that are there.
    fn all_refer<E: From<Error>, R: Into<Content>>(&mut self, child: &str, f: &Foreign) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        let (t, parent) = (self.table(child)?, self.table(&f.table)?.clone());
        let (n, columns, to) = (f.columns.len(), positions(t, &f.columns)?, positions(&parent, &f.to)?);
        let tables = vec![(ROWS, part(t, &columns)?), (OTHER, part(&parent, &to)?)];
        let sql = format!(
            "SELECT {} FROM (SELECT DISTINCT {} FROM \"{ROWS}\" WHERE {}) n LEFT JOIN \"{OTHER}\" p ON {} WHERE p.k0 IS NULL LIMIT 1",
            each(n, ", ", |k| format!("n.{k}")), each(n, ", ", |k| k), each(n, " AND ", |k| format!("{k} IS NOT NULL")), equal(n, "n", "p"),
        );
        match self.first(tables, &sql)? {
            Some(row) => Err(missing(&parent, &to, &row, f).into()),
            None => Ok(()),
        }
    }

    /// Whether no row of `child` refers to the rows that `d` takes out and does not add again.
    fn is_not_needed<E: From<Error>, R: Into<Content>>(&mut self, d: &Delta, child: &str, f: &Foreign) -> Result<(), E>
    where
        F: FnMut(&ValidatedPlan, &Database) -> Result<R, E>,
    {
        let (t, parent) = (self.table(child)?, self.table(&f.table)?.clone());
        let (n, columns, to) = (f.columns.len(), positions(t, &f.columns)?, positions(&parent, &f.to)?);
        let gone = rows_of(&parent, &to, d.removed)?;
        let range = within("c", &gone);
        let mut tables = vec![(ROWS, part(t, &columns)?), (OTHER_GONE, gone), (OTHER_NEW, part(d.added, &to)?)];
        let names = each(n, ", ", |k| k);
        let list = |a: &str| each(n, ", ", |k| format!("{a}.{k}"));
        let lost = format!(
            "(SELECT {} FROM \"{OTHER_GONE}\" o LEFT JOIN \"{OTHER_NEW}\" m ON {} WHERE o.k0 IS NOT NULL AND m.k0 IS NULL)",
            list("o"), equal(n, "o", "m"),
        );
        // How often a key is there before, among the rows that go and among those that come.
        let count = |table: &str, sign: &str, range: &str| {
            format!("SELECT {}, {sign}1 AS times FROM \"{table}\" c JOIN {lost} l ON {} WHERE c.k0 IS NOT NULL{range}", list("c"), equal(n, "c", "l"))
        };
        let sql = match self.change(child) {
            None => format!("{} LIMIT 1", count(ROWS, "", &range)),
            Some(c) => {
                tables.push((NEW, part(c.added, &columns)?));
                tables.push((GONE, rows_of(t, &columns, c.removed)?));
                let all = [count(ROWS, "", &range), count(NEW, "", ""), count(GONE, "-", "")].join(" UNION ALL ");
                format!("SELECT {names} FROM ({all}) a GROUP BY {names} HAVING sum(times) > 0 LIMIT 1")
            }
        };
        match self.first(tables, &sql)? {
            Some(row) => {
                let key = shown(&parent, &to, &row);
                Err(Error::Refused(format!("rows of '{child}' still refer to {key} of '{}'; that violates the foreign key '{}'", f.table, f.name)).into())
            }
            None => Ok(()),
        }
    }
}

fn twice(t: &Table, columns: &[usize], row: &[Value], k: &Key) -> Error {
    let kind = if k.primary { "primary key" } else { "unique constraint" };
    Error::Refused(format!("{} would be there twice; that violates the {kind} '{}'", shown(t, columns, row), k.name))
}

fn missing(parent: &Table, to: &[usize], row: &[Value], f: &Foreign) -> Error {
    Error::Refused(format!("'{}' has no row with {}; that violates the foreign key '{}'", f.table, shown(parent, to, row), f.name))
}
