//! Decimals with up to 38 digits, against results worked out by hand.

mod common;
use common::{added, changed, db, run};
use jssdb_sql::ErrorKind::{self, *};
use jssdb_sql::{compile, compile_statement};
use jssdb_storage::{Database, load_csv};

const NINES: &str = "99999999999999999999999999999999999999";

fn long() -> Database {
    let mut d = db();
    let l = format!(
        "id:i64,g:utf8,\"a:decimal(38,2)?\",\"w:decimal(38,0)?\",\"d:decimal(12,2)?\",x:f64?\n\
         1,a,123456789012345678901234.56,{NINES},1.50,0.5\n2,a,-123456789012345678901234.55,-{NINES},2.25,2\n\
         3,b,0.01,0,-1.00,\n4,b,10,5,0.01,1e30\n5,b,,,,\n6,c,9,10,3,3\n"
    );
    d.insert("l", load_csv(&l).unwrap());
    d
}

fn rows(d: &Database, sql: &str) -> Vec<String> {
    let r = run(d, sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let meanings = compile(sql, d).unwrap().meanings;
    let fields: Vec<_> = r.schema.fields.iter().zip(meanings).map(|(f, m)| f.clone().meaning(m)).collect();
    r.rows.iter().map(|r| fields.iter().zip(r).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|")).collect()
}

#[test]
fn sorting_grouping_and_sums() {
    let d = long();
    assert_eq!(rows(&d, "SELECT id, a FROM l WHERE a IS NOT NULL ORDER BY a DESC"),
        ["1|123456789012345678901234.56", "4|10.00", "6|9.00", "3|0.01", "2|-123456789012345678901234.55"]);
    assert_eq!(rows(&d, "SELECT g, SUM(a) AS s, MIN(a) AS mn, MAX(w) AS mx, COUNT(a) AS n, AVG(a) AS av FROM l GROUP BY g ORDER BY g"), [
        &format!("a|0.01|-123456789012345678901234.55|{NINES}|2|0.005"), "b|10.01|0.01|5|2|5.005", "c|9.00|9.00|10|1|9.0",
    ]);
    assert_eq!(rows(&d, "SELECT SUM(w) AS s, SUM(a) FILTER (WHERE id = 99) AS none FROM l"), ["15|NULL"]);
    // More than the DECIMAL(12,2) that it is a sum of could hold.
    assert_eq!(rows(&d, "SELECT SUM(CAST(d AS DECIMAL(38,2)) * 99999999999999999) AS s FROM l"), ["575999999999999994.24"]);
    assert_eq!(rows(&d, "SELECT id, SUM(a) OVER (ORDER BY id) AS s FROM l WHERE id <> 1 ORDER BY id"),
        ["2|-123456789012345678901234.55", "3|-123456789012345678901234.54", "4|-123456789012345678901224.54", "5|-123456789012345678901224.54", "6|-123456789012345678901215.54"]);
    assert_eq!(rows(&d, "SELECT x.id, y.id FROM l AS x JOIN l AS y ON x.a - 5 = y.w ORDER BY 1, 2"), ["4|4"]);
    assert_eq!(rows(&d, "SELECT DISTINCT a - a AS s FROM l ORDER BY 1"), ["0.00", "NULL"]);
}

#[test]
fn windows_and_other_aggregates() {
    let d = long();
    for (sql, want) in [
        ("SELECT id, SUM(a) OVER (ORDER BY id ROWS 1 PRECEDING) AS s FROM l ORDER BY id", &["1|123456789012345678901234.56", "2|0.01", "3|-123456789012345678901234.54", "4|10.01", "5|10.00", "6|9.00"][..]),
        ("SELECT id, FIRST_VALUE(a) OVER (PARTITION BY g ORDER BY a DESC) AS f, LAG(w, 1, 7) OVER (ORDER BY id) AS l FROM l WHERE id > 2 ORDER BY id", &["3|10.00|7", "4|10.00|0", "5|10.00|5", "6|9.00|NULL"]),
        ("SELECT id FROM l QUALIFY ROW_NUMBER() OVER (PARTITION BY g ORDER BY a DESC NULLS LAST) = 1 ORDER BY id", &["1", "4", "6"]),
        ("SELECT ARG_MAX(id, a) AS m, ARG_MIN(a, id) AS n, MEDIAN(a) AS e, SUM(a) FILTER (WHERE id > 3) AS f FROM l", &["1|123456789012345678901234.56|9.0|19.00"]),
        ("SELECT MODE(w) AS m FROM (SELECT w FROM l UNION ALL SELECT 10 FROM l WHERE id = 1) AS u", &["10"]),
        // 0.01, 10 and 9 have the mean 19.01 / 3.
        ("SELECT ROUND(VAR_POP(a), 6) AS v, ROUND(STDDEV(w), 6) AS s, ROUND(SQRT(MAX(a)), 6) AS q, STDDEV_POP(a) FILTER (WHERE id = 4) AS z FROM l WHERE id > 2", &["20.180022|5.0|3.162278|0.0"]),
        ("SELECT STRING_AGG(a, ';' ORDER BY a DESC) AS s, STRING_AGG(DISTINCT w, ';' ORDER BY w) AS d FROM (SELECT * FROM l UNION ALL SELECT * FROM l WHERE id = 6) AS u WHERE id > 2",
            &["10.00;9.00;9.00;0.01|0;5;10"]),
        ("SELECT a FROM l WHERE id > 2 INTERSECT SELECT w FROM l WHERE id > 2 ORDER BY 1", &["10.00", "NULL"]),
        ("SELECT w FROM l WHERE id > 2 EXCEPT SELECT CAST(5 AS DECIMAL(38,0)) FROM l ORDER BY 1", &["0", "10", "NULL"]),
    ] {
        assert_eq!(rows(&d, sql), want, "{sql}");
    }
    let e = compile("SELECT SUM(a) OVER (ORDER BY a RANGE 1 PRECEDING) AS s FROM l", &d).unwrap_err();
    assert!(e.to_string().contains("RANGE with such a distance"), "{e}");
}

#[test]
fn computing() {
    let d = long();
    for (e, want) in [
        ("a + d", "123456789012345678901236.06"), ("a - 1", "123456789012345678901233.56"), ("-a", "-123456789012345678901234.56"),
        ("a * d", "185185183518518518351851.8400"), ("a * 2", "246913578024691357802469.12"), ("2 - a", "-123456789012345678901232.56"),
        ("a / 2", "6.172839450617284e22"), ("a * x", "6.172839450617284e22"), ("ROUND(a, 1)", "123456789012345678901234.6"), ("ROUND(a, 0)", "123456789012345678901235"),
        ("CAST(a AS VARCHAR)", "123456789012345678901234.56"), ("a || ''", "123456789012345678901234.56"), ("CAST(a AS DOUBLE)", "1.2345678901234569e23"),
        ("CAST('1.005' AS DECIMAL(20,2))", "1.01"), ("CAST(g || '1' AS VARCHAR)", "a1"), ("TRY_CAST(g AS DECIMAL(38,0))", "NULL"), ("TRY_CAST('7' AS DECIMAL(38,1))", "7.0"),
        ("CAST(d AS DECIMAL(30,10))", "1.5000000000"), ("CAST(x AS DECIMAL(38,20))", "0.50000000000000000000"), ("CAST(id AS DECIMAL(38,0))", "1"),
        ("CAST(CAST(d AS DECIMAL(38,2)) AS DECIMAL(4,1))", "1.5"), ("CAST(CAST(2.5 AS DECIMAL(38,2)) AS BIGINT)", "3"),
        ("COALESCE(NULL, a, 0.123)", "123456789012345678901234.560"), ("CASE WHEN id = 2 THEN a ELSE 1 END", "1.00"), ("CASE WHEN a > 5 THEN a ELSE 5 END", "123456789012345678901234.56"),
        ("12345678901234567890", "12345678901234567890"), ("-12345678901234567890.10", "-12345678901234567890.1"), ("0.1234567890123456789012", "0.1234567890123456789012"),
        ("5000000000000000000000000000.00", "5000000000000000000000000000"), ("a + 1000000000000000000000.00", "124456789012345678901234.56"), ("0.0000000000000000001", "0.0000000000000000001"),
        ("1e30", "1e30"), ("a * 1e30", "1.2345678901234568e53"), ("a * 0.50", "61728394506172839450617.280"), ("x * 5000000000000000000000000000.00", "2.5e27"),
        ("0.5", "0.5"), ("3.14159265358979323846 * x", "1.5707963267948966"), ("CAST(0.000000000000000001 AS DECIMAL(18,18)) * 0.1", "0.0000000000000000001"),
    ] {
        assert_eq!(rows(&d, &format!("SELECT {e} AS r FROM l WHERE id = 1")), [want], "{e}");
    }
    for (condition, want) in [
        ("a > 9.5", "1,4"), ("a = 10", "4"), ("a < d", "2"), ("w IN (5, 0)", "3,4"), ("a BETWEEN 0 AND 10", "3,4,6"), ("w = id", ""), ("w < 0.5", "2,3"), ("w <> 5.00", "1,2,3,6"), ("w > a", "1,6"), ("w < x", "2,4"), ("w > 12345678901234567890", "1"),
        ("a < x", "2,4"), ("a IS NULL", "5"), ("a = 123456789012345678901234.56", "1"), ("w = (SELECT MAX(w) FROM l)", "1"), ("NULLIF(w, 0) IS NULL", "3,5"),
    ] {
        assert_eq!(rows(&d, &format!("SELECT id FROM l WHERE {condition} ORDER BY id")).join(","), want, "{condition}");
    }
}

#[test]
fn what_does_not_fit() {
    let d = long();
    for (sql, kind, says) in [
        ("SELECT CAST(1 AS DECIMAL(39,0)) AS a", Unsupported, "more than 38 digits"), ("SELECT 100000000000000000000000000000000000000 AS a", Semantic, "more than 38 digits"),
        ("SELECT CAST(w AS DECIMAL(38,20)) * CAST(w AS DECIMAL(38,20)) AS a FROM l", Unsupported, "40 decimal places"),
        ("SELECT SUM(DISTINCT a) AS a FROM l", Unsupported, "SELECT DISTINCT"), ("SELECT a + g AS a FROM l", Semantic, "cannot combine"),
        ("SELECT LOWER(a) AS a FROM l", Semantic, "needs utf8"), ("SELECT a LIKE '1%' AS a FROM l", Semantic, "needs utf8"),
    ] {
        let e = compile(sql, &d).unwrap_err();
        assert!(e.kind == kind && e.to_string().contains(says), "{sql}: {e}");
    }
    let fails: [(&str, &str); 7] = [
        ("SELECT w + w AS a FROM l", "overflow"), ("SELECT -w - w AS a FROM l", "overflow"),
        ("SELECT w + 1 AS a FROM l", "overflow"), ("SELECT w * 10 AS a FROM l", "overflow"), ("SELECT CAST(a AS BIGINT) AS a FROM l", "overflow"),
        ("SELECT SUM(CASE WHEN w < 0 THEN -w ELSE w END) AS a FROM l WHERE id < 3", "overflow"), ("SELECT CAST(g AS DECIMAL(38,0)) AS a FROM l", "is no decimal(38,0)"),
    ];
    for (sql, says) in fails {
        let e = run(&d, sql).unwrap_err().to_string();
        assert!(e.contains(says), "{sql}: {e}");
    }
    let kind: ErrorKind = compile("SELECT x FROM nowhere", &d).unwrap_err().kind;
    assert_eq!(kind, Semantic);
}

#[test]
fn in_tables() {
    let mut d = db();
    d.insert("lt", load_csv("\"k:decimal(38,0)?\",\"v:decimal(25,3)?\"\n").unwrap());
    let (name, t) = added(&d, "INSERT INTO lt VALUES (12345678901234567890123, 1.5), (-7, 0.0005 * 2), (NULL, NULL), (CAST('8' AS DECIMAL(20,1)), 2)").unwrap();
    d.insert(&name, t);
    assert_eq!(rows(&d, "SELECT * FROM lt ORDER BY k"), ["-7|0.001", "8|2.000", "12345678901234567890123|1.500", "NULL|NULL"]);
    // An f64 would hold the first of them, but not tell it from the second.
    let (_, t) = added(&d, "INSERT INTO lt VALUES (1, 5000000000000000000000.00), (2, 5000000000000000000000.01)").unwrap();
    let mut two = d.clone();
    two.insert(&name, t);
    assert_eq!(rows(&two, "SELECT k FROM lt WHERE v = 5000000000000000000000.00"), ["1"]);
    assert_eq!(rows(&two, "SELECT k FROM lt WHERE v > 5000000000000000000000.00"), ["2"]);
    let merged = changed(&d, "MERGE INTO lt USING (SELECT 8 AS k, CAST(0.25 AS DECIMAL(4,2)) AS v UNION ALL SELECT 9, 1) AS s ON lt.k = s.k WHEN MATCHED THEN UPDATE SET v = lt.v * 1000000000000000000 + s.v
        WHEN NOT MATCHED THEN INSERT (v) VALUES (s.v)").unwrap();
    d.insert(&name, merged);
    assert_eq!(rows(&d, "SELECT * FROM lt WHERE k = 8 OR k IS NULL ORDER BY k, v"), ["8|2000000000000000000.250", "NULL|1.000", "NULL|NULL"]);
    let e = compile_statement("INSERT INTO lt VALUES (1, 0.00005)", &d).unwrap_err();
    assert!(e.to_string().contains("may lose decimal places"), "{e}");
}
