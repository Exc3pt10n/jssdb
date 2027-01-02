//! Hand-computed results of functions, and where they differ from DuckDB, and SELECT without FROM.

mod common;
use common::{db, error, names, rows, run};
use jssdb_sql::{Statement, compile, compile_statement};
use jssdb_types::{Error, Value, View};

/// The values of a SELECT without FROM.
fn one(list: &str) -> String {
    let mut all = rows(&format!("SELECT {list}"));
    assert_eq!(all.len(), 1);
    all.remove(0)
}

fn fails(list: &str) -> Error {
    run(&db(), &format!("SELECT {list} FROM t WHERE id = 1")).unwrap_err()
}

#[test]
fn numbers() {
    assert_eq!(one("abs(-3), abs(-2.50), abs(CAST(-0.5 AS DOUBLE)), abs(NULL)"), "3 2.5 0.5 NULL");
    assert_eq!(rows("SELECT abs(p), sign(p), floor(p), ceil(p), trunc(p) FROM m WHERE id = 2"), ["0.05 -1 -1 0 0"]);
    assert_eq!(one("1 / abs(CAST(-0.0 AS DOUBLE)), mod(-7, 3), -7 % 3, 7.5 % -2, 10 - 7 % 4 * 2"), "inf -1 -1 1.5 4");
    assert_eq!(one("floor(-7), ceil(7), floor(-2.5), ceil(2.1), ceil(-2.9), trunc(-2.9), floor(3.0)"), "-7 7 -3 3 -2 -2 3");
    assert_eq!(one("power(2, 10), exp(0), ln(1), log(1000), ln(0), ln(-1) = ln(-1)"), "1024.0 1.0 0.0 3.0 -inf true");
    assert_eq!(rows("SELECT x % 1.5 FROM t WHERE id = 5"), ["1.0"]);
    let long = "CAST(CAST('-123456789012345678901.50' AS DECIMAL(38,2))";
    assert_eq!(one(&format!("abs({long} AS DECIMAL(38,2))), floor({long} AS DECIMAL(38,2))), ceil({long} AS DECIMAL(38,2))), trunc({long} AS DECIMAL(38,2))), sign({long} AS DECIMAL(38,2)))")),
        "123456789012345678901.50 -123456789012345678902 -123456789012345678901 -123456789012345678901 -1");
    assert_eq!(fails("abs(-9223372036854775807 - id)"), Error::Overflow);
    assert!(matches!(fails("n % (id - 1)"), Error::DivisionByZero));
    assert!(error("SELECT abs(g) FROM t").message.contains("expected a number, found utf8"));
    assert!(error("SELECT mod(1)").message.contains("mod needs 2 operands, found 1"));
    assert!(error("SELECT greatest()").message.contains("at least 1"));
}

#[test]
fn the_greatest_and_the_least() {
    assert_eq!(one("greatest(1, 3, 2), least(3, 1.5, 2), greatest('a', 'b'), greatest(NULL, 1)"), "3 1.5 b 1");
    assert_eq!(rows("SELECT greatest(n, id * 10, 25), least(n, x) FROM t ORDER BY id"), ["25 0.5", "25 1.5", "30 30.0", "40 -2.0", "50 4.0"]);
    assert_eq!(rows("SELECT greatest(d, DATE '2013-07-02') FROM e WHERE d > DATE '2000-01-01' ORDER BY d"), ["2013-07-02", "2013-07-02"]);
    assert_eq!(rows("SELECT count(*) FROM t HAVING greatest(count(*), max(n)) = 50"), ["5"]);
    assert!(error("SELECT greatest(n, g) FROM t").message.contains("cannot combine"));
}

