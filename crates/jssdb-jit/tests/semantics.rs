//! Hand-written cases for the semantics that are easy to get wrong in generated
//! code, and for the kernel cache. Expected values do not come from a backend.

use jssdb_jit::{JitEngine, JitOptions, JitOutcome, JitStats};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table, ZONE_ROWS};
use jssdb_types::{DataType::*, Error, Field, Schema, Value, cmp_f64};

const NULL: Value = Value::Null;
fn i(v: i64) -> Value { Value::Int64(v) }
fn f(v: f64) -> Value { Value::Float64(v) }
fn b(v: bool) -> Value { Value::Bool(v) }
fn s(v: &str) -> Value { Value::Utf8(v.into()) }

fn db(types: &[jssdb_types::DataType], rows: &[Vec<Value>]) -> Database {
    let fields = types.iter().enumerate();
    let fields = fields.map(|(i, t)| Field::new(format!("c{i}"), *t, true)).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, rows).unwrap());
    db
}

/// Dictionary-encode every text column.
fn coded(db: &Database) -> Database {
    let t = db.table("t").unwrap();
    let cols = t.columns().iter();
    let cols = cols.map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
    let mut out = Database::default();
    out.insert("t", Table::new(t.schema().clone(), cols.collect()).unwrap());
    out
}

fn try_run(engine: &JitEngine, db: &Database, n: Node, threads: usize) -> Result<(Vec<Vec<Value>>, JitStats), Error> {
    let v = validate(n.into_plan(db), db).unwrap();
    match engine.execute(&v, db, JitOptions { threads })? {
        JitOutcome::Executed(q, stats) => {
            assert_eq!(&q.schema, v.output_schema());
            Ok((q.rows, stats))
        }
        JitOutcome::Unsupported(why) => panic!("unsupported: {why}"),
    }
}

fn run(db: &Database, n: Node) -> Result<Vec<Value>, Error> {
    let mut rows = try_run(&JitEngine::new(), db, n, 1)?.0;
    assert_eq!(rows.len(), 1);
    Ok(rows.remove(0))
}

fn count() -> Aggregate { agg("n", AggFunc::Count, None) }
fn sum(e: Expr) -> Aggregate { agg("s", AggFunc::Sum, Some(e)) }
fn min(e: Expr) -> Aggregate { agg("lo", AggFunc::Min, Some(e)) }
fn max(e: Expr) -> Aggregate { agg("hi", AggFunc::Max, Some(e)) }

#[test]
fn errors_count_only_on_live_non_null_rows() {
    use ArithOp::*;
    let d = db(&[Int64, Int64, Bool], &[
        vec![i(i64::MAX), i(1), b(false)],
        vec![i(i64::MIN), i(-1), b(false)],
        vec![i(i64::MIN), i(1), b(false)],
        vec![i(5), i(0), b(false)],
        vec![i(7), NULL, b(true)],
        vec![NULL, i(0), b(true)],
        vec![i(7), i(2), b(true)],
        vec![i(-7), i(2), b(true)],
    ]);
    let t = || scan("t", &[0, 1, 2]);
    let e = |op| arith(op, col(0), col(1));
    // Integer-only kernels mask filters; a float sum makes them jump.
    let extra = || [vec![], vec![agg("x", AggFunc::Sum, Some(to_f64(col(1))))]];
    for (op, want, error) in [
        (Add, i(9 - 5), Error::Overflow),
        (Sub, i(5 - 9), Error::Overflow),
        (Mul, i(0), Error::Overflow),
        (Div, i(0), Error::DivisionByZero),
    ] {
        for more in extra() {
            let aggs = [vec![sum(e(op)), count()], more].concat();
            let row = run(&d, t().filter(col(2)).aggregate(vec![], aggs.clone())).unwrap();
            assert_eq!(row[..2], [want.clone(), i(4)]);
            let all = run(&d, t().aggregate(vec![], aggs));
            assert!(all == Err(error.clone()) || all == Err(Error::Overflow), "{op:?}");
        }
        // AND does not guard, whichever side the guard is on.
        for p in [and(col(2), is_null(e(op))), and(is_null(e(op)), col(2))] {
            assert!(run(&d, t().filter(p).aggregate(vec![], vec![count()])).is_err());
        }
        // An output nobody reads still raises its error, unless filtered before.
        let unused = || vec![("x", col(0)), ("y", e(op))];
        assert!(run(&d, t().project(unused()).aggregate(vec![], vec![count()])).is_err());
        let row = run(&d, t().filter(col(2)).project(unused()).aggregate(vec![], vec![count()]));
        assert_eq!(row.unwrap(), [i(4)]);
        let late = t().project(vec![("y", e(op)), ("ok", col(2))]).filter(col(1));
        assert!(run(&d, late.aggregate(vec![], vec![count()])).is_err());
    }
    let only = |a, b| run(&db(&[Int64, Int64], &[vec![i(a), i(b)]]),
        scan("t", &[0, 1]).aggregate(vec![], vec![sum(e(Div))]));
    assert_eq!(only(i64::MIN, -1), Err(Error::Overflow));
    assert_eq!(only(1, 0), Err(Error::DivisionByZero));
    assert_eq!(only(i64::MIN, 1), Ok(vec![i(i64::MIN)]));
}

