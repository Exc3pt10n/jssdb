//! Changing tables through the server.
mod common;

use common::Client;
use jssdb_execution::{Backend, Limits, execute_with};
use jssdb_persist::{Dir, DirFile, Store};
use jssdb_server::{Options, Runner, ServerHandle, Writes, serve, serve_writes};
use jssdb_storage::load_csv;
use jssdb_types::Error;
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(20);

/// Called when a file is to be made durable.
type OnSync = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

/// A directory in memory that outlives its stores.
#[derive(Clone, Default)]
struct Disk {
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    on_sync: Arc<Mutex<Option<OnSync>>>,
}

struct Open(Disk, String);

impl Disk {
    fn on_sync(&self, f: impl Fn() -> io::Result<()> + Send + Sync + 'static) {
        *self.on_sync.lock().unwrap() = Some(Arc::new(f));
    }
    fn store(&self) -> Store {
        Store::open_in(Box::new(self.clone())).unwrap()
    }
}

impl Dir for Disk {
    fn list(&self) -> io::Result<Vec<String>> {
        Ok(self.files.lock().unwrap().keys().cloned().collect())
    }
    fn read(&self, name: &str) -> io::Result<(Box<dyn Read>, u64)> {
        let bytes = self.files.lock().unwrap().get(name).cloned().ok_or(io::ErrorKind::NotFound)?;
        let len = bytes.len() as u64;
        Ok((Box::new(io::Cursor::new(bytes)), len))
    }
    fn create(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        self.files.lock().unwrap().insert(name.into(), vec![]);
        self.open(name)
    }
    fn open(&self, name: &str) -> io::Result<Box<dyn DirFile>> {
        Ok(Box::new(Open(self.clone(), name.into())))
    }
    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        let mut files = self.files.lock().unwrap();
        let bytes = files.remove(from).ok_or(io::ErrorKind::NotFound)?;
        files.insert(to.into(), bytes);
        Ok(())
    }
    fn remove(&self, name: &str) -> io::Result<()> {
        self.files.lock().unwrap().remove(name).map(|_| ()).ok_or(io::ErrorKind::NotFound.into())
    }
    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

impl DirFile for Open {
    fn write_at(&mut self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        let mut files = self.0.files.lock().unwrap();
        let file = files.get_mut(&self.1).unwrap();
        let end = offset as usize + bytes.len();
        file.resize(file.len().max(end), 0);
        file[offset as usize..end].copy_from_slice(bytes);
        Ok(())
    }
    fn set_len(&mut self, len: u64) -> io::Result<()> {
        self.0.files.lock().unwrap().get_mut(&self.1).unwrap().resize(len as usize, 0);
        Ok(())
    }
    fn sync(&mut self) -> io::Result<()> {
        let f = self.0.on_sync.lock().unwrap().clone();
        f.map_or(Ok(()), |f| f())
    }
}

/// Table `t` holds k = 1..=4 with v = 100 each, `big` has 200,000 rows.
fn disk() -> Disk {
    let disk = Disk::default();
    let mut store = disk.store();
    store.create_table("t", load_csv("k:i64,v:i64,s:utf8?\n1,100,a\n2,100,\n3,100,b\n4,100,a\n").unwrap()).unwrap();
    let rows: String = (0..200_000).map(|i| format!("{i},{}\n", i % 97)).collect();
    store.create_table("big", load_csv(&format!("i:i64,k:i64\n{rows}")).unwrap()).unwrap();
    disk
}

fn vectorized() -> Runner {
    Box::new(|p, db, _, cancel| execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel))
}

fn start_with(disk: &Disk, options: Options, read: Runner, write: Runner) -> ServerHandle {
    serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes(disk, write), options, read).unwrap()
}

fn writes(disk: &Disk, run: Runner) -> Writes {
    let (changed, checkpoint_failed) = (Box::new(|_: &_, _: &_, _| {}), Box::new(|e: &_| panic!("{e}")));
    Writes { store: disk.store(), run, changed, checkpoint_at: None, checkpoint_failed }
}

/// A server that makes a checkpoint as soon as it is worth it.
fn start_with_checkpoints(disk: &Disk, read: Runner, failed: mpsc::Sender<String>) -> ServerHandle {
    let checkpoint_failed = Box::new(move |e: &_| failed.send(format!("{e}")).unwrap());
    let writes = Writes { checkpoint_at: Some(1), checkpoint_failed, ..writes(disk, vectorized()) };
    serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes, Options::default(), read).unwrap()
}

