//! Joins that sort out rows by sets of keys (`vectorized/keyset.rs`) must return what the
//! reference interpreter does. Set JSSDB_SEED and JSSDB_CASES to explore further.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Error, Field, Value};

/// SplitMix64.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T { xs[self.below(xs.len())] }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// Rows of two integer keys and the number of the row.
fn side(r: &mut Rng, name: &str, rows: usize, key: impl Fn(&mut Rng) -> i64, nulls: usize) -> Table {
    let row = |i| {
        let mut cell = |k| if r.below(100) < nulls { Value::Null } else { Value::Int64(k) };
        vec![cell(0), cell(0), Value::Int64(i as i64 % 50)]
    };
    let mut rows: Vec<Vec<Value>> = (0..rows).map(row).collect();
    for cell in rows.iter_mut().flat_map(|row| &mut row[..2]).filter(|c| !c.is_null()) {
        *cell = Value::Int64(key(r));
    }
    let field = |c, null| Field::new(format!("{name}{c}"), DataType::Int64, null);
    Table::from_rows(vec![field("a", nulls > 0), field("b", nulls > 0), field("v", false)], &rows).unwrap()
}

fn run(part: u64) {
    let mut found = 0;
    let cases = env("JSSDB_CASES", 60);
    for case in 0..cases {
        let mut r = Rng(env("JSSDB_SEED", 1) << 40 | part << 32 | case);
        // Few or many of the integers between the first and the last key occur. They may be at both ends of i64.
        let range = r.pick(&[1usize, 63, 64, 65, 500, 5_000, 40_000, 1 << 40]);
        let from = r.pick(&[0, 1, -777, i64::MIN, i64::MAX - range as i64 + 1, i64::MAX - range as i64 - 3_000, 1 << 50]);
        // Some probes lie outside of the range of the other side.
        let wide = range + r.pick(&[0, 0, 100, 3_000]);
        // One key for all rows would make millions of pairs.
        let (few, more) = if range == 1 { (100, 90) } else { (3_000, 2_500) };
        let (probes, builds) = (r.pick(&[few, few, 700, 0]), r.pick(&[300, 300, 20, 1, 0, more]));
        let nulls = [r.pick(&[0, 0, 10, 10, 100]), r.pick(&[0, 0, 10, 10, 100])];
        let mut db = Database::default();
        db.insert("t", side(&mut r, "t", probes, |r| from.saturating_add(r.below(wide) as i64), nulls[0]));
        db.insert("u", side(&mut r, "u", builds, |r| from + r.below(range) as i64, nulls[1]));
        // The state after DELETE and UPDATE.
        for name in ["t", "u"] {
            if r.below(3) == 0 && db.table(name).unwrap().rows() > 200 {
                let added = side(&mut r, name, 70, |r| from + r.below(range) as i64, 0);
                let fields = db.table(name).unwrap().schema().fields.clone();
                let rows: Vec<Vec<Value>> = (0..70).map(|i| added.columns().iter().map(|c| c.get(i)).collect()).collect();
                db.replace_rows(name, &[3..40, 64..129], &Table::from_rows(fields, &rows).unwrap()).unwrap();
            }
        }
        let some = |n: Node, r: &mut Rng| if r.below(2) == 0 { n.filter(cmp(CmpOp::Lt, col(2), int(r.pick(&[2, 25])))) } else { n };
        let (left, right) = (some(scan("t", &[0, 1, 2]), &mut r), some(scan("u", &[0, 1, 2]), &mut r));
        let kind = r.pick(JoinKind::ALL);
        let on: &[(usize, usize)] = r.pick(&[&[(0, 0)][..], &[(0, 0)], &[(1, 0)], &[(0, 0), (1, 1)], &[(0, 1), (2, 2)]]);
        let condition = (kind != JoinKind::Inner && r.below(3) == 0).then(|| cmp(CmpOp::Ne, col(2), col(5)));
        // The small table is on either side.
        let (left, right) = if r.below(4) == 0 { (right, left) } else { (left, right) };
        let mut p = left.join_as(kind, right, on, condition);
        // The columns stand elsewhere, and filters before the join, which another one may overtake.
        if r.below(3) == 0 {
            let back = if matches!(kind, JoinKind::Semi | JoinKind::Anti) { 0 } else { 3 };
            p = p.project(vec![("x", col(1)), ("y", col(0)), ("z", col(2 + back))]);
            // The sum may be too large for an integer.
            let sum = || arith(ArithOp::Add, col(0), col(1));
            let fails = r.below(4) == 0;
            p = p.filter(if fails { cmp(CmpOp::Ne, sum(), int(5)) } else { cmp(CmpOp::Ne, col(2), int(7)) });
            let more = scan("u", &[0, 1]).filter(cmp(CmpOp::Lt, col(0), int(from.saturating_add(range as i64 / 9))));
            p = p.join(more.project(vec![("k3", col(0)), ("v3", col(1))]), &[(r.below(2), 0)]);
        }
        if r.below(3) == 0 {
            let more = scan("u", &[0, 2]).project(vec![("k2", col(0)), ("v2", col(1))]);
            p = p.join_as(r.pick(&[JoinKind::Semi, JoinKind::Anti]), more, &[(r.below(2), 0)], None);
        }
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = match execute(&v, &db, Backend::Reference, Limits::default()) {
            Ok(want) => want,
            Err(e) => {
                assert!(matches!(e, Error::Overflow), "{e}");
                let got = execute(&v, &db, Backend::Vectorized(VectorOptions::default().with_batch(64)), Limits::default());
                assert!(matches!(got, Err(Error::Overflow)), "case {case} of {part}\n{}", print(v.plan()));
                continue;
            }
        };
        found += u64::from(!want.rows.is_empty());
        let mut narrow = db.clone();
        narrow.narrow_numbers();
        for (threads, batch, db) in [(1, 64, &db), (4, 64, &narrow), (1, 2048, &narrow)] {
            let o = VectorOptions::default().with_threads(threads).with_batch(batch);
            let portable = VectorOptions::portable().with_threads(threads).with_batch(batch);
            for o in [o, portable, o.with_spill(1_000)] {
                let got = execute(&v, db, Backend::Vectorized(o), Limits::default()).unwrap();
                assert!(want.same_as(&got), "case {case} of {part}: {o:?}, range {range} from {from}\n{}", print(v.plan()));
            }
        }
        // Too little memory for a set or for the join must not change the result.
        for bytes in [1_000, 20_000, 100_000, 400_000] {
            let o = VectorOptions::default().with_threads(2).with_batch(64);
            if let Ok(got) = execute(&v, &db, Backend::Vectorized(o), Limits { max_bytes: bytes }) {
                assert!(want.same_as(&got), "case {case} of {part} with {bytes} bytes\n{}", print(v.plan()));
            }
        }
    }
    assert!(found * 8 > cases, "{found} of {cases} have rows");
}

