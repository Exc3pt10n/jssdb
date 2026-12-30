use jssdb_execution::{Backend, Limits, execute_with};
use jssdb_jqir::{build::*, print};
use jssdb_server::{Options, ServerHandle, serve, serve_with};
use jssdb_storage::{Database, Table, load_csv};
use jssdb_types::{DataType::*, Error, Field, Value};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

fn database() -> Arc<Database> {
    let mut db = Database::default();
    db.insert("t", load_csv("id:i64,g:utf8?,x:f64?\n1,a,0.5\n2,b,\n3,,-0.0\n4,a,NaN\n").unwrap());
    let nasty = ["\\N", "a\tb", "x\r\nEND 0 ordered", "\\", "", "ü"];
    let rows: Vec<_> = nasty.iter().map(|s| vec![Value::Utf8(s.to_string())]).collect();
    db.insert("nasty", Table::from_rows(vec![Field::new("a\tb\n:c", Utf8, true)], &rows).unwrap());
    let rows: Vec<_> = (0..200_000).map(|i| vec![Value::Int64(i), Value::Int64(i % 97)]).collect();
    let fields = vec![Field::new("i", Int64, false), Field::new("k", Int64, false)];
    db.insert("big", Table::from_rows(fields, &rows).unwrap());
    Arc::new(db)
}

fn start(options: Options) -> ServerHandle {
    serve(TcpListener::bind("127.0.0.1:0").unwrap(), database(), options).unwrap()
}

struct Client(BufReader<TcpStream>);

impl Client {
    fn new(s: &ServerHandle) -> Client {
        let c = TcpStream::connect(s.local_addr()).unwrap();
        // A hanging server fails the test instead of blocking it.
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        Client(BufReader::new(c))
    }
    fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
    }
    /// Lines up to END or ERROR.
    fn receive(&mut self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        loop {
            let mut l = String::new();
            assert!(self.0.read_line(&mut l).unwrap() > 0, "closed after {out:?}");
            let done = l.starts_with("END ") || l.starts_with("ERROR ");
            out.push(l.trim_end_matches('\n').to_string());
            if done {
                return out;
            }
        }
    }
    fn ask(&mut self, language: &str, q: &str) -> Vec<String> {
        self.send(format!("{language} {}\n{q}", q.len()).as_bytes());
        self.receive()
    }
    fn sql(&mut self, q: &str) -> Vec<String> {
        self.ask("SQL", q)
    }
    fn assert_closed(&mut self) {
        match self.0.read(&mut [0; 16]) {
            Ok(0) => {}
            Err(e) if e.kind() == ErrorKind::ConnectionReset || e.kind() == ErrorKind::ConnectionAborted => {}
            r => panic!("still open: {r:?}"),
        }
    }
}

const PING: &str = "SELECT id FROM t WHERE id = 1";
const PONG: [&str; 3] = ["COLUMNS id:i64", "ROW 1", "END 1 unordered"];

#[test]
fn results_and_errors_on_one_connection() {
    let s = start(Options::default());
    let mut c = Client::new(&s);
    // The hidden sort column stays hidden.
    let want = ["COLUMNS g:utf8?\tx:f64?", "ROW a\tNaN", "ROW \\N\t-0.0", "ROW b\t\\N", "ROW a\t0.5", "END 4 ordered"];
    assert_eq!(c.sql("SELECT g, x FROM t ORDER BY id DESC"), want);
    assert_eq!(c.sql("SELECT id FROM t WHERE FALSE"), ["COLUMNS id:i64", "END 0 unordered"]);
    let error = |r: Vec<String>, start: &str| assert!(r.len() == 1 && r[0].starts_with(start), "{r:?}");
    error(c.sql("SELECT nope\nFROM t"), "ERROR sql error at line 1, column 8: unknown column 'nope'");
    error(c.sql(""), "ERROR sql syntax error");
    error(c.sql("SELECT 1 / (id - 1) FROM t"), "ERROR execution integer division by zero");
    error(c.ask("JQIR", "(jqir 1)"), "ERROR plan parse error");
    let deep = format!("{}{}", "(".repeat(100_000), ")".repeat(100_000));
    error(c.ask("JQIR", &deep), "ERROR plan");
    error(c.sql(&format!("SELECT {deep} FROM t")), "ERROR sql query too large");
    c.send(b"SQL 2\n\xff\xfe");
    error(c.receive(), "ERROR request the query is not valid UTF-8");
    let plan = print(&scan("t", &[0]).filter(cmp(jssdb_jqir::CmpOp::Eq, col(0), int(1))).into_plan(&*database()));
    assert_eq!(c.ask("JQIR", &plan), PONG);
    // Two requests in one packet, the first with a CR in its header.
    c.send(format!("SQL {0}\r\n{PING}SQL {0}\n{PING}", PING.len()).as_bytes());
    assert_eq!(c.receive(), PONG);
    assert_eq!(c.receive(), PONG);
}

