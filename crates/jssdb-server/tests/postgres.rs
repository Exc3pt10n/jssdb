//! The PostgreSQL protocol, spoken byte by byte. Real clients were tried by hand, see docs/postgres.md.
mod common;

use jssdb_execution::{Backend, VectorOptions, execute_with};
use jssdb_persist::Store;
use jssdb_server::{Options, Runner, ServerHandle, Writes, serve, serve_writes};
use jssdb_storage::{Database, load_csv};
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);
const T: &str = "k:i64,s:utf8?,x:f64?,\"p:decimal(15,2)?\",d:date?,b:bool?\n\
    1,a,0.5,10.50,2020-02-29,true\n2,\"b\tc\",,-0.05,1969-12-31,false\n3,,1e300,,,\n";

struct Server {
    handle: Option<ServerHandle>,
    addr: SocketAddr,
    dir: std::path::PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Closes the store, which keeps files open.
        self.handle.take();
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_dir_all(self.dir.with_extension("files"));
    }
}

fn listener() -> TcpListener {
    TcpListener::bind(("127.0.0.1", 0)).unwrap()
}

/// With a table `t` that can be changed.
fn start(name: &str, options: Options) -> Server {
    let dir = std::env::temp_dir().join(format!("jssdb-postgres-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let files = dir.with_extension("files");
    std::fs::create_dir_all(&files).unwrap();
    let mut store = Store::open(&dir).unwrap();
    store.create_table("t", load_csv(T).unwrap()).unwrap();
    let run = || -> Runner {
        Box::new(move |p, db, _, cancel| {
            execute_with(p, db, Backend::Vectorized(VectorOptions::default().with_threads(1)), options.limits, cancel)
        })
    };
    let writes = Writes {
        store,
        run: run(),
        changed: Box::new(|_, _, _| {}),
        checkpoint_at: None,
        checkpoint_failed: Box::new(|_| {}),
        files: Some(files),
    };
    let mut handle = serve_writes(listener(), writes, options, run()).unwrap();
    let addr = handle.serve_postgres(listener()).unwrap();
    Server { handle: Some(handle), addr, dir }
}

fn message(kind: u8, body: &[&[u8]]) -> Vec<u8> {
    let body = body.concat();
    [&[kind][..], &(body.len() as u32 + 4).to_be_bytes(), &body].concat()
}

fn start_message(version: i32, fields: &[&str]) -> Vec<u8> {
    let mut body = version.to_be_bytes().to_vec();
    for f in fields {
        body.extend(f.as_bytes());
        body.push(0);
    }
    body.push(0);
    [&(body.len() as u32 + 4).to_be_bytes()[..], &body].concat()
}

const V3: i32 = 3 << 16;

struct Client {
    stream: TcpStream,
    /// The number and the secret for cancelling.
    key: Vec<u8>,
    start: Vec<String>,
}

impl Client {
    fn raw(addr: SocketAddr) -> TcpStream {
        let s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(SOON)).unwrap();
        s
    }

    fn new(s: &Server) -> Client {
        Client::with(s.addr, &["user", "me", "database", "wh"])
    }

    fn with(addr: SocketAddr, fields: &[&str]) -> Client {
        let mut c = Client { stream: Client::raw(addr), key: vec![], start: vec![] };
        c.send(&start_message(V3, fields));
        c.start = c.answer();
        c
    }

    fn send(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    /// The next message, or `None` at the end.
    fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        let mut head = [0; 5];
        match self.stream.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => return None,
            Err(e) => panic!("{e}"),
        }
        let mut body = vec![0; u32::from_be_bytes(head[1..].try_into().unwrap()) as usize - 4];
        self.stream.read_exact(&mut body).unwrap();
        Some((head[0], body))
    }

    /// One line for each message up to ReadyForQuery, or to the end of the connection.
    fn answer(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        while let Some((kind, body)) = self.next() {
            let words = |b: &[u8]| b.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned()).collect::<Vec<_>>();
            out.push(match kind {
                b'Z' => {
                    out.push(format!("ready {}", body[0] as char));
                    return out;
                }
                b'K' => {
                    self.key = body;
                    continue;
                }
                b'D' => format!("row {}", values(&body)),
                b'T' => format!("columns {}", columns(&body)),
                b't' => format!("params {:?}", body[2..].chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect::<Vec<_>>()),
                b'C' => words(&body)[0].clone(),
                b'S' => words(&body)[..2].join("="),
                b'E' => {
                    let w = words(&body);
                    let of = |k: char| w.iter().find_map(|w| w.strip_prefix(k)).unwrap_or("-");
                    format!("{} {} at {}: {}", of('S'), of('C'), of('P'), of('M'))
                }
                k => format!("{}{}", k as char, if body.is_empty() { String::new() } else { format!(" {body:?}") }),
            });
        }
        out.push("closed".into());
        out
    }

    fn sql(&mut self, sql: &str) -> Vec<String> {
        self.send(&message(b'Q', &[sql.as_bytes(), &[0]]));
        self.answer()
    }

    fn sync(&mut self) -> Vec<String> {
        self.send(&message(b'S', &[]));
        self.answer()
    }
}

fn values(body: &[u8]) -> String {
    let mut at = &body[2..];
    let mut out = Vec::new();
    while !at.is_empty() {
        let len = i32::from_be_bytes(at[..4].try_into().unwrap());
        at = &at[4..];
        if len < 0 {
            out.push("NULL".to_string());
            continue;
        }
        let (v, rest) = at.split_at(len as usize);
        let readable = v.iter().all(|b| *b >= b' ' || *b == b'\t');
        out.push(if readable { String::from_utf8_lossy(v).into_owned() } else { format!("{v:?}") });
        at = rest;
    }
    out.join("|")
}

fn columns(body: &[u8]) -> String {
    let mut at = &body[2..];
    let mut out = Vec::new();
    while !at.is_empty() {
        let end = at.iter().position(|b| *b == 0).unwrap();
        let oid = u32::from_be_bytes(at[end + 7..end + 11].try_into().unwrap());
        out.push(format!("{}:{oid}{}", String::from_utf8_lossy(&at[..end]), if at[end + 18] == 1 { "b" } else { "" }));
        at = &at[end + 19..];
    }
    out.join(" ")
}

