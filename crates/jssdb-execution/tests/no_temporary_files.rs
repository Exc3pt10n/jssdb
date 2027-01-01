//! A process that cannot write temporary files. The only test here, because it changes the environment of the process.
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};

/// A worker that expects too many groups leaves memory unused and goes to temporary files. Without these the query must still
/// get all of its memory.
#[test]
fn an_estimate_alone_makes_no_query_fail() {
    for name in ["TMPDIR", "TMP", "TEMP"] {
        // SAFETY: no other thread runs yet that could read the environment.
        unsafe { std::env::set_var(name, std::env::current_dir().unwrap().join("no such directory")) };
    }
    // At first every row has a key of its own, and then no more keys come.
    const KEYS: i64 = 600_000;
    let fields = vec![Field::new("k", DataType::Int64, false), Field::new("n", DataType::Int64, false)];
    let rows: Vec<_> = (0..3_000_000).map(|i| vec![Value::Int64(if i < KEYS { i * 19 } else { 0 }), Value::Int64(i)]).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let p = scan("t", &[0, 1]).aggregate(vec![("k", col(0))], vec![agg("s", AggFunc::Sum, Some(col(1)))]).aggregate(vec![], vec![agg("n", AggFunc::Count, None), agg("s", AggFunc::Sum, Some(col(1)))]);
    let v = validate(p.into_plan(&db), &db).unwrap();
    let run = |mib: usize| execute(&v, &db, Backend::Vectorized(VectorOptions::default().with_threads(4)), Limits { max_bytes: mib << 20 });
    for mib in [70, 80, 90] {
        // So close to the limit it also depends on how the rows happen to be spread over the workers, and about one run
        // in a thousand needs more. An estimate would lead to the same failure each time.
        let done = (0..5).map(|_| run(mib)).find_map(|r| r.map_err(|e| eprintln!("{e} with {mib} MiB")).ok());
        let rows = done.unwrap_or_else(|| panic!("never done with {mib} MiB")).rows;
        assert_eq!(rows, [[Value::Int64(KEYS), Value::Int64((0..3_000_000).sum())]]);
    }
}
