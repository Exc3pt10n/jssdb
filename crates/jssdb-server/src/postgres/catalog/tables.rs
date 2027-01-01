//! The system tables: which columns they have in PostgreSQL 16, and what JSSDB has to say in them. Tables about things
//! that JSSDB does not have, such as indexes and constraints, are empty.

use super::types::*;
use super::Context;
use jssdb_jqir::Catalog;
use jssdb_types::{Field, Value, View};
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::LazyLock;

pub struct Definition {
    pub oid: u32,
    /// `r` for a table, `v` for a view.
    pub kind: &'static str,
    pub schema: &'static str,
    pub name: &'static str,
    pub columns: Vec<(&'static str, u32)>,
    not_null: Vec<bool>,
}

/// From `definitions.txt`, which was made from the system tables of PostgreSQL itself.
static DEFINITIONS: LazyLock<Vec<Definition>> = LazyLock::new(|| {
    include_str!("definitions.txt").lines().map(|l| {
        let mut words = l.split(' ');
        let mut word = || words.next().expect("four words and the columns");
        let (kind, oid, schema, name) = (word(), word().parse().expect("a number"), word(), word());
        let columns: Vec<(&str, &str)> = words.map(|w| w.split_once(':').expect("name:type")).collect();
        Definition {
            oid, kind, schema, name,
            columns: columns.iter().map(|(n, t)| (*n, by_name(t.trim_end_matches('!')).expect("a type in types.txt").oid)).collect(),
            not_null: columns.iter().map(|(_, t)| t.ends_with('!')).collect(),
        }
    }).collect()
});

/// The system table of this name. Without a schema, those of `information_schema` are not found.
pub fn find(schema: Option<&str>, name: &str) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|d| d.schema == schema.unwrap_or("pg_catalog") && d.name == name)
}

pub type Row = Vec<V>;

const PG_CATALOG: i64 = 11;
const PUBLIC: i64 = 2200;
const INFORMATION_SCHEMA: i64 = 13_256;
pub const NAMESPACES: [(i64, &str); 3] = [(PG_CATALOG, "pg_catalog"), (PUBLIC, "public"), (INFORMATION_SCHEMA, "information_schema")];
/// The one role there is, whatever the client calls itself.
pub const OWNER: i64 = 10;
/// Not below `FIRST_NUMBER`, because pgAdmin hides databases of PostgreSQL itself.
const DATABASE: i64 = 16_384;
const HEAP: i64 = 2;
const DEFAULT_COLLATION: i64 = 100;
/// Numbers below are PostgreSQL's own.
const FIRST_NUMBER: u32 = 16_384;

/// The table names with a number for each. It follows from the name, so that it stays the same in every connection.
pub fn numbered<'a>(names: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, i64> {
    let mut used = HashSet::new();
    let mut names: Vec<&str> = names.collect();
    names.sort_unstable();
    names.into_iter().map(|n| {
        // FNV-1a
        let hash = n.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
        let mut oid = FIRST_NUMBER + hash % (i32::MAX as u32 - FIRST_NUMBER);
        while !used.insert(oid) {
            oid = if oid == i32::MAX as u32 { FIRST_NUMBER } else { oid + 1 };
        }
        (n, i64::from(oid))
    }).collect()
}

/// Rows of a table. What is not given is NULL, or zero or empty where it must not be NULL.
struct Rows {
    def: &'static Definition,
    empty: Row,
    rows: Vec<Row>,
}

impl Rows {
    fn new(def: &'static Definition) -> Rows {
        let empty = def.columns.iter().zip(&def.not_null).map(|((_, ty), not_null)| match kind(*ty) {
            _ if !not_null => V::Null,
            Kind::Bool => V::Bool(false),
            Kind::Int => V::Int(0),
            Kind::Float => V::Float(0.0),
            Kind::Text => text(""),
            Kind::Array | Kind::Record => V::Array(Rc::default()),
        });
        Rows { def, empty: empty.collect(), rows: vec![] }
    }
    fn at(&self, name: &str) -> usize {
        self.def.columns.iter().position(|(n, _)| *n == name).unwrap_or_else(|| panic!("no column {name} in {}", self.def.name))
    }
    fn add<const N: usize>(&mut self, values: [(&str, V); N]) {
        let mut row = self.empty.clone();
        for (name, v) in values {
            row[self.at(name)] = v;
        }
        self.rows.push(row);
    }
    /// Lines with values between `|`.
    fn add_lines(&mut self, names: &[&str], lines: &str) {
        for l in lines.lines() {
            let mut row = self.empty.clone();
            for (name, s) in names.iter().zip(l.split('|')) {
                let at = self.at(name);
                let ty = self.def.columns[at].1;
                row[at] = parse(s, if is_reg(ty) { OID } else { ty }).expect("a value of the type of the column");
            }
            self.rows.push(row);
        }
    }
}