#[test]
fn texts() {
    assert_eq!(one("length('größer'), strlen('größer'), length(NULL), left('größer', 3), right('größer', 3), left('größer', -2), right('abc', -5) || '.'"), "6 8 NULL grö ßer größ .");
    assert_eq!(one("trim('  a ') || '|', trim(BOTH 'x' FROM 'xax'), trim(LEADING 'x' FROM 'xax'), rtrim('abba', 'ab') || '.', btrim('xax', 'x')"), "a| a ax . a");
    assert_eq!(one("replace('aaa', 'aa', 'b'), replace('abc', '', 'x'), split_part('a;b;c', ';', 2), split_part('a;b;c', ';', -1), split_part('abc', '', 1)"), "ba abc b c abc");
    assert_eq!(one("position('b' IN 'abc'), strpos('abc', 'c'), charindex('c', 'abc'), instr('abc', 'x'), contains('50 %', '%'), starts_with('abc', 'b')"), "2 3 3 0 true false");
    assert_eq!(one("concat_ws(', ', 'a', NULL, 2), concat_ws('-', NULL) || '.', iif(1 > 2, 'a', 'b'), if(NULL, 1, 2), ifnull(NULL, 3)"), "a, 2 . b 2 3");
    // As in PostgreSQL, what lies before the first character counts, but is empty.
    assert_eq!(rows("SELECT substring('abcdef', id - 2, 3) FROM t ORDER BY id"), ["a", "ab", "abc", "bcd", "cde"]);
    assert_eq!(rows("SELECT left(g, 1), count(*) FROM t WHERE contains(g, 'a') OR g = 'b' GROUP BY left(g, 1) ORDER BY 1"), ["a 2", "b 2"]);
    assert!(error("SELECT left(n, 1) FROM t").message.contains("expected a text, found i64; write CAST(x AS VARCHAR)"));
    assert!(error("SELECT left(g, x) FROM t").message.contains("expected an integer, found f64"));
    assert!(error("SELECT substring(g, 1, -1) FROM t").message.contains("negative length"));
}

#[test]
fn dates() {
    assert_eq!(one("DATE '2027-01-31' + INTERVAL 1 MONTH, last_day(DATE '2028-02-03'), add_months(DATE '2027-01-31', -2), DATE '2027-01-01' + INTERVAL 1 WEEK"), "2027-02-28 2028-02-29 2026-11-30 2027-01-08");
    assert_eq!(rows("SELECT d + INTERVAL 1 MONTH, d - INTERVAL 1 YEAR, ts + INTERVAL 1 MONTH, ts + INTERVAL 90 MINUTE, d + INTERVAL 1 HOUR FROM e WHERE ts IS NOT NULL ORDER BY d"), [
        "1970-01-31 1968-12-31 1970-01-31 23:30:00 1970-01-01 01:00:00 1969-12-31 01:00:00",
        "2013-08-01 2012-07-01 2013-08-01 10:59:59.5 2013-07-01 12:29:59.5 2013-07-01 01:00:00",
    ]);
    // 2027-01-01 is a Friday in the last week of 2026.
    assert_eq!(one("week(DATE '2027-01-01'), isoyear(DATE '2027-01-01'), isodow(DATE '2027-01-01'), extract(dow FROM DATE '2027-01-03'), quarter(DATE '2027-04-01'), dayofyear(DATE '2028-12-31')"), "53 2026 5 0 2 366");
    assert_eq!(one("year(DATE '2027-04-05'), date_part('month', DATE '2027-04-05'), datepart(day, DATE '2027-04-05'), hour(TIMESTAMP '2027-04-05 06:07:08'), date_add(DATE '2027-01-31', INTERVAL 1 MONTH)"), "2027 4 5 6 2027-02-28");
    assert_eq!(fails("DATE '9999-12-01' + INTERVAL 1 DAY + id + INTERVAL 1 MONTH"), Error::Overflow);
    assert!(error("SELECT year(n) FROM t").message.contains("expected a date or timestamp, found i64"));
}

