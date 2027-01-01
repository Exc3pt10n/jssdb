//! ALTER TABLE, against results worked out by hand.

mod common;
use common::{db, defined, table_rows};
use jssdb_sql::{Defined, ErrorKind, compile_statement};
use jssdb_storage::{Database, Table, load_csv};
use jssdb_types::Value;

fn change(d: &mut Database, sql: &str) -> Result<Defined, String> {
    let (name, done) = defined(d, sql).map_err(|e| e.to_string())?;
    done.switches(&name).into_iter().for_each(|(n, o)| d.put(&n, o));
    Ok(done)
}

/// The columns and then the rows in their order.
fn show(t: &Table) -> Vec<String> {
    let fields = &t.schema().fields;
    let head = fields.iter().map(|f| format!("{}:{}{}", f.name, f.type_name(), if f.nullable { "?" } else { "" }));
    let line = |r: Vec<Value>| r.iter().zip(fields).map(|(v, f)| f.show(v)).collect::<Vec<_>>().join(" ");
    std::iter::once(head.collect::<Vec<_>>().join(" ")).chain(table_rows(t).into_iter().map(line)).collect()
}

/// `m` after the statement.
fn m(sql: &str) -> Vec<String> {
    let mut d = db();
    change(&mut d, sql).unwrap_or_else(|e| panic!("{sql}\n{e}"));
    show(d.table("m").unwrap_or_else(|| panic!("{sql}")))
}

#[test]
fn columns_come_and_go() {
    assert_eq!(m("ALTER TABLE m ADD COLUMN s TEXT"), ["id:i64 p:decimal(18,2) r:decimal(18,3)? s:utf8?", "1 10.50 0.125 NULL", "2 -0.05 NULL NULL", "3 10.50 1.000 NULL"]);
    assert_eq!(m("alter table m drop p, add if not exists id TEXT, drop column if exists nope, rename r to p;"), ["id:i64 p:decimal(18,3)?", "1 0.125", "2 NULL", "3 1.000"]);
    assert_eq!(m("ALTER TABLE m DROP COLUMN p, ADD COLUMN p DATE")[..2], ["id:i64 r:decimal(18,3)? p:date?", "1 0.125 NULL"]);
    assert_eq!(m("ALTER TABLE m RENAME id TO \"a \"\"b\"\"\"")[0], "a \"b\":i64 p:decimal(18,2) r:decimal(18,3)?");
    // Two names change places.
    assert_eq!(m("ALTER TABLE m RENAME id TO x, RENAME p TO id, RENAME x TO p")[..2], ["p:i64 id:decimal(18,2) r:decimal(18,3)?", "1 10.50 0.125"]);
    assert_eq!(m("ALTER TABLE m ALTER id DROP NOT NULL, ALTER COLUMN p SET NOT NULL")[0], "id:i64? p:decimal(18,2) r:decimal(18,3)?");
    // An empty table can get a column that needs a value.
    let mut d = db();
    change(&mut d, "ALTER TABLE empty ADD y BIGINT NOT NULL").unwrap();
    assert_eq!(show(d.table("empty").unwrap()), ["id:i64 x:f64? y:i64"]);
}

#[test]
fn types_change_with_the_values() {
    assert_eq!(m("ALTER TABLE m ALTER id TYPE DOUBLE, ALTER r SET DATA TYPE DECIMAL(9,4)"),
        ["id:f64 p:decimal(18,2) r:decimal(18,4)?", "1.0 10.50 0.1250", "2.0 -0.05 NULL", "3.0 10.50 1.0000"]);
    assert_eq!(m("ALTER TABLE m ALTER p TYPE BIGINT USING CAST(ROUND(p) AS BIGINT), ADD t TEXT, RENAME r TO q"),
        ["id:i64 p:i64 q:decimal(18,3)? t:utf8?", "1 11 0.125 NULL", "2 0 NULL NULL", "3 11 1.000 NULL"]);
    // The expression sees the old columns, whatever else the statement does to them.
    assert_eq!(m("ALTER TABLE m DROP p, RENAME id TO p, ALTER r TYPE DECIMAL(9,2) USING p * 2"),
        ["p:i64 r:decimal(18,2)?", "1 21.00", "2 -0.10", "3 21.00"]);
    // Names that need quotation marks.
    let mut d = db();
    change(&mut d, "ALTER TABLE \"Odd Name\" ALTER \"a\"\"b\" TYPE DOUBLE").unwrap();
    assert_eq!(show(d.table("Odd Name").unwrap()), ["select:i64 a\"b:f64", "7 8.0"]);
    // Each row keeps its values together, also if many threads compute them.
    let rows: String = (0..300_000).map(|i| format!("{},{}\n", i * 7 % 300_007, i % 10)).collect();
    d.insert("big", load_csv(&format!("k:i64,v:i64\n{rows}")).unwrap());
    let sorted = |d: &Database| {
        let mut rows = table_rows(d.table("big").unwrap());
        rows.sort_by(|a, b| jssdb_execution::row_cmp(a, b));
        rows
    };
    let before = sorted(&d);
    change(&mut d, "ALTER TABLE big ALTER v TYPE DECIMAL(9,1)").unwrap();
    let after = sorted(&d);
    assert!(before.iter().zip(&after).all(|(b, a)| a[0] == b[0] && matches!((&a[1], &b[1]), (Value::Int64(a), Value::Int64(b)) if *a == b * 10)));
}

