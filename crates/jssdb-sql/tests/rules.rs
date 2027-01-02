//! Defaults, conditions, keys and foreign keys, against results worked out by hand and against a slow model.

mod common;
use common::{Rng, changed, db, defined, run, table_rows};
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_sql::{Defined, Delta, ErrorKind, Statement, check_changes, compile_statement};
use jssdb_storage::{Database, Table};
use jssdb_types::{Result, Value};
use std::ops::Range;

/// Check a change with both backends, which must agree, and make it.
fn apply(d: &mut Database, table: &str, removed: &[Range<usize>], added: &Table) -> std::result::Result<(), String> {
    let on = |b| check_changes(d, &[Delta { table, removed, added }], |p, db| -> Result<_> { Ok(execute(p, db, b, Limits::default())?.rows) });
    let r = on(Backend::Vectorized(VectorOptions::default()));
    let other = on(Backend::Reference);
    // Which of several wrong rows is named may differ.
    assert_eq!(r.is_ok(), other.is_ok(), "{r:?}\n{other:?}");
    r.map_err(|e| e.to_string())?;
    d.replace_rows(table, removed, added).unwrap();
    Ok(())
}

/// Execute any statement that changes something.
fn sql(d: &mut Database, sql: &str) -> std::result::Result<Vec<String>, String> {
    let fail = |e: jssdb_types::Error| e.to_string();
    let b = Backend::Vectorized(VectorOptions::default());
    match compile_statement(sql, d).map_err(|e| e.message)? {
        Statement::Define(_) => {
            let (name, done) = defined(d, sql).map_err(fail)?;
            let gone = match &done {
                Defined::Dropped(v, o) | Defined::Altered(_, _, v, o) => v.iter().cloned().chain(o.iter().map(|o| o.0.clone())).collect(),
                _ => vec![],
            };
            done.switches(&name).into_iter().for_each(|(n, o)| d.put(&n, o));
            Ok(gone)
        }
        Statement::Insert(i) => {
            let added = i.prepare(d, |p, db| execute(p, db, b, Limits::default()).map(|r| r.rows)).map_err(fail)?;
            apply(d, &i.table, &[], &added).map(|()| vec![])
        }
        Statement::Change(c) => {
            let new = c.prepare(d, |p, db| execute(p, db, b, Limits::default()).map(|r| r.rows)).map_err(fail)?;
            apply(d, &c.table, &new.removed, &new.added).map(|()| vec![])
        }
        s => panic!("{s:?}"),
    }
}

fn with(statements: &[&str]) -> Database {
    let mut d = db();
    statements.iter().for_each(|s| drop(sql(&mut d, s).unwrap_or_else(|e| panic!("{s}\n{e}"))));
    d
}

fn fails(d: &mut Database, statement: &str, message: &str) {
    let e = sql(d, statement).expect_err(statement);
    assert!(e.contains(message), "{statement}\n{e}");
}

fn rows(d: &Database, sql: &str) -> Vec<String> {
    let r = run(d, sql).unwrap();
    r.rows.iter().map(|r| r.iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" ")).collect()
}

fn names(d: &Database, table: &str) -> Vec<String> {
    d.table(table).unwrap().rules().map_or(vec![], |r| r.names().map(String::from).collect())
}

