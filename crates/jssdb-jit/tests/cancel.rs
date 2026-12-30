//! A compiled query stops between two zones.

use jssdb_jit::{JitEngine, JitOptions, JitOutcome};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Cancel, DataType::*, Error, Field, Schema, Value};
use std::time::{Duration, Instant};

/// Many exact float sums per group over 20 zones, which takes most of a second.
fn slow_query() -> (Database, ValidatedPlan) {
    let rows = 20 * 65_536;
    let k = (0..rows).map(|r| Value::Int64(r % 7));
    let x = (0..rows).map(|r| Value::Float64(r as f64 * 0.1));
    let columns = vec![Column::from_values(Int64, k).unwrap(), Column::from_values(Float64, x).unwrap()];
    let schema = Schema::new(vec![Field::new("k", Int64, false), Field::new("x", Float64, false)]);
    let mut db = Database::default();
    db.insert("t", Table::new(schema, columns).unwrap());
    let sum = |i: i32| {
        agg(&format!("s{i}"), AggFunc::Sum, Some(arith(ArithOp::Mul, col(1), float(f64::from(i) + 0.3))))
    };
    let n = scan("t", &[0, 1]).aggregate(vec![("k", col(0))], (0..60).map(sum).collect());
    let p = validate(n.into_plan(&db), &db).unwrap();
    (db, p)
}

#[test]
fn a_compiled_query_stops_and_the_engine_keeps_working() {
    let (db, p) = slow_query();
    let e = JitEngine::new();
    for threads in [1, 3] {
        let o = JitOptions { threads };
        let run = |c: &Cancel| match e.execute_with(&p, &db, o, c)? {
            JitOutcome::Executed(r, _) => Ok(r),
            JitOutcome::Unsupported(why) => panic!("unsupported: {why}"),
        };
        let want = run(&Cancel::new()).unwrap();
        // Timed with the kernel in the cache.
        let start = Instant::now();
        assert!(run(&Cancel::new()).unwrap().same_as(&want));
        let full = start.elapsed();
        // Another program may delay one attempt, but hardly all.
        let stopped = (0..8).any(|_| {
            let c = Cancel::new();
            let start = Instant::now();
            let r = std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(full / 5);
                    c.cancel();
                });
                run(&c)
            });
            assert!(r.as_ref().err().is_none_or(|e| *e == Error::Cancelled));
            r.is_err() && start.elapsed() < full * 3 / 5
        });
        assert!(stopped, "never stopped early in a query of {full:?}");
        assert_eq!(run(&Cancel::new().with_timeout(full / 10)).err(), Some(Error::DeadlineExceeded));
        assert!(run(&Cancel::new()).unwrap().same_as(&want));
    }
}

#[test]
fn a_token_that_has_fired_prevents_even_compiling() {
    let (db, p) = slow_query();
    let e = JitEngine::new();
    let c = Cancel::new().with_timeout(Duration::ZERO);
    let r = e.execute_with(&p, &db, JitOptions::default(), &c);
    assert_eq!(r.err(), Some(Error::DeadlineExceeded));
    assert_eq!(e.cached_kernels(), 0);
}