#[test]
fn a_table_gets_another_name() {
    let mut d = db();
    let old = show(d.table("m").unwrap());
    change(&mut d, "ALTER TABLE m RENAME TO \"new name\"").unwrap();
    assert!(d.table("m").is_none() && show(d.table("new name").unwrap()) == old);
    for sql in ["ALTER TABLE t RENAME TO t", "ALTER TABLE IF EXISTS m RENAME TO x", "ALTER TABLE t ADD COLUMN IF NOT EXISTS id BIGINT", "ALTER TABLE t ALTER id SET NOT NULL"] {
        assert!(matches!(change(&mut d, sql), Ok(Defined::Unchanged)), "{sql}");
    }
}

#[test]
fn views_keep_what_they_need() {
    let mut d = db();
    for v in ["CREATE VIEW v AS SELECT p FROM m", "CREATE VIEW w AS SELECT max(p) AS p FROM v", "CREATE VIEW all_of AS SELECT * FROM m"] {
        change(&mut d, v).unwrap();
    }
    for sql in ["ALTER TABLE m DROP p", "ALTER TABLE m RENAME p TO q", "ALTER TABLE m RENAME TO n"] {
        assert!(change(&mut d, sql).unwrap_err().starts_with("that would break a view"), "{sql}");
    }
    change(&mut d, "ALTER TABLE m DROP r, ADD s TEXT").unwrap();
    assert_eq!(jssdb_sql::view_fields("all_of", &d).unwrap().len(), 3);
    let Defined::Altered(_, None, views) = change(&mut d, "ALTER TABLE m DROP p CASCADE").unwrap() else { panic!() };
    assert_eq!(views, ["v", "w"]);
    assert_eq!(d.views().map(|(n, _)| n).collect::<Vec<_>>(), ["all_of"]);
}

#[test]
fn mistakes() {
    use ErrorKind::*;
    let mut d = db();
    change(&mut d, "CREATE VIEW v AS SELECT id FROM t").unwrap();
    for (sql, kind, message) in [
        ("ALTER TABLE nope ADD a BIGINT", Semantic, "unknown table 'nope'"),
        ("ALTER TABLE v ADD a BIGINT", Semantic, "'v' is a view"),
        ("ALTER TABLE m DROP nope", Semantic, "unknown column 'nope'"),
        ("ALTER TABLE m RENAME id TO p", Semantic, "column 'p' exists"),
        ("ALTER TABLE m ADD p TEXT", Semantic, "column 'p' exists"),
        ("ALTER TABLE m RENAME TO t", Semantic, "table 't' exists"),
        ("ALTER TABLE m RENAME TO v", Semantic, "view 'v' exists"),
        ("ALTER TABLE m DROP id, DROP p, DROP r", Semantic, "at least one column"),
        ("ALTER TABLE m ALTER p TYPE BIGINT", Unsupported, "decimal"),
        ("ALTER TABLE t ALTER g TYPE BIGINT", Unsupported, "utf8"),
        ("ALTER TABLE m ALTER id TYPE INTEGER", Unsupported, "BIGINT"),
        ("ALTER TABLE m ALTER id TYPE BIGINT USING nope + 1", Semantic, "unknown column 'nope'"),
        ("ALTER TABLE m ALTER id TYPE BIGINT USING sum(id)", Semantic, ""),
        ("ALTER TABLE m ALTER id", Syntax, ""),
        ("ALTER TABLE m ADD PRIMARY KEY (id)", Unsupported, "PRIMARY"),
        ("ALTER VIEW v RENAME TO w", Unsupported, "ALTER VIEW"),
        ("ALTER INDEX v RENAME TO w", Unsupported, "ALTER INDEX"),
    ] {
        let e = compile_statement(sql, &d).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(message), "{sql}\n{e:?}");
    }
    for (sql, message) in [
        ("ALTER TABLE m ALTER r SET NOT NULL", "NULL in non-nullable column 'r'"),
        ("ALTER TABLE m ADD a BIGINT NOT NULL", "NULL in non-nullable column 'a'"),
        ("ALTER TABLE m ALTER id TYPE BIGINT USING 1 / (id - 2)", "division by zero"),
    ] {
        assert!(change(&mut d, sql).unwrap_err().contains(message), "{sql}");
    }
    // One row for a whole table.
    d.insert("one", load_csv("a:i64\n1\n2\n").unwrap());
    assert!(change(&mut d, "ALTER TABLE one ALTER a TYPE BIGINT USING count(*)").unwrap_err().contains("one value for each row"));
}
