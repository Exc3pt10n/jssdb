//! Estimates against known data, fingerprints, and layout advice.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_optimizer::*;
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::time::Duration;

const V: BackendId = BackendId::Vectorized { threads: 1 };

fn scramble(i: u64) -> u64 {
    let z = i.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (z ^ (z >> 29)).wrapping_mul(0xbf58_476d_1ce4_e5b9) >> 20
}

/// `id` ascending, `r` scrambled in 0..10,000, `s` one of 20 texts, `k` 5% NULL.
fn table(rows: u64) -> Table {
    let ty = [("id", DataType::Int64, false), ("r", DataType::Int64, false), ("s", DataType::Utf8, false), ("k", DataType::Int64, true)];
    let value = |c: usize, i: u64| match c {
        0 => Value::Int64(i as i64),
        1 => Value::Int64((scramble(i) % 10_000) as i64),
        2 => Value::Utf8(format!("category {}", scramble(i + 7) % 20)),
        _ if scramble(i + 3) % 20 == 0 => Value::Null,
        _ => Value::Int64((scramble(i + 5) % 500) as i64),
    };
    let columns = (0..4).map(|c| Column::from_values(ty[c].1, (0..rows).map(|i| value(c, i))).unwrap());
    let fields = ty.iter().map(|(n, t, null)| Field::new(*n, *t, *null)).collect();
    Table::new(Schema::new(fields), columns.collect()).unwrap()
}

fn setup(rows: u64) -> (Database, Statistics) {
    let mut db = Database::default();
    db.insert("t", table(rows));
    db.insert("d", table(500));
    let mut stats = Statistics::default();
    ["t", "d"].iter().for_each(|t| _ = stats.collect(t, db.table(t).unwrap()));
    (db, stats)
}

fn t() -> Node { scan("t", &[0, 1, 2, 3]) }
fn is(op: CmpOp, c: usize, v: i64) -> Expr { cmp(op, col(c), int(v)) }
fn count() -> Vec<Aggregate> { vec![agg("n", AggFunc::Count, None)] }

#[test]
fn estimates_are_close_on_uniform_data() {
    let (db, stats) = setup(100_000);
    let d = || scan("d", &[0]).project(vec![("d", col(0))]);
    let cases = [
        (t(), 1.0),
        (t().filter(is(CmpOp::Lt, 1, 2_500)), 1.3),
        (t().filter(is(CmpOp::Lt, 1, -5)), 1.0),
        (t().filter(is(CmpOp::Eq, 1, 17)), 5.0),
        (t().filter(and(is(CmpOp::Lt, 1, 5_000), is(CmpOp::Ge, 0, 50_000))), 1.3),
        (t().filter(is_null(col(3))), 1.5),
        (t().aggregate(vec![("s", col(2))], count()), 1.2),
        (t().aggregate(vec![("k", col(3))], count()), 1.3),
        (t().aggregate(vec![("k", col(3)), ("s", col(2))], count()), 2.0),
        (t().aggregate(vec![], count()), 1.0),
        (t().join(d(), &[(3, 0)]), 1.3),
        (t().join(d(), &[(3, 0)]).filter(is(CmpOp::Lt, 1, 1_000)), 1.5),
        // A filter on the partner keeps a tenth of the keys.
        (t().join(scan("d", &[0, 1]).project(vec![("d", col(0)), ("e", col(1))]).filter(is(CmpOp::Lt, 1, 1_000)), &[(3, 0)]), 1.5),
        (t().sort(vec![]).limit(10), 1.0),
    ];
    for (plan, limit) in cases {
        let v = validate(plan.into_plan(&db), &db).unwrap();
        let backend = Backend::Vectorized(VectorOptions::default().with_threads(1));
        let actual = execute(&v, &db, backend, Limits::default()).unwrap().rows.len() as f64;
        let e = estimate(&v, &stats);
        let q = q_error(e.rows, actual);
        assert!(q <= limit + 1e-9 && e.complete, "q-error {q}, estimated {}, actual {actual}\n{}", e.rows, print(v.plan()));
    }
}