fn start(disk: &Disk, options: Options) -> ServerHandle {
    start_with(disk, options, vectorized(), vectorized())
}

fn assert_error(answer: &[String], want: &str) {
    assert!(answer.len() == 1 && answer[0].starts_with(&format!("ERROR {want}")), "{answer:?}, not {want}");
}

const ALL: &str = "SELECT k, v, s FROM t ORDER BY k";
const SUM: &str = "SELECT count(*) AS n, sum(v) AS v FROM t";

#[test]
fn changes_are_visible_to_all_and_stay() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    assert_eq!(a.sql("INSERT INTO t VALUES (5, 1 + 1, 'x\ty'), (6, 7, NULL)"), ["DONE 2 inserted"]);
    assert_eq!(b.sql("UPDATE t SET v = v * 2 WHERE k <= 2"), ["DONE 2 updated"]);
    assert_eq!(a.sql("DELETE FROM t WHERE k IN (3, 4)"), ["DONE 2 deleted"]);
    assert_eq!(a.sql("DELETE FROM t WHERE k = 99"), ["DONE 0 deleted"]);
    assert_eq!(b.sql("INSERT INTO t SELECT k + 10, v, s FROM t WHERE k > 5"), ["DONE 1 inserted"]);
    let want = ["ROW 1\t200\ta", "ROW 2\t200\t\\N", "ROW 5\t2\tx\\ty", "ROW 6\t7\t\\N", "ROW 16\t7\t\\N", "END 5 ordered"];
    assert_eq!(a.sql(ALL)[1..], want);
    // What fails changes nothing and leaves the connection usable.
    assert_error(&a.sql("INSERT INTO t (k, v) VALUES (7, 1), (8, NULL)"), "execution storage error: NULL in non-nullable column 'v'");
    assert_error(&a.sql("UPDATE t SET v = 1 / (k - 16)"), "execution integer division by zero");
    assert_error(&a.sql("DELETE FROM nope"), "sql error");
    assert_error(&a.sql("DROP TABLE nope"), "sql");
    assert_eq!(b.sql(ALL)[1..], want);
    s.shutdown();
    let s = start(&disk, Options::default());
    assert_eq!(Client::new(&s).sql(ALL)[1..], want);
}

#[test]
fn a_server_without_writes_refuses_them() {
    let db = Arc::new(disk().store().database().clone());
    let s = serve(TcpListener::bind("127.0.0.1:0").unwrap(), db, Options::default()).unwrap();
    let mut c = Client::new(&s);
    for q in ["DELETE FROM t", "UPDATE t SET v = 0", "INSERT INTO t VALUES (5, 5, NULL)", "DROP TABLE t", "CREATE TABLE IF NOT EXISTS t (a BIGINT)"] {
        assert_error(&c.sql(q), "read-only");
    }
    assert_eq!(c.sql(SUM)[1], "ROW 4\t400");
}

#[test]
fn a_running_query_keeps_seeing_the_version_it_started_with() {
    let (started, starts) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    let gone = Mutex::new(gone);
    let read: Runner = Box::new(move |p, db, running, cancel| {
        // Only the first query waits.
        if started.send(()).is_ok() {
            let _ = gone.lock().unwrap().recv_timeout(SOON);
        }
        vectorized()(p, db, running, cancel)
    });
    let s = start_with(&disk(), Options::default(), read, vectorized());
    let mut slow = Client::new(&s);
    slow.send(format!("SQL {}\n{SUM}", SUM.len()).as_bytes());
    starts.recv_timeout(SOON).unwrap();
    drop(starts);
    let mut c = Client::new(&s);
    // Neither side waits for the other.
    assert_eq!(c.sql("DELETE FROM t WHERE k = 1"), ["DONE 1 deleted"]);
    assert_eq!(c.sql("INSERT INTO t VALUES (9, 1, NULL), (8, 1, NULL)"), ["DONE 2 inserted"]);
    assert_eq!(c.sql("UPDATE t SET v = v + 1"), ["DONE 5 updated"]);
    assert_eq!(c.sql(SUM)[1], "ROW 5\t307");
    go.send(()).unwrap();
    assert_eq!(slow.receive()[1], "ROW 4\t400");
    assert_eq!(slow.sql(SUM)[1], "ROW 5\t307");
}

