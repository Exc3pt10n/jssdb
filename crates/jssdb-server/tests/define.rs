//! Creating, replacing and dropping tables through the server.
mod common;
mod disk;

use common::Client;
use disk::{SOON, assert_error, disk, start, start_with, vectorized};
use jssdb_execution::{Backend, VectorOptions};
use jssdb_persist::{Dir, Store};
use jssdb_server::{Options, Runner, ServerHandle, Writes, serve_writes};
use jssdb_types::Value;
use std::io;
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};
use std::thread;
use std::time::Duration;

const SUM: &str = "SELECT count(*) AS n, sum(v) AS v FROM t";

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

/// Results of many rows are gathered in another way than those of few.
#[test]
fn many_rows_are_stored_like_few() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    let values = "i, CASE WHEN k BETWEEN 20 AND 40 THEN NULL ELSE k END AS k, CASE WHEN k > 5 THEN 'text ' || CAST(k AS VARCHAR) END AS s, \
                  k > 50 AS b, CAST(i AS DOUBLE) / 3 AS f, CAST(k AS DECIMAL(9,2)) AS d, 'ü' || CAST(i AS VARCHAR) AS u";
    let few = (0..3).map(|n| format!("i BETWEEN {} AND {}", n * 60_000, n * 60_000 + 59_999));
    let few: Vec<_> = few.chain(["i >= 180000".into()]).collect();
    assert_eq!(c.sql(&format!("CREATE TABLE whole AS SELECT {values} FROM big")), ["DONE 200000 created"]);
    assert_eq!(c.sql(&format!("CREATE TABLE added AS SELECT {values} FROM big WHERE i < 0")), ["DONE 0 created"]);
    assert_eq!(c.sql(&format!("INSERT INTO added SELECT {values} FROM big")), ["DONE 200000 inserted"]);
    // Single rows by way of small tables.
    assert_eq!(c.sql(&format!("CREATE TABLE parts AS SELECT {values} FROM big WHERE i < 0")), ["DONE 0 created"]);
    for (n, w) in few.iter().enumerate() {
        assert!(c.sql(&format!("CREATE TABLE p{n} AS SELECT * FROM big WHERE {w}"))[0].ends_with("created"));
        assert!(c.sql(&format!("INSERT INTO parts SELECT {values} FROM p{n}"))[0].ends_with("inserted"));
    }
    for (a, b) in [("whole", "parts"), ("added", "parts"), ("parts", "whole")] {
        assert_eq!(c.sql(&format!("SELECT count(*) AS n FROM (SELECT * FROM {a} EXCEPT ALL SELECT * FROM {b}) x"))[1], "ROW 0");
    }
    assert_error(&c.sql("CREATE TABLE bad AS SELECT 1 / (i - 150000) AS a FROM big"), "execution integer division by zero");
    assert_error(&c.sql("SELECT * FROM bad"), "sql");
}