#[test] fn joins_match_reference_0() { run(0) }
#[test] fn joins_match_reference_1() { run(1) }
#[test] fn joins_match_reference_2() { run(2) }
#[test] fn joins_match_reference_3() { run(3) }

/// More rows, so that workers fill a set together and several batches go without it after a pause.
#[test]
fn workers_fill_a_set_together() {
    let mut r = Rng(7);
    for (gap, reach) in [(1, 300_000), (3, 200_000), (40, 200_000)] {
        let mut db = Database::default();
        // The first half of the probes finds partners, the second rarely does.
        let key = |i: usize, r: &mut Rng| if i < 200_000 { i % 100_000 * gap } else { r.below(reach * gap) };
        let rows: Vec<_> = (0..400_000).map(|i| vec![Value::Int64(key(i, &mut r) as i64), Value::Int64(i as i64)]).collect();
        let fields = |p: &str| vec![Field::new(format!("{p}k"), DataType::Int64, false), Field::new(format!("{p}v"), DataType::Int64, false)];
        db.insert("t", Table::from_rows(fields("t"), &rows).unwrap());
        let keys: Vec<_> = (0..100_000).map(|i| vec![Value::Int64((i * 7_919 % 100_000 * gap) as i64), Value::Int64(i as i64)]).collect();
        db.insert("u", Table::from_rows(fields("u"), &keys).unwrap());
        let hits = rows.iter().filter(|row| matches!(row[0], Value::Int64(k) if k % gap as i64 == 0 && k < 100_000 * gap as i64)).count() as i64;
        for (kind, want) in [(JoinKind::Inner, hits), (JoinKind::Semi, hits), (JoinKind::Anti, 400_000 - hits)] {
            let p = scan("t", &[0, 1]).join_as(kind, scan("u", &[0, 1]).filter(cmp(CmpOp::Ge, col(1), int(0))), &[(0, 0)], None);
            let p = p.aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
            let v = validate(p.into_plan(&db), &db).unwrap();
            for threads in [1, 8] {
                let o = Backend::Vectorized(VectorOptions::default().with_threads(threads));
                assert_eq!(execute(&v, &db, o, Limits::default()).unwrap().rows, [[Value::Int64(want)]], "{kind:?}, gap {gap}, {threads} threads");
            }
        }
    }
}

