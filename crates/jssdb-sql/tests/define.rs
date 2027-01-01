//! CREATE TABLE and DROP TABLE, against results worked out by hand.

mod common;
use common::{db, defined, table_rows};
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_sql::{Defined, ErrorKind, Statement, compile, compile_statement};
use jssdb_storage::{ColumnData, Database, Object, Table, load_csv};
use jssdb_types::Value;

fn table(sql: &str) -> Table {
    match defined(&db(), sql).unwrap_or_else(|e| panic!("{sql}\n{e}")).1 {
        Defined::Created(Object::Table(t)) | Defined::Replaced(Object::Table(t)) => t,
        d => panic!("{sql}\n{d:?}"),
    }
}

fn columns(t: &Table) -> String {
    let field = |f: &jssdb_types::Field| format!("{}:{}{}", f.name, f.type_name(), if f.nullable { "?" } else { "" });
    t.schema().fields.iter().map(field).collect::<Vec<_>>().join(" ")
}

/// The rows in the order in which they are stored.
fn rows(t: &Table) -> Vec<String> {
    let line = |r: Vec<Value>| r.iter().zip(&t.schema().fields).map(|(v, f)| f.show(v)).collect::<Vec<_>>().join(" ");
    table_rows(t).into_iter().map(line).collect()
}

#[test]
fn with_columns() {
    let t = table("create table New (a BIGINT, \"b c\" DOUBLE PRECISION not null, d TEXT NULL, e VARCHAR, f BOOLEAN, \
                   g DATE NOT NULL, h TIMESTAMP, i DECIMAL(15,2), j NUMERIC(4));");
    assert_eq!(columns(&t), "a:i64? b c:f64 d:utf8? e:utf8? f:bool? g:date h:timestamp? i:decimal(18,2)? j:decimal(18,0)?");
    assert_eq!(t.rows(), 0);
    // Words that begin a constraint elsewhere can be names.
    assert_eq!(columns(&table("CREATE TABLE new (primary BIGINT, check TEXT, unique DATE)")), "primary:i64? check:utf8? unique:date?");
}

#[test]
fn from_a_query() {
    let t = table("CREATE TABLE new AS SELECT id, g, p FROM t JOIN (SELECT id AS i, p FROM m) q ON id = i ORDER BY p DESC, id DESC");
    // No column of the result needs a value, though id does in t.
    assert_eq!(columns(&t), "id:i64? g:utf8? p:decimal(18,2)?");
    assert_eq!(rows(&t), ["3 a 10.50", "1 a 10.50", "2 b -0.05"]);
    // Sorted by a column that is not selected and does not get into the table.
    let t = table("CREATE TABLE new AS (SELECT g, d FROM t, e WHERE n = 10 ORDER BY ts LIMIT 2)");
    assert_eq!((columns(&t), rows(&t)), ("g:utf8? d:date?".into(), vec!["a 1969-12-31".into(), "a 2013-07-01".into()]));
    let t = table("CREATE TABLE new AS WITH q AS (SELECT id FROM t UNION SELECT id FROM u) SELECT count(*), max(id) AS id, max(id) AS id FROM q");
    assert_eq!((columns(&t), rows(&t)), ("count(*):i64? id:i64? id_1:i64?".into(), vec!["6 9 9".into()]));
    let t = table("CREATE TABLE new AS SELECT id, x FROM t WHERE id > 100");
    assert_eq!((columns(&t), t.rows()), ("id:i64? x:f64?".into(), 0));
}

#[test]
fn repeated_text_is_encoded_as_when_a_file_is_imported() {
    let mut d = Database::default();
    let lines: String = (0..500).map(|i| format!("{i},{},text number {i}\n", ["north", "south"][i % 2])).collect();
    d.insert("s", load_csv(&format!("i:i64,g:utf8,t:utf8\n{lines}")).unwrap());
    let Defined::Created(Object::Table(t)) = defined(&d, "CREATE TABLE new AS SELECT g, t FROM s").unwrap().1 else { panic!() };
    let encoded: Vec<_> = t.columns().iter().map(|c| matches!(c.data(), ColumnData::Dictionary { .. })).collect();
    assert_eq!(encoded, [true, false]);
}

#[test]
fn tables_that_exist_and_that_do_not() {
    let what = |sql: &str| {
        let (name, d) = defined(&db(), sql).unwrap();
        let d = match d {
            Defined::Unchanged => "unchanged".to_string(),
            Defined::Dropped(_) => "dropped".into(),
            Defined::Created(t) => format!("created with {}", t.rows()),
            Defined::Replaced(t) => format!("replaced with {}", t.rows()),
            d @ Defined::Altered(..) => format!("{d:?}"),
        };
        format!("{name} {d}")
    };
    assert_eq!(what("CREATE TABLE IF NOT EXISTS t (a BIGINT)"), "t unchanged");
    assert_eq!(what("CREATE TABLE IF NOT EXISTS t AS SELECT 1 / 0 AS a FROM u"), "t unchanged");
    assert_eq!(what("CREATE TABLE IF NOT EXISTS new AS SELECT id FROM u"), "new created with 4");
    assert_eq!(what("CREATE OR REPLACE TABLE new (a BIGINT)"), "new created with 0");
    assert_eq!(what("CREATE OR REPLACE TABLE t (a BIGINT)"), "t replaced with 0");
    // The query still sees the old table.
    assert_eq!(what("CREATE OR REPLACE TABLE t AS SELECT id FROM t WHERE id > 2"), "t replaced with 3");
    assert_eq!(what("DROP TABLE \"Odd Name\""), "Odd Name dropped");
    assert_eq!(what("DROP TABLE IF EXISTS t;"), "t dropped");
    assert_eq!(what("DROP TABLE IF EXISTS new"), "new unchanged");
}