#[test]
fn sketches_count_distinct_values() {
    // Half of all rows share one value, which misleads a sample.
    let value = |c: usize, i: i64| match (c, i % 2) {
        (0, 0) => Value::Int64(0),
        (0, _) => Value::Int64(i * 1_000_003),
        (1, 0) => Value::Float64(if i % 4 == 0 { -0.0 } else { 0.0 }),
        (1, _) => Value::Float64(i as f64 / 3.0),
        (2, 0) => Value::Null,
        (2, _) => Value::Utf8(format!("text number {i}")),
        _ => Value::Utf8(format!("{}", i % 100)),
    };
    let ty = [DataType::Int64, DataType::Float64, DataType::Utf8, DataType::Utf8];
    let columns = (0..4).map(|c| Column::from_values(ty[c], (0..100_000).map(|i| value(c, i))).unwrap());
    let fields = (0..4).map(|c| Field::new(format!("c{c}"), ty[c], c == 2)).collect();
    let table = Table::new(Schema::new(fields), columns.collect()).unwrap();
    let mut stats = Statistics::default();
    assert_eq!(stats.sketch_distinct("t", &table).rows_read, 0, "not collected yet");
    stats.collect("t", &table);
    assert_eq!(stats.sketch_distinct("t", &table).rows_read, 100_000);
    for (c, want) in [50_001.0, 50_001.0, 50_000.0, 100.0].into_iter().enumerate() {
        let got = stats.table("t").unwrap().columns[c].distinct;
        assert!(q_error(got, want) < 1.15, "column {c}: {got}, expected {want}");
    }
}

fn fingerprint(n: Node, db: &Database, stats: &Statistics) -> u64 {
    estimate(&validate(n.into_plan(db), db).unwrap(), stats).fingerprint
}

#[test]
fn fingerprints_ignore_what_does_not_matter() {
    let (mut db, mut stats) = setup(100_000);
    let f = |n: Node| fingerprint(n, &db, &stats);
    let q = |v, name: &str| t().filter(is(CmpOp::Lt, 1, v)).project(vec![(name, col(0))]);
    assert_eq!(f(q(5_000, "a")), f(q(5_100, "b")));
    assert_ne!(f(q(5_000, "a")), f(q(5, "a")), "very different sizes");
    let (a, b) = (is(CmpOp::Lt, 1, 5), cmp(CmpOp::Eq, col(0), col(1)));
    assert_eq!(f(t().filter(and(a.clone(), b.clone()))), f(t().filter(and(b, cmp(CmpOp::Gt, int(5), col(1))))));
    assert_ne!(f(t().filter(is(CmpOp::Lt, 1, 5_000))), f(t().filter(is(CmpOp::Lt, 0, 50_000))));
    let grouped = || t().aggregate(vec![("s", col(2))], count());
    let before = f(grouped());
    let action = Action::DictionaryEncode { table: "t".into(), column: 2 };
    db.insert("t", apply(&action, db.table("t").unwrap()).unwrap().unwrap());
    stats.collect("t", db.table("t").unwrap());
    assert_ne!(before, fingerprint(grouped(), &db, &stats), "another layout");
}

#[test]
fn missing_or_outdated_statistics_are_survived() {
    let (mut db, mut stats) = setup(100);
    let plan = |db: &Database| validate(scan("t", &[0]).filter(is(CmpOp::Lt, 0, 5)).into_plan(db), db).unwrap();
    assert!(!estimate(&plan(&db), &Statistics::default()).complete);
    // The table was replaced by one with other types, but statistics were not redone.
    let text = Column::from_values(DataType::Utf8, [Value::Utf8("x".into())]).unwrap();
    db.insert("t", Table::new(Schema::new(vec![Field::new("z", DataType::Utf8, false)]), vec![text]).unwrap());
    let v = validate(scan("t", &[0]).filter(cmp(CmpOp::Eq, col(0), text_literal())).into_plan(&db), &db).unwrap();
    let e = estimate(&v, &stats);
    assert!(!e.complete && e.rows.is_finite());
    stats.collect("t", db.table("t").unwrap());
    assert!(estimate(&v, &stats).complete);
}

#[test]
fn skipped_zones_cost_only_backends_that_read_them() {
    let (db, stats) = setup(300_000);
    let v = validate(t().filter(is(CmpOp::Gt, 0, i64::MAX - 1)).aggregate(vec![], count()).into_plan(&db), &db).unwrap();
    let e = estimate(&v, &stats).features;
    assert_eq!((e.rows_scanned, e.bytes_scanned, e.expression_rows, e.aggregate_rows), (0.0, 0.0, 0.0, 0.0));
    let all = unpruned_features(&v, &stats);
    assert!(all.rows_scanned == 300_000.0 && all.expression_rows >= 300_000.0, "{all:?}");
    // Where nothing can be skipped, both agree.
    let v = validate(t().filter(is(CmpOp::Lt, 0, i64::MAX)).aggregate(vec![], count()).into_plan(&db), &db).unwrap();
    assert_eq!(estimate(&v, &stats).features, unpruned_features(&v, &stats));
}

fn text_literal() -> Expr { text("x") }

