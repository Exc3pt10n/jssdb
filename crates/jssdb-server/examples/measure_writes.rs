//! Measure small changes through the server, on the disk that holds a directory:
//! `cargo run --release -p jssdb-server --example measure_writes -- NEW_DIR [ROWS] [REPEATS]`

use jssdb_execution::{Backend, Limits, execute_with};
use jssdb_persist::Store;
use jssdb_server::{Options, Runner, Writes, serve_writes};
use jssdb_storage::{Column, ColumnData, Table};
use jssdb_types::{DataType, Field, Schema};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

struct Client(BufReader<TcpStream>);

impl Client {
    /// Fails unless the answer is complete.
    fn sql(&mut self, q: &str) -> AnyResult<()> {
        self.0.get_mut().write_all(format!("SQL {}\n{q}", q.len()).as_bytes())?;
        loop {
            let mut line = String::new();
            self.0.read_line(&mut line)?;
            if line.starts_with("END ") || line.starts_with("DONE ") {
                return Ok(());
            }
            if line.is_empty() || line.starts_with("ERROR ") {
                return Err(format!("{q}: {line}").into());
            }
        }
    }
}

fn median(mut times: Vec<Duration>) -> f64 {
    times.sort_unstable();
    times[times.len() / 2].as_secs_f64() * 1e3
}

fn main() -> AnyResult<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = args.first().ok_or("usage: measure_writes NEW_DIR [ROWS] [REPEATS]")?;
    let number = |i: usize, default| args.get(i).map_or(Ok(default), |a| a.parse::<usize>());
    let (rows, repeats) = (number(1, 10_000_000)?, number(2, 20)?.max(1));
    if std::path::Path::new(dir).exists() {
        return Err("the directory exists; name a new one".into());
    }

    let fields = [("k", DataType::Int64), ("n", DataType::Int64), ("v", DataType::Float64), ("s", DataType::Utf8)];
    let fields = fields.iter().map(|(n, t)| Field::new(*n, *t, false)).collect();
    let words = ["north", "south", "east", "west"];
    let (mut offsets, mut bytes) = (vec![0], String::new());
    for i in 0..rows {
        bytes.push_str(words[i * 7 % 4]);
        offsets.push(bytes.len());
    }
    let columns = [
        ColumnData::Int64((0..rows as i64).collect()),
        ColumnData::Int64((0..rows as i64).map(|i| i * 7919 % 1000).collect()),
        ColumnData::Float64((0..rows).map(|i| i as f64 / 7.0).collect()),
        ColumnData::Utf8 { offsets: offsets.into(), bytes: bytes.into() },
    ];
    let columns = columns.into_iter().map(|d| Column::from_parts(d, None, rows)).collect::<Result<_, _>>()?;
    let mut table = Table::new(Schema::new(fields), columns)?;
    table.encode_text("t");
    table.narrow_numbers("t");
    let mut store = Store::open(dir)?;
    store.create_table("t", table)?;

    let run = || -> Runner {
        Box::new(|p, db, _, cancel| execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel))
    };
    let writes = Writes {
        store,
        run: run(),
        changed: Box::new(|_, _, _| {}),
        checkpoint_at: None,
        files: None,
        checkpoint_failed: Box::new(|_| {}),
    };
    let server = serve_writes(TcpListener::bind("127.0.0.1:0")?, writes, Options::default(), run())?;
    let client = || -> AnyResult<Client> {
        let stream = TcpStream::connect(server.local_addr())?;
        stream.set_nodelay(true)?;
        Ok(Client(BufReader::new(stream)))
    };
    let mut c = client()?;
    let mut next = rows;
    let mut insert = |n: usize| {
        let values: Vec<_> = (next..next + n).map(|k| format!("({k}, 1, 0.5, 'east')")).collect();
        next += n;
        format!("INSERT INTO t VALUES {}", values.join(", "))
    };
    let measure = |c: &mut Client, what: &str, statements: &mut dyn FnMut(usize) -> Vec<String>| -> AnyResult<()> {
        let mut times = Vec::new();
        for i in 0..repeats {
            let statements = statements(i);
            let start = Instant::now();
            statements.iter().try_for_each(|s| c.sql(s))?;
            times.push(start.elapsed());
        }
        println!("{what:<44}{:>10.2} ms, the first {:.2}", median(times.clone()), times[0].as_secs_f64() * 1e3);
        Ok(())
    };
    println!("{rows} rows, median of {repeats}");
    measure(&mut c, "INSERT of 1 row", &mut |_| vec![insert(1)])?;
    measure(&mut c, "INSERT of 1000 rows", &mut |_| vec![insert(1000)])?;
    let words = |s: &[&str]| s.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    measure(&mut c, "transaction with 1 INSERT", &mut |_| [words(&["BEGIN"]), vec![insert(1)], words(&["COMMIT"])].concat())?;
    let new = |i| vec![format!("INSERT INTO t VALUES (-1, 1, 0.5, 'new {i}')")];
    measure(&mut c, "INSERT of 1 row with a new text", &mut |i| new(i))?;
    measure(&mut c, "UPDATE of 1 row", &mut |i| vec![format!("UPDATE t SET n = 5 WHERE k = {}", i * 7919 % rows)])?;
    measure(&mut c, "DELETE of 1 row", &mut |i| vec![format!("DELETE FROM t WHERE k = {}", (i * 7919 + 1) % rows)])?;

    // Queries beside a client that inserts without a pause.
    let query = words(&["SELECT n, sum(v) AS v FROM t GROUP BY n"]);
    measure(&mut c, "grouping", &mut |_| query.clone())?;
    let stop = AtomicBool::new(false);
    let mut writer = client()?;
    std::thread::scope(|s| {
        let busy = s.spawn(|| {
            let (mut times, start) = (Vec::new(), Instant::now());
            while !stop.load(Ordering::Relaxed) && start.elapsed() < Duration::from_secs(60) {
                let q = insert(1);
                let start = Instant::now();
                if let Err(e) = writer.sql(&q) {
                    eprintln!("{e}");
                    break;
                }
                times.push(start.elapsed());
            }
            times
        });
        let done = measure(&mut c, "grouping beside INSERTs", &mut |_| query.clone());
        stop.store(true, Ordering::Relaxed);
        if let Ok(times) = busy.join() && !times.is_empty() {
            println!("{:<44}{:>10.2} ms, {} of them", "INSERT of 1 row beside groupings", median(times.clone()), times.len());
        }
        done
    })?;
    server.shutdown();
    Ok(())
}