/// Also with several threads, and if the rows do not fit into memory.
#[test]
fn many_rows_keep_the_order_of_their_query() {
    let mut want: Vec<(i64, i64)> = (0..200_000).map(|i| (i, i % 97)).collect();
    want.sort_by_key(|(i, k)| (-k, *i));
    for room in [usize::MAX, 0] {
        for threads in [1, 4] {
            let disk = disk();
            let mut w = disk::writes(&disk, vectorized());
            w.store.set_room(room);
            let options = Options { backend: Backend::Vectorized(VectorOptions::default().with_threads(threads)), ..Options::default() };
            let s = serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), w, options, vectorized()).unwrap();
            let mut c = Client::new(&s);
            let sorted = "SELECT i, k, 'text ' || CAST(i AS VARCHAR) AS s FROM big ORDER BY k DESC, i";
            assert_eq!(c.sql(&format!("CREATE TABLE made AS {sorted}")), ["DONE 200000 created"]);
            assert_eq!(c.sql("CREATE TABLE added (i BIGINT, k BIGINT, s TEXT)"), ["DONE 0 created"]);
            assert_eq!(c.sql(&format!("INSERT INTO added {sorted}")), ["DONE 200000 inserted"]);
            drop(c);
            s.shutdown();
            let store = disk.store();
            for name in ["made", "added"] {
                let t = store.database().table(name).unwrap();
                t.load().unwrap();
                let row = |r| [0, 1, 2].map(|c: usize| t.columns()[c].get(r));
                let is = |r, (i, k): (i64, i64)| row(r) == [Value::Int64(i), Value::Int64(k), Value::Utf8(format!("text {i}"))];
                assert!(t.rows() == want.len() && want.iter().enumerate().all(|(r, w)| is(r, *w)), "{name}, {threads} threads, room {room}");
            }
        }
    }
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
    let replace = |c: &mut Client, i: usize| {
        let columns = ["k, v", "v, k"][i % 2];
        let q = format!("CREATE OR REPLACE TABLE t AS SELECT {columns} FROM (SELECT i + 10 AS k, k - k + {i} AS v FROM big WHERE i < 1000)");
        assert_eq!(c.sql(&q), ["DONE 1000 replaced"]);
    };
    // The others would delete a row of the original table.
    replace(&mut Client::new(&s), 150);
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut c = Client::new(&s);
                while !done.load(Ordering::SeqCst) {
                    // Each version holds 1000 rows of one kind, and maybe rows with v = 0.
                    let r = c.sql("SELECT sum(v) AS s, min(CASE WHEN v > 0 THEN v END) AS a, max(v) AS b FROM t");
                    let cells: Vec<i64> = r[1][4..].split('\t').map(|x| x.parse().unwrap()).collect();
                    assert!(cells[0] == 1000 * cells[1] && cells[1] == cells[2], "{r:?}");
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
            replace(&mut c, i);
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
    let writes = Writes {
        store,
        run: vectorized(),
        changed: Box::new(|_, _, _| {}),
        checkpoint_at: None,
        checkpoint_failed: Box::new(|e| panic!("{e}")),
        files: None,
    };
    let s = serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes, Options::default(), vectorized()).unwrap();
    let mut c = Client::new(&s);
    for q in ["CREATE TABLE t (a BIGINT)", "CREATE OR REPLACE TABLE t (a BIGINT)", "CREATE TABLE IF NOT EXISTS t (a BIGINT)", "DROP TABLE IF EXISTS t"] {
        assert_error(&c.sql(q), "execution table 't' is damaged");
    }
    assert_eq!(c.sql("DROP TABLE big"), ["DONE 0 dropped"]);
    assert!(disk.list().unwrap().contains(&"table-2.dat".to_string()));
}