#[test]
fn the_current_time_is_one_in_a_statement() {
    let mut d = db();
    d.put("v", Some(jssdb_storage::Object::View(View { sql: "SELECT NOW() AS t, current_date AS day".into(), columns: vec![] })));
    let q = "SELECT v.t = NOW(), day = TODAY(), CAST(NOW() AS DATE) = CURRENT_DATE, CAST(LOCALTIMESTAMP AS TIMESTAMP WITH TIME ZONE) = CURRENT_TIMESTAMP, \
             NOW() > TIMESTAMP '2026-01-01 00:00:00', CAST(NOW() AT TIME ZONE 'Europe/Berlin' AS DATE) - CURRENT_DATE IN (0, 1) FROM v";
    let r = run(&d, q).unwrap();
    assert_eq!(r.rows, [vec![Value::Bool(true); 6]]);
    assert!(compile("SELECT 1 FROM t WHERE id > (SELECT count(*) FROM v)", &d).unwrap().clock);
    assert!(!compile("SELECT 1 FROM t", &d).unwrap().clock);
    for (sql, says) in [
        ("CREATE TABLE z (a DATE DEFAULT CURRENT_DATE)", "the current time in DEFAULT"),
        ("CREATE TABLE z (a DATE CHECK (a <= CURRENT_DATE))", "the current time in CHECK"),
    ] {
        let e = compile_statement(sql, &d).unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }
    assert!(matches!(compile_statement("INSERT INTO e (d, ts) VALUES (CURRENT_DATE, LOCALTIMESTAMP)", &d), Ok(Statement::Insert(_))));
    assert_eq!(rows("SELECT current_date.x FROM (SELECT 1 AS x) current_date"), ["1"]);
}

#[test]
fn select_without_from() {
    assert_eq!(one("1 + 1, 'a', NULL IS NULL"), "2 a true");
    assert_eq!(names("SELECT 1 + 1, 2 AS b"), ["1 + 1", "b"]);
    assert_eq!(rows("SELECT 1 AS a WHERE 1 > 2"), Vec::<String>::new());
    assert_eq!(rows("SELECT count(*), sum(5)"), ["1 5"]);
    assert_eq!(rows("SELECT 2 AS a UNION ALL SELECT 1 ORDER BY a"), ["1", "2"]);
    assert_eq!(rows("SELECT id FROM t WHERE id = (SELECT 1 + 1)"), ["2"]);
    assert_eq!(rows("WITH k AS (SELECT 'a' AS g, 5 AS f UNION SELECT 'b', 7) SELECT t.id * k.f FROM t JOIN k ON t.g = k.g ORDER BY 1"), ["5", "14", "15", "35"]);
    assert!(error("SELECT *").message.contains("SELECT * needs FROM"));
    // Older programs could store a table without a name.
    let mut d = db();
    d.insert("", jssdb_storage::load_csv("x:i64\n1\n2\n").unwrap());
    assert_eq!(run(&d, "SELECT 3").unwrap().rows, [[Value::Int64(3)]]);
    assert_eq!(d.table("").unwrap().rows(), 2);
    d.insert(jssdb_storage::ONE_ROW, jssdb_storage::load_csv("x:i64\n1\n2\n").unwrap());
    assert_eq!(run(&d, "SELECT 3").unwrap().rows, [[Value::Int64(3)]]);
    for name in [jssdb_storage::ONE_ROW, "\0before", "a\0"] {
        assert!(error(&format!("SELECT \"{name}\".x FROM \"{name}\"")).message.contains("a name with the character 0"));
    }
    assert!(error("SELECT id").message.contains("unknown column 'id'"));
}