#[test]
fn defaults() {
    let mut d = with(&["CREATE TABLE x (a BIGINT, b TEXT DEFAULT 'it''s' NOT NULL, c DATE DEFAULT DATE '2027-01-01', p DECIMAL(9,2) NOT NULL DEFAULT 1 + 0.5, n BIGINT DEFAULT NULL, e DOUBLE DEFAULT -2)"]);
    for s in [
        "INSERT INTO x (a) VALUES (1)",
        "INSERT INTO x VALUES (2, DEFAULT, NULL, 7, DEFAULT, 0), (3, 'b', DEFAULT, DEFAULT, 5, DEFAULT)",
        "INSERT INTO x (p, a) SELECT id, id + 3 FROM m WHERE id = 1",
    ] {
        sql(&mut d, s).unwrap();
    }
    let day = jssdb_types::time::parse_date("2027-01-01").unwrap();
    assert_eq!(rows(&d, "SELECT a, b, c, p * 100, n, e FROM x ORDER BY a"), [
        format!("1 it's {day} 15000 NULL -2.0"), "2 it's NULL 70000 NULL 0.0".into(), format!("3 b {day} 15000 5 -2.0"), format!("4 it's {day} 10000 NULL -2.0"),
    ]);
    // Rows that are there get the default of a new column, but not one that comes later.
    for s in ["ALTER TABLE x ADD k BIGINT NOT NULL DEFAULT 9, ALTER a SET DEFAULT 6, ALTER b DROP DEFAULT, RENAME e TO f", "INSERT INTO x (b) VALUES ('new')"] {
        sql(&mut d, s).unwrap();
    }
    assert_eq!(rows(&d, "SELECT a, f, k FROM x ORDER BY a, b"), ["1 -2.0 9", "2 0.0 9", "3 -2.0 9", "4 -2.0 9", "6 -2.0 9"]);
    fails(&mut d, "INSERT INTO x (a) VALUES (1)", "column 'b' needs a value");
    fails(&mut d, "ALTER TABLE x ALTER a TYPE DOUBLE", "has a default of the old type");
    for (s, message) in [
        ("CREATE TABLE y (a BIGINT DEFAULT b, b BIGINT)", "unknown column"),
        ("CREATE TABLE y (a BIGINT DEFAULT 'x')", ""),
        ("CREATE TABLE y (a BIGINT DEFAULT 1.5)", "decimal places"),
        ("CREATE TABLE y (a BIGINT DEFAULT (SELECT max(id) FROM t))", "subqueries"),
        ("CREATE TABLE y (a BIGINT DEFAULT 1 / 0)", "division by zero"),
        ("INSERT INTO x (a, b) VALUES (DEFAULT + 1, 'x')", ""),
    ] {
        fails(&mut d, s, message);
    }
}

#[test]
fn conditions() {
    let mut d = with(&["CREATE TABLE x (a BIGINT CHECK (a > 0), b TEXT, c DATE, CONSTRAINT late CHECK (c >= DATE '2020-01-01' OR b = 'old'), CHECK (a < 100))"]);
    assert_eq!(names(&d, "x"), ["x_a_check", "late", "x_a_check1"]);
    // Only what is false is wrong.
    sql(&mut d, "INSERT INTO x VALUES (1, 'old', '2000-01-01'), (NULL, NULL, '2019-12-31'), (99, 'x', '2020-01-01')").unwrap();
    fails(&mut d, "INSERT INTO x VALUES (1, 'x', '2021-01-01'), (0, 'x', '2021-01-01')", "violates the check constraint 'x_a_check'");
    fails(&mut d, "UPDATE x SET a = a + 1", "'x_a_check1'");
    fails(&mut d, "UPDATE x SET b = 'new' WHERE a = 1", "'late'");
    sql(&mut d, "DELETE FROM x WHERE a = 99").unwrap();
    sql(&mut d, "UPDATE x SET a = a + 1").unwrap();
    // A name that is a type, too, and text that looks like a name.
    let mut d = with(&["CREATE TABLE x (date DATE, b TEXT, CHECK (date > DATE '2020-01-01' AND b <> 'date'))", "ALTER TABLE x RENAME date TO \"the day\""]);
    fails(&mut d, "INSERT INTO x VALUES ('2019-01-01', 'b')", "(\"the day\" > DATE '2020-01-01' AND b <> 'date'".trim_start_matches('('));
    fails(&mut d, "INSERT INTO x VALUES ('2021-01-01', 'date')", "check");
    fails(&mut d, "ALTER TABLE x DROP b", "write CASCADE");
    sql(&mut d, "ALTER TABLE x DROP b CASCADE").unwrap();
    assert!(names(&d, "x").is_empty() && d.table("x").unwrap().rules().is_none());
    // Words that are columns in one place and something else in another.
    for (columns, check, from, good, bad) in [
        ("year BIGINT, d DATE", "EXTRACT(year FROM d) > year AND DATE_TRUNC('year', d) > '2000-01-01'", "year", "2026, '2027-01-01'", "2027, '2027-01-01'"),
        ("text BIGINT, d DATE", "CAST(text AS text) <> '5' AND text::text <> '6'", "text", "1, NULL", "6, NULL"),
        ("date DATE, d DATE", "CAST(date AS date) BETWEEN DATE '2020-01-01' AND d", "date", "'2020-01-01', '2020-01-02'", "'2020-01-03', '2020-01-02'"),
        ("lower TEXT, d TEXT", "lower(lower) = d", "lower", "'LX', 'lx'", "'x', 'l'"),
    ] {
        let mut d = with(&[&format!("CREATE TABLE w ({columns}, CHECK ({check}))"), &format!("ALTER TABLE w RENAME {from} TO \"new one\"")]);
        sql(&mut d, &format!("INSERT INTO w VALUES ({good})")).unwrap();
        fails(&mut d, &format!("INSERT INTO w VALUES ({bad})"), "violates the check constraint");
    }
    // The rows that are there count, too.
    fails(&mut d, "ALTER TABLE t ADD CHECK (id < 5)", "violates the check constraint 't_id_check'");
    sql(&mut d, "ALTER TABLE t ADD CONSTRAINT small CHECK (id < 6)").unwrap();
    fails(&mut d, "ALTER TABLE t ALTER id TYPE BIGINT USING id * 2", "'small'");
    fails(&mut d, "ALTER TABLE t ADD CONSTRAINT small CHECK (id < 7)", "constraint 'small' exists");
    sql(&mut d, "ALTER TABLE t DROP CONSTRAINT small, DROP CONSTRAINT IF EXISTS small").unwrap();
    for (s, message) in [
        ("CREATE TABLE y (a BIGINT, CHECK (a))", ""),
        ("CREATE TABLE y (a BIGINT, CHECK (b > 1))", "unknown column 'b'"),
        ("CREATE TABLE y (a BIGINT, CHECK (y.a > 1))", ""),
        ("CREATE TABLE y (a BIGINT, CHECK (sum(a) > 1))", "aggregates"),
        ("CREATE TABLE y (a BIGINT, CHECK (EXISTS (SELECT 1 FROM t)))", "subqueries"),
        ("ALTER TABLE t DROP CONSTRAINT nope", "unknown constraint"),
    ] {
        fails(&mut d, s, message);
    }
}

