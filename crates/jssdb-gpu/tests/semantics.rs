//! Hand-made edge cases, cache behaviour and concurrency.
mod common;

use common::*;
use jssdb_gpu::{GpuOptions, GpuOutcome};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};

const INTS: [i64; 9] = [i64::MIN, i64::MIN + 1, -1, 0, 1, 1 << 32, (1 << 32) - 1, i64::MAX - 1, i64::MAX];
const FLOATS: [f64; 16] = [
    f64::NAN, -f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY, f64::MAX, f64::MIN,
    5e-324, -5e-324, f64::MIN_POSITIVE, 2.225_073_858_507_201e-308, 1.0, -1.0, 0.1, 1e300,
];
const TEXTS: [&str; 6] = ["", "a", "ab", "b", "é", "\u{0}"];
const INT: DataType = DataType::Int64;
const FLOAT: DataType = DataType::Float64;

fn stars() -> Vec<Aggregate> {
    vec![agg("n", AggFunc::Count, None)]
}

/// Every value next to every other one and to NULL.
fn pairs(ty: DataType, v: Vec<Value>) -> Database {
    let v: Vec<Value> = v.into_iter().chain([Value::Null]).collect();
    let n = v.len();
    let a = (0..n * n).map(|i| v[i / n].clone()).collect();
    let b = (0..n * n).map(|i| v[i % n].clone()).collect();
    db(vec![(ty, a), (ty, b)])
}

#[test]
fn comparisons_of_every_special_pair() {
    let Some(e) = engine(SMALL) else { return };
    let ints: Vec<_> = INTS.iter().map(|v| Value::Int64(*v)).collect();
    let floats: Vec<_> = FLOATS.iter().map(|v| Value::Float64(*v)).collect();
    let bools = vec![Value::Bool(false), Value::Bool(true)];
    for (ty, v) in [(INT, ints), (FLOAT, floats), (DataType::Bool, bools)] {
        let db = pairs(ty, v.clone());
        let run = |p: Expr| check(&e, &plan(scan("t", &[0, 1]).filter(p).aggregate(vec![], stars()), &db), &db).unwrap();
        for op in CmpOp::ALL {
            run(cmp(*op, col(0), col(1)));
            run(not(cmp(*op, col(0), col(1))));
            run(is_null(cmp(*op, col(0), col(1))));
            for l in v.iter().chain([&Value::Null]) {
                run(cmp(*op, col(0), Expr::Literal(ty, l.clone())));
                run(cmp(*op, Expr::Literal(ty, l.clone()), col(1)));
            }
        }
    }
}

#[test]
fn text_compares_through_its_dictionary() {
    let Some(e) = engine(SMALL) else { return };
    let v = TEXTS.iter().map(|s| Value::Utf8(s.to_string())).chain([Value::Null]).collect();
    let db = db(vec![(DataType::Utf8, v)]);
    let run = |p: Expr| check(&e, &plan(scan("t", &[0]).filter(p).aggregate(vec![], stars()), &db), &db).unwrap();
    for op in CmpOp::ALL {
        // Present strings, and absent ones before, between and after them.
        for s in TEXTS.iter().chain(&["\u{0}\u{0}", "aa", "abc", "z", "ü", "日本"]) {
            run(cmp(*op, col(0), text(s)));
            run(cmp(*op, text(s), col(0)));
            run(cmp(*op, text(s), text("ab")));
        }
        run(cmp(*op, col(0), null(DataType::Utf8)));
        run(cmp(*op, col(0), col(0)));
    }
    let extremes = vec![agg("lo", AggFunc::Min, Some(col(0))), agg("hi", AggFunc::Max, Some(col(0)))];
    check(&e, &plan(scan("t", &[0]).aggregate(vec![], extremes), &db), &db).unwrap();
}

#[test]
fn three_valued_logic() {
    let Some(e) = engine(SMALL) else { return };
    let db = pairs(DataType::Bool, vec![Value::Bool(false), Value::Bool(true)]);
    let (a, b) = (|| col(0), || col(1));
    let forms = [
        and(a(), b()), or(a(), b()), not(a()), is_null(a()), a(),
        and(not(a()), or(b(), is_null(b()))), or(and(a(), b()), and(not(a()), not(b()))),
        and(a(), null(DataType::Bool)), or(a(), null(DataType::Bool)), null(DataType::Bool),
        and(a(), boolean(false)), or(a(), boolean(true)), not(boolean(false)),
    ];
    for f in forms {
        for f in [f.clone(), not(f.clone()), is_null(f.clone()), not(is_null(f))] {
            // Once as a filter, and once as an argument, where NULL and false differ.
            let count = vec![agg("n", AggFunc::Count, None), agg("m", AggFunc::Count, Some(f.clone()))];
            check(&e, &plan(scan("t", &[0, 1]).filter(f).aggregate(vec![], count.clone()), &db), &db).unwrap();
            check(&e, &plan(scan("t", &[0, 1]).aggregate(vec![], count), &db), &db).unwrap();
        }
    }
}