#[test]
fn three_valued_logic() {
    let all = [b(true), b(false), NULL];
    let rows: Vec<_> = all.iter().flat_map(|x| all.iter().map(|y| vec![x.clone(), y.clone()])).collect();
    let truth = |v: &Value| match v { Value::Bool(b) => Some(*b), _ => None };
    for row in &rows {
        let d = db(&[Bool, Bool], &[row.clone(), row.clone()]);
        let (x, y) = (truth(&row[0]), truth(&row[1]));
        let conj = if x == Some(false) || y == Some(false) { Some(false) } else { x.and(y) };
        let disj = if x == Some(true) || y == Some(true) { Some(true) } else { x.and(y) };
        for (e, want) in [(and(col(0), col(1)), conj), (or(col(0), col(1)), disj), (not(col(0)), x.map(|x| !x))] {
            let want = want.map_or(NULL, b);
            let hits = 2 * i64::from(want == b(true));
            let n = scan("t", &[0, 1]).project(vec![("e", e.clone())]);
            let aggs = vec![min(col(0)), max(col(0)), agg("n", AggFunc::Count, Some(col(0)))];
            let known = i(2 * i64::from(!want.is_null()));
            assert_eq!(run(&d, n.aggregate(vec![], aggs)).unwrap(), [want.clone(), want, known]);
            let n = scan("t", &[0, 1]).filter(e).aggregate(vec![], vec![count()]);
            assert_eq!(run(&d, n).unwrap(), [i(hits)]);
        }
    }
}

#[test]
fn float_comparisons_with_nan_and_signed_zero() {
    let xs = [f64::NAN, -f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -0.0, 1.0, -1.0, 5e-324];
    let engine = JitEngine::new();
    for x in xs {
        for y in xs {
            let d = db(&[Float64, Float64], &[vec![f(x), f(y)]]);
            for &op in CmpOp::ALL {
                let want = i(op.matches(cmp_f64(x, y)).into());
                for (l, r) in [(col(0), col(1)), (float(x), col(1)), (col(0), float(y)), (float(x), float(y))] {
                    let n = scan("t", &[0, 1]).filter(cmp(op, l, r)).aggregate(vec![], vec![count()]);
                    assert_eq!(try_run(&engine, &d, n, 1).unwrap().0, [[want.clone()]], "{x} {op:?} {y}");
                }
            }
        }
    }
}

