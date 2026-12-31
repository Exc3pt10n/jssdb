//! Time the 22 queries of TPC-H on JSSDB and DuckDB and compare the results:
//! `measure_tpch --duckdb EXE --dir DIR --out FILE [--tpch EXTENSION] [--scale N] [--reps N] [--threads N] [--without-duckdb]`
//!
//! DuckDB's extension `tpch` provides data and queries, because the license of TPC-H does not
//! allow them to be part of this repository. `DIR` keeps the data for the next run. The numbers are no TPC-H
//! results: there is no refresh, no throughput test and no audit.
//!
//! Every query runs once uncounted, then all of them in turn, so that a short disturbance does not
//! hit all runs of one query. The time of JSSDB goes from SQL to rows; that of DuckDB is `total_time` of its
//! profile. On Windows JSSDB uses mimalloc,
//! unless built with the feature `system-allocator`.

#[path = "../../jssdb-sql/tests/common/mod.rs"]
mod common;

use jssdb_engine::{Engine, EngineOptions};
use jssdb_execution::QueryResult;
use jssdb_jqir::validate;
use jssdb_parquet::{Options, read_parquet};
use jssdb_storage::Database;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

#[cfg(all(windows, not(feature = "system-allocator")))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

type Failure = Box<dyn std::error::Error>;

const TABLES: [&str; 8] = ["customer", "lineitem", "nation", "orders", "part", "partsupp", "region", "supplier"];

/// Median, smallest and largest time in ms.
struct Times(f64, f64, f64);

impl Times {
    fn new(mut v: Vec<f64>) -> Times {
        v.sort_by(f64::total_cmp);
        let n = v.len();
        Times((v[(n - 1) / 2] + v[n / 2]) / 2.0, v[0], v[n - 1])
    }
}

