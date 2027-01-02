//! Transactions over several statements.
mod common;
mod disk;

use common::Client;
use disk::{SOON, assert_error, disk, start};
use jssdb_server::{Options, ServerHandle};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const ALL: &str = "SELECT k, v FROM t ORDER BY k";

fn ok(c: &mut Client, steps: &[(&str, &str)]) {
    for (sql, want) in steps {
        assert_eq!(c.sql(sql), [format!("DONE {want}")], "{sql}");
    }
}

/// The rows of a query as one text.
fn rows(c: &mut Client, sql: &str) -> String {
    let mut r = c.sql(sql);
    assert!(r[0].starts_with("COLUMNS"), "{sql}: {r:?}");
    let rows: Vec<_> = r.drain(1..r.len() - 1).map(|l| l.strip_prefix("ROW ").unwrap().replace('\t', "=")).collect();
    rows.join(" ")
}

#[test]
fn a_transaction_happens_as_a_whole_and_stays() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let before = "1=100 2=100 3=100 4=100";
    ok(&mut a, &[
        ("BEGIN", "0 begun"),
        ("INSERT INTO t VALUES (5, 1, NULL), (6, 1, NULL)", "2 inserted"),
        ("UPDATE t SET v = v + k WHERE k IN (2, 5)", "2 updated"),
        ("DELETE FROM t WHERE k IN (1, 6)", "2 deleted"),
        ("UPDATE t SET v = v * 2 WHERE k = 5", "1 updated"),
        ("DELETE FROM big WHERE i >= 10", "199990 deleted"),
        ("INSERT INTO big SELECT k, v FROM t WHERE k = 5", "1 inserted"),
    ]);
    // It sees its own changes, and nobody else does.
    let after = "2=102 3=100 4=100 5=12";
    assert_eq!(rows(&mut a, ALL), after);
    assert_eq!(rows(&mut a, "SELECT count(*) AS n, max(k) AS k FROM big"), "11=12");
    assert_eq!(rows(&mut b, ALL), before);
    assert_eq!(rows(&mut b, "SELECT count(*) AS n FROM big"), "200000");
    ok(&mut a, &[("COMMIT", "199998 committed")]);
    for c in [&mut a, &mut b] {
        assert_eq!(rows(c, ALL), after);
        assert_eq!(rows(c, "SELECT count(*) AS n, max(k) AS k FROM big"), "11=12");
    }
    // Rolled back in words, and by leaving.
    ok(&mut a, &[("START TRANSACTION", "0 begun"), ("DELETE FROM t", "4 deleted")]);
    assert_eq!(rows(&mut a, ALL), "");
    ok(&mut a, &[("ROLLBACK", "0 rolled back")]);
    assert_eq!(rows(&mut a, ALL), after);
    ok(&mut a, &[("BEGIN", "0 begun"), ("DELETE FROM t", "4 deleted")]);
    drop(a);
    ok(&mut b, &[("BEGIN", "0 begun"), ("DELETE FROM t", "4 deleted")]);
    s.shutdown();
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    assert_eq!(rows(&mut c, ALL), after);
    assert_eq!(rows(&mut c, "SELECT count(*) AS n, max(k) AS k FROM big"), "11=12");
}

