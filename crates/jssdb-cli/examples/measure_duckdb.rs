//! Time the fixed set of queries in `benchmarks/duckdb` on JSSDB and DuckDB, compare the results and compute the average:
//! `measure_duckdb --jssdb EXE --duckdb EXE --dir DIR --out FILE [--set DIR] [--tpch EXTENSION] [--tpch-duckdb EXE] [--threads N] [--reps N] [--area NAME] [--only TEXT] [--small]`
//!
//! docs/comparison-with-duckdb.md says what is measured and how to read it. Both programs run as they do for users: JSSDB as a
//! server with PostgreSQL's protocol, DuckDB as its command line. The time goes from sending the text of a query to its last row.
//! `DIR` keeps the data, about 15 GB, for the next run. `--small` takes a hundredth of the rows, to try the queries.

use postgres::{Client, NoTls, SimpleQueryMessage};
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

type Failure = Box<dyn std::error::Error>;
type Rows = Vec<Vec<String>>;
/// The times in ms of JSSDB and of DuckDB for a query, or what went wrong.
type Measured = Result<[Vec<f64>; 2], String>;

/// An area with its tables, each from the Parquet file of that name, and the memory in MiB for each of the two.
/// JSSDB gets half of it for the columns that it keeps and half for a query, DuckDB all of it as one limit.
const AREAS: [(&str, &[&str], usize); 5] = [
    ("reports", &["sales", "items", "customers"], 6144),
    ("planning", &["sales", "items", "plan"], 6144),
    ("joins", &["customer", "lineitem", "nation", "orders", "part", "partsupp", "region", "supplier"], 6144),
    ("large", &["large", "items", "many_customers"], 800),
    ("changes", &["sales", "items", "customers", "changes", "few_changes", "factors"], 6144),
];
const MARK: &str = "@@@";

#[derive(Default)]
struct Query {
    area: String,
    name: String,
    sql: String,
    before: Option<String>,
    after: Option<String>,
    check: Option<String>,
}

fn slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// Read the file with the queries; its first lines describe the format.
fn queries(text: &str) -> Result<Vec<Query>, Failure> {
    let (mut area, mut all) = (String::new(), Vec::<Query>::new());
    for line in text.lines() {
        let Some(note) = line.strip_prefix("-- ") else {
            if let Some(q) = all.last_mut() {
                q.sql += line;
                q.sql += " ";
            }
            continue;
        };
        let (word, rest) = note.split_once(' ').unwrap_or((note, ""));
        match (word, all.last_mut()) {
            ("area", _) => area = rest.to_string(),
            ("query", _) => all.push(Query { area: area.clone(), name: rest.to_string(), ..Query::default() }),
            ("before", Some(q)) => q.before = Some(rest.to_string()),
            ("after", Some(q)) => q.after = Some(rest.to_string()),
            ("check", Some(q)) => q.check = Some(rest.to_string()),
            (_, None) => {}
            (word, _) => return Err(format!("unknown note '{word}'").into()),
        }
    }
    for q in &mut all {
        q.sql = q.sql.trim().trim_end_matches(';').to_string();
    }
    Ok(all)
}

/// The values of a CSV line. None of the set has a line break.
fn cells(line: &str) -> Vec<String> {
    let (mut out, mut quoted) = (vec![String::new()], false);
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => out.last_mut().expect("one value").push(chars.next().expect("a quote")),
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(String::new()),
            c => out.last_mut().expect("one value").push(c),
        }
    }
    out
}

/// A program that answers one statement after the other.
trait Engine {
    fn run(&mut self, sql: &str) -> Result<Rows, Failure>;
    /// The largest memory of the process in MiB, where the system tells it.
    fn peak(&self) -> Option<usize>;
}

fn peak(process: u32) -> Option<usize> {
    let status = fs::read_to_string(format!("/proc/{process}/status")).ok()?;
    let line = status.lines().find_map(|l| l.strip_prefix("VmHWM:"))?;
    Some(line.split_whitespace().next()?.parse::<usize>().ok()? / 1024)
}