#[test]
fn what_is_refused() {
    use ErrorKind::{Semantic, Syntax, Unsupported};
    for (sql, kind, part) in [
        ("CREATE", Syntax, "expected TABLE"),
        ("CREATE t (a BIGINT)", Syntax, "expected TABLE"),
        ("CREATE TABLE new", Syntax, "expected '('"),
        ("CREATE TABLE new ()", Syntax, "a column name"),
        ("CREATE TABLE new (a)", Syntax, "a type name"),
        ("CREATE TABLE new (a BIGINT,)", Syntax, "a column name"),
        ("CREATE TABLE new (a BIGINT", Syntax, "expected ')'"),
        ("CREATE TABLE new (a BIGINT NOT)", Syntax, "expected NULL"),
        ("CREATE TABLE new (a BIGINT NULL NOT NULL)", Syntax, "given twice"),
        ("CREATE TABLE new (a BIGINT) x", Syntax, "expected end"),
        ("CREATE TABLE new AS", Syntax, "expected SELECT"),
        ("CREATE TABLE new AS INSERT INTO t VALUES (1)", Syntax, "expected SELECT"),
        ("CREATE OR TABLE new (a BIGINT)", Syntax, "expected REPLACE"),
        ("CREATE TABLE IF EXISTS new (a BIGINT)", Unsupported, "EXISTS"),
        ("CREATE OR REPLACE TABLE IF NOT EXISTS new (a BIGINT)", Syntax, "exclude each other"),
        ("CREATE TABLE t (a BIGINT)", Semantic, "table 't' exists"),
        ("CREATE TABLE t AS SELECT id FROM u", Semantic, "table 't' exists"),
        ("CREATE TABLE new (a BIGINT, b DATE, a TEXT)", Semantic, "column 'a' is named twice"),
        ("CREATE TABLE new AS SELECT nope FROM t", Semantic, "unknown column 'nope'"),
        ("CREATE TABLE new AS SELECT * FROM new", Semantic, "unknown table 'new'"),
        ("CREATE TABLE new (a INTEGER)", Unsupported, "write BIGINT"),
        ("CREATE TABLE new (a VARCHAR(20))", Unsupported, "a length"),
        ("CREATE TABLE new (a JSON)", Unsupported, "type 'JSON'"),
        ("CREATE TABLE new (a BIGINT PRIMARY KEY)", Unsupported, "PRIMARY"),
        ("CREATE TABLE new (a BIGINT NOT NULL DEFAULT 0)", Unsupported, "DEFAULT"),
        ("CREATE TABLE new (a BIGINT, PRIMARY KEY (a))", Unsupported, "PRIMARY"),
        ("CREATE TABLE new (a BIGINT, CONSTRAINT x UNIQUE (a))", Unsupported, "CONSTRAINT"),
        ("CREATE TABLE new (a BIGINT, CHECK (a > 0))", Unsupported, "CHECK"),
        ("CREATE TABLE new (a BIGINT) AS SELECT id FROM t", Unsupported, "both columns and AS"),
        ("CREATE TABLE a.new (a BIGINT)", Unsupported, "schema-qualified"),
        ("CREATE TEMP TABLE new (a BIGINT)", Unsupported, "CREATE TEMP"),
        ("CREATE INDEX new ON t (id)", Unsupported, "CREATE INDEX"),
        ("DROP t", Syntax, "expected TABLE"),
        ("DROP TABLE", Syntax, "a table name"),
        ("DROP TABLE IF NOT EXISTS t", Syntax, "expected EXISTS"),
        ("DROP TABLE new", Semantic, "unknown table 'new'"),
        ("DROP TABLE t, u", Unsupported, "several names"),
        ("DROP INDEX i", Unsupported, "DROP INDEX"),
    ] {
        let e = compile_statement(sql, &db()).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    }
    assert_eq!(compile("DROP TABLE t", &db()).unwrap_err().kind, Unsupported);
    let e = defined(&db(), "CREATE TABLE new AS SELECT 1 / (id - 1) AS a FROM t").unwrap_err();
    assert!(e.to_string().contains("zero"), "{e}");
}

/// Between compiling and preparing, others may create, replace and drop tables.
#[test]
fn a_statement_that_no_longer_fits_is_refused() {
    let run = |sql: &str, now: &Database| {
        let Statement::Define(c) = compile_statement(sql, &db()).unwrap() else { panic!() };
        c.prepare(now, |p, d| execute(p, d, Backend::Vectorized(VectorOptions::default()), Limits::default()).map(|r| r.rows))
    };
    let mut now = db();
    now.insert("new", db().table("u").unwrap().clone());
    now.insert("t", db().table("m").unwrap().clone());
    now.remove("u");
    let fails = |sql: &str, part: &str| {
        let e = run(sql, &now).expect_err(sql).to_string();
        assert!(e.contains(part), "{sql}\n{e}");
    };
    fails("CREATE TABLE new (a BIGINT)", "table 'new' exists");
    fails("CREATE TABLE other AS SELECT id FROM t", "'t'");
    fails("CREATE TABLE other AS SELECT id FROM u", "'u'");
    fails("DROP TABLE u", "no table 'u'");
    assert!(matches!(run("CREATE TABLE IF NOT EXISTS new AS SELECT id FROM u", &now), Ok(Defined::Unchanged)));
    assert!(matches!(run("CREATE OR REPLACE TABLE new (a BIGINT)", &now), Ok(Defined::Replaced(_))));
    assert!(matches!(run("CREATE OR REPLACE TABLE u (a BIGINT)", &now), Ok(Defined::Created(_))));
    assert!(matches!(run("DROP TABLE IF EXISTS u", &now), Ok(Defined::Unchanged)));
}
