//! Reproducible benchmark: JSSDB backends against each other and DuckDB.
//! Method: docs/benchmark-methodology.md.
//!
//! jssdb-bench [--engine TELEMETRY] [--clients N,N] [--plain] [--only NAME,NAME] [--rows N] [--reps N] [--threads N] [--batch N] [--cluster COLUMN] [--duckdb EXE] [--data DIR] [--out FILE] [--against FILE [--tolerance PERCENT]]
#![forbid(unsafe_code)]

use jssdb_execution::{BATCH, Backend, Gate, Limits, QueryResult, VectorOptions, execute, execute_with};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{Cancel, DataType, Field, Result, Schema, Value};
use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

#[cfg(windows)]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const GROUPS: u64 = 1000;
const REGIONS: [&str; 5] = ["africa", "america", "asia", "europe", "middle east"];

/// SplitMix64 of (row, stream): every cell is a pure function of its position.
fn cell(row: usize, stream: u64) -> u64 {
    let mut z = (row as u64 ^ stream << 56).wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

fn make(fields: Vec<Field>, rows: usize, f: impl Fn(usize, usize) -> Value) -> Table {
    let cols = fields.iter().enumerate();
    let cols = cols.map(|(c, d)| Column::from_values(d.ty, (0..rows).map(|r| f(c, r))).unwrap()).collect();
    Table::new(Schema::new(fields), cols).unwrap()
}

fn dataset(rows: usize) -> Database {
    use DataType::*;
    let dim = (rows / 10).max(1);
    let fields = vec![
        Field::new("id", Int64, false), Field::new("k", Int64, false), Field::new("q", Int64, false),
        Field::new("fk", Int64, false), Field::new("p", Float64, false), Field::new("x", Float64, true),
        Field::new("s", Utf8, false),
    ];
    let mut db = Database::default();
    db.insert("t", make(fields, rows, |c, r| match c {
        0 => Value::Int64(r as i64),
        1 => Value::Int64((cell(r, 1) % GROUPS) as i64),
        2 => Value::Int64((cell(r, 2) % 100) as i64),
        3 => Value::Int64((cell(r, 3) % (dim as u64 * 2)) as i64),
        4 => Value::Float64((cell(r, 4) % 10_000_000) as f64 / 100.0),
        5 if cell(r, 5) % 10 == 0 => Value::Null,
        5 => Value::Float64((cell(r, 6) % 100) as f64 / 100.0),
        _ => Value::Utf8(REGIONS[(cell(r, 7) % 5) as usize].into()),
    }));
    // Shuffled unique keys (multiplication by a unit); half of t.fk matches.
    let fields = vec![Field::new("dk", Int64, false), Field::new("w", Int64, false)];
    let step = (0..).map(|i| 7919 + i).find(|s| gcd(*s, dim) == 1).unwrap();
    db.insert("d", make(fields, dim, |c, r| match c {
        0 => Value::Int64((r * step % dim) as i64),
        _ => Value::Int64((cell(r, 8) % 1000) as i64),
    }));
    db
}

fn gcd(a: usize, b: usize) -> usize {
    if b == 0 { a } else { gcd(b, a % b) }
}

struct Query {
    name: &'static str,
    sql: &'static str,
    node: Node,
}

fn queries() -> Vec<Query> {
    let sum = |n, e| agg(n, AggFunc::Sum, Some(e));
    let count = |n| agg(n, AggFunc::Count, None);
    let mul = |a, b| arith(ArithOp::Mul, a, b);
    let q = |name, sql, node| Query { name, sql, node };
    let one = |c: usize, e: Expr, a: usize| scan("t", &[c, a]).filter(e).aggregate(vec![], vec![sum("r", col(1))]);
    vec![
        q("sum_int", "SELECT sum(k) r FROM t", scan("t", &[1]).aggregate(vec![], vec![sum("r", col(0))])),
        q("sum_float", "SELECT sum(p) r FROM t", scan("t", &[4]).aggregate(vec![], vec![sum("r", col(0))])),
        q("filter_1pct", "SELECT sum(k) r FROM t WHERE q < 1", one(2, cmp(CmpOp::Lt, col(0), int(1)), 1)),
        q("filter_50pct", "SELECT sum(k) r FROM t WHERE q < 50", one(2, cmp(CmpOp::Lt, col(0), int(50)), 1)),
        q("filter_none_match", "SELECT sum(k) r FROM t WHERE id < 0", one(0, cmp(CmpOp::Lt, col(0), int(0)), 1)),
        q("filter_clustered", "SELECT sum(p) r FROM t WHERE id < 100000", one(0, cmp(CmpOp::Lt, col(0), int(100_000)), 4)),
        q("q6_like", "SELECT sum(p * x) r FROM t WHERE q >= 10 AND q < 34 AND k < 500 AND x >= 0.05",
            scan("t", &[1, 2, 4, 5])
                .filter(and(
                    and(cmp(CmpOp::Ge, col(1), int(10)), cmp(CmpOp::Lt, col(1), int(34))),
                    and(cmp(CmpOp::Lt, col(0), int(500)), cmp(CmpOp::Ge, col(3), float(0.05))),
                ))
                .aggregate(vec![], vec![sum("r", mul(col(2), col(3)))])),
        q("group_1000_int", "SELECT k, sum(q) r, count(*) n FROM t GROUP BY k",
            scan("t", &[1, 2]).aggregate(vec![("k", col(0))], vec![sum("r", col(1)), count("n")])),
        q("group_5_text", "SELECT s, sum(p) r FROM t GROUP BY s",
            scan("t", &[6, 4]).aggregate(vec![("s", col(0))], vec![sum("r", col(1))])),
        q("filter_text", "SELECT sum(k) r FROM t WHERE s = 'asia'",
            scan("t", &[6, 1]).filter(cmp(CmpOp::Eq, col(0), text("asia"))).aggregate(vec![], vec![sum("r", col(1))])),
        q("group_5_text_int", "SELECT s, sum(k) r FROM t GROUP BY s",
            scan("t", &[6, 1]).aggregate(vec![("s", col(0))], vec![sum("r", col(1))])),
        q("group_many", "SELECT count(*) n, sum(c) r FROM (SELECT fk, count(*) c FROM t GROUP BY fk)",
            scan("t", &[3]).aggregate(vec![("fk", col(0))], vec![count("c")])
                .aggregate(vec![], vec![count("n"), sum("r", col(1))])),
        q("join", "SELECT sum(w) r, count(*) n FROM t JOIN d ON fk = dk",
            scan("t", &[3]).join(scan("d", &[0, 1]), &[(0, 0)])
                .aggregate(vec![], vec![sum("r", col(2)), count("n")])),
        q("top_10", "SELECT p, id FROM t WHERE q = 7 ORDER BY p DESC, id LIMIT 10",
            scan("t", &[4, 0, 2]).filter(cmp(CmpOp::Eq, col(2), int(7))).project(vec![("p", col(0)), ("id", col(1))])
                .sort(vec![SortKey { column: 0, descending: true, nulls_first: false }]).limit(10)),
        q("sort_1pct", "SELECT p, id FROM t WHERE q = 7 ORDER BY p, id",
            scan("t", &[4, 0, 2]).filter(cmp(CmpOp::Eq, col(2), int(7))).project(vec![("p", col(0)), ("id", col(1))])
                .sort(vec![SortKey { column: 0, descending: false, nulls_first: false }])),
    ]
}

/// Milliseconds: median, p95 (nearest rank), min, max, first run.
struct Stats {
    median: f64,
    p95: f64,
    min: f64,
    max: f64,
    first: f64,
}

/// The first run is reported on its own and excluded from the rest.
fn stats(samples: &[f64]) -> Stats {
    let mut v = samples[1..].to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    Stats {
        median: if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 },
        p95: v[(n * 95).div_ceil(100) - 1],
        min: v[0],
        max: v[n - 1],
        first: samples[0],
    }
}

