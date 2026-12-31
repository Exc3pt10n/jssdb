//! Time groupings on the vectorized backend and, if asked, on DuckDB, and compare the results:
//! `measure_grouping [--rows N] [--reps N] [--threads N] [--duckdb EXE] [--only NAME]`
//!
//! The data are artificial and the same on both sides. The time of JSSDB goes from the
//! plan to boxed rows, that of DuckDB is the latency in its profile.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::validate;
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::fmt::Write as _;
use std::time::Instant;

type Failure = Box<dyn std::error::Error>;

/// `i` is the row number; both languages take the same arithmetic.
const SETUP: &str = "CREATE TABLE product AS SELECT printf('P%03d', i) AS id, printf('G%02d', i % 20) AS family FROM range(500) t(i);
CREATE TABLE sales AS SELECT printf('P%03d', i * 7919 % 500) AS product, printf('R%d', i * 31 % 10) AS region,
202601 + i // 500 % 12 AS month, i AS doc, i * 48271 % 2147483647 % 100000 AS customer, i * 31 % 100 AS amount,
(i * 31 % 100) / 4.0 AS price, printf('S%07d', i * 48271 % 2147483647 % (ROWS // 5)) AS sku FROM range(ROWS) t(i);
";

/// The last column of each result is a sum that is compared.
const QUERIES: [(&str, &str); 14] = [
    ("text_int", "SELECT product, month, SUM(amount) FROM sales GROUP BY product, month"),
    ("text", "SELECT product, SUM(amount) FROM sales GROUP BY product"),
    ("int", "SELECT month, COUNT(*), SUM(amount) FROM sales GROUP BY month"),
    ("three_keys", "SELECT region, product, month, COUNT(*), SUM(amount) FROM sales GROUP BY region, product, month"),
    ("filtered", "SELECT product, month, SUM(amount) FROM sales WHERE region = 'R3' GROUP BY product, month"),
    ("float", "SELECT product, month, SUM(price) FROM sales GROUP BY product, month"),
    ("min_max", "SELECT product, month, MIN(amount), MAX(amount) FROM sales GROUP BY product, month"),
    ("join", "SELECT p.family, s.month, SUM(s.amount) FROM sales s JOIN product p ON s.product = p.id GROUP BY p.family, s.month"),
    ("report", "SELECT p.family, s.month, SUM(s.amount) FROM (SELECT product, month, amount FROM sales UNION ALL SELECT id, 202601, 1 FROM product) s LEFT JOIN product p ON s.product = p.id GROUP BY p.family, s.month"),
    ("union", "SELECT product, month, SUM(amount) FROM (SELECT product, month, amount FROM sales UNION ALL SELECT id, 202601, 1 FROM product) s GROUP BY product, month"),
    ("customers", "SELECT customer, SUM(amount) FROM sales GROUP BY customer"),
    ("many_two", "SELECT customer, month, SUM(amount) FROM sales GROUP BY customer, month"),
    ("many_one", "SELECT COUNT(*), SUM(n) FROM (SELECT doc, region, COUNT(*) AS n FROM sales GROUP BY doc, region) AS g"),
    ("plain_text", "SELECT COUNT(*), SUM(n) FROM (SELECT sku, SUM(amount) AS n FROM sales GROUP BY sku) AS g"),
];

/// Name, type and the value in each row.
type Made<'a> = (&'a str, DataType, Box<dyn Fn(i64) -> Value>);
/// Time in ms, number of rows and sum of the last column.
type Measured = (f64, (usize, f64));

fn table(rows: usize, columns: Vec<Made>) -> Result<Table, Failure> {
    let field = |(name, ty, _): &(&str, DataType, _)| Field::new(*name, *ty, false);
    let schema = Schema { fields: columns.iter().map(field).collect() };
    let data = columns.iter().map(|(_, ty, f)| Column::from_values(*ty, (0..rows as i64).map(f)));
    Ok(Table::new(schema, data.collect::<Result<_, _>>()?)?)
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn sum(rows: impl Iterator<Item = f64>) -> (usize, f64) {
    rows.fold((0, 0.0), |(n, s), v| (n + 1, s + v))
}

/// Median time in ms, number of rows and sum of the last column for each query.
fn duckdb(exe: &str, rows: usize, reps: usize, threads: usize) -> Result<Vec<Measured>, Failure> {
    let dir = std::env::temp_dir().join(format!("measure-grouping-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let path = |name: String| dir.join(name).to_string_lossy().replace('\\', "/");
    let mut script = format!("SET threads={threads};\n{}", SETUP.replace("ROWS", &rows.to_string()));
    for (i, (_, q)) in QUERIES.iter().enumerate() {
        writeln!(script, "COPY ({q}) TO '{}' (FORMAT csv, HEADER false);", path(format!("{i}.csv")))?;
    }
    script += "SET enable_profiling='json';\n.mode csv\n";
    for r in 0..=reps {
        for (i, (_, q)) in QUERIES.iter().enumerate() {
            writeln!(script, "SET profiling_output='{}';\n.output {}\n{q};", path(format!("{i}-{r}.json")), path("out.csv".into()))?;
        }
    }
    std::fs::write(dir.join("script.sql"), script)?;
    let input = std::fs::File::open(dir.join("script.sql"))?;
    let status = std::process::Command::new(exe).args(["-no-agent", "-batch", "-bail"]).stdin(input).status()?;
    if !status.success() {
        return Err(format!("DuckDB failed: {status}").into());
    }
    let mut out = vec![];
    for i in 0..QUERIES.len() {
        let csv = std::fs::read_to_string(dir.join(format!("{i}.csv")))?;
        let last = |l: &str| l.rsplit(',').next().and_then(|v| v.parse().ok()).ok_or("no number in the last column");
        let values = csv.lines().map(last).collect::<Result<Vec<f64>, _>>()?;
        let mut times = vec![];
        for r in 1..=reps {
            let json = std::fs::read_to_string(dir.join(format!("{i}-{r}.json")))?;
            let time = json.split("\"query\": {").nth(1).and_then(|t| t.split("\"total_time\":").nth(1));
            let time = time.and_then(|t| t.split([',', '\n', '}']).next()?.trim().parse::<f64>().ok());
            times.push(time.ok_or("no query.total_time in DuckDB's profile")? * 1e3);
        }
        out.push((median(times), sum(values.into_iter())));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(out)
}

fn main() -> Result<(), Failure> {
    let args: Vec<String> = std::env::args().collect();
    let get = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1));
    let number = |name: &str, default: usize| get(name).map_or(Ok(default), |v| v.parse::<usize>());
    let (rows, reps) = (number("--rows", 10_000_000)?.max(5), number("--reps", 7)?.max(1));
    let threads = number("--threads", std::thread::available_parallelism()?.get())?;
    let skus = rows as i64 / 5;
    let mixed = |i: i64| i * 48271 % 2147483647;

    let theirs = get("--duckdb").map(|exe| duckdb(exe, rows, reps, threads)).transpose()?;
    use DataType::{Float64, Int64, Utf8};
    let mut db = Database::default();
    db.insert("product", table(500, vec![
        ("id", Utf8, Box::new(|i| Value::Utf8(format!("P{i:03}")))),
        ("family", Utf8, Box::new(|i| Value::Utf8(format!("G{:02}", i % 20)))),
    ])?);
    db.insert("sales", table(rows, vec![
        ("product", Utf8, Box::new(|i| Value::Utf8(format!("P{:03}", i * 7919 % 500)))),
        ("region", Utf8, Box::new(|i| Value::Utf8(format!("R{}", i * 31 % 10)))),
        ("month", Int64, Box::new(|i| Value::Int64(202601 + i / 500 % 12))),
        ("doc", Int64, Box::new(Value::Int64)),
        ("customer", Int64, Box::new(move |i| Value::Int64(mixed(i) % 100_000))),
        ("amount", Int64, Box::new(|i| Value::Int64(i * 31 % 100))),
        ("price", Float64, Box::new(|i| Value::Float64((i * 31 % 100) as f64 / 4.0))),
        ("sku", Utf8, Box::new(move |i| Value::Utf8(format!("S{:07}", mixed(i) % skus)))),
    ])?);
    db.encode_text();
    db.narrow_numbers();

    let options = VectorOptions::default().with_threads(threads);
    println!("{rows} rows, {threads} threads\nquery\tjssdb_ms\tduckdb_ms");
    for (i, (name, sql)) in QUERIES.iter().enumerate() {
        if get("--only").is_some_and(|only| only != name) {
            continue;
        }
        let query = jssdb_sql::compile(sql, &db).map_err(|e| e.to_string())?;
        let plan = validate(query.plan.clone(), &db)?;
        let (mut times, mut result) = (vec![], None);
        for _ in 0..=reps {
            let start = Instant::now();
            result = Some(execute(&plan, &db, Backend::Vectorized(options), Limits::default())?);
            times.push(start.elapsed().as_secs_f64() * 1e3);
        }
        print!("{name}\t{:.1}", median(times.split_off(1)));
        if let Some(theirs) = &theirs {
            let last = |r: &Vec<Value>| match r.last() {
                Some(Value::Int64(v)) => *v as f64,
                Some(Value::Float64(v)) => *v,
                v => panic!("{v:?} is no number"),
            };
            let ours = sum(result.iter().flat_map(|r| &r.rows).map(last));
            assert_eq!(ours, theirs[i].1, "{name} differs from DuckDB");
            print!("\t{:.1}", theirs[i].0);
        }
        println!();
    }
    Ok(())
}