/// Statements that read other tables see what the transaction has done to them, also rows that are not yet settled.
#[test]
fn changes_with_other_tables() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let mut a = Client::new(&s);
    let merge = "MERGE INTO t USING (SELECT i AS k, count(*) AS n FROM big WHERE i IN (3, 7, 300000) GROUP BY i) s ON t.k = s.k \
                 WHEN MATCHED AND s.n > 1 THEN UPDATE SET v = s.n WHEN MATCHED THEN DELETE WHEN NOT MATCHED THEN INSERT (k, v) VALUES (s.k, s.n)";
    ok(&mut a, &[
        ("BEGIN", "0 begun"),
        ("INSERT INTO big SELECT 300000, 1 FROM t", "4 inserted"),
        ("INSERT INTO big SELECT 3, 1 FROM t WHERE k = 1", "1 inserted"),
        (merge, "3 merged"),
    ]);
    assert_eq!(rows(&mut a, ALL), "1=100 2=100 3=2 4=100 7=1 300000=4");
    ok(&mut a, &[
        ("UPDATE t SET v = n FROM (SELECT i, count(*) AS n FROM big GROUP BY i) b WHERE t.k = b.i AND k < 4", "3 updated"),
        ("DELETE FROM big WHERE i NOT IN (SELECT k FROM t)", "199995 deleted"),
        ("COMMIT", "200006 committed"),
    ]);
    let after = "1=1 2=1 3=2 4=100 7=1 300000=4";
    assert_eq!(rows(&mut a, ALL), after);
    let several = a.sql("UPDATE t SET v = b.i + b.j FROM (SELECT i, t.k AS j FROM big CROSS JOIN t) b WHERE t.k = b.i");
    assert!(several[0].starts_with("ERROR execution") && several[0].contains("several rows with different values"), "{several:?}");
    assert_eq!(rows(&mut a, ALL), after);
    drop(a);
    s.shutdown();
    let s = start(&disk, Options::default());
    assert_eq!(rows(&mut Client::new(&s), ALL), after);
}