#[test]
fn data_cannot_break_the_framing() {
    let s = start(Options::default());
    let r = Client::new(&s).sql("SELECT * FROM nasty");
    let mut rows = r[1..r.len() - 1].to_vec();
    rows.sort();
    assert_eq!(r[0], "COLUMNS a\\tb\\n:c:utf8?");
    assert_eq!(rows, ["ROW ", "ROW \\\\", "ROW \\\\N", "ROW a\\tb", "ROW x\\r\\nEND 0 ordered", "ROW ü"]);
    assert_eq!(r.last().unwrap(), "END 6 unordered");
}

#[test]
fn concurrent_clients_get_their_own_results() {
    let s = start(Options::default());
    thread::scope(|scope| {
        for client in 0..12 {
            let s = &s;
            scope.spawn(move || {
                let mut c = Client::new(s);
                for i in 0..25 {
                    let k = (client * 25 + i) % 97;
                    if i % 5 == 4 {
                        let r = c.sql(&format!("SELECT i / (k - {k}) FROM big"));
                        assert_eq!(r, ["ERROR execution integer division by zero"]);
                        continue;
                    }
                    // The rows with i % 97 = k are k, k + 97, ...
                    let own = (0..200_000).skip(k).step_by(97);
                    let (n, sum) = (own.clone().count(), own.sum::<usize>());
                    let r = c.sql(&format!("SELECT count(*) AS n, sum(i) AS s FROM big WHERE k = {k}"));
                    assert_eq!(r[1], format!("ROW {n}\t{sum}"));
                }
            });
        }
    });
}

