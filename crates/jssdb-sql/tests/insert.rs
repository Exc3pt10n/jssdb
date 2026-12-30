//! INSERT, against results worked out by hand.

mod common;
use common::{added, db, table_rows};
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_sql::{ErrorKind, Statement, compile, compile_statement};
use jssdb_types::Value;

/// The new rows in the order in which they are stored.
fn new(sql: &str) -> Vec<String> {
    let (_, t) = added(&db(), sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    let line = |r: Vec<Value>| r.iter().zip(&t.schema().fields).map(|(v, f)| f.show(v)).collect::<Vec<_>>().join(" ");
    table_rows(&t).into_iter().map(line).collect()
}

#[test]
fn values() {
    assert_eq!(new("INSERT INTO u VALUES (7, 'x', 1.5)"), ["7 x 1.5"]);
    assert_eq!(new("insert into u values (7, NULL, 1), (-8, '', -2e0), (+9, 'it''s', 1 / 2.0);"), ["7 NULL 1.0", "-8  -2.0", "9 it's 0.5"]);
    // Columns by name, in any order. The others become NULL.
    assert_eq!(new("INSERT INTO t (g, id) VALUES ('a', 6), (NULL, 7)"), ["6 a NULL NULL NULL", "7 NULL NULL NULL NULL"]);
    assert_eq!(new("INSERT INTO \"Odd Name\" (\"a\"\"b\", \"select\") VALUES (1, 2)"), ["2 1"]);
    // Expressions, computed only where they stand.
    assert_eq!(new("INSERT INTO t VALUES (1 + 2 * 3, substring('abc', 2), -(4), CASE WHEN 1 > 2 THEN 1 END, NOT NULL IS NULL), (1, 'k', 2, 3, TRUE)"),
        ["7 bc -4 NULL false", "1 k 2 3.0 true"]);
    assert_eq!(new("INSERT INTO m VALUES (1, 1.5, '0.25'), (2, 3, NULL), (3, 0.1 + 0.2, 1)"), ["1 1.50 0.250", "2 3.00 NULL", "3 0.30 1.000"]);
    assert_eq!(new("INSERT INTO e VALUES ('2020-02-29', '2020-02-29 10:00:00'), (DATE '2020-01-31' + INTERVAL 1 MONTH, DATE '2020-01-01')"),
        ["2020-02-29 2020-02-29 10:00:00", "2020-02-29 2020-01-01 00:00:00"]);
}

/// More computed values than one plan holds, with literals in between.
#[test]
fn many_values() {
    let rows: Vec<_> = (0..3000).map(|i| format!("({i}, 'g{i}', {i} * 2 + 1.0)")).collect();
    let want: Vec<_> = (0..3000).map(|i| format!("{i} g{i} {}.0", i * 2 + 1)).collect();
    assert_eq!(new(&format!("INSERT INTO u VALUES {}", rows.join(", "))), want);
    let long = format!("INSERT INTO t (id, n) VALUES (1, {}), (2, {0}), (3, {0})", vec!["1"; 60].join(" + "));
    assert_eq!(new(&long), ["1 NULL 60 NULL NULL", "2 NULL 60 NULL NULL", "3 NULL 60 NULL NULL"]);
}

#[test]
fn queries() {
    assert_eq!(new("INSERT INTO u SELECT * FROM u WHERE id = 3 ORDER BY w DESC"), ["3 d 3.0", "3 c 2.0"]);
    assert_eq!(new("INSERT INTO u (w, id) SELECT id, n FROM t WHERE n > 30 ORDER BY id"), ["40 NULL 4.0", "50 NULL 5.0"]);
    // The order stays with a conversion too, and with a key that is not inserted.
    assert_eq!(new("INSERT INTO t (id, x) SELECT id, id FROM t WHERE n > 0 ORDER BY n DESC"),
        ["5 NULL NULL 5.0 NULL", "4 NULL NULL 4.0 NULL", "3 NULL NULL 3.0 NULL", "1 NULL NULL 1.0 NULL"]);
    assert_eq!(new("INSERT INTO t (id, x) SELECT id, id FROM t ORDER BY n DESC NULLS FIRST LIMIT 2"), ["2 NULL NULL 2.0 NULL", "5 NULL NULL 5.0 NULL"]);
    assert_eq!(new("INSERT INTO m SELECT id, id, NULL FROM t WHERE id = 1"), ["1 1.00 NULL"]);
    assert_eq!(new("INSERT INTO e (SELECT ts, d FROM e WHERE ts IS NOT NULL ORDER BY d)"), ["1969-12-31 1969-12-31 00:00:00", "2013-07-01 2013-07-01 00:00:00"]);
    assert_eq!(new("INSERT INTO u(id, w) (SELECT 1 AS a, 2 AS b FROM empty) UNION ALL (SELECT 3, w FROM u WHERE w = 4.0)"), ["3 NULL 4.0"]);
    assert_eq!(new("INSERT INTO u (id, w) WITH q AS (SELECT count(*) AS c FROM t) SELECT c, c FROM q"), ["5 NULL 5.0"]);
    assert_eq!(new("INSERT INTO t SELECT * FROM t WHERE id > 100"), [""; 0]);
}

#[test]
fn what_is_refused() {
    use ErrorKind::{Semantic, Syntax, Unsupported};
    for (sql, kind, part) in [
        ("INSERT t VALUES (1)", Syntax, "expected INTO"),
        ("INSERT INTO t", Syntax, "expected VALUES or SELECT"),
        ("INSERT INTO t (id)", Syntax, "expected VALUES or SELECT"),
        ("INSERT INTO t () VALUES (1)", Syntax, "a column name"),
        ("INSERT INTO t VALUES", Syntax, "expected '('"),
        ("INSERT INTO t VALUES ()", Syntax, "expected an expression"),
        ("INSERT INTO t (id) VALUES (1),", Syntax, "expected '('"),
        ("INSERT INTO t (id) VALUES (1) (2)", Syntax, "expected end"),
        ("INSERT INTO nope VALUES (1)", Semantic, "unknown table 'nope'"),
        ("INSERT INTO t (id, nope) VALUES (1, 2)", Semantic, "unknown column 'nope'"),
        ("INSERT INTO t (id, id) VALUES (1, 2)", Semantic, "named twice"),
        ("INSERT INTO t (n) VALUES (1)", Semantic, "'id' needs a value"),
        ("INSERT INTO t VALUES (1, 'a')", Semantic, "5 columns need a value, but there are 2"),
        ("INSERT INTO t (id) VALUES (1), (2, 3)", Semantic, "1 columns need a value, but there are 2"),
        ("INSERT INTO t SELECT id FROM t", Semantic, "but the query has 1"),
        ("INSERT INTO t (id) VALUES (n)", Semantic, "unknown column 'n'"),
        ("INSERT INTO t (id) VALUES (max(1))", Semantic, "not allowed in VALUES"),
        ("INSERT INTO t (id) VALUES ((SELECT max(id) FROM t))", Unsupported, "a subquery as a value"),
        ("INSERT INTO t (id) VALUES (1.5)", Unsupported, "CAST from f64 to i64"),
        ("INSERT INTO t (id) SELECT g FROM t", Unsupported, "CAST from utf8 to i64"),
        ("INSERT INTO m (id, p) VALUES (1, 0.001)", Unsupported, "CAST from f64 to decimal"),
        ("INSERT INTO e (d) VALUES ('soon')", Semantic, "not a date"),
        ("INSERT INTO t (id, n) VALUES (1, DEFAULT)", Unsupported, "DEFAULT"),
        ("INSERT INTO t DEFAULT VALUES", Unsupported, "DEFAULT VALUES"),
        ("INSERT INTO t (id) VALUES (1) RETURNING id", Unsupported, "RETURNING"),
        ("INSERT INTO t (id) VALUES (1) ON CONFLICT DO NOTHING", Unsupported, "ON in INSERT"),
        ("INSERT INTO a.t VALUES (1)", Unsupported, "schema-qualified"),
        ("INSERT INTO t (id) VALUES (1); SELECT id FROM t", Syntax, "expected end"),
    ] {
        let e = compile_statement(sql, &db()).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    }
    let e = compile("INSERT INTO t (id) VALUES (1)", &db()).unwrap_err();
    assert!(e.kind == ErrorKind::Unsupported && e.message.contains("only be read"), "{e}");
    for (sql, part) in [
        ("INSERT INTO t (id) VALUES (1), (NULL)", "NULL in non-nullable column 'id'"),
        ("INSERT INTO t (id) SELECT n FROM t", "NULL in non-nullable column 'id'"),
        ("INSERT INTO t (id) VALUES (1), (1 / 0)", "zero"),
        ("INSERT INTO t (id) SELECT 1 / (id - 1) FROM t", "zero"),
        ("INSERT INTO m (id, p) SELECT 1, 9223372036854775807 FROM t", "overflow"),
    ] {
        let e = added(&db(), sql).expect_err(sql).to_string();
        assert!(e.contains(part), "{sql}\n{e}");
    }
}

/// `prepare` notices a table that has changed since.
#[test]
fn a_changed_schema_is_refused() {
    let Statement::Insert(i) = compile_statement("INSERT INTO u VALUES (1, NULL, 2)", &db()).unwrap() else { panic!() };
    let run = |d: &jssdb_storage::Database| i.prepare(d, |p, d| execute(p, d, Backend::Vectorized(VectorOptions::default()), Limits::default()).map(|r| r.rows));
    let mut d = db();
    d.insert("u", d.table("m").unwrap().clone());
    assert!(run(&d).unwrap_err().to_string().contains("'u' is gone or was changed"));
    d.remove("u");
    assert!(run(&d).is_err());
    assert_eq!(run(&db()).unwrap().rows(), 1);
}
