//! Joins that sort out rows by sets of keys (`vectorized/keyset.rs`) must return what the
//! reference interpreter does. Set JSSDB_SEED and JSSDB_CASES to explore further.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};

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
        let (probes, builds) = (r.pick(&[3_000, 3_000, 700, 0]), r.pick(&[300, 300, 20, 1, 0, 2_500]));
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
        if r.below(3) == 0 {
            let more = scan("u", &[0, 2]).project(vec![("k2", col(0)), ("v2", col(1))]);
            p = p.join_as(r.pick(&[JoinKind::Semi, JoinKind::Anti]), more, &[(r.below(2), 0)], None);
        }
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default()).unwrap();
        found += u64::from(!want.rows.is_empty());
        let mut narrow = db.clone();
        narrow.narrow_numbers();
        for (threads, batch, db) in [(1, 64, &db), (4, 64, &narrow), (1, 2048, &narrow)] {
            let o = VectorOptions::default().with_threads(threads).with_batch(batch);
            for o in [o, o.with_spill(1_000)] {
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
    assert!(found * 4 > cases, "{found} of {cases} have rows");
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
