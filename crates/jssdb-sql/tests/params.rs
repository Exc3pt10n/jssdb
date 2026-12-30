//! Parameters, and what only programs written for PostgreSQL need.

mod common;
use common::db;
use jssdb_execution::{Backend, Limits, execute};
use jssdb_jqir::validate;
use jssdb_sql::{Environment, ONE_ROW, ParamType, Statement, compile_with, describe, one_row};
use jssdb_storage::Database;
use jssdb_types::{DataType::*, Meaning, Value};

const INT: ParamType = (Int64, Meaning::Plain);
const FLOAT: ParamType = (Float64, Meaning::Plain);
const TEXT: ParamType = (Utf8, Meaning::Plain);
const BOOL: ParamType = (Bool, Meaning::Plain);
const DATE: ParamType = (Int64, Meaning::Date);
const TIME: ParamType = (Int64, Meaning::Timestamp);
const fn decimal(places: u8) -> ParamType {
    (Int64, Meaning::Decimal(places))
}

fn catalog() -> Database {
    let mut d = db();
    d.insert(ONE_ROW, one_row());
    d
}

fn constants() -> Vec<(&'static str, Value)> {
    vec![("version", Value::Utf8("PostgreSQL 15".into())), ("current_user", Value::Utf8("me".into()))]
}

fn types(sql: &str, declared: &[Option<ParamType>]) -> Vec<ParamType> {
    let env = Environment { postgres: true, constants: &constants() };
    describe(sql, &catalog(), &env, declared).unwrap_or_else(|e| panic!("{sql}\n{e}")).1
}

/// Names of the columns and the rows as text.
fn run(sql: &str, params: &[(ParamType, Value)]) -> Result<(String, Vec<String>), String> {
    let (d, constants) = (catalog(), constants());
    let env = Environment { postgres: true, constants: &constants };
    let q = match compile_with(sql, &d, &env, params).map_err(|e| e.to_string())? {
        Statement::Query(q) => q,
        s => return Ok((format!("{s:?}"), vec![])),
    };
    let mut r = execute(&validate(q.plan.clone(), &d).unwrap(), &d, Backend::Reference, Limits::default()).map_err(|e| e.to_string())?;
    q.strip_hidden(&mut r.schema, &mut r.rows);
    let names: Vec<_> = r.schema.fields.iter().map(|f| f.name.clone()).collect();
    let line = |row: &Vec<Value>| row.iter().zip(&r.schema.fields).map(|(v, f)| f.show(v)).collect::<Vec<_>>().join(" ");
    let mut rows: Vec<_> = r.rows.iter().map(line).collect();
    if !r.ordered {
        rows.sort();
    }
    Ok((names.join(" "), rows))
}

fn text(s: &str) -> (ParamType, Value) {
    (TEXT, Value::Utf8(s.into()))
}
fn int(v: i64) -> (ParamType, Value) {
    (INT, Value::Int64(v))
}

#[test]
fn the_use_of_a_parameter_gives_it_a_type() {
    for (sql, want) in [
        ("SELECT id FROM t WHERE id = $1", vec![INT]),
        ("SELECT id FROM t WHERE $2 < x AND g = $1", vec![TEXT, FLOAT]),
        ("SELECT id FROM t WHERE x + $1 > 2", vec![FLOAT]),
        ("SELECT id FROM t WHERE id BETWEEN $1 AND $2", vec![INT, INT]),
        ("SELECT id FROM t WHERE g IN ($1, $2)", vec![TEXT, TEXT]),
        ("SELECT id FROM t WHERE g LIKE $1 AND b = $2", vec![TEXT, BOOL]),
        ("SELECT id FROM t WHERE $1", vec![BOOL]),
        ("SELECT id FROM t ORDER BY id LIMIT $1 OFFSET $2", vec![INT, INT]),
        ("SELECT d FROM e WHERE d >= $1 AND ts < $2", vec![DATE, TIME]),
        ("SELECT id FROM m WHERE p > $1", vec![decimal(2)]),
        ("SELECT CASE WHEN id = 1 THEN $1 ELSE x END FROM t", vec![FLOAT]),
        ("SELECT CASE WHEN id = 1 THEN $1 WHEN id = 2 THEN 1 ELSE x END FROM t", vec![FLOAT]),
        ("SELECT $1", vec![TEXT]),
        ("SELECT $1::bigint, CAST($2 AS DATE)", vec![INT, DATE]),
        ("SELECT $1::INTEGER, CAST($2 AS smallint)", vec![INT, INT]),
        ("SELECT id FROM t WHERE id = $1 OR x = $1", vec![INT]),
        ("SELECT id FROM t WHERE id = $2", vec![TEXT, INT]),
        ("SELECT id FROM t GROUP BY id HAVING count(*) > $1", vec![INT]),
        ("INSERT INTO m VALUES ($1, $2, $3)", vec![INT, decimal(2), decimal(3)]),
        ("UPDATE t SET g = $1, x = x + $2 WHERE id = $3", vec![TEXT, FLOAT, INT]),
        ("DELETE FROM e WHERE d = $1", vec![DATE]),
    ] {
        assert_eq!(types(sql, &[]), want, "{sql}");
    }
    assert_eq!(types("SELECT id FROM t WHERE x = $1", &[Some(INT)]), vec![INT]);
    assert_eq!(types("SELECT id FROM t WHERE id = $2", &[None, Some(FLOAT), Some(BOOL)]), vec![TEXT, FLOAT, BOOL]);
}

