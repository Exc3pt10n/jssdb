//! Random plans of the supported shape over edge-case-heavy data, against the
//! reference interpreter. JSSDB_SEED and JSSDB_CASES explore further.
mod common;

use common::*;
use jssdb_jqir::{build::*, *};
use jssdb_types::{DataType, Value};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    fn chance(&mut self, pct: usize) -> bool { self.below(100) < pct }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T { xs[self.below(xs.len())] }
}

const TYPES: [DataType; 4] = [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8];

fn value(r: &mut Rng, t: DataType, tame: bool) -> Value {
    match t {
        DataType::Bool => Value::Bool(r.chance(50)),
        DataType::Int64 if tame || r.chance(60) => Value::Int64(r.below(9) as i64 - 3),
        DataType::Int64 if r.chance(50) => Value::Int64(r.next() as i64 >> r.below(64)),
        DataType::Int64 => Value::Int64(r.pick(&[i64::MIN, i64::MAX, i64::MAX - 1, 1 << 53, -(1 << 40)])),
        DataType::Float64 if tame || r.chance(40) => Value::Float64(r.below(9) as f64 / 4.0 - 1.0),
        DataType::Float64 if r.chance(50) => Value::Float64(f64::from_bits(r.next())),
        DataType::Float64 => Value::Float64(r.pick(&[
            f64::NAN, -f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY,
            f64::MAX, f64::MIN, 5e-324, -5e-324, 0.1, 1e100, -1e100, 1e16,
        ])),
        DataType::Utf8 => Value::Utf8(r.pick(&["", "a", "ab", "b", "Z", "é", "日本", "\u{0}"]).into()),
    }
}

fn operand(r: &mut Rng, types: &[DataType], t: DataType, literal: bool) -> Expr {
    let cols: Vec<usize> = (0..types.len()).filter(|i| types[*i] == t).collect();
    if !literal && !cols.is_empty() && r.chance(90) {
        return col(r.pick(&cols));
    }
    if r.chance(5) { return null(t); }
    let tame = r.chance(60);
    Expr::Literal(t, value(r, t, tame))
}

fn predicate(r: &mut Rng, types: &[DataType], depth: usize) -> Expr {
    if depth > 0 && r.chance(75) {
        let d = depth - 1;
        return match r.below(6) {
            0 | 1 => and(predicate(r, types, d), predicate(r, types, d)),
            2 | 3 => or(predicate(r, types, d), predicate(r, types, d)),
            4 => not(predicate(r, types, d)),
            _ => is_null(predicate(r, types, d)),
        };
    }
    let t = r.pick(types);
    match r.below(10) {
        0 => is_null(operand(r, types, t, false)),
        1 => operand(r, types, DataType::Bool, false),
        2 if depth > 0 => cmp(r.pick(CmpOp::ALL), predicate(r, types, 0), predicate(r, types, 0)),
        k => {
            // Two text columns cannot be compared, so one side is a literal there.
            let a = operand(r, types, t, false);
            let b = operand(r, types, t, t == DataType::Utf8 || k < 7);
            if r.chance(50) { cmp(r.pick(CmpOp::ALL), a, b) } else { cmp(r.pick(CmpOp::ALL), b, a) }
        }
    }
}

fn aggregates(r: &mut Rng, types: &[DataType]) -> Vec<Aggregate> {
    (0..1 + r.below(4))
        .map(|i| {
            let c = r.below(types.len());
            let (f, x) = match (r.below(6), types[c]) {
                (0, _) => (AggFunc::Count, None),
                (1, _) => (AggFunc::Count, Some(predicate(r, types, 1))),
                (2 | 3, DataType::Int64 | DataType::Float64) => (AggFunc::Sum, Some(col(c))),
                (4 | 5, t) if t != DataType::Bool => (r.pick(&[AggFunc::Min, AggFunc::Max]), Some(col(c))),
                _ => (AggFunc::Count, Some(col(c))),
            };
            agg(&format!("a{i}"), f, x)
        })
        .collect()
}

fn run(seed: u64, cases: usize, sizes: impl Fn(&mut Rng) -> usize) {
    let Some(e) = engine(SMALL) else { return };
    let seed = std::env::var("JSSDB_SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(seed);
    let cases = std::env::var("JSSDB_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(cases);
    let mut unsupported = 0;
    for case in 0..cases {
        let r = &mut Rng(seed.wrapping_mul(1_000_003).wrapping_add(case as u64));
        let types: Vec<DataType> = (0..1 + r.below(5)).map(|_| r.pick(&TYPES)).collect();
        let (n, nulls) = (sizes(r), r.pick(&[0, 0, 20, 100]));
        let tame = r.chance(50);
        let columns = types.iter().map(|t| {
            let v = (0..n).map(|_| if r.chance(nulls) { Value::Null } else { value(r, *t, tame) });
            (*t, v.collect())
        });
        let db = db(columns.collect());
        // The scan may reorder and repeat nothing, but it need not read everything.
        let mut order: Vec<usize> = (0..types.len()).collect();
        order.rotate_left(r.below(types.len()));
        let types: Vec<DataType> = order.iter().map(|c| types[*c]).collect();
        for _ in 0..3 {
            let mut node = scan("t", &order);
            for _ in 0..r.below(3) {
                let depth = r.below(4);
                node = node.filter(predicate(r, &types, depth));
            }
            let groupable: Vec<usize> = (0..types.len()).filter(|c| types[*c] != DataType::Float64).collect();
            let mut keys = Vec::new();
            for name in ["k", "l"].iter().take(r.pick(&[0, 0, 1, 1, 2])) {
                if !groupable.is_empty() { keys.push((*name, col(r.pick(&groupable)))); }
            }
            let p = plan(node.aggregate(keys, aggregates(r, &types)), &db);
            if let Err(why) = check(&e, &p, &db) {
                assert!(why.contains("too many groups") || why.contains("too wide"), "seed {seed} case {case}: {why}");
                unsupported += 1;
            }
        }
    }
    println!("{} plans compared, {unsupported} unsupported", 3 * cases - unsupported);
    assert!(unsupported * 3 < 3 * cases || cases < 20, "{unsupported} unsupported");
}

#[test]
fn small_tables_1() { run(1, 150, |r| r.below(400)) }
#[test]
fn small_tables_2() { run(2, 150, |r| r.below(400)) }
#[test]
fn small_tables_3() { run(3, 150, |r| r.pick(&[0, 1, 64, 256, 1000])) }
#[test]
fn tables_of_several_chunks_1() { run(4, 12, |r| 65_000 + r.below(80_000)) }
#[test]
fn tables_of_several_chunks_2() { run(5, 12, |r| 65_000 + r.below(80_000)) }