fn everything(c: usize) -> Vec<Aggregate> {
    vec![
        agg("n", AggFunc::Count, Some(col(c))),
        agg("s", AggFunc::Sum, Some(col(c))),
        agg("lo", AggFunc::Min, Some(col(c))),
        agg("hi", AggFunc::Max, Some(col(c))),
    ]
}

fn aggregate_all(e: &jssdb_gpu::GpuEngine, ty: DataType, v: Vec<Value>) {
    let db = db(vec![(ty, v)]);
    check(e, &plan(scan("t", &[0]).aggregate(vec![], everything(0)), &db), &db).unwrap();
}

#[test]
fn integer_sums_overflow_only_in_total() {
    let Some(e) = engine(SMALL) else { return };
    let ints = |v: &[i64]| v.iter().map(|x| Value::Int64(*x)).collect::<Vec<_>>();
    let cases: [&[i64]; 9] = [
        &[], &[i64::MAX], &[i64::MIN], &[i64::MAX, 1], &[i64::MIN, -1], &[i64::MAX, 1, -1],
        &[i64::MIN, i64::MIN, i64::MAX, i64::MAX, 2], &[i64::MAX, i64::MAX, i64::MIN, i64::MIN], &INTS,
    ];
    for c in cases {
        aggregate_all(&e, INT, ints(c));
        aggregate_all(&e, INT, ints(c).into_iter().chain([Value::Null]).collect());
    }
    aggregate_all(&e, INT, vec![Value::Null; 3]);
    // Limbs of all ones make the 32-bit lanes and the 64-bit carries run full.
    for x in [-1, i64::MAX, 0x7fff_ffff_ffff] {
        let mut v = vec![x; 200_000];
        aggregate_all(&e, INT, ints(&v));
        v.extend(vec![-x; 200_000]);
        aggregate_all(&e, INT, ints(&v));
    }
}

#[test]
fn float_sums_are_correctly_rounded() {
    let Some(e) = engine(SMALL) else { return };
    let floats = |v: &[f64]| v.iter().map(|x| Value::Float64(*x)).collect::<Vec<_>>();
    let (tiny, ones) = (f64::from_bits(1), f64::from_bits(0x3fff_ffff_ffff_ffff));
    let cases: [&[f64]; 16] = [
        &[-0.0], &[1e100, 1.0, -1e100], &[0.1; 10], &[f64::MAX, f64::MAX], &[f64::MAX, f64::MAX, -f64::MAX],
        &[tiny, tiny], &[f64::MIN_POSITIVE, -tiny], &[1.0, f64::EPSILON / 2.0],
        &[1.0, f64::EPSILON / 2.0, tiny], &[f64::INFINITY, f64::NEG_INFINITY], &[f64::INFINITY, 1.0],
        &[f64::NAN, 1.0], &[f64::NEG_INFINITY, f64::MAX], &[-1.0, tiny], &[f64::MIN; 3], &FLOATS,
    ];
    for c in cases {
        aggregate_all(&e, FLOAT, floats(c));
    }
    for x in [ones, f64::MAX, -f64::MAX, f64::from_bits(0x000f_ffff_ffff_ffff), 0.1] {
        let mut v = vec![x; 200_000];
        aggregate_all(&e, FLOAT, floats(&v));
        v.extend(vec![-x; 199_999]);
        aggregate_all(&e, FLOAT, floats(&v));
    }
}

#[test]
fn sizes_around_workgroup_and_chunk_borders() {
    let Some(e) = engine(SMALL) else { return };
    for n in [0, 1, 63, 64, 65, 255, 256, 257, 65_535, 65_536, 65_537, 131_071, 131_072, 131_073] {
        let nth = |i: usize| if i % 7 == 3 { Value::Null } else { Value::Int64(i as i64 * 37 % 101 - 50) };
        let db = db(vec![
            (INT, (0..n).map(nth).collect()),
            (DataType::Bool, (0..n).map(|i| if i % 5 == 0 { Value::Null } else { Value::Bool(i % 3 == 0) }).collect()),
        ]);
        let mut aggs = everything(0);
        aggs.push(agg("all", AggFunc::Count, None));
        check(&e, &plan(scan("t", &[0, 1]).aggregate(vec![], aggs.clone()), &db), &db).unwrap();
        let grouped = scan("t", &[0, 1]).filter(cmp(CmpOp::Lt, col(0), int(30)));
        check(&e, &plan(grouped.aggregate(vec![("k", col(1))], aggs), &db), &db).unwrap();
    }
}

