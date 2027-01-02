//! What is refused, with kind and position, and robustness against damaged input.

mod common;
use common::{Rng, db, error};
use jssdb_jqir::validate;
use jssdb_sql::ErrorKind::{self, *};
use jssdb_execution::{Backend, Limits, execute};
use jssdb_sql::{MAX_SQL_BYTES, Statement, compile, compile_statement};

fn check(kind: ErrorKind, cases: &[(&str, &str)]) {
    for (sql, part) in cases {
        let e = error(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
        assert!(sql.is_char_boundary(e.offset), "{sql}\n{e:?}");
    }
}

#[test]
fn unsupported_constructs_are_named() {
    check(Unsupported, &[
        ("BEGIN ISOLATION LEVEL SERIALIZABLE", "strictest"),
        ("ROLLBACK TO a", "savepoints"),
        ("SAVEPOINT a", "savepoints"),
        ("BEGIN", "anything but SELECT"),
        ("SELECT t.id FROM t, m RIGHT JOIN u ON m.id = u.id", "RIGHT or FULL JOIN behind a comma"),
        ("SELECT t.id FROM t, m FULL JOIN u ON m.id = u.id", "RIGHT or FULL JOIN behind a comma"),
        ("SELECT id FROM t WHERE id = (SELECT id FROM u EXCEPT SELECT id FROM u)", "several rows"),
        ("WITH RECURSIVE a AS (SELECT id FROM t EXCEPT SELECT id FROM a) SELECT id FROM a", "is not SELECT ... UNION"),
        ("SELECT id FROM t WHERE id = (SELECT id FROM u UNION SELECT id FROM u)", "several rows"),
        ("SELECT id FROM t WHERE EXISTS (SELECT id FROM u UNION SELECT id FROM u WHERE w = x)", "this kind of subquery"),
        ("WITH RECURSIVE a AS (SELECT id FROM a) SELECT id FROM a", "is not SELECT ... UNION"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION SELECT id FROM a LIMIT 3) SELECT id FROM a", "ORDER BY and LIMIT"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT a.id FROM a JOIN a AS b ON a.id = b.id) SELECT id FROM a", "once in FROM"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT id FROM t WHERE id IN (SELECT id FROM a)) SELECT id FROM a", "once in FROM"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT a.id FROM t LEFT JOIN a ON a.id = t.id) SELECT id FROM a", "outer join in the recursive"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT MAX(id) FROM a) SELECT id FROM a", "grouping"),
        ("WITH RECURSIVE a AS (SELECT id FROM a UNION ALL SELECT id FROM t) SELECT id FROM a", "once in FROM"),
        ("SELECT id FROM t WHERE g LIKE 'a%' ESCAPE '!'", "ESCAPE"),
        ("SELECT id FROM t WHERE g LIKE g", "string literal"),
        ("SELECT regexp_replace(g, g, '') FROM t", "string literal"),
        ("SELECT regexp_replace(g, 'a', '', 'g') FROM t", "options"),
        ("SELECT reverse(g) FROM t", "function 'reverse'"),
        ("SELECT id FROM t WHERE id IN (n, 2)", "literals"),
        ("SELECT id FROM t WHERE id = (SELECT id FROM u)", "several rows"),
        ("SELECT id FROM t WHERE id = (SELECT max(id) FROM u GROUP BY g)", "several rows"),
        ("SELECT id, (SELECT id FROM u) FROM t", "several rows"),
        ("SELECT id, EXISTS (SELECT id FROM u) FROM t", "whole part of WHERE"),
        ("SELECT id, (SELECT max(w) FROM u WHERE u.id > t.id) FROM t", "more than equalities"),
        ("SELECT g, (SELECT max(w) FROM u WHERE u.g = t.g) FROM t GROUP BY g", "query with groups"),
        ("SELECT (SELECT max(id) FROM u) AS q FROM t GROUP BY q", "anywhere but in SELECT, WHERE"),
        ("SELECT sum(id + (SELECT max(id) FROM u)) FROM t", "anywhere but in SELECT, WHERE"),
        ("SELECT t.id FROM t JOIN u ON t.id = (SELECT max(id) FROM u)", "anywhere but in SELECT, WHERE"),
        ("SELECT g FROM t GROUP BY g HAVING sum((SELECT max(id) FROM u)) > 1", "anywhere but in SELECT, WHERE"),
        ("SELECT id FROM t WHERE b OR EXISTS (SELECT 1 FROM u)", "whole part of WHERE"),
        ("SELECT id FROM t WHERE (id IN (SELECT id FROM u)) IS NULL", "whole part of WHERE"),
        ("SELECT g FROM t GROUP BY g HAVING g IN (SELECT g FROM u)", "whole part of WHERE"),
        ("SELECT id FROM t WHERE id = (SELECT max(id) FROM u WHERE w > x)", "more than equalities"),
        ("SELECT id FROM t WHERE id = (SELECT max(id) FROM u WHERE w = x LIMIT 1)", "this kind of subquery"),
        ("SELECT id FROM t WHERE id IN (SELECT id FROM u WHERE w = x GROUP BY id)", "this kind of subquery"),
        ("SELECT id FROM t WHERE EXISTS (SELECT x FROM u)", "outer query"),
        ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM (SELECT id FROM u WHERE w = x) q)", "outer query"),
        ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM u WHERE EXISTS (SELECT 1 FROM m WHERE m.id = n))", "outer query"),
        ("SELECT x FROM t GROUP BY x HAVING count(*) > (SELECT max(id) FROM u WHERE w = x)", "query with groups"),
        ("SELECT substring(g, 0) FROM t", "before the first character"),
        ("SELECT substring(g, -1, 2) FROM t", "before the first character"),
        ("SELECT id FROM t WHERE b IS UNKNOWN", "IS other"),
        ("SELECT id FROM t WHERE id IS NOT DISTINCT FROM 1", "IS other"),
        ("SELECT count(DISTINCT n) OVER () FROM t", "DISTINCT in a window"),
        ("SELECT sum(n) OVER (ORDER BY id ROWS 2 PRECEDING EXCLUDE CURRENT ROW) FROM t", "EXCLUDE in a window"),
        ("SELECT sum(n) OVER (ORDER BY x RANGE 2 PRECEDING) FROM t", "RANGE with a distance in the order of an f64; write CAST"),
        ("SELECT lag(n IGNORE NULLS) OVER (ORDER BY id) FROM t", "IGNORE NULLS in lag; only FIRST_VALUE"),
        ("SELECT sum(n) OVER (ORDER BY id RANGE INTERVAL 1 MONTH PRECEDING) FROM t", "INTERVAL in 'MONTH' in the frame"),
        ("SELECT rank() OVER (ORDER BY 1) FROM t", "constant in the ORDER BY of a window"),
        ("SELECT decode(n, 1, 2) FROM t", "function 'decode'; write CASE x WHEN 1"),
        ("SELECT array_agg(g) FROM t", "STRING_AGG(x, ', ' ORDER BY x)"),
        ("SELECT string_agg(g, g) FROM t", "a separator that is no constant text"),
        ("SELECT string_agg(g, ',') OVER () FROM t", "as a window function"),
        ("SELECT stddev(DISTINCT n) FROM t", "DISTINCT in stddev"),
        ("SELECT stddev(n) OVER () FROM t", "as a window function"),
        ("SELECT first(g ORDER BY id) FROM t", "ARG_MIN(x, y)"),
        ("SELECT quantile(n, 0.5) FROM t", "QUANTILE_CONT(x, 0.9)"),
        ("SELECT any_value(g ORDER BY id) FROM t", "ORDER BY in any_value"),
        ("SELECT mode(g) OVER () FROM t", "mode as a window function; group"),
        ("SELECT mode(DISTINCT g) FROM t", "DISTINCT in mode"),
        ("SELECT mode() WITHIN GROUP (ORDER BY g DESC) FROM t", "DESC in mode"),
        ("SELECT quantile_cont(n, 1.5) FROM t", "not from 0 to 1"),
        ("SELECT quantile_cont(n, 0.1234567) FROM t", "more than 6"),
        ("SELECT quantile_disc(n, x) FROM t", "no literal from 0 to 1"),
        ("SELECT n // 2 FROM t", "'//'"),
        ("SELECT TRY_CAST(5 AS DOUBLE) FROM t", "TRY_CAST from i64, only from text"),
        ("SELECT CAST(b AS BIGINT) FROM t", "CAST from bool to i64"),
        ("SELECT CAST(n AS DECIMAL) FROM t", "without digits"),
        ("SELECT CAST(n AS DECIMAL(39,2)) FROM t", "more than 38 digits"),
        ("SELECT CAST(n AS DECIMAL(2,3)) FROM t", "fewer digits"),
        ("SELECT round(r, id) FROM m", "ROUND to a number of places"),
        ("SELECT round(r, 19) FROM m", "ROUND to more than 18"),
        ("SELECT CAST(p AS DECIMAL(38,20)) * CAST(p AS DECIMAL(38,20)) FROM m", "40 decimal places"),
        ("SELECT TIME '10:00' FROM t", "literal 'TIME'"),
        ("SELECT d + INTERVAL 1 DECADE FROM e", "INTERVAL in 'DECADE'"),
        ("SELECT weekday(d) FROM e", "EXTRACT(ISODOW FROM t) is 1 on Mondays"),
        ("SELECT getdate()", "NOW() the point in time"),
        ("SELECT date_sub('day', d, d) FROM e", "without INTERVAL"),
        ("SELECT date_part('ye' || 'ar', d) FROM e", "unit that is no string literal"),
        ("SELECT concat_ws(g, g) FROM t", "a separator that is no string literal"),
        ("SELECT CAST(n AS DECIMAL(38,2)) % 7 FROM t", "more than 18 digits"),
        ("SELECT d + INTERVAL '1 month' FROM e", "whole number"),
        ("SELECT extract(\"month-start\" FROM DATE '2020-01-01') FROM t", "EXTRACT of 'month-start'"),
        ("SELECT ts - ts FROM e", "EXTRACT(EPOCH FROM later - earlier)"),
        ("SELECT julianday(ts) FROM e", "DATE_DIFF('hour', earlier, later)"),
        ("SELECT timestampdiff(hour, ts, ts) FROM e", "DATE_DIFF('hour', earlier, later)"),
        ("SELECT datediff(d, ts) FROM e", "without a unit; write DATE_DIFF('day', beginning, end)"),
        ("SELECT date_diff('decade', d, ts) FROM e", "there are second, minute"),
        ("SELECT lpad(g, n, '0') FROM t", "lpad to a length"),
        ("SELECT lpad(g, 3, '') FROM t", "not empty"),
        ("SELECT rpad(g, 100000, 'x') FROM t", "more than 1000 characters"),
        ("SELECT date_trunc('decade', DATE '2020-01-01') FROM t", "DATE_TRUNC to 'decade'"),
        ("SELECT to_timestamp(g, 'YYYY') FROM t", "string literals"),
        ("SELECT to_timestamp('2020', 'YYYY-MM') FROM t", "'2020' in the format 'YYYY-MM'"),
        ("SELECT to_timestamp('2020-01x', 'YYYY-MM') FROM t", "in the format"),
        ("SELECT to_timestamp('Jan 2020', 'Mon YYYY') FROM t", "the format 'Mon YYYY'"),
        ("SELECT to_date('01', 'MM') FROM t", "without a year"),
        ("SELECT g ILIKE 'a' ESCAPE 'b' FROM t", "ESCAPE"),
        ("SELECT date_trunc(g, DATE '2020-01-01') FROM t", "string literal"),
        ("SELECT id FROM main.t", "schema-qualified"),
        ("SELECT id FROM range(3)", "table functions"),
        ("SELECT id FROM t ORDER BY id COLLATE x", "COLLATE"),
        ("SELECT * FROM t GROUP BY 1", "position with *"),
    ]);
}