#[test]
fn keys() {
    let mut d = with(&["CREATE TABLE x (a BIGINT PRIMARY KEY, b TEXT, c DECIMAL(9,2), UNIQUE (b, c))", "INSERT INTO x VALUES (1, 'a', 1), (2, 'a', 2), (3, NULL, 1), (4, NULL, 1), (5, 'b', NULL), (6, 'b', NULL)"]);
    assert_eq!(names(&d, "x"), ["x_pkey", "x_b_c_key"]);
    assert!(!d.table("x").unwrap().schema().fields[0].nullable);
    fails(&mut d, "INSERT INTO x (a) VALUES (7), (3)", "(a) = (3) would be there twice; that violates the primary key 'x_pkey'");
    fails(&mut d, "INSERT INTO x (a) VALUES (7), (7)", "(a) = (7)");
    fails(&mut d, "INSERT INTO x VALUES (7, 'a', 2)", "(b, c) = (a, 2.00) would be there twice; that violates the unique constraint 'x_b_c_key'");
    fails(&mut d, "INSERT INTO x (b) VALUES ('x')", "needs a value");
    // All at once: each new value is an old one of another row.
    sql(&mut d, "UPDATE x SET a = a + 1").unwrap();
    fails(&mut d, "UPDATE x SET a = a + 1 WHERE a < 5", "(a) = (5)");
    sql(&mut d, "DELETE FROM x WHERE a = 2").unwrap();
    sql(&mut d, "INSERT INTO x VALUES (2, 'a', 1)").unwrap();
    // A key for a table that has rows.
    fails(&mut d, "ALTER TABLE t ADD UNIQUE (g)", "(g) = (");
    sql(&mut d, "ALTER TABLE t ADD CONSTRAINT k PRIMARY KEY (id)").unwrap();
    fails(&mut d, "INSERT INTO t (id) VALUES (1)", "'k'");
    fails(&mut d, "ALTER TABLE t ALTER id DROP NOT NULL", "primary key");
    fails(&mut d, "ALTER TABLE t ADD PRIMARY KEY (g)", "already");
    sql(&mut d, "ALTER TABLE t RENAME id TO nr, RENAME TO s").unwrap();
    fails(&mut d, "INSERT INTO s (nr) VALUES (1)", "(nr) = (1)");
    for (s, message) in [
        ("CREATE TABLE y (a BIGINT, PRIMARY KEY (b))", "unknown column"),
        ("CREATE TABLE y (a BIGINT, UNIQUE (a, a))", "named twice"),
        ("CREATE TABLE y (a DOUBLE UNIQUE)", "DOUBLE"),
        ("CREATE TABLE y (a BIGINT NULL PRIMARY KEY)", "cannot be NULL"),
        ("CREATE TABLE y (a BIGINT PRIMARY KEY, b BIGINT PRIMARY KEY)", "already"),
    ] {
        fails(&mut d, s, message);
    }
}