fn parse(name: &str, sql: &str, types: &[u32]) -> Vec<u8> {
    let types: Vec<u8> = types.iter().flat_map(|t| t.to_be_bytes()).collect();
    message(b'P', &[name.as_bytes(), &[0], sql.as_bytes(), &[0], &(types.len() as u16 / 4).to_be_bytes(), &types])
}

/// Parameters as text, and all columns in one format.
fn bind(portal: &str, name: &str, params: &[Option<&str>], binary: bool) -> Vec<u8> {
    let mut body = [portal.as_bytes(), &[0], name.as_bytes(), &[0], &[0, 0], &(params.len() as u16).to_be_bytes()].concat();
    for p in params {
        body.extend(p.map_or(-1, |p| p.len() as i32).to_be_bytes());
        body.extend(p.unwrap_or_default().as_bytes());
    }
    body.extend([0, 1, 0, binary.into()]);
    message(b'B', &[&body])
}

fn describe(kind: u8, name: &str) -> Vec<u8> {
    message(b'D', &[&[kind], name.as_bytes(), &[0]])
}

fn execute(portal: &str, max: i32) -> Vec<u8> {
    message(b'E', &[portal.as_bytes(), &[0], &max.to_be_bytes()])
}

/// Everything for one statement but the Sync.
fn whole(sql: &str, params: &[Option<&str>]) -> Vec<u8> {
    [parse("", sql, &[]), bind("", "", params, false), execute("", 0)].concat()
}

#[test]
fn start_and_simple_statements() {
    let s = start("simple", Options::default());
    let mut c = Client::with(s.addr, &["user", "me", "application_name", "my app", "client_encoding", "'utf-8'", "nonsense", "1", "options", "-c statement_timeout=5s"]);
    // Authentication is over at once.
    assert_eq!(c.start[0], "R [0, 0, 0, 0]");
    for want in [concat!("server_version=15.0 (JSSDB ", env!("CARGO_PKG_VERSION"), ")"), "client_encoding=UTF8", "application_name=my app", "TimeZone=UTC", "default_transaction_read_only=off"] {
        assert!(c.start.iter().any(|l| l == want), "{want}\n{:?}", c.start);
    }
    assert_eq!(c.start.last().unwrap(), "ready I");
    let all = ["columns k:20 s:25 x:701 p:1700 d:1082 b:16", "row 1|a|0.5|10.50|2020-02-29|t", "row 2|b\tc|NULL|-0.05|1969-12-31|f",
        "row 3|NULL|1e300|NULL|NULL|NULL", "SELECT 3", "ready I"];
    assert_eq!(c.sql("SELECT * FROM t ORDER BY k"), all);
    // The name of the database is not checked.
    assert_eq!(c.sql("SELECT 1, current_database(), current_user"), ["columns ?column?:20 current_database:25 current_user:25", "row 1|me|me", "SELECT 1", "ready I"]);
    assert_eq!(c.sql(""), ["I", "ready I"]);
    assert_eq!(c.sql("SELECT 1; SELECT 'é;'; ;"), ["columns ?column?:20", "row 1", "SELECT 1", "columns ?column?:25", "row é;", "SELECT 1", "ready I"]);
    // The position counts characters of the whole text.
    assert_eq!(c.sql("SELECT 'é'; SELECT k, nope FROM t; SELECT 1")[3..], ["ERROR 42703 at 23: unknown column 'nope'", "ready I"]);
    for (sql, state) in [("SELECT", "42601"), ("SELECT * FROM nope", "42P01"), ("SELECT 1/0", "22012"), ("SELECT CAST('x' AS BIGINT)", "22P02"), ("SELECT foo(1)", "0A000"),
        ("CREATE INDEX i ON t(k)", ""), ("SELECT 9223372036854775807 + k FROM t", "22003"), ("INSERT INTO t(k) VALUES (NULL)", "23502"),
        ("SELECT E'\\'; DELETE FROM t; --'", "0A000"), ("SET nonsense = 1", "42704"), ("SELECT $1", "42000")] {
        let r = c.sql(sql);
        assert!(r.len() == 2 && r[0].starts_with(&format!("ERROR {state}")) && r[1] == "ready I", "{sql}\n{r:?}");
    }
    assert_eq!(c.sql("SHOW statement_timeout"), ["columns statement_timeout:25", "row 5s", "SHOW", "ready I"]);
    assert_eq!(c.sql("SET TIME ZONE 'Europe/Berlin'"), ["TimeZone=Europe/Berlin", "SET", "ready I"]);
    assert_eq!(c.sql("RESET timezone"), ["TimeZone=UTC", "RESET", "ready I"]);
    assert_eq!(c.sql("SELECT * FROM t ORDER BY k"), all);
    // The first protocol goes on beside it.
    assert_eq!(common::Client::new(s.handle.as_ref().unwrap()).sql("SELECT count(*) AS n FROM t")[1], "ROW 3");
    c.send(&message(b'X', &[]));
    assert_eq!(c.answer(), ["closed"]);
}

