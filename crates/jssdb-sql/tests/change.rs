//! DELETE and UPDATE, against results worked out by hand.

mod common;
use common::{changed, db, prepare};
use jssdb_execution::{Backend, Limits, execute};
use jssdb_sql::{ErrorKind, Statement, compile, compile_statement};
use jssdb_storage::{Database, Table, load_csv};
use jssdb_types::{Schema, Value};

fn lines(t: &Table) -> Vec<String> {
    let cell = |r: usize| move |(c, f): (&jssdb_storage::Column, &jssdb_types::Field)| f.show(&c.get(r));
    (0..t.rows()).map(|r| t.columns().iter().zip(&t.schema().fields).map(cell(r)).collect::<Vec<_>>().join(" ")).collect()
}

fn after(sql: &str) -> Vec<String> {
    lines(&changed(&db(), sql).unwrap_or_else(|e| panic!("{sql}\n{e}")))
}

fn ids(sql: &str) -> String {
    after(sql).iter().map(|l| l.split(' ').next().unwrap()).collect::<Vec<_>>().join(" ")
}

#[test]
fn delete_takes_rows_for_which_the_condition_is_true() {
    assert_eq!(ids("DELETE FROM t WHERE n > 10"), "1 2");
    // Not those for which it is NULL.
    assert_eq!(ids("DELETE FROM t WHERE g = 'a'"), "2 4 5");
    assert_eq!(ids("DELETE FROM t WHERE NOT g = 'a'"), "1 3 4");
    assert_eq!(ids("DELETE FROM t WHERE NULL"), "1 2 3 4 5");
    assert_eq!(ids("delete from t as a where a.id between 2 and 4;"), "1 5");
    assert_eq!(ids("DELETE FROM t a WHERE id = 1 OR a.b"), "2 3 5");
    assert_eq!(ids("DELETE FROM t"), "");
    assert_eq!(ids("DELETE FROM empty WHERE id = 1"), "");
    assert_eq!(after("DELETE FROM \"Odd Name\" WHERE \"select\" = 7 AND \"a\"\"b\" = 9"), ["7 8"]);
    // A part of AND sees only rows that passed those before it.
    assert_eq!(ids("DELETE FROM t WHERE id <> 1 AND 10 / (id - 1) = 10"), "1 3 4 5");
}

#[test]
fn update_uses_old_values_and_puts_changed_rows_at_the_end() {
    let want = ["1 a 10 0.5 true", "3 a 30 NULL NULL", "2 b 1002 1.5 false", "4 NULL 1004 -2.0 true", "5 b 1005 4.0 false"];
    assert_eq!(after("UPDATE t SET n = 1000 + id WHERE g IS NULL OR g = 'b'"), want);
    assert_eq!(after("UPDATE t SET id = n, n = id WHERE id = 1")[4], "10 a 1 0.5 true");
    assert_eq!(after("UPDATE t a SET g = 'x', n = NULL, x = a.id, b = NOT a.b WHERE a.id = 5")[4], "5 x NULL 5.0 true");
    assert_eq!(after("UPDATE t SET g = CASE WHEN n > 20 THEN 'big' ELSE g END").len(), 5);
    assert_eq!(after("UPDATE t SET n = 1 WHERE id = 77"), after("DELETE FROM t WHERE id = 77"));
    // Errors count only for rows that are changed.
    assert_eq!(after("UPDATE t SET n = 10 / (id - 1) WHERE id > 4")[4], "5 b 2 4.0 false");
}

#[test]
fn new_values_are_converted_like_by_cast() {
    assert_eq!(after("UPDATE m SET p = 3, r = 0.5 WHERE id = 1")[2], "1 3.00 0.500");
    assert_eq!(after("UPDATE m SET p = p + id, r = '0.25' WHERE id = 3")[2], "3 13.50 0.250");
    assert_eq!(after("UPDATE e SET d = '2020-02-29', ts = d WHERE d = '2013-07-02'")[2], "2020-02-29 2013-07-02 00:00:00");
    assert_eq!(after("UPDATE e SET d = ts WHERE ts IS NOT NULL")[1], "2013-07-01 2013-07-01 10:59:59.5");
    assert_eq!(after("UPDATE u SET w = id WHERE id = 1")[3], "1 a 1.0");
}