#[test]
fn foreign_keys() {
    let mut d = with(&[
        "CREATE TABLE p (a BIGINT PRIMARY KEY, b TEXT, c BIGINT, UNIQUE (b, c))",
        "INSERT INTO p VALUES (1, 'x', 1), (2, 'y', 2), (3, NULL, 3)",
        "CREATE TABLE c (id BIGINT, a BIGINT REFERENCES p ON DELETE RESTRICT, n BIGINT, t TEXT, FOREIGN KEY (n, t) REFERENCES p (c, b) ON UPDATE NO ACTION)",
        "INSERT INTO c VALUES (1, 1, 1, 'x'), (2, NULL, 9, NULL), (3, 1, NULL, 'q')",
    ]);
    assert_eq!(names(&d, "c"), ["c_a_fkey", "c_n_t_fkey"]);
    fails(&mut d, "INSERT INTO c (a) VALUES (1), (4)", "'p' has no row with (a) = (4); that violates the foreign key 'c_a_fkey'");
    fails(&mut d, "INSERT INTO c (n, t) VALUES (1, 'y')", "'c_n_t_fkey'");
    fails(&mut d, "DELETE FROM p WHERE a <> 3", "rows of 'c' still refer to (a) = (1) of 'p'");
    fails(&mut d, "UPDATE p SET a = 4 WHERE a = 1", "'c_a_fkey'");
    sql(&mut d, "UPDATE p SET a = 4 WHERE a = 2").unwrap();
    // Other columns may change, and the same keys may come back.
    sql(&mut d, "UPDATE p SET a = 5 - a WHERE a IN (1, 4)").unwrap();
    sql(&mut d, "UPDATE c SET a = 4 WHERE a = 1").unwrap();
    sql(&mut d, "DELETE FROM p WHERE a = 3").unwrap();
    // What others need stays.
    for s in ["DROP TABLE p", "ALTER TABLE p DROP CONSTRAINT p_pkey", "CREATE OR REPLACE TABLE p (a BIGINT)"] {
        fails(&mut d, s, "foreign key 'c_a_fkey' of table 'c'");
    }
    fails(&mut d, "CREATE OR REPLACE TABLE p (a BIGINT PRIMARY KEY, b TEXT, c BIGINT, UNIQUE (b, c))", "has no row with");
    sql(&mut d, "ALTER TABLE p RENAME a TO \"key\", RENAME TO q").unwrap();
    fails(&mut d, "INSERT INTO c (a) VALUES (7)", "'q' has no row with (key) = (7)");
    assert_eq!(sql(&mut d, "ALTER TABLE q DROP CONSTRAINT p_pkey CASCADE").unwrap(), ["c"]);
    assert_eq!(names(&d, "c"), ["c_n_t_fkey"]);
    assert_eq!(sql(&mut d, "DROP TABLE q CASCADE").unwrap(), ["c"]);
    assert!(names(&d, "c").is_empty() && d.table("c").unwrap().rows() == 3);
    for (s, message) in [
        ("CREATE TABLE y (a BIGINT REFERENCES nope)", "unknown table 'nope'"),
        ("CREATE TABLE y (a BIGINT REFERENCES t)", "no primary key"),
        ("CREATE TABLE y (a BIGINT REFERENCES t (id))", "no primary key and not UNIQUE"),
        ("CREATE TABLE y (k TEXT PRIMARY KEY, a BIGINT REFERENCES y)", "column 'a' is i64 and 'k' is utf8"),
        ("CREATE TABLE y (a BIGINT REFERENCES t ON DELETE CASCADE)", "ON DELETE"),
    ] {
        fails(&mut d, s, message);
    }
}