fn duckdb(exe: &str, script: &str) -> Result<String, Failure> {
    use std::io::Write;
    let mut child = std::process::Command::new(exe)
        .args(["-no-agent", "-batch", "-bail"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().ok_or("no input")?;
    let script = script.to_string();
    let writer = std::thread::spawn(move || stdin.write_all(script.as_bytes()));
    let out = child.wait_with_output()?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(format!("DuckDB failed: {}", out.status).into());
    }
    Ok(String::from_utf8(out.stdout)?)
}

/// The script that loads the data, the same for timing and for the results.
fn tables(dir: &Path, threads: usize) -> String {
    let load = |t: &&str| format!("CREATE TABLE {t} AS SELECT * FROM '{}';\n", slashes(&dir.join(format!("{t}.parquet"))));
    format!("SET threads={threads};\n") + &TABLES.iter().map(load).collect::<String>()
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn time_duckdb(exe: &str, dir: &Path, queries: &[String], reps: usize, threads: usize) -> Result<Vec<Times>, Failure> {
    let profile = |i: usize, r: usize| dir.join(format!("profile-{i}-{r}.json"));
    let mut script = String::from(".mode csv\n") + &tables(dir, threads) + "SET enable_profiling='json';\n";
    for r in 0..=reps {
        for (i, q) in queries.iter().enumerate() {
            writeln!(script, "SET profiling_output='{}';\n{q};", slashes(&profile(i, r)))?;
        }
    }
    duckdb(exe, &script)?;
    let mut all = vec![];
    for i in 0..queries.len() {
        let mut times = vec![];
        for r in 0..=reps {
            let json = std::fs::read_to_string(profile(i, r))?;
            let total = json.split("\"query\": {").nth(1).and_then(|t| t.split("\"total_time\":").nth(1));
            let total = total.and_then(|t| t.split([',', '\n', '}']).next()?.trim().parse::<f64>().ok());
            times.push(total.ok_or("no query.total_time in DuckDB's profile")? * 1e3);
            std::fs::remove_file(profile(i, r))?;
        }
        all.push(Times::new(times.split_off(1)));
    }
    Ok(all)
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().collect();
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let number = |name: &str, default: usize| get(name).map_or(Ok(default), |v| v.parse::<usize>());
    let (reps, threads) = (number("--reps", 10)?.max(1), number("--threads", 16)?);
    let scale = get("--scale").unwrap_or_else(|| "1".into());
    let exe = get("--duckdb").ok_or("--duckdb is missing")?;
    let dir = Path::new(&get("--dir").ok_or("--dir is missing")?).join(format!("sf{scale}"));
    let out = get("--out").ok_or("--out is missing")?;
    let allocator = if cfg!(all(windows, not(feature = "system-allocator"))) { "mimalloc" } else { "system" };

    let file = dir.join("queries.csv");
    if !file.exists() {
        std::fs::create_dir_all(&dir)?;
        let load = get("--tpch").map_or("INSTALL tpch;\nLOAD tpch;\n".into(), |e| format!("LOAD '{e}';\n"));
        let mut script = format!("{load}CALL dbgen(sf={scale});\n");
        for t in TABLES {
            writeln!(script, "COPY {t} TO '{}' (FORMAT parquet);", slashes(&dir.join(format!("{t}.parquet"))))?;
        }
        script += ".mode csv\n.print @@@\nSELECT replace(query, chr(10), ' ') AS query FROM tpch_queries() ORDER BY query_nr;\n";
        let text = duckdb(&exe, &script)?;
        // The file comes last, so that broken data are not taken for complete.
        std::fs::write(&file, text.split("@@@").nth(1).ok_or("no queries")?.trim_start())?;
    }
    let query = |line: &str| common::cells(line)[0].trim().trim_end_matches(';').to_string();
    let queries: Vec<String> = std::fs::read_to_string(&file)?.lines().skip(1).map(query).collect();
    if queries.len() != 22 {
        return Err(format!("{} queries instead of 22", queries.len()).into());
    }

    // The helper of the SQL tests reads the path of DuckDB from the environment.
    let theirs = common::duckdb(tables(&dir, threads), &queries).ok_or("set JSSDB_DUCKDB to the path of DuckDB too")?;
    let duck = match args.iter().any(|a| a == "--without-duckdb") {
        true => None,
        false => Some(time_duckdb(&exe, &dir, &queries, reps, threads)?),
    };

    let start = Instant::now();
    let mut db = Database::default();
    for t in TABLES {
        let table = read_parquet(std::fs::File::open(dir.join(format!("{t}.parquet")))?, &Options::default())?;
        println!("{t}: {} rows", table.rows());
        db.insert(t, table);
    }
    db.encode_text();
    db.narrow_numbers();
    println!("loaded in {:.1} s", start.elapsed().as_secs_f64());
    let engine = Engine::new(EngineOptions { threads, gpu: false, ..Default::default() });
    engine.refresh(&db);

    let run = |sql: &str| -> Result<(f64, QueryResult), Failure> {
        let start = Instant::now();
        let query = jssdb_sql::compile(sql, &db).map_err(|e| e.to_string())?;
        let plan = validate(query.plan.clone(), &db)?;
        let (mut result, _) = engine.execute(&plan, &db)?;
        query.strip_hidden(&mut result.schema, &mut result.rows);
        Ok((start.elapsed().as_secs_f64() * 1e3, result))
    };
    // The uncounted round also checks the results.
    let mut problems = vec![None; queries.len()];
    for (i, sql) in queries.iter().enumerate() {
        match run(sql) {
            Err(e) => problems[i] = Some(e.to_string()),
            Ok((_, r)) => {
                let same = std::panic::catch_unwind(|| common::assert_agree("", &r, &theirs[i]));
                problems[i] = same.err().map(|_| "differs from DuckDB".to_string());
            }
        }
    }
    let mut times = vec![vec![]; queries.len()];
    for _ in 0..reps {
        for (i, sql) in queries.iter().enumerate() {
            if problems[i].is_none() {
                // A query close to the memory limit may fail in some runs only.
                match run(sql) {
                    Ok((time, _)) => times[i].push(time),
                    Err(e) => problems[i] = Some(e.to_string()),
                }
            }
        }
    }

    let mut tsv = format!("meta\ttpch-like\tscale {scale}\t{threads} threads\t{reps} runs\t{allocator}\n");
    tsv += "query\tjssdb_ms\tjssdb_min\tjssdb_max\tduckdb_ms\tduckdb_min\tduckdb_max\n";
    let (mut ratios, mut sums) = (vec![], (0.0, 0.0));
    for (i, times) in times.into_iter().enumerate() {
        write!(tsv, "q{}", i + 1)?;
        match &problems[i] {
            Some(p) => write!(tsv, "\t{}\t\t", p.replace(['\t', '\n'], " "))?,
            None => {
                let Times(m, a, b) = Times::new(times);
                write!(tsv, "\t{m:.2}\t{a:.2}\t{b:.2}")?;
                if let Some(d) = &duck {
                    ratios.push(m / d[i].0);
                    sums = (sums.0 + m, sums.1 + d[i].0);
                }
            }
        }
        match &duck {
            Some(d) => writeln!(tsv, "\t{:.2}\t{:.2}\t{:.2}", d[i].0, d[i].1, d[i].2)?,
            None => writeln!(tsv, "\t\t\t")?,
        }
    }
    std::fs::write(&out, &tsv)?;
    print!("{tsv}");
    if !ratios.is_empty() {
        let mean = (ratios.iter().map(|r| r.ln()).sum::<f64>() / ratios.len() as f64).exp();
        let faster = ratios.iter().filter(|r| **r < 1.0).count();
        println!("{} queries: JSSDB {:.0} ms, DuckDB {:.0} ms, geometric mean of the ratios {mean:.2}, JSSDB faster in {faster}", ratios.len(), sums.0, sums.1);
    }
    Ok(())
}