#[test]
fn unsupported_plans_say_so() {
    let Some(e) = engine(SMALL) else { return };
    let mut db = db(vec![
        (INT, vec![Value::Int64(1), Value::Int64(1 << 40)]),
        (FLOAT, vec![Value::Float64(1.0), Value::Null]),
        (DataType::Utf8, vec![Value::Utf8("x".into()), Value::Null]),
        (DataType::Utf8, vec![Value::Utf8("x".into()), Value::Null]),
    ]);
    let plain = Column::from_values(DataType::Utf8, [Value::Utf8("x".into()), Value::Null]).unwrap();
    let schema = Schema::new(vec![Field::new("a", DataType::Utf8, true)]);
    db.insert("plain", Table::new(schema, vec![plain]).unwrap());
    let t = || scan("t", &[0, 1, 2, 3]);
    let sum = |x: Expr| t().aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(x))]);
    let deep = (0..9).fold(cmp(CmpOp::Eq, col(0), int(1)), |x, _| and(x.clone(), x));
    let bad = [
        t(),
        t().sort(vec![]),
        t().project(vec![("a", col(0))]).aggregate(vec![], stars()),
        t().join(scan("plain", &[0]).project(vec![("z", col(0))]), &[(2, 0)]).aggregate(vec![], stars()),
        t().aggregate(vec![], stars()).filter(boolean(true)),
        sum(arith(ArithOp::Add, col(0), int(1))),
        sum(to_f64(col(0))),
        sum(float(1.0)),
        t().aggregate(vec![], vec![agg("m", AggFunc::Min, Some(is_null(col(0))))]),
        t().aggregate(vec![("k", col(0))], stars()),
        t().aggregate(vec![("k", col(1))], stars()),
        t().filter(cmp(CmpOp::Eq, col(2), col(3))).aggregate(vec![], stars()),
        t().filter(cmp(CmpOp::Eq, col(0), arith(ArithOp::Div, int(1), int(0)))).aggregate(vec![], stars()),
        t().filter(deep).aggregate(vec![], stars()),
        scan("plain", &[0]).filter(cmp(CmpOp::Eq, col(0), text("x"))).aggregate(vec![], stars()),
        scan("plain", &[0]).aggregate(vec![], vec![agg("m", AggFunc::Max, Some(col(0)))]),
    ];
    for (i, n) in bad.into_iter().enumerate() {
        let o = e.execute(&plan(n, &db), &db);
        assert!(matches!(o, Ok(GpuOutcome::Unsupported(_))), "plan {i}: {o:?}");
    }
    // Validity alone is enough here.
    let aggs = vec![agg("n", AggFunc::Count, Some(col(0))), agg("m", AggFunc::Count, Some(is_null(col(0))))];
    let p = plan(scan("plain", &[0]).filter(not(is_null(col(0)))).aggregate(vec![], aggs), &db);
    check(&e, &p, &db).unwrap();
}

fn constant(rows: usize, x: i64) -> Table {
    table(vec![Field::new("a", INT, false)], vec![vec![Value::Int64(x); rows]])
}

fn total(o: GpuOutcome) -> (Value, u64) {
    let GpuOutcome::Done { result, timings } = o else { panic!("{o:?}") };
    (result.rows[0][0].clone(), timings.uploaded_bytes)
}

#[test]
fn a_replaced_table_is_never_served_from_the_cache() {
    let Some(e) = engine(SMALL) else { return };
    let mut db = Database::default();
    let sum = || scan("t", &[0]).aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(col(0)))]);
    let rows = 1000;
    for x in 0..100 {
        // The old column is freed first, so the new one tends to get its address.
        db.insert("t", constant(1, 0));
        db.insert("t", constant(rows, x));
        let p = plan(sum(), &db);
        let want = Value::Int64(x * rows as i64);
        assert_eq!(total(e.execute(&p, &db).unwrap()), (want.clone(), rows as u64 * 8));
        assert_eq!(total(e.execute(&p, &db).unwrap()), (want.clone(), 0), "should be resident");
        assert_eq!(e.resident_bytes(), rows as u64 * 8, "the old column should be gone");
        // A clone has the same contents and may share the device's copy.
        let copy = db.table("t").unwrap().clone();
        db.insert("t", copy);
        assert_eq!(total(e.execute(&p, &db).unwrap()), (want, 0));
    }
}

