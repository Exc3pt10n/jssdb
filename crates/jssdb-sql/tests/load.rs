//! COPY and CREATE TABLE ... AS FROM: what they say, and how the content of a file gets into a table.

mod common;
use common::{db, table_rows};
use jssdb_sql::{ErrorKind, File, Format, Load, Loaded, Statement, compile_statement};
use jssdb_storage::{ColumnData, load_csv};

fn load(sql: &str) -> Load {
    match compile_statement(sql, &db()).unwrap_or_else(|e| panic!("{sql}\n{e}")) {
        Statement::Load(l) => l,
        s => panic!("{sql}\n{s:?}"),
    }
}

#[test]
fn files_and_their_options() {
    let file = |format, delimiter, header| File { path: "a b.csv".into(), format, delimiter, header };
    for (options, want) in [
        ("", file(None, None, None)),
        ("(FORMAT csv)", file(Some(Format::Csv), None, None)),
        ("WITH (format 'Parquet')", file(Some(Format::Parquet), None, None)),
        ("(DELIMITER ';', HEADER)", file(None, Some(b';'), Some(true))),
        ("(header false, FORMAT CSV, delimiter '|');", file(Some(Format::Csv), Some(b'|'), Some(false))),
        ("(HEADER TRUE)", file(None, None, Some(true))),
    ] {
        let copy = load(&format!("COPY t FROM 'a b.csv' {options}"));
        assert_eq!((copy.table.as_str(), &copy.file), ("t", &want));
        assert_eq!(copy.types(), Some(db().table("t").unwrap().schema()));
        let new = load(&format!("CREATE OR REPLACE TABLE new AS FROM 'a b.csv' {options}"));
        assert_eq!((new.table.as_str(), new.types(), &new.file), ("new", None, &want));
    }
}

#[test]
fn what_is_refused() {
    use ErrorKind::{Semantic, Syntax, Unsupported};
    for (sql, kind, part) in [
        ("COPY", Syntax, "a table name"),
        ("COPY t", Syntax, "expected FROM"),
        ("COPY t FROM", Syntax, "single quotes"),
        ("COPY t FROM file", Syntax, "single quotes"),
        ("COPY t FROM 'f' WITH", Syntax, "expected '('"),
        ("COPY t FROM 'f' ()", Syntax, "an option"),
        ("COPY t FROM 'f' (HEADER", Syntax, "expected ')'"),
        ("COPY t FROM 'f' (HEADER, HEADER FALSE)", Syntax, "twice"),
        ("COPY t FROM 'f' (FORMAT)", Syntax, "CSV or PARQUET"),
        ("COPY t FROM 'f' (DELIMITER)", Syntax, "single quotes"),
        ("COPY t FROM 'f' (FORMAT PARQUET, HEADER)", Syntax, "are for CSV"),
        ("COPY t FROM 'f' x", Syntax, "expected end"),
        ("COPY t FROM 'f' (FORMAT JSON)", Unsupported, "format 'JSON'"),
        ("COPY t FROM 'f' (DELIMITER '')", Unsupported, "one ASCII character"),
        ("COPY t FROM 'f' (DELIMITER 'ä')", Unsupported, "one ASCII character"),
        ("COPY t FROM 'f' (DELIMITER '\"')", Unsupported, "a quote or line break"),
        ("COPY t FROM 'f' (NULL 'x')", Unsupported, "option 'NULL'"),
        ("COPY t (id) FROM 'f'", Unsupported, "a list of columns"),
        ("COPY (SELECT id FROM t) TO 'f'", Unsupported, "COPY of a query"),
        ("COPY t TO 'f'", Unsupported, "COPY ... TO"),
        ("COPY t FROM STDIN", Unsupported, "anything but a file"),
        ("COPY t FROM PROGRAM 'ls'", Unsupported, "anything but a file"),
        ("COPY new FROM 'f'", Semantic, "unknown table 'new'"),
        ("CREATE TABLE t AS FROM 'f'", Semantic, "table 't' exists"),
        ("CREATE TABLE new AS FROM t", Syntax, "single quotes"),
    ] {
        let e = compile_statement(sql, &db()).expect_err(sql);
        assert!(e.kind == kind && e.message.contains(part), "{sql}\n{e:?}");
    }
}

#[test]
fn content_gets_the_columns_of_the_table() {
    let mut db = db();
    db.insert("to", load_csv("a:i64,b:utf8?,\"c:decimal(9,2)?\"\n").unwrap());
    let Ok(Statement::Load(copy)) = compile_statement("COPY to FROM 'f'", &db) else { panic!() };
    let fit = |csv: &str| copy.fit(load_csv(csv).unwrap()).map(|t| {
        assert_eq!(t.schema(), db.table("to").unwrap().schema());
        format!("{:?}", table_rows(&t))
    }).map_err(|e| e.to_string());
    assert_eq!(fit("b:utf8,a:i64?\nx,1\n").unwrap(), "[[Int64(1), Utf8(\"x\"), Null]]");
    for (csv, part) in [
        ("a:i64,z:i64\n", "table 'to' has no column 'z'"),
        ("a:f64\n", "column 'a' is f64 in the file and i64 in the table"),
        ("a:i64,\"c:decimal(9,3)\"\n", "column 'c' is decimal(18,3) in the file and decimal(18,2) in the table"),
        ("a:i64?\n1\n\"\"\n", "'' is not i64"),
        ("b:utf8\nx\n", "NULL"),
    ] {
        let e = match load_csv(csv) {
            Ok(_) => fit(csv).expect_err(csv),
            Err(e) => e.to_string(),
        };
        assert!(e.contains(part), "{csv}\n{e}");
    }
    // A new table takes the columns as they are, and repeated text is encoded.
    let text = "s:utf8\n".to_string() + &"the same text\n".repeat(1000);
    let new = load("CREATE TABLE new AS FROM 'f'").fit(load_csv(&text).unwrap()).unwrap();
    assert!(matches!(new.columns()[0].data(), ColumnData::Dictionary { .. }));
}

/// While the file is read, others may create, replace and drop tables.
#[test]
fn the_place_is_looked_up_when_the_file_was_read() {
    let content = || load_csv("a:i64\n1\n").unwrap();
    let mut now = db();
    now.insert("new", content());
    now.insert("t", content());
    now.remove("u");
    let place = |sql: &str| load(sql).place(&now, content());
    for (sql, part) in [
        ("COPY t FROM 'f'", "table 't' is gone or was changed"),
        ("COPY u FROM 'f'", "table 'u' is gone or was changed"),
        ("CREATE TABLE new AS FROM 'f'", "table 'new' exists"),
    ] {
        assert!(place(sql).unwrap_err().to_string().contains(part), "{sql}");
    }
    assert!(matches!(place("COPY m FROM 'f'"), Ok(Loaded::Added(_))));
    assert!(matches!(place("CREATE TABLE IF NOT EXISTS new AS FROM 'f'"), Ok(Loaded::Unchanged)));
    assert!(matches!(place("CREATE OR REPLACE TABLE new AS FROM 'f'"), Ok(Loaded::Replaced(_))));
    assert!(matches!(place("CREATE OR REPLACE TABLE u AS FROM 'f'"), Ok(Loaded::Created(_))));
    assert!(!load("CREATE TABLE IF NOT EXISTS new AS FROM 'f'").is_needed(&now));
    assert!(load("CREATE TABLE IF NOT EXISTS other AS FROM 'f'").is_needed(&now));
}
