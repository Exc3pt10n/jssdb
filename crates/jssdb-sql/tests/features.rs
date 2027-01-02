//! Hand-computed results for every supported feature, on every backend.

mod common;
use common::{db, names, rows, run};
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_sql::compile;
use jssdb_storage::{Database, load_csv};
use jssdb_types::{Error, Value};

#[test]
fn projection_aliases_and_star() {
    assert_eq!(rows("SELECT id, n + 1 AS m FROM t WHERE id <= 2"), ["1 11", "2 NULL"]);
    assert_eq!(rows("select * from u where w = 4.0"), ["9 NULL 4.0"]);
    assert_eq!(names("SELECT id AS k, n+1, count, sum(x) FROM (SELECT id, n, x, id AS count FROM t) GROUP BY id, n, count"), ["k", "n+1", "count", "sum(x)"]);
    assert_eq!(names("SELECT id, id, n AS id_1, id FROM t"), ["id", "id_2", "id_1", "id_3"]);
    assert_eq!(rows("SELECT q.id FROM t q WHERE q.id = 3;"), ["3"]);
    assert_eq!(rows("SELECT \"select\", \"a\"\"b\" FROM \"Odd Name\""), ["7 8"]);
    assert_eq!(rows("SELECT 1 AS one, 'it''s' AS s, TRUE AS b FROM t WHERE id = 1 -- c\n/* d */"), ["1 it's true"]);
}

#[test]
fn literals() {
    let q = "SELECT -9223372036854775808 AS a, 9223372036854775807 AS b, 1e3 AS c, .5 AS d, \
             -2.5E-1 AS e, 3. AS f, +4 AS g FROM t WHERE id = 1";
    assert_eq!(rows(q), ["-9223372036854775808 9223372036854775807 1000.0 0.5 -0.25 3.0 4"]);
    let q = "SELECT CAST(NULL AS DOUBLE) AS a, CAST(NULL AS VARCHAR) AS b, CAST(id AS DOUBLE PRECISION) AS c FROM t WHERE id = 1";
    assert_eq!(rows(q), ["NULL NULL 1.0"]);
}

#[test]
fn arithmetic_and_precedence() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 5")).remove(0);
    assert_eq!(one("1 + 2 * 3 - 4 / 2"), "5");
    assert_eq!(one("(1 + 2) * 3"), "9");
    assert_eq!(one("10 - 3 - 2"), "5");
    assert_eq!(one("-id * 2"), "-10");
    assert_eq!(one("- - id"), "5");
    // Two integers divide like C and PostgreSQL, unlike DuckDB.
    assert_eq!(one("-7 / 2"), "-3");
    assert_eq!(one("CAST(-7 AS DOUBLE) / 2"), "-3.5");
    assert_eq!(one("-7 / 2.0"), "-3.5");
    // A constant that is an f64 by name rounds like an f64 in a column, a literal is exact.
    assert_eq!(one("CAST(CAST(2.5 AS DOUBLE) AS BIGINT), CAST(2.5 AS BIGINT), CAST(CAST('2.5' AS DOUBLE) AS BIGINT)"), "2 3 2");
    assert_eq!(one("ROUND(CAST(2.675 AS DOUBLE), 2), ROUND(2.675, 2), CAST(0.1 AS DOUBLE) * 3 = 0.3, 0.1 * 3 = 0.3"), "2.67 2.68 false false");
    // Integers meeting floats are converted.
    assert_eq!(one("id + x"), "9.0");
    assert_eq!(one("x > 3"), "true");
    assert_eq!(one("1 / 0.0"), "inf");
    // The sign of a negated zero is kept.
    assert_eq!(one("1 / -(x - 4)"), "-inf");
    assert_eq!(one("1 + NULL IS NULL"), "true");
}

#[test]
fn values_in_place_of_null() {
    let all = |e: &str| rows(&format!("SELECT {e} AS v FROM t ORDER BY id")).join(" ");
    let n = all("n");
    assert!(n.contains("NULL"));
    assert_eq!(all("COALESCE(n, 0)"), n.replace("NULL", "0"));
    assert_eq!(all("coalesce(NULL, n, id * 100)"), n.replacen("NULL", "200", 1));
    assert_eq!(all("COALESCE(n)"), n);
    // The type is the one of all values, as in CASE.
    assert_eq!(rows("SELECT COALESCE(n, 0.5) AS v FROM t WHERE id <= 2 ORDER BY id"), ["10.0", "0.5"]);
    assert_eq!(all("NULLIF(n, 30)"), n.replace("30", "NULL"));
    assert_eq!(rows("SELECT id / NULLIF(id - 1, 0) AS v FROM t WHERE id <= 2 ORDER BY id"), ["NULL", "2"]);
    assert_eq!(rows("SELECT COALESCE(SUM(n), 0) AS a, COALESCE((SELECT MAX(id) FROM t WHERE id > 99), -1) AS b FROM t WHERE id = 2"), ["0 -1"]);
    assert_eq!(rows("SELECT COUNT(*) AS c FROM t GROUP BY COALESCE(n, 0) HAVING COUNT(*) > 1"), Vec::<String>::new());
    for (sql, says) in [("COALESCE(n, 'a')", "cannot combine"), ("COALESCE()", "expression"), ("NULLIF(n)", ",")] {
        let e = jssdb_sql::compile(&format!("SELECT {sql} FROM t"), &db()).unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }
}

#[test]
fn conditions() {
    let ids = |c: &str| rows(&format!("SELECT id FROM t WHERE {c}")).join("");
    assert_eq!(ids("n = 30"), "3");
    assert_eq!(ids("n <> 30"), "145");
    assert_eq!(ids("n != 30 AND NOT n < 50"), "5");
    assert_eq!(ids("n BETWEEN 10 AND 40"), "134");
    assert_eq!(ids("n NOT BETWEEN 20 AND 40"), "15");
    assert_eq!(ids("n BETWEEN 10 AND 40 AND id > 1"), "34");
    assert_eq!(ids("id IN (1, 3, 99)"), "13");
    assert_eq!(ids("x IN (4, 0.5)"), "15");
    assert_eq!(ids("id NOT IN (1, 3)"), "245");
    // x NOT IN (..., NULL) is never true.
    assert_eq!(ids("id NOT IN (1, NULL)"), "");
    assert_eq!(ids("id IN (-1, 2, NULL)"), "2");
    assert_eq!(ids("n IS NULL"), "2");
    assert_eq!(ids("g IS NOT NULL AND x IS NOT NULL"), "125");
    assert_eq!(ids("NOT g IS NULL AND n = 10"), "1");
    assert_eq!(ids("b"), "14");
    assert_eq!(ids("NOT b"), "25");
    assert_eq!(ids("b = FALSE OR n = 30"), "235");
    // AND binds tighter than OR.
    assert_eq!(ids("id = 1 OR id = 2 AND id = 3"), "1");
    assert_eq!(ids("(id = 1 OR id = 2) AND id = 2"), "2");
    // IS binds looser than a comparison.
    assert_eq!(ids("n = 10 IS NULL"), "2");
    assert_eq!(ids("g < 'b'"), "13");
    assert_eq!(ids("NULL"), "");
    assert_eq!(ids("n = NULL"), "");
}

#[test]
fn text_functions() {
    let ids = |c: &str| rows(&format!("SELECT id FROM t WHERE {c}")).join("");
    assert_eq!(ids("g LIKE 'a'"), "13");
    assert_eq!(ids("g LIKE '%'"), "1235");
    assert_eq!(ids("g LIKE '_' AND g NOT LIKE '%a%'"), "25");
    assert_eq!(ids("g LIKE '' OR g LIKE '__'"), "");
    assert_eq!(ids("CAST(NULL AS TEXT) LIKE 'a'"), "");
    // LIKE binds like BETWEEN and IN, tighter than a comparison.
    assert_eq!(ids("g LIKE 'a' = FALSE"), "25");
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    assert_eq!(one("strlen('aé')"), "3");
    assert_eq!(one("STRLEN(NULL)"), "NULL");
    assert_eq!(one("REGEXP_REPLACE('http://www.a.de/b', '^https?://(?:www\\.)?([^/]+)/.*$', '\\1')"), "a.de");
    let q = "SELECT regexp_replace(g, '[ab]', 'x') AS k, avg(strlen(g)), count(*) FROM t GROUP BY k";
    assert_eq!(rows(q), ["NULL NULL 1", "x 1.0 4"]);
}

#[test]
fn upper_and_lower_case() {
    let one = |e: &str| rows(&format!("SELECT {e} FROM e WHERE d = '1969-12-31'")).remove(0);
    assert_eq!(one("lower('SÜß'), Upper('süß'), lower(CAST(NULL AS TEXT))"), "süß SÜß NULL");
    assert_eq!(one("1 = 1 IS TRUE, 1 = 2 IS NOT TRUE, 1 = 2 IS FALSE, (1 = NULL) IS TRUE, (1 = NULL) IS NOT FALSE"), "true true true false true");
    assert_eq!(one("'KÄFFEE' ILIKE '%ä_f%', 'a' NOT ILIKE 'B', 'abc' ILIKE 'ab', 'AB' LIKE 'ab'"), "true true false false");
}

#[test]
fn dates_and_timestamps() {
    assert_eq!(rows("SELECT * FROM e WHERE d >= '2013-07-01'"), ["2013-07-01 2013-07-01 10:59:59.5", "2013-07-02 NULL"]);
    assert_eq!(rows("SELECT min(d), max(ts), count(DISTINCT d) FROM e"), ["1969-12-31 2013-07-01 10:59:59.5 3"]);
    let one = |e: &str| rows(&format!("SELECT {e} FROM e WHERE d = '1969-12-31'")).remove(0);
    // Rounded down, also before 1970.
    assert_eq!(one("date_trunc('hour', ts), extract(minute FROM ts), extract(hour FROM ts)"), "1969-12-31 23:00:00 30 23");
    assert_eq!(one("CAST(ts AS DATE), CAST(d AS TIMESTAMP), date_trunc('day', d)"), "1969-12-31 1969-12-31 00:00:00 1969-12-31 00:00:00");
    assert_eq!(one("date_trunc('week', ts), date_trunc('MONTH', d), date_trunc('quarter', ts), date_trunc('year', d)"),
        "1969-12-29 00:00:00 1969-12-01 00:00:00 1969-10-01 00:00:00 1969-01-01 00:00:00");
    assert_eq!(one("date_trunc('quarter', DATE '2024-06-30'), date_trunc('year', TIMESTAMP '2024-12-31 23:59:59'), date_trunc('week', CAST(NULL AS DATE))"),
        "2024-04-01 00:00:00 2024-01-01 00:00:00 NULL");
    assert_eq!(one("to_timestamp('2025-02-01 13:04:05.000600', 'YYYY-MM-DD HH24:MI:SS.US'), to_timestamp('01.02.2025', 'DD.MM.YYYY'), to_date('2025-02-01', 'yyyy-mm-dd')"),
        "2025-02-01 13:04:05.0006 2025-02-01 00:00:00 2025-02-01");
    assert_eq!(one("d + 1, 2 + d, d - 1, d - DATE '1969-12-01'"), "1970-01-01 1970-01-02 1969-12-30 30");
    assert_eq!(one("CASE WHEN d IS NULL THEN d ELSE '2020-02-29' END"), "2020-02-29");
    assert_eq!(one("d < CAST(NULL AS VARCHAR), extract(hour FROM NULL)"), "NULL NULL");
    assert_eq!(one("extract(year FROM d), extract(month FROM ts), extract(DAY FROM d + 1), extract(day FROM ts)"), "1969 12 1 31");
    assert_eq!(one("DATE '1996-02-29' - INTERVAL '1' YEAR, DATE '1998-12-01' - INTERVAL '90' DAY (3), d + INTERVAL 2 DAYS"), "1995-02-28 1998-09-02 1970-01-02");
    assert_eq!(one("ts - INTERVAL 1 DAY, TIMESTAMP '2000-01-31 10:00:00' + INTERVAL 1 MONTH, NULL + INTERVAL 1 MONTH"),
        "1969-12-30 23:30:00 2000-02-29 10:00:00 NULL");
    // A date meeting a timestamp is its midnight.
    assert_eq!(rows("SELECT d FROM e WHERE ts > d AND d IN ('2013-07-01', DATE '2013-07-02')"), ["2013-07-01"]);
    assert_eq!(rows("SELECT m FROM (SELECT max(d) AS m FROM e) WHERE m BETWEEN '2013-07-02' AND '2013-07-02'"), ["2013-07-02"]);
    assert_eq!(rows("SELECT ts FROM e ORDER BY d DESC LIMIT 1 OFFSET 1"), ["2013-07-01 10:59:59.5"]);
}

