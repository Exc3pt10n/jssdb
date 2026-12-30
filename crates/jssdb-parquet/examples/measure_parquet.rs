//! Measure loading a Parquet file: `cargo run --release -p jssdb-parquet --example measure_parquet -- FILE.parquet [RUNS]`

use jssdb_parquet::{Options, read_parquet_with};
use std::fs::File;
use std::time::Instant;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().ok_or("usage: measure FILE.parquet [RUNS]")?;
    let runs = args.get(1).map_or(Ok(3), |r| r.parse::<usize>())?.max(1);
    let cores = std::thread::available_parallelism()?.get();
    for threads in std::iter::successors(Some(1), |t| Some(t * 2)).take_while(|t| *t < cores).chain([cores]) {
        let (mut best, mut rows) = (f64::INFINITY, 0);
        for _ in 0..runs {
            let start = Instant::now();
            let table = read_parquet_with(File::open(path)?, &Options::default(), threads)?;
            best = best.min(start.elapsed().as_secs_f64());
            rows = table.rows();
        }
        println!("{threads:>3} threads: {rows} rows in {:.0} ms", best * 1e3);
    }
    Ok(())
}