#[test]
fn what_is_refused() {
    use ErrorKind::{Semantic, Syntax, Unsupported};
    for (sql, kind, part) in [
        ("DELETE t", Syntax, "expected FROM"),
        ("DELETE FROM nope", Semantic, "unknown table 'nope'"),
        ("DELETE FROM t WHERE nope = 1", Semantic, "nope"),
        ("DELETE FROM t a WHERE t.id = 1", Semantic, "'t.id'"),
        ("DELETE FROM t WHERE n", Semantic, "expected a condition"),
        ("DELETE FROM t WHERE sum(n) > 1", Semantic, "aggregates are not allowed in WHERE"),
        ("DELETE FROM t WHERE id = 1 id = 2", Syntax, "expected end"),
        ("DELETE FROM t RETURNING *", Unsupported, "RETURNING"),
        ("DELETE FROM t WHERE id = 1 RETURNING id", Unsupported, "RETURNING"),
        ("DELETE FROM t LIMIT 2", Unsupported, "LIMIT in DELETE"),
        ("DELETE FROM t USING u WHERE t.id = u.id", Unsupported, "USING"),
        ("DELETE FROM t WHERE id IN (SELECT id FROM u)", Unsupported, "subqueries in DELETE and UPDATE"),
        ("DELETE FROM t WHERE b OR id = (SELECT max(id) FROM t)", Unsupported, "subqueries in DELETE and UPDATE"),
        ("UPDATE t SET n = row_number() OVER (ORDER BY id)", Semantic, "window functions are not allowed in DELETE and UPDATE"),
        ("DELETE FROM t WHERE count(*) OVER () > 1", Semantic, "window functions are not allowed in DELETE and UPDATE"),
        ("UPDATE t SET n = 1 + (SELECT max(id) FROM u)", Unsupported, "subqueries in DELETE and UPDATE"),
        ("WITH a AS (SELECT id FROM t) DELETE FROM t", Syntax, "expected SELECT"),
        ("DELETE FROM a.t", Unsupported, "schema-qualified"),
        ("DELETE FROM t; DELETE FROM u", Syntax, "expected end"),
        ("DELETE FROM t WHERE \"row number\" = 1", Semantic, "unknown column 'row number'"),
        ("UPDATE t", Syntax, "expected SET"),
        ("UPDATE t SET", Syntax, "a column name"),
        ("UPDATE t SET n", Syntax, "expected '='"),
        ("UPDATE t SET nope = 1", Semantic, "unknown column 'nope'"),
        ("UPDATE t SET n = nope", Semantic, "unknown column 'nope'"),
        ("UPDATE t SET n = 1, n = 2", Semantic, "set twice"),
        ("UPDATE t SET n = max(n)", Semantic, "aggregates are not allowed in SET"),
        ("UPDATE t SET n = x", Unsupported, "CAST from f64 to i64"),
        ("UPDATE t SET n = 'a'", Unsupported, "CAST from utf8 to i64"),
        ("UPDATE t SET n = 1 FROM u", Unsupported, "FROM in UPDATE"),
        ("UPDATE e SET d = 'soon'", Semantic, "not a date"),
    ] {
        let e = compile_statement(sql, &db()).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    }
    // Where only reading is meant.
    for sql in ["DELETE FROM t", "UPDATE t SET n = 1"] {
        let e = compile(sql, &db()).unwrap_err();
        assert!(e.kind == ErrorKind::Unsupported && e.message.contains("only be read"), "{e}");
    }
    for (sql, part) in [
        ("UPDATE t SET id = NULL", "NULL in non-nullable column 'id'"),
        ("UPDATE t SET id = n", "NULL in non-nullable column 'id'"),
        ("UPDATE t SET n = 1 / (id - 1)", "zero"),
        ("DELETE FROM t WHERE 1 / (id - 1) = 1", "zero"),
        ("UPDATE t SET n = n * 9223372036854775807", "overflow"),
    ] {
        let e = prepare(&db(), sql).expect_err(sql).to_string();
        assert!(e.contains(part), "{sql}\n{e}");
    }
}

/// Tables are searched in pieces of 2^20 rows.
#[test]
fn rows_across_pieces() {
    let n = (1 << 20) + 1000;
    let csv: String = (0..n).map(|i| format!("{i},{}\n", i % 3)).collect();
    let mut d = Database::default();
    d.insert("t", load_csv(&format!("id:i64,k:i64\n{csv}")).unwrap());
    let edge = 1 << 20;
    let sql = format!("UPDATE t SET k = k + 10 WHERE id BETWEEN {} AND {} OR id = 7", edge - 2, edge + 1);
    let (_, r) = prepare(&d, &sql).unwrap();
    assert_eq!(r.removed, [7..8, edge - 2..edge + 2]);
    assert_eq!(r.rows(), 5);
    let want: Vec<_> = [7, edge - 2, edge - 1, edge, edge + 1].map(|i| vec![Value::Int64(i as i64), Value::Int64((i % 3 + 10) as i64)]).into();
    assert_eq!(common::table_rows(&r.added), want);
    let all = prepare(&d, "DELETE FROM t").unwrap().1;
    assert_eq!((all.removed.len(), all.rows()), (1, n));
}

/// `prepare` notices a table that has changed since, also if it has the same columns in another order.
#[test]
fn a_changed_schema_is_refused() {
    let d = db();
    let old = d.table("t").unwrap();
    let fields = old.schema().fields.iter().rev().cloned().collect();
    let new = Table::new(Schema::new(fields), old.columns().iter().rev().cloned().collect()).unwrap();
    for sql in ["DELETE FROM t WHERE id = 1", "UPDATE t SET n = id"] {
        let Statement::Change(c) = compile_statement(sql, &d).unwrap() else { panic!() };
        let run = |t: &Table| c.prepare(t, |p, d| execute(p, d, Backend::Reference, Limits::default()).map(|r| r.rows));
        assert!(run(&new).unwrap_err().to_string().contains("'t' was changed"));
        assert!(run(old).is_ok());
    }
}