#[test]
fn joins_by_columns_of_the_same_name() {
    assert_eq!(names("SELECT * FROM t JOIN u USING (id)"), ["id", "g", "n", "x", "b", "g_1", "w"]);
    assert_eq!(rows("SELECT id, g, t.n, w FROM t JOIN u USING (id, g)"), ["1 a 10 1.0"]);
    assert_eq!(rows("SELECT id, t.id, u.id, w FROM t FULL JOIN u USING (id) WHERE id > 3 ORDER BY 1"), ["4 4 NULL NULL", "5 5 NULL NULL", "9 NULL 9 4.0"]);
    assert_eq!(rows("SELECT id, p, w FROM t JOIN u USING (id) JOIN m USING (id) ORDER BY w"), ["1 10.50 1.0", "3 10.50 2.0", "3 10.50 3.0"]);
    // Behind a comma only what is joined there counts.
    assert_eq!(rows("SELECT t.id, u.id FROM t, u JOIN m USING (id) WHERE t.id = 2 ORDER BY u.id"), ["2 1", "2 3", "2 3"]);
    for (sql, says) in [
        ("SELECT 1 FROM t JOIN u USING (w)", "USING needs a column 'w' in a table before JOIN, too"),
        ("SELECT 1 FROM t JOIN u USING (n)", "USING needs a column 'n' in the table behind JOIN, too"),
        ("SELECT 1 FROM t JOIN u USING (id, id)", "'id' is named twice"),
        ("SELECT 1 FROM t JOIN u ON t.id = u.id JOIN m USING (id)", "'id' is ambiguous in the tables before JOIN; write ON"),
        ("SELECT g FROM t JOIN u USING (id)", "column 'g' is ambiguous"),
        ("SELECT id, count(*) FROM t FULL JOIN u USING (id) GROUP BY t.id", "'id' must appear in GROUP BY"),
    ] {
        let m = error(sql).message;
        assert!(m.contains(says), "{sql}: {m}");
    }
}

#[test]
fn the_first_row_of_each() {
    assert_eq!(rows("SELECT DISTINCT ON (g) g, id FROM t ORDER BY g, id DESC"), ["a 3", "b 5", "NULL 4"]);
    assert_eq!(names("SELECT DISTINCT ON (g) id FROM t ORDER BY n"), ["id"]);
    // Without an order the smallest rows, so that the result does not depend on chance.
    assert_eq!(rows("SELECT DISTINCT ON (n > 10) id FROM t ORDER BY 1"), ["1", "2", "3"]);
    assert_eq!(rows("SELECT DISTINCT ON (g) id FROM t ORDER BY (SELECT max(id) FROM u) - id LIMIT 2"), ["5", "4"]);
    assert_eq!(rows("SELECT DISTINCT ON (g) id FROM t UNION ALL SELECT 7 ORDER BY id DESC"), ["7", "4", "2", "1"]);
    assert!(error("SELECT DISTINCT ON (3) id FROM t").message.contains("DISTINCT ON position 3 is out of range"));
    assert!(error("SELECT DISTINCT ON (x) g FROM t GROUP BY g").message.contains("must appear in GROUP BY"));
}

#[test]
fn subtotals() {
    assert_eq!(rows("SELECT g, b, count(*), sum(n), grouping(g, b) FROM t GROUP BY ROLLUP (g, b) ORDER BY grouping(g, b), g, b"), [
        "a true 1 10 0", "a NULL 1 30 0", "b false 2 50 0", "NULL true 1 40 0", "a NULL 2 40 1", "b NULL 2 50 1", "NULL NULL 1 40 1", "NULL NULL 5 130 3",
    ]);
    let same = rows("SELECT g, b, sum(x) FROM t GROUP BY ROLLUP (g, b) ORDER BY 1, 2, 3");
    for by in ["g, b WITH ROLLUP", "GROUPING SETS ((g, b), g, ())", "GROUPING SETS ((g, b), ROLLUP (g))", "ROLLUP (1, 2)"] {
        assert_eq!(rows(&format!("SELECT g, b, sum(x) FROM t GROUP BY {by} ORDER BY 1, 2, 3")), same, "{by}");
    }
    // The names of outputs are keys, too, and parentheses can still be an expression.
    assert_eq!(rows("SELECT CASE WHEN grouping(j) = 1 THEN 'all' ELSE CAST(id % 2 AS VARCHAR) END AS what, id % 2 AS j, count(*) FROM t GROUP BY ROLLUP (j) ORDER BY what"), ["0 0 2", "1 1 3", "all NULL 5"]);
    assert_eq!(rows("SELECT (id + 1) * 0 AS z, count(*) FROM t GROUP BY (id + 1) * 0, (g, b), () ORDER BY 2 DESC LIMIT 1"), ["0 2"]);
    assert_eq!(rows("SELECT count(*) FROM t WHERE id IN (SELECT max(id) FROM u GROUP BY ROLLUP (g))"), ["2"]);
    for (sql, says) in [
        ("SELECT grouping(n) FROM t GROUP BY ROLLUP (g)", "GROUPING needs what stands in GROUP BY"),
        ("SELECT n FROM t GROUP BY ROLLUP (g)", "must appear in GROUP BY"),
        ("SELECT 1 FROM t GROUP BY CUBE (id, id, id, id, id, id, id, id, id)", "more than 256 sets"),
        ("SELECT 1 FROM t GROUP BY ROLLUP (g) WITH CUBE", "WITH ROLLUP and WITH CUBE need plain keys"),
        ("SELECT id FROM t WHERE n = (SELECT max(id) FROM u GROUP BY ROLLUP (g))", "several rows"),
    ] {
        let m = error(sql).message;
        assert!(m.contains(says), "{sql}: {m}");
    }
}