#[test]
fn decimals() {
    assert_eq!(rows("SELECT * FROM m"), ["1 10.50 0.125", "2 -0.05 NULL", "3 10.50 1.000"]);
    let one = |e: &str| rows(&format!("SELECT {e} FROM m WHERE id = 1")).remove(0);
    assert_eq!(one("p + r, p - 1, -p, p * r, p * 2, id - r"), "10.625 9.50 -10.50 1.31250 21.00 0.875");
    // A quotient is an f64, and so is all that meets one, except for a constant.
    assert_eq!(one("p / 4, 1 / r, p / r, p + CAST(id AS DOUBLE)"), "2.625 8.0 84.0 11.5");
    assert_eq!(one("p * 0.1, p + 0.25, p * 2.50, p + (0.06 - 0.01)"), "1.050 10.75 26.250 10.55");
    assert_eq!(one("p + 1e-30, p / 0"), "10.5 inf");
    assert_eq!(one("CAST('1.5' AS DECIMAL(3,2)), CAST(id AS NUMERIC(3,1)), CAST(p AS DECIMAL(9,3)), CAST(p AS DOUBLE)"), "1.50 1.0 10.500 10.5");
    assert_eq!(one("CASE WHEN r > 1 THEN p ELSE 0 END, CASE id WHEN 1 THEN 0.5 WHEN 2 THEN r ELSE p END"), "0.00 0.500");
    assert_eq!(one("CASE id WHEN 1 THEN 0.5 WHEN 2 THEN 1e0 / id ELSE p END, NULL / p, p + NULL"), "0.5 NULL NULL");
    // Fewer places round, a half away from zero.
    assert_eq!(rows("SELECT CAST(p - 10.25 AS DECIMAL(9,1)), round(10.25 - p, 1), round(p), round(-p, 1), round(p, 4) FROM m ORDER BY id"),
        ["0.3 -0.3 11 -10.5 10.5000", "-10.3 10.3 0 0.1 -0.0500", "0.3 -0.3 11 -10.5 10.5000"]);
    assert_eq!(rows("SELECT round(NULL * p, 1) FROM m WHERE id = 1"), ["NULL"]);
    assert_eq!(rows("SELECT round(sum(p * r), 2) FROM m"), ["11.81"]);
    // A division that is rounded is exact: 10.50 * k / n and -0.05 * k / n, halves away from zero.
    for k in [1i64, 7, 13, -29] {
        for n in [3i64, 7, -8, 1000] {
            let exact = |cents: i64| {
                let (a, b) = (cents * k * 10, n);
                let v = (2 * a.abs() + b.abs()) / (2 * b.abs()) * a.signum() * b.signum();
                format!("{}{}.{:03}", if v < 0 { "-" } else { "" }, v.abs() / 1000, v.abs() % 1000)
            };
            let sql = format!("SELECT round(p * {k} / {n}, 3), CAST(p * {k} / {n} AS DECIMAL(12,3)) FROM m WHERE id < 3 ORDER BY id");
            assert_eq!(rows(&sql), [1050, -5].map(|c| format!("{0} {0}", exact(c))), "{sql}");
        }
    }
    assert_eq!(rows("SELECT round(p / r, 1), round(id / r, 2) FROM m ORDER BY id"), ["84.0 8.00", "NULL NULL", "10.5 3.00"]);
    assert_eq!(rows("SELECT round(p / r, 1), CAST(p / r AS DECIMAL(9,1)) FROM m WHERE id = 1 GROUP BY p / r"), ["84.0 84.0"]);
    assert_eq!(rows("SELECT round(p / r, 1) FROM m WHERE id = 1 GROUP BY p, r"), ["84.0"]);
    // Every result counts for the common scale, wherever it stands.
    let each = |e: &str| rows(&format!("SELECT {e} FROM m ORDER BY id")).join(" ");
    assert_eq!(each("CASE id WHEN 1 THEN 0.005 WHEN 2 THEN 0.05 ELSE p END"), "0.005 0.050 10.500");
    assert_eq!(each("CASE id WHEN 1 THEN p WHEN 2 THEN 0.005 ELSE 1 END"), "10.500 0.005 1.000");
    assert_eq!(each("CASE id WHEN 1 THEN id WHEN 2 THEN 0.125 ELSE p END"), "1.000 0.125 10.500");
    assert_eq!(each("CASE id WHEN 1 THEN p WHEN 2 THEN 1000000000000000000 ELSE 0.5 END"), "10.5 1e18 0.5");
    assert_eq!(each("CASE id WHEN 1 THEN 0.005 WHEN 2 THEN NULL ELSE 1e-30 + p END"), "0.005 NULL 10.5");
    let ids = |c: &str| rows(&format!("SELECT id FROM m WHERE {c}")).join("");
    assert_eq!(ids("p = 10.5"), "13");
    assert_eq!(ids("p > 10.499"), "13");
    assert_eq!(ids("p BETWEEN -0.06 + 0.01 AND 1"), "2");
    assert_eq!(ids("p < 100000000000000000000.0"), "123");
    assert_eq!(ids("r IN (1, 0.125, 7e0)"), "13");
    assert_eq!(rows("SELECT a.id, b.id FROM m a JOIN m b ON a.r = b.id"), ["3 1"]);
    // The f64 nearest to 6.9833 with one rounding.
    assert_eq!(rows("SELECT sum(p), avg(p), min(p), max(r), count(DISTINCT p) FROM m"), ["20.95 6.983333333333333 -0.05 1.000 2"]);
    assert_eq!(rows("SELECT p, sum(r) FROM m GROUP BY p HAVING sum(p) > 0.5"), ["10.50 1.125"]);
    let overflow = |e: &str| assert_eq!(run(&db(), &format!("SELECT {e} FROM m")).unwrap_err(), Error::Overflow, "{e}");
    overflow("p * 9000000000000000000");
    overflow("sum(p * 9000000000000000)");
}

#[test]
fn case() {
    let all = |e: &str| rows(&format!("SELECT {e} AS v FROM t ORDER BY id")).join(" ");
    assert_eq!(all("CASE WHEN b THEN 'y' WHEN n > 20 THEN 'n' ELSE '' END"), "y  n y n");
    // Without ELSE the default is NULL, and a condition that is NULL does not hold.
    assert_eq!(all("CASE WHEN n > 20 THEN id END"), "NULL NULL 3 4 5");
    assert_eq!(all("CASE id WHEN 1 THEN 10 WHEN 2.0 THEN 0.5 WHEN NULL THEN 7 END"), "10.0 0.5 NULL NULL NULL");
    assert_eq!(all("CASE g WHEN 'a' THEN NULL ELSE b END"), "NULL false NULL true false");
    // Unlike AND, it guards: only the chosen result is evaluated.
    assert_eq!(all("CASE WHEN id = 1 THEN 0 ELSE 10 / (id - 1) END"), "0 10 5 3 2");
    assert_eq!(all("CASE WHEN id <> 1 THEN 10 / (id - 1) ELSE 0 END"), "0 10 5 3 2");
    let q = "SELECT CASE WHEN g = 'a' THEN g ELSE '' END AS s, sum(CASE WHEN b THEN n ELSE 0 END) FROM t GROUP BY s";
    assert_eq!(rows(q), [" 40", "a 10"]);
    let e = run(&db(), "SELECT CASE WHEN 1 / (id - 1) = 0 THEN 1 ELSE 2 END FROM t").unwrap_err();
    assert_eq!(e, Error::DivisionByZero);
}

#[test]
fn where_conjuncts_guard_left_to_right() {
    let d = db();
    let div = "10 / (id - 1) > 2";
    assert_eq!(rows(&format!("SELECT id FROM t WHERE id <> 1 AND {div}")), ["2", "3", "4"]);
    // Parentheses around a conjunction do not change this.
    assert_eq!(rows(&format!("SELECT id FROM t WHERE (id <> 1 AND {div}) AND TRUE")), ["2", "3", "4"]);
    let fails = |c: String| run(&d, &format!("SELECT id FROM t WHERE {c}")).unwrap_err();
    assert_eq!(fails(format!("{div} AND id <> 1")), Error::DivisionByZero);
    // Only top-level conjunctions guard.
    assert_eq!(fails(format!("NOT (id = 1 OR NOT ({div}))")), Error::DivisionByZero);
    assert_eq!(fails(format!("(id <> 1 AND {div}) = TRUE")), Error::DivisionByZero);
    // A later conjunct that cannot fail still filters.
    assert_eq!(rows(&format!("SELECT id FROM t WHERE id <> 1 AND {div} AND id <> 3")), ["2", "4"]);
    let q = "SELECT g FROM t GROUP BY g HAVING count(n) <> 1 AND 10 / (count(n) - 1) = 10";
    assert_eq!(rows(q), ["a"]);
}

#[test]
fn long_chains_stay_within_the_plan_depth() {
    let or: Vec<_> = (0..500).map(|i| format!("id = {}", i + 4)).collect();
    assert_eq!(rows(&format!("SELECT id FROM t WHERE {}", or.join(" OR "))), ["4", "5"]);
    let and: Vec<_> = (0..500).map(|i| format!("id <> {}", i + 3)).collect();
    assert_eq!(rows(&format!("SELECT id FROM t WHERE {}", and.join(" AND "))), ["1", "2"]);
    let list: Vec<_> = (2..2000).map(|i| i.to_string()).collect();
    assert_eq!(rows(&format!("SELECT count(*) FROM t WHERE id IN ({})", list.join(","))), ["4"]);
}