/// Time text JQIR to result rows, as DuckDB's latency covers SQL to result.
fn measure(text: &str, db: &Database, b: Backend, reps: usize) -> Result<(Vec<f64>, QueryResult)> {
    let mut last = None;
    let mut samples = Vec::with_capacity(reps + 1);
    for _ in 0..=reps {
        let t = Instant::now();
        let plan = validate(parse(text)?, db)?;
        let r = execute(&plan, db, b, Limits::default())?;
        samples.push(t.elapsed().as_secs_f64() * 1e3);
        last = Some(r);
    }
    Ok((samples, last.unwrap()))
}

/// Clients that each run the whole query mix `passes` times, starting at
/// different queries. Every result is checked. At most `running` queries run
/// at once and, with `share`, split the threads; `short` is the length of trials beside
/// them. `None` if a query failed.
fn concurrent(db: &Database, plans: &[(ValidatedPlan, QueryResult)], clients: usize, (running, share, short): (usize, bool, Duration), passes: usize, options: VectorOptions, limits: Limits) -> Option<(f64, Vec<f64>)> {
    let start = Instant::now();
    let (gate, live) = (&Gate::new(running).with_trials(short), &Cancel::new());
    let client = |c: usize| -> Option<Vec<f64>> {
        let mut latency = Vec::new();
        for i in 0..passes * plans.len() {
            let (plan, want) = &plans[(i + c) % plans.len()];
            let t = Instant::now();
            // Waiting counts, as it does for a client of the server.
            let run = |running, token: &Cancel| {
                let options = if share { options.split(running) } else { options };
                execute_with(plan, db, Backend::Vectorized(options), limits, token)
            };
            let got = gate.run(live, run).ok()?;
            latency.push(t.elapsed().as_secs_f64() * 1e3);
            assert!(want.same_as(&got), "concurrency changed a result");
        }
        Some(latency)
    };
    let all: Option<Vec<_>> = std::thread::scope(|s| {
        let running: Vec<_> = (0..clients).map(|c| s.spawn(move || client(c))).collect();
        running.into_iter().map(|h| h.join().expect("client panicked")).collect()
    });
    let seconds = start.elapsed().as_secs_f64();
    let all = all?.concat();
    Some((all.len() as f64 / seconds, all))
}

