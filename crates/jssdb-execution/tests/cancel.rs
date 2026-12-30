//! A query stops soon after its token fires, whatever it is doing at that moment.
//!
//! Queries here either would run for hours, or are first timed on this machine, so
//! that a slow or busy one fails nothing.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute, execute_with};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Cancel, DataType::*, Error, Field, Result, Schema, Value};
use std::time::{Duration, Instant};

/// Table `t`: `k` is always 1, `i` counts up, `u` has every value once but in no
/// order, `x` is a float.
fn db(rows: usize) -> Database {
    let ints = |f: &dyn Fn(usize) -> usize| (0..rows).map(|r| Value::Int64(f(r) as i64)).collect::<Vec<_>>();
    let columns = [
        ("k", Int64, ints(&|_| 1)),
        ("i", Int64, ints(&|r| r)),
        // Odd multipliers permute the numbers below a power of two.
        ("u", Int64, ints(&|r| (r * 0x9e37_79b1) % rows.next_power_of_two())),
        ("x", Float64, (0..rows).map(|r| Value::Float64(r as f64 * 0.1)).collect()),
    ];
    let schema = Schema::new(columns.iter().map(|(n, t, _)| Field::new(*n, *t, false)).collect());
    let columns = columns.into_iter().map(|(_, t, v)| Column::from_values(t, v).unwrap()).collect();
    let mut db = Database::default();
    db.insert("t", Table::new(schema, columns).unwrap());
    db
}

fn vectorized(threads: usize) -> Backend {
    Backend::Vectorized(VectorOptions::default().with_threads(threads))
}

fn count() -> Vec<Aggregate> {
    vec![agg("n", AggFunc::Count, None)]
}

fn plan(n: Node, db: &Database) -> ValidatedPlan {
    validate(n.into_plan(db), db).unwrap()
}

/// All rows match all rows, three times over.
fn endless_join() -> Node {
    let t = |name| scan("t", &[0]).project(vec![(name, col(0))]);
    t("a").join(t("b"), &[(0, 0)]).join(t("c"), &[(0, 0)]).join(t("d"), &[(0, 0)])
}

/// Run a query and fire its token after `wait`. Returns the time from then to the end,
/// zero if the query ended before.
fn cancel_after(wait: Duration, p: &ValidatedPlan, db: &Database, b: Backend) -> (Result<QueryResult>, Duration) {
    let cancel = Cancel::new();
    std::thread::scope(|s| {
        let c = cancel.clone();
        let canceller = s.spawn(move || {
            std::thread::sleep(wait);
            c.cancel();
            Instant::now()
        });
        let r = execute_with(p, db, b, Limits::default(), &cancel);
        let end = Instant::now();
        (r, end.saturating_duration_since(canceller.join().unwrap()))
    })
}

/// Queries that would take hours. A few seconds allow for a very busy machine.
fn assert_endless_query_stops(n: Node, db: &Database, b: Backend) {
    let p = plan(n, db);
    let (r, late) = cancel_after(Duration::from_millis(100), &p, db, b);
    assert_eq!(r.err(), Some(Error::Cancelled));
    assert!(late < Duration::from_secs(10), "stopped after {late:?}");
    let start = Instant::now();
    let r = execute_with(&p, db, b, Limits::default(), &Cancel::new().with_timeout(Duration::from_millis(50)));
    assert_eq!(r.err(), Some(Error::DeadlineExceeded));
    assert!(start.elapsed() < Duration::from_secs(10));
    let fired = Cancel::new();
    fired.cancel();
    let start = Instant::now();
    assert_eq!(execute_with(&p, db, b, Limits::default(), &fired).err(), Some(Error::Cancelled));
    assert!(start.elapsed() < Duration::from_secs(1));
}

