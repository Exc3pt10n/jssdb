//! The command line from end to end, as separate processes.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const ORDERS: &str = concat!("orders=", env!("CARGO_MANIFEST_DIR"), "/../../examples/orders.csv");
const PLAN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/revenue.jqir");

fn jssdb(args: &[&str]) -> Result<String, String> {
    let out = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(args).stdin(Stdio::null()).output().unwrap();
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace('\r', "");
    if out.status.success() { Ok(text(out.stdout)) } else { Err(text(out.stderr)) }
}

/// An empty directory below the build directory.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn plans_and_sql_run_on_every_backend() {
    let want = jssdb(&["run", PLAN, "--table", ORDERS, "--backend", "reference"]).unwrap();
    for b in ["vectorized", "portable", "auto"] {
        assert_eq!(jssdb(&["run", PLAN, "--table", ORDERS, "--backend", b, "--check"]).unwrap(), want);
    }
    assert!(jssdb(&["run", PLAN, "--table", ORDERS, "--backend", "x"]).unwrap_err().contains("unknown backend"));
    assert!(jssdb(&["sql", "SELECT nope FROM orders", "--table", ORDERS]).unwrap_err().contains("nope"));
    let plan = jssdb(&["plan", "SELECT count(*) FROM orders", "--table", ORDERS]).unwrap();
    assert!(plan.contains("aggregate"), "{plan}");
}

#[test]
fn stored_tables_survive_between_processes() {
    let dir = fresh("stored");
    let (a, b) = (dir.join("a.csv"), dir.join("b.csv"));
    std::fs::write(&a, "k:i64,s:utf8?\n1,x\n2,\n").unwrap();
    std::fs::write(&b, "k:i64,s:utf8?\n40,y\n").unwrap();
    let data = dir.join("db");
    let [a, b, data] = [&a, &b, &data].map(|p| p.to_str().unwrap());
    let sum = |options: &[&str]| {
        jssdb(&[&["sql", "SELECT sum(k) t, count(s) n FROM t", "--data", data], options].concat())
    };
    assert!(sum(&[]).unwrap_err().contains("no such directory"));
    jssdb(&["import", "t", a, "--data", data]).unwrap();
    assert_eq!(sum(&["--check"]).unwrap(), "t:i64\tn:i64\n3\t1\n");
    jssdb(&["append", "t", b, "--data", data]).unwrap();
    assert_eq!(sum(&[]).unwrap(), "t:i64\tn:i64\n43\t2\n");
    jssdb(&["checkpoint", "--data", data]).unwrap();
    assert_eq!(sum(&["--backend", "auto"]).unwrap(), "t:i64\tn:i64\n43\t2\n");
    jssdb(&["import", "t", b, "--data", data]).unwrap();
    assert_eq!(sum(&[]).unwrap(), "t:i64\tn:i64\n40\t1\n");
    jssdb(&["drop", "t", "--data", data]).unwrap();
    assert!(sum(&[]).is_err());
}

#[test]
fn the_server_answers_and_stops() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jssdb"))
        .args(["serve", "--table", ORDERS, "--backend", "auto"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let addr = line.split([' ', ';']).nth(2).unwrap().to_string();
    let mut c = std::net::TcpStream::connect(&addr).unwrap();
    let sql = "SELECT count(*) n FROM orders";
    write!(c, "SQL {}\n{sql}", sql.len()).unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    let mut answer = String::new();
    c.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("COLUMNS") && answer.contains("END"), "{answer}");
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(child.wait().unwrap().success());
}