#[test]
fn inner_joins() {
    let q = "SELECT t.id, u.g, w FROM t JOIN u ON t.id = u.id";
    let want = ["1 a 1.0", "3 c 2.0", "3 d 3.0"];
    assert_eq!(rows(q), want);
    assert_eq!(rows("SELECT t.id, u.g, w FROM t INNER JOIN u ON u.id = t.id"), want);
    // NULL never matches: rows 4 of t and 9 of u.
    assert_eq!(rows("SELECT a.id, b.id FROM t a JOIN u b ON a.g = b.g"), ["1 1", "3 1"]);
    assert_eq!(rows("SELECT a.id FROM t a JOIN u b ON a.g = b.g AND (b.id = a.id)"), ["1"]);
    assert_eq!(names("SELECT * FROM t JOIN u ON t.id = u.id"), ["id", "g", "n", "x", "b", "id_1", "g_1", "w"]);
    assert_eq!(rows("SELECT u.* FROM t JOIN u ON t.id = u.id WHERE n = 10"), ["1 a 1.0"]);
    // Three tables, a self-join and nothing selected from the joined ones.
    let q = "SELECT a.id FROM t a JOIN t b ON a.g = b.g JOIN u c ON c.id = b.id";
    assert_eq!(rows(q), ["1", "1", "1", "3", "3", "3"]);
    assert_eq!(rows("SELECT count(*) FROM t JOIN u ON t.id = u.id"), ["3"]);
}

#[test]
fn joins_by_where() {
    let want = ["1 a 1.0", "3 c 2.0", "3 d 3.0"];
    assert_eq!(rows("SELECT t.id, u.g, w FROM t, u WHERE t.id = u.id"), want);
    assert_eq!(rows("SELECT t.id, u.g, w FROM t CROSS JOIN u WHERE u.id = t.id AND t.id < 9"), want);
    // The equality is a key and no filter above a product.
    let keys = |sql: &str| jssdb_jqir::print(&jssdb_sql::compile(sql, &db()).unwrap().plan).matches("(i64 1)").count();
    assert_eq!(keys("SELECT t.id FROM t, u WHERE t.id = u.id"), 0);
    assert_eq!(keys("SELECT t.id FROM t, u"), 2);
    // m is connected only through u, which comes later. The columns keep their order.
    let q = "SELECT * FROM (SELECT id a FROM t) x, (SELECT id b, p FROM m) y, (SELECT id c, w FROM u) z WHERE a = c AND w = b";
    assert_eq!(rows(q), ["1 1 10.50 1 1.0", "3 2 -0.05 3 2.0", "3 3 10.50 3 3.0"]);
    assert_eq!(keys(q), 0);
    // Equalities that every branch of an OR has.
    let q = "SELECT t.id, w FROM t, u WHERE t.id = u.id AND n < 20 OR u.id = t.id AND w > 2";
    assert_eq!(rows(q), ["1 1.0", "3 3.0"]);
    assert_eq!(keys(q), 0);
    assert_eq!(rows("SELECT t.id, w FROM t, u WHERE t.id = u.id AND n < 20 OR t.id = 5 AND w > 2"), ["1 1.0", "5 3.0", "5 4.0"]);
    // Conditions of ON beyond keys, of one table or both.
    assert_eq!(rows("SELECT t.id, u.id FROM t JOIN u ON t.id > u.id AND u.g = 'd'"), ["4 3", "5 3"]);
    assert_eq!(rows("SELECT t.id, u.id FROM t JOIN u ON t.id = 2 AND u.id = 9 OR t.id = u.id * 5"), ["2 9", "5 1"]);
    assert_eq!(rows("SELECT count(*) FROM t, u, m"), ["60"]);
    // A key that can fail stays where the parts before it guard it.
    assert_eq!(rows("SELECT t.id FROM t, u WHERE t.id <> 1 AND 2 / (t.id - 1) = u.id AND w < 2"), ["3"]);
}

/// Equalities in WHERE that can fail become keys if no row is computed that an earlier part has removed.
#[test]
fn joins_by_where_with_computed_sides() {
    let keys = |sql: &str| jssdb_jqir::print(&jssdb_sql::compile(sql, &db()).unwrap().plan).matches(" (i64 1)))").count() < 2;
    let check = |sql: &str, want: &[&str], key| {
        assert_eq!(rows(sql), want, "{sql}");
        assert_eq!(keys(sql), key, "{sql}");
    };
    check("SELECT t.id, w FROM t, u WHERE t.id * 3 = u.id", &["1 2.0", "1 3.0", "3 4.0"], true);
    check("SELECT t.id, w FROM u, t WHERE u.id = t.id * 3 AND w > 2", &["1 3.0", "3 4.0"], true);
    // Earlier parts of one side guard it, whichever side that is.
    check("SELECT t.id FROM t, u WHERE t.id <> 1 AND w < 2 AND 2 / (t.id - 1) = u.id", &["3"], true);
    check("SELECT t.id FROM u, t WHERE t.id <> 1 AND 2 / (t.id - 1) = u.id AND w < 2", &["3"], true);
    check("SELECT t.id, w FROM t, u WHERE u.id <> 3 AND 9 / (u.id - 3) = t.id - 3", &["4 4.0"], true);
    // One of both sides, or with a subquery, does so only after the join.
    check("SELECT t.id, w FROM t, u WHERE t.id < u.id AND 10 / (u.id - t.id) = t.id + 1", &[], false);
    check("SELECT t.id FROM t, u WHERE t.id <> (SELECT min(id) FROM u) AND 2 / (t.id - 1) = u.id AND w < 2", &["3"], false);
    // With a key that cannot fail, the others are conditions, which see only the rows that match.
    check("SELECT t.id, w FROM t, u WHERE t.id = u.id AND 6 / t.id = u.id * 6", &["1 1.0"], true);
    // So does a part that concerns a third table, which may come later.
    let mut d = Database::default();
    for (name, rows) in [("a", "1,0\n2,6\n3,4\n"), ("b", "2,2\n3,1\n1,5\n"), ("c", "7,1\n8,2\n")] {
        d.insert(name, load_csv(&format!("id:i64,k:i64\n{rows}")).unwrap());
    }
    for (from, want) in [
        ("a, b, c WHERE a.id > b.k", [2, 1, 7]),
        ("a, c, b WHERE a.id = b.k + 1", [2, 1, 7]),
        ("c, a LEFT JOIN b ON a.id = b.id WHERE b.k = a.id", [2, 2, 7]),
    ] {
        let got = run(&d, &format!("SELECT a.id, b.k, c.id FROM {from} AND 12 / a.k = c.k * 2"));
        assert_eq!(got.unwrap().rows, [want.map(Value::Int64)], "{from}");
    }
    // A third table, and one that need not match.
    check("SELECT a.id, b.id, c.id FROM t a, t b, t c WHERE a.id + 1 = b.id AND b.id + 2 = c.id", &["1 2 4", "2 3 5"], true);
    check("SELECT a.id, b.id, w FROM t a LEFT JOIN u ON a.id = u.id, t b WHERE w IS NULL AND a.id + 1 = b.id", &["2 3 NULL", "4 5 NULL"], true);
    check("SELECT a.id, b.id FROM t a RIGHT JOIN t b ON a.id = b.id, m WHERE a.id + 1 = m.id AND b.id > 1", &["2 2"], true);
    let e = |sql: &str| run(&db(), sql).unwrap_err();
    assert_eq!(e("SELECT t.id FROM t, u WHERE 2 / (t.id - 1) = u.id AND t.id <> 1"), Error::DivisionByZero);
}

#[test]
fn left_joins() {
    assert_eq!(rows("SELECT t.id, u.g, w FROM t LEFT JOIN u ON t.id = u.id"), ["1 a 1.0", "2 NULL NULL", "3 c 2.0", "3 d 3.0", "4 NULL NULL", "5 NULL NULL"]);
    // ON decides what matches, WHERE what stays.
    assert_eq!(rows("SELECT t.id, w FROM t LEFT OUTER JOIN u ON t.id = u.id AND w > 2 WHERE t.id < 4"), ["1 NULL", "2 NULL", "3 3.0"]);
    assert_eq!(rows("SELECT t.id, w FROM t LEFT JOIN u ON t.id = u.id AND n > 20 AND n + 0 > w WHERE t.id < 4"), ["1 NULL", "2 NULL", "3 2.0", "3 3.0"]);
    assert_eq!(rows("SELECT t.id FROM t LEFT JOIN u ON t.id = u.id WHERE u.id IS NULL"), ["2", "4", "5"]);
    assert_eq!(rows("SELECT t.id, u.id FROM t LEFT JOIN u ON t.id > u.id * 4"), ["1 NULL", "2 NULL", "3 NULL", "4 NULL", "5 1"]);
    assert_eq!(rows("SELECT id, x.w FROM t LEFT JOIN (SELECT w FROM u) x ON b AND n < 40"), ["1 1.0", "1 2.0", "1 3.0", "1 4.0", "2 NULL", "3 NULL", "4 NULL", "5 NULL"]);
    // The condition of a later join sees the NULLs, that of a WHERE as well.
    let q = "SELECT a.id, b.w, c.p FROM t a LEFT JOIN u b ON a.id = b.id LEFT JOIN m c ON c.id = b.w";
    assert_eq!(rows(q), ["1 1.0 10.50", "2 NULL NULL", "3 2.0 -0.05", "3 3.0 10.50", "4 NULL NULL", "5 NULL NULL"]);
    assert_eq!(rows("SELECT a.id, c.id FROM t a LEFT JOIN u b ON a.id = b.id JOIN m c ON c.id = b.w"), ["1 1", "3 2", "3 3"]);
    assert_eq!(rows("SELECT a.id, b.w, c.id FROM t a LEFT JOIN u b ON a.id = b.id, m c WHERE c.id = a.id AND b.g IS NULL"), ["2 NULL 2"]);
    assert_eq!(rows("SELECT u.g, count(*), count(u.id), count(DISTINCT t.id) FROM t LEFT JOIN u ON t.id = u.id GROUP BY u.g"), ["NULL 3 0 3", "a 1 1 1", "c 1 1 1", "d 1 1 1"]);
}

#[test]
fn right_and_full_joins() {
    assert_eq!(rows("SELECT u.id, w, t.id FROM t RIGHT JOIN u ON t.id = u.id"), ["1 1.0 1", "3 2.0 3", "3 3.0 3", "9 4.0 NULL"]);
    assert_eq!(rows("SELECT t.id, u.id FROM t RIGHT OUTER JOIN u ON t.id = u.id AND n > 10"), ["3 3", "3 3", "NULL 1", "NULL 9"]);
    assert_eq!(rows("SELECT t.id, u.id FROM t FULL OUTER JOIN u ON t.id = u.id"), ["1 1", "2 NULL", "3 3", "3 3", "4 NULL", "5 NULL", "NULL 9"]);
    // A condition on one side alone removes no rows of either.
    assert_eq!(rows("SELECT t.id, u.id FROM t FULL JOIN u ON t.id = u.id AND w > 2"), ["1 NULL", "2 NULL", "3 3", "4 NULL", "5 NULL", "NULL 1", "NULL 3", "NULL 9"]);
    assert_eq!(rows("SELECT u.id FROM t FULL JOIN u ON t.id = u.id WHERE t.id IS NULL"), ["9"]);
    // Without a key, and without any column.
    assert_eq!(rows("SELECT t.id, u.id FROM t FULL JOIN u ON t.id > u.id * 4"), ["1 NULL", "2 NULL", "3 NULL", "4 NULL", "5 1", "NULL 3", "NULL 3", "NULL 9"]);
    assert_eq!(rows("SELECT count(*) FROM t FULL JOIN u ON true"), ["20"]);
    assert_eq!(rows("SELECT count(*) FROM t RIGHT JOIN u ON false"), ["4"]);
    // The column order stays that of FROM.
    assert_eq!(names("SELECT * FROM t RIGHT JOIN u ON t.id = u.id"), names("SELECT * FROM t LEFT JOIN u ON t.id = u.id"));
    // WHERE takes effect after the join, even on tables before it.
    assert_eq!(rows("SELECT a.id, b.id FROM t a RIGHT JOIN u b ON a.id = b.id WHERE a.n > 10"), ["3 3", "3 3"]);
    assert_eq!(rows("SELECT a.id, c.id FROM t a CROSS JOIN u b RIGHT JOIN m c ON c.id = a.id WHERE a.id = b.id"), ["1 1", "3 3", "3 3"]);
}