#[test]
fn a_transaction_sees_one_version_from_its_first_statement_on() {
    let s = start(&disk(), Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    ok(&mut a, &[("BEGIN READ ONLY", "0 begun")]);
    ok(&mut b, &[("UPDATE t SET v = 1", "4 updated")]);
    assert_eq!(rows(&mut a, "SELECT sum(v) AS v FROM t"), "4");
    ok(&mut b, &[("UPDATE t SET v = 2", "4 updated"), ("INSERT INTO t VALUES (5, 2, NULL)", "1 inserted")]);
    assert_eq!(rows(&mut a, "SELECT sum(v) AS v FROM t"), "4");
    assert_eq!(a.ask("JQIR", "jqir 1\nroot = aggregate(scan(t, [1]), [], [])").len(), 1);
    assert_error(&a.sql("SELECT sum(v) AS v FROM t"), "aborted");
    ok(&mut a, &[("ROLLBACK", "0 rolled back")]);
    assert_eq!(rows(&mut a, "SELECT sum(v) AS v FROM t"), "10");
    ok(&mut a, &[("BEGIN READ ONLY", "0 begun")]);
    assert_error(&a.sql("DELETE FROM t"), "read-only this transaction");
}

#[test]
fn every_statement_sees_the_rows_inserted_before_it() {
    let disk = disk();
    let count = jssdb_jqir::print(&jssdb_sql::compile("SELECT count(*) AS n FROM t", disk.store().database()).unwrap().plan);
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    let insert = ("INSERT INTO t VALUES (5, 5, NULL)", "1 inserted");
    ok(&mut c, &[("BEGIN", "0 begun"), insert, insert]);
    assert_eq!(c.ask("JQIR", &count)[1], "ROW 6");
    ok(&mut c, &[("ROLLBACK", "0 rolled back"), ("BEGIN", "0 begun"), insert, insert]);
    assert_eq!(rows(&mut c, "SELECT count(*) AS n FROM big"), "200000");
    ok(&mut c, &[("INSERT INTO t SELECT k + 1, v, s FROM t WHERE k = 5", "2 inserted"), insert]);
    ok(&mut c, &[("INSERT INTO big SELECT -a.k, a.v FROM t a JOIN t b ON a.k = b.k WHERE a.k > 4", "13 inserted")]);
    ok(&mut c, &[insert, ("UPDATE t SET v = 0 WHERE k = 5", "4 updated"), insert, ("DELETE FROM t WHERE k > 5", "2 deleted")]);
    ok(&mut c, &[insert, ("COMMIT", "27 committed")]);
    assert_eq!(rows(&mut c, ALL), "1=100 2=100 3=100 4=100 5=0 5=0 5=0 5=0 5=5 5=5");
    assert_eq!(rows(&mut c, "SELECT count(*) AS n FROM big WHERE i < 0"), "13");
}

#[test]
fn only_changes_of_the_same_rows_conflict() {
    let s = start(&disk(), Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let begin = |c: &mut Client, sql: &str| {
        ok(c, &[("BEGIN", "0 begun")]);
        assert!(c.sql(sql)[0].starts_with("DONE 1 "), "{sql}");
    };
    // Different rows of one table, whose positions move meanwhile.
    begin(&mut a, "UPDATE t SET v = 7 WHERE k = 3");
    begin(&mut b, "DELETE FROM t WHERE k = 1");
    ok(&mut b, &[("INSERT INTO t VALUES (8, 8, NULL)", "1 inserted"), ("COMMIT", "2 committed")]);
    ok(&mut b, &[("UPDATE t SET v = 9 WHERE k = 2", "1 updated")]);
    ok(&mut a, &[("DELETE FROM t WHERE k = 4", "1 deleted"), ("COMMIT", "2 committed")]);
    assert_eq!(rows(&mut a, ALL), "2=9 3=7 8=8");
    // The same row, in each combination, and with a change outside a transaction.
    let (update, delete) = ("UPDATE t SET v = v + 1 WHERE k = 2", "DELETE FROM t WHERE k = 2");
    let mut sum = 9;
    for (mine, theirs, commits) in [(update, update, true), (delete, update, false), (update, delete, false)] {
        begin(&mut a, mine);
        ok(&mut a, &[("INSERT INTO big VALUES (-1, -1)", "1 inserted")]);
        if commits {
            begin(&mut b, theirs);
            ok(&mut b, &[("COMMIT", "1 committed")]);
        } else {
            assert!(b.sql(theirs)[0].starts_with("DONE 1 "));
        }
        assert_error(&a.sql("COMMIT"), "conflict nothing was stored, because another client has changed the same rows of table 't'");
        // Not even in the other table, and the transaction is over.
        assert_eq!(rows(&mut a, "SELECT count(*) AS n FROM big WHERE i = -1"), "0");
        assert_error(&a.sql("COMMIT"), "transaction there is no open transaction");
        sum += 1;
        let want = if theirs == delete { "3=7 8=8".into() } else { format!("2={sum} 3=7 8=8") };
        assert_eq!(rows(&mut a, ALL), want);
    }
}

#[test]
fn after_an_error_nothing_of_a_transaction_is_stored() {
    let s = start(&disk(), Options::default());
    let mut c = Client::new(&s);
    for bad in ["UPDATE t SET v = 1 / (k - 2)", "SELEC", "SELECT nope FROM t", "INSERT INTO t (k, v) VALUES (1, NULL)", "BEGIN"] {
        for (end, want) in [("COMMIT", "ERROR aborted nothing was stored"), ("ROLLBACK", "DONE 0 rolled back")] {
            ok(&mut c, &[("BEGIN", "0 begun"), ("DELETE FROM t WHERE k = 1", "1 deleted")]);
            assert!(c.sql(bad)[0].starts_with("ERROR "), "{bad}");
            for next in ["DELETE FROM t", ALL, "BEGIN"] {
                assert_error(&c.sql(next), "aborted an earlier statement");
            }
            assert!(c.sql(end)[0].starts_with(want));
            assert_eq!(rows(&mut c, ALL), "1=100 2=100 3=100 4=100");
        }
    }
    for end in ["COMMIT", "ROLLBACK"] {
        assert_error(&c.sql(end), "transaction there is no open transaction");
    }
    ok(&mut c, &[("BEGIN", "0 begun"), ("COMMIT", "0 committed")]);
}

#[test]
fn if_storing_fails_nobody_sees_the_transaction() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    ok(&mut c, &[("BEGIN", "0 begun"), ("DELETE FROM t WHERE k = 1", "1 deleted")]);
    disk.on_sync(|| Err(io::Error::other("disk on fire")));
    assert_error(&c.sql("COMMIT"), "storage I/O error: disk on fire; the change cannot be undone yet");
    assert_eq!(rows(&mut c, ALL), "1=100 2=100 3=100 4=100");
    ok(&mut c, &[("BEGIN", "0 begun"), ("DELETE FROM t WHERE k = 1", "1 deleted")]);
    assert_error(&c.sql("COMMIT"), "read-only nothing was changed");
    // Once the disk works again, so do transactions.
    disk.on_sync(|| Ok(()));
    ok(&mut c, &[("BEGIN", "0 begun"), ("DELETE FROM t WHERE k = 2", "1 deleted"), ("COMMIT", "1 committed")]);
    assert_eq!(rows(&mut c, ALL), "1=100 3=100 4=100");
}

/// An ETL run exchanges a table, fills one that stays and drops one, and nobody sees a part of that.
#[test]
fn tables_are_created_replaced_and_dropped_in_a_transaction() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let before = "1=100 2=100 3=100 4=100";
    for end in ["ROLLBACK", "COMMIT"] {
        ok(&mut a, &[
            ("BEGIN", "0 begun"),
            ("INSERT INTO t VALUES (5, 1, NULL)", "1 inserted"),
            // Reads the row that was only just inserted.
            ("CREATE TABLE stage AS SELECT k, v * 2 AS v FROM t WHERE k >= 4", "2 created"),
            ("UPDATE stage SET v = v + 1 WHERE k = 5", "1 updated"),
            ("INSERT INTO stage VALUES (6, 6), (7, 7)", "2 inserted"),
            ("DELETE FROM stage WHERE k = 7", "1 deleted"),
            ("CREATE OR REPLACE TABLE big AS SELECT v AS other FROM stage", "3 replaced"),
            ("CREATE TABLE gone (x BIGINT)", "0 created"),
            ("DROP TABLE gone", "0 dropped"),
            ("DROP TABLE IF EXISTS gone", "0 unchanged"),
        ]);
        assert_eq!(rows(&mut a, "SELECT k, v FROM stage ORDER BY k"), "4=200 5=3 6=6");
        assert_eq!(rows(&mut a, "SELECT sum(other) AS n FROM big"), "209");
        assert_eq!(rows(&mut a, ALL), format!("{before} 5=1"));
        assert_eq!((rows(&mut b, ALL), rows(&mut b, "SELECT count(i) AS n FROM big")), (before.into(), "200000".into()));
        assert_error(&b.sql("SELECT * FROM stage"), "sql");
        ok(&mut a, &[(end, if end == "COMMIT" { "10 committed" } else { "0 rolled back" })]);
    }
    let check = |s: &ServerHandle| {
        let mut c = Client::new(s);
        assert_eq!(rows(&mut c, "SELECT k, v FROM stage ORDER BY k"), "4=200 5=3 6=6");
        assert_eq!(rows(&mut c, "SELECT sum(other) AS n FROM big"), "209");
        assert_eq!(rows(&mut c, ALL), format!("{before} 5=1"));
        assert_error(&c.sql("SELECT * FROM gone"), "sql");
    };
    check(&s);
    s.shutdown();
    let s = start(&disk, Options::default());
    check(&s);

    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    // Only creating and dropping again stores nothing.
    let files = disk.files.lock().unwrap().clone();
    ok(&mut a, &[("BEGIN", "0 begun"), ("CREATE TABLE x (a BIGINT)", "0 created"), ("DROP TABLE x", "0 dropped"), ("COMMIT", "0 committed")]);
    ok(&mut a, &[("BEGIN READ ONLY", "0 begun")]);
    assert_error(&a.sql("DROP TABLE t"), "read-only");
    ok(&mut a, &[("ROLLBACK", "0 rolled back"), ("BEGIN", "0 begun")]);
    assert_error(&a.sql("CREATE TABLE t (a BIGINT)"), "sql");
    assert_error(&a.sql("DROP TABLE t"), "aborted");
    ok(&mut a, &[("ROLLBACK", "0 rolled back")]);
    assert!(*disk.files.lock().unwrap() == files);

    // Whatever others did to a table that was replaced or dropped is a conflict, but not what they only tried.
    for (mine, others, fits) in [
        ("CREATE OR REPLACE TABLE stage AS SELECT * FROM stage", "INSERT INTO stage VALUES (9, 9)", false),
        ("DROP TABLE stage", "UPDATE stage SET v = 0 WHERE k = 4", false),
        ("CREATE TABLE new (a BIGINT)", "CREATE TABLE new (b BIGINT)", false),
        ("CREATE OR REPLACE TABLE stage AS SELECT * FROM stage", "DELETE FROM stage WHERE k = 1000", true),
        ("CREATE OR REPLACE TABLE stage AS SELECT * FROM stage", "INSERT INTO t VALUES (10, 1, NULL)", true),
    ] {
        ok(&mut a, &[("BEGIN", "0 begun")]);
        assert!(a.sql(mine)[0].starts_with("DONE"), "{mine}");
        assert!(b.sql(others)[0].starts_with("DONE"), "{others}");
        let r = a.sql("COMMIT");
        assert!(r[0].starts_with(if fits { "DONE" } else { "ERROR conflict" }), "{mine}, {others}: {r:?}");
    }
    assert_eq!(rows(&mut b, "SELECT k, v FROM stage ORDER BY k"), "4=0 5=3 6=6 9=9");
}

