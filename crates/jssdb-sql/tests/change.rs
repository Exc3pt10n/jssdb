//! DELETE and UPDATE, against results worked out by hand.

mod common;
use common::{changed, db, prepare};
use jssdb_execution::{Backend, Limits, execute};
use jssdb_sql::{ErrorKind, Statement, compile, compile_statement};
use jssdb_storage::{Column, Database, Dictionary, LoadError, Room, Source, Table, Zones, load_csv};
use jssdb_types::{DataType, Field, Schema, Value};
use std::ops::Range;
use std::sync::Arc;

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
        ("DELETE FROM t USING u WHERE id = 1", Semantic, "'id' is ambiguous"),
        ("DELETE FROM t USING t WHERE true", Semantic, "'t' is used twice"),
        ("DELETE FROM t USING u RIGHT JOIN m ON u.id = m.id", Unsupported, "RIGHT or FULL JOIN behind a comma"),
        ("DELETE FROM t WHERE b OR id IN (SELECT id FROM u)", Unsupported, "whole part of WHERE"),
        ("UPDATE t SET n = row_number() OVER (ORDER BY id)", Semantic, "window functions are not allowed in DELETE, UPDATE and MERGE"),
        ("DELETE FROM t WHERE count(*) OVER () > 1", Semantic, "window functions are not allowed in DELETE, UPDATE and MERGE"),
        ("UPDATE t SET n = (SELECT id FROM u)", Unsupported, "may return several rows"),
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
        ("UPDATE t SET n = max(n)", Semantic, "aggregates are not allowed here"),
        ("UPDATE t SET n = x", Unsupported, "CAST from f64 to i64"),
        ("UPDATE t SET n = 'a'", Unsupported, "CAST from utf8 to i64"),
        ("UPDATE t SET n = 1 FROM nope", Semantic, "unknown table 'nope'"),
        ("UPDATE t SET n = 1 FROM u ORDER BY id", Unsupported, "ORDER in UPDATE"),
        ("UPDATE t SET * = u FROM u", Unsupported, "name the columns"),
        ("MERGE INTO t USING u ON t.id = u.id", Syntax, "expected WHEN"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN INSERT VALUES (1)", Semantic, "can only be inserted"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN DELETE", Semantic, "can only be inserted"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE WHEN MATCHED AND t.b THEN DELETE", Semantic, "never reached"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN INSERT (n) VALUES (1)", Semantic, "'id' needs a value"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN INSERT (id) VALUES (1, 2)", Semantic, "1 columns need a value, but there are 2"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN INSERT (id) VALUES (t.id)", Semantic, "'t.id'"),
        ("MERGE INTO t USING u ON id = u.id WHEN NOT MATCHED THEN INSERT (id) VALUES (1)", Semantic, "'id' is ambiguous"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED BY SOURCE THEN UPDATE SET n = u.id", Semantic, "'u.id'"),
        ("MERGE INTO t USING u ON t.id = (SELECT max(id) FROM m) WHEN MATCHED THEN DELETE", Unsupported, "ON of MERGE"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN UPDATE SET n = sum(u.id)", Semantic, "aggregates are not allowed"),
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

#[test]
fn other_tables() {
    // u has the ids 1, 3, 3 and 9 with w 1.0, 2.0, 3.0 and 4.0.
    assert_eq!(ids("DELETE FROM t USING u WHERE t.id = u.id"), "2 4 5");
    assert_eq!(ids("DELETE FROM t WHERE id IN (SELECT id FROM u)"), "2 4 5");
    assert_eq!(ids("DELETE FROM t WHERE NOT EXISTS (SELECT 1 FROM u WHERE u.id = t.id) AND n > 1"), "1 2 3");
    assert_eq!(ids("DELETE FROM t a USING u JOIN m ON u.id = m.id WHERE a.id = m.id + 1"), "1 3 5");
    // The table itself keeps its rows until the statement is done.
    assert_eq!(ids("DELETE FROM t WHERE id = (SELECT max(id) FROM t) OR id < (SELECT count(*) FROM t) - 3"), "2 3 4");
    assert_eq!(ids("DELETE FROM t USING t AS other WHERE t.g = other.g AND t.id > other.id"), "1 2 4");
    assert_eq!(after("UPDATE t SET n = id + (SELECT max(id) FROM u), x = (SELECT count(*) FROM u WHERE u.id = t.id) WHERE id > 2")[2..],
        ["3 a 12 2.0 NULL", "4 NULL 13 0.0 true", "5 b 14 0.0 false"]);
    assert_eq!(after("UPDATE t SET x = w, n = n + u.id FROM u WHERE t.id = u.id AND w < 3")[3..], ["1 a 11 1.0 true", "3 a 33 2.0 NULL"]);
    // Several rows that say the same are no problem.
    assert_eq!(after("UPDATE t SET n = u.id FROM u WHERE t.id = u.id").len(), 5);
    let e = prepare(&db(), "UPDATE t SET x = w FROM u WHERE t.id = u.id").unwrap_err().to_string();
    assert!(e.contains("several rows with different values belong to one row of 't'"), "{e}");
}

#[test]
fn merge() {
    let all = "MERGE INTO t USING (SELECT id, min(w) AS w FROM u GROUP BY id) AS s ON t.id = s.id \
               WHEN MATCHED AND w < 2 THEN DELETE WHEN MATCHED THEN UPDATE SET x = w, n = s.id \
               WHEN NOT MATCHED THEN INSERT (id, x) VALUES (s.id, w) \
               WHEN NOT MATCHED BY SOURCE AND t.id > 4 THEN UPDATE SET g = 'gone'";
    assert_eq!(after(all), ["2 b NULL 1.5 false", "4 NULL 40 -2.0 true", "3 a 3 2.0 NULL", "5 gone 50 4.0 false", "9 NULL NULL 4.0 NULL"]);
    assert_eq!(prepare(&db(), all).unwrap().1.rows(), 4);
    assert_eq!(ids("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN DELETE"), "2 4 5");
    assert_eq!(ids("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED BY SOURCE THEN DELETE"), "1 3");
    assert_eq!(ids("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED BY TARGET AND w > 5 THEN DO NOTHING WHEN NOT MATCHED THEN INSERT VALUES (u.id, 'x', 1, 2, true)"), "1 2 3 4 5 9");
    assert_eq!(ids("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED AND t.id = 1 THEN DO NOTHING WHEN MATCHED THEN DELETE"), "1 2 4 5");
    assert_eq!(ids("MERGE INTO t USING u ON false WHEN NOT MATCHED THEN INSERT (id) VALUES (u.id + 10)"), "1 2 3 4 5 11 13 13 19");
    // No key in ON, and nothing to do for a condition that is NULL.
    assert_eq!(ids("MERGE INTO t USING u ON t.id > u.id AND u.id > 1 WHEN MATCHED AND NULL THEN DELETE WHEN NOT MATCHED BY SOURCE THEN DELETE"), "4 5");
    // One row by its values, whether it is there or not.
    let put = |id: i64| format!("MERGE INTO t USING (SELECT {id} AS id, 'new' AS g) s ON t.id = s.id WHEN MATCHED THEN UPDATE SET g = s.g WHEN NOT MATCHED THEN INSERT (id, g) VALUES (s.id, s.g)");
    assert_eq!(after(&put(3))[4], "3 new 30 NULL NULL");
    assert_eq!(after(&put(6))[5], "6 new NULL NULL NULL");
    for (sql, part) in [
        ("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED THEN UPDATE SET x = w", "several rows with different values"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN INSERT (id) VALUES (NULL)", "NULL in non-nullable column 'id'"),
        ("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED THEN INSERT (id) VALUES (1 / (u.id - 9))", "zero"),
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

/// With other tables the pieces have 2^22 rows.
#[test]
fn joins_across_pieces() {
    let (n, edge) = ((1i64 << 22) + 1000, 1i64 << 22);
    let ints = |v: Vec<i64>| Column::from_parts(jssdb_storage::ColumnData::Int64(v.into()), None, n as usize).unwrap();
    let mut d = Database::default();
    let fields = ["id", "k"].map(|n| Field::new(n, DataType::Int64, false)).to_vec();
    d.insert("t", Table::new(Schema::new(fields), vec![ints((0..n).collect()), ints((0..n).map(|i| i % 3).collect())]).unwrap());
    let ids = [7, edge - 1, edge, edge + 1, n, n + 1];
    d.insert("u", load_csv(&format!("id:i64\n{}\n", ids.map(|i| i.to_string()).join("\n"))).unwrap());
    let run = |sql: &str| {
        let Statement::Change(c) = compile_statement(sql, &d).unwrap() else { panic!() };
        c.prepare(&d, |p, d| execute(p, d, Backend::Vectorized(Default::default()), Limits::default()).map(|r| r.rows)).unwrap()
    };
    let edge = edge as usize;
    let r = run("MERGE INTO t USING u ON t.id = u.id WHEN MATCHED AND t.id > 7 THEN DELETE WHEN MATCHED THEN UPDATE SET k = -1 WHEN NOT MATCHED THEN INSERT VALUES (u.id, 0)");
    // Rows at the edge are found once, and only those are new that are in no piece.
    assert_eq!((r.removed, r.inserted), (vec![7..8, edge - 1..edge + 2], 2));
    let mut added = common::table_rows(&r.added);
    added.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
    assert_eq!(added, [(7, -1), (n, 0), (n + 1, 0)].map(|(i, k)| vec![Value::Int64(i), Value::Int64(k)]));
    let r = run("DELETE FROM t WHERE id = (SELECT max(id) - 1 FROM t) OR id = (SELECT min(id) FROM t)");
    assert_eq!(r.removed, [0..1, n as usize - 2..n as usize - 1]);
    let r = run("MERGE INTO t USING u ON t.id = u.id WHEN NOT MATCHED BY SOURCE THEN DELETE");
    assert_eq!(r.removed, [0..7, 8..edge - 1, edge + 2..n as usize]);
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
        let run = |t: &Table| {
            let mut d = Database::default();
            d.insert("t", t.clone());
            c.prepare(&d, |p, d| execute(p, d, Backend::Reference, Limits::default()).map(|r| r.rows))
        };
        assert!(run(&new).unwrap_err().to_string().contains("'t' is gone or was changed"));
        assert!(run(old).is_ok());
    }
}

/// Stands for the file of a table.
struct Elsewhere(Table);

impl Source for Elsewhere {
    fn read(&self, _: usize, _: usize) -> Result<Column, LoadError> {
        panic!("the column is loaded")
    }
    fn bytes(&self, _: usize) -> usize {
        1
    }
    fn piece(&self, column: usize, rows: Range<usize>) -> Result<Column, LoadError> {
        let c = self.0.columns()[column].slice(rows).unwrap();
        Ok(c.widen().unwrap_or(c))
    }
    fn dictionary(&self, column: usize) -> Result<Option<Dictionary>, LoadError> {
        Ok(self.0.columns()[column].dictionary().cloned())
    }
    fn zones(&self, column: usize) -> Result<Arc<Zones>, LoadError> {
        Ok(Arc::new(self.0.columns()[column].zones().clone()))
    }
}

/// Columns that are on disk stay there, and new rows go there if there is no room.
#[test]
fn large_tables_are_changed_without_loading_them() {
    let n = (1 << 20) + 200_000;
    let mut text = String::from("id:i64,g:utf8?,s:utf8?,x:f64?,b:bool?\n");
    for i in 0..n {
        let or_null = |s: String, m: usize| if i % m == 0 { String::new() } else { s };
        let (g, s) = (or_null(format!("g{}", i % 9), 7), or_null(format!("text {i}"), 11));
        text += &format!("{i},{g},{s},{},{}\n", or_null(format!("{}.5", i % 1000), 13), or_null((i % 3 == 0).to_string(), 5));
    }
    let mut whole = load_csv(&text).unwrap();
    let mut one = Database::default();
    one.insert("t", whole.moved_to(&(Arc::new(Elsewhere(whole.clone())) as Arc<dyn Source>)));
    one.release(0);
    let mut away = one.remove("t").unwrap();
    // Pieces of the statement and pieces of the file begin at different rows then.
    for t in [&mut whole, &mut away] {
        t.remove(&[5..17, 100_000..300_001]).unwrap();
    }
    let mut d = Database::default();
    d.insert("t", whole.clone());
    for sql in [
        "UPDATE t SET x = x + 1, g = 'new' WHERE s LIKE '%003'",
        "UPDATE t SET s = g WHERE id BETWEEN 65000 AND 900000",
        "UPDATE t SET b = NULL",
        "UPDATE t SET x = 1 WHERE id = 1 OR id > 1240000",
        "UPDATE t SET x = 1 WHERE id < 0",
        "DELETE FROM t WHERE s LIKE '%77' OR b",
        "DELETE FROM t",
    ] {
        let Statement::Change(c) = compile_statement(sql, &d).unwrap() else { panic!() };
        let run = |t: &Table, bytes: usize| {
            let run = |p: &_, d: &_| execute(p, d, Backend::Vectorized(Default::default()), Limits::default()).map(|r| r.rows);
            let mut d = Database::default();
            d.insert("t", t.clone());
            c.prepare_in(&d, Room { bytes, dir: None }, run).unwrap()
        };
        let want = run(&whole, usize::MAX);
        for bytes in [0, 1 << 22, usize::MAX] {
            let got = run(&away, bytes);
            assert!(away.columns().iter().all(|c| !c.is_loaded()), "{sql}");
            assert_eq!(got.removed, want.removed, "{sql}");
            assert_eq!(got.added.rows(), want.added.rows());
            assert_eq!(got.added.schema(), want.added.schema());
            got.added.load().unwrap();
            let same = |(a, b): (&Column, &Column)| (0..want.added.rows()).all(|r| a.get(r) == b.get(r));
            assert!(got.added.columns().iter().zip(want.added.columns()).all(same), "{sql}");
        }
    }
}