#[test]
fn new_names_for_columns() {
    assert_eq!(rows("SELECT c, a, s.n FROM t AS s(a, c) WHERE a = 1"), ["a 1 10"]);
    assert_eq!(names("SELECT * FROM (SELECT id, count(*) FROM t GROUP BY id) q (k, n)"), ["k", "n"]);
}

#[test]
fn join_keys_may_be_computed() {
    // i64 against f64 converts the integer side.
    assert_eq!(rows("SELECT t.id, u.id FROM t JOIN u ON w = t.id"), ["1 1", "2 3", "3 3", "4 9"]);
    assert_eq!(rows("SELECT t.id, w FROM t JOIN u ON t.id * 3 = u.id"), ["1 2.0", "1 3.0", "3 4.0"]);
    let q = "SELECT a.id, c.id FROM t a JOIN u b ON a.id + 2 = b.id JOIN t c ON c.id - 1 = a.id AND b.w = c.id";
    assert_eq!(rows(q), ["1 2"]);
}

#[test]
fn aggregates() {
    let q = "SELECT COUNT(*), count(n), sum(n), min(n), max(n), avg(n), sum(x), avg(x) FROM t";
    assert_eq!(rows(q), ["5 4 130 10 50 32.5 4.0 1.0"]);
    assert_eq!(rows("SELECT min(g), max(g), min(b), max(b) FROM t"), ["a b false true"]);
    assert_eq!(rows("SELECT count(*), sum(x), avg(x), min(id) FROM empty"), ["0 NULL NULL NULL"]);
    assert_eq!(rows("SELECT sum(n + 1) / count(n) + 1 AS v FROM t"), ["34"]);
    // The integer average cannot overflow, unlike the sum.
    let big = "(SELECT id + 9223372036854775800 AS v FROM t)";
    assert_eq!(rows(&format!("SELECT avg(v) FROM {big}")), ["9.223372036854776e18"]);
    assert_eq!(run(&db(), &format!("SELECT sum(v) FROM {big}")).unwrap_err(), Error::Overflow);
    // 0.0 and -0.0 are equal values but not interchangeable expressions.
    assert_eq!(rows("SELECT max(id / 0.0), max(id / -0.0) FROM t"), ["inf -inf"]);
}

#[test]
fn grouping() {
    let by_g = ["NULL 1 40", "a 2 40", "b 2 50"];
    assert_eq!(rows("SELECT g, count(*), sum(n) FROM t GROUP BY g"), by_g);
    assert_eq!(rows("SELECT g, count(*), sum(n) FROM t GROUP BY t.g"), by_g);
    assert_eq!(rows("SELECT g AS k, count(*), sum(n) FROM t GROUP BY k"), by_g);
    assert_eq!(rows("SELECT g, count(*), sum(n) FROM t GROUP BY 1, g"), by_g);
    // Keys can be expressions, used whole or inside larger ones.
    assert_eq!(rows("SELECT id / 2, id / 2 + 1, count(*) FROM t GROUP BY id / 2"), ["0 1 1", "1 2 2", "2 3 2"]);
    assert_eq!(rows("SELECT id / 2 AS h, count(*) FROM t GROUP BY h"), ["0 1", "1 2", "2 2"]);
    assert_eq!(rows("SELECT count(*) FROM t GROUP BY g"), ["1", "2", "2"]);
    assert_eq!(rows("SELECT g FROM t GROUP BY g"), ["NULL", "a", "b"]);
    assert_eq!(rows("SELECT * FROM (SELECT g FROM t) GROUP BY g"), ["NULL", "a", "b"]);
    // `n` is both a column and an aggregate output; only the column can be a key.
    assert_eq!(rows("SELECT count(*) AS n FROM t GROUP BY n"), ["1"; 5]);
    // An alias that shadows a column by the same column is not ambiguous.
    assert_eq!(rows("SELECT t.g AS g FROM t GROUP BY g"), ["NULL", "a", "b"]);
}

#[test]
fn count_distinct() {
    assert_eq!(rows("SELECT count(DISTINCT g) FROM t"), ["2"]);
    assert_eq!(rows("SELECT count(DISTINCT g), count(DISTINCT id / 2), count(*), avg(x) FROM t"), ["2 3 5 1.0"]);
    assert_eq!(rows("SELECT count(DISTINCT id), count(*) FROM empty"), ["0 0"]);
    assert_eq!(rows("SELECT count(DISTINCT id) FROM empty GROUP BY x"), Vec::<String>::new());
    let q = "SELECT g, count(DISTINCT b), sum(n), count(DISTINCT id + 1) + 1 FROM t GROUP BY g";
    // The group whose key is NULL survives the join of the parts.
    assert_eq!(rows(q), ["NULL 1 40 2", "a 1 40 3", "b 1 50 3"]);
    assert_eq!(rows("SELECT id / 3 AS k, x > 0 AS p, count(DISTINCT g), max(g) FROM t GROUP BY k, p"),
        ["0 true 2 b", "1 NULL 1 a", "1 false 0 NULL", "1 true 1 b"]);
    assert_eq!(rows("SELECT g FROM t GROUP BY g HAVING count(DISTINCT n) > 1 ORDER BY count(DISTINCT id), g"), ["a"]);
    assert_eq!(rows("SELECT a.g, count(DISTINCT b.w), count(*) FROM t a JOIN u b ON a.id = b.id GROUP BY a.g"), ["a 3 3"]);
    let e = run(&db(), "SELECT count(DISTINCT 1 / (id - 1)) FROM t").unwrap_err();
    assert_eq!(e, Error::DivisionByZero);
}

#[test]
fn values_of_a_group() {
    // g is a, b, a, NULL, b and n is 10, NULL, 30, 40, 50.
    assert_eq!(rows("SELECT arg_max(g, n), arg_min(g, n), max_by(id, x), min_by(id, x) FROM t"), ["b a 5 4"]);
    assert_eq!(rows("SELECT g, arg_max(id, n), arg_min(x, id), count(*) FROM t GROUP BY g"), ["NULL 4 -2.0 1", "a 3 0.5 2", "b 5 1.5 2"]);
    // A row with a NULL in either does not count, but its group stays.
    assert_eq!(rows("SELECT id, arg_max(g, n), arg_max(n, g) FROM t WHERE id IN (2, 4) GROUP BY id"), ["2 NULL NULL", "4 NULL NULL"]);
    assert_eq!(rows("SELECT arg_max(id, 1), mode(x), median(id), quantile_disc(x, 0.5) FROM empty"), ["NULL NULL NULL NULL"]);
    assert_eq!(rows("SELECT x, mode(id) FROM empty GROUP BY x"), [""; 0]);
    // The smallest of several.
    assert_eq!(rows("SELECT arg_max(id, g), mode(g), mode(n), mode(b) FROM t"), ["2 a 10 false"]);
    assert_eq!(rows("SELECT mode(id), mode() WITHIN GROUP (ORDER BY g) FROM u"), ["3 a"]);
    assert_eq!(rows("SELECT a.b, mode(b.g) AS m FROM t a CROSS JOIN t b GROUP BY a.b HAVING mode(b.id) = 1 ORDER BY mode(b.g), a.b"), ["false a", "true a", "NULL a"]);
    // Dates and decimals stay what they are.
    assert_eq!(rows("SELECT arg_max(d, ts), mode(d), quantile_disc(d, 1) FROM e"), ["2013-07-01 1969-12-31 2013-07-02"]);
    assert_eq!(rows("SELECT mode(p), arg_min(p, id), quantile_disc(p, 0.5), median(p) FROM m"), ["10.50 10.50 10.50 10.5"]);
    // As a subquery for each row.
    assert_eq!(rows("SELECT id, (SELECT arg_max(u.g, w) FROM u WHERE u.id = t.id) AS best FROM t WHERE id < 4"), ["1 a", "2 NULL", "3 d"]);
}

#[test]
fn quantiles() {
    assert_eq!(rows("SELECT median(id), median(n), quantile_cont(n, 0.25), percentile_cont(0.9) WITHIN GROUP (ORDER BY id) FROM t"), ["3.0 35.0 25.0 4.6"]);
    assert_eq!(rows("SELECT quantile_cont(id, 0), quantile_cont(id, 1), quantile_cont(id, 1.0), percentile_cont(.25) WITHIN GROUP (ORDER BY id DESC) FROM t"), ["1.0 5.0 5.0 4.0"]);
    assert_eq!(rows("SELECT quantile_disc(id, 0), quantile_disc(id, 0.2), quantile_disc(id, 0.21), percentile_disc(1) WITHIN GROUP (ORDER BY id) FROM t"), ["1 1 2 5"]);
    assert_eq!(rows("SELECT g, median(n), quantile_disc(g, 0.5) FROM t GROUP BY g"), ["NULL 40.0 NULL", "a 20.0 a", "b 50.0 b"]);
}

#[test]
fn spreads() {
    assert_eq!(rows("SELECT stddev(id), stddev_pop(id), variance(id), var_samp(id), var_pop(id) FROM t"), ["1.5811388300841898 1.4142135623730951 2.5 2.5 2.0"]);
    // One value is no sample.
    assert_eq!(rows("SELECT stddev(id), stddev_pop(id), var_pop(x) FROM t WHERE id = 1"), ["NULL 0.0 0.0"]);
    assert_eq!(rows("SELECT stddev(id), stddev_pop(id) FROM empty"), ["NULL NULL"]);
    assert_eq!(rows("SELECT g, var_pop(n), count(*) FROM t GROUP BY g"), ["NULL 0.0 1", "a 100.0 2", "b 0.0 2"]);
    // Decimals have a scale, and large numbers close to each other keep their digits.
    assert_eq!(rows("SELECT var_pop(p), var_pop(CAST(p AS DOUBLE)) FROM m"), ["24.733888888888888 24.733888888888888"]);
    assert_eq!(rows("SELECT var_pop(id + 1000000000000), var_pop(CAST(id AS DOUBLE) + 1e12) FILTER (WHERE id < 3) FROM t"), ["2.0 0.25"]);
    assert_eq!(rows("SELECT var_pop(0.1e0) FROM t"), ["0.0"]);
    assert_eq!(rows("SELECT sqrt(16), sqrt(2.25), sqrt(NULL), sqrt(-1) FROM t WHERE id = 1"), ["4.0 1.5 NULL NaN"]);
}