#[test]
fn syntax_errors() {
    check(Syntax, &[
        ("", "expected SELECT"),
        ("ALTER TABLE t", "expected ADD, ALTER, DROP or RENAME, found end of query"),
        ("SELECT FROM t", "expected an expression, found 'FROM'"),
        ("SELECT id FROM t WHERE", "end of query"),
        ("SELECT id FROM t; SELECT id FROM t", "expected end of query"),
        ("SELECT id, FROM t", "expected an expression"),
        ("SELECT (id FROM t", "expected ')'"),
        ("SELECT id FROM t WHERE id = 1 = 2", "chained"),
        ("SELECT id FROM t WHERE id IN ()", "expected an expression"),
        ("SELECT id FROM t WHERE id NOT 3", "BETWEEN, IN or LIKE"),
        ("SELECT id FROM t LIMIT -1", "integer"),
        ("SELECT id FROM t LIMIT 1.5", "integer"),
        ("SELECT id FROM t LIMIT 1 OFFSET n", "integer"),
        ("SELECT count(DISTINCT *) FROM t", "expected an expression"),
        ("SELECT DISTINCT FROM t", "expected an expression"),
        ("SELECT DISTINCT ALL g FROM t", "expected an expression"),
        ("SELECT id FROM t ORDER BY id UNION SELECT id FROM u", "expected end of query, found 'UNION'"),
        ("SELECT id FROM t UNION", "expected SELECT"),
        ("SELECT id FROM t ORDER BY id EXCEPT SELECT id FROM u", "expected end of query, found 'EXCEPT'"),
        ("SELECT id FROM t INTERSECT ALL", "expected SELECT"),
        ("(SELECT id FROM t UNION SELECT id FROM u", "expected ')'"),
        ("SELECT id FROM t LIMIT 9223372036854775808", "integer"),
        ("SELECT CASE id END FROM t", "expected WHEN"),
        ("SELECT CASE WHEN b THEN 1 FROM t", "expected END"),
        ("SELECT regexp_replace(g, 'a') FROM t", "expected ','"),
        ("SELECT 'a FROM t", "unterminated"),
        ("SELECT id FROM t /* x", "unterminated"),
        ("SELECT 12ab FROM t", "malformed number"),
        ("SELECT sum(*) FROM t", "COUNT"),
        ("SELECT arg_max(g) FROM t", "expected ','"),
        ("SELECT mode() FROM t", "needs an argument"),
        ("SELECT percentile_cont(0.5) FROM t", "needs WITHIN GROUP"),
        ("SELECT id FROM t LEFT JOIN u", "expected ON"),
        ("SELECT id FROM t FULL OUTER JOIN u", "expected ON"),
        ("SELECT INTERVAL 1 DAY FROM t", "expected an expression"),
        ("SELECT id FROM t, WHERE b", "expected a table name"),
        ("SELECT id FROM t WHERE \u{1} = 1", "unexpected character"),
    ]);
}