/// Two tables that are always replaced together fit together for every reader.
#[test]
fn readers_see_all_replaced_tables_or_none() {
    let disk = disk();
    let s = start(&disk, Options::default());
    let writing = AtomicBool::new(true);
    let replace = |c: &mut Client, i: usize| {
        let fill = |t: &str| format!("CREATE OR REPLACE TABLE {t} AS SELECT i, {i} AS v FROM big WHERE i < 100");
        let count = format!("INSERT INTO t VALUES (-1, {i}, NULL)");
        ok(c, &[("BEGIN", "0 begun"), (&fill("x"), if i == 0 { "100 created" } else { "100 replaced" })]);
        ok(c, &[(&fill("y"), if i == 0 { "100 created" } else { "100 replaced" }), (&count, "1 inserted"), ("COMMIT", "201 committed")]);
    };
    replace(&mut Client::new(&s), 0);
    let q = "SELECT count(*) AS n, min(x.v - y.v) AS a, max(x.v - y.v) AS b, max(x.v) AS v FROM x JOIN y ON x.i = y.i";
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let mut c = Client::new(&s);
                while writing.load(Ordering::Relaxed) {
                    let r = rows(&mut c, q);
                    assert!(r.starts_with("100=0=0="), "{r}");
                }
            });
        }
        let mut c = Client::new(&s);
        (1..60).for_each(|i| replace(&mut c, i));
        writing.store(false, Ordering::Relaxed);
    });
    s.shutdown();
    let s = start(&disk, Options::default());
    let mut c = Client::new(&s);
    assert_eq!(rows(&mut c, q), "100=0=0=59");
    assert_eq!(rows(&mut c, "SELECT count(*) AS n, max(v) AS v FROM t WHERE k = -1"), "60=59");
}