#[test]
fn rows_appended_in_place_are_seen() {
    let Some(e) = engine(SMALL) else { return };
    let mut db = Database::default();
    db.insert("t", constant(1000, 1));
    let p = plan(scan("t", &[0]).aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(col(0)))]), &db);
    for n in 1..5 {
        assert_eq!(total(e.execute(&p, &db).unwrap()).0, Value::Int64(n * 1000));
        db.table_mut("t").unwrap().append(&constant(1000, 1)).unwrap();
    }
}

#[test]
fn reencoding_text_changes_identity() {
    let Some(e) = engine(SMALL) else { return };
    let v = |s: &str| vec![Value::Utf8(s.into()); 100];
    let mut db = Database::default();
    for s in ["a", "b"] {
        let plain = Column::from_values(DataType::Utf8, v(s)).unwrap();
        let schema = Schema::new(vec![Field::new("a", DataType::Utf8, false)]);
        db.insert("t", Table::new(schema, vec![plain]).unwrap());
        db.encode_text();
        db.narrow_numbers();
        let p = plan(scan("t", &[0]).filter(cmp(CmpOp::Eq, col(0), text("b"))).aggregate(vec![], stars()), &db);
        check(&e, &p, &db).unwrap();
    }
}

#[test]
fn eviction_respects_the_budget_and_the_results() {
    let budget = 1_300_000;
    let Some(e) = engine(GpuOptions { memory_budget: budget, ..SMALL }) else { return };
    let n = 200_000;
    let column = |k: i64| (INT, (0..n).map(|i| Value::Int64(i * k % 1009)).collect());
    let db = db((1..5).map(column).collect());
    let sum = |c: &[usize]| {
        let aggs = c.iter().enumerate().map(|(i, _)| agg(&format!("s{i}"), AggFunc::Sum, Some(col(i))));
        plan(scan("t", c).aggregate(vec![], aggs.collect()), &db)
    };
    for c in [&[0][..], &[1, 2], &[3, 0], &[2], &[0, 1], &[0, 1]] {
        check(&e, &sum(c), &db).unwrap();
        assert!(e.resident_bytes() <= budget);
    }
    // Three columns need more than the budget for a single chunk.
    let o = e.execute(&sum(&[0, 1, 2]), &db).unwrap();
    assert!(matches!(&o, GpuOutcome::Unsupported(m) if m.contains("budget")), "{o:?}");
    check(&e, &sum(&[1]), &db).unwrap();
    e.evict_all();
    assert_eq!(e.resident_bytes(), 0);
    check(&e, &sum(&[1]), &db).unwrap();
}

#[test]
fn concurrent_queries_do_not_disturb_each_other() {
    let budget = 2_000_000;
    let Some(e) = engine(GpuOptions { memory_budget: budget, ..SMALL }) else { return };
    let n = 100_000;
    let column = |k: i64| (INT, (0..n).map(|i| Value::Int64(i * k % 1009)).collect());
    let db = db((1..5).map(column).collect());
    let work: Vec<_> = (0..4)
        .map(|c| {
            let p = plan(
                scan("t", &[c, (c + 1) % 4])
                    .filter(cmp(CmpOp::Lt, col(1), int(100 * c as i64 + 100)))
                    .aggregate(vec![], everything(0)),
                &db,
            );
            let want = reference(&p, &db).unwrap();
            (p, want)
        })
        .collect();
    std::thread::scope(|s| {
        for t in 0..8 {
            let (e, work, db) = (&e, &work, &db);
            s.spawn(move || {
                for i in 0..40 {
                    let (p, want) = &work[(t + i) % work.len()];
                    let GpuOutcome::Done { result, .. } = e.execute(p, db).unwrap() else { panic!() };
                    assert!(result.same_as(want));
                }
            });
        }
    });
}

#[test]
fn a_changed_schema_is_an_error() {
    let Some(e) = engine(SMALL) else { return };
    let mut db = db(vec![(INT, vec![Value::Int64(1)])]);
    let p = plan(scan("t", &[0]).aggregate(vec![], stars()), &db);
    db.insert("t", constant(1, 1));
    assert!(e.execute(&p, &db).is_err());
}