#[test]
fn concurrent_writes_lose_nothing_and_readers_see_whole_statements() {
    const CLIENTS: usize = 6;
    const ROUNDS: usize = 25;
    let disk = disk();
    let s = start(&disk, Options::default());
    let writing = AtomicUsize::new(CLIENTS);
    thread::scope(|scope| {
        for client in 0..CLIENTS {
            let (s, writing) = (&s, &writing);
            scope.spawn(move || {
                let mut c = Client::new(s);
                for i in 0..ROUNDS {
                    // Moves one from row 1 to row 2, which only adds up if no update is lost.
                    let move_one = "UPDATE t SET v = CASE k WHEN 1 THEN v - 1 ELSE v + 1 END WHERE k = 1 OR k = 2";
                    assert_eq!(c.sql(move_one), ["DONE 2 updated"]);
                    let k = 1000 + client * ROUNDS + i;
                    assert_eq!(c.sql(&format!("INSERT INTO t VALUES ({k}, 5, 'n'), (-{k}, -5, 'n')")), ["DONE 2 inserted"]);
                    // Its own write is there.
                    assert_eq!(c.sql(&format!("SELECT v FROM t WHERE k = {k}"))[1], "ROW 5");
                    if i % 2 == 0 {
                        assert_eq!(c.sql(&format!("DELETE FROM t WHERE k = {k} OR k = -{k}")), ["DONE 2 deleted"]);
                    }
                }
                writing.fetch_sub(1, Ordering::SeqCst);
            });
        }
        for _ in 0..2 {
            scope.spawn(|| {
                let mut c = Client::new(&s);
                while writing.load(Ordering::SeqCst) > 0 {
                    // Every statement keeps the sum, also between the two uses of the table.
                    let r = c.sql("SELECT sum(a.v) AS a, sum(b.v) AS b FROM t a JOIN t b ON a.k = b.k");
                    assert_eq!(r[1], "ROW 400\t400");
                }
            });
        }
    });
    let n = CLIENTS * ROUNDS;
    let want = [format!("ROW 1\t{}", 100 - n as i64), format!("ROW 2\t{}", 100 + n)];
    let check = |s: &ServerHandle| {
        let mut c = Client::new(s);
        assert_eq!(c.sql("SELECT k, v FROM t WHERE k = 1 OR k = 2 ORDER BY k")[1..3], want);
        assert_eq!(c.sql(SUM)[1], format!("ROW {}\t400", 4 + 2 * CLIENTS * (ROUNDS / 2)));
    };
    check(&s);
    s.shutdown();
    check(&start(&disk, Options::default()));
}

#[test]
fn a_change_is_neither_visible_nor_acknowledged_before_it_is_durable() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (reached, syncs) = mpsc::channel();
    let (go, gone) = mpsc::channel::<io::Result<()>>();
    let gone = Mutex::new(gone);
    disk.on_sync(move || {
        reached.send(()).unwrap();
        gone.lock().unwrap().recv_timeout(SOON).unwrap()
    });
    let (mut writer, mut reader) = (Client::new(&s), Client::new(&s));
    let insert = "INSERT INTO t VALUES (5, 100, NULL)";
    writer.send(format!("SQL {}\n{insert}", insert.len()).as_bytes());
    syncs.recv_timeout(SOON).unwrap();
    assert_eq!(reader.sql(SUM)[1], "ROW 4\t400");
    writer.0.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    assert!(writer.0.get_ref().peek(&mut [0]).is_err(), "answered too early");
    writer.0.get_ref().set_read_timeout(Some(SOON)).unwrap();
    go.send(Ok(())).unwrap();
    assert_eq!(writer.receive(), ["DONE 1 inserted"]);
    assert_eq!(reader.sql(SUM)[1], "ROW 5\t500");

    // If the disk fails, nobody knows whether the change is stored, and nothing may follow it.
    go.send(Err(io::Error::other("disk on fire"))).unwrap();
    assert_error(&writer.sql(insert), "storage I/O error: disk on fire; only a restart");
    for q in [insert, "DELETE FROM t"] {
        assert_error(&reader.sql(q), "read-only nothing was changed, because an earlier write failed");
    }
    assert_eq!(reader.sql(SUM)[1], "ROW 5\t500");
}