struct Duck {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Duck {
    fn start(exe: &str, db: Option<&Path>) -> Result<Duck, Failure> {
        let mut command = Command::new(exe);
        command.args(["-no-agent", "-batch", "-bail", "-csv", "-noheader", "-nullvalue", "NULL"]).args(db);
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let input = child.stdin.take().ok_or("no input")?;
        let output = BufReader::new(child.stdout.take().ok_or("no output")?);
        Ok(Duck { child, input, output })
    }
}

impl Engine for Duck {
    fn run(&mut self, sql: &str) -> Result<Rows, Failure> {
        write!(self.input, "{sql};\n.print {MARK}\n")?;
        self.input.flush()?;
        let (mut rows, mut line) = (vec![], String::new());
        loop {
            line.clear();
            if self.output.read_line(&mut line)? == 0 {
                return Err(format!("DuckDB ended after: {sql}").into());
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line == MARK {
                return Ok(rows);
            }
            rows.push(cells(line));
        }
    }
    fn peak(&self) -> Option<usize> {
        peak(self.child.id())
    }
}

impl Drop for Duck {
    fn drop(&mut self) {
        let _ = self.input.write_all(b".exit\n");
        let _ = self.input.flush();
        let _ = self.child.wait();
    }
}

struct Jssdb {
    child: Child,
    client: Client,
}

impl Jssdb {
    fn start(exe: &str, data: &Path, files: &Path, memory: usize, threads: usize) -> Result<Jssdb, Failure> {
        let free = || Ok::<_, std::io::Error>(std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?.port().to_string());
        let (port, other, half) = (free()?, free()?, (memory / 2).to_string());
        let mut child = Command::new(exe)
            .args(["serve", "--write", "--data"]).arg(data).arg("--files").arg(files)
            .args(["--postgres", &port, "--port", &other, "--memory", &half, "--cache", &half])
            .args(["--threads", &threads.to_string(), "--timeout", "0"])
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()?;
        let start = Instant::now();
        loop {
            match Client::connect(&format!("host=127.0.0.1 port={port} user=measure dbname=jssdb"), NoTls) {
                Ok(client) => return Ok(Jssdb { child, client }),
                Err(e) if start.elapsed() > Duration::from_secs(60) || child.try_wait()?.is_some() => return Err(e.into()),
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        }
    }
}

impl Engine for Jssdb {
    fn run(&mut self, sql: &str) -> Result<Rows, Failure> {
        let messages = self.client.simple_query(sql).map_err(|e| match e.as_db_error() {
            Some(d) => d.message().to_string(),
            None => e.to_string(),
        })?;
        let row = |m: &SimpleQueryMessage| match m {
            SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| r.get(i).unwrap_or("NULL").to_string()).collect()),
            _ => None,
        };
        Ok(messages.iter().filter_map(row).collect())
    }
    fn peak(&self) -> Option<usize> {
        peak(self.child.id())
    }
}

impl Drop for Jssdb {
    fn drop(&mut self) {
        // Enter ends the server.
        drop(self.child.stdin.take().map(|mut i| i.write_all(b"\n")));
        let _ = self.child.wait();
    }
}

/// Whether two results are the same. Numbers may differ in the last digits, rows of equal rank in their order.
fn same(a: &Rows, b: &Rows) -> bool {
    let cell = |a: &String, b: &String| match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x - y).abs() <= 1e-9 * x.abs().max(y.abs()).max(1e-3),
        _ => a == b,
    };
    let equal = |a: &Rows, b: &Rows| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| cell(a, b)));
    let sorted = |r: &Rows| {
        let mut r = r.clone();
        r.sort_by_key(|r| r.iter().map(|c| c.parse::<f64>().map_or(c.clone(), |v| format!("{v:.6e}"))).collect::<Vec<_>>());
        r
    };
    equal(a, b) || equal(&sorted(a), &sorted(b))
}

/// Median, smallest and largest.
fn spread(times: &[f64]) -> (f64, f64, f64) {
    let mut v = times.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    ((v[(n - 1) / 2] + v[n / 2]) / 2.0, v[0], v[n - 1])
}

fn mean(ratios: &[f64]) -> f64 {
    (ratios.iter().map(|r| r.ln()).sum::<f64>() / ratios.len() as f64).exp()
}

struct Setup {
    dir: PathBuf,
    jssdb: String,
    duckdb: String,
    rows: usize,
    threads: usize,
    reps: usize,
}

impl Setup {
    fn duck(&self, area: &str, memory: usize) -> Result<Duck, Failure> {
        let mut d = Duck::start(&self.duckdb, Some(&self.dir.join(format!("{area}.duckdb"))))?;
        let temp = slashes(&self.dir.join("duckdb-temp"));
        d.run(&format!("SET threads={}; SET memory_limit='{memory}MiB'; SET temp_directory='{temp}'", self.threads))?;
        Ok(d)
    }

    fn server(&self, area: &str, memory: usize) -> Result<Jssdb, Failure> {
        Jssdb::start(&self.jssdb, &self.dir.join(format!("{area}.jssdb")), &self.dir, memory, self.threads)
    }

