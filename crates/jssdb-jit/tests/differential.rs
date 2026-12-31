//! Random plans of the supported shape over edge-case-heavy data. Whatever the JIT
//! executes must give the reference interpreter's rows, or fail when it fails.
//! Set JSSDB_SEED / JSSDB_CASES to explore further.

use jssdb_execution::{Backend, Limits, QueryResult, execute};
use jssdb_jit::{JitEngine, JitOptions, JitOutcome};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Error, Field, Schema, Value};
use std::collections::BTreeMap;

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
        DataType::Int64 if tame || r.chance(80) => Value::Int64(r.below(9) as i64 - 3),
        DataType::Int64 => Value::Int64(r.pick(&[i64::MIN, i64::MAX, i64::MAX - 1, 1 << 53, -(1 << 40)])),
        DataType::Float64 if tame || r.chance(60) => Value::Float64(r.below(9) as f64 / 4.0 - 1.0),
        DataType::Float64 => Value::Float64(r.pick(&[
            f64::NAN, -f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY,
            f64::MAX, f64::MIN, 5e-324, 0.1, 1e100, -1e100, 1e16,
        ])),
        DataType::Utf8 => Value::Utf8(r.pick(&["", "a", "ab", "b", "Z", "é", "日本", "\u{0}"]).into()),
    }
}

fn table(r: &mut Rng, rows: usize) -> Table {
    let fields: Vec<_> = (0..1 + r.below(6))
        .map(|i| Field::new(format!("t{i}"), r.pick(&TYPES), r.chance(60)))
        .collect();
    let tame = r.chance(60);
    // Runs of similar rows, so that zone maps can exclude something.
    let mut offset = 0;
    let rows: Vec<Vec<Value>> = (0..rows)
        .map(|i| {
            if i % 65_536 == 0 { offset = r.below(3) as i64 * 100; }
            fields.iter().map(|f| {
                if f.nullable && r.chance(20) { return Value::Null }
                match value(r, f.ty, tame) {
                    Value::Int64(x) => Value::Int64(x.saturating_add(offset)),
                    v => v,
                }
            }).collect()
        })
        .collect();
    Table::from_rows(fields, &rows).unwrap()
}

/// Now and then a literal of the nasty kind, too.
fn literal(r: &mut Rng, t: DataType) -> Expr {
    if r.chance(8) { return null(t); }
    let tame = r.chance(80);
    Expr::Literal(t, value(r, t, tame))
}

fn expr(r: &mut Rng, s: &Schema, t: DataType, depth: usize) -> Expr {
    let cols: Vec<usize> = (0..s.fields.len()).filter(|i| s.fields[*i].ty == t).collect();
    if depth == 0 || r.chance(20) {
        if !cols.is_empty() && r.chance(80) { return col(r.pick(&cols)); }
        return literal(r, t);
    }
    let d = depth - 1;
    match t {
        DataType::Bool => match r.below(7) {
            0 => and(expr(r, s, t, d), expr(r, s, t, d)),
            1 => or(expr(r, s, t, d), expr(r, s, t, d)),
            2 => not(expr(r, s, t, d)),
            3 => { let u = r.pick(&TYPES); is_null(expr(r, s, u, d)) }
            4 => {
                let (a, b) = (expr(r, s, DataType::Utf8, 0), literal(r, DataType::Utf8));
                let op = r.pick(CmpOp::ALL);
                if r.chance(50) { cmp(op, a, b) } else { cmp(op, b, a) }
            }
            _ => { let u = r.pick(&TYPES[..3]); cmp(r.pick(CmpOp::ALL), expr(r, s, u, d), expr(r, s, u, d)) }
        },
        DataType::Float64 if r.chance(20) => to_f64(expr(r, s, DataType::Int64, d)),
        DataType::Int64 | DataType::Float64 => {
            let op = if t == DataType::Int64 && !r.chance(20) {
                r.pick(&[ArithOp::Add, ArithOp::Sub, ArithOp::Mul])
            } else { r.pick(ArithOp::ALL) };
            arith(op, expr(r, s, t, d), expr(r, s, t, d))
        }
        DataType::Utf8 => expr(r, s, t, 0),
    }
}