#[test]
fn canonical_and_exact_aggregates() {
    let bits = |xs: &[f64], a: Aggregate| {
        let d = db(&[Float64], &xs.iter().map(|x| vec![f(*x)]).collect::<Vec<_>>());
        match run(&d, scan("t", &[0]).aggregate(vec![], vec![a])).unwrap()[0] {
            Value::Float64(x) => x.to_bits(),
            ref v => panic!("{v}"),
        }
    };
    let nan = f64::NAN.to_bits();
    assert_eq!(bits(&[-0.0], min(col(0))), 0);
    assert_eq!(bits(&[-0.0], max(col(0))), 0);
    assert_eq!(bits(&[-0.0, -0.0], sum(col(0))), 0);
    assert_eq!(bits(&[-f64::NAN, 1.0], max(col(0))), nan);
    assert_eq!(bits(&[-f64::NAN, 1.0], min(col(0))), 1f64.to_bits());
    assert_eq!(bits(&[-f64::NAN], min(col(0))), nan);
    assert_eq!(bits(&[-f64::NAN, 1.0], sum(col(0))), nan);
    assert_eq!(bits(&[f64::INFINITY, f64::NEG_INFINITY], sum(col(0))), nan);
    assert_eq!(bits(&[f64::INFINITY, 1.0], sum(col(0))), f64::INFINITY.to_bits());
    assert_eq!(bits(&[f64::NEG_INFINITY, 1.0], sum(col(0))), f64::NEG_INFINITY.to_bits());
    assert_eq!(bits(&[f64::NEG_INFINITY, -1.0], max(col(0))), (-1f64).to_bits());
    assert_eq!(bits(&[f64::NEG_INFINITY], max(col(0))), f64::NEG_INFINITY.to_bits());
    assert_eq!(bits(&[1e100, 1.0, -1e100], sum(col(0))), 1f64.to_bits());
    assert_eq!(bits(&[0.1; 10], sum(col(0))), 1f64.to_bits());
    // Equal aggregates share one accumulator, which must serve them both.
    let twice = scan("t", &[0]).aggregate(vec![], vec![sum(col(0)), agg("again", AggFunc::Sum, Some(col(0)))]);
    assert_eq!(run(&db(&[Float64], &[vec![f(2.5)]]), twice).unwrap(), [f(2.5), f(2.5)]);
    assert_eq!(bits(&[f64::MAX, f64::MAX, f64::MIN], sum(col(0))), f64::MAX.to_bits());
    assert_eq!(bits(&[5e-324, 5e-324, f64::MIN_POSITIVE], sum(col(0))), (1u64 << 52) + 2);
    // Integer sums overflow only as a whole.
    let ints = |xs: &[i64]| {
        let d = db(&[Int64], &xs.iter().map(|x| vec![i(*x)]).collect::<Vec<_>>());
        run(&d, scan("t", &[0]).aggregate(vec![], vec![sum(col(0)), min(col(0)), max(col(0))]))
    };
    assert_eq!(ints(&[i64::MAX, 1, -1]).unwrap(), [i(i64::MAX), i(-1), i(i64::MAX)]);
    assert_eq!(ints(&[i64::MIN, i64::MIN, i64::MAX, i64::MAX, 2]).unwrap()[0], i(0));
    assert_eq!(ints(&[i64::MAX, 1]), Err(Error::Overflow));
    assert_eq!(ints(&[i64::MIN, -1]), Err(Error::Overflow));
}

#[test]
fn empty_and_all_null_input() {
    let types = [Int64, Float64, Bool, Utf8];
    for rows in [vec![], vec![vec![NULL; 4]; 70]] {
        let d = coded(&db(&types, &rows));
        let aggs = vec![
            count(), agg("a", AggFunc::Count, Some(col(0))), sum(col(0)), agg("b", AggFunc::Sum, Some(col(1))),
            min(col(0)), agg("c", AggFunc::Min, Some(col(1))), max(col(2)), agg("d", AggFunc::Max, Some(col(3))),
        ];
        let want = [i(rows.len() as i64), i(0), NULL, NULL, NULL, NULL, NULL, NULL];
        let all = || scan("t", &[0, 1, 2, 3]);
        assert_eq!(run(&d, all().aggregate(vec![], aggs.clone())).unwrap(), want);
        for key in [0, 3] {
            let n = all().aggregate(vec![("k", col(key))], aggs.clone());
            let got = try_run(&JitEngine::new(), &d, n, 4).unwrap().0;
            if rows.is_empty() {
                assert!(got.is_empty());
            } else {
                assert_eq!(got, [[vec![NULL], want.to_vec()].concat()]);
            }
        }
    }
}

