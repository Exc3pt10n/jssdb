//! End-to-end latency of the GPU backend next to the vectorized CPU backend.
//!
//!     cargo run --release -p jssdb-gpu --example measure [max rows, default 50000000]
//!
//! Every number is the median wall time of whole queries, in milliseconds. Phases are
//! medians too, so they need not add up exactly. `kernel` overlaps the other phases.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_gpu::{GpuEngine, GpuOutcome, Timings};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::time::{Duration, Instant};

const SIZES: [usize; 4] = [100_000, 1_000_000, 10_000_000, 50_000_000];
/// Per query, size and variant.
const MIN_RUNS: usize = 5;
const MAX_RUNS: usize = 100;
const TIME: Duration = Duration::from_millis(300);

fn random(seed: u64, i: usize) -> u64 {
    let mut z = (i as u64).wrapping_add(seed << 40).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn table(rows: usize) -> Table {
    let unit = |s, i| (random(s, i) >> 11) as f64 / (1u64 << 53) as f64;
    type Make<'a> = (&'a str, DataType, &'a (dyn Fn(usize) -> Value + Sync));
    let make: [Make; 4] = [
        ("amount", DataType::Int64, &|i| Value::Int64(random(1, i) as i64 >> 24)),
        ("pick", DataType::Int64, &|i| Value::Int64((random(2, i) % 1_000_000) as i64)),
        ("class", DataType::Int64, &|i| Value::Int64((random(3, i) % 100) as i64)),
        ("price", DataType::Float64, &|i| Value::Float64(unit(4, i) * 1000.0)),
    ];
    let columns = std::thread::scope(|s| {
        let threads: Vec<_> = make
            .iter()
            .map(|(_, ty, f)| s.spawn(move || Column::from_values(*ty, (0..rows).map(f)).unwrap()))
            .collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    let fields = make.iter().map(|(n, ty, _)| Field::new(*n, *ty, false)).collect();
    Table::new(Schema::new(fields), columns).unwrap()
}

fn queries() -> Vec<(&'static str, Node)> {
    let sum = |c| vec![agg("s", AggFunc::Sum, Some(col(c))), agg("n", AggFunc::Count, None)];
    let below = |x| scan("t", &[0, 1]).filter(cmp(CmpOp::Lt, col(1), int(x)));
    let several = and(
        and(cmp(CmpOp::Ge, col(0), int(200_000)), cmp(CmpOp::Lt, col(1), int(60))),
        or(cmp(CmpOp::Lt, col(2), float(300.0)), cmp(CmpOp::Eq, col(1), int(7))),
    );
    vec![
        ("sum_int", scan("t", &[0]).aggregate(vec![], sum(0))),
        ("filter_1pct_sum", below(10_000).aggregate(vec![], sum(0))),
        ("filter_50pct_sum", below(500_000).aggregate(vec![], sum(0))),
        (
            "count_4_predicates",
            scan("t", &[1, 2, 3]).filter(several).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]),
        ),
        ("sum_float_exact", scan("t", &[3]).aggregate(vec![], sum(0))),
        ("group_100_sum", scan("t", &[0, 2]).aggregate(vec![("class", col(1))], sum(0))),
    ]
}

/// Repeat until both the minimum count and the time are reached.
fn repeat<T>(mut f: impl FnMut() -> T) -> Vec<T> {
    let start = Instant::now();
    let mut out = Vec::new();
    while out.len() < MIN_RUNS || (start.elapsed() < TIME && out.len() < MAX_RUNS) {
        out.push(f());
    }
    out
}

fn median(mut v: Vec<Duration>) -> f64 {
    v.sort();
    v[v.len() / 2].as_secs_f64() * 1e3
}

fn show(label: &str, runs: &[Timings]) {
    let m = |f: fn(&Timings) -> Duration| median(runs.iter().map(f).collect());
    let kernel = match runs.iter().map(|t| t.kernel).collect::<Option<Vec<_>>>() {
        Some(k) => format!("{:9.3}", median(k)),
        None => format!("{:>9}", "n/a"),
    };
    println!(
        "    {label:<13} {:9.3} | {:9.3} {:9.3} {:9.3} {kernel} {:9.3} | {:5} MB sent, {} runs",
        m(|t| t.total),
        m(|t| t.prepare),
        m(|t| t.transfer),
        m(|t| t.dispatch),
        m(|t| t.readback),
        runs[0].uploaded_bytes / 1_000_000,
        runs.len(),
    );
}

fn main() {
    let max = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(50_000_000);
    let start = Instant::now();
    let gpu = GpuEngine::new();
    match &gpu {
        Ok(e) => println!("GPU: {:?}, opened in {:.0?}", e.info(), start.elapsed()),
        Err(e) => println!("GPU: {e}; only the CPU is measured"),
    }
    let options = VectorOptions::default();
    println!("CPU: {options:?}\n");
    println!("    milliseconds      total |   prepare  transfer  dispatch    kernel  readback");
    for rows in SIZES.into_iter().filter(|n| *n <= max) {
        let mut db = Database::default();
        db.insert("t", table(rows));
        for (name, node) in queries() {
            let plan = validate(node.into_plan(&db), &db).unwrap();
            println!("{rows} rows, {name}");
            let mut want: Option<QueryResult> = None;
            let cpu = repeat(|| {
                let at = Instant::now();
                want = Some(execute(&plan, &db, Backend::Vectorized(options), Limits::default()).unwrap());
                at.elapsed()
            });
            println!("    {:<13} {:9.3} | {} runs", "cpu", median(cpu.clone()), cpu.len());
            let Ok(gpu) = &gpu else { continue };
            let run = || match gpu.execute(&plan, &db) {
                Ok(GpuOutcome::Done { result, timings }) => {
                    assert!(want.as_ref().is_some_and(|w| w.same_as(&result)), "results differ");
                    timings
                }
                other => panic!("{other:?}"),
            };
            // The first run compiles the shader for this shape and is not counted. The
            // driver may answer from its own cache on disk.
            println!("    first run spent {:.3} compiling", run().compile.as_secs_f64() * 1e3);
            show("gpu cold", &repeat(|| { gpu.evict_all(); run() }));
            show("gpu resident", &repeat(run));
        }
    }
    println!("\nmeasured in {:.0?}", start.elapsed());
}