#[test]
fn malformed_and_oversized_requests() {
    let s = start(Options { max_request_bytes: 1000, max_result_rows: 100, ..Options::default() });
    for (bytes, want) in [
        (&b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n"[..], "ERROR request "),
        (b"SQL\n", "ERROR request "),
        (b"SQL -1\n", "ERROR request "),
        (b"SQL +1\nx", "ERROR request "),
        (b"SQL 99999999999999999999999\n", "ERROR request "),
        (b"sql 1\nx", "ERROR request "),
        (b"\n", "ERROR request "),
        (b"\xff\xfe\xfd\n", "ERROR request "),
        (&[b'A'; 100_000], "ERROR request "),
        (b"SQL 1001\n", "ERROR too-large "),
        (b"JQIR 18446744073709551615\n", "ERROR too-large "),
    ] {
        let mut c = Client::new(&s);
        c.send(bytes);
        let r = c.receive();
        assert!(r.len() == 1 && r[0].starts_with(want), "{r:?}");
        c.assert_closed();
    }
    // An oversized body that is actually sent still gets the message.
    let mut c = Client::new(&s);
    c.send(format!("SQL 50000\n{}", " ".repeat(50_000)).as_bytes());
    assert!(c.receive()[0].starts_with("ERROR too-large"));
    // Too many rows is an ordinary error, and exactly the limit is none.
    let mut c = Client::new(&s);
    assert_eq!(c.sql("SELECT i FROM big WHERE i <= 100"), ["ERROR limit the result has 101 rows, the limit is 100"]);
    assert_eq!(c.sql("SELECT i FROM big WHERE i < 100").len(), 102);
    assert_eq!(c.sql(PING), PONG);
}

#[test]
fn disconnects_do_not_affect_others() {
    let s = start(Options { max_connections: 100, ..Options::default() });
    let mut other = Client::new(&s);
    for i in 0..60 {
        let mut c = TcpStream::connect(s.local_addr()).unwrap();
        let q = "SELECT * FROM big";
        // No header, half a header, half a body, or a response never read.
        let _ = match i % 4 {
            0 => Ok(()),
            1 => c.write_all(b"SQ"),
            2 => c.write_all(b"SQL 500\nSELECT"),
            _ => c.write_all(format!("SQL {}\n{q}", q.len()).as_bytes()),
        };
        drop(c);
        assert_eq!(other.sql(PING), PONG);
    }
    // A half-closed client still gets its answer.
    let mut c = Client::new(&s);
    c.send(format!("SQL {}\n{PING}", PING.len()).as_bytes());
    c.0.get_ref().shutdown(Shutdown::Write).unwrap();
    assert_eq!(c.receive(), PONG);
    c.assert_closed();
}

#[test]
fn slow_clients_are_dropped() {
    let s = start(Options { read_timeout: Duration::from_millis(300), ..Options::default() });
    let mut idle = Client::new(&s);
    // One byte at a time never exceeds a per-read timeout, but does exceed the deadline.
    let mut trickle = Client::new(&s);
    trickle.send(b"SQL 1000\n");
    let t = Instant::now();
    while trickle.0.get_mut().write_all(b" ").is_ok() {
        assert!(t.elapsed() < Duration::from_secs(10), "never dropped");
        thread::sleep(Duration::from_millis(20));
    }
    idle.assert_closed();
    assert_eq!(Client::new(&s).sql(PING), PONG);
}

#[test]
fn connection_limit() {
    let s = start(Options { max_connections: 2, ..Options::default() });
    let mut a = Client::new(&s);
    let mut b = Client::new(&s);
    assert_eq!((a.sql(PING), b.sql(PING)), (PONG.map(String::from).to_vec(), PONG.map(String::from).to_vec()));
    let mut c = Client::new(&s);
    assert_eq!(c.receive(), ["ERROR busy too many connections"]);
    c.assert_closed();
    assert_eq!(a.sql(PING), PONG);
    // The place of a client that left becomes free.
    drop(b);
    let t = Instant::now();
    loop {
        let mut c = Client::new(&s);
        let n = PING.len();
        let sent = c.0.get_mut().write_all(format!("SQL {n}\n{PING}").as_bytes());
        let mut line = String::new();
        if sent.is_ok() && c.0.read_line(&mut line).is_ok() && line.starts_with("COLUMNS") {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(10), "place never freed");
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn shutdown_closes_idle_and_finishes_running() {
    // Runs in a thread so that a hang is reported.
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let s = start(Options::default());
        let addr = s.local_addr();
        let mut idle = Client::new(&s);
        assert_eq!(idle.sql(PING), PONG);
        let mut partial = Client::new(&s);
        partial.send(b"SQL 100\nSELECT");
        let mut busy = Client::new(&s);
        let q = "SELECT * FROM big ORDER BY k DESC, i";
        busy.send(format!("SQL {}\n{q}", q.len()).as_bytes());
        // Once the answer has begun, the query counts as running.
        let mut first = String::new();
        busy.0.read_line(&mut first).unwrap();
        let reader = thread::spawn(move || busy.receive());
        s.shutdown();
        assert_eq!(reader.join().unwrap().last().unwrap(), "END 200000 ordered");
        idle.assert_closed();
        partial.assert_closed();
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err());
        tx.send(()).unwrap();
    });
    rx.recv_timeout(Duration::from_secs(20)).expect("shutdown hangs or failed");
}