#[test]
fn prepared_statements() {
    let s = start("prepared", Options::default());
    let mut c = Client::new(&s);
    c.send(&[parse("q", "SELECT k, p FROM t WHERE k <= $1 AND p > $2 ORDER BY k", &[23]), describe(b'S', "q")].concat());
    assert_eq!(c.sync(), ["1", "params [23, 1700]", "columns k:20 p:1700", "ready I"]);
    for (params, rows) in [([Some("2"), Some("-0.051")], 2), ([Some("2"), Some("0")], 1), ([None, Some("0")], 0)] {
        c.send(&[bind("", "q", &params, false), describe(b'P', ""), execute("", 0)].concat());
        let r = c.sync();
        assert_eq!((&r[..2], r.len()), (&["2".to_string(), "columns k:20 p:1700".into()][..], 4 + rows), "{r:?}");
    }
    // In binary: an i64, and a decimal as 0 groups before the point, a negative sign, 2 places and the group 500.
    c.send(&[bind("", "q", &[Some("2"), Some("-1")], true), execute("", 0)].concat());
    assert_eq!(c.sync()[2], "row [0, 0, 0, 0, 0, 0, 0, 2]|[0, 1, 255, 255, 64, 0, 0, 2, 1, 244]");

    // In portions. A portal lives until the transaction ends.
    c.sql("BEGIN");
    c.send(&[parse("", "SELECT k FROM t ORDER BY k", &[]), bind("p", "", &[], false), execute("p", 2)].concat());
    assert_eq!(c.sync(), ["1", "2", "row 1", "row 2", "s", "ready T"]);
    c.send(&[execute("p", 2), execute("p", 2)].concat());
    assert_eq!(c.sync(), ["row 3", "SELECT 1", "SELECT 0", "ready T"]);
    c.sql("COMMIT");
    c.send(&execute("p", 2));
    assert_eq!(c.sync(), ["ERROR 34000 at -: there is no portal \"p\"", "ready I"]);

    // After an error everything up to the Sync is skipped.
    c.send(&[parse("", "SELECT nope FROM t", &[]), whole("SELECT 1", &[]), message(b'Q', &[b"DELETE FROM t\0"])].concat());
    assert_eq!(c.sync(), ["ERROR 42703 at 8: unknown column 'nope'", "ready I"]);
    let error = |c: &mut Client, m: Vec<u8>, want: &str| {
        c.send(&m);
        let r = c.sync();
        assert!(r[r.len() - 2].starts_with(&format!("ERROR {want}")) && r[r.len() - 1] == "ready I", "{want}\n{r:?}");
    };
    error(&mut c, parse("q", "SELECT 1", &[]), "42P05");
    error(&mut c, parse("", "SELECT 1; SELECT 2", &[]), "42601");
    error(&mut c, parse("", "SELECT k FROM t WHERE k = $1", &[1007]), "0A000");
    error(&mut c, bind("", "nope", &[], false), "26000");
    error(&mut c, bind("", "q", &[Some("1")], false), "08P01");
    error(&mut c, bind("", "q", &[Some("x"), None], false), "22P02");
    error(&mut c, message(b'B', &[b"\0q\0\0\x01"]), "08P01");
    c.send(&[message(b'C', &[b"Sq\0"]), message(b'C', &[b"Sunknown\0"])].concat());
    assert_eq!(c.sync(), ["3", "3", "ready I"]);
    error(&mut c, bind("", "q", &[None, None], false), "26000");

    c.send(&whole("", &[]));
    assert_eq!(c.sync(), ["1", "2", "I", "ready I"]);
    c.send(&[parse("i", "INSERT INTO t(k, s, d) VALUES ($1, $2, $3)", &[]), describe(b'S', "i")].concat());
    assert_eq!(c.sync(), ["1", "params [20, 25, 1082]", "n", "ready I"]);
    c.send(&[bind("", "i", &[Some("4"), Some("x'; DELETE FROM t; --"), Some("2024-01-01")], false), execute("", 0)].concat());
    assert_eq!(c.sync(), ["2", "INSERT 0 1", "ready I"]);
    assert_eq!(c.sql("SELECT s, d FROM t WHERE k = 4")[1], "row x'; DELETE FROM t; --|2024-01-01");
}