#[test]
fn values_count_like_literals() {
    let rows = |sql, params: &[(ParamType, Value)]| run(sql, params).unwrap_or_else(|e| panic!("{sql}\n{e}")).1;
    assert_eq!(rows("SELECT id FROM t WHERE id = $1", &[int(3)]), ["3"]);
    assert_eq!(rows("SELECT id FROM t WHERE id = $1", &[(INT, Value::Null)]), [""; 0]);
    assert_eq!(rows("SELECT id FROM t WHERE x = $1", &[(decimal(1), Value::Int64(15))]), ["2"]);
    assert_eq!(rows("SELECT id FROM t WHERE x < -$1", &[int(1)]), ["4"]);
    assert_eq!(rows("SELECT id FROM t WHERE g LIKE $1", &[text("a%")]), ["1", "3"]);
    assert_eq!(rows("SELECT id FROM t WHERE g NOT LIKE $1", &[(TEXT, Value::Null)]), [""; 0]);
    assert_eq!(rows("SELECT id FROM t WHERE g = $1", &[text("a' OR '1' = '1")]), [""; 0]);
    assert_eq!(rows("SELECT id FROM t ORDER BY id DESC LIMIT $1 OFFSET $2", &[int(2), int(1)]), ["4", "3"]);
    assert_eq!(rows("SELECT id FROM t ORDER BY id LIMIT $1", &[(INT, Value::Null)]).len(), 5);
    assert_eq!(rows("SELECT d FROM e WHERE d = $1", &[(DATE, Value::Int64(15887))]), ["2013-07-01"]);
    assert_eq!(rows("SELECT d FROM e WHERE ts < $1", &[(TIME, Value::Int64(0))]), ["1969-12-31"]);
    // More places than the column has.
    assert_eq!(rows("SELECT id FROM m WHERE p > $1 ORDER BY id", &[(decimal(3), Value::Int64(10499))]), ["1", "3"]);
    assert_eq!(rows("SELECT $1, $2::text", &[(decimal(3), Value::Int64(1500)), text("é")]), ["1.500 é"]);
    assert_eq!(rows("SELECT $1::INTEGER, $2::bigint::int2, -7::int, CAST(NULL AS INT4)", &[int(i32::MIN as i64), int(32767)]), ["-2147483648 32767 -7 NULL"]);
    // Not the position of a column.
    assert_eq!(rows("SELECT id, n FROM t ORDER BY $1, id DESC LIMIT 1", &[int(2)]), ["5 50"]);
    for (sql, params, part) in [
        ("SELECT id FROM t WHERE id = $2", vec![int(1)], "no value for the parameter $2"),
        ("SELECT id FROM t LIMIT $1", vec![int(-1)], "negative"),
        ("SELECT id FROM t LIMIT $1", vec![text("1")], "integer"),
        ("SELECT id FROM t WHERE id = $1", vec![text("1")], "cannot combine"),
        ("SELECT $1::INTEGER", vec![int(1 << 31)], "2147483648 is out of range for INTEGER"),
        ("SELECT CAST(-32769 AS SMALLINT)", vec![], "-32769 is out of range for SMALLINT"),
        ("SELECT id::INTEGER FROM t", vec![], "write BIGINT"),
        ("SELECT $1::INTEGER", vec![text("1")], "write BIGINT"),
        ("SELECT 1.5::INTEGER", vec![], "write BIGINT"),
        ("SELECT $0", vec![], "$1 to $65535"),
        ("SELECT $1a", vec![int(1)], "$1 to $65535"),
        ("SELECT $99999999999999999999", vec![], "$1 to $65535"),
    ] {
        let e = run(sql, &params).unwrap_err();
        assert!(e.contains(part), "{sql}\n{e}");
    }
}

#[test]
fn postgres_forms() {
    for (sql, names, row) in [
        ("SELECT 1", "?column?", "1"),
        ("SELECT 1 + 1 AS two, 'x'", "two ?column?", "2 x"),
        ("select version(), pg_catalog.version(), current_user", "version version_1 current_user", "PostgreSQL 15 PostgreSQL 15 me"),
        ("SELECT 1 WHERE 1 = 1 ORDER BY 1 LIMIT 1", "?column?", "1"),
        ("SELECT -5::float8 / 2, DATE '2020-02-01'::timestamp", "?column? ?column?_1", "-2.5 2020-02-01 00:00:00"),
        ("SELECT count(*), max(id), sum(x)::float8 FROM public.t", "count max sum", "5 5 4.0"),
        ("SELECT public.t.id, t.g FROM \"public\".\"t\" WHERE t.id = 1", "id g", "1 a"),
        ("SELECT CASE WHEN true THEN 1 ELSE 2 END", "case", "1"),
        ("SELECT q.a FROM (SELECT 1 AS a) q JOIN t ON t.id = q.a", "a", "1"),
        ("SELECT 1 UNION ALL SELECT 1 WHERE false", "?column?", "1"),
        ("SELECT (SELECT max(id) FROM t)", "?column?", "5"),
    ] {
        let (n, r) = run(sql, &[]).unwrap_or_else(|e| panic!("{sql}\n{e}"));
        assert_eq!((n.as_str(), r), (names, vec![row.to_string()]), "{sql}");
    }
    for (sql, part) in [
        ("SELECT *", "needs FROM"),
        ("SELECT 1, id", "unknown column"),
        ("SELECT id FROM other.t", "schema"),
        ("SELECT x FROM \"\"", "empty identifier"),
        ("SELECT version(1)", "function 'version'"),
        ("SELECT 1, JOIN t", "expected"),
        ("SELECT 1 JOIN t ON true", "expected"),
    ] {
        let e = run(sql, &[]).unwrap_err();
        assert!(e.contains(part), "{sql}\n{e}");
    }
}