#[test]
fn a_transaction_notices_that_its_table_was_replaced() {
    let s = start(&disk(), Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    for change in ["CREATE OR REPLACE TABLE t AS SELECT * FROM t", "DROP TABLE t"] {
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        assert_eq!(a.sql("INSERT INTO t VALUES (5, 100, NULL)"), ["DONE 1 inserted"]);
        assert!(b.sql(change)[0].starts_with("DONE"));
        // It goes on with its own version, but cannot store it.
        assert_eq!(a.sql(SUM)[1], "ROW 5\t500");
        assert_error(&a.sql("COMMIT"), "conflict");
    }
    assert_error(&a.sql(SUM), "sql");
    // Another table is no obstacle, and neither is a change that is not made.
    assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
    assert_eq!(a.sql("DELETE FROM big WHERE i > 1"), ["DONE 199998 deleted"]);
    assert_eq!(b.sql("CREATE TABLE t (a BIGINT)"), ["DONE 0 created"]);
    assert_eq!(b.sql("CREATE TABLE IF NOT EXISTS big (a BIGINT)"), ["DONE 0 unchanged"]);
    assert_eq!(a.sql("COMMIT"), ["DONE 199998 committed"]);
}

#[test]
fn views_follow_their_tables_and_stay() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    assert_eq!(a.sql("CREATE VIEW sums AS SELECT s, sum(v) AS v FROM t GROUP BY s"), ["DONE 0 created"]);
    assert_eq!(a.sql("CREATE VIEW top AS SELECT max(v) AS v FROM sums"), ["DONE 0 created"]);
    assert_eq!(b.sql("SELECT v FROM top")[1], "ROW 200");
    assert_eq!(b.sql("UPDATE t SET v = 1000 WHERE k = 3"), ["DONE 1 updated"]);
    assert_eq!(b.sql("SELECT v FROM top")[1], "ROW 1000");
    // In a statement that writes, too.
    assert_eq!(b.sql("CREATE TABLE copy AS SELECT s, v FROM sums"), ["DONE 3 created"]);
    assert_eq!(b.sql("INSERT INTO copy SELECT 'top', v FROM top"), ["DONE 1 inserted"]);
    for q in ["DROP TABLE sums", "DROP VIEW t", "INSERT INTO top VALUES (1)", "DELETE FROM top", "CREATE TABLE top (a BIGINT)",
        "CREATE VIEW t AS SELECT 1 AS a FROM big"] {
        assert_error(&a.sql(q), "sql");
    }
    assert_error(&a.sql("DROP TABLE t"), "execution the view 'sums' needs 't'");
    assert_error(&a.sql("DROP VIEW sums"), "execution the view 'top' needs 'sums'");
    assert_error(&a.sql("CREATE OR REPLACE TABLE t AS SELECT k FROM t"), "execution that would break a view");
    // A table and the view on it, created together, and seen by nobody else before the end.
    for end in ["ROLLBACK", "COMMIT"] {
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        assert_eq!(a.sql("CREATE TABLE n (x BIGINT)"), ["DONE 0 created"]);
        assert_eq!(a.sql("CREATE VIEW nv AS SELECT sum(x) AS x FROM n"), ["DONE 0 created"]);
        assert_eq!(a.sql("INSERT INTO n VALUES (3), (4)"), ["DONE 2 inserted"]);
        assert_eq!(a.sql("SELECT x FROM nv")[1], "ROW 7");
        assert_error(&b.sql("SELECT x FROM nv"), "sql");
        assert!(a.sql(end)[0].starts_with("DONE"));
    }
    assert_eq!(b.sql("SELECT x FROM nv")[1], "ROW 7");
    assert_eq!(b.sql("DROP VIEW sums CASCADE"), ["DONE 0 dropped"]);
    assert_error(&a.sql("SELECT v FROM top"), "sql");
    s.shutdown();
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    assert_eq!(c.sql("SELECT x FROM nv")[1], "ROW 7");
    assert_eq!(c.sql("DROP TABLE n CASCADE"), ["DONE 0 dropped"]);
    assert_error(&c.sql("SELECT x FROM nv"), "sql");
}