#[test]
fn text_as_codes() {
    let texts = ["b", "", "d", "b"];
    let mut rows: Vec<_> = texts.iter().map(|t| vec![s(t)]).collect();
    rows.push(vec![NULL]);
    let (plain, d) = (db(&[Utf8], &rows), coded(&db(&[Utf8], &rows)));
    let engine = JitEngine::new();
    for lit in ["", "a", "b", "c", "d", "e"] {
        for &op in CmpOp::ALL {
            let n = texts.iter().filter(|t| op.matches((**t).cmp(lit))).count() as i64;
            for e in [cmp(op, col(0), text(lit)), cmp(op.flip(), text(lit), col(0))] {
                let n_plan = scan("t", &[0]).filter(e.clone()).aggregate(vec![], vec![count()]);
                assert_eq!(try_run(&engine, &d, n_plan.clone(), 1).unwrap().0, [[i(n)]]);
                let v = validate(n_plan.into_plan(&plain), &plain).unwrap();
                let got = engine.execute(&v, &plain, JitOptions::default()).unwrap();
                assert!(matches!(got, JitOutcome::Unsupported(_)));
            }
        }
    }
    let got = run(&d, scan("t", &[0]).aggregate(vec![], vec![min(col(0)), max(col(0)), max_text("x")]));
    assert_eq!(got.unwrap(), [s(""), s("d"), s("x")]);
    // IS NULL and COUNT need no dictionary.
    let nulls = scan("t", &[0]).filter(not(is_null(col(0))));
    let nulls = nulls.aggregate(vec![], vec![count(), agg("m", AggFunc::Count, Some(col(0)))]);
    assert_eq!(run(&plain, nulls).unwrap(), [i(4), i(4)]);
    let mut groups = try_run(&engine, &d, scan("t", &[0]).aggregate(vec![("k", col(0))], vec![count()]), 1).unwrap().0;
    groups.sort_by(|a, b| a[0].semantic_cmp(&b[0]));
    assert_eq!(groups, [[s(""), i(1)], [s("b"), i(2)], [s("d"), i(1)], [NULL, i(1)]]);
}

fn max_text(t: &str) -> Aggregate { agg("lit", AggFunc::Max, Some(text(t))) }

#[test]
fn groups_at_the_ends_of_the_integer_range() {
    for base in [i64::MIN, i64::MAX - 3, -2] {
        let rows: Vec<_> = (0..200).map(|r| vec![if r % 5 == 4 { NULL } else { i(base + r % 5) }, f(0.1)]).collect();
        let d = db(&[Int64, Float64], &rows);
        let n = scan("t", &[0, 1]).aggregate(vec![("k", col(0))], vec![count(), sum(col(1)), max(col(0))]);
        let mut got = try_run(&JitEngine::new(), &d, n, 1).unwrap().0;
        got.sort_by(|a, b| a[0].semantic_cmp(&b[0]));
        let mut want: Vec<_> = (0..4).map(|k| vec![i(base + k), i(40), f(4.0), i(base + k)]).collect();
        want.push(vec![NULL, i(40), f(4.0), NULL]);
        assert_eq!(got, want);
    }
}