/// Repeat a transaction until it does not conflict.
fn retry(c: &mut Client, conflicts: &AtomicUsize, statements: &[String]) {
    let end = Instant::now() + SOON;
    loop {
        ok(c, &[("BEGIN", "0 begun")]);
        for s in statements {
            assert_eq!(c.sql(s), ["DONE 1 updated"], "{s}");
        }
        let r = c.sql("COMMIT");
        if r == ["DONE 2 committed"] {
            return;
        }
        assert_error(&r, "conflict");
        conflicts.fetch_add(1, Ordering::Relaxed);
        assert!(Instant::now() < end, "no progress");
    }
}

/// Clients move amounts between two tables. No reader ever sees half of a transfer.
#[test]
fn concurrent_transfers_keep_the_sum() {
    const ROUNDS: usize = 40;
    let disk = disk();
    let s = start(&disk, Options::default());
    Client::new(&s).sql("DELETE FROM big WHERE i >= 4");
    let (conflicts, writing) = (AtomicUsize::new(0), AtomicBool::new(true));
    let sums = |s: &ServerHandle| {
        let mut c = Client::new(s);
        ok(&mut c, &[("BEGIN", "0 begun")]);
        let n = |c: &mut Client, sql| rows(c, sql).parse::<i64>().unwrap();
        // In two statements, which only fit together if both see the same version.
        n(&mut c, "SELECT sum(v) AS n FROM t") + n(&mut c, "SELECT sum(k) AS n FROM big")
    };
    let start_sum = sums(&s);
    thread::scope(|scope| {
        let writers: Vec<_> = (0..4)
            .map(|client| {
                let (s, conflicts) = (&s, &conflicts);
                scope.spawn(move || {
                    let mut c = Client::new(s);
                    for i in 0..ROUNDS {
                        let (from, to) = (1 + (client + i) % 4, (client * i) % 4);
                        let take = format!("UPDATE t SET v = v - 3 WHERE k = {from}");
                        retry(&mut c, conflicts, &[take, format!("UPDATE big SET k = k + 3 WHERE i = {to}")]);
                    }
                })
            })
            .collect();
        scope.spawn(|| {
            while writing.load(Ordering::Relaxed) {
                assert_eq!(sums(&s), start_sum);
                thread::sleep(Duration::from_millis(1));
            }
        });
        let done: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
        writing.store(false, Ordering::Relaxed);
        done.into_iter().for_each(|d| d.unwrap());
    });
    println!("{conflicts:?} conflicts");
    let check = |s: &ServerHandle| {
        assert_eq!(sums(s), start_sum);
        assert_eq!(rows(&mut Client::new(s), "SELECT sum(v) AS v FROM t"), (400 - 4 * ROUNDS as i64 * 3).to_string());
    };
    check(&s);
    s.shutdown();
    check(&start(&disk, Options::default()));
}

