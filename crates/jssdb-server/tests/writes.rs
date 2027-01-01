//! Changing tables through the server.
mod common;
mod disk;

use common::Client;
use disk::{Disk, SOON, assert_error, disk, start, start_with, start_with_checkpoints, vectorized};
use jssdb_persist::Dir;
use jssdb_server::{Options, Runner, ServerHandle, serve};
use jssdb_types::Error;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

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

    // While the disk fails, nobody knows whether the change is stored, and nothing may follow it.
    disk.on_sync(|| Err(io::Error::other("disk on fire")));
    assert_error(&writer.sql(insert), "storage I/O error: disk on fire; the change cannot be undone yet");
    for q in [insert, "DELETE FROM t"] {
        assert_error(&reader.sql(q), "read-only nothing was changed, because an earlier write failed");
    }
    assert_eq!(reader.sql(SUM)[1], "ROW 5\t500");
    // Once it works again, the change is undone and others go on.
    disk.on_sync(|| Ok(()));
    assert_eq!(writer.sql(insert), ["DONE 1 inserted"]);
    assert_eq!(reader.sql(SUM)[1], "ROW 6\t600");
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

/// Holds the thread that makes checkpoints before each file is durable, until what is returned second is told to
/// go on or dropped. The first tells when it got there.
fn hold_checkpoints(disk: &Disk) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
    let (reached, syncs) = mpsc::channel();
    let (go, gone) = mpsc::channel::<()>();
    let gone = Mutex::new(gone);
    disk.on_sync(move || {
        if in_checkpoint() && reached.send(()).is_ok() {
            let r = gone.lock().unwrap().recv_timeout(SOON);
            assert_ne!(r, Err(mpsc::RecvTimeoutError::Timeout));
        }
        Ok(())
    });
    (syncs, go)
}

#[test]
fn queries_and_writes_go_on_during_a_checkpoint() {
    let disk = disk();
    let (syncs, go) = hold_checkpoints(&disk);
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
    // A transaction that began before the end sees no difference.
    assert_eq!(b.sql("BEGIN"), ["DONE 0 begun"]);
    assert_eq!(b.sql(SUM)[1], "ROW 4\t404");
    assert_eq!(a.sql("DELETE FROM t WHERE k = 1"), ["DONE 1 deleted"]);
    assert_eq!(a.sql("CREATE TABLE new AS SELECT k FROM t").len(), 1);
    assert_eq!(a.sql(SUM)[1], "ROW 3\t303");
    assert!(!old_log_is_gone(&disk), "the checkpoint is not over");
    // What a crash would leave now.
    let crashed = Disk::default();
    *crashed.files.lock().unwrap() = disk.files.lock().unwrap().clone();
    assert_eq!(crashed.store().database().table("t").unwrap().rows(), 3);
    drop(syncs);
    drop(go);
    wait_until("the checkpoint does not end", || old_log_is_gone(&disk));
    assert_eq!(b.sql(SUM)[1], "ROW 4\t404");
    assert_eq!(b.sql("UPDATE t SET v = 0 WHERE k = 2"), ["DONE 1 updated"]);
    assert_eq!(b.sql("COMMIT").len(), 1);
    finish.send(()).unwrap();
    assert_eq!(old.receive()[1], "ROW 4\t400");
    assert_eq!(old.sql(SUM)[1], "ROW 3\t202");
    s.shutdown();
    assert!(failures.try_recv().is_err());
    assert_eq!(disk.store().database().table("t").unwrap().rows(), 3);
}

#[test]
fn writes_wait_once_very_much_was_written_during_a_checkpoint() {
    let disk = disk();
    let (syncs, go) = hold_checkpoints(&disk);
    let (failed, failures) = mpsc::channel();
    let s = start_with_checkpoints(&disk, vectorized(), failed);
    let mut a = Client::new(&s);
    assert_eq!(a.sql("UPDATE t SET v = v + 1"), ["DONE 4 updated"]);
    syncs.recv_timeout(SOON).expect("no checkpoint");
    // Each takes 3.2 MB.
    let insert = "INSERT INTO big SELECT i, k FROM big WHERE i < 200000 LIMIT 200000";
    a.0.get_ref().set_read_timeout(Some(Duration::from_millis(1500))).unwrap();
    let mut done = 0;
    loop {
        a.send(format!("SQL {}\n{insert}", insert.len()).as_bytes());
        if a.0.get_ref().peek(&mut [0]).is_err() {
            break;
        }
        assert_eq!(a.receive(), ["DONE 200000 inserted"]);
        done += 1;
        assert!(done < 8, "nothing stops the writes");
    }
    assert!(done > 4, "stopped after {done}");
    // Queries do not care.
    assert_eq!(Client::new(&s).sql(SUM)[1], "ROW 4\t404");
    a.0.get_ref().set_read_timeout(Some(SOON)).unwrap();
    drop(syncs);
    drop(go);
    assert_eq!(a.receive(), ["DONE 200000 inserted"]);
    s.shutdown();
    assert!(failures.try_recv().is_err());
    assert_eq!(disk.store().database().table("big").unwrap().rows(), 200_000 * (done + 2));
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
    // The failure is history. The next checkpoint comes as early as if there had been none.
    let logs = || disk.list().unwrap().into_iter().filter(|f| f.starts_with("log-")).collect::<Vec<_>>();
    let second = logs();
    assert_eq!(c.sql("UPDATE t SET v = v + 1"), ["DONE 3 updated"]);
    wait_until("the failure still delays checkpoints", || logs() != second);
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