/// Zones are skipped, but never one in which the predicate itself can fail.
#[test]
fn pruning_does_not_hide_errors() {
    let n = 3 * ZONE_ROWS as i64 + 5;
    let d = db(&[Int64], &(0..n).map(|r| vec![i(r)]).collect::<Vec<_>>());
    let below = || cmp(CmpOp::Lt, col(0), int(10));
    let zero = |at: i64| arith(ArithOp::Div, int(1), arith(ArithOp::Sub, col(0), int(at)));
    let engine = JitEngine::new();
    for threads in [1, 3] {
        let run = |n: Node| try_run(&engine, &d, n.aggregate(vec![], vec![count(), sum(col(0))]), threads).map(|r| r.0);
        let t = || scan("t", &[0]);
        assert_eq!(run(t().filter(below())).unwrap(), [[i(10), i(45)]]);
        assert_eq!(run(t().filter(cmp(CmpOp::Le, int(n - 2), col(0)))).unwrap(), [[i(2), i(2 * n - 3)]]);
        assert_eq!(run(t().filter(cmp(CmpOp::Eq, col(0), int(-1)))).unwrap(), [[i(0), NULL]]);
        // The error sits in the last zone, which `below` alone would exclude.
        let failing = || not(is_null(zero(n - 1)));
        assert_eq!(run(t().filter(and(below(), failing()))), Err(Error::DivisionByZero));
        assert_eq!(run(t().filter(failing()).filter(below())), Err(Error::DivisionByZero));
        let early = t().project(vec![("x", col(0)), ("y", zero(n - 1))]).filter(below());
        assert_eq!(run(early), Err(Error::DivisionByZero));
        assert_eq!(run(t().filter(below()).filter(failing())).unwrap(), [[i(10), i(45)]]);
    }
}

/// One plan, one schema, but tables that differ in everything a kernel might
/// have baked in. Each step checks the rows and whether the kernel was reused.
#[test]
fn replaced_tables_never_meet_a_stale_kernel() {
    let engine = JitEngine::new();
    let fields = || vec![Field::new("x", Int64, true), Field::new("t", Utf8, true)];
    let n = || scan("t", &[0, 1])
        .filter(cmp(CmpOp::Le, col(1), text("m")))
        .aggregate(vec![], vec![sum(col(0)), max(col(1))]);
    let mut d = Database::default();
    let mut set = |rows: &[Vec<Value>]| {
        let t = Table::from_rows(fields(), rows).unwrap();
        let cols = [t.columns()[0].clone(), t.columns()[1].dictionary_encode(99).unwrap()];
        d.insert("t", Table::new(Schema::new(fields()), cols.into()).unwrap());
        let (rows, stats) = try_run(&engine, &d, n(), 1).unwrap();
        (rows[0].clone(), stats.cache_hit)
    };
    assert_eq!(set(&[vec![i(1), s("a")], vec![i(2), s("z")]]), (vec![i(1), s("a")], false));
    // Other rows and another dictionary: the kernel holds, its parameters change.
    let more = [vec![i(1), s("b")], vec![i(2), s("c")], vec![i(4), s("m")], vec![i(8), s("n")]];
    assert_eq!(set(&more), (vec![i(7), s("m")], true));
    // A validity bitmap appears in either column, then goes away.
    assert_eq!(set(&[vec![NULL, s("a")], vec![i(2), s("b")]]), (vec![i(2), s("b")], false));
    assert_eq!(set(&[vec![i(1), NULL], vec![i(2), s("b")]]), (vec![i(2), s("b")], false));
    assert_eq!(set(&[vec![i(1), s("a")]]), (vec![i(1), s("a")], true));
    // Same schema, plain text: must be refused, not run on codes that are gone.
    d.insert("t", Table::from_rows(fields(), &more).unwrap());
    let v = validate(n().into_plan(&d), &d).unwrap();
    assert!(matches!(engine.execute(&v, &d, JitOptions::default()), Ok(JitOutcome::Unsupported(_))));
    // A plain and an encoded column are different programs even when both work.
    let count = scan("t", &[1]).filter(is_null(col(0))).aggregate(vec![], vec![count()]);
    for table in [d.table("t").unwrap().clone(), coded(&d).table("t").unwrap().clone()] {
        d.insert("t", table);
        assert!(!try_run(&engine, &d, count.clone(), 1).unwrap().1.cache_hit);
    }
    // A changed schema invalidates the plan itself.
    d.insert("t", Table::new(Schema::new(vec![Field::new("x", Bool, true)]),
        vec![Column::from_values(Bool, [NULL]).unwrap()]).unwrap());
    assert!(matches!(engine.execute(&v, &d, JitOptions::default()), Err(Error::Validation(_))));
}