    /// Both databases of an area, made anew, because a run may have changed them or the format may be another.
    fn load(&self, area: &str, tables: &[&str], memory: usize) -> Result<(), Failure> {
        let (ours, theirs) = (self.dir.join(format!("{area}.jssdb")), self.dir.join(format!("{area}.duckdb")));
        let _ = fs::remove_dir_all(&ours);
        let _ = fs::remove_file(&theirs);
        fs::create_dir_all(&ours)?;
        let (mut j, mut d) = (self.server(area, memory.max(4096))?, self.duck(area, memory.max(4096))?);
        for t in tables {
            j.run(&format!("CREATE TABLE {t} AS FROM '{t}.parquet'"))?;
            d.run(&format!("CREATE TABLE {t} AS FROM '{}'", slashes(&self.dir.join(format!("{t}.parquet")))))?;
        }
        d.run("CHECKPOINT")?;
        Ok(())
    }

    /// Runs the queries of an area in rounds.
    fn measure(&self, area: &str, memory: usize, queries: &[&Query]) -> Result<Vec<Measured>, Failure> {
        let (mut j, mut d) = (self.server(area, memory)?, self.duck(area, memory)?);
        let here = slashes(&self.dir) + "/";
        let fill = |sql: &str, files: &str| sql.replace("$FILES/", files).replace("$HALF", &(self.rows / 2).to_string());
        let mut all: Vec<Measured> = queries.iter().map(|_| Ok([vec![], vec![]])).collect();
        // The first round warms up and compares the results.
        for round in 0..=self.reps {
            for (q, out) in queries.iter().zip(&mut all) {
                let Ok(times) = out else { continue };
                let mut results = [vec![], vec![]];
                let mut failed = None;
                // Who goes first changes from round to round.
                for who in [round % 2, 1 - round % 2] {
                    let (engine, files): (&mut dyn Engine, &str) = if who == 0 { (&mut j, "") } else { (&mut d, &here) };
                    let mut steps = || -> Result<(f64, Rows), Failure> {
                        if let Some(sql) = &q.before {
                            engine.run(&fill(sql, files))?;
                        }
                        let sql = fill(&q.sql, files);
                        let start = Instant::now();
                        let mut rows = engine.run(&sql)?;
                        let time = start.elapsed().as_secs_f64() * 1e3;
                        if let (Some(sql), 0) = (&q.check, round) {
                            rows = engine.run(sql)?;
                        }
                        if let Some(sql) = &q.after {
                            engine.run(sql)?;
                        }
                        Ok((time, rows))
                    };
                    match steps() {
                        Ok((time, rows)) => {
                            results[who] = rows;
                            if round > 0 {
                                times[who].push(time);
                            }
                        }
                        // DuckDB ends with its first error, so only JSSDB can go on.
                        Err(e) if who == 0 => failed = Some(format!("failed: {e}").replace(['\n', '\t'], " ")),
                        Err(e) => return Err(format!("{area}/{}: {e}", q.name).into()),
                    }
                }
                if failed.is_none() && round == 0 && !same(&results[0], &results[1]) {
                    eprintln!("{area}/{} differs:\n  JSSDB  {:?}\n  DuckDB {:?}", q.name, results[0].iter().take(3).collect::<Vec<_>>(), results[1].iter().take(3).collect::<Vec<_>>());
                    failed = Some("differs from DuckDB".into());
                }
                if let Some(e) = failed {
                    *out = Err(e);
                }
            }
        }
        if let (Some(a), Some(b)) = (j.peak(), d.peak()) {
            eprintln!("{area}: largest memory JSSDB {a} MiB, DuckDB {b} MiB");
        }
        Ok(all)
    }
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().collect();
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let need = |name: &str| get(name).ok_or(format!("{name} is missing"));
    let small = args.iter().any(|a| a == "--small");
    let (rows, large, scale) = if small { (100_000, 600_000, "0.05") } else { (10_000_000, 60_000_000, "5") };
    fs::create_dir_all(need("--dir")?)?;
    let setup = Setup {
        dir: fs::canonicalize(need("--dir")?)?.join(if small { "small" } else { "full" }),
        jssdb: need("--jssdb")?,
        duckdb: need("--duckdb")?,
        rows,
        threads: get("--threads").map_or(Ok(std::thread::available_parallelism()?.get()), |v| v.parse())?,
        reps: get("--reps").map_or(Ok(5), |v| v.parse::<usize>())?.max(1),
    };
    // Windows writes canonical paths in a form that DuckDB does not know.
    let setup = Setup { dir: PathBuf::from(slashes(&setup.dir).trim_start_matches("//?/")), ..setup };
    let (set, out) = (PathBuf::from(get("--set").unwrap_or("benchmarks/duckdb".into())), need("--out")?);
    fs::create_dir_all(&setup.dir)?;