#[test]
fn collected_texts() {
    assert_eq!(rows("SELECT string_agg(g, ', ' ORDER BY id DESC), string_agg(id, '' ORDER BY id), group_concat(g), listagg(id, '; ') WITHIN GROUP (ORDER BY id DESC) FROM t"), ["b, a, b, a 12345 a,a,b,b 5; 4; 3; 2; 1"]);
    assert_eq!(rows("SELECT b, string_agg(DISTINCT g, '|'), string_agg(DISTINCT g, '|' ORDER BY g DESC), string_agg(id, '+' ORDER BY g NULLS FIRST, id DESC) FILTER (WHERE id <> 3) FROM t GROUP BY b"), ["NULL a a NULL", "false b b 5+2", "true a a 4+1"]);
    assert_eq!(rows("SELECT string_agg(DISTINCT id, ',' ORDER BY id DESC) FILTER (WHERE id > 2) FROM u"), ["9,3"]);
    assert_eq!(rows("SELECT string_agg(id, ',') FROM empty"), ["NULL"]);
    assert_eq!(rows("SELECT string_agg(g, ',') IS NULL, string_agg('', 'ä' ORDER BY id) FROM t WHERE id < 4 AND id <> 2"), ["false ä"]);
    assert_eq!(rows("SELECT id, (SELECT string_agg(u.g, ',') FROM u WHERE u.id = t.id) AS all_g FROM t WHERE id < 4"), ["1 a", "2 NULL", "3 c,d"]);
}

#[test]
fn filtered_and_distinct_aggregates() {
    assert_eq!(rows("SELECT count(*) FILTER (WHERE b), sum(n) FILTER (WHERE g = 'a'), count(n) FILTER (WHERE id > 9), max(id) FILTER (WHERE id > 9) FROM t"), ["2 40 0 NULL"]);
    assert_eq!(rows("SELECT g, avg(id) FILTER (WHERE id > 1), arg_max(id, n) FILTER (WHERE n < 30), count(DISTINCT id) FILTER (WHERE x > 1) FROM t GROUP BY g"),
        ["NULL 4.0 NULL 0", "a 3.0 1 0", "b 3.5 NULL 2"]);
    // Nothing is computed for rows that are left out.
    assert_eq!(rows("SELECT sum(6 / (id - 1)) FILTER (WHERE id > 1) FROM t"), ["12"]);
    assert_eq!(rows("SELECT id, sum(id) FILTER (WHERE b) OVER (ORDER BY id) FROM t"), ["1 1", "2 1", "3 1", "4 5", "5 5"]);
    assert_eq!(rows("SELECT sum(DISTINCT id), avg(DISTINCT id), count(*), max(DISTINCT id), sum(DISTINCT w) FROM u"), ["13 4.333333333333333 4 9 10.0"]);
    assert_eq!(rows("SELECT sum(DISTINCT p), avg(DISTINCT p) FROM m"), ["10.45 5.225"]);
    assert_eq!(rows("SELECT bool_and(b), bool_or(b), every(id > 0), count_if(b), count_if(id > 1) FROM t"), ["false true true 2 4"]);
    assert_eq!(rows("SELECT g, any_value(n), bool_or(x > 2), count_if(b) FROM t GROUP BY g"), ["NULL 40 false 1", "a 10 false 1", "b 50 true 0"]);
}

#[test]
fn select_distinct() {
    assert_eq!(rows("SELECT DISTINCT g FROM t"), ["NULL", "a", "b"]);
    assert_eq!(rows("SELECT ALL g FROM t WHERE g = 'a'"), ["a", "a"]);
    assert_eq!(rows("SELECT DISTINCT p, p > 1 AS q FROM m"), ["-0.05 false", "10.50 true"]);
    assert_eq!(rows("SELECT DISTINCT * FROM t WHERE id < 3"), ["1 a 10 0.5 true", "2 b NULL 1.5 false"]);
    assert_eq!(rows("SELECT DISTINCT 1 AS one FROM t"), ["1"]);
    assert_eq!(rows("SELECT DISTINCT id FROM empty"), [""; 0]);
    assert_eq!(rows("SELECT DISTINCT g, g FROM t ORDER BY g DESC NULLS FIRST LIMIT 2"), ["NULL NULL", "b b"]);
    // The expression sorted by is the one selected.
    assert_eq!(rows("SELECT DISTINCT id / 3 AS q FROM t ORDER BY id / 3 DESC"), ["1", "0"]);
    // Before LIMIT and after grouping.
    assert_eq!(rows("SELECT DISTINCT b FROM t LIMIT 2 OFFSET 1"), ["true", "NULL"]);
    assert_eq!(rows("SELECT DISTINCT count(*) AS c FROM t GROUP BY g ORDER BY c"), ["1", "2"]);
    assert_eq!(rows("SELECT DISTINCT count(*) FROM t"), ["5"]);
    assert_eq!(rows("SELECT DISTINCT g, count(*) FROM t GROUP BY g"), ["NULL 1", "a 2", "b 2"]);
    // In subqueries.
    assert_eq!(rows("SELECT count(*), count(g) FROM (SELECT DISTINCT g FROM t)"), ["3 2"]);
    assert_eq!(rows("SELECT id FROM t WHERE g IN (SELECT DISTINCT g FROM u)"), ["1", "3"]);
    assert_eq!(rows("SELECT id FROM t WHERE id = (SELECT DISTINCT id FROM u ORDER BY 1 DESC LIMIT 1 OFFSET 1)"), ["3"]);
}

#[test]
fn intersect_and_except() {
    assert_eq!(rows("SELECT id FROM t INTERSECT SELECT id FROM u"), ["1", "3"]);
    assert_eq!(rows("SELECT id FROM t EXCEPT SELECT id FROM u"), ["2", "4", "5"]);
    assert_eq!(rows("SELECT id FROM u EXCEPT DISTINCT SELECT id FROM t"), ["9"]);
    // NULLs are equal to each other.
    assert_eq!(rows("SELECT g FROM t INTERSECT SELECT g FROM u"), ["NULL", "a"]);
    assert_eq!(rows("SELECT g FROM t EXCEPT SELECT g FROM u"), ["b"]);
    assert_eq!(rows("SELECT id FROM t EXCEPT SELECT id FROM empty"), ["1", "2", "3", "4", "5"]);
    assert_eq!(rows("SELECT id FROM t INTERSECT SELECT id FROM empty"), [""; 0]);
    // g is a, b, a, NULL, b in t and a, c, d, NULL in u.
    assert_eq!(rows("SELECT g FROM t INTERSECT ALL SELECT g FROM t"), ["NULL", "a", "a", "b", "b"]);
    assert_eq!(rows("SELECT g FROM t INTERSECT ALL SELECT g FROM u"), ["NULL", "a"]);
    assert_eq!(rows("SELECT g FROM t EXCEPT ALL SELECT g FROM u"), ["a", "b", "b"]);
    assert_eq!(rows("SELECT g FROM t EXCEPT ALL SELECT g FROM u EXCEPT ALL SELECT g FROM u EXCEPT ALL SELECT g FROM m, t WHERE m.id = 1 AND t.id = 2"), ["b"]);
    // More than two parts, and a part that has a row twice does not count twice.
    assert_eq!(rows("SELECT id FROM t INTERSECT SELECT id FROM u INTERSECT SELECT id FROM m WHERE id > 1"), ["3"]);
    assert_eq!(rows("SELECT id FROM m INTERSECT SELECT id FROM u INTERSECT SELECT id FROM t WHERE id = 1"), ["1"]);
    assert_eq!(rows("SELECT id FROM u INTERSECT ALL SELECT id FROM u INTERSECT ALL SELECT id FROM u"), ["1", "3", "3", "9"]);
    // INTERSECT binds tighter, the others go from left to right.
    assert_eq!(rows("SELECT id FROM m UNION SELECT id FROM t INTERSECT SELECT id FROM u WHERE id = 9"), ["1", "2", "3"]);
    assert_eq!(rows("(SELECT id FROM m UNION SELECT id FROM t) INTERSECT SELECT id FROM u"), ["1", "3"]);
    assert_eq!(rows("SELECT id FROM t EXCEPT SELECT id FROM u UNION SELECT id FROM u WHERE id = 1"), ["1", "2", "4", "5"]);
    assert_eq!(rows("SELECT id FROM t EXCEPT (SELECT id FROM u UNION SELECT id FROM t WHERE id > 3)"), ["2"]);
    assert_eq!(rows("SELECT id FROM u UNION ALL SELECT id FROM u EXCEPT ALL SELECT id FROM t"), ["1", "3", "3", "3", "9", "9"]);
    assert_eq!(rows("SELECT id FROM t EXCEPT SELECT id FROM t WHERE id > 2 EXCEPT ALL SELECT id FROM u"), ["2"]);
    // Names, types, and what applies to the whole.
    assert_eq!(names("SELECT id AS k, id AS k FROM t EXCEPT SELECT id AS z, 1 FROM u"), ["k", "k_1"]);
    assert_eq!(rows("SELECT id FROM t INTERSECT SELECT w FROM u"), ["1.0", "2.0", "3.0", "4.0"]);
    assert_eq!(rows("SELECT NULL AS g FROM t INTERSECT SELECT g FROM u"), ["NULL"]);
    assert_eq!(rows("SELECT id AS k FROM t EXCEPT SELECT id FROM u ORDER BY k DESC LIMIT 2"), ["5", "4"]);
    assert_eq!(rows("(SELECT id FROM t ORDER BY id LIMIT 3) EXCEPT (SELECT id FROM t ORDER BY id LIMIT 1) ORDER BY 1 DESC"), ["3", "2"]);
    assert_eq!(rows("SELECT id FROM m WHERE id IN (SELECT id FROM t EXCEPT SELECT id FROM u)"), ["2"]);
    assert_eq!(rows("WITH a AS (SELECT id FROM t INTERSECT SELECT id FROM u) SELECT count(*) FROM a"), ["2"]);
    assert_eq!(common::changed(&db(), "INSERT INTO u (id, w) SELECT id, 0.0 FROM t EXCEPT SELECT id, 0.0 FROM u").unwrap().rows(), 7);
}