#[test]
fn literals_are_parameters_and_the_cache_is_bounded() {
    let d = db(&[Int64], &(0..100).map(|r| vec![i(r)]).collect::<Vec<_>>());
    let engine = JitEngine::with_capacity(2);
    let below = |x: i64| scan("t", &[0]).filter(cmp(CmpOp::Lt, col(0), int(x))).aggregate(vec![], vec![count()]);
    for x in [10, 20, 0, 1000] {
        let (rows, stats) = try_run(&engine, &d, below(x), 1).unwrap();
        assert_eq!((rows[0][0].clone(), stats.cache_hit), (i(x.min(100)), x != 10));
    }
    // A literal that is NaN compiles differently, and must not share a kernel.
    let fl = db(&[Float64], &[vec![f(1.0)], vec![f(f64::NAN)]]);
    let le = |x: f64| scan("t", &[0]).filter(cmp(CmpOp::Le, col(0), float(x))).aggregate(vec![], vec![count()]);
    for (x, want) in [(1.0, 1), (f64::NAN, 2), (0.0, 0)] {
        assert_eq!(try_run(&engine, &fl, le(x), 1).unwrap().0, [[i(want)]]);
        assert!(engine.cached_kernels() <= 2);
    }
    let evicted = try_run(&engine, &d, below(5), 1).unwrap();
    assert_eq!((evicted.0, evicted.1.cache_hit), (vec![vec![i(5)]], false));
}

/// Many threads, more programs than the cache holds: kernels are compiled,
/// evicted and freed while others run.
#[test]
fn one_engine_under_concurrent_use() {
    let rows: Vec<_> = (0..70_000).map(|r| vec![i(r % 1000), f(0.1)]).collect();
    let d = db(&[Int64, Float64], &rows);
    let engine = JitEngine::with_capacity(3);
    let plan = |shape: usize, x: i64| {
        let p = (0..shape).fold(col(0), |e, _| arith(ArithOp::Add, e, int(1)));
        scan("t", &[0, 1]).filter(cmp(CmpOp::Lt, p, int(x + shape as i64)))
            .aggregate(vec![], vec![count(), sum(col(1))])
    };
    std::thread::scope(|s| {
        for t in 0..8 {
            let (engine, d) = (&engine, &d);
            s.spawn(move || for k in 0..60 {
                let (shape, x) = ((t + k) % 7, (k as i64 * 37) % 1000);
                let got = try_run(engine, d, plan(shape, x), 1 + k % 3).unwrap().0;
                assert_eq!(got, [[i(x * 70), if x == 0 { NULL } else { f((x * 7) as f64) }]]);
            });
        }
    });
    assert!(engine.cached_kernels() <= 3);
}

/// Close to the size limit: many live values, spills and a large stack frame.
#[test]
fn large_programs() {
    let rows: Vec<_> = (0..100).map(|r| vec![i(r), f(r as f64)]).collect();
    let d = db(&[Int64, Float64], &rows);
    let term = |k: i64| arith(ArithOp::Mul, col(1), arith(ArithOp::Add, float(k as f64), to_f64(col(0))));
    let aggs: Vec<_> = (0..60).map(|k| agg(&format!("a{k}"), AggFunc::Sum, Some(term(k)))).chain(
        (0..400).map(|k| agg(&format!("b{k}"), AggFunc::Max, Some(arith(ArithOp::Sub, int(k), col(0)))))).collect();
    let want: Vec<_> = (0..60).map(|k| f((4950 * k + 328_350) as f64)).chain((0..400).map(i)).collect();
    assert_eq!(run(&d, scan("t", &[0, 1]).aggregate(vec![], aggs)).unwrap(), want);
}