/// Each of the two statements is fine on its own, but not both.
#[test]
fn a_view_and_the_loss_of_its_table_conflict() {
    let s = start(&disk(), Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    for (mine, others, fits) in [
        ("CREATE VIEW v AS SELECT v FROM t", "DROP TABLE t", false),
        ("DROP TABLE big", "CREATE VIEW v AS SELECT i FROM big", false),
        ("CREATE VIEW w AS SELECT i FROM big", "INSERT INTO big VALUES (-1, 0)", true),
    ] {
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        assert!(a.sql(mine)[0].starts_with("DONE"), "{mine}");
        assert!(b.sql(others)[0].starts_with("DONE"), "{others}");
        let r = a.sql("COMMIT");
        assert!(r[0].starts_with(if fits { "DONE" } else { "ERROR conflict" }), "{mine}, {others}: {r:?}");
    }
    assert_eq!(b.sql("SELECT min(i) AS i FROM w")[1], "ROW -1");
}

#[test]
fn tables_are_altered() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    // Rows that are only in the log count, too.
    assert_eq!(a.sql("INSERT INTO t VALUES (5, 7, 'e')"), ["DONE 1 inserted"]);
    assert_eq!(a.sql("ALTER TABLE t ADD note TEXT, RENAME v TO w, ALTER k TYPE DECIMAL(9,1)"), ["DONE 5 altered"]);
    assert_eq!(b.sql("INSERT INTO t VALUES (6.5, 8, NULL, 'x')"), ["DONE 1 inserted"]);
    assert_eq!(b.sql("ALTER TABLE t ADD COLUMN IF NOT EXISTS note TEXT"), ["DONE 0 unchanged"]);
    assert_error(&b.sql("ALTER TABLE t ALTER s SET NOT NULL"), "execution NULL in non-nullable column 's'");
    for end in ["ROLLBACK", "COMMIT"] {
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        assert_eq!(a.sql("UPDATE t SET s = 'none' WHERE s IS NULL"), ["DONE 2 updated"]);
        assert_eq!(a.sql("ALTER TABLE t ALTER s SET NOT NULL, RENAME TO new"), ["DONE 6 altered"]);
        assert_eq!(a.sql("DELETE FROM new WHERE k < 4"), ["DONE 3 deleted"]);
        assert_error(&a.sql("SELECT * FROM t"), "sql");
        assert!(a.sql("ROLLBACK")[0].starts_with("DONE"));
        // Once more without the mistake, which has ended the transaction.
        assert_eq!(b.sql("SELECT count(*) AS n FROM t")[1], "ROW 6");
        for q in ["BEGIN", "UPDATE t SET s = 'none' WHERE s IS NULL", "ALTER TABLE t ALTER s SET NOT NULL, RENAME TO new", "DELETE FROM new WHERE k < 4", end] {
            assert!(a.sql(q)[0].starts_with("DONE"), "{q}");
        }
    }
    let check = |s: &ServerHandle| {
        let mut c = Client::new(s);
        let want = ["COLUMNS k:decimal(18,1)?\tw:i64?\ts:utf8\tnote:utf8?", "ROW 4.0\t100\ta\t\\N", "ROW 5.0\t7\te\t\\N", "ROW 6.5\t8\tnone\tx"];
        let got = c.sql("SELECT * FROM new ORDER BY k");
        assert_eq!(got[1..4], want[1..]);
        assert_error(&c.sql("SELECT * FROM t"), "sql");
    };
    check(&s);
    // Who has changed rows of the old table meanwhile has to begin again.
    assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
    assert_eq!(a.sql("DELETE FROM new WHERE k = 4"), ["DONE 1 deleted"]);
    assert_eq!(b.sql("ALTER TABLE new ALTER note DROP NOT NULL, ADD z BIGINT"), ["DONE 3 altered"]);
    assert_error(&a.sql("COMMIT"), "conflict");
    assert_eq!(b.sql("ALTER TABLE new DROP z"), ["DONE 3 altered"]);
    s.shutdown();
    check(&start(&disk, Options::default()));
}