#[test]
fn a_write_that_is_tried_twice_happens_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    // The first run lasts until its trial ends.
    let write: Runner = Box::new(move |p, db, running, cancel| {
        while counted.load(Ordering::SeqCst) == 0 {
            if let Err(e) = cancel.check() {
                assert_eq!(e, Error::DeadlineExceeded);
                counted.fetch_add(1, Ordering::SeqCst);
                return Err(e);
            }
            thread::sleep(Duration::from_millis(1));
        }
        counted.fetch_add(1, Ordering::SeqCst);
        vectorized()(p, db, running, cancel)
    });
    let (started, starts) = mpsc::channel();
    let read: Runner = Box::new(move |p, db, running, cancel| {
        let _ = started.send(());
        vectorized()(p, db, running, cancel)
    });
    let options = Options { max_running: 1, short_query: Duration::from_millis(50), query_timeout: None, ..Options::default() };
    let s = start_with(&disk(), options, read, write);
    let endless = "SELECT count(*) FROM big a JOIN big b ON a.k = b.k JOIN big c ON a.k = c.k";
    let mut long = Client::new(&s);
    long.send(format!("SQL {}\n{endless}", endless.len()).as_bytes());
    starts.recv_timeout(SOON).unwrap();
    let mut c = Client::new(&s);
    let insert = "INSERT INTO t SELECT k + 10, v, s FROM t";
    c.send(format!("SQL {}\n{insert}", insert.len()).as_bytes());
    while calls.load(Ordering::SeqCst) == 0 {
        thread::sleep(Duration::from_millis(1));
    }
    // The trial has failed, and now it gets its regular turn.
    drop(long);
    assert_eq!(c.receive(), ["DONE 4 inserted"]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(c.sql(SUM)[1], "ROW 8\t800");
}

#[test]
fn a_write_that_is_stopped_changes_nothing() {
    // Runs until it is stopped.
    let (started, starts) = mpsc::channel();
    let write: Runner = Box::new(move |_, _, _, cancel| {
        let _ = started.send(());
        loop {
            cancel.check()?;
            thread::sleep(Duration::from_millis(1));
        }
    });
    let options = Options { query_timeout: Some(Duration::from_millis(3000)), ..Options::default() };
    let disk = disk();
    let s = start_with(&disk, options, vectorized(), write);
    let delete = "DELETE FROM t WHERE k > 0";
    let request = format!("SQL {}\n{delete}", delete.len());
    // The first one leaves while it runs, the second one waits for its turn all the time.
    let (mut leaves, mut waits) = (Client::new(&s), Client::new(&s));
    leaves.send(request.as_bytes());
    starts.recv_timeout(SOON).unwrap();
    waits.send(request.as_bytes());
    leaves.0.get_ref().shutdown(Shutdown::Write).unwrap();
    assert_error(&leaves.receive(), "cancelled");
    assert_error(&waits.receive(), "timeout");
    let mut last = Client::new(&s);
    while starts.try_recv().is_ok() {}
    last.send(request.as_bytes());
    starts.recv_timeout(SOON).unwrap();
    assert_eq!(waits.sql(SUM)[1], "ROW 4\t400");
    s.shutdown();
    assert_error(&last.receive(), "shutdown");
    assert_eq!(disk.store().database().table("t").unwrap().rows(), 4);
}

#[test]
fn a_write_whose_time_was_up_is_not_stored_even_if_its_query_finished() {
    let write: Runner = Box::new(|p, db, running, _| {
        thread::sleep(Duration::from_millis(400));
        vectorized()(p, db, running, &Default::default())
    });
    let options = Options { query_timeout: Some(Duration::from_millis(200)), ..Options::default() };
    let s = start_with(&disk(), options, vectorized(), write);
    let mut c = Client::new(&s);
    assert_error(&c.sql("DELETE FROM t WHERE k = 1"), "timeout");
    assert_eq!(c.sql(SUM)[1], "ROW 4\t400");
}

#[test]
fn a_shutdown_waits_for_a_change_that_is_being_stored() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (reached, syncs) = mpsc::channel();
    disk.on_sync(move || {
        let _ = reached.send(());
        thread::sleep(Duration::from_millis(300));
        Ok(())
    });
    let mut c = Client::new(&s);
    let q = "DELETE FROM t WHERE k = 1";
    c.send(format!("SQL {}\n{q}", q.len()).as_bytes());
    syncs.recv_timeout(SOON).unwrap();
    s.shutdown();
    assert_eq!(c.receive(), ["DONE 1 deleted"]);
    c.assert_closed();
    assert_eq!(disk.store().database().table("t").unwrap().rows(), 3);
}

