//! jssdb-experiment check   --csv FILE --queries FILE --duckdb EXE --db FILE [--threads N]
//! jssdb-experiment measure --workload hits|positive|negative [--csv FILE --queries FILE] [--rows N] [--threads N] [--reps N] --out FILE
//! jssdb-experiment judge   FILE
//!
//! Stage 1 of `docs/experiments/joint-choice.md`.
#![forbid(unsafe_code)]

use jssdb_execution::QueryResult;
use jssdb_experiment::choose::{Layout, judge};
use jssdb_experiment::layout::{Text, load_csv, sorted, with_text};
use jssdb_experiment::queries::{self, Query};
use jssdb_experiment::run::{Bench, Kernel};
use jssdb_jqir::{ValidatedPlan, validate};
use jssdb_storage::Table;
use jssdb_types::Value;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// The allocator of Windows makes 16 threads that grow many small vectors wait for each other. That
/// slowed the kernels down unequally and made their times jump.
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

type Failure = Box<dyn std::error::Error>;

struct Args(Vec<String>);

impl Args {
    fn get(&self, name: &str) -> Option<&str> {
        self.0.iter().position(|a| a == name).and_then(|i| self.0.get(i + 1)).map(String::as_str)
    }
    fn need(&self, name: &str) -> Result<&str, Failure> {
        self.get(name).ok_or_else(|| format!("{name} is missing").into())
    }
    fn number(&self, name: &str, default: usize) -> Result<usize, Failure> {
        self.get(name).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{name}: '{v}' is no number").into()))
    }
}

fn main() -> Result<(), Failure> {
    let args = Args(std::env::args().skip(1).collect());
    match args.0.first().map(String::as_str) {
        Some("check") => check(&args),
        Some("measure") => measure(&args),
        Some("judge") => {
            let file = args.0.get(1).ok_or("judge needs a file")?;
            print!("{}", report(&std::fs::read_to_string(file)?)?);
            Ok(())
        }
        _ => Err("usage: check | measure | judge, see the top of main.rs".into()),
    }
}

fn hits(args: &Args) -> Result<Table, Failure> {
    let file = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(args.need("--csv")?)?);
    let mut t = load_csv(file, &queries::HITS_TEXT)?;
    t.encode_text("hits");
    Ok(t)
}

fn hits_queries(args: &Args) -> Result<Vec<Query>, Failure> {
    Ok(queries::load(&std::fs::read_to_string(args.need("--queries")?)?)?)
}

fn compile(sql: &str, bench: &Bench) -> Result<(jssdb_sql::Query, ValidatedPlan), Failure> {
    let query = jssdb_sql::compile(sql, bench.db()).map_err(|e| format!("{sql}: {e}"))?;
    let plan = validate(query.plan.clone(), bench.db())?;
    Ok((query, plan))
}

/// Compare every kernel that supports a query with DuckDB on the same data.
fn check(args: &Args) -> Result<(), Failure> {
    let (exe, file) = (args.need("--duckdb")?, args.need("--db")?);
    let threads = args.number("--threads", 16)?;
    let table = with_text(&hits(args)?, Text::All, threads)?;
    // Sorted by a common key, so that every kernel gets its chance.
    let column = table.schema().index_of("UserID").ok_or("no UserID")?;
    let mut bench = Bench::new("hits", sorted(&table, column, threads)?, Some(column), threads);
    bench.set_narrow(true);
    let mut wrong = 0;
    for q in &hits_queries(args)? {
        let out = std::process::Command::new(exe).args(["-readonly", "-csv", "-noheader", file, &q.original]).output()?;
        if !out.status.success() {
            return Err(format!("{}: {}", q.name, String::from_utf8_lossy(&out.stderr)).into());
        }
        let theirs = records(&String::from_utf8(out.stdout)?);
        let (query, plan) = compile(&q.sql, &bench)?;
        let mut ran = vec![];
        for k in Kernel::ALL {
            let Some((mut r, ..)) = bench.run(k, &plan)? else { continue };
            query.strip_hidden(&mut r.schema, &mut r.rows);
            ran.push(k.name());
            if !agrees(&r, &theirs) {
                wrong += 1;
                println!("{}: {} differs from DuckDB", q.name, k.name());
            }
        }
        println!("{}: {} rows, {}", q.name, theirs.len(), ran.join(", "));
    }
    if wrong > 0 {
        return Err(format!("{wrong} results differ").into());
    }
    println!("all results agree");
    Ok(())
}

/// Split CSV output into fields.
fn records(csv: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut field, mut quoted) = (vec![], vec![], String::new(), false);
    let mut chars = csv.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => field.extend(chars.next()),
            '"' => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            c => field.push(c),
        }
    }
    rows
}