/// Some 10^12 rows, so it does not end by itself.
const ENDLESS: &str = "SELECT count(*) FROM big a JOIN big b ON a.k = b.k JOIN big c ON a.k = c.k";

/// A server that tells when it starts to execute a query and how that ended.
fn observed(options: Options) -> (ServerHandle, mpsc::Receiver<Option<Error>>) {
    let (tx, rx) = mpsc::channel();
    let run: jssdb_server::Runner = Box::new(move |p, db, _, cancel| {
        let _ = tx.send(None);
        let r = execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel);
        let _ = tx.send(r.as_ref().err().cloned());
        r
    });
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    (serve_with(listener, database(), options, run).unwrap(), rx)
}

const SOON: Duration = Duration::from_secs(20);

#[test]
fn a_query_over_the_time_limit_is_stopped() {
    let s = start(Options { query_timeout: Some(Duration::from_millis(300)), ..Options::default() });
    let mut c = Client::new(&s);
    for _ in 0..2 {
        assert_eq!(c.sql(ENDLESS), ["ERROR timeout the query exceeded its time limit"]);
        assert_eq!(c.sql(PING), PONG);
    }
}

#[test]
fn a_query_whose_client_left_is_stopped() {
    let (s, events) = observed(Options { query_timeout: None, ..Options::default() });
    let request = format!("SQL {}\n{ENDLESS}", ENDLESS.len());
    let mut c = Client::new(&s);
    c.send(request.as_bytes());
    assert_eq!(events.recv_timeout(SOON).unwrap(), None);
    drop(c);
    assert_eq!(events.recv_timeout(SOON).expect("still running"), Some(Error::Cancelled));
    // Who closes only the sending side is told why there is no result.
    let mut c = Client::new(&s);
    c.send(request.as_bytes());
    c.0.get_ref().shutdown(Shutdown::Write).unwrap();
    assert_eq!(c.receive(), ["ERROR cancelled the client closed its side of the connection"]);
    c.assert_closed();
    assert_eq!(Client::new(&s).sql(PING), PONG);
}

#[test]
fn input_that_waits_is_neither_a_disconnect_nor_lost() {
    // Queries that take longer than a client that seems to have left is given.
    let run: jssdb_server::Runner = Box::new(|p, db, _, cancel| {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            cancel.check()?;
            thread::sleep(Duration::from_millis(5));
        }
        execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel)
    });
    let s = serve_with(TcpListener::bind("127.0.0.1:0").unwrap(), database(), Options::default(), run).unwrap();
    thread::scope(|scope| {
        // Nothing waits; the next request waits; the beginning of one waits.
        for pipelined in [0, 100, 7] {
            let s = &s;
            scope.spawn(move || {
                let mut c = Client::new(s);
                let request = format!("SQL {}\n{PING}", PING.len());
                let sent = pipelined.min(request.len());
                c.send(request.as_bytes());
                c.send(&request.as_bytes()[..sent]);
                assert_eq!(c.receive(), PONG);
                c.send(&request.as_bytes()[sent..]);
                assert_eq!(c.receive(), PONG);
            });
        }
    });
}

#[test]
fn shutdown_stops_running_queries_with_an_error() {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let (s, events) = observed(Options { query_timeout: None, ..Options::default() });
        let request = format!("SQL {}\n{ENDLESS}", ENDLESS.len());
        let (mut a, mut b) = (Client::new(&s), Client::new(&s));
        a.send(request.as_bytes());
        // Unread input must not cost the client its answer.
        b.send(request.repeat(20).as_bytes());
        for _ in 0..2 {
            assert_eq!(events.recv_timeout(SOON).unwrap(), None);
        }
        s.shutdown();
        for c in [&mut a, &mut b] {
            assert_eq!(c.receive(), ["ERROR shutdown the server is shutting down"]);
            c.assert_closed();
        }
        tx.send(()).unwrap();
    });
    rx.recv_timeout(SOON).expect("shutdown hangs or failed");
}