#[test]
fn semantic_errors() {
    check(Semantic, &[
        ("SELECT z FROM t", "unknown column 'z'"),
        ("SELECT id FROM t WHERE rank() OVER (ORDER BY id) = 1", "only allowed in SELECT, QUALIFY and ORDER BY"),
        ("SELECT id FROM t GROUP BY id HAVING rank() OVER (ORDER BY id) = 1", "only allowed in SELECT, QUALIFY and ORDER BY"),
        ("SELECT rank() OVER (ORDER BY id) AS r FROM t GROUP BY r", "only allowed in SELECT, QUALIFY and ORDER BY"),
        ("SELECT t.id FROM t JOIN u ON t.id = row_number() OVER ()", "only allowed in SELECT, QUALIFY and ORDER BY"),
        ("SELECT sum(rank() OVER (ORDER BY id)) FROM t", "inside an aggregate or window"),
        ("SELECT sum(rank() OVER (ORDER BY id)) OVER () FROM t", "inside an aggregate or window"),
        ("SELECT sum(n) OVER (), count(*) FROM t", "must appear in GROUP BY"),
        ("SELECT bool_and(n) FROM t", "expected a condition, found i64"),
        ("SELECT stddev(g) FROM t", "needs numbers, found utf8"),
        ("SELECT string_agg(DISTINCT g, ',' ORDER BY n) FROM t", "only be sorted by themselves"),
        ("SELECT sqrt(g) FROM t", "SQRT needs a number"),
        ("SELECT median(g) FROM t", "QUANTILE_DISC(x, 0.5)"),
        ("SELECT arg_max(g, sum(n)) FROM t", "aggregate inside an aggregate"),
        ("SELECT sum(g) OVER () FROM t", "cannot sum or average utf8"),
        ("SELECT sum(n) OVER w FROM t", "unknown window 'w'"),
        ("SELECT sum(n) OVER w FROM t WINDOW w AS (w)", "unknown window 'w'"),
        ("SELECT sum(n) OVER w FROM t WINDOW w AS (), w AS ()", "defined twice"),
        ("SELECT sum(n) OVER (w ORDER BY id) FROM t WINDOW w AS (ORDER BY id)", "extends one with ORDER BY"),
        ("SELECT sum(n) OVER (w) FROM t WINDOW w AS (ROWS 1 PRECEDING)", "cannot be extended"),
        ("SELECT sum(n) OVER (ROWS BETWEEN CURRENT ROW AND 1 PRECEDING) FROM t", "ends before it begins"),
        ("SELECT sum(n) OVER (ORDER BY id, n RANGE 1 PRECEDING) FROM t", "exactly one expression"),
        ("SELECT sum(n) OVER (ORDER BY id RANGE 1.5 PRECEDING) FROM t", "more decimal places"),
        ("SELECT sum(n) OVER (ORDER BY id ROWS 1.5 PRECEDING) FROM t", "whole number"),
        ("SELECT sum(n) OVER (GROUPS 1 PRECEDING) FROM t", "GROUPS needs ORDER BY"),
        ("SELECT sum(n) OVER (ORDER BY g RANGE 1 PRECEDING) FROM t", "in the order of utf8"),
        ("SELECT d FROM e QUALIFY sum(1) OVER (ORDER BY d RANGE 1 PRECEDING) > 1", "INTERVAL '7' DAY"),
        ("SELECT ntile(0) OVER () FROM t", "a number from 1"),
        ("SELECT id FROM t QUALIFY id > 1", "QUALIFY without a window function"),
        ("SELECT rank() OVER () AS r FROM t QUALIFY sum(r) OVER () > 1", "unknown column 'r'"),
        ("SELECT id FROM t UNION SELECT id, g FROM u", "have 1 and 2 columns"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT id, id FROM a) SELECT id FROM a", "have 1 and 2 columns"),
        ("WITH RECURSIVE a AS (SELECT id FROM t UNION ALL SELECT id + 0.5 FROM a) SELECT id FROM a", "another type in the recursive part"),
        ("WITH RECURSIVE a AS (SELECT NULL AS id FROM t UNION ALL SELECT id FROM a) SELECT id FROM a", "needs a type there"),
        ("SELECT id FROM t EXCEPT SELECT id, g FROM u", "the parts of an EXCEPT have 1 and 2 columns"),
        ("SELECT id FROM t INTERSECT SELECT id FROM u INTERSECT SELECT id, g FROM u", "the parts of an INTERSECT have 1 and 2 columns"),
        ("SELECT id FROM t UNION SELECT g FROM u", "cannot combine i64 with utf8"),
        ("SELECT NULL FROM t UNION SELECT NULL FROM u", "NULL needs a type"),
        ("SELECT id AS k FROM t UNION SELECT id FROM u ORDER BY id", "unknown column 'id'"),
        ("SELECT ID FROM t", "unknown column 'ID'"),
        ("SELECT id FROM z", "unknown table 'z'"),
        ("SELECT z.id FROM t", "unknown column 'z.id'"),
        ("SELECT t.id FROM t AS s", "unknown column 't.id'"),
        ("SELECT z.* FROM t", "unknown table 'z'"),
        ("SELECT id FROM t JOIN u ON t.id = u.id", "ambiguous"),
        ("SELECT t.id FROM t JOIN t ON t.id = t.id", "used twice"),
        ("SELECT a.id FROM t a JOIN t b ON a.id = c.id JOIN t c ON a.id = c.id", "unknown column 'c.id'"),
        ("SELECT id FROM t, u", "ambiguous"),
        ("SELECT id FROM t WHERE id IN (SELECT id, w FROM u)", "one column, not 2"),
        ("SELECT id FROM t WHERE id = (SELECT max(w), min(w) FROM u)", "one column, not 2"),
        ("SELECT id FROM t WHERE id IN (SELECT g FROM u)", "cannot combine i64 with utf8"),
        ("SELECT id FROM t WHERE EXISTS (SELECT z FROM u)", "unknown column 'z'"),
        ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM u WHERE z = 1)", "unknown column 'z'"),
        ("SELECT id FROM t WHERE id = (SELECT u.id + max(w) FROM u WHERE u.id = t.id)", "must appear in GROUP BY"),
        ("SELECT id FROM t WHERE EXISTS (SELECT 1 FROM u WHERE max(w) > x)", "not allowed in WHERE"),
        ("WITH a AS (SELECT 1 x FROM t), a AS (SELECT 2 y FROM t) SELECT * FROM a", "'a' twice"),
        ("WITH a(p, q) AS (SELECT id FROM t) SELECT p FROM a", "more column names"),
        ("WITH a AS (SELECT id FROM a) SELECT id FROM a", "unknown table 'a'"),
        ("SELECT id FROM (WITH a AS (SELECT id FROM t) SELECT id FROM a) q JOIN a ON TRUE", "unknown table 'a'"),
        ("SELECT t.id FROM t, u JOIN e ON d = z, m", "unknown column 'z'"),
        ("SELECT t.id FROM t JOIN u ON t.id = p, m", "unknown column 'p'"),
        ("SELECT t.id FROM t, u WHERE t.id = u.g", "cannot combine i64 with utf8"),
        ("SELECT t.id FROM t JOIN u ON t.id", "expected a condition"),
        ("SELECT id FROM t AS s(a)", "unknown column 'id'"),
        ("SELECT 1 FROM t AS s(a, b, c, d, e, f)", "more column names than the 5"),
        ("SELECT 1 FROM t AS s(a, n)", "'n' is used twice"),
        ("SELECT DATE '9999-12-01' + INTERVAL 1 MONTH FROM t", "leaves the years"),
        ("SELECT id + INTERVAL 1 DAY FROM t", "before INTERVAL, found i64"),
        ("SELECT extract(year FROM id) FROM t", "expected a date or timestamp, found i64"),
        ("SELECT id + g FROM t", "cannot combine i64 with utf8"),
        ("SELECT id FROM t WHERE g = 1", "cannot combine utf8 with i64"),
        ("SELECT -g FROM t", "cannot combine"),
        ("SELECT b + b FROM t", "arithmetic on bool"),
        ("SELECT id FROM t WHERE id", "expected a condition"),
        ("SELECT id FROM t WHERE NOT id", "expected a condition"),
        ("SELECT NULL FROM t", "NULL needs a type"),
        ("SELECT sum(g) FROM t", "cannot sum"),
        ("SELECT avg(b) FROM t", "cannot sum"),
        ("SELECT strlen(id) FROM t", "needs utf8, found i64"),
        ("SELECT id FROM t WHERE id LIKE '1'", "needs utf8"),
        ("SELECT CASE WHEN id THEN 1 END FROM t", "expected a condition"),
        ("SELECT CASE WHEN b THEN 1 ELSE g END FROM t", "cannot combine i64 with utf8"),
        ("SELECT CASE id WHEN 'a' THEN 1 END FROM t", "cannot combine"),
        ("SELECT CASE WHEN b THEN NULL END FROM t", "NULL needs a type"),
        ("SELECT regexp_replace(g, '(', '') FROM t", "regular expression: unclosed group"),
        ("SELECT regexp_replace(g, 'a', '\\1') FROM t", "group 1"),
        ("SELECT DATE '2020-02-30' FROM t", "not a date"),
        ("SELECT id FROM t WHERE DATE '2020-02-20' < 'x'", "not a date"),
        ("SELECT TIMESTAMP '2020-02-20 25:00:00' FROM t", "not a timestamp"),
        ("SELECT id FROM t WHERE DATE '2020-02-20' = g", "cannot combine date with utf8"),
        ("SELECT id FROM t WHERE DATE '2020-02-20' = 5", "cannot combine date with i64"),
        ("SELECT DATE '2020-02-20' * 2 FROM t", "cannot combine"),
        ("SELECT DATE '2020-02-20' + DATE '2020-02-20' FROM t", "arithmetic on date"),
        ("SELECT -DATE '2020-02-20' FROM t", "arithmetic on date"),
        ("SELECT p + DATE '2020-02-20' FROM m", "cannot combine"),
        ("SELECT id FROM m WHERE p = '1.5'", "cannot combine"),
        ("SELECT avg(DATE '2020-02-20') FROM t", "cannot sum or average date"),
        ("SELECT extract(minute FROM id) FROM t", "expected a date or timestamp, found i64"),
        ("SELECT id FROM t WHERE sum(n) > 1", "not allowed in WHERE"),
        ("SELECT t.id FROM t JOIN u ON sum(t.id) = u.id", "not allowed in ON"),
        ("SELECT count(*) FROM t GROUP BY sum(n)", "not allowed in GROUP BY"),
        ("SELECT sum(n) AS s FROM t GROUP BY s", "contains an aggregate"),
        ("SELECT sum(sum(n)) FROM t", "inside an aggregate"),
        ("SELECT id, count(*) FROM t", "must appear in GROUP BY"),
        ("SELECT * FROM t GROUP BY g", "must appear in GROUP BY"),
        ("SELECT g FROM t GROUP BY g ORDER BY id", "must appear in GROUP BY"),
        ("SELECT id / 2 AS id FROM t GROUP BY id", "both a column and a different output"),
        ("SELECT id AS k, n AS k FROM t GROUP BY k", "several outputs"),
        ("SELECT id AS k, n AS k FROM t ORDER BY k", "several outputs"),
        ("SELECT id FROM t ORDER BY 2", "out of range"),
        ("SELECT DISTINCT g FROM t ORDER BY id", "what is selected"),
        ("SELECT DISTINCT g FROM t GROUP BY g ORDER BY count(*)", "what is selected"),
        ("SELECT id FROM t ORDER BY 0", "out of range"),
        ("SELECT id FROM t ORDER BY -1", "out of range"),
        ("SELECT g FROM t GROUP BY 2", "out of range"),
        ("SELECT 100000000000000000000000000000000000000 FROM t", "more than 38 digits"),
        ("SELECT 1e999 FROM t", "f64 range"),
    ]);
}

