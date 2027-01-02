//! Filters of several parts (`vectorized/filter.rs`) and batches of few rows (`vectorized/compact.rs`) must return
//! what the reference interpreter does, errors included. Set JSSDB_SEED and JSSDB_CASES to explore further.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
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

const WORDS: [&str; 8] = ["", "a", "13", "31-22", "abcdefg", "abcdefgh", "äöü", "31"];

/// Two pairs of integers that are close to each other, a pair of texts, a float and the number of the row.
fn table(r: &mut Rng) -> Table {
    let rows = r.pick(&[0, 1, 64, 700, 5_000, 5_000]);
    let (from, range) = r.pick(&[(0, 3), (100, 200), (-5, 40_000), (1 << 40, 3_000_000), (i64::MIN, 90), (i64::MAX - 89, 90)]);
    let nulls = r.pick(&[0, 0, 10, 60]);
    let row = |i: usize| {
        let mut r = Rng(i as u64 * 31 + range as u64);
        let (a, b) = (from + r.below(range) as i64, from + r.below(range) as i64);
        let (s, t) = (WORDS[r.below(8)], WORDS[r.below(8)]);
        // Many different texts get no dictionary.
        let t = if r.below(2) == 0 { t.to_string() } else { format!("{t}{i}") };
        vec![Value::Int64(a), Value::Int64(b), Value::Utf8(s.into()), Value::Utf8(t), Value::Float64(r.below(9) as f64 / 2.0), Value::Int64(i as i64)]
    };
    let mut rows: Vec<Vec<Value>> = (0..rows).map(row).collect();
    for c in rows.iter_mut().flat_map(|row| &mut row[..5]) {
        if r.below(100) < nulls {
            *c = Value::Null;
        }
    }
    let types = [DataType::Int64, DataType::Int64, DataType::Utf8, DataType::Utf8, DataType::Float64, DataType::Int64];
    let fields = types.iter().enumerate().map(|(i, t)| Field::new(format!("c{i}"), *t, nulls > 0 && i < 5)).collect();
    Table::from_rows(fields, &rows).unwrap()
}

/// One value that occurs in a column, or another.
fn constant(r: &mut Rng, t: &Table, c: usize) -> Expr {
    match t.rows() {
        0 => None,
        n => Some(t.columns()[c].get(r.below(n))).filter(|v| !v.is_null()),
    }
    .map_or_else(|| if c < 2 || c == 5 { int(7) } else { text("13") }, |v| Expr::Literal(t.schema().fields[c].ty, v))
}

fn part(r: &mut Rng, t: &Table) -> Expr {
    let op = r.pick(&[CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge]);
    match r.below(10) {
        0 | 1 => cmp(op, col(r.below(2)), col(r.below(2))),
        2 => cmp(op, col(2), col(3)),
        3 => cmp(op, col(4), float(r.below(9) as f64 / 2.0)),
        4 => cmp(op, col(5), int(r.pick(&[3, 70, 4_990]))),
        // May be too large for an integer.
        5 if r.below(3) == 0 => cmp(op, arith(ArithOp::Add, col(0), col(1)), int(5)),
        5 => is_null(col(r.below(5))),
        _ => {
            let c = r.pick(&[0, 1, 2, 3, 3]);
            let cut = c > 1 && r.below(2) == 0;
            let x = if cut { text_fn(TextFn::Substring { skip: r.below(2) as u64, take: r.below(4) as u64 }, col(c)) } else { col(c) };
            let of = |r: &mut Rng| match cut {
                true => text(r.pick(&["31", "13", "a", "ab", "abc", "ä", "", "bcdefghi"])),
                false => constant(r, t, c),
            };
            (0..1 + r.below(7)).fold(cmp(CmpOp::Eq, x.clone(), of(r)), |e, _| or(e, cmp(CmpOp::Eq, x.clone(), of(r))))
        }
    }
}

fn run(stream: u64) {
    let (mut found, mut failed) = (0, 0);
    let cases = env("JSSDB_CASES", 300);
    for case in 0..cases {
        let mut r = Rng(env("JSSDB_SEED", 1) << 40 | stream << 32 | case);
        let t = table(&mut r);
        let mut predicate = part(&mut r, &t);
        for _ in 0..r.below(3) {
            let more = part(&mut r, &t);
            // Both shapes of a chain.
            predicate = if r.below(3) == 0 { and(more, predicate) } else { and(predicate, more) };
        }
        if r.below(6) == 0 {
            predicate = not(predicate);
        }
        let mut p = scan("t", &[0, 1, 2, 3, 4, 5]).filter(predicate);
        match r.below(3) {
            0 => {}
            // What follows a filter sees smaller batches, with constants among their columns.
            1 => {
                let half = arith(ArithOp::Mul, col(4), float(0.5));
                let (a, b) = (part(&mut r, &t), part(&mut r, &t));
                p = p.project(vec![("a", col(0)), ("b", col(1)), ("s", col(2)), ("t", col(3)), ("h", half), ("n", col(5)), ("one", int(1)), ("x", a)]);
                p = p.filter(b);
            }
            _ => p = p.aggregate(vec![("s", col(2))], vec![agg("n", AggFunc::Count, None), agg("m", AggFunc::Max, Some(col(1)))]),
        }
        let mut db = Database::default();
        db.insert("t", t);
        let t = db.table("t").unwrap();
        let narrow = |c: &Column| c.dictionary_encode(200).or_else(|| c.narrow()).unwrap_or_else(|| c.clone());
        let mut coded = Database::default();
        coded.insert("t", Table::new(t.schema().clone(), t.columns().iter().map(narrow).collect()).unwrap());
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        found += u64::from(want.as_ref().is_ok_and(|w| !w.rows.is_empty()));
        failed += u64::from(want.is_err());
        for (threads, batch, db) in [(1, 64, &coded), (3, 64, &db), (1, 2048, &coded), (1, 2048, &db)] {
            for o in [VectorOptions::default(), VectorOptions::portable()] {
                let o = o.with_threads(threads).with_batch(batch);
                let got = execute(&v, db, Backend::Vectorized(o), Limits::default());
                let same = match (&want, &got) {
                    (Ok(a), Ok(b)) => a.same_as(b),
                    (Err(a), Err(b)) => matches!((a, b), (Error::Overflow, Error::Overflow)),
                    _ => false,
                };
                assert!(same, "case {case} of {stream}: {o:?}, {:?} rows, {:?}\n{}", want.as_ref().map(|w| w.rows.len()), got.map(|w| w.rows.len()), print(v.plan()));
            }
        }
    }
    assert!(found * 5 > cases && failed > 0, "{found} of {cases} have rows, {failed} fail");
}

#[test] fn filters_match_reference_0() { run(0) }
#[test] fn filters_match_reference_1() { run(1) }
#[test] fn filters_match_reference_2() { run(2) }