#[test]
fn only_loopback_is_served() {
    // Port 0 on all interfaces; nothing is accepted, the server refuses at once.
    let l = TcpListener::bind("0.0.0.0:0").unwrap();
    let e = serve(l, database(), Options::default()).err().expect("refused");
    assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    if let Ok(l) = TcpListener::bind("[::1]:0") {
        let s = serve(l, database(), Options::default()).unwrap();
        assert_eq!(Client::new(&s).sql(PING), PONG);
    }
}

#[test]
fn a_query_waits_for_its_turn_and_can_be_stopped_while_it_waits() {
    let (s, events) = observed(Options { max_running: 1, short_query: Duration::ZERO, query_timeout: None, ..Options::default() });
    let endless = format!("SQL {}\n{ENDLESS}", ENDLESS.len());
    let mut first = Client::new(&s);
    first.send(endless.as_bytes());
    assert_eq!(events.recv_timeout(SOON).unwrap(), None);
    // The first of these two gives up, the other gets its turn after the endless query.
    let mut quits = Client::new(&s);
    quits.send(format!("SQL {}\n{PING}", PING.len()).as_bytes());
    quits.0.get_ref().shutdown(Shutdown::Write).unwrap();
    let mut waits = Client::new(&s);
    waits.send(format!("SQL {}\n{PING}", PING.len()).as_bytes());
    assert_eq!(quits.receive(), ["ERROR cancelled the client closed its side of the connection"]);
    assert!(events.try_recv().is_err(), "a second query started");
    drop(first);
    assert_eq!(events.recv_timeout(SOON).unwrap(), Some(Error::Cancelled));
    assert_eq!(waits.receive(), PONG);
}

#[test]
fn a_short_query_does_not_wait_for_long_ones() {
    // Trials are long enough for a slow machine.
    let short_query = Duration::from_millis(500);
    let (s, events) = observed(Options { max_running: 2, short_query, query_timeout: None, ..Options::default() });
    let endless = format!("SQL {}\n{ENDLESS}", ENDLESS.len());
    let mut long: Vec<_> = (0..3).map(|_| Client::new(&s)).collect();
    long.iter_mut().for_each(|c| c.send(endless.as_bytes()));
    // Two hold the places, the third fails its trial and waits.
    for want in [None, None, None, Some(Error::DeadlineExceeded)] {
        assert_eq!(events.recv_timeout(SOON).unwrap(), want);
    }
    let mut c = Client::new(&s);
    for _ in 0..3 {
        assert_eq!(c.sql(PING), PONG);
    }
    s.shutdown();
    for c in &mut long {
        assert_eq!(c.receive(), ["ERROR shutdown the server is shutting down"]);
    }
}

#[test]
fn waiting_counts_towards_the_time_limit_and_ends_with_the_server() {
    let limit = Some(Duration::from_millis(300));
    let s = start(Options { max_running: 1, query_timeout: limit, ..Options::default() });
    let endless = format!("SQL {}\n{ENDLESS}", ENDLESS.len());
    let mut clients: Vec<_> = (0..4).map(|_| Client::new(&s)).collect();
    clients.iter_mut().for_each(|c| c.send(endless.as_bytes()));
    for c in &mut clients {
        assert_eq!(c.receive(), ["ERROR timeout the query exceeded its time limit"]);
    }
    let (s, events) = observed(Options { max_running: 1, short_query: Duration::ZERO, query_timeout: None, ..Options::default() });
    let mut clients: Vec<_> = (0..4).map(|_| Client::new(&s)).collect();
    clients.iter_mut().for_each(|c| c.send(endless.as_bytes()));
    assert_eq!(events.recv_timeout(SOON).unwrap(), None);
    s.shutdown();
    // A request that had not been read yet is dropped without an answer.
    let mut told = 0;
    for c in &mut clients {
        let mut line = String::new();
        if c.0.read_line(&mut line).is_ok_and(|n| n > 0) {
            assert_eq!(line, "ERROR shutdown the server is shutting down\n");
            told += 1;
        }
    }
    assert!(told >= 1);
}
