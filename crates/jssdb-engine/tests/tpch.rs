//! The 22 queries of TPC-H on its generated data, compared with DuckDB.
//!
//! The license of TPC-H does not allow its texts and tools to be part of this repository. They come
//! from DuckDB's extension `tpch`. `JSSDB_TPCH` is its name, if DuckDB may download it or
//! has it already, or the path of its file, and `JSSDB_DUCKDB` the command line program of
//! the same version. Without both, the test only says that it was skipped.

#[path = "../../jssdb-sql/tests/common/mod.rs"]
mod common;
use common::{assert_agree, cells, duckdb};
use jssdb_engine::{Engine, EngineOptions};
use jssdb_execution::{Backend, Limits, execute};
use jssdb_jqir::validate;
use jssdb_optimizer::BackendKind;
use jssdb_sql::ErrorKind;
use jssdb_storage::{Database, load_csv};

/// Those that are still refused.
const MISSING: &[usize] = &[2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22];

const TABLES: [&str; 8] = ["customer", "lineitem", "nation", "orders", "part", "partsupp", "region", "supplier"];

/// The text of a query and the lines DuckDB answers.
type Case = (String, Vec<String>);

fn load(extension: &str, scale: &str) -> Option<(Database, Vec<Case>)> {
    let setup = format!("LOAD '{extension}';\nCALL dbgen(sf={scale});\n");
    let mut wanted = vec!["SELECT replace(query, chr(10), ' ') FROM tpch_queries() ORDER BY query_nr".to_string()];
    for t in TABLES {
        wanted.push(format!(
            "SELECT column_name, lower(data_type) FROM information_schema.columns WHERE table_name = '{t}' ORDER BY ordinal_position"
        ));
        wanted.push(format!("SELECT * FROM {t}"));
    }
    let mut results = duckdb(setup.clone(), &wanted)?.into_iter();
    let queries: Vec<String> = results.next()?.iter().map(|q| cells(q)[0].trim().trim_end_matches(';').to_string()).collect();
    assert_eq!(queries.len(), 22);
    let mut db = Database::default();
    for t in TABLES {
        let field = |line: &String| {
            let [name, ty] = &cells(line)[..] else { panic!("{line}") };
            let ty = match ty.as_str() {
                "bigint" | "integer" => "i64",
                "varchar" => "utf8",
                t => t,
            };
            format!("\"{name}:{ty}\"")
        };
        let header: Vec<String> = results.next()?.iter().map(field).collect();
        let text = header.join(",") + "\n" + &results.next()?.join("\n");
        db.insert(t, load_csv(&text).unwrap_or_else(|e| panic!("{t}: {e}")));
    }
    db.encode_text();
    let theirs = duckdb(setup, &queries)?;
    Some((db, queries.into_iter().zip(theirs).collect()))
}

fn check(scale: &str, reference: bool) {
    let Ok(extension) = std::env::var("JSSDB_TPCH") else {
        println!("skipped: JSSDB_TPCH is not set");
        return;
    };
    let Some((db, queries)) = load(&extension, scale) else { return };
    let engine = Engine::new(EngineOptions { threads: 4, ..Default::default() });
    engine.refresh(&db);
    let mut agreed = 0;
    for (i, (sql, theirs)) in queries.iter().enumerate() {
        let query = match jssdb_sql::compile(sql, &db) {
            Ok(q) => q,
            Err(e) => {
                assert!(e.kind == ErrorKind::Unsupported && MISSING.contains(&(i + 1)), "query {}: {e}\n{sql}", i + 1);
                continue;
            }
        };
        assert!(!MISSING.contains(&(i + 1)), "query {} is no longer missing", i + 1);
        let plan = validate(query.plan.clone(), &db).unwrap();
        // The plan as it is, and what the engine makes of it on each backend.
        let mut results = vec![execute(&plan, &db, Backend::Vectorized(Default::default()), Limits::default())];
        if reference {
            results.push(execute(&plan, &db, Backend::Reference, Limits::default()));
        }
        for kind in [BackendKind::Vectorized, BackendKind::Jit, BackendKind::Gpu] {
            results.extend(engine.execute_on(kind, &plan, &db).transpose().map(|r| r.map(|r| r.0)));
        }
        let mut results = results.into_iter().map(|r| r.unwrap_or_else(|e| panic!("query {}: {e}", i + 1)));
        let mut first = results.next().unwrap();
        for (n, r) in results.enumerate() {
            assert!(r.same_as(&first), "query {}, result {n}\n{:?}\n{:?}", i + 1, r.rows, first.rows);
        }
        query.strip_hidden(&mut first.schema, &mut first.rows);
        assert_agree(sql, &first, theirs);
        println!("query {} agrees in {} rows", i + 1, first.rows.len());
        agreed += 1;
    }
    assert_eq!(agreed + MISSING.len(), 22);
}

/// Small enough for the nested loops of the reference backend, but some results are empty.
#[test]
fn tpch_queries_on_every_backend() {
    check("0.001", true);
}

#[test]
fn tpch_queries_on_more_rows() {
    check("0.02", false);
}