/// A page can make the browser connect to any local port and choose much of what is sent, but not how it begins.
#[test]
fn nothing_a_web_page_can_send_is_executed() {
    let s = start(&disk(), Options::default());
    let evil = "SQL 13\nDELETE FROM t";
    let http = |line: &str, body: &str| {
        format!("{line} HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: http://evil.example\r\nContent-Length: {}\r\n\r\n{body}", body.len())
    };
    let long = format!("\n{evil}\n").repeat(5000);
    let requests = [
        http("POST /", evil),
        http("POST /", &format!("\n{evil}")),
        http("POST /", &format!("\r\n\r\n{evil}")),
        http("POST /", &long),
        http("GET /%0aSQL%2013%0aDELETE%20FROM%20t", ""),
        // Methods are free for scripts, if the server agreed when the browser asks it first.
        http("OPTIONS /", ""),
        http("SQL /13", evil),
        http("SQL 13", "DELETE FROM t"),
        // Requests sent one after the other on a connection.
        http("GET /", "") + evil,
        // A web socket, whose first line is that of a GET, too.
        http("GET /", &format!("Upgrade: websocket\r\n\r\n{evil}")),
        // The first bytes of TLS, and of a TURN server's protocol, with the text behind them.
        format!("\u{16}\u{3}\u{1}\n{evil}"),
        format!("\0\u{3}\0\u{8}\n{evil}"),
    ];
    for request in requests {
        let mut c = Client::new(&s);
        // The server may close before everything is sent.
        let _ = c.0.get_mut().write_all(request.as_bytes());
        let mut answer = Vec::new();
        let _ = c.0.read_to_end(&mut answer);
        let answer = String::from_utf8_lossy(&answer);
        assert!(answer.is_empty() || answer.starts_with("ERROR request ") && answer.lines().count() == 1, "{answer}");
        assert_eq!(Client::new(&s).sql(SUM)[1], "ROW 4\t400", "{}", &request[..request.len().min(80)]);
    }
    // The text itself does work.
    let mut c = Client::new(&s);
    c.send(evil.as_bytes());
    assert_eq!(c.receive(), ["DONE 4 deleted"]);
}

fn in_checkpoint() -> bool {
    thread::current().name() == Some("jssdb-checkpoint")
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < SOON, "{what}");
        thread::sleep(Duration::from_millis(1));
    }
}

fn old_log_is_gone(disk: &Disk) -> bool {
    !disk.list().unwrap().contains(&"log-1.wal".to_string())
}

#[test]
fn queries_go_on_during_a_checkpoint_and_writes_wait_for_it() {
    let disk = disk();
    let (reached, syncs) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    let gone = Mutex::new(gone);
    disk.on_sync(move || {
        if in_checkpoint() && reached.send(()).is_ok() {
            gone.lock().unwrap().recv_timeout(SOON).unwrap();
        }
        Ok(())
    });
    // The first query is held until the checkpoint is over.
    let (started, starts) = mpsc::channel();
    let (finish, finished) = mpsc::channel::<()>();
    let finished = Mutex::new(finished);
    let read: Runner = Box::new(move |p, db, running, cancel| {
        if started.send(()).is_ok() {
            finished.lock().unwrap().recv_timeout(SOON).unwrap();
        }
        vectorized()(p, db, running, cancel)
    });
    let (failed, failures) = mpsc::channel();
    let s = start_with_checkpoints(&disk, read, failed);
    let mut old = Client::new(&s);
    old.send(format!("SQL {}\n{SUM}", SUM.len()).as_bytes());
    starts.recv_timeout(SOON).unwrap();
    drop(starts);

    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    assert_eq!(a.sql("UPDATE t SET v = v + 1"), ["DONE 4 updated"]);
    syncs.recv_timeout(SOON).expect("no checkpoint");
    assert_eq!(a.sql(SUM)[1], "ROW 4\t404");
    let delete = "DELETE FROM t WHERE k = 1";
    b.send(format!("SQL {}\n{delete}", delete.len()).as_bytes());
    b.0.get_ref().set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    assert!(b.0.get_ref().peek(&mut [0]).is_err(), "written during a checkpoint");
    b.0.get_ref().set_read_timeout(Some(SOON)).unwrap();
    assert_eq!(a.sql(SUM)[1], "ROW 4\t404");
    drop(syncs);
    go.send(()).unwrap();
    assert_eq!(b.receive(), ["DONE 1 deleted"]);
    assert!(old_log_is_gone(&disk));
    finish.send(()).unwrap();
    assert_eq!(old.receive()[1], "ROW 4\t400");
    assert_eq!(old.sql(SUM)[1], "ROW 3\t303");
    s.shutdown();
    assert!(failures.try_recv().is_err());
    assert_eq!(disk.store().database().table("t").unwrap().rows(), 3);
}