/// The length of trials that the server uses by default.
const SHORT: Duration = Duration::from_millis(100);

/// A short query every 70 ms beside `LONG` clients with a join that takes seconds, all
/// at the gate of the server: how long the short one takes, and how many joins finish.
fn beside_long(db: &Database, qs: &[Query], options: VectorOptions) -> std::result::Result<Vec<String>, Box<dyn std::error::Error>> {
    const LONG: usize = 12;
    const TIME: Duration = Duration::from_secs(10);
    const EVERY: Duration = Duration::from_millis(70);
    let Some(q) = qs.iter().find(|q| q.name == "filter_clustered") else { return Ok(vec![]) };
    let short_plan = validate(q.node.clone().into_plan(db), db)?;
    // Every row of the smaller input matches 1% of the table.
    let rows = db.table("t").ok_or("no table")?.rows();
    let some = scan("t", &[2, 0]).filter(cmp(CmpOp::Lt, col(1), int(20_000_000_000 / rows as i64)))
        .project(vec![("other", col(0))]);
    let node = scan("t", &[2]).join(some, &[(0, 0)])
        .aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
    let long_plan = validate(node.into_plan(db), db)?;
    println!("\n{LONG} clients with long joins, 8 at once, and filter_clustered every 70 ms\n{:<11}{:>9}{:>10}{:>10}{:>10}{:>14}", "trials, ms", "queries", "median", "p95", "max", "joins/s");
    let mut lines = Vec::new();
    for short in [Duration::ZERO, SHORT] {
        let (gate, stop) = (&Gate::new(8).with_trials(short), &Cancel::new());
        let run = |plan: &ValidatedPlan| {
            gate.run(stop, |n, token| execute_with(plan, db, Backend::Vectorized(options.split(n)), Limits::default(), token))
        };
        let start = Instant::now();
        let (latency, joins) = std::thread::scope(|s| {
            let long = || {
                let mut done = 0;
                while run(&long_plan).is_ok() {
                    done += 1;
                }
                done
            };
            let long: Vec<_> = (0..LONG).map(|_| s.spawn(long)).collect();
            // Until the joins hold all places.
            std::thread::sleep(Duration::from_millis(50));
            // At fixed times, not one after the other: a client that waits for its answer
            // asks less often just when answers are slow, which hides the waiting.
            let one = || {
                let t = Instant::now();
                run(&short_plan).expect("the short query failed");
                t.elapsed().as_secs_f64() * 1e3
            };
            let mut asked = Vec::new();
            while start.elapsed() < TIME {
                asked.push(s.spawn(one));
                std::thread::sleep(EVERY);
            }
            let mut latency = vec![0.0];
            latency.extend(asked.into_iter().map(|h| h.join().expect("client panicked")));
            stop.cancel();
            let joins: usize = long.into_iter().map(|h| h.join().expect("client panicked")).sum();
            (latency, joins)
        });
        let rate = joins as f64 / start.elapsed().as_secs_f64();
        let (n, s) = (latency.len() - 1, stats(&latency));
        println!("{:<11}{n:>9}{:>10.3}{:>10.3}{:>10.3}{rate:>14.2}", short.as_millis(), s.median, s.p95, s.max);
        lines.push(format!("{{\"trial_ms\":{},\"queries\":{n},\"median_ms\":{:.4},\"p95_ms\":{:.4},\"max_ms\":{:.4},\"joins_per_second\":{rate:.3}}}", short.as_millis(), s.median, s.p95, s.max));
    }
    Ok(lines)
}