#[test]
fn merge_and_other_tables() {
    let mut d = with(&[
        "CREATE TABLE p (k BIGINT PRIMARY KEY)",
        "CREATE TABLE x (k BIGINT PRIMARY KEY, r BIGINT REFERENCES p, n BIGINT NOT NULL DEFAULT 5 CHECK (n > 0), d DECIMAL(9,2) DEFAULT 1.25, c DATE DEFAULT DATE '2027-01-01')",
        "CREATE TABLE s (k BIGINT, r BIGINT, n BIGINT)",
        "INSERT INTO p VALUES (1), (2)",
        "INSERT INTO x VALUES (1, 1, 1, 0, NULL), (2, 2, 2, 0, NULL)",
        "INSERT INTO s VALUES (2, 1, 20), (3, 2, 30), (4, NULL, 40)",
    ]);
    // A column is left out by all, by some, or says DEFAULT. What is in the query is NULL, not the default.
    sql(&mut d, "MERGE INTO x USING s ON x.k = s.k WHEN MATCHED THEN UPDATE SET n = s.n, r = s.r
        WHEN NOT MATCHED AND s.k = 3 THEN INSERT (k, r) VALUES (s.k, s.r) WHEN NOT MATCHED THEN INSERT (k, r, n, d) VALUES (s.k, s.r, s.n, DEFAULT)").unwrap();
    let all = |d: &Database| rows(d, "SELECT k, r, n, d * 100, CASE WHEN c = DATE '2027-01-01' THEN 'new' ELSE 'old' END FROM x ORDER BY k");
    let want = ["1 1 1 0 old", "2 1 20 0 old", "3 2 5 12500 new", "4 NULL 40 12500 new"];
    assert_eq!(all(&d), want);
    // In SET it is the default of the column, too, or NULL.
    let mut set = d.clone();
    sql(&mut set, "UPDATE x SET d = DEFAULT, n = DEFAULT WHERE k = 2").unwrap();
    sql(&mut set, "UPDATE x SET r = DEFAULT, c = default FROM s WHERE s.k = x.k AND s.k = 3").unwrap();
    sql(&mut set, "MERGE INTO x USING s ON x.k = s.k WHEN MATCHED AND s.k = 4 THEN UPDATE SET n = DEFAULT WHEN NOT MATCHED BY SOURCE THEN UPDATE SET c = DEFAULT").unwrap();
    assert_eq!(all(&set), ["1 1 1 0 new", "2 1 5 12500 old", "3 NULL 5 12500 new", "4 NULL 5 12500 new"]);
    sql(&mut set, "UPDATE x SET n = DEFAULT").unwrap();
    let before = all(&set);
    // `k` has none and cannot be NULL.
    fails(&mut set, "UPDATE x SET k = DEFAULT WHERE k = 1", "NULL");
    fails(&mut set, "MERGE INTO x USING s ON x.k = s.k WHEN MATCHED AND s.k = 4 THEN UPDATE SET k = DEFAULT", "NULL");
    assert_eq!(all(&set), before);
    fails(&mut set, "UPDATE x SET n = DEFAULT + 1", "");
    let mut all_columns = with(&["CREATE TABLE y (a BIGINT, b DECIMAL(9,2) DEFAULT 0.5)", "MERGE INTO y USING (SELECT 1 AS a) s ON y.a = s.a WHEN NOT MATCHED THEN INSERT VALUES (DEFAULT, DEFAULT)"]);
    assert_eq!(rows(&all_columns, "SELECT a, b * 100 FROM y"), ["NULL 5000"]);
    fails(&mut all_columns, "MERGE INTO y USING (SELECT 1 AS a) s ON y.a = s.a WHEN NOT MATCHED THEN INSERT (a) VALUES (DEFAULT + 1)", "");

    for (statement, message) in [
        // Keys: twice in the source, one that is there, and a change into one that is there.
        ("MERGE INTO x USING (SELECT 9 AS k UNION ALL SELECT 9) s ON x.k = s.k WHEN NOT MATCHED THEN INSERT (k) VALUES (s.k)", "primary key 'x_pkey'"),
        ("MERGE INTO x USING s ON x.k = s.k + 10 WHEN NOT MATCHED THEN INSERT (k) VALUES (s.k)", "primary key 'x_pkey'"),
        ("MERGE INTO x USING s ON x.k = s.k WHEN MATCHED THEN UPDATE SET k = 1", "primary key 'x_pkey'"),
        ("MERGE INTO x USING s ON x.k = s.k WHEN MATCHED THEN UPDATE SET n = -s.n", "check constraint 'x_n_check'"),
        ("MERGE INTO x USING s ON x.k = s.k + 10 WHEN NOT MATCHED THEN INSERT (k, n) VALUES (s.k + 10, 0)", "check constraint 'x_n_check'"),
        ("MERGE INTO x USING s ON x.k = s.k + 10 WHEN NOT MATCHED THEN INSERT (k, r) VALUES (s.k + 10, 7)", "foreign key 'x_r_fkey'"),
        ("MERGE INTO p USING s ON p.k = s.k WHEN NOT MATCHED BY SOURCE THEN DELETE", "still refer to"),
        ("MERGE INTO x USING s ON x.k = s.k WHEN NOT MATCHED THEN INSERT (r) VALUES (1)", "column 'k' needs a value"),
        ("UPDATE x SET n = s.n - 20 FROM s WHERE s.k = x.k", "check constraint 'x_n_check'"),
        ("UPDATE x SET r = s.n FROM s WHERE s.k = x.k", "foreign key 'x_r_fkey'"),
        ("UPDATE x SET k = s.k + 1 FROM s WHERE s.k = x.k AND s.k = 2", "primary key 'x_pkey'"),
        ("DELETE FROM p USING s WHERE s.k = p.k", "still refer to"),
    ] {
        fails(&mut d, statement, message);
        assert_eq!(all(&d), want, "{statement}");
    }
    // One statement is one change: a key moves from a row that goes to a new one.
    sql(&mut d, "MERGE INTO x USING (SELECT 11 AS k) s ON x.k = s.k WHEN NOT MATCHED BY SOURCE AND x.k = 1 THEN DELETE WHEN NOT MATCHED THEN INSERT (k, r) VALUES (1, 2)").unwrap();
    assert_eq!(all(&d)[0], "1 2 5 12500 new");
}

#[test]
fn a_table_that_refers_to_itself() {
    let mut d = with(&["CREATE TABLE tree (up BIGINT REFERENCES tree, id BIGINT PRIMARY KEY)", "INSERT INTO tree VALUES (NULL, 1), (1, 2), (3, 3), (2, 4)"]);
    fails(&mut d, "INSERT INTO tree VALUES (6, 5)", "(id) = (6)");
    fails(&mut d, "DELETE FROM tree WHERE id = 2", "still refer to (id) = (2)");
    sql(&mut d, "DELETE FROM tree WHERE id IN (3, 2, 4)").unwrap();
    sql(&mut d, "UPDATE tree SET id = 7, up = 7").unwrap();
    sql(&mut d, "ALTER TABLE tree RENAME TO w, RENAME id TO nr").unwrap();
    fails(&mut d, "INSERT INTO w VALUES (1, 8)", "'w' has no row with (nr) = (1)");
    sql(&mut d, "DROP TABLE w").unwrap();
}

/// Random changes of two tables, against a check of all rows one by one.
#[test]
fn random_changes_match_a_model() {
    let mut r = Rng(0x5EED_0042);
    let mut seen = [0; 2];
    for round in 0..40 {
        let mut d = with(&["CREATE TABLE p (a BIGINT, b TEXT, UNIQUE (a, b))", "CREATE TABLE c (a BIGINT, b TEXT, n BIGINT CHECK (n <> 3), FOREIGN KEY (a, b) REFERENCES p (a, b))"]);
        for _ in 0..40 {
            let name = ["p", "c"][r.below(2)];
            let t = d.table(name).unwrap();
            let mut removed: Vec<Range<usize>> = vec![];
            for i in (0..t.rows()).filter(|_| r.below(4) == 0) {
                match removed.last_mut() {
                    Some(l) if l.end == i => l.end += 1,
                    _ => removed.push(i..i + 1),
                }
            }
            let mut new: Vec<Vec<Value>> = vec![];
            // Some come back, as by an UPDATE of other columns.
            new.extend(removed.iter().cloned().flatten().filter(|_| r.below(2) == 0).map(|i| t.columns().iter().map(|c| c.get(i)).collect()));
            for _ in 0..r.below(3) {
                let key = |r: &mut Rng| if r.below(8) == 0 { Value::Null } else { Value::Int64(r.below(4) as i64) };
                let text = if r.below(8) == 0 { Value::Null } else { Value::Utf8(["x", "it's"][r.below(2)].into()) };
                new.push([key(&mut r), text, key(&mut r)][..t.columns().len()].to_vec());
            }
            let added = Table::from_rows(t.schema().fields.clone(), &new).unwrap();
            let mut after = d.clone();
            after.replace_rows(name, &removed, &added).unwrap();
            let (p, c) = (table_rows(after.table("p").unwrap()), table_rows(after.table("c").unwrap()));
            let full = |r: &Vec<Value>| !r[0].is_null() && !r[1].is_null();
            let unique = p.iter().enumerate().all(|(i, a)| !full(a) || p[..i].iter().all(|b| a != b));
            let refers = c.iter().all(|a| !full(a) || p.iter().any(|b| a[..2] == b[..]));
            let fine = unique && refers && c.iter().all(|r| r[2] != Value::Int64(3));
            let got = apply(&mut d, name, &removed, &added);
            assert_eq!(got.is_ok(), fine, "round {round}, {name}, {removed:?} {new:?}\n{p:?}\n{c:?}\n{got:?}");
            seen[usize::from(fine)] += 1;
        }
    }
    assert!(seen.iter().all(|n| *n > 300), "{seen:?}");
}

#[test]
fn words_that_can_be_names() {
    let d = with(&["CREATE TABLE x (primary BIGINT, check TEXT, unique DATE, foreign BIGINT, references BIGINT DEFAULT 1, default BIGINT)"]);
    assert_eq!(d.table("x").unwrap().schema().fields.len(), 6);
    let e = compile_statement("CREATE TABLE y (a BIGINT, CONSTRAINT x)", &d).unwrap_err();
    assert_eq!(e.kind, ErrorKind::Syntax);
    let _ = changed;
}

#[test]
fn defaults_of_columns_left_out() {
    let mut d = with(&["CREATE TABLE x (a BIGINT, n BIGINT NOT NULL DEFAULT 5, d DECIMAL(9,2) DEFAULT 1.25, s TEXT DEFAULT 'new', z DOUBLE)"]);
    let row = |a, n, s: &str| vec![Value::Int64(a), Value::Int64(n), Value::Int64(125), Value::Utf8(s.into()), Value::Null];
    for (statement, want) in [
        ("INSERT INTO x (s, a) SELECT 'b', id FROM t WHERE id < 3", vec![row(1, 5, "b"), row(2, 5, "b")]),
        (
            "MERGE INTO x USING t ON x.a = t.id WHEN MATCHED AND t.id = 1 THEN UPDATE SET s = 'old' WHEN NOT MATCHED AND t.id < 5 THEN INSERT (a) VALUES (t.id)",
            vec![row(1, 5, "old"), row(2, 5, "b"), row(3, 5, "new"), row(4, 5, "new")],
        ),
        ("MERGE INTO x USING t ON x.a = t.id WHEN NOT MATCHED THEN INSERT (n, a) VALUES (7, t.id)", vec![row(1, 5, "old"), row(2, 5, "b"), row(3, 5, "new"), row(4, 5, "new"), row(5, 7, "new")]),
    ] {
        // Computed with results as rows, as columns and as columns in a file, which must agree.
        let mut got = table_rows(&changed(&d, statement).unwrap());
        got.sort_by(|a, b| a[0].semantic_cmp(&b[0]));
        assert_eq!(got, want, "{statement}");
        sql(&mut d, statement).unwrap();
    }
}