#[test]
fn values_become_columns() {
    let q = "SELECT * FROM (SELECT g, b, n FROM t) s PIVOT (sum(n) FOR b IN (true AS yes, false)) ORDER BY g";
    assert_eq!(names(q), ["g", "yes", "false"]);
    assert_eq!(rows(q), ["a 10 NULL", "b NULL 50", "NULL 40 NULL"]);
    assert_eq!(names("SELECT * FROM t PIVOT (sum(n) AS s, count(*) FOR g IN ('a', 'b' AS x) GROUP BY b) p"), ["b", "a_s", "a_count(*)", "x_s", "x_count(*)"]);
    // Expressions over aggregates, each of which sees only the rows of its value.
    assert_eq!(rows("SELECT * FROM (SELECT g, n FROM t) PIVOT (max(n) - min(n) + count(*) FILTER (WHERE n > 10) FOR g IN ('a', 'b'))"), ["21 1"]);
    assert_eq!(rows("SELECT p.g, two, w FROM t AS z PIVOT (min(z.x) FOR id IN (1 AS one, 2 AS two) GROUP BY g) AS p JOIN u ON u.g = p.g"), ["a NULL 1.0"]);
    assert_eq!(names("SELECT * FROM e PIVOT (count(*) FOR d IN (DATE '2013-07-01', '2013-07-02') GROUP BY ts)"), ["ts", "2013-07-01", "2013-07-02"]);
    assert_eq!(rows("SELECT * FROM (SELECT id, n, x FROM t WHERE id < 4) UNPIVOT (v FOR k IN (n, x AS 'the x')) ORDER BY id, k"), ["1 n 10.0", "1 the x 0.5", "2 the x 1.5", "3 n 30.0"]);
    assert_eq!(rows("SELECT * FROM (SELECT g, b, n FROM t) PIVOT (sum(n) FOR b IN (true AS yes, false AS no)) UNPIVOT (n FOR b IN (yes, no)) AS q ORDER BY n"), ["a yes 10", "NULL yes 40", "b no 50"]);
    // Neither word is reserved.
    assert_eq!(rows("SELECT pivot.id FROM t pivot WHERE id = 1"), ["1"]);
    for (sql, says) in [
        ("SELECT * FROM t PIVOT (sum(n) FOR g IN (SELECT g FROM u))", "PIVOT without the values in the text"),
        ("SELECT * FROM t PIVOT (sum(n) FOR g)", "PIVOT without the values in the text"),
        ("SELECT * FROM t PIVOT (n FOR g IN ('a'))", "PIVOT needs aggregates"),
        ("SELECT * FROM t PIVOT (sum(n) FOR g IN (id))", "no constant"),
        ("SELECT * FROM t PIVOT (sum(nope) FOR g IN ('a'))", "unknown column 'nope'"),
        ("SELECT * FROM t UNPIVOT (v FOR k IN (n, nope))", "unknown column 'nope'"),
        ("PIVOT t ON g USING sum(n)", ""),
    ] {
        let m = error(sql).message;
        assert!(m.contains(says), "{sql}: {m}");
    }
}