#[test]
fn unsupported_shapes_are_reported() {
    let d = db(&[Int64, Utf8], &[vec![i(0), s("a")], vec![i(1 << 40), s("b")]]);
    let t = || scan("t", &[0, 1]);
    let engine = JitEngine::new();
    let deep = |n: i64, from: i64| (0..n).fold(col(0), |e, k| arith(ArithOp::Add, e, int(from + k)));
    let wide = (0..60).map(|k| agg(&format!("a{k}"), AggFunc::Sum, Some(deep(40, 100 * k))));
    for n in [
        t(), t().aggregate(vec![], vec![count()]).project(vec![("x", col(0))]),
        t().join(t().project(vec![("a", col(0)), ("b", col(1))]), &[(0, 0)]).aggregate(vec![], vec![count()]),
        t().aggregate(vec![("k", col(0))], vec![count()]), t().aggregate(vec![("k", col(1))], vec![count()]),
        t().aggregate(vec![("k", deep(1, 0))], vec![count()]), t().aggregate(vec![], vec![max(col(1))]),
        t().filter(cmp(CmpOp::Eq, col(1), col(1))).aggregate(vec![], vec![count()]),
        t().aggregate(vec![], wide.collect()),
    ] {
        let Ok(v) = validate(n.clone().into_plan(&d), &d) else { continue };
        assert!(matches!(engine.execute(&v, &d, JitOptions::default()), Ok(JitOutcome::Unsupported(_))), "{n:?}");
    }
}

#[test]
fn narrow_numbers_of_every_width_and_base() {
    // Base 0 and others, in one to four bytes, each with and without NULLs.
    let ranges = [(0, 200), (-50, 60), (0, 60_000), (1 << 40, (1 << 40) + 5_000), (-3, 4_000_000_000), (i64::MIN, i64::MIN + 9)];
    for (lo, hi) in ranges {
        for null in [false, true] {
            let value = |r: i64| if null && r % 7 == 0 { NULL } else { i(lo + (hi - lo) / 100 * r + (r == 100) as i64 * ((hi - lo) % 100)) };
            let as_float = |v: Value| match v { Value::Int64(x) => f(x as f64 / 100.0), v => v };
            let rows: Vec<_> = (0..=100).map(|r| vec![value(r), as_float(value(r))]).collect();
            let plain = db(&[Int64, Float64], &rows);
            let narrow = coded(&plain);
            let forms: Vec<_> = narrow.table("t").unwrap().columns().iter().map(|c| c.widen().is_some()).collect();
            // From here on 0, the value of a NULL's slot, is too far away, or the floats have no exact cents.
            let far = lo > 1 << 32 || lo < -(1 << 32);
            assert_eq!(forms[0], !(null && far), "{lo} {null}");
            assert_eq!(forms[1], !(null && far) && lo != i64::MIN, "{lo} {null}");
            let mid = lo + (hi - lo) / 2;
            let plans = [
                scan("t", &[0, 1]).filter(cmp(CmpOp::Ge, col(0), int(mid)))
                    .aggregate(vec![], vec![min(col(0)), max(col(0)), count(), sum(col(1))]),
                scan("t", &[0, 1]).filter(cmp(CmpOp::Lt, col(1), float(mid as f64 / 100.0)))
                    .aggregate(vec![], vec![min(col(1)), max(col(1)), count(), sum(to_f64(col(0)))]),
            ];
            for p in plans {
                let want = run(&plain, p.clone()).unwrap();
                assert_eq!(run(&narrow, p), Ok(want), "{lo} {null}");
            }
        }
    }
}
