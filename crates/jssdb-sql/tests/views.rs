//! Views, against results worked out by hand and against the query that they stand for.

mod common;
use common::{db, defined, run};
use jssdb_sql::{Defined, ErrorKind, Statement, check_views, compile, compile_statement, view_fields};
use jssdb_storage::Database;

/// Execute CREATE and DROP.
fn change(d: &mut Database, sql: &str) -> Result<Defined, String> {
    let (name, done) = defined(d, sql).map_err(|e| e.to_string())?;
    done.switches(&name).into_iter().for_each(|(n, o)| d.put(&n, o));
    Ok(done)
}

fn with(statements: &[&str]) -> Database {
    let mut d = db();
    statements.iter().for_each(|s| drop(change(&mut d, s).unwrap_or_else(|e| panic!("{s}\n{e}"))));
    d
}

fn rows(d: &Database, sql: &str) -> Vec<String> {
    let r = run(d, sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let line = |r: &Vec<_>| r.iter().map(|v: &jssdb_types::Value| v.to_string()).collect::<Vec<_>>().join(" ");
    r.rows.iter().map(line).collect()
}

fn names(d: &Database, view: &str) -> Vec<String> {
    view_fields(view, d).unwrap().into_iter().map(|f| f.name).collect()
}

#[test]
fn a_view_is_read_like_its_query() {
    let d = with(&[
        "CREATE VIEW v AS SELECT id, g, n * 2 AS double FROM t WHERE id > 1;",
        "create view w (key, \"the sum\") as (select g, sum(double) from v group by g)",
        "CREATE VIEW top AS SELECT id FROM t ORDER BY id DESC LIMIT 2",
        "CREATE VIEW dates AS SELECT d, p FROM e, m WHERE id = 1",
    ]);
    assert_eq!(rows(&d, "SELECT * FROM v ORDER BY id"), ["2 b NULL", "3 a 60", "4 NULL 80", "5 b 100"]);
    assert_eq!(rows(&d, "SELECT key, \"the sum\" FROM w ORDER BY key"), ["a 60", "b 100", "NULL 80"]);
    assert_eq!(rows(&d, "SELECT id FROM top ORDER BY id"), ["4", "5"]);
    // Twice, under other names, joined with a table, and in a subquery.
    assert_eq!(rows(&d, "SELECT a.id, b.x FROM v a JOIN v b (x) ON a.id = b.x JOIN t ON t.id = a.id WHERE a.id IN (SELECT id FROM top) ORDER BY 1"), ["4 4", "5 5"]);
    // A name of the statement hides a view.
    assert_eq!(rows(&d, "WITH v AS (SELECT 7 AS id FROM empty UNION SELECT 8 FROM m) SELECT id FROM v"), ["8"]);
    // Types behind the integers are known.
    let fields = view_fields("dates", &d).unwrap();
    assert_eq!(fields.iter().map(|f| f.type_name().into_owned()).collect::<Vec<_>>(), ["date", "decimal(18,2)"]);
    assert_eq!(rows(&d, "SELECT count(*) FROM dates WHERE d >= '2013-07-01' AND p = 10.5"), ["2"]);
}

/// Definitions of recursions have numbers, and a view and the query around it count on their own.
#[test]
fn recursions_in_views_and_around_them() {
    let d = with(&["CREATE VIEW v AS WITH RECURSIVE r (i) AS (SELECT id FROM t WHERE id = 1 UNION ALL SELECT i + 1 FROM r WHERE i < 3) SELECT i FROM r",
        "CREATE VIEW w AS WITH RECURSIVE r (i) AS (SELECT id FROM t WHERE id = 5 UNION ALL SELECT i - 1 FROM r WHERE i > 3) SELECT i FROM r"]);
    let q = "WITH RECURSIVE r (i) AS (SELECT id * 10 FROM t WHERE id = 1 UNION ALL SELECT i + 10 FROM r WHERE i < 20) \
             SELECT 'q', i FROM r UNION ALL SELECT 'v', i FROM v UNION ALL SELECT 'w', w.i FROM w JOIN v ON w.i = v.i ORDER BY 1, 2";
    assert_eq!(rows(&d, q), ["q 10", "q 20", "v 1", "v 2", "v 3", "w 3"]);
}

#[test]
fn creating_replacing_and_dropping() {
    let mut d = with(&["CREATE VIEW v AS SELECT id FROM t"]);
    assert!(matches!(change(&mut d, "CREATE VIEW IF NOT EXISTS v AS SELECT g FROM t"), Ok(Defined::Unchanged)));
    assert_eq!(names(&d, "v"), ["id"]);
    assert!(matches!(change(&mut d, "CREATE OR REPLACE VIEW v AS SELECT g FROM t"), Ok(Defined::Replaced(_))));
    assert_eq!(names(&d, "v"), ["g"]);
    assert!(matches!(change(&mut d, "CREATE OR REPLACE VIEW w AS SELECT * FROM v"), Ok(Defined::Created(_))));
    // It follows the table, also with a star.
    change(&mut d, "CREATE OR REPLACE VIEW star AS SELECT * FROM u").unwrap();
    change(&mut d, "CREATE OR REPLACE TABLE u AS SELECT id, id AS other FROM t").unwrap();
    assert_eq!(names(&d, "star"), ["id", "other"]);
    assert!(matches!(change(&mut d, "DROP VIEW IF EXISTS nope"), Ok(Defined::Unchanged)));
    assert!(matches!(change(&mut d, "DROP VIEW w RESTRICT"), Ok(Defined::Dropped(more, _)) if more.is_empty()));
    assert!(d.object("w").is_none());
    // The query of a new table can read a view.
    change(&mut d, "CREATE TABLE new AS SELECT * FROM v").unwrap();
    assert_eq!(rows(&d, "SELECT count(*), count(g) FROM new"), ["5 4"]);
}

#[test]
fn what_a_view_needs_stays() {
    let mut d = with(&["CREATE VIEW v AS SELECT id, g FROM t", "CREATE VIEW w AS SELECT g FROM v", "CREATE VIEW other AS SELECT id FROM u"]);
    for (sql, part) in [
        ("DROP TABLE t", "the view 'v' needs 't'; drop it first, or write CASCADE"),
        ("DROP VIEW v", "the view 'w' needs 'v'"),
        ("CREATE OR REPLACE TABLE t AS SELECT id FROM t", "would break a view: view 'v': unknown column 'g'"),
        ("CREATE OR REPLACE TABLE t (id BIGINT)", "view 'v'"),
        ("CREATE OR REPLACE VIEW v AS SELECT id FROM t", "view 'w': unknown column 'g'"),
        ("CREATE OR REPLACE VIEW v AS SELECT g FROM w", "reads itself"),
        ("CREATE OR REPLACE VIEW v AS SELECT * FROM v", "reads itself"),
    ] {
        let e = change(&mut d, sql).expect_err(sql);
        assert!(e.contains(part), "{sql}\n{e}");
    }
    // What the views do not need may go.
    change(&mut d, "CREATE OR REPLACE TABLE t AS SELECT id, g FROM t").unwrap();
    let Ok(Defined::Dropped(more, _)) = change(&mut d, "DROP TABLE t CASCADE") else { panic!() };
    assert_eq!(more, ["v", "w"]);
    assert_eq!(d.views().map(|(n, _)| n).collect::<Vec<_>>(), ["other"]);
    // One that is broken already, by a program that does not ask, is in nobody's way.
    d.remove("u");
    assert!(compile("SELECT * FROM other", &d).unwrap_err().message.contains("view 'other': unknown table 'u'"));
    change(&mut d, "DROP TABLE m").unwrap();
    change(&mut d, "CREATE TABLE u (id TEXT)").unwrap();
    assert_eq!(names(&d, "other"), ["id"]);
    // For changes by other ways.
    assert!(check_views(&d, &[("u".into(), None)]).is_err());
    check_views(&d, &[("u".into(), None), ("other".into(), None)]).unwrap();
}

#[test]
fn what_is_refused() {
    use ErrorKind::{Semantic, Syntax, Unsupported};
    let d = with(&["CREATE VIEW v AS SELECT id, g FROM t"]);
    for (sql, kind, part) in [
        ("CREATE VIEW v AS SELECT id FROM t", Semantic, "view 'v' exists"),
        ("CREATE VIEW t AS SELECT id FROM u", Semantic, "table 't' exists"),
        ("CREATE OR REPLACE VIEW t AS SELECT id FROM u", Semantic, "table 't' exists"),
        ("CREATE OR REPLACE TABLE v (a BIGINT)", Semantic, "view 'v' exists"),
        ("CREATE TABLE IF NOT EXISTS v (a BIGINT)", Semantic, "view 'v' exists"),
        ("CREATE OR REPLACE TABLE v AS FROM 'x.csv'", Semantic, "view 'v' exists"),
        ("DROP TABLE v", Semantic, "'v' is a view; write DROP VIEW"),
        ("DROP TABLE IF EXISTS v", Semantic, "'v' is a view"),
        ("DROP VIEW t", Semantic, "'t' is a table; write DROP TABLE"),
        ("DROP VIEW nope", Semantic, "unknown view 'nope'"),
        ("INSERT INTO v VALUES (1, 'a')", Semantic, "'v' is a view; only the tables"),
        ("UPDATE v SET id = 1", Semantic, "'v' is a view"),
        ("DELETE FROM v", Semantic, "'v' is a view"),
        ("COPY v FROM 'x.csv'", Semantic, "'v' is a view"),
        ("CREATE VIEW x (a, b) AS SELECT id FROM t", Semantic, "more column names"),
        ("CREATE VIEW x AS SELECT nope FROM t", Semantic, "unknown column 'nope'"),
        ("CREATE VIEW x AS SELECT id FROM x", Semantic, "unknown table 'x'"),
        ("CREATE VIEW x", Syntax, "expected AS"),
        ("CREATE VIEW x AS", Syntax, "expected SELECT"),
        ("CREATE VIEW x AS DELETE FROM t", Syntax, "expected SELECT"),
        ("CREATE VIEW x AS SELECT id FROM t WITH CHECK OPTION", Unsupported, "CHECK OPTION"),
        ("CREATE VIEW a.x AS SELECT id FROM t", Unsupported, "schema-qualified"),
        ("CREATE MATERIALIZED VIEW x AS SELECT id FROM t", Unsupported, "MATERIALIZED"),
        ("CREATE TEMP VIEW x AS SELECT id FROM t", Unsupported, "TEMP"),
        ("CREATE RECURSIVE VIEW x (a) AS SELECT id FROM t", Syntax, "expected TABLE"),
    ] {
        let e = compile_statement(sql, &d).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    }
    // A mistake in the query is shown where it is.
    assert_eq!(compile_statement("CREATE VIEW x AS\nSELECT nope FROM t", &d).unwrap_err().line, 2);
    // Two columns of one name have no meaning for who reads the view by name.
    assert_eq!(names(&with(&["CREATE VIEW x AS SELECT id, id FROM t"]), "x"), ["id", "id_1"]);
    // Each view reads the one before it.
    let mut deep = db();
    let mut made = 0;
    let e = loop {
        let from = if made == 0 { "t".into() } else { format!("v{}", made - 1) };
        let sql = format!("CREATE VIEW v{made} AS SELECT id FROM {from}");
        match compile_statement(&sql, &deep) {
            Ok(Statement::Define(_)) => match change(&mut deep, &sql) {
                Ok(_) => made += 1,
                Err(e) => break e,
            },
            r => break r.expect_err("no other statement").message,
        }
    };
    assert!(made > 20 && e.contains("deeper"), "{made} {e}");
}

/// Each of the views reads the one before it twice, so the plan would double every time.
#[test]
fn a_few_views_cannot_make_a_plan_of_any_size() {
    let mut d = db();
    for i in 0..30 {
        let from = if i == 0 { "t".into() } else { format!("v{}", i - 1) };
        let sql = format!("CREATE VIEW v{i} AS SELECT a.id FROM {from} a JOIN {from} b ON a.id = b.id");
        if let Err(e) = compile_statement(&sql, &d) {
            assert_eq!(e.kind, ErrorKind::TooLarge, "{e}");
            return;
        }
        if change(&mut d, &sql).is_err() {
            return;
        }
    }
    panic!("no limit");
}