#[test]
fn union() {
    assert_eq!(rows("SELECT id FROM t UNION SELECT id FROM u"), ["1", "2", "3", "4", "5", "9"]);
    assert_eq!(rows("SELECT id FROM u UNION ALL SELECT id FROM u WHERE id = 3"), ["1", "3", "3", "3", "3", "9"]);
    assert_eq!(rows("SELECT g FROM u UNION DISTINCT SELECT g FROM t"), ["NULL", "a", "b", "c", "d"]);
    assert_eq!(rows("SELECT id FROM empty UNION SELECT id FROM empty"), [""; 0]);
    // From left to right: UNION drops repeated rows of everything before it.
    let one = "SELECT 1 AS x FROM t";
    assert_eq!(rows(&format!("{one} UNION ALL {one} UNION {one}")), ["1"]);
    assert_eq!(rows(&format!("{one} UNION {one} UNION ALL {one} WHERE id < 3")), ["1", "1", "1"]);
    assert_eq!(rows(&format!("{one} WHERE id = 1 UNION ALL ({one} UNION {one})")), ["1", "1"]);
    // Names come from the first part, and ORDER BY and LIMIT apply to the whole.
    assert_eq!(names("SELECT id AS k, g FROM t UNION SELECT id AS z, g FROM u"), ["k", "g"]);
    assert_eq!(names("SELECT id, id FROM t UNION SELECT id, id FROM u"), ["id", "id_1"]);
    assert_eq!(rows("SELECT id AS k FROM t UNION SELECT id FROM u ORDER BY k DESC LIMIT 2 OFFSET 1"), ["5", "4"]);
    assert_eq!(rows("SELECT id, g FROM t WHERE id < 3 UNION ALL SELECT id, g FROM u WHERE id = 1 ORDER BY 2, id + 1"), ["1 a", "1 a", "2 b"]);
    // In parentheses each part has its own.
    assert_eq!(rows("(SELECT id FROM t ORDER BY n DESC LIMIT 1) UNION ALL (SELECT id FROM t ORDER BY x LIMIT 1) ORDER BY id"), ["4", "5"]);
    assert_eq!(rows("(SELECT id FROM t ORDER BY id DESC LIMIT 3) ORDER BY id LIMIT 2"), ["3", "4"]);
    assert_eq!(rows("((SELECT id FROM t LIMIT 1))"), ["1"]);
    // Columns get common types.
    assert_eq!(rows("SELECT id FROM t WHERE id = 1 UNION SELECT w FROM u"), ["1.0", "2.0", "3.0", "4.0"]);
    assert_eq!(rows("SELECT p FROM m UNION SELECT id FROM t WHERE id = 1 UNION SELECT r FROM m"), ["-0.050", "0.125", "1.000", "10.500", "NULL"]);
    assert_eq!(rows("SELECT d FROM e WHERE d < '2000-01-01' UNION ALL SELECT ts FROM e WHERE ts IS NULL"), ["1969-12-31 00:00:00", "NULL"]);
    assert_eq!(rows("SELECT id, NULL AS g FROM t WHERE id = 1 UNION ALL SELECT NULL, g FROM t WHERE id = 1"), ["1 NULL", "NULL a"]);
    assert_eq!(rows("SELECT NULL AS d FROM t UNION SELECT d FROM e WHERE d > '2013-07-01' UNION SELECT NULL FROM t"), ["2013-07-02", "NULL"]);
    // Wherever a subquery can stand.
    assert_eq!(rows("SELECT count(*), sum(k) FROM (SELECT id AS k FROM t UNION ALL SELECT id FROM u) q WHERE k > 2"), ["6 27"]);
    assert_eq!(rows("SELECT id FROM m WHERE id IN (SELECT id FROM u UNION SELECT 2 FROM t)"), ["1", "2", "3"]);
    assert_eq!(rows("SELECT id FROM m WHERE id NOT IN (SELECT id FROM u UNION SELECT n FROM t WHERE id = 1)"), ["2"]);
    assert_eq!(rows("SELECT id FROM m WHERE EXISTS (SELECT id FROM empty UNION ALL SELECT id FROM t)"), ["1", "2", "3"]);
    assert_eq!(rows("WITH a AS (SELECT id FROM t WHERE id < 2), b(z) AS (SELECT id FROM a UNION ALL SELECT id FROM a) SELECT z FROM b UNION ALL SELECT id FROM a"), ["1", "1", "1"]);
    // An error in one part is one of the whole.
    assert_eq!(run(&db(), "SELECT id FROM t UNION ALL SELECT 1 / (id - 1) FROM t").unwrap_err(), Error::DivisionByZero);
}