#[test]
fn rules_hold_for_every_way_to_write() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    for (q, done) in [
        ("CREATE TABLE p (id BIGINT PRIMARY KEY, name TEXT DEFAULT 'none' UNIQUE)", "DONE 0 created"),
        ("CREATE TABLE c (id BIGINT REFERENCES p, n BIGINT DEFAULT 1 CHECK (n > 0))", "DONE 0 created"),
        ("INSERT INTO p (id) VALUES (1)", "DONE 1 inserted"),
        ("INSERT INTO c (id) VALUES (1), (NULL)", "DONE 2 inserted"),
    ] {
        assert_eq!(a.sql(q), [done], "{q}");
    }
    let check = |c: &mut Client| {
        for (q, m) in [
            ("INSERT INTO p VALUES (1, 'x')", "primary key 'p_pkey'"),
            ("INSERT INTO p (id) VALUES (2)", "unique constraint 'p_name_key'"),
            ("INSERT INTO c VALUES (2, 2)", "foreign key 'c_id_fkey'"),
            ("UPDATE c SET n = n - 1", "check constraint 'c_n_check'"),
            ("DELETE FROM p", "rows of 'c' still refer to (id) = (1) of 'p'"),
            ("MERGE INTO p USING c ON p.id = c.id + 1 WHEN NOT MATCHED THEN INSERT (id, name) VALUES (1, 'x')", "primary key 'p_pkey'"),
            ("MERGE INTO p USING c ON p.id = c.id + 1 WHEN NOT MATCHED AND c.id = 1 THEN INSERT (id) VALUES (5)", "unique constraint 'p_name_key'"),
            ("MERGE INTO c USING p ON c.id = p.id WHEN MATCHED THEN UPDATE SET n = 0", "check constraint 'c_n_check'"),
            ("MERGE INTO c USING p ON c.id = p.id + 1 WHEN NOT MATCHED THEN INSERT (id) VALUES (p.id + 1)", "foreign key 'c_id_fkey'"),
            ("UPDATE c SET n = 0 FROM p WHERE p.id = c.id", "check constraint 'c_n_check'"),
            ("DELETE FROM p USING c WHERE p.id = c.id", "rows of 'c' still refer to"),
            ("DROP TABLE p", "foreign key"),
        ] {
            let r = c.sql(q);
            assert!(r[0].starts_with("ERROR execution") && r[0].contains(m), "{q}\n{r:?}");
        }
        assert_eq!(c.sql("SELECT count(*) AS n FROM p")[1], "ROW 1");
        assert_eq!(c.sql("SELECT count(*) AS n, sum(n) AS m FROM c")[1], "ROW 2\t2");
    };
    check(&mut b);
    // What a transaction has written counts for it, and what it has dropped does not.
    for q in ["BEGIN", "INSERT INTO p VALUES (2, 'two')", "INSERT INTO c VALUES (2, 2)", "DELETE FROM c WHERE id = 1", "DELETE FROM p WHERE id = 1", "ALTER TABLE p RENAME TO q"] {
        let r = a.sql(q);
        assert!(r[0].starts_with("DONE"), "{q}\n{r:?}");
    }
    let r = a.sql("INSERT INTO c VALUES (1, 1)");
    assert!(r[0].contains("'q' has no row with (id) = (1)"), "{r:?}");
    a.sql("ROLLBACK");
    // The same for MERGE: it may refer to what the transaction has written, and leaves out a column with a default.
    for q in ["BEGIN", "INSERT INTO p VALUES (2, 'two')", "MERGE INTO c USING p ON c.id = p.id WHEN NOT MATCHED THEN INSERT (id) VALUES (p.id)"] {
        let r = a.sql(q);
        assert!(r[0].starts_with("DONE"), "{q}\n{r:?}");
    }
    assert_eq!(a.sql("SELECT n FROM c WHERE id = 2")[1], "ROW 1");
    let r = a.sql("MERGE INTO p USING c ON p.id = c.id WHEN MATCHED AND p.id = 2 THEN DELETE");
    assert!(r[0].contains("still refer to (id) = (2) of 'p'"), "{r:?}");
    a.sql("ROLLBACK");
    s.shutdown();
    let s = start(&disk, Options::default());
    check(&mut Client::new(&s));
}