#[test]
fn positions() {
    let e = error("SELECT id\nFROM t\nWHERE g = 'ä' AND zz = 1");
    assert_eq!((e.line, e.column), (3, 19));
    assert_eq!(e.to_string(), "error at line 3, column 19: unknown column 'zz'");
}

#[test]
fn size_limits() {
    let deep = |open: &str, close: &str, n| format!("SELECT {}id{} FROM t", open.repeat(n), close.repeat(n));
    let huge = " ".repeat(MAX_SQL_BYTES + 1);
    let wide = format!("SELECT {} FROM t", vec!["*"; 100_000].join(","));
    // Each level doubles the plan below it.
    let distinct = (0..30).fold("t".to_string(), |from, _| {
        format!("(SELECT count(DISTINCT id) AS id, count(*) AS n FROM {from})")
    });
    let distinct = format!("SELECT id FROM {distinct}");
    let regexes = format!("SELECT {} FROM t", vec!["regexp_replace(g, 'a', 'b')"; 65].join(","));
    let whens = format!("SELECT CASE {} END FROM t", "WHEN b THEN 1 ".repeat(65));
    // Each BETWEEN doubles its operand.
    let mut between = "b".to_string();
    for _ in 0..40 {
        between = format!("({between} BETWEEN FALSE AND TRUE)");
    }
    // Each definition uses the one before it, twice and once.
    let defined = |n: usize, from: &dyn Fn(usize) -> String| {
        let all: Vec<_> = (1..n).map(|i| format!("a{i} AS (SELECT 1 AS x FROM {})", from(i - 1))).collect();
        format!("WITH a0 AS (SELECT 1 AS x FROM t), {} SELECT 1 FROM a{}", all.join(", "), n - 1)
    };
    let doubling = defined(40, &|i| format!("a{i} p, a{i} q"));
    let chained = defined(5000, &|i| format!("a{i}"));
    for sql in [
        deep("(", ")", 100_000),
        deep("- ", "", 100_000),
        deep("", " + 1", 100_000),
        format!("SELECT id FROM t WHERE {} b", "NOT ".repeat(100_000)),
        format!("SELECT id FROM t WHERE b {}", "IS NULL ".repeat(50_000)),
        format!("SELECT 1 FROM {}t", "(SELECT 1 FROM ".repeat(30_000)),
        format!("SELECT id FROM t WHERE {between}"),
        wide,
        distinct,
        regexes,
        whens,
        huge,
        doubling,
        chained,
        deep("(SELECT max(id) FROM t WHERE id = ", ")", 1000),
        format!("SELECT id FROM t{}", " EXCEPT SELECT id FROM t EXCEPT ALL SELECT id FROM t".repeat(5000)),
        // Each level in parentheses alone would be allowed.
        (0..40).fold("SELECT id FROM t".into(), |q, _| format!("({q}){}", " INTERSECT SELECT id FROM t INTERSECT ALL SELECT id FROM t".repeat(20))),
    ] {
        let e = error(&sql);
        assert_eq!(e.kind, TooLarge, "{:.80}\n{e}", sql);
    }
    assert!(compile(&deep("(", ")", 50), &db()).is_ok());
}

