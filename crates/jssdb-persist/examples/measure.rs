//! Measure append, delete, checkpoint and open times on the disk that holds a directory:
//! `cargo run --release -p jssdb-persist --example measure -- NEW_DIR [ROWS] [APPENDS] [BATCH]`

use jssdb_persist::Store;
use jssdb_storage::Table;
use jssdb_types::{DataType, Field, Value};
use std::time::{Duration, Instant};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.first().ok_or("usage: measure NEW_DIR [ROWS] [APPENDS] [BATCH]")?;
    let number = |i: usize, default| args.get(i).map_or(Ok(default), |a| a.parse::<usize>());
    let (rows, appends, batch) = (number(1, 1_000_000)?, number(2, 200)?.max(1), number(3, 100)?);
    if std::path::Path::new(dir).exists() {
        return Err("the directory exists; name a new one".into());
    }

    let fields = [("id", DataType::Int64), ("price", DataType::Float64), ("region", DataType::Utf8)];
    let fields: Vec<_> = fields.iter().map(|(n, t)| Field::new(*n, *t, false)).collect();
    let make = |from: usize, n: usize| {
        let row = |i: usize| {
            let region = ["north", "south", "east", "west"][i * 7 % 4];
            vec![Value::Int64(i as i64), Value::Float64(i as f64 / 7.0), Value::Utf8(region.into())]
        };
        Table::from_rows(fields.clone(), &(from..from + n).map(row).collect::<Vec<_>>())
    };
    let mut base = make(0, rows)?;
    base.encode_text("t");
    base.narrow_numbers("t");
    let report = |what: &str, t: Duration| println!("{what:<34}{:>12.3} ms", t.as_secs_f64() * 1e3);

    let mut store = Store::open(dir)?;
    let start = Instant::now();
    store.create_table("t", base)?;
    report("create table", start.elapsed());

    let mut times = Vec::new();
    for i in 0..appends {
        let more = make(rows + i * batch, batch)?;
        let start = Instant::now();
        store.append("t", &more)?;
        times.push(start.elapsed());
    }
    times.sort_unstable();
    report("append, median", times[appends / 2]);
    report("append, 99th percentile", times[appends * 99 / 100]);
    println!("{:<34}{:>12} bytes", "log", store.log_bytes());

    // Rows spread over the table, one per call.
    let none = make(0, 0)?;
    let mut times = Vec::new();
    for i in 0..appends {
        let left = store.database().table("t").ok_or("lost")?.rows();
        if left == 0 {
            break;
        }
        let at = i * 7919 % left;
        let start = Instant::now();
        store.replace_rows("t", std::slice::from_ref(&(at..at + 1)), &none)?;
        times.push(start.elapsed());
    }
    times.sort_unstable();
    report("delete one row, median", times[times.len() / 2]);

    for state in ["open with log", "open after checkpoint"] {
        drop(store);
        let start = Instant::now();
        store = Store::open(dir)?;
        report(state, start.elapsed());
        let start = Instant::now();
        store.checkpoint()?;
        report("checkpoint", start.elapsed());
    }
    println!("{} rows in {dir}; delete it when done", store.database().table("t").ok_or("lost")?.rows());
    Ok(())
}