#[test]
fn writes_go_on_after_a_checkpoint_that_found_the_disk_full() {
    let disk = disk();
    disk.on_sync(|| if in_checkpoint() { Err(io::Error::other("disk full")) } else { Ok(()) });
    let before = disk.list().unwrap();
    let (failed, failures) = mpsc::channel();
    let s = start_with_checkpoints(&disk, vectorized(), failed);
    let mut c = Client::new(&s);
    assert_eq!(c.sql("UPDATE t SET v = v + 1"), ["DONE 4 updated"]);
    assert!(failures.recv_timeout(SOON).unwrap().contains("disk full"));
    // Too little for another try.
    assert_eq!(c.sql("DELETE FROM t WHERE k = 1"), ["DONE 1 deleted"]);
    assert_eq!(disk.list().unwrap(), before, "files are left over");
    disk.on_sync(|| Ok(()));
    for _ in 0..20 {
        assert_eq!(c.sql("UPDATE t SET v = v + 1"), ["DONE 3 updated"]);
    }
    wait_until("no second try", || old_log_is_gone(&disk));
    assert_eq!(c.sql(SUM)[1], "ROW 3\t363");
    s.shutdown();
    assert_eq!(disk.store().database().table("t").unwrap().rows(), 3);
}

#[test]
fn a_shutdown_waits_for_a_checkpoint_and_a_large_log_is_folded_at_the_start() {
    let disk = disk();
    let s = start(&disk, Options::default());
    assert_eq!(Client::new(&s).sql("DELETE FROM t WHERE k = 1"), ["DONE 1 deleted"]);
    assert_eq!(Client::new(&s).sql("UPDATE t SET v = v + 1"), ["DONE 3 updated"]);
    s.shutdown();
    assert!(!old_log_is_gone(&disk));
    let (reached, syncs) = mpsc::channel();
    disk.on_sync(move || {
        let _ = reached.send(());
        thread::sleep(Duration::from_millis(100));
        Ok(())
    });
    let (failed, failures) = mpsc::channel();
    let s = start_with_checkpoints(&disk, vectorized(), failed);
    syncs.recv_timeout(SOON).expect("no checkpoint");
    s.shutdown();
    assert!(failures.try_recv().is_err());
    let store = disk.store();
    assert_eq!((store.log_bytes(), store.database().table("t").unwrap().rows()), (0, 3));
}