/// Damaged queries must neither panic nor produce a plan that the validator
/// rejects for any reason but its size limits.
fn mutate(seed: u64, cases: usize) {
    let seeds = [
        "SELECT g AS k, count(*), sum(n + 1), avg(x) FROM t WHERE id <> 1 AND 10 / id > 2 GROUP BY g HAVING count(*) > 1 ORDER BY sum(n) DESC NULLS LAST, 1 LIMIT 10;",
        "SELECT a.id, b.*, w FROM t AS a JOIN u b ON a.id = b.id AND b.g = a.g JOIN (SELECT id AS q FROM t ORDER BY n LIMIT 3) c ON c.q = a.id ORDER BY a.x",
        "SELECT * FROM t WHERE x BETWEEN -1.5e0 AND 4 OR g IN ('a', 'ü''', NULL) AND NOT b IS NOT NULL -- end",
        "SELECT CAST(id AS DOUBLE) / 2, -x, id / 2 h FROM (SELECT * FROM t) /* c */ GROUP BY id, x, h",
        "SELECT CASE WHEN id = 1 THEN g WHEN g LIKE '%a_' THEN regexp_replace(g, '(a)b?', '\\1') ELSE '' END c, CASE id WHEN 1 THEN 2 ELSE x END, count(*) FROM t WHERE g NOT LIKE 'b%' GROUP BY 1, id, x HAVING min(strlen(g)) > 0",
        "SELECT g, count(DISTINCT n) c, count(DISTINCT x), sum(id) FROM t WHERE id > 1 GROUP BY g HAVING count(DISTINCT b) < 3 ORDER BY c LIMIT 2 OFFSET 1",
        "SELECT date_trunc('hour', ts) h, extract(minute FROM ts), min(d), max(d - 3) FROM e WHERE d >= '2013-07-01' AND ts < CAST(d + 1 AS TIMESTAMP) GROUP BY h, ts, d = DATE '2013-07-02'",
        "SELECT c.id, extract(year FROM d + INTERVAL 3 DAY) y FROM t c, u, e CROSS JOIN m AS q(k, v) WHERE (c.id = u.id AND n > 1 OR u.id = c.id AND k = 1) AND k = c.id AND d < DATE '1995-01-31' + INTERVAL '1' MONTH",
        "SELECT g, lag(n, 2) OVER (PARTITION BY g ORDER BY id DESC, x) + 1, sum(sum(n)) OVER (ORDER BY g ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM t GROUP BY g, n, id, x ORDER BY rank() OVER (ORDER BY g)",
        "SELECT id, (SELECT max(w) FROM u WHERE u.id = t.id) + n AS q FROM t ORDER BY (SELECT min(id) FROM u) - id",
        "SELECT a.id, b.w, c.p FROM t a RIGHT JOIN u b ON a.id = b.id AND a.n > 10 FULL OUTER JOIN m c ON b.id = c.id + 1 AND a.n > b.w JOIN t d ON d.id = c.id WHERE b.g IS NULL",
        "SELECT a.id, b.w, c.p FROM t a LEFT JOIN u b ON a.id = b.id AND a.n > 10 AND b.w < 3 LEFT OUTER JOIN m c ON b.id = c.id + 1, e WHERE b.g IS NULL",
        "WITH q(k) AS (SELECT id FROM t), r AS (SELECT k + 1 j FROM q) SELECT substring(g FROM 1 FOR 2), a.id FROM t a, r WHERE a.id = r.j AND EXISTS (SELECT * FROM u WHERE u.id = a.id AND w > x) AND a.id NOT IN (SELECT id FROM m WHERE p > 1) ORDER BY 2",
        "SELECT g, sum(n) FROM t WHERE n NOT IN (SELECT id FROM u WHERE u.g = t.g) AND (x < (SELECT 2 * avg(w) + count(*) FROM u WHERE t.id = u.id) OR b) GROUP BY g HAVING sum(n) > (SELECT min(id) FROM u) + (SELECT count(*) FROM m)",
        "SELECT g, id + 1 AS k, NULL AS z FROM t UNION ALL (SELECT DISTINCT g, w, id FROM u ORDER BY w LIMIT 2) UNION SELECT g, r, 3 FROM t, m ORDER BY k, 1 LIMIT 4",
        "SELECT g, id FROM t EXCEPT ALL SELECT g, w FROM u INTERSECT SELECT g, id FROM t EXCEPT (SELECT g, id FROM u ORDER BY 1 LIMIT 2) ORDER BY id",
        "SELECT count(*) FROM (SELECT id FROM t UNION SELECT id FROM u) q WHERE id IN (SELECT n FROM t UNION ALL SELECT id FROM m)",
        "SELECT DISTINCT g, n + 1 AS m, b FROM t WHERE id IN (SELECT DISTINCT id FROM u) ORDER BY m DESC, 1 LIMIT 2",
        "SELECT id, g, a.g AS h, count(w) FROM t a FULL JOIN u b USING (id, g) JOIN m USING (id) WHERE id > 1 AND a.n < 50 GROUP BY id, g, a.g ORDER BY g, id",
        "SELECT DISTINCT ON (g, 2) id, n + 1 AS k, rank() OVER (ORDER BY id) FROM t WHERE id > 1 ORDER BY x DESC, k LIMIT 3",
        "SELECT g, b AS c, count(*), grouping(g, c) FROM t GROUP BY id, ROLLUP (g, c), GROUPING SETS ((), (n, x), CUBE (b)) HAVING sum(n) > 1 ORDER BY 1",
        "SELECT * FROM t AS a PIVOT (sum(n) AS s, count(*) FILTER (WHERE x > 1) FOR g IN ('a', 'b' AS z) b IN (true) GROUP BY id) AS p UNPIVOT (v FOR k IN (a_true_s, id AS 'i')) q",
        "SELECT p * (1 - r), sum(CASE WHEN p > 0.05 THEN p ELSE 0 END) / sum(p), CAST(id AS DECIMAL(9,2)) FROM m WHERE r BETWEEN 0.06 - 0.01 AND 1 GROUP BY p, r, id HAVING avg(r) < 2e0",
    ];
    let changes = [
        "DELETE FROM t AS a WHERE a.id > 1 AND NOT b OR g LIKE 'a%' AND 10 / n > 2;",
        "UPDATE m q SET p = q.p * 2, r = CASE WHEN id = 1 THEN NULL ELSE r END, id = id + 1 WHERE p BETWEEN 0 AND 20",
        "INSERT INTO t (g, id, x) VALUES ('a', 1 + 2, NULL), (NULL, -7, 1), ('b', 10 / 3, CASE WHEN TRUE THEN 0.5 END);",
        "INSERT INTO m SELECT id, p, NULL FROM m WHERE p > 1 UNION ALL (SELECT id, n, 0 FROM t WHERE n > 0) ORDER BY 2 DESC LIMIT 3",
        "UPDATE e SET d = ts, ts = '2013-07-02 10:00:00' WHERE extract(hour FROM ts) = 10",        "DELETE FROM t USING u JOIN m ON u.id = m.id WHERE t.id = u.id AND EXISTS (SELECT 1 FROM u WHERE u.g = t.g)",
        "UPDATE t a SET n = u.id, x = (SELECT sum(w) FROM u WHERE u.id = a.id) FROM u WHERE a.id = u.id AND w > 1",
        "MERGE INTO t USING (SELECT id, max(w) AS w FROM u GROUP BY id) s ON t.id = s.id WHEN MATCHED AND w > 2 THEN DELETE WHEN MATCHED THEN UPDATE SET x = s.w, n = t.id \
         WHEN NOT MATCHED THEN INSERT (id, x) VALUES (s.id, w) WHEN NOT MATCHED BY SOURCE AND b THEN UPDATE SET g = 'x' WHEN NOT MATCHED BY SOURCE THEN DO NOTHING",
    ];
    let definitions = [
        "CREATE TABLE new (a BIGINT NOT NULL, b DECIMAL(9,2) NULL, \"c d\" TEXT, e DOUBLE PRECISION)",
        "CREATE OR REPLACE TABLE t AS SELECT id, g AS n, sum(n) FROM t GROUP BY id, g ORDER BY 3 DESC, id LIMIT 3",
        "DROP TABLE IF EXISTS u;",
        "COPY t FROM 'a.csv' WITH (FORMAT CSV, HEADER, DELIMITER ';')",
        "CREATE TABLE IF NOT EXISTS new AS FROM 'a.parquet' (FORMAT 'parquet')",
    ];
    let words = [
        "DELETE FROM", "UPDATE", "SET", "INSERT INTO", "VALUES", "CREATE TABLE", "DROP TABLE", "IF NOT EXISTS", "OR REPLACE", "NOT NULL", "BIGINT", "TEXT", "(1, 2)", "SELECT", "FROM", "t", "u", "id", "g", "n", "x", "b", "*", ",", "(", ")", "WHERE", "GROUP BY",
        "HAVING", "ROLLUP (", "CUBE (g, n)", "GROUPING SETS (", "grouping(g)", "PIVOT (", "UNPIVOT (", "FOR g IN (", "DISTINCT ON (g)", "USING (id)", "ORDER BY", "LIMIT", "OFFSET", "DISTINCT", "1", "0.5", "'a'", "NULL", "TRUE", "AND", "OR", "NOT", "IS", "IN",
        "BETWEEN", "JOIN", "ON", "=", "<", "+", "-", "/", ".", "AS", "sum(", "avg(", "count(*)", "\"", "'",
        "/*", "--", "CASE", "WHEN", "THEN", "ELSE", "END", "LIKE", "strlen(", "regexp_replace(", "é", "\0", "9223372036854775808", "-9223372036854775808", "CAST(", "'2013-07-02'", "DATE", "d", "ts", "extract(hour FROM", "AS DOUBLE)", "INTERVAL 1 DAY", "extract(year FROM", "CROSS JOIN", "LEFT JOIN", "USING", "WHEN MATCHED THEN", "WHEN NOT MATCHED", "BY SOURCE", "DO NOTHING", "rank() OVER w", "WINDOW w AS (", "QUALIFY", "ROWS 1 PRECEDING", "EXISTS (SELECT 1 FROM u WHERE u.id = t.id)", "(SELECT max(id) FROM u)", "IN (SELECT id FROM u)", "mode(g)", "arg_max(g, n)", "median(n)", "FILTER (WHERE b)", "UNION", "UNION ALL", "UNION SELECT id FROM u", "INTERSECT", "EXCEPT ALL SELECT id FROM u", "WITH q AS (", "substring(g, 1, 2)", "t.id", "u.id", "WHERE NOT", ", u", "AS DECIMAL(9,1))", "p", "r", "m", ";",
    ];
    let d = db();
    for s in seeds.iter().chain(&changes).chain(&definitions) {
        compile_statement(s, &d).unwrap_or_else(|e| panic!("{s}\n{e}"));
    }
    let mut r = Rng(seed);
    let (mut accepted, mut changed, mut inserted, mut defined) = (0, 0, 0, 0);
    for _ in 0..cases {
        let mut s: String = match r.below(21) {
            0..3 => r.pick(&definitions),
            3..9 => r.pick(&changes),
            _ => r.pick(&seeds),
        }.to_string();
        for _ in 0..1 + r.below(3) {
            let cut = |r: &mut Rng, s: &str| {
                let mut i = r.below(s.len() + 1);
                while !s.is_char_boundary(i) {
                    i -= 1;
                }
                i
            };
            let (a, b) = (cut(&mut r, &s), cut(&mut r, &s));
            let (a, b) = (a.min(b), a.max(b));
            match r.below(5) {
                0 => s.replace_range(a..b.min(s.len()), ""),
                1 => s.insert_str(a, &format!(" {} ", r.pick(&words))),
                2 => {
                    let part = s[a..b].to_string();
                    let to = cut(&mut r, &s);
                    s.insert_str(to, &part);
                }
                3 => s.truncate(b.max(1).min(s.len())),
                _ => {
                    // Replace one space-separated word.
                    let mut parts: Vec<&str> = s.split(' ').collect();
                    let i = r.below(parts.len());
                    parts[i] = r.pick(&words);
                    s = parts.join(" ");
                }
            }
            while !s.is_char_boundary(s.len()) {
                s.pop();
            }
            if s.is_empty() {
                s.push('S');
            }
        }
        match compile_statement(&s, &d) {
            Ok(Statement::Change(c)) => {
                changed += 1;
                let t = d.table(&c.table).unwrap();
                let run = |p: &_, d: &_| execute(p, d, Backend::Reference, Limits::default()).map(|r| r.rows);
                match c.prepare(&d, run) {
                    Ok(r) => assert!(r.removed.iter().all(|r| r.end <= t.rows()) && r.added.rows() <= r.rows(), "{s}"),
                    Err(e @ (jssdb_types::Error::Validation(_) | jssdb_types::Error::Storage(_))) => {
                        let m = e.to_string();
                        assert!(["deeper", "nodes", "NULL in non-nullable"].iter().any(|p| m.contains(p)), "{s}\n{m}");
                    }
                    Err(_) => {}
                }
            }
            Ok(Statement::Insert(i)) => {
                inserted += 1;
                match i.prepare(&d, |p, d| execute(p, d, Backend::Reference, Limits::default()).map(|r| r.rows)) {
                    Ok(t) => assert_eq!(t.schema(), d.table(&i.table).unwrap().schema(), "{s}"),
                    Err(e @ (jssdb_types::Error::Validation(_) | jssdb_types::Error::Storage(_))) => {
                        let m = e.to_string();
                        assert!(["deeper", "nodes", "NULL in non-nullable"].iter().any(|p| m.contains(p)), "{s}\n{m}");
                    }
                    Err(_) => {}
                }
            }
            Ok(Statement::Load(_)) => defined += 1,
            Ok(Statement::Define(c)) => {
                defined += 1;
                match c.prepare(&d, |p, d| execute(p, d, Backend::Reference, Limits::default()).map(|r| r.rows)) {
                    Ok(_) => {}
                    Err(e @ (jssdb_types::Error::Validation(_) | jssdb_types::Error::Storage(_))) => {
                        let m = e.to_string();
                        assert!(["deeper", "nodes"].iter().any(|p| m.contains(p)), "{s}\n{m}");
                    }
                    Err(_) => {}
                }
            }
            Ok(Statement::Query(q)) => {
                accepted += 1;
                if let Err(e) = validate(q.plan, &d) {
                    let m = e.to_string();
                    assert!(m.contains("deeper") || m.contains("nodes"), "{s}\n{m}");
                }
            }
            Ok(Statement::Begin { .. } | Statement::Commit | Statement::Rollback) => {}
            Err(e) => assert!(s.is_char_boundary(e.offset) && !e.to_string().is_empty()),
        }
    }
    assert!(changed > cases / 467, "only {changed} changes compiled");
    assert!(inserted > cases / 1167, "only {inserted} inserts compiled");
    assert!(defined > cases / 700, "only {defined} definitions compiled");
    assert!(accepted > cases / 117, "only {accepted} of {cases} compiled");
}