fn pairs(name: &str, rows: impl Iterator<Item = (i64, i64)>) -> Table {
    let field = |c| Field::new(format!("{name}{c}"), DataType::Int64, false);
    let rows: Vec<_> = rows.map(|(k, v)| vec![Value::Int64(k), Value::Int64(v)]).collect();
    Table::from_rows(vec![field("k"), field("v")], &rows).unwrap()
}

/// The first and the last key that a set has room for, looked up in columns of each width.
#[test]
fn keys_at_the_ends_of_a_set_are_found() {
    for (base, wide) in [(0, 200), (-9, 200), (70_000, 40_000), (1 << 40, 100_000), (i64::MIN, 200), (i64::MAX - 199, 200)] {
        for (from, keys) in [(0, 64), (1, 64), (wide - 64, 64), (wide - 130, 128), (0, wide), (40, 1)] {
            let mut db = Database::default();
            let rows = (2 * wide).max(10_000) / wide * wide;
            // The last rows do not fill a word.
            db.insert("t", pairs("t", (0..rows).map(|i| (base + i * 7 % wide, i)).chain((0..3).map(|i| (base + (from + keys - 1), i)))));
            db.insert("u", pairs("u", (0..keys).map(|i| (base + from + i, i))));
            db.narrow_numbers();
            let count = |v: &ValidatedPlan, o| execute(v, &db, Backend::Vectorized(o), Limits::default()).unwrap().rows;
            for (kind, want) in [(JoinKind::Semi, keys * (rows / wide) + 3), (JoinKind::Inner, keys * (rows / wide) + 3), (JoinKind::Anti, (wide - keys) * (rows / wide))] {
                let p = scan("t", &[0, 1]).join_as(kind, scan("u", &[0, 1]), &[(0, 0)], None);
                let v = validate(p.aggregate(vec![], vec![agg("n", AggFunc::Count, None)]).into_plan(&db), &db).unwrap();
                let want = [[Value::Int64(want)]];
                for o in [VectorOptions::default(), VectorOptions::portable()] {
                    assert_eq!(count(&v, o), want, "{kind:?}, {keys} keys from {from} of {wide} from {base}, {o:?}");
                }
            }
        }
    }
}

/// An error in a row without a partner is still one, if the filter that finds it stands before the join.
#[test]
fn a_set_does_not_hide_errors() {
    let mut db = Database::default();
    db.insert("t", pairs("t", (0..100_000).map(|i| (i, if i == 99_999 { i64::MAX } else { i }))));
    db.insert("u", pairs("u", (0..1_000).map(|i| (i * 20, i))));
    let sum = || arith(ArithOp::Add, col(1), int(1));
    let filtered = |fails: bool| {
        let t = scan("t", &[0, 1]);
        if fails { t.filter(cmp(CmpOp::Ne, sum(), int(5))) } else { t.filter(cmp(CmpOp::Ne, col(1), int(5))) }
    };
    for kind in [JoinKind::Inner, JoinKind::Semi] {
        for (left, fails) in [(filtered(true), true), (scan("t", &[0, 1]).project(vec![("k", col(0)), ("s", sum())]), true), (filtered(false), false)] {
            let v = validate(left.join_as(kind, scan("u", &[0, 1]), &[(0, 0)], None).into_plan(&db), &db).unwrap();
            for threads in [1, 4] {
                let got = execute(&v, &db, Backend::Vectorized(VectorOptions::default().with_threads(threads)), Limits::default());
                if fails {
                    assert!(matches!(got, Err(Error::Overflow)), "{kind:?}");
                } else {
                    assert_eq!(got.unwrap().rows.len(), 1_000);
                }
            }
        }
    }
}