/// Rows by key: the value, and a number that changes with every change of the row.
type Model = BTreeMap<u64, (u64, u64)>;

/// What an open transaction should see, and which rows it found and changed.
struct Expected {
    begun: Model,
    now: Model,
    changed: BTreeSet<u64>,
    /// How often the table had been changed and replaced when it began.
    at: (usize, usize),
    wrote: bool,
    replaced: bool,
}

fn next(s: &mut u64, n: u64) -> u64 {
    *s = s.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
    (*s >> 33) % n
}

/// Random transactions of several clients, one statement at a time, against a simple model.
#[test]
fn random_transactions_match_a_model() {
    let (mut committed, mut refused) = (0, 0);
    for seed in 0..20u64 {
        let r = &mut (seed * 7919 + 1);
        let disk = disk();
        let mut s = start(&disk, Options::default());
        let mut clients: Vec<_> = (0..4).map(|_| (Client::new(&s), None::<Expected>)).collect();
        let mut current: Model = (1..=4).map(|k| (k, (100, 0))).collect();
        let (mut key, mut stamp) = (10, 0);
        let (mut changes, mut replacements) = (0, 0);
        for step in 0..150 {
            let context = format!("seed {seed} step {step}");
            let (c, open) = &mut clients[next(r, 4) as usize];
            let show = |m: &Model| m.iter().map(|(k, (v, _))| format!("{k}={v}")).collect::<Vec<_>>().join(" ");
            match (next(r, 10), open.is_some()) {
                (0..3, false) => {
                    ok(c, &[("BEGIN", "0 begun")]);
                    assert_eq!(rows(c, ALL), show(&current), "{context}");
                    *open = Some(Expected { begun: current.clone(), now: current.clone(), changed: BTreeSet::new(), at: (changes, replacements), wrote: false, replaced: false });
                    continue;
                }
                (0, true) => {
                    ok(c, &[("ROLLBACK", "0 rolled back")]);
                    *open = None;
                }
                (1 | 2, true) => {
                    let e = open.take().unwrap();
                    let same = |k: &u64| current.get(k).map(|r| r.1) == e.begun.get(k).map(|r| r.1);
                    let answer = c.sql("COMMIT");
                    let fits = if e.replaced { e.at.0 == changes } else { !e.wrote || e.at.1 == replacements };
                    if fits && e.changed.iter().all(same) {
                        assert!(answer[0].ends_with(" committed"), "{context}: {answer:?}");
                        if e.replaced || !e.changed.is_empty() || e.now.keys().any(|k| !e.begun.contains_key(k)) {
                            changes += 1;
                        }
                        replacements += usize::from(e.replaced);
                        for k in e.begun.keys().chain(e.now.keys()) {
                            match e.now.get(k) {
                                None => {
                                    current.remove(k);
                                }
                                Some(row) if e.begun.get(k) != Some(row) => {
                                    current.insert(*k, *row);
                                }
                                _ => {}
                            }
                        }
                        committed += 1;
                    } else {
                        assert_error(&answer, "conflict");
                        refused += 1;
                    }
                }
                (what, _) => {
                    let replaces = what == 6 && next(r, 3) == 0;
                    let (begun, now, wrote) = match open {
                        Some(e) => {
                            e.replaced |= replaces;
                            (Some((&e.begun, &mut e.changed)), &mut e.now, &mut e.wrote)
                        }
                        None => {
                            replacements += usize::from(replaces);
                            (None, &mut current, &mut false)
                        }
                    };
                    stamp += 1;
                    let mut hits = true;
                    if replaces {
                        let without = next(r, key);
                        now.remove(&without);
                        now.values_mut().for_each(|row| *row = (row.0 + 1, stamp));
                        let q = format!("CREATE OR REPLACE TABLE t AS SELECT k, v + 1 AS v, s FROM t WHERE k <> {without}");
                        ok(c, &[(&q, &format!("{} replaced", now.len()))]);
                    } else if what < 6 {
                        let n = 1 + next(r, 3);
                        let new: Vec<_> = (key..key + n).map(|k| format!("({k}, {step}, NULL)")).collect();
                        ok(c, &[(&format!("INSERT INTO t VALUES {}", new.join(", ")), &format!("{n} inserted"))]);
                        now.extend((key..key + n).map(|k| (k, (step, stamp))));
                        key += n;
                    } else {
                        let from = next(r, key);
                        let to = from + next(r, 4);
                        let hit: Vec<u64> = now.range(from..=to).map(|(k, _)| *k).collect();
                        let of = format!("WHERE k BETWEEN {from} AND {to}");
                        if what < 9 {
                            ok(c, &[(&format!("UPDATE t SET v = v + 1 {of}"), &format!("{} updated", hit.len()))]);
                            hit.iter().for_each(|k| now.get_mut(k).unwrap().0 += 1);
                            hit.iter().for_each(|k| now.get_mut(k).unwrap().1 = stamp);
                        } else {
                            ok(c, &[(&format!("DELETE FROM t {of}"), &format!("{} deleted", hit.len()))]);
                            now.retain(|k, _| !hit.contains(k));
                        }
                        hits = !hit.is_empty();
                        if let Some((begun, changed)) = begun {
                            changed.extend(hit.iter().filter(|k| begun.contains_key(k)));
                        }
                    }
                    *wrote |= hits;
                    if open.is_none() {
                        changes += usize::from(hits);
                    }
                }
            }
            let want = open.as_ref().map_or(&current, |e| &e.now);
            // Not each time, since rows that nobody has read are kept elsewhere.
            if next(r, 2) == 0 {
                assert_eq!(rows(c, ALL), show(want), "{context}");
            }
            if step == 100 {
                // Everything open is lost.
                clients.clear();
                s.shutdown();
                s = start(&disk, Options::default());
                clients.extend((0..4).map(|_| (Client::new(&s), None)));
            }
        }
    }
    println!("{committed} committed, {refused} refused");
    assert!(committed > 60 && refused > 20, "{committed} {refused}");
}