/// The type of a column, and its modifier.
fn type_of(f: &Field) -> (u32, i64) {
    let (_, modifier) = crate::postgres::types::size(f);
    (crate::postgres::types::oid((f.ty, f.meaning)), modifier.into())
}

fn yes(b: bool) -> V {
    text(if b { "YES" } else { "NO" })
}

/// Everything that is in a system table.
pub fn rows(def: &'static Definition, c: &Context) -> Vec<Row> {
    let mut r = Rows::new(def);
    let int = |v: usize| V::Int(v as i64);
    let (user, database) = (text(c.user), text(c.database));
    // Tables of users with their numbers.
    let tables = || c.db.tables().map(|(name, t)| (name, c.tables[name], t));
    let views = || c.views().iter().map(|(name, fields)| (name.as_str(), c.tables[name.as_str()], fields));
    let pid = || c.constants.iter().find(|(n, _)| *n == "pg_backend_pid").map_or(V::Null, |(_, v)| if let Value::Int64(i) = v { V::Int(*i) } else { V::Null });
    if def.schema == "information_schema" {
        match def.name {
            "information_schema_catalog_name" => r.add([("catalog_name", database)]),
            "enabled_roles" => r.add([("role_name", user)]),
            "schemata" => {
                for (_, name) in NAMESPACES {
                    r.add([("catalog_name", database.clone()), ("schema_name", text(name)), ("schema_owner", user.clone())]);
                }
            }
            "tables" => {
                let mut add = |schema: &str, name: &str, kind: &str, writable| {
                    r.add([
                        ("table_catalog", database.clone()), ("table_schema", text(schema)), ("table_name", text(name)),
                        ("table_type", text(kind)), ("is_insertable_into", yes(writable)), ("is_typed", yes(false)),
                    ]);
                };
                tables().for_each(|(name, _, _)| add("public", name, "BASE TABLE", c.writable));
                c.db.views().for_each(|(name, _)| add("public", name, "VIEW", false));
                DEFINITIONS.iter().for_each(|d| add(d.schema, d.name, if d.kind == "v" { "VIEW" } else { "BASE TABLE" }, false));
            }
            "columns" => {
                let mut add = |schema: &str, table: &str, n: usize, name: &str, (ty, modifier): (u32, i64), nullable, writable| {
                    // Digits, their base and places, and the precision of times.
                    let digits = match ty {
                        INT2 => (Some(16), Some(2), Some(0)),
                        INT4 => (Some(32), Some(2), Some(0)),
                        INT8 => (Some(64), Some(2), Some(0)),
                        FLOAT4 => (Some(24), Some(2), None),
                        FLOAT8 => (Some(53), Some(2), None),
                        NUMERIC if modifier >= 4 => (Some((modifier - 4) >> 16), Some(10), Some((modifier - 4) & 0x7FF)),
                        NUMERIC => (None, Some(10), None),
                        _ => (None, None, None),
                    };
                    let time = match ty {
                        1082 => Some(0),
                        1114 | 1184 | 1186 => Some(6),
                        _ => None,
                    };
                    let int = |v: Option<i64>| v.map_or(V::Null, V::Int);
                    let array = !matches!(ty, INT2VECTOR | OIDVECTOR) && element(ty).is_some();
                    r.add([
                        ("table_catalog", database.clone()), ("table_schema", text(schema)), ("table_name", text(table)),
                        ("column_name", text(name)), ("ordinal_position", V::Int(n as i64)), ("is_nullable", yes(nullable)),
                        ("data_type", text(if array { "ARRAY".into() } else { show_type(ty.into(), -1) })),
                        ("character_octet_length", int(matches!(ty, TEXT | VARCHAR).then_some(1 << 30))),
                        ("numeric_precision", int(digits.0)), ("numeric_precision_radix", int(digits.1)), ("numeric_scale", int(digits.2)),
                        ("datetime_precision", int(time)),
                        ("udt_catalog", database.clone()), ("udt_schema", text("pg_catalog")),
                        ("udt_name", text(by_oid(ty).map_or("", |t| t.name))), ("dtd_identifier", text(n.to_string())),
                        ("is_self_referencing", yes(false)), ("is_identity", yes(false)), ("identity_cycle", yes(false)),
                        ("is_generated", text("NEVER")), ("is_updatable", yes(writable)),
                    ]);
                };
                for (table, _, t) in tables() {
                    for (i, f) in t.schema().fields.iter().enumerate() {
                        add("public", table, i + 1, &f.name, type_of(f), f.nullable, c.writable);
                    }
                }
                for (view, _, fields) in views() {
                    fields.iter().enumerate().for_each(|(i, f)| add("public", view, i + 1, &f.name, type_of(f), true, false));
                }
                for d in DEFINITIONS.iter() {
                    for (i, (name, ty)) in d.columns.iter().enumerate() {
                        add(d.schema, d.name, i + 1, name, (*ty, -1), !d.not_null[i], false);
                    }
                }
            }
            "views" => {
                for (name, v) in c.db.views() {
                    r.add([
                        ("table_catalog", database.clone()), ("table_schema", text("public")), ("table_name", text(name)),
                        ("view_definition", text(definition(v))), ("check_option", text("NONE")), ("is_updatable", yes(false)),
                        ("is_insertable_into", yes(false)), ("is_trigger_updatable", yes(false)), ("is_trigger_deletable", yes(false)),
                        ("is_trigger_insertable_into", yes(false)),
                    ]);
                }
            }
            _ => {}
        }
        return r.rows;
    }
    match def.name {
        "pg_namespace" => {
            for (oid, name) in NAMESPACES {
                r.add([("oid", V::Int(oid)), ("nspname", text(name)), ("nspowner", V::Int(OWNER))]);
            }
        }
        "pg_class" => {
            let mut add = |oid: i64, name: &str, schema: i64, kind: &str, columns: usize, rows: f64| {
                r.add([
                    ("oid", V::Int(oid)), ("relname", text(name)), ("relnamespace", V::Int(schema)), ("relowner", V::Int(OWNER)),
                    ("relam", V::Int(if kind == "r" { HEAP } else { 0 })), ("relfilenode", V::Int(if kind == "r" { oid } else { 0 })),
                    ("reltuples", V::Float(rows)), ("relpersistence", text("p")), ("relkind", text(kind)), ("relnatts", int(columns)),
                    ("relhasrules", V::Bool(kind == "v")), ("relispopulated", V::Bool(true)), ("relreplident", text("d")),
                ]);
            };
            tables().for_each(|(name, oid, t)| add(oid, name, PUBLIC, "r", t.schema().fields.len(), t.rows() as f64));
            views().for_each(|(name, oid, fields)| add(oid, name, PUBLIC, "v", fields.len(), -1.0));
            for d in DEFINITIONS.iter() {
                add(d.oid.into(), d.name, schema_number(d.schema), d.kind, d.columns.len(), -1.0);
            }
        }
        "pg_attribute" => {
            let mut add = |table: i64, n: usize, name: &str, (ty, modifier): (u32, i64), not_null: bool| {
                let t = by_oid(ty).expect("a known type");
                r.add([
                    ("attrelid", V::Int(table)), ("attname", text(name)), ("atttypid", V::Int(ty.into())), ("attlen", V::Int(t.len.into())),
                    ("attnum", int(n)), ("attcacheoff", V::Int(-1)), ("atttypmod", V::Int(modifier)), ("attbyval", V::Bool(t.columns[3] == "t")),
                    ("attalign", text(t.columns[14])), ("attstorage", text(t.columns[15])), ("attnotnull", V::Bool(not_null)),
                    ("attislocal", V::Bool(true)), ("attstattarget", V::Int(-1)), ("attcollation", V::Int(t.columns[16].parse().unwrap_or(0))),
                ]);
            };
            for (_, oid, t) in tables() {
                t.schema().fields.iter().enumerate().for_each(|(i, f)| add(oid, i + 1, &f.name, type_of(f), !f.nullable));
            }
            for (_, oid, fields) in views() {
                fields.iter().enumerate().for_each(|(i, f)| add(oid, i + 1, &f.name, type_of(f), false));
            }
            for d in DEFINITIONS.iter() {
                d.columns.iter().enumerate().for_each(|(i, (name, ty))| add(d.oid.into(), i + 1, name, (*ty, -1), d.not_null[i]));
            }
        }
        "pg_type" => {
            const COLUMNS: [&str; 17] = [
                "oid", "typname", "typlen", "typbyval", "typtype", "typcategory", "typispreferred", "typdelim", "typelem", "typarray",
                "typinput", "typoutput", "typreceive", "typsend", "typalign", "typstorage", "typcollation",
            ];
            let at = ["typnamespace", "typowner", "typisdefined", "typtypmod"].map(|n| r.at(n));
            let values = [V::Int(PG_CATALOG), V::Int(OWNER), V::Bool(true), V::Int(-1)];
            at.into_iter().zip(values).for_each(|(at, v)| r.empty[at] = v);
            r.add_lines(&COLUMNS, include_str!("types.txt"));
        }
        "pg_proc" => {
            let at = ["pronamespace", "proowner", "prokind", "prolang"].map(|n| r.at(n));
            let values = [V::Int(PG_CATALOG), V::Int(OWNER), text("f"), V::Int(12)];
            at.into_iter().zip(values).for_each(|(at, v)| r.empty[at] = v);
            r.add_lines(&["oid", "proname", "prorettype", "proargtypes", "pronargs"], include_str!("functions.txt"));
        }
        "pg_database" => r.add([
            ("oid", V::Int(DATABASE)), ("datname", database), ("datdba", V::Int(OWNER)), ("encoding", V::Int(UTF8)),
            ("datlocprovider", text("c")), ("datallowconn", V::Bool(true)), ("datconnlimit", V::Int(-1)),
            ("dattablespace", V::Int(1663)), ("datcollate", text("C")), ("datctype", text("C")),
        ]),
        "pg_roles" | "pg_authid" => r.add([
            ("rolsuper", V::Bool(false)), ("rolcreaterole", V::Bool(false)), ("rolcreatedb", V::Bool(false)),
            ("rolreplication", V::Bool(false)), ("rolbypassrls", V::Bool(false)),
            ("oid", V::Int(OWNER)), ("rolname", user), ("rolinherit", V::Bool(true)), ("rolcanlogin", V::Bool(true)), ("rolconnlimit", V::Int(-1)),
        ]),
        "pg_user" => r.add([
            ("usename", user), ("usesysid", V::Int(OWNER)), ("usecreatedb", V::Bool(false)), ("usesuper", V::Bool(false)),
            ("userepl", V::Bool(false)), ("usebypassrls", V::Bool(false)),
        ]),
        "pg_collation" => {
            for (oid, name, provider) in [(DEFAULT_COLLATION, "default", "d"), (950, "C", "c")] {
                r.add([
                    ("oid", V::Int(oid)), ("collname", text(name)), ("collnamespace", V::Int(PG_CATALOG)), ("collowner", V::Int(OWNER)),
                    ("collprovider", text(provider)), ("collisdeterministic", V::Bool(true)), ("collencoding", V::Int(-1)),
                ]);
            }
        }
        "pg_am" => {
            r.add([("oid", V::Int(HEAP)), ("amname", text("heap")), ("amtype", text("t"))]);
            r.add([("oid", V::Int(403)), ("amname", text("btree")), ("amtype", text("i"))]);
        }
        "pg_tablespace" => r.add([("oid", V::Int(1663)), ("spcname", text("pg_default")), ("spcowner", V::Int(OWNER))]),
        "pg_tables" => {
            let mut add = |schema: &str, name: &str| {
                let no = V::Bool(false);
                r.add([
                    ("schemaname", text(schema)), ("tablename", text(name)), ("tableowner", user.clone()), ("hasindexes", no.clone()),
                    ("hasrules", no.clone()), ("hastriggers", no.clone()), ("rowsecurity", no),
                ]);
            };
            tables().for_each(|(name, _, _)| add("public", name));
            DEFINITIONS.iter().filter(|d| d.kind == "r").for_each(|d| add(d.schema, d.name));
        }
        "pg_views" => {
            for (name, v) in c.db.views() {
                r.add([("schemaname", text("public")), ("viewname", text(name)), ("viewowner", user.clone()), ("definition", text(definition(v)))]);
            }
            for d in DEFINITIONS.iter().filter(|d| d.kind == "v") {
                r.add([("schemaname", text(d.schema)), ("viewname", text(d.name)), ("viewowner", user.clone())]);
            }
        }
        // Only what is known for sure: this connection.
        "pg_stat_gssapi" => r.add([("pid", pid()), ("gss_authenticated", V::Bool(false)), ("encrypted", V::Bool(false))]),
        "pg_stat_ssl" => r.add([("pid", pid()), ("ssl", V::Bool(false))]),
        "pg_stat_activity" => {
            r.add([
                ("datid", V::Int(DATABASE)), ("datname", database), ("pid", pid()), ("usesysid", V::Int(OWNER)), ("usename", user),
                ("application_name", text(c.settings.get("application_name").map_or(String::new(), |(_, v)| v.to_string()))),
                ("state", text("active")), ("backend_type", text("client backend")),
            ]);
        }
        "pg_stat_all_tables" | "pg_stat_user_tables" => {
            for (name, oid, t) in tables() {
                r.add([("relid", V::Int(oid)), ("schemaname", text("public")), ("relname", text(name)), ("n_live_tup", int(t.rows()))]);
            }
        }
        "pg_settings" => {
            for (name, value) in c.settings.all() {
                r.add([
                    ("name", text(name)), ("setting", text(value)), ("category", text("")), ("short_desc", text("")), ("context", text("user")),
                    ("vartype", text("string")), ("source", text("default")), ("pending_restart", V::Bool(false)),
                ]);
            }
        }
        _ => {}
    }
    r.rows
}