/// JSSDB only: the DuckDB command line runs one query at a time.
fn concurrency_report(db: &Database, qs: &[Query], counts: &str, threads: usize, passes: usize) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let options = VectorOptions::default().with_threads(threads);
    let mut plans = Vec::new();
    for q in qs {
        let plan = validate(q.node.clone().into_plan(db), db)?;
        let want = execute(&plan, db, Backend::Vectorized(options), Limits::default())?;
        plans.push((plan, want));
    }
    let mut lines = Vec::new();
    println!("\n{:<9}{:>9}{:>9}{:>7}{:>8}{:>12}{:>10}{:>10}", "clients", "threads", "running", "split", "trials", "queries/s", "median", "p95");
    for clients in counts.split(',') {
        let clients: usize = clients.parse()?;
        // All at once with all or their share of the threads, then taking turns.
        let mut ways = vec![(threads, clients, false, Duration::ZERO), ((threads / clients.max(1)).max(1), clients, false, Duration::ZERO)];
        if clients > 4 {
            ways.push((threads, 4, false, Duration::ZERO));
        }
        ways.extend([4, 8, 16, 32].into_iter().filter(|n| *n <= clients).flat_map(|n| [(threads, n, true, Duration::ZERO), (threads, n, true, SHORT)]));
        ways.dedup();
        for (share, running, split, short) in ways {
            let (rate, mut latency) = concurrent(db, &plans, clients, (running, split, short), passes, options.with_threads(share), Limits::default()).ok_or("a query failed")?;
            latency.insert(0, 0.0);
            let s = stats(&latency);
            println!("{clients:<9}{share:>9}{running:>9}{split:>7}{:>8}{rate:>12.1}{:>10.3}{:>10.3}", short.as_millis(), s.median, s.p95);
            lines.push(format!("{{\"clients\":{clients},\"threads_each\":{share},\"running\":{running},\"split\":{split},\"trial_ms\":{},\"queries_per_second\":{rate:.2},\"median_ms\":{:.4},\"p95_ms\":{:.4}}}", short.as_millis(), s.median, s.p95));
        }
    }
    let beside = beside_long(db, qs, options)?;
    // Same grouping with shrinking memory budgets.
    println!("\n{:<14}{:>12}", "budget, MiB", "group_many");
    let mut budgets = Vec::new();
    if let Some(i) = qs.iter().position(|q| q.name == "group_many") {
        for budget in [2048, 512, 256, 128, 64, 32] {
            let limits = Limits { max_bytes: budget << 20 };
            let ms = concurrent(db, &plans[i..=i], 1, (1, false, Duration::ZERO), passes.max(3), options, limits).map(|r| {
                let mut l = r.1;
                l.insert(0, 0.0);
                stats(&l).median
            });
            println!("{budget:<14}{:>12}", ms.map_or("refused".into(), |m| format!("{m:.2}")));
            budgets.push(format!("{{\"mib\":{budget},\"median_ms\":{}}}", ms.map_or("null".into(), |m| format!("{m:.4}"))));
        }
    }
    Ok(format!("{{\"threads\":{threads},\"clients\":[\n{}\n],\"beside_long\":[\n{}\n],\"memory_budgets\":[{}]}}\n", lines.join(",\n"), beside.join(",\n"), budgets.join(",")))
}