#[test]
fn clustering_keeps_the_rows() {
    let rows: Vec<Vec<Value>> = (0..300).map(|i| {
        let f = [f64::NAN, -0.0, 0.0, 1.5, f64::NEG_INFINITY][i % 5];
        let text = Value::Utf8(format!("{}", i % 7));
        vec![if i % 11 == 0 { Value::Null } else { Value::Float64(f) }, text, Value::Int64(i as i64)]
    }).collect();
    let fields = vec![Field::new("f", DataType::Float64, true), Field::new("s", DataType::Utf8, false), Field::new("i", DataType::Int64, false)];
    let plain = Table::from_rows(fields, &rows).unwrap();
    let coded = apply(&Action::DictionaryEncode { table: "t".into(), column: 1 }, &plain).unwrap().unwrap();
    for table in [&plain, &coded] {
        for c in 0..3 {
            let new = cluster_table(table, c).unwrap();
            let get = |t: &Table| {
                let mut r: Vec<Vec<Value>> = (0..t.rows()).map(|r| t.columns().iter().map(|c| c.get(r)).collect()).collect();
                r.sort_by(|a, b| a[2].semantic_cmp(&b[2]));
                r
            };
            assert_eq!(get(&new), get(&plain));
            assert_eq!(new.schema(), plain.schema());
            assert!((1..300).all(|r| new.columns()[c].get(r - 1).semantic_cmp(&new.columns()[c].get(r)).is_le()));
        }
    }
    assert!(cluster_table(&plain, 3).is_err());
}

/// Run `n` queries of a workload, with invented times proportional to the bytes read.
fn observe(log: &mut TelemetryLog, db: &Database, stats: &Statistics, plans: &[Node], n: usize) {
    for i in 0..n {
        let v = validate(plans[i % plans.len()].clone().into_plan(db), db).unwrap();
        let e = estimate(&v, stats);
        let time = Duration::from_nanos((e.features.bytes_scanned * 2.0) as u64);
        log.push(Record::new(&e, V, 0, Duration::ZERO, time));
    }
}

#[test]
fn advice_follows_the_workload_and_does_not_flip_flop() {
    let (mut db, mut stats) = setup(600_000);
    let range = |c| t().filter(and(is(CmpOp::Ge, c, 100), is(CmpOp::Lt, c, 150))).aggregate(vec![], count());
    let by_text = t().aggregate(vec![("s", col(2))], count());
    let config = AdvisorConfig::default();
    let mut advisor = Advisor::new(config);
    let mut log = TelemetryLog::new(400);
    observe(&mut log, &db, &stats, &[range(1), by_text.clone()], 400);
    assert_eq!(advisor.advise(&log, &stats), [], "not confirmed yet");
    assert_eq!(advisor.advise(&log, &stats), [], "nothing new was observed");
    observe(&mut log, &db, &stats, &[range(1), by_text.clone()], 20);
    let advice = advisor.advise(&log, &stats);
    let sort = |column| Action::SortTable { table: "t".into(), column };
    let encode = Action::DictionaryEncode { table: "t".into(), column: 2 };
    let actions: Vec<_> = advice.iter().map(|r| r.action.clone()).collect();
    assert!(actions.len() == 2 && actions.contains(&sort(1)) && actions.contains(&encode), "{advice:?}");
    assert!(advice.iter().all(|r| r.benefit_ns > config.margin * r.build_cost_ns && r.new_bytes > 0.0));

    // Too little memory for either.
    let mut poor = Advisor::new(AdvisorConfig { storage_budget_bytes: 1000.0, confirmations: 1, ..config });
    assert_eq!(poor.advise(&log, &stats), []);

    // Apply everything. From now on two columns compete for the sort order.
    for a in &actions {
        db.insert("t", apply(a, db.table("t").unwrap()).unwrap().unwrap());
        stats.collect("t", db.table("t").unwrap());
        advisor.applied(a, &log);
    }
    let mut sorts = 0;
    for _ in 0..12 {
        observe(&mut log, &db, &stats, &[range(1), range(3), by_text.clone()], 200);
        for r in advisor.advise(&log, &stats) {
            assert_ne!(r.action, encode, "already done");
            sorts += 1;
            db.insert("t", apply(&r.action, db.table("t").unwrap()).unwrap().unwrap());
            stats.collect("t", db.table("t").unwrap());
            advisor.applied(&r.action, &log);
        }
    }
    assert!(sorts <= 1, "{sorts} changes under a constant workload");

    // A workload that really moves on is followed.
    let mut moved = false;
    for _ in 0..6 {
        observe(&mut log, &db, &stats, &[range(0)], 200);
        moved |= advisor.advise(&log, &stats).iter().any(|r| r.action == sort(0));
    }
    assert!(moved);
}

#[test]
fn small_or_rare_work_gets_no_advice() {
    let (db, stats) = setup(100_000);
    let q = t().filter(is(CmpOp::Lt, 1, 10)).aggregate(vec![("s", col(2))], count());
    let mut log = TelemetryLog::new(400);
    observe(&mut log, &db, &stats, &[q], 2);
    let mut advisor = Advisor::new(AdvisorConfig { confirmations: 1, ..Default::default() });
    assert_eq!(advisor.advise(&log, &stats), []);
}