#[test]
fn tables_are_created_replaced_and_dropped() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    assert_eq!(a.sql("CREATE TABLE new (id BIGINT NOT NULL, p DECIMAL(9,2), d DATE)"), ["DONE 0 created"]);
    assert_eq!(b.sql("INSERT INTO new VALUES (1, 2.5, '2027-01-01')"), ["DONE 1 inserted"]);
    assert_eq!(a.sql("SELECT * FROM new"), ["COLUMNS id:i64\tp:decimal(18,2)?\td:date?", "ROW 1\t2.50\t2027-01-01", "END 1 unordered"]);
    assert_eq!(b.sql("CREATE TABLE sums AS SELECT s, sum(v) AS v FROM t GROUP BY s"), ["DONE 3 created"]);
    assert_eq!(a.sql("CREATE TABLE IF NOT EXISTS sums (x BIGINT)"), ["DONE 0 unchanged"]);
    // With other columns, from its own old rows.
    assert_eq!(a.sql("CREATE OR REPLACE TABLE t AS SELECT k AS id, v * 2 AS w FROM t WHERE k > 1"), ["DONE 3 replaced"]);
    assert_eq!(b.sql("DROP TABLE big"), ["DONE 0 dropped"]);
    assert_eq!(b.sql("DROP TABLE IF EXISTS big"), ["DONE 0 unchanged"]);
    for q in ["SELECT count(*) FROM big", "CREATE TABLE t (a BIGINT)", "CREATE TABLE x (a INTEGER)"] {
        assert_error(&a.sql(q), "sql");
    }
    assert_error(&a.sql("CREATE OR REPLACE TABLE t AS SELECT 1 / (id - 2) AS a FROM t"), "execution integer division by zero");
    // The log has an entry of a table that is then replaced, and one of its successor.
    assert_eq!(a.sql("INSERT INTO t VALUES (9, 9)"), ["DONE 1 inserted"]);
    assert_eq!(a.sql("CREATE OR REPLACE TABLE t AS SELECT * FROM t WHERE id > 2"), ["DONE 3 replaced"]);
    assert_eq!(a.sql("INSERT INTO t VALUES (10, 10)"), ["DONE 1 inserted"]);
    let check = |s: &ServerHandle| {
        let mut c = Client::new(s);
        assert_eq!(c.sql("SELECT * FROM t ORDER BY id")[1..5], ["ROW 3\t200", "ROW 4\t200", "ROW 9\t9", "ROW 10\t10"]);
        assert_eq!(c.sql("SELECT * FROM sums ORDER BY s")[1..4], ["ROW a\t200", "ROW b\t100", "ROW \\N\t100"]);
        assert_error(&c.sql("SELECT count(*) FROM big"), "sql");
    };
    check(&s);
    s.shutdown();
    check(&start(&disk, Options::default()));
}

#[test]
fn a_running_query_keeps_a_table_that_is_replaced_or_dropped() {
    let (started, starts) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    let gone = Mutex::new(gone);
    let held = AtomicUsize::new(2);
    let read: Runner = Box::new(move |p, db, running, cancel| {
        if held.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            started.send(()).unwrap();
            gone.lock().unwrap().recv_timeout(SOON).unwrap();
        }
        vectorized()(p, db, running, cancel)
    });
    let s = start_with(&disk(), Options::default(), read, vectorized());
    let mut slow = [Client::new(&s), Client::new(&s)];
    for c in &mut slow {
        c.send(format!("SQL {}\n{SUM}", SUM.len()).as_bytes());
        starts.recv_timeout(SOON).unwrap();
    }
    let mut c = Client::new(&s);
    assert_eq!(c.sql("CREATE OR REPLACE TABLE t (other TEXT)"), ["DONE 0 replaced"]);
    go.send(()).unwrap();
    assert_eq!(c.sql("DROP TABLE t"), ["DONE 0 dropped"]);
    go.send(()).unwrap();
    for c in &mut slow {
        assert_eq!(c.receive()[1], "ROW 4\t400");
    }
    assert_error(&c.sql(SUM), "sql");
}

/// One client replaces a table again and again while others read and write it.
#[test]
fn readers_see_a_replaced_table_whole_and_no_write_goes_to_the_wrong_one() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let done = std::sync::atomic::AtomicBool::new(false);
    let refused = AtomicUsize::new(0);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut c = Client::new(&s);
                while !done.load(Ordering::SeqCst) {
                    // Each version holds 1000 rows of one kind, and maybe rows with v = 0.
                    let r = c.sql("SELECT sum(v) AS s, min(CASE WHEN v > 0 THEN v END) AS a, max(v) AS b FROM t");
                    let cells: Vec<i64> = r[1][4..].split('\t').map(|x| x.parse().unwrap()).collect();
                    assert!(cells[0] == 1000 * cells[1] && cells[1] == cells[2] || cells[0] == 400, "{r:?}");
                }
            });
        }
        scope.spawn(|| {
            let mut c = Client::new(&s);
            while !done.load(Ordering::SeqCst) {
                for q in ["INSERT INTO t (v, k) VALUES (0, 0)", "UPDATE t SET k = k + 1 WHERE v = 0", "DELETE FROM t WHERE k = 1"] {
                    // The columns change places between compiling and executing.
                    let r = c.sql(q);
                    if !r[0].starts_with("DONE") {
                        assert!(r[0].starts_with("ERROR execution") && r[0].contains("changed"), "{r:?}");
                        refused.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
        });
        let mut c = Client::new(&s);
        for i in 1..150 {
            let columns = ["k, v", "v, k"][i % 2];
            let q = format!("CREATE OR REPLACE TABLE t AS SELECT {columns} FROM (SELECT i + 10 AS k, k - k + {i} AS v FROM big WHERE i < 1000)");
            assert_eq!(c.sql(&q), ["DONE 1000 replaced"]);
        }
        done.store(true, Ordering::SeqCst);
    });
    println!("{refused:?} statements did not fit any more");
    let want = Client::new(&s).sql(SUM);
    s.shutdown();
    assert_eq!(Client::new(&start(&disk, Options::default())).sql(SUM), want);
}