fn agrees(ours: &QueryResult, theirs: &[Vec<String>]) -> bool {
    let same = |v: &Value, s: &String| match v {
        Value::Float64(x) => s.parse::<f64>().is_ok_and(|y| (x - y).abs() <= 1e-9 * x.abs().max(1.0)),
        Value::Int64(x) => s.parse::<f64>().is_ok_and(|y| y as i64 == *x) || s.parse() == Ok(*x),
        Value::Utf8(x) => x == s,
        _ => false,
    };
    let row = |(a, b): (&Vec<Value>, &Vec<String>)| a.len() == b.len() && a.iter().zip(b).all(|(v, s)| same(v, s));
    // The order is part of a result only if the query asks for one; then both break ties alike.
    let ordered = |rows: &[Vec<Value>]| rows.len() == theirs.len() && rows.iter().zip(theirs).all(row);
    ordered(&ours.rows)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// What a pass found out about one layout or pair, in the order of the first pass.
#[derive(Default)]
struct Found {
    layouts: Vec<(String, Vec<f64>, usize)>,
    pairs: Vec<Pair>,
}

struct Pair {
    layout: String,
    query: String,
    kernel: Kernel,
    compiling: Vec<f64>,
    times: Vec<f64>,
}

impl Found {
    fn layout(&mut self, name: String, build: f64, bytes: usize) {
        match self.layouts.iter_mut().find(|l| l.0 == name) {
            Some(l) => l.1.push(build),
            None => self.layouts.push((name, vec![build], bytes)),
        }
    }

    fn pair(&mut self, layout: &str, query: &str, kernel: Kernel) -> &mut Pair {
        let at = self.pairs.iter().position(|p| p.layout == layout && p.query == query && p.kernel == kernel);
        let at = at.unwrap_or_else(|| {
            self.pairs.push(Pair { layout: layout.into(), query: query.into(), kernel, compiling: vec![], times: vec![] });
            self.pairs.len() - 1
        });
        &mut self.pairs[at]
    }

    /// The file for `judge`. Conversions count with the median of the first three.
    fn write(&self, meta: &str) -> Result<String, Failure> {
        let mut out = meta.to_string();
        let pairs = |layout: &str| -> Result<String, Failure> {
            let mut s = String::new();
            for p in self.pairs.iter().filter(|p| p.layout == layout) {
                let (least, most) = p.times.iter().fold((f64::MAX, 0f64), |(a, b), t| (a.min(*t), b.max(*t)));
                let (c, m) = (median(p.compiling.clone()), median(p.times.clone()));
                writeln!(s, "time\t{layout}\t{}\t{}\t{c:.4}\t{m:.4}\t{least:.4}\t{most:.4}", p.query, p.kernel.name())?;
            }
            Ok(s)
        };
        for (name, builds, bytes) in &self.layouts {
            writeln!(out, "layout\t{name}\t{:.4}\t{bytes}", median(builds.iter().copied().take(3).collect()))?;
            out += &pairs(name)?;
        }
        Ok(out + &pairs("again")? + "end\n")
    }
}

fn measure(args: &Args) -> Result<(), Failure> {
    let (threads, reps) = (args.number("--threads", 16)?, args.number("--reps", 10)?.max(1));
    let mut found = Found::default();
    let workload = args.need("--workload")?;
    let (name, start, qs, sorts): (_, _, Vec<Query>, &[&str]) = match workload {
        "hits" => ("hits", hits(args)?, hits_queries(args)?, &queries::HITS_SORTS),
        "positive" | "negative" => {
            let table = queries::control(args.number("--rows", 10_000_000)?)?;
            let qs = if workload == "positive" { queries::positive() } else { queries::negative() };
            ("control", table, qs, &queries::CONTROL_SORTS)
        }
        _ => return Err("unknown workload".into()),
    };
    // Without text there is nothing to choose about it.
    let texts: &[Text] = if name == "hits" { &Text::ALL } else { &Text::ALL[..1] };
    let meta = format!("meta\t{workload}\t{}\t{threads}\t{reps}\n", start.rows());
    let path = args.need("--out")?;
    let mut expected: Vec<QueryResult> = vec![];

    let clock = Instant::now();
    let mut runs = String::new();
    let mut time = |bench: &Bench, layout: &str, kernels: &[Kernel], found: &mut Found| -> Result<(), Failure> {
        // Memory freed while converting keeps the system busy for a moment.
        std::thread::sleep(Duration::from_secs(1));
        let begin = Instant::now();
        let mut pairs = vec![];
        for (i, q) in qs.iter().enumerate() {
            let (_, plan) = compile(&q.sql, bench)?;
            for k in kernels {
                // The first run compiles and warms up. Its result is checked, not its time.
                let Some((result, compiling, _)) = bench.run(*k, &plan)? else { continue };
                if expected.len() == i {
                    expected.push(result);
                } else if !result.same_as(&expected[i]) {
                    return Err(format!("{} on {layout}, {}: wrong result", q.name, k.name()).into());
                }
                pairs.push((q, *k, plan.clone(), ms(compiling)));
            }
        }
        // After a pause the processor needs a moment to get back to speed. The controls would be over by then.
        while !pairs.is_empty() && begin.elapsed() < Duration::from_secs(1) {
            for (_, k, plan, _) in &pairs {
                bench.run(*k, plan)?;
            }
        }
        for (q, k, plan, compiling) in pairs {
            let at = ms(clock.elapsed());
            let (_, _, elapsed) = bench.run(k, &plan)?.ok_or("a kernel changed its mind")?;
            let pair = found.pair(layout, &q.name, k);
            pair.compiling.push(compiling);
            pair.times.push(ms(elapsed));
            writeln!(runs, "{at:.1}\t{layout}\t{}\t{}\t{:.4}", q.name, k.name(), ms(elapsed))?;
        }
        Ok(std::fs::write(format!("{path}.runs"), &runs)?)
    };

    let narrow = [Kernel::Packed, Kernel::Ordered];
    // Three rounds over all queries that are not counted. Without them the first queries run in a
    // cold process, and the start layout looks slower at the beginning than at the end.
    let warm = Bench::new(name, start.clone(), None, threads);
    for _ in 0..3 {
        time(&warm, "warm-up", &Kernel::ALL, &mut Found::default())?;
    }
    drop(warm);
    // One counted run per pass, not ten in a row: the time of a pair can stay on another level for as
    // long as a layout is in use, so runs next to each other say little more than one. Each pass starts
    // with another layout, so that none always has the same place.
    for pass in 1..=reps {
        for text in texts.iter().cycle().skip(pass - 1).take(texts.len()) {
            let sorts = std::iter::once(None).chain(sorts.iter().map(Some));
            for sort in sorts.clone().cycle().skip(pass - 1).take(sorts.count()) {
                let column = sort.map(|s| start.schema().index_of(s).ok_or("no such sort column")).transpose()?;
                // Converted anew for every order: keeping the table in between needs too much memory.
                let since = Instant::now();
                let encoded = if matches!(text, Text::Rule) { None } else { Some(with_text(&start, *text, threads)?) };
                let text_ms = if encoded.is_some() { ms(since.elapsed()) } else { 0.0 };
                let since = Instant::now();
                let (table, sort_ms) = match (column, encoded) {
                    (None, None) => (start.clone(), 0.0),
                    (None, Some(t)) => (t, 0.0),
                    (Some(c), t) => (sorted(t.as_ref().unwrap_or(&start), c, threads)?, ms(since.elapsed())),
                };
                let bytes: usize = table.columns().iter().map(|c| c.heap_bytes()).sum();
                let mut bench = Bench::new(name, table, column, threads);
                let label = format!("{}/{}", sort.unwrap_or(&"loaded"), text.name());
                let build = text_ms + sort_ms;
                found.layout(format!("{label}/64"), build, bytes);
                time(&bench, &format!("{label}/64"), &Kernel::ALL, &mut found)?;
                let since = Instant::now();
                bench.set_narrow(true);
                let narrow_ms = ms(since.elapsed());
                found.layout(format!("{label}/narrow"), build + narrow_ms, bytes + bench.narrow_bytes());
                time(&bench, &format!("{label}/narrow"), &narrow, &mut found)?;
            }
        }
        let bench = Bench::new(name, start.clone(), None, threads);
        time(&bench, "again", &Kernel::ALL, &mut found)?;
        let sum = |l: &str| found.pairs.iter().filter(|p| p.layout == l).filter_map(|p| p.times.last()).sum::<f64>();
        eprintln!("pass {pass}: start layout {:.1} ms, again {:.1} ms", sum(&found.layouts[0].0), sum("again"));
    }
    let out = found.write(&meta)?;
    std::fs::write(path, &out)?;
    print!("{}", report(&out)?);
    Ok(())
}

/// Read a file of `measure` and apply the rules.
fn report(text: &str) -> Result<String, Failure> {
    if !text.ends_with("end\n") {
        return Err("the measurement did not finish".into());
    }
    let (mut layouts, mut names): (Vec<Layout>, Vec<String>) = (vec![], vec![]);
    let (mut again, mut meta) = (0.0, vec![]);
    let broken = || Failure::from("broken line");
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f[..] {
            ["meta", ..] => meta = f,
            ["layout", name, build, _bytes] => {
                let mut l = Layout { name: name.into(), build: build.parse()?, times: vec![Default::default(); names.len()] };
                // The old backends run on the 64-bit columns next to the narrow ones.
                if let Some(wide) = name.strip_suffix("narrow").map(|n| format!("{n}64")) {
                    l.times = layouts.iter().find(|l| l.name == wide).ok_or_else(broken)?.times.clone();
                    for q in &mut l.times {
                        q.retain(|k, _| !Kernel::ALL[*k].reads_narrow());
                    }
                }
                layouts.push(l);
            }
            ["time", layout, query, kernel, compile, median, _, _] => {
                let kernel = Kernel::parse(kernel).ok_or_else(broken)? as usize;
                let times = (compile.parse()?, median.parse::<f64>()?);
                if layout == "again" {
                    again += times.1;
                    continue;
                }
                let q = names.iter().position(|n| n == query).unwrap_or(names.len());
                if q == names.len() {
                    names.push(query.into());
                }
                let l = layouts.iter_mut().find(|l| l.name == layout).ok_or_else(broken)?;
                l.times.resize(names.len().max(l.times.len()), Default::default());
                l.times[q].insert(kernel, times);
            }
            ["end"] => {}
            _ => return Err(broken()),
        }
    }
    let ["meta", workload, rows, threads, reps] = meta[..] else { return Err(broken()) };
    let mut s = format!("{workload}: {rows} rows, {threads} threads, {reps} runs each, {} layouts\n", layouts.len());
    let first: f64 = layouts.first().ok_or_else(broken)?.times.iter().flat_map(|q| q.values()).map(|t| t.1).sum();
    let drift = (again / first - 1.0) * 100.0;
    let quiet = drift.abs() <= 2.0;
    writeln!(s, "start layout measured again at the end of every pass: {drift:+.1}%{}", if quiet { "" } else { "  TOO NOISY, DOES NOT COUNT" })?;
    for passes in [10.0, 100.0, 1000.0] {
        let v = judge(&layouts, names.len(), passes);
        writeln!(s, "\n{passes} passes, seconds including conversion")?;
        let mut line = |what: &str, p: &jssdb_experiment::choose::Plan| {
            let mut count = [0; 4];
            p.kernels.iter().for_each(|k| count[*k] += 1);
            let used: Vec<String> = Kernel::ALL.iter().zip(count).filter(|(_, n)| *n > 0)
                .map(|(k, n)| format!("{n} {}", k.name())).collect();
            writeln!(s, "  {what:<10}{:>10.3}  {:<22}{}", p.cost / 1e3, layouts[p.layout].name, used.join(", "))
        };
        line("start", &v.start)?;
        line("separate", &v.separate.1)?;
        line("joint", &v.joint)?;
        writeln!(s, "  separate is: {}", v.separate.0)?;
        writeln!(s, "  joint saves {:.1}%, without {} {:.1}%", v.gain * 100.0, names[v.top_query], v.gain_without * 100.0)?;
        if passes == 100.0 {
            let (ok, bad) = match workload {
                "positive" => (v.gain >= 0.10, "CONTROL FAILED"),
                "negative" => (v.gain < 0.02, "CONTROL FAILED"),
                _ => (v.gain >= 0.15 && v.gain_without >= 0.08, "STOP"),
            };
            let good = if workload == "hits" { "GO ON TO STAGE 2" } else { "control passed" };
            writeln!(s, "  verdict: {}", if !quiet { "none, too noisy" } else if ok { good } else { bad })?;
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_are_applied_to_a_file() {
        let file = |ordered: f64, again: f64, end: &str| {
            let mut s = "meta\thits\t1\t1\t1\nlayout\tloaded/rule/64\t0\t1\n".to_string();
            let time = |l: &str, q: &str, k: &str, t: f64| format!("time\t{l}\t{q}\t{k}\t0\t{t}\t{t}\t{t}\n");
            s += &(time("loaded/rule/64", "q1", "vectorized", 10.0) + &time("loaded/rule/64", "q2", "vectorized", 10.0));
            s += "layout\tu/rule/64\t100\t1\n";
            for q in ["q1", "q2"] {
                s += &(time("u/rule/64", q, "vectorized", 11.0) + &time("u/rule/64", q, "ordered", ordered));
            }
            s += "layout\tu/rule/narrow\t150\t1\n";
            s += &time("u/rule/narrow", "q1", "ordered", ordered);
            s + &time("again", "q1", "vectorized", again) + end
        };
        assert!(report(&file(5.0, 20.0, "end\n")).unwrap().contains("GO ON TO STAGE 2"));
        assert!(report(&file(9.0, 20.0, "end\n")).unwrap().contains("verdict: STOP"));
        assert!(report(&file(5.0, 21.0, "end\n")).unwrap().contains("none, too noisy"));
        assert!(report(&file(5.0, 20.0, "")).is_err());
    }

    #[test]
    fn duckdb_output_is_split() {
        assert_eq!(records("a,\"b\"\"c,\nd\"\r\n,\n"), [vec!["a", "b\"c,\nd"], vec!["", ""]]);
    }
}
