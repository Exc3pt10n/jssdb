//! Tables that are read from their files when a query needs them. The tests of writes and transactions
//! do that, too, since their servers keep nothing.
mod common;
mod disk;

use common::Client;
use disk::{Disk, assert_error, disk, vectorized};
use jssdb_execution::{Backend, Limits, execute_with};
use jssdb_server::{Options, Runner, ServerHandle, Writes, serve_with, serve_writes};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

const SUM: &str = "SELECT sum(k) AS s FROM big";

/// Tells how many bytes could be given back when a query began.
fn watched() -> (Runner, Arc<Mutex<Vec<usize>>>) {
    let seen = Arc::new(Mutex::new(vec![]));
    let s = seen.clone();
    let run: Runner = Box::new(move |p, db, _, cancel| {
        s.lock().unwrap().push(db.releasable_bytes());
        execute_with(p, db, Backend::Vectorized(Default::default()), Limits::default(), cancel)
    });
    (run, seen)
}

fn serve(disk: &Disk, write: bool, cache_bytes: usize, run: Runner) -> ServerHandle {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let options = Options { cache_bytes, ..Options::default() };
    if write {
        let writes: Writes = disk::writes(disk, vectorized());
        return serve_writes(listener, writes, options, run).unwrap();
    }
    serve_with(listener, Arc::new(disk.store().database().clone()), options, run).unwrap()
}

#[test]
fn columns_stay_up_to_the_limit() {
    let disk = disk();
    for write in [false, true] {
        for (limit, kept) in [(usize::MAX, true), (0, false)] {
            let (run, seen) = watched();
            let s = serve(&disk, write, limit, run);
            let mut c = Client::new(&s);
            let first = c.sql(SUM);
            assert!(first[1].starts_with("ROW "), "{first:?}");
            assert_eq!(c.sql(SUM), first);
            let seen = seen.lock().unwrap();
            assert_eq!((seen[0], seen[1] > 0), (0, kept), "writes: {write}, limit: {limit}");
        }
    }
}

#[test]
fn damage_is_an_error_of_the_query_that_finds_it() {
    let disk = disk();
    let s = serve(&disk, true, 0, vectorized());
    let mut c = Client::new(&s);
    let good = c.sql("SELECT sum(v) AS s FROM t");
    s.shutdown();
    // Most of the largest file are blocks of values.
    {
        let mut files = disk.files.lock().unwrap();
        let big = files.values_mut().max_by_key(|f| f.len()).unwrap();
        let middle = big.len() / 2;
        big[middle] ^= 1;
    }
    for write in [false, true] {
        let s = serve(&disk, write, 0, vectorized());
        let mut c = Client::new(&s);
        let all = "SELECT sum(i) AS i, sum(k) AS k FROM big";
        assert_error(&c.sql(all), "execution");
        // Neither the connection nor the other tables suffer.
        assert_error(&c.sql(all), "execution");
        assert_eq!(c.sql("SELECT sum(v) AS s FROM t"), good);
        if write {
            assert_error(&c.sql("DELETE FROM big WHERE i + k = 7"), "execution");
            assert_eq!(c.sql("INSERT INTO t VALUES (9, 0, NULL)"), ["DONE 1 inserted"]);
        }
    }
}