#[test]
fn transactions() {
    let s = start("transactions", Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let count = |c: &mut Client| c.sql("SELECT count(*) FROM t")[1].clone();
    assert_eq!(a.sql("BEGIN"), ["BEGIN", "ready T"]);
    assert_eq!(a.sql("DELETE FROM t WHERE k = 1"), ["DELETE 1", "ready T"]);
    assert_eq!((count(&mut a), count(&mut b)), ("row 2".into(), "row 3".into()));
    assert_eq!(a.sql("SET LOCAL extra_float_digits = 3; COMMIT; SHOW extra_float_digits")[1..], ["COMMIT", "columns extra_float_digits:25", "row 1", "SHOW", "ready I"]);
    assert_eq!(count(&mut b), "row 2");
    // After an error only the end is accepted, and it takes everything back, settings too.
    a.sql("BEGIN; SET timezone = 'Asia/Tokyo'; DELETE FROM t");
    assert!(a.sql("SELECT 1/0").ends_with(&["ready E".into()]));
    assert_eq!(a.sql("SELECT 1")[0][..11], *"ERROR 25P02");
    a.send(&parse("", "SELECT 1", &[]));
    assert_eq!(a.sync()[0][..11], *"ERROR 25P02");
    assert_eq!(a.sql("COMMIT").iter().rev().take(2).collect::<Vec<_>>(), ["ready I", "ROLLBACK"]);
    assert_eq!(a.sql("SHOW timezone")[1], "row UTC");
    // Two that change the same row.
    a.sql("BEGIN; UPDATE t SET s = 'a' WHERE k = 2");
    assert_eq!(b.sql("UPDATE t SET s = 'b' WHERE k = 2"), ["UPDATE 1", "ready I"]);
    let r = a.sql("COMMIT");
    assert!(r[0].starts_with("ERROR 40001") && r[1] == "ready I", "{r:?}");

    // Statements in one text are stored together or not at all.
    let r = a.sql("INSERT INTO t(k) VALUES (10); INSERT INTO t(k) VALUES (NULL)");
    assert!(r[0] == "INSERT 0 1" && r[1].starts_with("ERROR 23502") && r[2] == "ready I", "{r:?}");
    assert_eq!(count(&mut b), "row 2");
    assert_eq!(a.sql("INSERT INTO t(k) VALUES (10); SELECT count(*) FROM t; DELETE FROM t WHERE k = 10")[2], "row 3");
    assert_eq!(count(&mut b), "row 2");
    // So are those before a Sync.
    a.send(&[whole("INSERT INTO t(k) VALUES ($1)", &[Some("11")]), whole("INSERT INTO t(k) VALUES ($1)", &[None])].concat());
    let r = a.sync();
    assert!(r[2] == "INSERT 0 1" && r[5].starts_with("ERROR 23502") && r[6] == "ready I", "{r:?}");
    assert_eq!(count(&mut b), "row 2");
    a.send(&[whole("INSERT INTO t(k) VALUES (11)", &[]), whole("INSERT INTO t(k) VALUES (12)", &[])].concat());
    assert_eq!(a.sync(), ["1", "2", "INSERT 0 1", "1", "2", "INSERT 0 1", "ready I"]);
    assert_eq!(count(&mut b), "row 4");
    // BEGIN in the middle turns them into a transaction of the client.
    a.sql("DELETE FROM t WHERE k = 11; BEGIN; DELETE FROM t WHERE k = 12");
    assert_eq!(count(&mut b), "row 4");
    // Whoever leaves takes it back.
    drop(a);
    assert_eq!(count(&mut b), "row 4");

    b.sql("SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY");
    for sql in ["DELETE FROM t", "BEGIN; DELETE FROM t"] {
        let r = b.sql(sql);
        assert!(r[r.len() - 2].starts_with("ERROR 25006"), "{r:?}");
        b.sql("ROLLBACK");
    }
}

#[test]
fn tables_and_files() {
    let s = start("tables", Options::default());
    std::fs::write(s.dir.with_extension("files").join("n.csv"), "id;name\n1;one\n2;\n").unwrap();
    let mut c = Client::new(&s);
    for (sql, tag) in [
        ("CREATE TABLE n (id BIGINT NOT NULL, name TEXT)", "CREATE TABLE"),
        ("CREATE TABLE IF NOT EXISTS n (id BIGINT)", "CREATE TABLE"),
        ("COPY n FROM 'n.csv' (DELIMITER ';')", "COPY 2"),
        ("CREATE OR REPLACE TABLE m AS SELECT id FROM n", "CREATE TABLE"),
        ("ALTER TABLE m ADD COLUMN x TEXT", "ALTER TABLE"),
        ("DROP TABLE m", "DROP TABLE"),
        ("DROP TABLE IF EXISTS m", "DROP TABLE"),
        ("BEGIN", "BEGIN"),
        ("COPY n FROM 'n.csv' WITH (DELIMITER ';', FORMAT csv)", "COPY 2"),
    ] {
        assert_eq!(c.sql(sql)[0], tag, "{sql}");
    }
    assert_eq!(c.sql("COMMIT"), ["COMMIT", "ready I"]);
    assert_eq!(c.sql("SELECT count(*), sum(id) FROM n")[1], "row 4|6");
    for (sql, state) in [("CREATE TABLE n (id BIGINT)", "42P07"), ("DROP TABLE m", "42P01"), ("COPY n FROM 'x.csv'", "22P04"),
        ("COPY n FROM STDIN", "0A000"), ("CREATE TABLE m (a BIGINT); SELECT 1 / 0", "")] {
        let r = c.sql(sql);
        assert!(r[r.len() - 2].starts_with(&format!("ERROR {state}")) && r[r.len() - 1] == "ready I", "{sql}\n{r:?}");
    }
    // The table of the last text is gone with it. In a transaction, as drivers begin one:
    assert_eq!(c.sql("CREATE TABLE m (a BIGINT); INSERT INTO m VALUES (1); SELECT a FROM m; DROP TABLE m")[4..], ["SELECT 1", "DROP TABLE", "ready I"]);
    // As drivers do it, with parameters.
    c.send(&whole("CREATE TABLE m AS SELECT id FROM n WHERE id > $1", &[Some("1")]));
    assert_eq!(c.sync(), ["1", "2", "CREATE TABLE", "ready I"]);
    assert_eq!(c.sql("SELECT * FROM m")[1..3], ["row 2", "row 2"]);
    c.sql("SET default_transaction_read_only = on");
    assert!(c.sql("DROP TABLE m")[0].starts_with("ERROR 25006"));
}

/// Runs until it is stopped.
fn endless(c: &mut Client) {
    c.send(&message(b'Q', &[b"WITH a AS (SELECT k FROM t UNION ALL SELECT k FROM t UNION ALL SELECT k FROM t) \
        SELECT count(*) FROM a a1, a a2, a a3, a a4, a a5, a a6, a a7, a a8, a a9, a b1, a b2, a b3\0"]));
}

#[test]
fn stopping_a_statement() {
    let options = Options { query_timeout: None, ..Options::default() };
    let s = start("stopping", options);
    let mut c = Client::new(&s);
    let mut secret = c.key.clone();
    let cancel = |key: &[u8]| {
        let mut other = Client::raw(s.addr);
        other.write_all(&[&16u32.to_be_bytes()[..], &80_877_102u32.to_be_bytes(), key].concat()).unwrap();
        assert_eq!(other.read(&mut [0]).unwrap_or(0), 0);
    };
    endless(&mut c);
    // A wrong secret does nothing.
    secret[7] ^= 1;
    cancel(&secret);
    c.stream.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
    assert!(c.stream.peek(&mut [0]).is_err(), "answered too early");
    c.stream.set_read_timeout(Some(SOON)).unwrap();
    cancel(&c.key.clone());
    assert_eq!(c.answer()[0][..11], *"ERROR 57014");
    // One that is not running anything is not disturbed.
    cancel(&c.key.clone());
    assert_eq!(c.sql("SELECT 1")[1], "row 1");
    c.sql("SET statement_timeout = 50");
    endless(&mut c);
    assert_eq!(c.answer()[0][..11], *"ERROR 57014");
    c.sql("SET statement_timeout = 0");
    // A shutdown says why, to the busy and to the idle.
    let mut idle = Client::new(&s);
    endless(&mut c);
    std::thread::sleep(Duration::from_millis(100));
    let begin = Instant::now();
    drop(s);
    assert!(begin.elapsed() < SOON / 2);
    assert_eq!(c.answer()[0][..11], *"ERROR 57P01");
    let r = idle.answer();
    assert!(r[0].starts_with("FATAL 57P01") && r[1] == "closed", "{r:?}");
}

#[test]
fn limits_and_other_starts() {
    let limited = Options { max_connections: 2, max_result_rows: 2, max_request_bytes: 1000, read_timeout: Duration::from_millis(300), ..Options::default() };
    let s = start("limits", limited);
    // Encryption is declined, and the client goes on without.
    let mut raw = Client::raw(s.addr);
    raw.write_all(&[8u32.to_be_bytes(), 80_877_103u32.to_be_bytes()].concat()).unwrap();
    let mut b = [0];
    raw.read_exact(&mut b).unwrap();
    assert_eq!(b, *b"N");
    let mut c = Client { stream: raw, key: vec![], start: vec![] };
    c.send(&start_message(V3 + 2, &["user", "me", "_pq_.x", "1"]));
    let r = c.answer();
    assert_eq!((r[0].as_str(), r.last().unwrap().as_str()), ("v [0, 0, 0, 0, 0, 0, 0, 1, 95, 112, 113, 95, 46, 120, 0]", "ready I"));
    let second = Client::new(&s);
    assert_eq!(second.start.last().unwrap(), "ready I");
    assert_eq!(Client::new(&s).start, ["FATAL 53300 at -: too many connections", "closed"]);
    drop(second);
    // An idle client may stay, one that does not finish a message may not.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(c.sql("SELECT k FROM t")[0][..11], *"ERROR 54000");
    assert_eq!(c.sql("SELECT 1")[1], "row 1");
    c.send(b"Q\0\0");
    assert_eq!(c.answer(), ["closed"]);
    let free = |fields: &[&str]| loop {
        let c = Client::with(s.addr, fields);
        if !c.start[0].contains("53300") {
            return c;
        }
    };
    let mut c = free(&["user", "me"]);
    c.send(&message(b'Q', &[&[b' '; 2000]]));
    assert_eq!(c.answer(), ["FATAL 54000 at -: a message may have at most 1000 bytes", "closed"]);
    assert_eq!(free(&["database", "x"]).start[0][..11], *"FATAL 28000");
    assert_eq!(free(&["user", "me", "client_encoding", "latin1"]).start[0][..11], *"FATAL 0A000");
    assert_eq!(free(&["user", "me", "replication", "database"]).start[0][..11], *"FATAL 0A000");

    // Without a store nothing can be changed.
    let mut db = Database::default();
    db.insert("t", load_csv(T).unwrap());
    let mut handle = serve(listener(), Arc::new(db), Options::default()).unwrap();
    let addr = handle.serve_postgres(listener()).unwrap();
    let mut c = Client::with(addr, &["user", "me"]);
    assert!(c.start.contains(&"default_transaction_read_only=on".into()));
    assert_eq!(c.sql("DELETE FROM t")[0][..11], *"ERROR 25006");
    assert_eq!(c.sql("SET default_transaction_read_only = off")[0][..11], *"ERROR 25006");
    assert_eq!(c.sql("SELECT count(*) FROM t")[1], "row 3");
    if let Ok(everyone) = TcpListener::bind(("0.0.0.0", 0)) {
        assert_eq!(handle.serve_postgres(everyone).unwrap_err().kind(), ErrorKind::PermissionDenied);
    }
}

#[test]
fn nothing_a_web_page_can_send_is_executed() {
    let s = start("web", Options::default());
    let evil = [start_message(V3, &["user", "me"]), message(b'Q', &[b"DELETE FROM t\0"])].concat();
    let http = |line: &str| [format!("{line} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(), &evil].concat();
    let requests = [
        http("POST /"),
        http("GET /"),
        http("OPTIONS /"),
        // Methods are free for scripts, but have to be made of letters.
        http("Q /"),
        // The beginnings of TLS and of the protocol of TURN servers, as large as they may be and as small.
        [&[0x16, 3, 1, 0, 0][..], &evil].concat(),
        [&[0, 1, 0, 0][..], &evil].concat(),
        [&[0, 3, 0, 8][..], &evil].concat(),
        // Unknown versions and lengths.
        [&[0, 0, 0, 8, 0, 2, 0, 0][..], &evil].concat(),
        [&[0, 0, 0, 7][..], &evil].concat(),
        [&10_001u32.to_be_bytes()[..], &evil].concat(),
    ];
    for r in requests {
        let mut stream = Client::raw(s.addr);
        let _ = stream.write_all(&r);
        let mut answer = Vec::new();
        let _ = stream.read_to_end(&mut answer);
        assert_eq!(answer, b"", "{:?}", &r[..8]);
        assert_eq!(Client::new(&s).sql("SELECT count(*) FROM t")[1], "row 3");
    }
    let mut c = Client { stream: Client::raw(s.addr), key: vec![], start: vec![] };
    c.send(&evil);
    c.answer();
    assert_eq!(c.answer()[0], "DELETE 3");
}

/// Damaged messages must neither crash nor block the server, nor confuse it about others.
#[test]
fn damaged_messages() {
    let s = start("damaged", Options { read_timeout: Duration::from_millis(100), ..Options::default() });
    let good = [
        start_message(V3, &["user", "me"]),
        parse("a", "SELECT k, $2 FROM t WHERE p > $1 AND d = $3", &[1700, 0, 1082]),
        describe(b'S', "a"),
        bind("p", "a", &[Some("1.5"), None, Some("2020-02-29")], true),
        execute("p", 1),
        message(b'C', &[b"Pp\0"]),
        message(b'S', &[]),
        message(b'Q', &[b"SET a.b = 'c'; SELECT 1\0"]),
        message(b'X', &[]),
    ]
    .concat();
    let mut seed = 42u64;
    let mut random = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % n
    };
    for _ in 0..300 {
        let mut bytes = good.clone();
        for _ in 0..=random(3) {
            // Mostly behind the start.
            let at = if random(8) == 0 { random(bytes.len()) } else { 17 + random(bytes.len() - 17) };
            match random(3) {
                0 => bytes[at] = random(256) as u8,
                1 => drop(bytes.remove(at)),
                _ => bytes.truncate(at.max(18)),
            }
        }
        let mut stream = Client::raw(s.addr);
        let _ = stream.write_all(&bytes);
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let mut answer = Vec::new();
        match stream.read_to_end(&mut answer) {
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => panic!("blocked by {bytes:?}"),
            _ => assert!(!String::from_utf8_lossy(&answer).contains("XX000"), "{bytes:?}"),
        }
    }
    assert_eq!(Client::new(&s).sql("SELECT count(*) FROM t")[1], "row 3");
}

/// `system_tables.txt` has queries with what a real PostgreSQL 16 answered to them, for the same table `t`. Many are those
/// that psql, pgJDBC, Npgsql, SQLAlchemy and pgAdmin send to find out what tables and columns there are. The others try single
/// features of SQL. Left out are queries whose answers must differ, for example because they contain numbers of tables.
#[test]
fn system_tables_answer_like_postgresql() {
    let s = start("system", Options::default());
    let mut c = Client::with(s.addr, &["user", "seb", "database", "sys"]);
    let mut n = 0;
    for case in include_str!("system_tables.txt").replace('\r', "").split("\n\n").filter(|c| !c.is_empty()) {
        let (sql, want) = case.split_once('\n').unwrap();
        let mut got = c.sql(sql);
        if want.starts_with("ERROR") {
            assert!(got[0].starts_with(want), "{sql}\n{got:?}");
        } else {
            assert_eq!(got.pop().unwrap(), "ready I", "{sql}");
            got.pop();
            assert_eq!(got.join("\n"), want, "{sql}");
        }
        n += 1;
    }
    assert!(n > 180, "{n}");
}

#[test]
fn system_tables_with_parameters() {
    let s = start("system-params", Options::default());
    let mut c = Client::new(&s);
    // The types come from what the parameters are compared with.
    let sql = "SELECT relname, relnatts, relkind, reltuples, $4::int4[] FROM pg_class WHERE relname = $1 AND relnatts > $2 AND relkind = ANY ($3) AND oid = $5";
    c.send(&[parse("", sql, &[]), describe(b'S', "")].concat());
    assert_eq!(c.sync(), ["1", "params [19, 21, 1002, 1007, 26]", "columns relname:19 relnatts:21 relkind:18 reltuples:700 int4:1007", "ready I"]);
    let oid = c.sql("SELECT 't'::regclass::oid")[1][4..].to_string();
    let params = [Some("t"), Some("5"), Some("{r,v}"), Some("{1,NULL}"), Some(&oid)];
    for (binary, want) in [(false, "row t|6|r|3|{1,NULL}".to_string()), (true, String::new())] {
        c.send(&[parse("", sql, &[]), bind("", "", &params, binary), describe(b'P', ""), execute("", 0)].concat());
        let got = c.sync();
        if binary {
            // Dimensions, whether there is a NULL, the type, the length, the first position and the elements.
            let array = [1u32, 1, 23, 2, 1, 4, 1, u32::MAX].map(u32::to_be_bytes).concat();
            assert_eq!(got[3], format!("row t|{:?}|r|{:?}|{array:?}", [0, 6], 3f32.to_be_bytes()));
        } else {
            assert_eq!(got[3], want);
        }
        assert_eq!(got[4..], ["SELECT 1", "ready I"]);
    }
    c.send(&whole("SELECT relname FROM pg_class WHERE oid = $1", &[Some("x")]));
    assert!(c.sync()[1].starts_with("ERROR 22P02"));
    // In portions.
    c.send(&[parse("", "SELECT generate_series(1, 3)", &[]), bind("", "", &[], false), execute("", 2), execute("", 2)].concat());
    assert_eq!(c.sync(), ["1", "2", "row 1", "row 2", "s", "row 3", "SELECT 1", "ready I"]);
    // A client may wait for an error before it sends Sync.
    c.send(&[parse("", "SELECT nope()  FROM pg_class", &[]), message(b'H', &[])].concat());
    assert_eq!(c.next().unwrap().0, b'E');
    assert_eq!(c.sync(), ["ready I"]);
}

#[test]
fn system_tables_know_the_present() {
    let s = start("system-now", Options { query_timeout: Some(Duration::from_millis(300)), ..Options::default() });
    let mut c = Client::new(&s);
    let tables = "SELECT tablename FROM pg_tables WHERE schemaname = 'public' ORDER BY 1";
    assert_eq!(c.sql("CREATE TABLE \"Größe\" AS SELECT k, p FROM t")[0], "CREATE TABLE");
    assert_eq!(c.sql(tables)[1..3], ["row Größe", "row t"]);
    assert_eq!(c.sql("SELECT '\"Größe\"'::regclass, to_regclass('nope'), has_table_privilege('t', 'INSERT, TRUNCATE')")[1], "row \"Größe\"|NULL|t");
    assert_eq!(c.sql("SELECT current_database(), current_user, current_setting('server_version_num') FROM pg_am LIMIT 1")[1], "row wh|me|150000");
    // A column may be called like a function.
    assert_eq!(c.sql("CREATE TABLE plan AS SELECT 'V1' AS version, k AS current_database FROM t")[0], "CREATE TABLE");
    assert_eq!(c.sql("SELECT COUNT(*), MAX(current_database) FROM plan WHERE version = 'V1'")[1], c.sql("SELECT COUNT(*), MAX(k) FROM t")[1]);
    // Settings can be changed by a query.
    assert_eq!(c.sql("SELECT set_config('application_name', 'x', false) FROM pg_am LIMIT 1")[0], "application_name=x");
    assert_eq!(c.sql("SHOW application_name")[1], "row x");
    assert!(c.sql("SELECT set_config('server_version', '1', false)")[0].starts_with("ERROR 55P02"));
    for (sql, state) in [
        ("SELECT * FROM pg_class c JOIN t ON t.s = c.relname", "0A000"),
        ("SELECT * FROM pg_nope JOIN pg_class ON true", "42P01"),
        ("SELECT count(*) FROM pg_attribute a, pg_attribute b, pg_attribute c WHERE a.attnum + b.attnum + c.attnum = -5", "57014"),
        ("WITH RECURSIVE r(n) AS (SELECT oid FROM pg_am UNION ALL SELECT n FROM r) SELECT count(*) FROM r", "57014"),
        ("SELECT '((((' FROM pg_am WHERE amname ~ '(((('", "2201B"),
    ] {
        let r = c.sql(sql);
        // Where the machine is fast, the memory is used up before the time is over.
        assert!(r[0].starts_with(&format!("ERROR {state}")) || (state == "57014" && r[0].starts_with("ERROR 54000")), "{sql}\n{r:?}");
    }
    for deep in [format!("SELECT {}1{} FROM pg_am", "(".repeat(100_000), ")".repeat(100_000)), format!("SELECT {}true FROM pg_am", "NOT ".repeat(100_000)),
        format!("SELECT 1{} FROM pg_am", "+1".repeat(100_000)), format!("SELECT * FROM {}pg_am{}", "(".repeat(100_000), ")".repeat(100_000)),
        format!("SELECT 1{} FROM pg_am", "::int8".repeat(100_000))] {
        assert!(c.sql(&deep)[0].starts_with("ERROR 54001"));
    }
    // As deep as is allowed.
    let deep = format!("SELECT {}1{} FROM pg_am LIMIT 1", "(SELECT ".repeat(25), ")".repeat(25));
    assert_eq!(c.sql(&deep)[1], "row 1");
}

#[test]
fn savepoints() {
    let s = start("savepoints", Options::default());
    let (mut c, mut other) = (Client::new(&s), Client::new(&s));
    let mut run = |steps: &[(&str, &str)]| {
        for (sql, want) in steps {
            let got = c.sql(sql);
            assert!(got.iter().any(|l| l.starts_with(want)), "{sql}\n{got:?}");
        }
    };
    let sum = "SELECT count(*), sum(k) FROM t";
    run(&[
        ("SAVEPOINT a", "ERROR 25P01"), ("SAVEPOINT a; SELECT 1", "ERROR 25P01"),
        ("BEGIN", "ready T"),
        // Also as the first statement, and without anything to undo.
        ("SAVEPOINT a", "SAVEPOINT"), ("ROLLBACK TO a", "ROLLBACK"),
        ("INSERT INTO t (k) VALUES (10)", "INSERT 0 1"),
        ("SAVEPOINT b", "SAVEPOINT"),
        ("INSERT INTO t (k) VALUES (20)", "INSERT 0 1"), ("DELETE FROM t WHERE k = 1", "DELETE 1"),
        ("CREATE TABLE n AS SELECT k FROM t", "CREATE TABLE"),
        ("SET application_name = 'x'", "SET"),
        (sum, "row 4|35"),
        ("ROLLBACK TO SAVEPOINT b", "ROLLBACK"),
        ("SHOW application_name", "row "), (sum, "row 4|16"),
        ("SELECT * FROM n", "ERROR 42P01"), ("SELECT 1", "ERROR 25P02"), ("SAVEPOINT c", "ERROR 25P02"), ("RELEASE b", "ERROR 25P02"),
        // A failure is undone as well, and the savepoint can be used again.
        ("ROLLBACK TO b", "ready T"), (sum, "row 4|16"),
        ("UPDATE t SET k = 11 WHERE k = 10", "UPDATE 1"), ("ROLLBACK TO b", "ready T"),
        ("MERGE INTO t USING (SELECT 10 AS k UNION SELECT 30) s ON t.k = s.k WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT (k) VALUES (s.k)", "MERGE 2"),
        (sum, "row 4|36"), ("ROLLBACK TO b", "ready T"),
        ("DELETE FROM t WHERE k = 2", "DELETE 1"),
        // The same name hides the earlier savepoint until it is released.
        ("SAVEPOINT b", "SAVEPOINT"), ("DELETE FROM t WHERE k = 3", "DELETE 1"), ("RELEASE b", "RELEASE"), (sum, "row 2|11"),
        ("RELEASE SAVEPOINT a", "RELEASE"), ("ROLLBACK TO b", "ERROR 3B001"), ("ROLLBACK", "ready I"),
        (sum, "row 3|6"),
        ("BEGIN; SAVEPOINT a; DELETE FROM t WHERE k = 1; SELECT nope FROM t", "ERROR 42703"), ("COMMIT", "ROLLBACK"), (sum, "row 3|6"),
        ("BEGIN; INSERT INTO t (k) VALUES (10); SAVEPOINT a; DELETE FROM t WHERE k = 1; ROLLBACK TO a; DELETE FROM t WHERE k = 3", "ready T"),
    ]);
    // What was undone does not get in the way of others.
    assert_eq!(other.sql("DELETE FROM t WHERE k = 1")[0], "DELETE 1");
    assert_eq!(c.sql("COMMIT"), ["COMMIT", "ready I"]);
    assert_eq!(other.sql(sum)[1], "row 2|12");
    c.sql("BEGIN");
    let last = (0..2000).map(|_| c.sql("SAVEPOINT a").remove(0)).find(|l| l != "SAVEPOINT").unwrap();
    assert!(last.starts_with("ERROR 54000"), "{last}");
}

/// What programs read about a view. The wording and the kinds are those of PostgreSQL 16.
#[test]
fn views() {
    let s = start("views", Options::default());
    let mut c = Client::new(&s);
    for (sql, tag) in [
        ("CREATE VIEW v (a, b) AS SELECT k, p FROM t;", "CREATE VIEW"),
        ("CREATE OR REPLACE VIEW w AS SELECT a FROM v WHERE a > 1", "CREATE VIEW"),
        ("DROP VIEW IF EXISTS nope", "DROP VIEW"),
    ] {
        assert_eq!(c.sql(sql)[0], tag, "{sql}");
    }
    for (sql, want) in [
        ("SELECT relname, relkind, relnatts, relhasrules FROM pg_class WHERE relnamespace = 'public'::regnamespace ORDER BY 1", &["t|r|6|f", "v|v|2|t", "w|v|1|t"][..]),
        ("SELECT viewname, definition FROM pg_views WHERE schemaname = 'public' ORDER BY 1", &["v| SELECT k, p FROM t;", "w| SELECT a FROM v WHERE a > 1;"]),
        ("SELECT pg_get_viewdef('v'::regclass)", &[" SELECT k, p FROM t;"]),
        ("SELECT tablename FROM pg_tables WHERE schemaname = 'public'", &["t"]),
        ("SELECT table_name, table_type FROM information_schema.tables WHERE table_schema = 'public' ORDER BY 1", &["t|BASE TABLE", "v|VIEW", "w|VIEW"]),
        ("SELECT column_name, ordinal_position FROM information_schema.columns WHERE table_name = 'v' ORDER BY 2", &["a|1", "b|2"]),
        ("SELECT table_name FROM information_schema.views WHERE table_schema = 'public' ORDER BY 1", &["v", "w"]),
        ("SELECT count(*) FROM w", &["2"]),
    ] {
        let r = c.sql(sql);
        let want: Vec<_> = want.iter().map(|w| format!("row {w}")).collect();
        assert!(r.len() == want.len() + 3 && r[1..=want.len()] == want, "{sql}\n{r:?}");
    }
    for (sql, state) in [("DROP VIEW t", "42809"), ("DROP TABLE t", "2BP01"), ("DROP VIEW nope", "42P01"), ("CREATE VIEW v AS SELECT k FROM t", "42P07")] {
        let r = c.sql(sql);
        assert!(r[0].starts_with(&format!("ERROR {state}")), "{sql}\n{r:?}");
    }
    assert_eq!(c.sql("DROP TABLE t CASCADE")[0], "DROP TABLE");
    assert_eq!(c.sql("SELECT count(*) FROM pg_views WHERE schemaname = 'public'")[1], "row 0");
}

#[test]
fn decimals_with_many_digits() {
    let s = start("long", Options::default());
    let mut c = Client::new(&s);
    assert_eq!(c.sql("CREATE TABLE l (k DECIMAL(38,0) PRIMARY KEY, v DECIMAL(30,2) DEFAULT 12345678901234567890.5 CHECK (v > 0))")[0], "CREATE TABLE");
    assert_eq!(c.sql("INSERT INTO l (k) VALUES (99999999999999999999999999999999999999), (-7)")[0], "INSERT 0 2");
    let twice = c.sql("INSERT INTO l (k) VALUES (-7)");
    assert!(twice.iter().any(|m| m.contains("23505") && m.contains("-7")), "{twice:?}");
    assert!(c.sql("INSERT INTO l VALUES (1, -0.01)").iter().any(|m| m.contains("23514")));
    assert_eq!(c.sql("SELECT k, v FROM l ORDER BY k")[..3],
        ["columns k:1700 v:1700", "row -7|12345678901234567890.50", "row 99999999999999999999999999999999999999|12345678901234567890.50"]);
    c.send(&whole("SELECT v FROM l WHERE k = $1", &[Some("99999999999999999999999999999999999999")]));
    let r = c.sync();
    assert!(r.contains(&"row 12345678901234567890.50".to_string()), "{r:?}");
    assert_eq!(c.sql("ALTER TABLE l ALTER v DROP DEFAULT, ALTER v TYPE DECIMAL(38,4)")[0], "ALTER TABLE");
    assert_eq!(c.sql("SELECT sum(v) AS s FROM l")[1], "row 24691357802469135781.0000");
}

#[test]
fn points_in_time_have_a_type_of_their_own() {
    let s = start("zones", Options::default());
    let mut c = Client::new(&s);
    c.sql("SET TIME ZONE 'Europe/Berlin'");
    assert_eq!(c.sql("CREATE TABLE z (at TIMESTAMPTZ, ts TIMESTAMP)")[0], "CREATE TABLE");
    assert_eq!(c.sql("INSERT INTO z VALUES ('2027-07-01 12:00:00+02', '2027-07-01 12:00:00')")[0], "INSERT 0 1");
    // UTC, whatever the client has set.
    assert_eq!(c.sql("SELECT at, ts, at AT TIME ZONE 'Europe/Berlin' AS b FROM z")[..2],
        ["columns at:1184 ts:1114 b:1114", "row 2027-07-01 10:00:00+00|2027-07-01 12:00:00|2027-07-01 12:00:00"]);
    c.send(&whole("SELECT count(*) FROM z WHERE at = $1", &[Some("2027-07-01 06:30:00-03:30")]));
    let r = c.sync();
    assert!(r.contains(&"row 1".to_string()), "{r:?}");
    assert_eq!(c.sql("SELECT data_type FROM information_schema.columns WHERE table_name = 'z' ORDER BY ordinal_position")[1..3], ["row timestamp with time zone", "row timestamp without time zone"]);
}

#[test]
fn violations_have_the_codes_of_postgres() {
    let s = start("violations", Options::default());
    let mut c = Client::new(&s);
    assert_eq!(c.sql("CREATE TABLE p (id BIGINT PRIMARY KEY, u BIGINT UNIQUE, n BIGINT DEFAULT 1 CHECK (n > 0)); CREATE TABLE c (id BIGINT REFERENCES p); INSERT INTO p VALUES (1, 1, DEFAULT); INSERT INTO c VALUES (1)")[3], "INSERT 0 1");
    for (sql, state) in [
        ("INSERT INTO p VALUES (1, 2, 1)", "23505"), ("INSERT INTO p VALUES (2, 1, 1)", "23505"), ("INSERT INTO p VALUES (2, 2, 0)", "23514"),
        ("INSERT INTO c VALUES (2)", "23503"), ("DELETE FROM p", "23503"), ("INSERT INTO p (u) VALUES (3)", "23502"),
        ("DROP TABLE p", "2BP01"), ("ALTER TABLE p DROP id", "2BP01"),
    ] {
        let r = c.sql(sql);
        assert!(r[0].starts_with(&format!("ERROR {state}")), "{sql}\n{r:?}");
    }
}