#[test]
fn offset() {
    assert_eq!(rows("SELECT id FROM t ORDER BY id LIMIT 2 OFFSET 1"), ["2", "3"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY id DESC OFFSET 3"), ["2", "1"]);
    assert_eq!(rows("SELECT id FROM t LIMIT 3 OFFSET 9"), Vec::<String>::new());
    assert_eq!(rows("SELECT sum(id) FROM (SELECT id FROM t ORDER BY id LIMIT 3 OFFSET 1)"), ["9"]);
}

#[test]
fn having() {
    assert_eq!(rows("SELECT g FROM t GROUP BY g HAVING count(*) > 1 AND sum(n) > 40"), ["b"]);
    assert_eq!(rows("SELECT g FROM t GROUP BY g HAVING g IS NOT NULL"), ["a", "b"]);
    assert_eq!(rows("SELECT sum(n) FROM t HAVING count(*) > 9"), Vec::<String>::new());
    assert_eq!(rows("SELECT 1 AS one FROM t HAVING TRUE"), ["1"]);
}

#[test]
fn ordering_and_limit() {
    assert_eq!(rows("SELECT id, n FROM t ORDER BY n DESC"), ["5 50", "4 40", "3 30", "1 10", "2 NULL"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY n NULLS FIRST LIMIT 2"), ["2", "1"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY n DESC NULLS LAST LIMIT 1"), ["5"]);
    assert_eq!(rows("SELECT g, id FROM t ORDER BY 1 DESC, 2 ASC"), ["b 2", "b 5", "a 1", "a 3", "NULL 4"]);
    assert_eq!(rows("SELECT id AS k FROM t ORDER BY k DESC LIMIT 2"), ["5", "4"]);
    // An output name wins over a column, but only for a bare name.
    assert_eq!(rows("SELECT -id AS id FROM t ORDER BY id LIMIT 2"), ["-5", "-4"]);
    assert_eq!(rows("SELECT -id AS id FROM t ORDER BY t.id LIMIT 2"), ["-1", "-2"]);
    assert_eq!(rows("SELECT -id AS id FROM t ORDER BY id + 0 LIMIT 2"), ["-1", "-2"]);
    assert_eq!(rows("SELECT g FROM t GROUP BY g ORDER BY sum(n) DESC, g LIMIT 2"), ["b", "a"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY id LIMIT 0"), Vec::<String>::new());
    // Without ORDER BY, LIMIT orders by all columns.
    assert_eq!(rows("SELECT g, id FROM t LIMIT 3"), ["a 1", "a 3", "b 2"]);
    // Hidden sort columns do not reach the result.
    assert_eq!(names("SELECT g FROM t ORDER BY id, n * 2"), ["g"]);
    assert_eq!(names("SELECT g AS \"order\" FROM t ORDER BY id"), ["order"]);
}

#[test]
fn subqueries_in_from() {
    let q = "SELECT s.g, total FROM (SELECT g, sum(n) AS total FROM t GROUP BY g) AS s WHERE total > 40";
    assert_eq!(rows(q), ["b 50"]);
    let q = "SELECT a.id, b.m FROM (SELECT id, g FROM t WHERE id < 4) a \
             JOIN (SELECT g, max(id) m FROM t GROUP BY g) b ON a.g = b.g";
    assert_eq!(rows(q), ["1 3", "2 5", "3 3"]);
    // An inner LIMIT with a hidden sort column.
    assert_eq!(rows("SELECT * FROM (SELECT id FROM t ORDER BY n DESC LIMIT 2)"), ["4", "5"]);
    assert_eq!(rows("SELECT id_1 FROM (SELECT id, n AS id FROM t) WHERE id = 1"), ["10"]);
}

#[test]
fn exists_and_in_with_subqueries() {
    let ids = |c: &str| rows(&format!("SELECT id FROM t WHERE {c}")).join("");
    // u has the ids 1, 3, 3, 9 and the texts a, c, d, NULL.
    assert_eq!(ids("EXISTS (SELECT 1 FROM u WHERE u.id = t.id)"), "13");
    assert_eq!(ids("NOT EXISTS (SELECT * FROM u WHERE t.id = u.id)"), "245");
    assert_eq!(ids("EXISTS (SELECT 1 FROM u WHERE u.id = t.id AND w > 1)"), "3");
    assert_eq!(ids("EXISTS (SELECT 1 FROM u WHERE u.id = t.id AND w > x)"), "1");
    assert_eq!(ids("EXISTS (SELECT 1 FROM u WHERE u.id <> t.id AND u.g = t.g)"), "3");
    assert_eq!(ids("EXISTS (SELECT 1 FROM u)"), "12345");
    assert_eq!(ids("NOT EXISTS (SELECT 1 FROM empty)"), "12345");
    // Without GROUP BY there is always a group.
    assert_eq!(ids("EXISTS (SELECT count(*) FROM empty)"), "12345");
    assert_eq!(ids("id IN (SELECT id FROM u)"), "13");
    assert_eq!(ids("id NOT IN (SELECT id FROM u) AND b"), "4");
    assert_eq!(ids("id + 6 IN (SELECT id FROM u)"), "3");
    assert_eq!(ids("id IN (SELECT id FROM u GROUP BY id HAVING count(*) > 1)"), "3");
    assert_eq!(ids("n IN (SELECT 10 * id FROM u WHERE u.g <> t.g)"), "3");
    // A NULL in the list makes NOT IN fail or be unknown, and so does one before it.
    assert_eq!(ids("g NOT IN (SELECT g FROM u)"), "");
    assert_eq!(ids("g NOT IN (SELECT g FROM u WHERE g IS NOT NULL)"), "25");
    assert_eq!(ids("g NOT IN (SELECT g FROM u WHERE id > 99)"), "12345");
    assert_eq!(ids("g NOT IN (SELECT g FROM u WHERE u.id = t.id + 4)"), "1234");
    assert_eq!(ids("g NOT IN (SELECT g FROM u WHERE u.id = t.id)"), "2345");
    // Earlier parts still guard later ones, on either side of a subquery.
    assert_eq!(ids("id > 3 AND id IN (SELECT n / 10 FROM t) AND 1 / (id - 3) = 1"), "4");
    assert_eq!(ids("id IN (SELECT id FROM t WHERE id > 3) AND 1 / (id - 3) = 1"), "4");
    // The inner name wins.
    assert_eq!(ids("EXISTS (SELECT 1 FROM u WHERE id = 9 AND t.id = 2)"), "2");
}

#[test]
fn subqueries_as_values() {
    let ids = |c: &str| rows(&format!("SELECT id FROM t WHERE {c}")).join("");
    assert_eq!(ids("id > (SELECT avg(id) FROM u)"), "5");
    assert_eq!(ids("id = (SELECT max(id) FROM u WHERE id < 5) OR id = (SELECT min(id) FROM u)"), "13");
    assert_eq!(ids("id = (SELECT id FROM u ORDER BY w LIMIT 1)"), "1");
    // No row is NULL.
    assert_eq!(ids("(SELECT id FROM u WHERE id > 99 LIMIT 1) IS NULL"), "12345");
    assert_eq!(ids("(SELECT max(id) FROM u HAVING count(*) > 9) IS NULL"), "12345");
    assert_eq!(ids("(SELECT sum(w) FROM u WHERE u.id = t.id) > 1"), "3");
    assert_eq!(ids("(SELECT sum(w) FROM u WHERE u.id = t.id) IS NULL"), "245");
    // Where nothing matches a count is 0, also inside an expression.
    assert_eq!(ids("(SELECT count(*) FROM u WHERE u.id = t.id) = 0"), "245");
    assert_eq!(ids("(SELECT count(*) + count(DISTINCT g) FROM u WHERE u.id = t.id) * 5 = 2 * id + 14"), "3");
    assert_eq!(ids("(SELECT CASE WHEN count(*) = 0 THEN 7 ELSE max(id) END FROM u WHERE u.id = t.id) = 7"), "245");
    assert_eq!(rows("SELECT g, count(*) FROM t GROUP BY g HAVING count(*) > (SELECT min(id) FROM u) AND g < (SELECT max(g) FROM u)"), ["a 2", "b 2"]);
    // Subqueries inside subqueries.
    assert_eq!(ids("id IN (SELECT id FROM u WHERE w < (SELECT max(w) FROM u v WHERE v.id = u.id))"), "3");
}

#[test]
fn subqueries_in_select_and_order_by() {
    assert_eq!(rows("SELECT id, (SELECT max(id) FROM u) - id FROM t WHERE id < 3"), ["1 8", "2 7"]);
    assert_eq!(rows("SELECT id, (SELECT sum(w) FROM u WHERE u.id = t.id) AS s FROM t"), ["1 1.0", "2 NULL", "3 5.0", "4 NULL", "5 NULL"]);
    assert_eq!(rows("SELECT id, (SELECT count(*) FROM u WHERE u.id = t.id) FROM t"), ["1 1", "2 0", "3 2", "4 0", "5 0"]);
    assert_eq!(rows("SELECT *, (SELECT id FROM u WHERE id > 99 LIMIT 1) FROM m WHERE id = 1"), rows("SELECT *, CAST(NULL AS BIGINT) FROM m WHERE id = 1"));
    // Together with one in WHERE, twice the same, and with DISTINCT.
    let q = "SELECT (SELECT min(w) FROM u WHERE u.id = t.id), (SELECT min(w) FROM u WHERE u.id = t.id) + id FROM t WHERE id >= (SELECT min(id) + 2 FROM u)";
    assert_eq!(rows(q), ["2.0 5.0", "NULL NULL", "NULL NULL"]);
    assert_eq!(rows("SELECT DISTINCT (SELECT count(*) FROM u WHERE u.id = t.id) FROM t"), ["0", "1", "2"]);
    // Joined to the groups, not to the rows.
    assert_eq!(rows("SELECT count(*), sum(n) + (SELECT max(id) FROM u) FROM t"), ["5 139"]);
    let q = "SELECT count(*) - (SELECT count(*) FROM u) AS d, (SELECT max(id) FROM u) FROM t GROUP BY b HAVING count(*) < (SELECT max(id) FROM u)";
    assert_eq!(rows(q).len(), rows("SELECT b FROM t GROUP BY b").len());
    assert_eq!(rows("SELECT id FROM t ORDER BY (SELECT count(*) FROM u WHERE u.id = t.id) DESC, id"), ["3", "1", "2", "4", "5"]);
    assert_eq!(rows("SELECT id, (SELECT count(*) FROM u WHERE u.id = t.id) AS c FROM t ORDER BY c DESC, 1 LIMIT 2"), ["3 2", "1 1"]);
}

#[test]
fn window_frames() {
    // n is 10, NULL, 30, 40, 50 and g is a, b, a, NULL, b.
    assert_eq!(rows("SELECT id, sum(n) OVER (ORDER BY id ROWS 1 PRECEDING), avg(n) OVER (ORDER BY id ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t"),
        ["1 10 10.0", "2 10 20.0", "3 30 35.0", "4 70 40.0", "5 90 45.0"]);
    assert_eq!(rows("SELECT id, count(*) OVER (ORDER BY id ROWS BETWEEN 2 FOLLOWING AND 3 FOLLOWING), max(n) OVER (ORDER BY id ROWS BETWEEN 2 PRECEDING AND 1 PRECEDING) FROM t"),
        ["1 2 NULL", "2 2 10", "3 1 10", "4 0 30", "5 0 40"]);
    // By the values, in the direction of the order. NULLs are only near each other.
    assert_eq!(rows("SELECT n, count(*) OVER (ORDER BY n RANGE 10 PRECEDING), count(*) OVER (ORDER BY n DESC RANGE 10 PRECEDING) FROM t"),
        ["10 1 1", "30 1 2", "40 2 2", "50 2 1", "NULL 1 1"]);
    assert_eq!(rows("SELECT d, count(*) OVER (ORDER BY d RANGE INTERVAL 1 DAY PRECEDING) FROM e"), ["1969-12-31 1", "2013-07-01 1", "2013-07-02 2"]);
    assert_eq!(rows("SELECT id, count(*) OVER (ORDER BY p RANGE BETWEEN 0.5 PRECEDING AND 0.5 FOLLOWING) FROM m").len(), 3);
    assert_eq!(rows("SELECT id, sum(id) OVER (ORDER BY g GROUPS 1 PRECEDING) FROM t"), ["1 4", "2 11", "3 4", "4 11", "5 11"]);
    let q = "SELECT id, first_value(n) OVER w, last_value(n) OVER w, last_value(n IGNORE NULLS) OVER w, nth_value(n, 2) OVER w, \
             last_value(n) OVER (w ROWS BETWEEN CURRENT ROW AND UNBOUNDED FOLLOWING) FROM t WINDOW w AS (ORDER BY id)";
    assert_eq!(rows(q), ["1 10 10 10 NULL 50", "2 10 NULL 10 NULL 50", "3 10 30 30 NULL 50", "4 10 40 40 NULL 50", "5 10 50 50 NULL 50"]);
    assert_eq!(rows("SELECT id, lag(n, 1, 0) OVER (ORDER BY id), lead(n, 2, -id) OVER (ORDER BY id), lag(n, 1, 0.5) OVER (ORDER BY id) FROM t"),
        ["1 0 30 0.5", "2 10 40 10.0", "3 NULL 50 NULL", "4 30 -4 30.0", "5 40 -5 40.0"]);
    assert_eq!(rows("SELECT id, ntile(2) OVER (ORDER BY id), ntile(9) OVER (ORDER BY id), percent_rank() OVER (ORDER BY g), cume_dist() OVER (ORDER BY g) FROM t"),
        ["1 1 1 0.0 0.4", "2 1 2 0.5 0.8", "3 1 3 0.0 0.4", "4 2 4 1.0 1.0", "5 2 5 0.5 0.8"]);
    assert_eq!(rows("SELECT id, percent_rank() OVER (PARTITION BY id) FROM t WHERE id < 3"), ["1 0.0", "2 0.0"]);
    // Names belong to one SELECT. One can build on another.
    let q = "SELECT id, (SELECT max(c) FROM (SELECT count(*) OVER w AS c FROM u WINDOW w AS ())), sum(id) OVER w FROM t WINDOW v AS (PARTITION BY g), w AS (v ORDER BY id) ORDER BY rank() OVER (w), id";
    assert_eq!(rows(q), ["1 4 1", "2 4 2", "4 4 4", "3 4 4", "5 4 7"]);
}

#[test]
fn qualify() {
    assert_eq!(rows("SELECT g, id FROM t QUALIFY row_number() OVER (PARTITION BY g ORDER BY id DESC) = 1"), ["NULL 4", "a 3", "b 5"]);
    assert_eq!(rows("SELECT id, rank() OVER (ORDER BY n DESC) AS r FROM t WHERE n > 10 QUALIFY r < 3 AND id > 4"), ["5 1"]);
    // A column of the table comes before a name in SELECT.
    assert_eq!(rows("SELECT id, rank() OVER (ORDER BY n DESC) AS n FROM t QUALIFY n = 50"), ["5 1"]);
    assert_eq!(rows("SELECT g, sum(n) FROM t GROUP BY g HAVING g IS NOT NULL QUALIFY sum(n) = max(sum(n)) OVER ()"), ["b 50"]);
    assert_eq!(rows("SELECT DISTINCT b FROM t QUALIFY id > (SELECT min(id) FROM u) AND count(*) OVER () = 5 ORDER BY b LIMIT 1").len(), 1);
}

#[test]
fn window_functions() {
    let q = "SELECT id, row_number() OVER (PARTITION BY g ORDER BY id DESC), rank() OVER (ORDER BY g), dense_rank() OVER (ORDER BY g) FROM t";
    assert_eq!(rows(q), ["1 2 1 1", "2 2 3 2", "3 1 1 1", "4 1 5 3", "5 1 3 2"]);
    assert_eq!(rows("SELECT id, lag(n) OVER (ORDER BY id), lead(id, 2) OVER (ORDER BY id) + 1 FROM t"), ["1 NULL 4", "2 10 5", "3 NULL 6", "4 30 NULL", "5 40 NULL"]);
    // Peers share a value unless the frame counts rows. n is 10, NULL, 30, 40, 50.
    assert_eq!(rows("SELECT id, sum(n) OVER (ORDER BY g), sum(n) OVER (ORDER BY g, id ROWS UNBOUNDED PRECEDING) FROM t"), ["1 40 10", "2 90 40", "3 40 40", "4 130 130", "5 90 90"]);
    assert_eq!(rows("SELECT id, n / sum(n) OVER (), avg(n) OVER (PARTITION BY g), count(*) OVER () FROM t WHERE id > 2"), ["3 0 30.0 3", "4 0 40.0 3", "5 0 50.0 3"]);
    assert_eq!(rows("SELECT id, avg(p) OVER (), max(p) OVER (ORDER BY id), min(r) OVER () FROM m"), ["1 6.983333333333333 10.50 0.125", "2 6.983333333333333 10.50 0.125", "3 6.983333333333333 10.50 0.125"]);
    // Computed after grouping and HAVING, and before DISTINCT, ORDER BY and LIMIT.
    assert_eq!(rows("SELECT g, sum(n), sum(sum(n)) OVER (ORDER BY g), rank() OVER (ORDER BY count(*) DESC) FROM t GROUP BY g"), ["NULL 40 130 3", "a 40 40 1", "b 50 90 1"]);
    assert_eq!(rows("SELECT g, count(*) OVER () FROM t GROUP BY g HAVING g IS NOT NULL"), ["a 2", "b 2"]);
    assert_eq!(rows("SELECT DISTINCT count(*) OVER (PARTITION BY g) FROM t"), ["1", "2"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY count(*) OVER (PARTITION BY g), id DESC LIMIT 3"), ["4", "5", "3"]);
    assert_eq!(rows("SELECT id, count(*) OVER () AS c FROM t ORDER BY c, id LIMIT 1"), ["1 5"]);
    // The first row of each group, and a subquery beside and inside a window function.
    assert_eq!(rows("SELECT g, id FROM (SELECT g, id, row_number() OVER (PARTITION BY g ORDER BY id) AS i FROM t) WHERE i = 1"), ["NULL 4", "a 1", "b 2"]);
    assert_eq!(rows("SELECT max(id + (SELECT max(id) FROM u)) OVER (), (SELECT count(*) FROM u WHERE u.id = t.id) FROM t WHERE id > 3"), ["14 0", "14 0"]);
    assert_eq!(rows("SELECT sum(n) + (SELECT max(id) FROM u), sum(sum(n) + (SELECT max(id) FROM u)) OVER () FROM t"), ["139 139"]);
    assert_eq!(rows("SELECT id FROM t WHERE id IN (SELECT row_number() OVER (ORDER BY w) FROM u)"), ["1", "2", "3", "4"]);
    // These names are functions only before a parenthesis.
    assert_eq!(names("SELECT id AS rank, n AS row_number FROM t"), ["rank", "row_number"]);
}

#[test]
fn with_definitions() {
    let q = "WITH a AS (SELECT id, n FROM t WHERE id > 1), b(k) AS (SELECT id + 1 FROM a) SELECT a.id, k FROM a, b WHERE k = a.id";
    assert_eq!(rows(q), ["3 3", "4 4", "5 5"]);
    // A definition hides a table, but not from itself.
    assert_eq!(rows("WITH t AS (SELECT id FROM t WHERE id = 2) SELECT * FROM t"), ["2"]);
    assert_eq!(rows("WITH a AS (SELECT id FROM t) SELECT count(*) FROM (WITH a AS (SELECT id FROM u) SELECT * FROM a) q"), ["4"]);
    assert_eq!(rows("WITH a(p, q) AS (SELECT id, n FROM t) SELECT z, q FROM a AS b(z) WHERE z = (SELECT max(p) FROM a)"), ["5 50"]);
    assert_eq!(names("WITH a(p) AS (SELECT id, n FROM t) SELECT * FROM a"), ["p", "n"]);
}

#[test]
fn joined_texts() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    assert_eq!(one("'a' || 1 + 2 || TRUE || DATE '2027-01-31'"), "a3true2027-01-31");
    assert_eq!(one("CAST(1.5 AS DECIMAL(9,2)) || ' EUR'"), "1.50 EUR");
    assert_eq!(one("TIMESTAMP '2027-01-31 10:00:00.25'::VARCHAR"), "2027-01-31 10:00:00.25");
    assert_eq!(one("1e20::VARCHAR || (0.0 * -1)::VARCHAR"), "1e+200.0");
    assert_eq!(one("'a' || NULL"), "NULL");
    assert_eq!(one("concat('a', NULL, 7)"), "a7");
    // `||` binds stronger than comparisons.
    assert_eq!(one("'a' || 'b' = 'ab' AND 'a' || 'b' LIKE 'a_' AND 'a' || 'b' IN ('ab')"), "true");
}

#[test]
fn texts_that_double_fail_before_the_memory_ends() {
    let doubled = |n: usize| (0..n).fold("SELECT g AS s FROM t".to_string(), |q, _| format!("SELECT s || s AS s FROM ({q}) q"));
    assert_eq!(rows(&format!("SELECT max(strlen(s)) AS v FROM ({}) q", doubled(10))), ["1024"]);
    let d = db();
    let plan = jssdb_jqir::validate(compile(&doubled(30), &d).unwrap().plan, &d).unwrap();
    let e = execute(&plan, &d, Backend::Vectorized(VectorOptions::default()), Limits::default()).unwrap_err();
    assert!(e.to_string().contains("joins texts to more than"), "{e}");
}

#[test]
fn texts_become_numbers_and_dates() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    // The part behind the text keeps it from being a constant.
    let cast = |text: &str, ty: &str| one(&format!("CAST('{text}' || substring(id::TEXT, 2) AS {ty})"));
    for (text, ty, want) in [
        (" 0042 ", "BIGINT", "42"), ("+7", "BIGINT", "7"), ("-12.345", "DECIMAL(10, 2)", "-12.35"), (".5", "DECIMAL(3, 0)", "1"),
        ("-0.4", "DECIMAL(3, 0)", "0"), ("7", "DECIMAL(5, 2)", "7.00"), ("1e3", "DOUBLE", "1000.0"), ("2027-02-28", "DATE", "2027-02-28"),
        ("2027-02-28 10:00", "TIMESTAMP", "2027-02-28 10:00:00"), ("TRUE", "BOOLEAN", "true"), ("0", "BOOLEAN", "false"),
    ] {
        assert_eq!(cast(text, ty), want, "{text} as {ty}");
    }
    let bad = [
        ("", "BIGINT"), ("1.5", "BIGINT"), ("1,5", "DECIMAL(5, 1)"), ("1.2x", "DECIMAL(5, 1)"), ("1.é", "DECIMAL(5, 0)"), (".", "DECIMAL(5, 0)"),
        ("9223372036854775808", "BIGINT"), ("9223372036854775807.5", "DECIMAL(18, 0)"), ("1e999", "DOUBLE"), ("2027-02-30", "DATE"),
        ("28.02.2027", "DATE"), ("x", "TIMESTAMP"), ("maybe", "BOOLEAN"),
    ];
    for (text, ty) in bad {
        let e = run(&db(), &format!("SELECT CAST('{text}' || substring(id::TEXT, 2) AS {ty}) FROM t WHERE id = 1")).unwrap_err();
        assert!(e.to_string().starts_with(&format!("'{text}' is no ")), "{text} as {ty}: {e}");
        assert_eq!(one(&format!("TRY_CAST('{text}' AS {ty})")), "NULL", "{text} as {ty}");
    }
    // Only rows that a query uses may fail.
    assert_eq!(rows("SELECT CASE WHEN id = 1 THEN CAST('1' AS BIGINT) ELSE CAST(g AS BIGINT) END FROM t WHERE id = 1"), ["1"]);
    assert_eq!(rows("SELECT CAST(NULLIF(g, g) AS BIGINT) FROM t WHERE id = 1"), ["NULL"]);
}

#[test]
fn time_between_two_points() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    let (a, b) = ("TIMESTAMP '2026-03-01 09:59:00'", "TIMESTAMP '2026-03-01 12:01:30'");
    assert_eq!(one(&format!("extract(epoch FROM {b} - {a}) / 60")), "122.5");
    // Hours that begin in between, not whole ones.
    assert_eq!(one(&format!("date_diff('hour', {a}, {b})")), "3");
    assert_eq!(one(&format!("DATEDIFF(minutes, {a}, {b})")), "122");
    assert_eq!(one(&format!("date_diff('day', {a}, NULL)")), "NULL");
    assert_eq!(one("extract(epoch FROM DATE '2026-03-02' - DATE '2026-03-01')"), "86400.0");
    assert_eq!(one("lpad(7, 3, '0') || rpad('a', 2) || '.'"), "007a .");
}

#[test]
fn numbers_lose_decimal_places() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    // Not constants: computed for each row.
    assert_eq!(one("round(id * 2.5::DOUBLE)"), "3.0");
    assert_eq!(one("CAST(id * 2.5::DOUBLE AS BIGINT) + CAST(id * 3.5::DOUBLE AS INTEGER)"), "6");
    assert_eq!(one("CAST(id * 2.5::DOUBLE AS DECIMAL(5, 0))"), "3");
    assert_eq!(one("round(extract(epoch FROM TIMESTAMP '2026-01-01 12:50:00' - TIMESTAMP '2026-01-01 10:00:00') / 3600, 2)"), "2.83");
    for e in ["CAST(id * 1e19 AS BIGINT)", "CAST(id * 1e17 AS DECIMAL(18, 2))", "CAST(id * CAST('nan' AS DOUBLE) AS BIGINT)"] {
        assert_eq!(run(&db(), &format!("SELECT {e} FROM t WHERE id = 1")).unwrap_err(), jssdb_types::Error::Overflow, "{e}");
    }
}

#[test]
fn substrings() {
    let one = |e: &str| rows(&format!("SELECT {e} AS v FROM t WHERE id = 1")).remove(0);
    assert_eq!(one("substring('größer' FROM 3 FOR 2)"), "öß");
    assert_eq!(one("SUBSTRING('größer', 5)"), "er");
    assert_eq!(one("substr('ab' FROM 9) = ''"), "true");
    assert_eq!(one("substring(CAST(NULL AS VARCHAR), 1, 1)"), "NULL");
    assert_eq!(rows("SELECT id FROM t WHERE substring(g, 1, 1) IN ('b', 'c')"), ["2", "5"]);
}

#[test]
fn recursive_definitions() {
    let numbers = "WITH RECURSIVE r(n) AS (SELECT 1 FROM t WHERE id = 1 UNION ALL SELECT n + 1 FROM r WHERE n < 5)";
    assert_eq!(rows(&format!("{numbers} SELECT n FROM r ORDER BY n")), ["1", "2", "3", "4", "5"]);
    // It is computed once, whatever reads it, also in a subquery.
    assert_eq!(rows(&format!("{numbers} SELECT COUNT(*) AS c, SUM(a.n) AS s FROM r AS a JOIN r AS b ON a.n = b.n WHERE a.n IN (SELECT n FROM r WHERE n > 2)")), ["3 12"]);
    // A tree: 1 has 2 and 3, 3 has 4. Every node with all that is below it.
    let edges = "e(a, b) AS (SELECT CASE id WHEN 4 THEN 3 ELSE 1 END, id FROM t WHERE id BETWEEN 2 AND 4)";
    let q = format!("WITH RECURSIVE {edges}, below(top, node, depth) AS (SELECT a, b, 1 FROM e UNION ALL SELECT r.top, e.b, r.depth + 1 FROM below AS r JOIN e ON e.a = r.node) SELECT * FROM below ORDER BY 1, 2");
    assert_eq!(rows(&q), ["1 2 1", "1 3 1", "1 4 2", "3 4 1"]);
    // A circle ends if repeated rows are dropped, and is an error if not.
    let circle = |all: &str| format!("WITH RECURSIVE c AS (SELECT 1 AS n FROM t WHERE id = 1 UNION {all} SELECT CASE WHEN n = 3 THEN 1 ELSE n + 1 END FROM c) SELECT SUM(n) AS s FROM c");
    assert_eq!(rows(&circle("")), ["6"]);
    let q = compile(&circle("ALL"), &db()).unwrap();
    let plan = jssdb_jqir::validate(q.plan, &db()).unwrap();
    let e = jssdb_execution::execute(&plan, &db(), jssdb_execution::Backend::Vectorized(Default::default()), Default::default()).unwrap_err();
    assert!(e.to_string().contains("did not end after"), "{e}");
    // Texts and NULLs, nothing at all in the first part, and a second recursion that reads the first.
    let q = "WITH RECURSIVE a(id, g) AS (SELECT id, g FROM t WHERE id = 1 UNION ALL SELECT a.id + 1, t.g FROM a JOIN t ON t.id = a.id + 1), \
             b AS (SELECT id FROM a WHERE id > 99 UNION SELECT id + 1 FROM b) SELECT a.g FROM a LEFT JOIN b ON a.id = b.id ORDER BY a.id";
    assert_eq!(rows(q), rows("SELECT g FROM t ORDER BY id"));
    // The word alone is a name, and a definition need not be recursive.
    assert_eq!(rows("WITH recursive AS (SELECT id FROM t WHERE id = 1) SELECT * FROM recursive"), ["1"]);
    assert_eq!(rows("WITH RECURSIVE a AS (SELECT id FROM t WHERE id = 1) SELECT id FROM a"), ["1"]);
}