#[test]
fn mutated_queries_1() {
    mutate(0x9E37_79B9, 70_000);
}
#[test]
fn mutated_queries_2() {
    mutate(0x1234_5678, 70_000);
}

#[test]
fn beginnings_and_ends_of_transactions() {
    let of = |sql: &str| compile_statement(sql, &db());
    for sql in ["BEGIN", "begin;", "BEGIN WORK", "BEGIN TRANSACTION ISOLATION LEVEL READ COMMITTED", "START TRANSACTION",
        "START TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ WRITE", "BEGIN READ ONLY READ WRITE"] {
        assert_eq!(of(sql), Ok(Statement::Begin { read_only: false }), "{sql}");
    }
    for sql in ["BEGIN READ ONLY", "START TRANSACTION ISOLATION LEVEL READ UNCOMMITTED, READ ONLY;"] {
        assert_eq!(of(sql), Ok(Statement::Begin { read_only: true }), "{sql}");
    }
    for sql in ["COMMIT", "COMMIT WORK;", "END", "END TRANSACTION"] {
        assert_eq!(of(sql), Ok(Statement::Commit), "{sql}");
    }
    for sql in ["ROLLBACK", "rollback transaction;"] {
        assert_eq!(of(sql), Ok(Statement::Rollback), "{sql}");
    }
    for sql in ["START", "BEGIN READ", "BEGIN SELECT", "COMMIT 1", "BEGIN; COMMIT", "BEGIN ISOLATION REPEATABLE READ"] {
        assert_eq!(of(sql).unwrap_err().kind, Syntax, "{sql}");
    }
}