/// The adaptive engine against always using the vectorized backend: `runs` runs of
/// every query in turn, all one-time costs and exploration included. Then the same
/// again after applying the engine's layout advice, with its cost.
fn engine_report(db: &mut Database, qs: &[Query], telemetry: &str, threads: usize, runs: usize) -> std::result::Result<String, Box<dyn std::error::Error>> {
    use jssdb_engine::{Engine, EngineOptions};
    use jssdb_optimizer::BackendKind::{Gpu, Jit, Vectorized};
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let options = EngineOptions { threads, ..Default::default() };
    let new = |db: &Database| -> std::result::Result<Engine, Box<dyn std::error::Error>> {
        let e = Engine::new(options);
        let report = e.load_telemetry(&std::fs::read(telemetry)?)?;
        let report = report.ok_or("the telemetry is from another machine or build; run 'jssdb calibrate' again")?;
        if report.model.is_none() {
            return Err("the telemetry gives no usable cost model".into());
        }
        e.refresh(db);
        Ok(e)
    };
    let fixed = Backend::Vectorized(VectorOptions::default().with_threads(threads));
    let mut json = Vec::new();
    let engine = new(db)?;
    println!("gpu: {}; medians in milliseconds\n{:<18}{:>9}{:>12}{:>14}{:>9}  last choice", engine.gpu_status(), "query", "vector", "jit", "gpu resident", "auto");
    let mut advisor = new(db)?;
    for round in ["as loaded", "after layout advice"] {
        println!("-- {round}");
        let auto = new(db)?;
        let (mut auto_total, mut fixed_total) = (0.0, 0.0);
        let mut plans = Vec::new();
        for q in qs {
            let p = validate(q.node.clone().into_plan(db), db)?;
            let cost = |c: &jssdb_optimizer::Candidate| format!("{} {:.3}+{:.3}", c.backend, c.execute / 1e6, c.one_time / 1e6);
            println!("{:<18} predicted ms (each run + once): {}", q.name, auto.predictions(&p, db).iter().map(cost).collect::<Vec<_>>().join(", "));
            let want = execute(&p, db, fixed, Limits::default())?;
            plans.push((p, want, vec![], vec![], String::new()));
        }
        // Whole passes alternate, so that slow phases of the machine hit both.
        for pass in 1..=runs {
            for (p, want, slow, fast, last) in &mut plans {
                let t = Instant::now();
                black_box(execute(p, db, fixed, Limits::default())?);
                slow.push(ms(t));
                let t = Instant::now();
                let (r, trace) = auto.execute(p, db)?;
                fast.push(ms(t));
                assert!(want.same_as(&r), "the engine changed a result");
                *last = trace.backend.to_string();
                fixed_total += slow.last().unwrap();
                auto_total += fast.last().unwrap();
            }
            if [1, 10, 40, 100, 200, 400].contains(&pass) {
                println!("after {pass} passes: vectorized {fixed_total:.0} ms, auto {auto_total:.0} ms in total");
                json.push(format!("{{\"round\":\"{round}\",\"passes\":{pass},\"vectorized_total_ms\":{fixed_total:.1},\"auto_total_ms\":{auto_total:.1}}}"));
            }
        }
        for (q, (p, want, slow, fast, last)) in qs.iter().zip(&plans) {
            let on = |kind| -> std::result::Result<f64, Box<dyn std::error::Error>> {
                let mut samples = Vec::new();
                for _ in 0..12 {
                    let t = Instant::now();
                    let Some((r, _)) = advisor.execute_on(kind, p, db)? else { return Ok(f64::NAN) };
                    samples.push(ms(t));
                    assert!(want.same_as(&r), "{kind:?} changed a result");
                }
                Ok(stats(&samples).median)
            };
            let (_, j, g) = (on(Vectorized)?, on(Jit)?, on(Gpu)?);
            // The second half only: how fast it is once choices have settled.
            let settled = |s: &[f64]| stats(&s[s.len() / 2..]).median;
            let (v, a) = (settled(slow), settled(fast));
            println!("{:<18}{v:>9.3}{j:>12.3}{g:>14.3}{a:>9.3}  {last}", q.name);
            let num = |x: f64| if x.is_nan() { "null".into() } else { format!("{x:.4}") };
            json.push(format!("{{\"round\":\"{round}\",\"query\":\"{}\",\"vectorized_ms\":{},\"jit_ms\":{},\"gpu_resident_ms\":{},\"auto_ms\":{},\"last\":\"{last}\"}}", q.name, num(v), num(j), num(g), num(a)));
        }
        if round != "as loaded" {
            break;
        }
        let before = json.len();
        // Advice needs confirmation by a second look at more of the workload.
        auto.advise();
        for (p, ..) in plans.iter().cycle().take(plans.len() * 4) {
            auto.execute(p, db)?;
        }
        for r in auto.advise() {
            let t = Instant::now();
            let name = r.action.table().to_string();
            let table = db.table(&name).ok_or("advice for an unknown table")?;
            if let Some(new) = jssdb_optimizer::apply(&r.action, table)? {
                db.insert(&name, new);
                println!("applied {:?} in {:.0} ms; predicted {:.0} ms cost, {:.0} ms saved per log", r.action, ms(t), r.build_cost_ns / 1e6, r.benefit_ns / 1e6);
                json.push(format!("{{\"applied\":\"{}\",\"ms\":{:.1}}}", format!("{:?}", r.action).replace('"', "'"), ms(t)));
            }
        }
        if json.len() == before {
            println!("no layout change would repay its cost");
            break;
        }
        advisor = new(db)?;
    }
    Ok(format!("[\n{}\n]\n", json.join(",\n")))
}

fn write_csv(path: &Path, t: &Table) -> std::io::Result<()> {
    let mut w = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    let names: Vec<_> = t.schema().fields.iter().map(|f| f.name.as_str()).collect();
    writeln!(w, "{}", names.join(","))?;
    for r in 0..t.rows() {
        for (i, c) in t.columns().iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            match c.get(r) {
                Value::Null => {}
                v => write!(w, "{v}")?,
            }
        }
        w.write_all(b"\n")?;
    }
    w.flush()
}

struct Duck {
    version: String,
    /// Per query: samples and the result as rows of unquoted cells.
    runs: Vec<(Vec<f64>, Vec<Vec<String>>)>,
}