/// Each of the two transactions is fine on its own, but not both, although they write different rows or tables.
#[test]
fn rules_are_checked_again_with_what_others_have_stored() {
    let s = start(&disk(), Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let fresh = ["DROP TABLE IF EXISTS c", "DROP TABLE IF EXISTS d", "DROP TABLE IF EXISTS p", "CREATE TABLE p (id BIGINT PRIMARY KEY)", "CREATE TABLE c (id BIGINT REFERENCES p)", "INSERT INTO p VALUES (1), (2)", "INSERT INTO c VALUES (1)"];
    for (mine, others, fits) in [
        ("INSERT INTO p VALUES (3)", "INSERT INTO p VALUES (3)", false),
        ("INSERT INTO p VALUES (3)", "INSERT INTO p VALUES (4)", true),
        ("INSERT INTO p VALUES (3)", "UPDATE p SET id = 3 WHERE id = 2", false),
        ("INSERT INTO c VALUES (2)", "DELETE FROM p WHERE id = 2", false),
        ("DELETE FROM p WHERE id = 2", "INSERT INTO c VALUES (2)", false),
        ("MERGE INTO p USING (SELECT 3 AS id) s ON p.id = s.id WHEN NOT MATCHED THEN INSERT VALUES (s.id)", "INSERT INTO p VALUES (3)", false),
        ("DELETE FROM p WHERE id = 2", "INSERT INTO c VALUES (1)", true),
        ("DELETE FROM p WHERE id = 2", "CREATE TABLE d (id BIGINT REFERENCES p)", true),
        ("CREATE TABLE d (id BIGINT REFERENCES p)", "DELETE FROM p WHERE id = 2", true),
        ("CREATE TABLE d (id BIGINT REFERENCES p)", "DROP TABLE p CASCADE", false),
        ("ALTER TABLE c DROP CONSTRAINT c_id_fkey, ADD CONSTRAINT x CHECK (id < 2)", "INSERT INTO c VALUES (2)", false),
        ("INSERT INTO c VALUES (2)", "ALTER TABLE c ADD CHECK (id < 2)", false),
        ("ALTER TABLE p ADD CHECK (id > 0)", "INSERT INTO c VALUES (2)", true),
        ("ALTER TABLE p ADD CHECK (id > 0)", "INSERT INTO p VALUES (-2)", false),
    ] {
        for q in fresh {
            let r = b.sql(q);
            assert!(r[0].starts_with("DONE"), "{q}\n{r:?}");
        }
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        for (c, q) in [(&mut a, mine), (&mut b, others)] {
            let r = c.sql(q);
            assert!(r[0].starts_with("DONE"), "{q}\n{r:?}");
        }
        let r = a.sql("COMMIT");
        assert!(r[0].starts_with(if fits { "DONE" } else { "ERROR conflict" }), "{mine}, {others}: {r:?}");
    }
    // A new table with rows that refer to those that are gone.
    for q in fresh { b.sql(q); }
    for q in ["BEGIN", "CREATE TABLE d (id BIGINT REFERENCES p)", "INSERT INTO d VALUES (2)"] { a.sql(q); }
    assert_eq!(b.sql("DELETE FROM p WHERE id = 2"), ["DONE 1 deleted"]);
    assert_error(&a.sql("COMMIT"), "conflict");
}

#[test]
fn types_of_their_own_are_shown_as_what_they_mean() {
    let s = start(&disk(), Options::default());
    let mut a = Client::new(&s);
    assert_eq!(a.sql("CREATE TABLE new (l DECIMAL(38,2), at TIMESTAMPTZ, s TEXT)"), ["DONE 0 created"]);
    assert_eq!(a.sql("INSERT INTO new VALUES (-12345678901234567890.5, '2027-07-01 12:00+02', 'V'), (5, NULL, NULL)"), ["DONE 2 inserted"]);
    assert_eq!(a.sql("SELECT * FROM new ORDER BY l"), [
        "COLUMNS l:decimal(38,2)?\tat:timestamptz?\ts:utf8?", "ROW -12345678901234567890.50\t2027-07-01 10:00:00+00\tV", "ROW 5.00\t\\N\t\\N", "END 2 ordered",
    ]);
}