    let made = setup.dir.join("joins.csv");
    if !made.exists() {
        eprintln!("making the data in {}", setup.dir.display());
        let here = slashes(&setup.dir);
        let mut d = Duck::start(&setup.duckdb, None)?;
        d.run(&format!("SET temp_directory='{here}/duckdb-temp'"))?;
        let script = fs::read_to_string(set.join("data.sql"))?;
        d.run(&script.replace("$ROWS", &rows.to_string()).replace("$LARGE", &large.to_string()).replace("$DIR", &here))?;
        // TPC-H's license does not allow its queries and data to be part of this repository, so they come from DuckDB.
        let mut d = Duck::start(&get("--tpch-duckdb").unwrap_or(setup.duckdb.clone()), None)?;
        d.run(&get("--tpch").map_or("INSTALL tpch; LOAD tpch".into(), |e| format!("LOAD '{e}'")))?;
        d.run(&format!("CALL dbgen(sf={scale})"))?;
        for t in AREAS[2].1 {
            d.run(&format!("COPY {t} TO '{here}/{t}.parquet' (FORMAT parquet)"))?;
        }
        // The file comes last, so that broken data are not taken for complete.
        d.run(&format!("COPY (SELECT replace(query, chr(10), ' ') FROM tpch_queries() ORDER BY query_nr) TO '{here}/joins.csv' (FORMAT csv, HEADER false, DELIMITER '|', QUOTE '', ESCAPE '')"))?;
    }

    let mut all = queries(&fs::read_to_string(set.join("queries.sql"))?)?;
    for (i, line) in fs::read_to_string(&made)?.lines().enumerate() {
        all.push(Query { area: "joins".into(), name: format!("q{}", i + 1), sql: line.trim().trim_end_matches(';').into(), ..Query::default() });
    }
    let version = Command::new(&setup.duckdb).args(["-no-agent", "--version"]).output()?;
    let version = String::from_utf8_lossy(&version.stdout).split_whitespace().next().unwrap_or("?").to_string();
    let ours = Command::new(&setup.jssdb).arg("version").output()?;
    let mut tsv = format!("meta\t{}\tDuckDB {version}\t{} threads\t{} runs\t{rows} and {large} rows, scale {scale}\n",
        String::from_utf8_lossy(&ours.stdout).trim(), setup.threads, setup.reps);
    tsv += "area\tquery\tratio\tjssdb_ms\tjssdb_min\tjssdb_max\tduckdb_ms\tduckdb_min\tduckdb_max\n";
    print!("{tsv}");

    let (area, only) = (get("--area"), get("--only"));
    let (mut means, mut ratios, mut slow, mut wrong, mut faster) = (vec![], vec![], vec![], vec![], 0);
    for (name, tables, memory) in AREAS {
        if area.as_ref().is_some_and(|a| a != name) {
            continue;
        }
        let chosen: Vec<&Query> = all.iter().filter(|q| q.area == name && only.as_ref().is_none_or(|o| q.name.contains(o))).collect();
        if chosen.is_empty() {
            continue;
        }
        setup.load(name, tables, memory)?;
        let mut here = vec![];
        for (q, times) in chosen.iter().zip(setup.measure(name, memory, &chosen)?) {
            let mut line = format!("{name}\t{}", q.name);
            match times {
                Err(e) => {
                    write!(line, "\t{e}")?;
                    wrong.push(format!("{name}/{}", q.name));
                }
                Ok([j, d]) => {
                    let (j, d) = (spread(&j), spread(&d));
                    let ratio = j.0 / d.0;
                    write!(line, "\t{ratio:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}", j.0, j.1, j.2, d.0, d.1, d.2)?;
                    here.push(ratio);
                    faster += usize::from(ratio < 1.0);
                    if ratio > 2.0 {
                        slow.push(format!("{name}/{} {ratio:.1}", q.name));
                    }
                }
            }
            println!("{line}");
            tsv += &(line + "\n");
        }
        if !here.is_empty() {
            means.push((name, mean(&here)));
            ratios.extend(here);
        }
    }

    let mut end = String::from("summary\tarea\tratio\n");
    for (name, m) in &means {
        writeln!(end, "summary\t{name}\t{m:.2}")?;
    }
    if !means.is_empty() {
        writeln!(end, "summary\taverage of the areas\t{:.2}", mean(&means.iter().map(|m| m.1).collect::<Vec<_>>()))?;
        writeln!(end, "summary\taverage of all queries\t{:.2}", mean(&ratios))?;
    }
    writeln!(end, "summary\tJSSDB faster\t{faster} of {}", ratios.len())?;
    writeln!(end, "summary\tmore than twice as long\t{}\t{}", slow.len(), slow.join(", "))?;
    writeln!(end, "summary\tno result\t{}\t{}", wrong.len(), wrong.join(", "))?;
    print!("{end}");
    fs::write(&out, tsv + &end)?;
    Ok(())
}
