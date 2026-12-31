//! JIT against vectorized execution: compile time, cold and warm latency.
//!
//!     cargo run --release -p jssdb-jit --example measure -- [max_rows] [--plain]
//!
//! Takes less than a minute with the default of 10 million rows. All numbers are
//! medians. `--plain` keeps 8 bytes per number. "cold" is the first execution on a new engine, compilation included.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jit::{JitEngine, JitOptions, JitOutcome, JitStats};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::time::{Duration, Instant};

/// Time spent on each number, unless three repetitions take longer.
const BUDGET: Duration = Duration::from_millis(200);

fn database(rows: usize, plain: bool) -> Database {
    let mut state = 42u64;
    let mut below = move |n: u64| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % n
    };
    let mut ints = |name: &str, lo: i64, n: u64| {
        let values = (0..rows).map(|_| Value::Int64(lo + below(n) as i64));
        (Field::new(name, DataType::Int64, false), Column::from_values(DataType::Int64, values).unwrap())
    };
    let mut columns = vec![ints("key", 0, 1000), ints("day", 0, 2557), ints("quantity", 1, 50)];
    let mut floats = |name: &str, lo: u64, n: u64| {
        let values = (0..rows).map(|_| Value::Float64((lo + below(n)) as f64 / 100.0));
        (Field::new(name, DataType::Float64, false), Column::from_values(DataType::Float64, values).unwrap())
    };
    columns.push(floats("price", 90_000, 10_000_000));
    columns.push(floats("discount", 0, 11));
    let (fields, columns) = columns.into_iter().unzip();
    let mut db = Database::default();
    db.insert("t", Table::new(Schema::new(fields), columns).unwrap());
    if !plain {
        db.narrow_numbers();
    }
    db
}

fn queries() -> Vec<(&'static str, Node)> {
    use ArithOp::*;
    let t = || scan("t", &[0, 1, 2, 3, 4]);
    let (key, day, quantity, price, discount) = (|| col(0), || col(1), || col(2), || col(3), || col(4));
    let total = |n: Node, e: Expr| n.aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(e))]);
    let q6 = [
        cmp(CmpOp::Ge, day(), int(731)), cmp(CmpOp::Lt, day(), int(1096)),
        cmp(CmpOp::Ge, discount(), float(0.05)), cmp(CmpOp::Le, discount(), float(0.07)),
        cmp(CmpOp::Lt, quantity(), int(24)),
    ];
    // ((price * 1.1 + 3) * (1 - discount) - price / (discount + 2)) * (quantity * 0.5 + 1)
    let left = arith(Mul, arith(Add, arith(Mul, price(), float(1.1)), float(3.0)), arith(Sub, float(1.0), discount()));
    let right = arith(Div, price(), arith(Add, discount(), float(2.0)));
    let factor = arith(Add, arith(Mul, to_f64(quantity()), float(0.5)), float(1.0));
    vec![
        ("sum_int", total(t(), quantity())),
        ("sum_float", total(t(), price())),
        ("filter_50", total(t().filter(cmp(CmpOp::Lt, key(), int(500))), quantity())),
        ("q6_like", total(t().filter(q6.into_iter().reduce(and).unwrap()), arith(Mul, price(), discount()))),
        ("group_int", t().aggregate(vec![("k", key())], vec![agg("s", AggFunc::Sum, Some(quantity()))])),
        ("arithmetic", total(t(), arith(Mul, arith(Sub, left, right), factor))),
    ]
}

fn median(mut f: impl FnMut() -> Duration) -> Duration {
    let start = Instant::now();
    let mut times = Vec::new();
    while times.len() < 3 || (start.elapsed() < BUDGET && times.len() < 1000) {
        times.push(f());
    }
    times.sort();
    times[times.len() / 2]
}

fn jit(engine: &JitEngine, plan: &ValidatedPlan, db: &Database, threads: usize) -> (QueryResult, JitStats) {
    match engine.execute(plan, db, JitOptions { threads }).unwrap() {
        JitOutcome::Executed(q, stats) => (q, stats),
        JitOutcome::Unsupported(why) => panic!("unsupported: {why}"),
    }
}

fn ms(d: Duration) -> String {
    format!("{:.3}", d.as_secs_f64() * 1e3)
}

fn main() {
    let max: usize = std::env::args().skip(1).find_map(|a| a.parse().ok()).unwrap_or(10_000_000);
    let plain = std::env::args().any(|a| a == "--plain");
    let all = JitOptions::default().threads;
    println!("milliseconds; {all} threads available; 1T is one thread, NT all of them\n");
    println!("{:<11}{:>10}{:>10}{:>10}{:>10}{:>10}{:>10}{:>10}{:>10}",
        "query", "rows", "compile", "cold 1T", "jit 1T", "vec 1T", "cold NT", "jit NT", "vec NT");
    let mut gains = Vec::new();
    for rows in [10_000, 100_000, 1_000_000, 10_000_000].into_iter().filter(|r| *r <= max) {
        let db = database(rows, plain);
        for (name, node) in queries() {
            let plan = validate(node.into_plan(&db), &db).unwrap();
            let vector = |threads| {
                let o = VectorOptions::default().with_threads(threads);
                execute(&plan, &db, Backend::Vectorized(o), Limits::default()).unwrap()
            };
            let mut compile = Duration::ZERO;
            let mut row = vec![];
            for threads in [1, all] {
                let mut compiles = vec![];
                row.push(median(|| {
                    let engine = JitEngine::new();
                    let start = Instant::now();
                    compiles.push(jit(&engine, &plan, &db, threads).1.compile_time);
                    start.elapsed()
                }));
                if threads == 1 {
                    compiles.sort();
                    compile = compiles[compiles.len() / 2];
                }
                let engine = JitEngine::new();
                assert!(jit(&engine, &plan, &db, threads).0.same_as(&vector(threads)), "{name}");
                row.push(median(|| {
                    let start = Instant::now();
                    std::hint::black_box(jit(&engine, &plan, &db, threads));
                    start.elapsed()
                }));
                row.push(median(|| {
                    let start = Instant::now();
                    std::hint::black_box(vector(threads));
                    start.elapsed()
                }));
            }
            print!("{name:<11}{rows:>10}{:>10}", ms(compile));
            row.iter().for_each(|d| print!("{:>10}", ms(*d)));
            println!();
            gains.push((name, rows, compile, row[2].as_secs_f64() - row[1].as_secs_f64()));
        }
        println!();
    }
    println!("rows from which compiling pays on the first execution, one thread, from the largest table:");
    let largest = gains.iter().map(|g| g.1).max().unwrap_or(0);
    for (name, rows, compile, gain) in gains.into_iter().filter(|g| g.1 == largest) {
        if gain > 0.0 {
            println!("{name:<11}{:>12.0}", compile.as_secs_f64() / (gain / rows as f64));
        } else {
            println!("{name:<11}{:>12}", "never");
        }
    }
}