#[test]
fn a_statement_that_waited_while_its_table_was_replaced_is_refused() {
    let (started, starts) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    let gone = Mutex::new(gone);
    let read: Runner = Box::new(move |p, db, running, cancel| {
        started.send(()).unwrap();
        gone.lock().unwrap().recv_timeout(SOON).unwrap();
        vectorized()(p, db, running, cancel)
    });
    let s = start_with(&disk(), Options::default(), read, vectorized());
    let mut first = Client::new(&s);
    let replace = "CREATE OR REPLACE TABLE t AS SELECT v AS w FROM t WHERE k = 1";
    first.send(format!("SQL {}\n{replace}", replace.len()).as_bytes());
    starts.recv_timeout(SOON).unwrap();
    let waiting = ["DELETE FROM t WHERE v = 1", "UPDATE t SET v = 7", "INSERT INTO t SELECT k, v, s FROM t", "CREATE TABLE t2 AS SELECT v FROM t"];
    let mut clients = waiting.map(|q| {
        let mut c = Client::new(&s);
        c.send(format!("SQL {}\n{q}", q.len()).as_bytes());
        c
    });
    // They should be compiled against the old table by then. If one is late, it is refused as well.
    thread::sleep(Duration::from_millis(300));
    go.send(()).unwrap();
    assert_eq!(first.receive(), ["DONE 1 replaced"]);
    for (c, q) in clients.iter_mut().zip(waiting) {
        let r = c.receive();
        assert!(r[0].starts_with("ERROR execution") || r[0].starts_with("ERROR sql"), "{q}: {r:?}");
    }
    go.send(()).unwrap();
    assert_eq!(first.sql("SELECT w FROM t")[1..], ["ROW 100", "END 1 unordered"]);
}

#[test]
fn a_full_disk_stops_a_new_table_and_nothing_else() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let before = disk.list().unwrap();
    disk.on_sync(|| Err(io::Error::other("disk full")));
    let mut c = Client::new(&s);
    for q in ["CREATE TABLE new AS SELECT * FROM big", "CREATE OR REPLACE TABLE t (a BIGINT)"] {
        assert_error(&c.sql(q), "storage I/O error: disk full; nothing was changed, and writing goes on");
    }
    assert_eq!(disk.list().unwrap(), before, "files are left over");
    disk.on_sync(|| Ok(()));
    assert_eq!(c.sql("INSERT INTO t VALUES (5, 100, NULL)"), ["DONE 1 inserted"]);
    assert_eq!(c.sql("CREATE TABLE new AS SELECT k FROM t"), ["DONE 5 created"]);
    s.shutdown();
    let store = disk.store();
    assert_eq!(["t", "new"].map(|t| store.database().table(t).unwrap().rows()), [5, 5]);
}

#[test]
fn a_damaged_table_is_never_replaced_or_dropped() {
    let disk = disk();
    // The file of `t`.
    disk.files.lock().unwrap().get_mut("table-2.dat").unwrap()[0] ^= 1;
    let store = Store::open_salvage_in(Box::new(disk.clone())).unwrap();
    assert_eq!(store.damaged()[0].table, "t");
    let writes = Writes { store, run: vectorized(), changed: Box::new(|_, _, _| {}), checkpoint_at: None, checkpoint_failed: Box::new(|e| panic!("{e}")) };
    let s = serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes, Options::default(), vectorized()).unwrap();
    let mut c = Client::new(&s);
    for q in ["CREATE TABLE t (a BIGINT)", "CREATE OR REPLACE TABLE t (a BIGINT)", "CREATE TABLE IF NOT EXISTS t (a BIGINT)", "DROP TABLE IF EXISTS t"] {
        assert_error(&c.sql(q), "execution table 't' is damaged");
    }
    assert_eq!(c.sql("DROP TABLE big"), ["DONE 0 dropped"]);
    assert!(disk.list().unwrap().contains(&"table-2.dat".to_string()));
}