/// PostgreSQL's number for the encoding.
pub const UTF8: i64 = 6;

fn schema_number(name: &str) -> i64 {
    NAMESPACES.iter().find(|(_, n)| *n == name).map_or(0, |(oid, _)| *oid)
}

/// Schema and name of a table.
pub fn table_name<'a>(oid: i64, c: &'a Context) -> Option<(&'static str, &'a str)> {
    let system = || DEFINITIONS.iter().find(|d| i64::from(d.oid) == oid).map(|d| (d.schema, d.name));
    c.tables.iter().find(|(_, n)| **n == oid).map(|(name, _)| ("public", *name)).or_else(system)
}

/// The number of a table by its name, which may have a schema in front and quotes.
pub fn table_number(name: &str, c: &Context) -> Option<i64> {
    let names = split_name(name)?;
    let system = |s: Option<&str>, n: &str| find(s, n).map(|d| i64::from(d.oid));
    let user = |n: &str| c.tables.get(n).copied();
    match &names[..] {
        [n] => system(None, n).or_else(|| user(n)),
        [s, n] if s == "public" => user(n),
        [s, n] => system(Some(s), n),
        _ => None,
    }
}

/// The parts of `public."My table"`.
fn split_name(s: &str) -> Option<Vec<String>> {
    let toks = super::parse::lex(s).ok()?;
    let mut out = vec![];
    for (i, (t, _)) in toks.iter().enumerate() {
        match t {
            super::parse::Tok::Word(w) | super::parse::Tok::Quoted(w) if i % 2 == 0 => out.push(w.clone()),
            super::parse::Tok::Op(".") if i % 2 == 1 => {}
            super::parse::Tok::End if i % 2 == 1 => return Some(out),
            _ => return None,
        }
    }
    None
}

/// Bytes in memory.
pub fn table_size(oid: i64, c: &Context) -> Option<i64> {
    let (schema, name) = table_name(oid, c)?;
    if schema != "public" {
        return Some(0);
    }
    c.db.table(name).map_or(Some(0), |t| Some(t.columns().iter().map(|c| c.heap_bytes() as i64).sum()))
}

/// The query of a view, as clients show it.
fn definition(v: &View) -> String {
    format!(" {};", v.sql)
}

/// That of the view with this number.
pub fn view_definition(oid: i64, c: &Context) -> Option<String> {
    let (schema, name) = table_name(oid, c)?;
    c.db.view(name).filter(|_| schema == "public").map(definition)
}