fn duckdb(exe: &str, dir: &Path, db: &Database, qs: &[Query], reps: usize, threads: usize) -> std::io::Result<Duck> {
    let sql_type = |t| match t {
        DataType::Bool => "BOOLEAN",
        DataType::Int64 => "BIGINT",
        DataType::Float64 => "DOUBLE",
        DataType::Utf8 => "VARCHAR",
    };
    let path = |n: String| dir.join(n).to_string_lossy().replace('\\', "/");
    let mut s = String::from(".mode csv\n.headers off\nSELECT version();\n");
    for name in ["t", "d"] {
        let t = db.table(name).unwrap();
        let file = dir.join(format!("{name}_{}.csv", t.rows()));
        if !file.exists() {
            write_csv(&file, t)?;
        }
        let cols: Vec<_> = t.schema().fields.iter().map(|f| {
            format!("{} {}{}", f.name, sql_type(f.ty), if f.nullable { "" } else { " NOT NULL" })
        }).collect();
        let _ = writeln!(s, "CREATE TABLE {name} ({});", cols.join(", "));
        let _ = writeln!(s, "COPY {name} FROM '{}' (HEADER);", file.to_string_lossy().replace('\\', "/"));
    }
    let _ = writeln!(s, "SET threads={threads};\nSET enable_profiling='json';");
    for (i, q) in qs.iter().enumerate() {
        for r in 0..=reps {
            let _ = writeln!(s, "SET profiling_output='{}';", path(format!("prof_{i}_{r}.json")));
            // Printing 100,000 rows would dominate, so time storing the sorted rows.
            let store = if q.name == "sort_1pct" { "CREATE OR REPLACE TEMP TABLE sorted AS " } else { "" };
            let _ = writeln!(s, ".print #{i}\n{store}{};", q.sql);
        }
        if q.name == "sort_1pct" {
            let _ = writeln!(s, "SET profiling_output='{}';\n.print #{i}\n{};", path("unused.json".into()), q.sql);
        }
    }
    let script = dir.join("run.sql");
    std::fs::write(&script, s)?;
    let out = std::process::Command::new(exe)
        .args(["-no-agent", "-batch", "-bail"])
        .stdin(std::fs::File::open(&script)?)
        .output()?;
    if !out.status.success() || !out.stderr.is_empty() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    let text = String::from_utf8_lossy(&out.stdout).replace('\r', "");
    let mut sections = text.split('#');
    let version = sections.next().unwrap_or("").lines().next().unwrap_or("").trim().to_string();
    let mut runs: Vec<(Vec<f64>, Vec<Vec<String>>)> = qs.iter().map(|_| Default::default()).collect();
    for sec in sections {
        let (id, body) = sec.split_once('\n').unwrap_or((sec, ""));
        let i: usize = id.trim().parse().map_err(std::io::Error::other)?;
        runs[i].1 = body.lines().map(|l| l.split(',').map(|c| c.trim_matches('"').to_string()).collect()).collect();
    }
    for (i, run) in runs.iter_mut().enumerate() {
        for r in 0..=reps {
            let f = dir.join(format!("prof_{i}_{r}.json"));
            let json = std::fs::read_to_string(&f)?;
            let secs = json.split("\"query\": {").nth(1)
                .and_then(|t| t.split("\"total_time\":").nth(1))
                .and_then(|t| t.split([',', '\n', '}']).next()?.trim().parse::<f64>().ok())
                .ok_or_else(|| std::io::Error::other("no query.total_time in DuckDB profile"))?;
            run.0.push(secs * 1e3);
            std::fs::remove_file(f)?;
        }
    }
    Ok(Duck { version, runs })
}

/// Integers and text must match exactly. Float sums may differ in the last bits
/// because DuckDB's `sum(DOUBLE)` is not exact; the largest gap is returned.
fn compare(ours: &QueryResult, theirs: &[Vec<String>]) -> std::result::Result<f64, String> {
    if ours.rows.len() != theirs.len() {
        return Err(format!("{} rows against {}", ours.rows.len(), theirs.len()));
    }
    let (mut a, mut b) = (ours.rows.clone(), theirs.to_vec());
    if !ours.ordered {
        a.sort_by_key(|r| r[0].to_string());
        b.sort_by_key(|r| r[0].clone());
    }
    let mut gap = 0f64;
    for (x, y) in a.iter().flatten().zip(b.iter().flatten()) {
        match x {
            Value::Float64(f) => {
                let g: f64 = y.parse().map_err(|_| format!("{y} is not a number"))?;
                gap = gap.max(((f - g) / f).abs());
            }
            Value::Null if y.is_empty() || y == "NULL" => {}
            v if v.to_string() == *y => {}
            v => return Err(format!("{v} against {y}")),
        }
    }
    if gap > 1e-9 { Err(format!("relative float gap {gap:e}")) } else { Ok(gap) }
}

fn json(s: &Stats) -> String {
    format!(
        "{{\"median\":{:.4},\"p95\":{:.4},\"min\":{:.4},\"max\":{:.4},\"first\":{:.4}}}",
        s.median, s.p95, s.min, s.max, s.first
    )
}