/// Fire the token at many points of a query that takes a second or so, so that each of
/// its phases is hit. It must never run on for a large part of its whole time.
fn assert_every_phase_stops(n: Node, db: &Database, b: Backend) {
    let p = plan(n, db);
    let start = Instant::now();
    let want = execute(&p, db, b, Limits::default()).unwrap();
    let full = start.elapsed();
    let mut stopped = 0;
    for percent in [5, 20, 35, 50, 65, 80, 90] {
        // Something else on the machine may delay one attempt, but hardly eight.
        let mut late = Duration::MAX;
        for _ in 0..8 {
            let (r, l) = cancel_after(full * percent / 100, &p, db, b);
            match r {
                Ok(r) => assert_eq!(r.rows.len(), want.rows.len()),
                Err(e) => {
                    assert_eq!(e, Error::Cancelled);
                    stopped += 1;
                }
            }
            late = late.min(l);
            if late < full / 3 {
                break;
            }
        }
        assert!(late < full / 3, "ran on for {late:?} of {full:?} when stopped at {percent}%");
    }
    assert!(stopped >= 3, "stopped only {stopped} times");
    // Nothing is left behind that would disturb the next run.
    assert!(execute(&p, db, b, Limits::default()).unwrap().same_as(&want));
}

#[test]
fn a_join_stops_although_one_batch_yields_billions_of_rows() {
    // Fewer rows than a batch, so no check between batches of the scan can help.
    let db = db(2000);
    for threads in [1, 4] {
        assert_endless_query_stops(endless_join().aggregate(vec![], count()), &db, vectorized(threads));
    }
    // Rows that a filter drops after the join never reach the aggregate.
    let none = endless_join().filter(cmp(CmpOp::Eq, col(3), int(2)));
    assert_endless_query_stops(none, &db, vectorized(1));
}

#[test]
fn a_nested_loop_of_the_reference_stops() {
    let db = db(200_000);
    // Without a match, so the memory limit does not end it either.
    let n = scan("t", &[0]).join(scan("t", &[1]).filter(cmp(CmpOp::Gt, col(0), int(1))), &[(0, 0)]);
    assert_endless_query_stops(n.aggregate(vec![], count()), &db, Backend::Reference);
}

#[test]
fn a_scan_stops() {
    let db = db(1 << 20);
    let exprs = (0..1500).map(|i| (format!("y{i}"), arith(ArithOp::Mul, col(0), float(f64::from(i))))).collect();
    let n = Node::Project { exprs, input: scan("t", &[3]).into() }.aggregate(vec![], count());
    assert_every_phase_stops(n, &db, vectorized(1));
}

#[test]
fn a_large_grouping_stops_while_reading_merging_and_returning_groups() {
    let db = db(1 << 20);
    let aggs = || vec![agg("s", AggFunc::Sum, Some(col(1))), agg("m", AggFunc::Max, Some(col(1)))];
    // One integer key: dense, or partitioned with several threads.
    let ints = scan("t", &[2, 3]).aggregate(vec![("k", col(0))], aggs());
    assert_every_phase_stops(ints.clone(), &db, vectorized(1));
    assert_every_phase_stops(ints, &db, vectorized(3));
    // Two keys are encoded as bytes and hashed.
    let bytes = scan("t", &[2, 3]).aggregate(vec![("k", col(0)), ("x", col(1))], aggs());
    assert_every_phase_stops(bytes, &db, vectorized(3));
}

#[test]
fn a_sort_stops_while_its_input_is_computed() {
    let db = db(2000);
    let key = |column| SortKey { column, descending: false, nulls_first: false };
    let none = endless_join().filter(cmp(CmpOp::Eq, col(3), int(2)));
    assert_endless_query_stops(none.clone().sort(vec![key(0)]), &db, vectorized(2));
    assert_endless_query_stops(none.sort(vec![key(0)]).limit(5), &db, vectorized(2));
}

#[test]
fn a_large_sort_stops_in_every_phase() {
    let db = db(1 << 20);
    let key = |column| SortKey { column, descending: false, nulls_first: false };
    let n = scan("t", &[2, 3]).sort(vec![key(0)]);
    assert_every_phase_stops(n.clone(), &db, vectorized(1));
    assert_every_phase_stops(n, &db, vectorized(3));
}