fn plan(r: &mut Rng, db: &Database) -> Node {
    let schema = |n: &Node| {
        validate(n.clone().into_plan(db), db).expect("generator emits valid plans").output_schema().clone()
    };
    let mut n = scan("t", &(0..db.table("t").unwrap().columns().len()).collect::<Vec<_>>());
    for step in 0..r.below(4) {
        let s = schema(&n);
        n = if r.chance(60) {
            n.filter(expr(r, &s, DataType::Bool, 3))
        } else {
            let exprs = (0..1 + r.below(4)).map(|i| {
                let t = r.pick(&TYPES);
                (format!("p{step}_{i}"), expr(r, &s, t, 2))
            }).collect();
            Node::Project { exprs, input: n.into() }
        };
    }
    let s = schema(&n);
    let keys: Vec<_> = (0..s.fields.len())
        .filter(|i| matches!(s.fields[*i].ty, DataType::Int64 | DataType::Utf8)).collect();
    let keys = if !keys.is_empty() && r.chance(30) { vec![("k", col(r.pick(&keys)))] } else { vec![] };
    let aggs = (0..1 + r.below(4)).map(|i| {
        let func = r.pick(AggFunc::ALL);
        let t = if func == AggFunc::Sum { r.pick(&TYPES[1..3]) } else { r.pick(&TYPES) };
        let star = func == AggFunc::Count && r.chance(50);
        let arg = (!star).then(|| expr(r, &s, t, 2));
        agg(&format!("a{i}"), func, arg)
    }).collect();
    n.aggregate(keys, aggs)
}

fn encoded(db: &Database) -> Database {
    let mut out = Database::default();
    let t = db.table("t").unwrap();
    let cols = t.columns().iter();
    let cols = cols.map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
    out.insert("t", Table::new(t.schema().clone(), cols.collect()).unwrap());
    out
}

fn agree(a: &Result<QueryResult, Error>, b: &Result<QueryResult, Error>) -> bool {
    match (a, b) {
        // Printed as well, because `Value` equality hides the sign of zero.
        (Ok(a), Ok(b)) => a.same_as(b) && {
            let print = |q: &QueryResult| {
                let mut v: Vec<_> = q.rows.iter().map(|r| format!("{r:?}")).collect();
                v.sort();
                v
            };
            print(a) == print(b)
        },
        (Err(a), Err(b)) => {
            let data = |e: &Error| matches!(e, Error::Overflow | Error::DivisionByZero);
            data(a) && data(b)
        }
        _ => false,
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[derive(Default)]
struct Tally {
    runs: usize,
    ok: usize,
    failed: usize,
    unsupported: BTreeMap<String, usize>,
}

fn campaign(name: &str, part: u64, cases: u64, rows: impl Fn(&mut Rng) -> usize, threads: &[usize]) {
    let engine = JitEngine::new();
    let mut tallies = [Tally::default(), Tally::default()];
    for case in 0..cases {
        let id = env("JSSDB_SEED", 1) << 40 | part << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        let n = rows(&mut r);
        db.insert("t", table(&mut r, n));
        let coded = encoded(&db);
        // Several plans per table, since building large tables dominates.
        for _ in 0..4 {
            let p = plan(&mut r, &db).into_plan(&db);
            let v = validate(p.clone(), &db).unwrap();
            let want = execute(&v, &db, Backend::Reference, Limits::default());
            for (db, tally) in [&db, &coded].into_iter().zip(&mut tallies) {
                tally.runs += 1;
                for &threads in threads {
                    let got = match engine.execute(&v, db, JitOptions { threads }) {
                        Ok(JitOutcome::Unsupported(why)) => {
                            assert!(!why.contains("code generation"), "case {id}: {why}\n{}", print(&p));
                            *tally.unsupported.entry(why).or_default() += 1;
                            break;
                        }
                        Ok(JitOutcome::Executed(q, _)) => Ok(q),
                        Err(e) => Err(e),
                    };
                    assert!(agree(&want, &got),
                        "case {id}, {threads} threads\n{}\nwant {want:?}\ngot {got:?}", print(&p));
                    if threads == 1 { if got.is_ok() { tally.ok += 1 } else { tally.failed += 1 } }
                }
            }
        }
    }
    for (label, t) in ["plain text", "dictionary"].into_iter().zip(&tallies) {
        println!("{name}, {label}: {} plans, {} matched rows, {} matched errors, unsupported {:?}",
            t.runs, t.ok, t.failed, t.unsupported);
    }
    let t = &tallies[1];
    assert!(t.ok * 2 > t.runs && t.failed > 0, "the generator must mostly produce supported plans");
}

fn small(part: u64) {
    let rows = |r: &mut Rng| match r.below(10) { 0 => 0, 1 => 64, 2..=6 => r.below(70), _ => r.below(400) };
    campaign(&format!("small {part}"), part, env("JSSDB_CASES", 3_000), rows, &[1]);
}

// Independent parts, so the test runner executes them in parallel.
#[test] fn random_plans_0() { small(0) }
#[test] fn random_plans_1() { small(1) }
#[test] fn random_plans_2() { small(2) }
#[test] fn random_plans_3() { small(3) }

/// Several zones: threads, merging and pruning.
fn large(part: u64) {
    let rows = |r: &mut Rng| 65_536 + r.below(200_000);
    campaign(&format!("large {part}"), part, env("JSSDB_CASES", 3_000) / 150, rows, &[1, 2, 7, 24]);
}
#[test] fn large_tables_0() { large(10) }
#[test] fn large_tables_1() { large(11) }
#[test] fn large_tables_2() { large(12) }
#[test] fn large_tables_3() { large(13) }