/// Queries whose median and minimum both exceed those of an earlier `--out` file by
/// more than `tolerance` percent. Noise rarely raises the minimum.
fn regressions(ours: &[(&str, Stats)], earlier: &str, tolerance: f64) -> std::result::Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut compared = 0;
    for (name, now) in ours {
        let Some((_, rest)) = earlier.split_once(&format!("\"query\":\"{name}\",\"jssdb_ms\":{{")) else { continue };
        let field = |f: &str| -> Option<f64> {
            rest.split_once(&format!("\"{f}\":"))?.1.split([',', '}']).next()?.parse().ok()
        };
        let (Some(median), Some(min)) = (field("median"), field("min")) else {
            return Err(format!("no earlier times for {name}"));
        };
        compared += 1;
        let limit = 1.0 + tolerance / 100.0;
        // Times are stored in steps of 0.0001 ms.
        if now.median > median * limit + 1e-3 && now.min > min * limit + 1e-3 {
            found.push(format!("{name}: median {median:.3} -> {:.3} ms, minimum {min:.3} -> {:.3} ms", now.median, now.min));
        }
    }
    if compared == 0 { Err("the earlier file has none of these queries".into()) } else { Ok(found) }
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |n: &str| args.iter().position(|a| a == n).and_then(|i| args.get(i + 1)).cloned();
    let num = |n: &str, d: usize| opt(n).map_or(Ok(d), |v| v.parse());
    let (rows, reps) = (num("--rows", 10_000_000)?, num("--reps", 30)?.max(1));
    let threads = num("--threads", 1)?;
    if cfg!(debug_assertions) {
        return Err("benchmarks need a release build".into());
    }
    let hw = jssdb_hardware::detect_cpu();
    let cpu = hw.cpu_name.unwrap_or_default();
    println!("{cpu}; {rows} rows, {reps} repetitions, {threads} thread(s); milliseconds\n");

    let (mut db, mut qs) = (dataset(rows), queries());
    if let Some(only) = opt("--only") {
        qs.retain(|q| only.split(',').any(|n| n == q.name));
    }
    if let Some(c) = opt("--cluster") {
        let t = db.table("t").ok_or("no table")?;
        let start = Instant::now();
        let sorted = jssdb_optimizer::cluster_table(t, c.parse()?)?;
        println!("sorted t by column {c} in {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
        db.insert("t", sorted);
    }
    let plain = args.iter().any(|a| a == "--plain");
    let mut layout = Vec::new();
    for r in if plain { vec![] } else { db.encode_text() } {
        let (ms, mib) = (r.build_time.as_secs_f64() * 1e3, |b: usize| b as f64 / 1048576.0);
        println!("encoded {}.{}: {} values, {:.1} to {:.1} MiB in {ms:.0} ms", r.table, r.column, r.distinct,
            mib(r.bytes_before), mib(r.bytes_after));
        layout.push(format!("{{\"column\":\"{}.{}\",\"distinct\":{},\"bytes_before\":{},\"bytes_after\":{},\"build_ms\":{ms:.1}}}",
            r.table, r.column, r.distinct, r.bytes_before, r.bytes_after));
    }
    for r in if plain { vec![] } else { db.narrow_numbers() } {
        let (ms, mib) = (r.build_time.as_secs_f64() * 1e3, |b: usize| b as f64 / 1048576.0);
        println!("narrowed {}.{}: {:.1} to {:.1} MiB in {ms:.0} ms", r.table, r.column, mib(r.bytes_before), mib(r.bytes_after));
    }
    if let Some(telemetry) = opt("--engine") {
        let report = engine_report(&mut db, &qs, &telemetry, threads, reps)?;
        if let Some(out) = opt("--out") {
            std::fs::write(out, report)?;
        }
        return Ok(());
    }
    if let Some(counts) = opt("--clients") {
        let report = concurrency_report(&db, &qs, &counts, threads, reps)?;
        if let Some(out) = opt("--out") {
            std::fs::write(out, report)?;
        }
        return Ok(());
    }
    let options = VectorOptions::default().with_threads(threads);
    let options = options.with_batch(num("--batch", BATCH)?);
    let mut ours = Vec::new();
    for q in &qs {
        let text = print(&q.node.clone().into_plan(&db));
        ours.push(measure(&text, &db, Backend::Vectorized(options), reps)?);
    }
    let duck = match opt("--duckdb") {
        Some(exe) => {
            let dir = opt("--data").unwrap_or("benchmarks/data".into());
            std::fs::create_dir_all(&dir)?;
            Some(duckdb(&exe, Path::new(&dir), &db, &qs, reps, threads)?)
        }
        None => None,
    };

    let mut lines = Vec::new();
    println!("{:<18}{:>9}{:>9}{:>9}{:>11}{:>9}{:>8}  result", "query", "jssdb", "p95", "first", "duckdb", "p95", "ratio");
    for (i, (q, (samples, result))) in qs.iter().zip(&ours).enumerate() {
        let n = stats(samples);
        let mut line = format!("{{\"query\":\"{}\",\"jssdb_ms\":{}", q.name, json(&n));
        print!("{:<18}{:>9.3}{:>9.3}{:>9.3}", q.name, n.median, n.p95, n.first);
        if let Some(d) = &duck {
            let (s, theirs) = &d.runs[i];
            let (s, gap) = (stats(s), compare(result, theirs).map_err(|e| format!("{}: {e}", q.name))?);
            println!("{:>11.3}{:>9.3}{:>8.2}  equal, float gap {gap:.1e}", s.median, s.p95, s.median / n.median);
            let _ = write!(line, ",\"duckdb_ms\":{},\"max_relative_float_gap\":{gap:e}", json(&s));
        } else {
            println!();
        }
        lines.push(line + "}");
    }

    let mut slower = None;
    if let Some(file) = opt("--against") {
        let earlier = std::fs::read_to_string(&file)?;
        let setup = format!("\"rows\":{rows},");
        let same_threads = format!("\"threads\":{threads},");
        if !earlier.contains(&setup) || !earlier.contains(&same_threads) {
            return Err(format!("{file} was measured with other rows or threads").into());
        }
        let now: Vec<_> = qs.iter().zip(&ours).map(|(q, (samples, _))| (q.name, stats(samples))).collect();
        let found = regressions(&now, &earlier, num("--tolerance", 25)? as f64)?;
        if found.is_empty() {
            println!("no regression against {file}");
        } else {
            slower = Some(format!("slower than {file}:\n  {}", found.join("\n  ")));
        }
    }

    // The interpreter is far too slow for the full size.
    // Its join is quadratic, so this size is what bounds the harness run time.
    let small_rows = rows.min(50_000);
    let mut small = dataset(small_rows);
    if !plain {
        small.encode_text();
        small.narrow_numbers();
    }
    let mut internal = Vec::new();
    println!("\nbackends at {small_rows} rows, 1 thread\n{:<18}{:>11}{:>11}{:>11}", "query", "reference", "portable", "simd");
    for q in &qs {
        let text = print(&q.node.clone().into_plan(&small));
        let one = |v: VectorOptions| Backend::Vectorized(v.with_threads(1));
        let (r, want) = measure(&text, &small, Backend::Reference, 3)?;
        let (p, a) = measure(&text, &small, one(VectorOptions::portable()), reps)?;
        let (v, b) = measure(&text, &small, one(VectorOptions::default()), reps)?;
        if !want.same_as(&a) || !want.same_as(&b) {
            return Err(format!("{}: backends disagree", q.name).into());
        }
        let (r, p, v) = (stats(&r), stats(&p), stats(&v));
        println!("{:<18}{:>11.3}{:>11.3}{:>11.3}", q.name, r.median, p.median, v.median);
        internal.push(format!(
            "{{\"query\":\"{}\",\"reference_ms\":{},\"portable_ms\":{},\"simd_ms\":{}}}",
            q.name, json(&r), json(&p), json(&v)
        ));
    }

    let plan = queries().iter().find(|q| q.name == "q6_like").unwrap().node.clone().into_plan(&small);
    let (text, bin) = (print(&plan), encode(&plan));
    let per_op = |f: &dyn Fn()| {
        let t = Instant::now();
        (0..20_000).for_each(|_| f());
        t.elapsed().as_secs_f64() * 1e6 / 20_000.0
    };
    let parse_us = per_op(&|| { black_box(parse(black_box(&text)).unwrap()); });
    let decode_us = per_op(&|| { black_box(decode(black_box(&bin)).unwrap()); });
    let validate_us = per_op(&|| { black_box(validate(plan.clone(), &small).unwrap()); });
    println!("\nq6_like plan: text {} B parsed in {parse_us:.2} us, binary {} B decoded in {decode_us:.2} us, validated in {validate_us:.2} us",
        text.len(), bin.len());

    if let Some(out) = opt("--out") {
        let version = duck.map_or(String::from("null"), |d| format!("\"{}\"", d.version));
        let body = format!(
            "{{\n\"cpu\":\"{cpu}\",\"rows\":{rows},\"reps\":{reps},\"threads\":{threads},\"duckdb\":{version},\"dictionaries\":[{}],\n\"jqir\":{{\"text_bytes\":{},\"binary_bytes\":{},\"parse_us\":{parse_us:.3},\"decode_us\":{decode_us:.3},\"validate_us\":{validate_us:.3}}},\n\"queries\":[\n{}\n],\n\"backend_rows\":{small_rows},\"backends\":[\n{}\n]\n}}\n",
            layout.join(","), text.len(), bin.len(), lines.join(",\n"), internal.join(",\n")
        );
        std::fs::write(out, body)?;
    }
    slower.map_or(Ok(()), |s| Err(s.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regressions_need_a_higher_median_and_minimum() {
        let of = |median, min| Stats { median, min, p95: 9.0, max: 9.0, first: 9.0 };
        let earlier = format!("{{\"query\":\"a\",\"jssdb_ms\":{}}}\n{{\"query\":\"b\",\"jssdb_ms\":{}}}", json(&of(2.0, 1.0)), json(&of(4.0, 3.0)));
        let names = |ours: &[(&str, Stats)]| regressions(ours, &earlier, 15.0).map(|r| r.len());
        assert_eq!(names(&[("a", of(2.2, 1.1)), ("b", of(4.0, 3.0))]), Ok(0));
        assert_eq!(names(&[("a", of(2.9, 1.0)), ("b", of(4.1, 9.0))]), Ok(0), "one of the two is noise");
        assert_eq!(names(&[("a", of(2.9, 1.4)), ("new", of(9.0, 9.0))]), Ok(1));
        assert!(names(&[("new", of(9.0, 9.0))]).is_err());
    }
}
