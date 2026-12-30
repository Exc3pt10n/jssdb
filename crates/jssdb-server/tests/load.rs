//! Loading files through the server, and which files that may be.
mod common;
mod disk;

use common::Client;
use disk::{Disk, assert_error, disk, start, vectorized, writes};
use jssdb_server::{Options, ServerHandle, Writes, serve_writes};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// An empty directory with an empty directory `in`, which is for the files.
fn fresh(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("in")).unwrap();
    dir
}

fn start_loading(disk: &Disk, dir: &Path, options: Options) -> ServerHandle {
    let writes = Writes { files: Some(dir.join("in")), ..writes(disk, vectorized()) };
    serve_writes(TcpListener::bind("127.0.0.1:0").unwrap(), writes, options, vectorized()).unwrap()
}

#[test]
fn files_are_loaded_and_stored() {
    let (dir, disk) = (fresh("load"), disk());
    fs::create_dir(dir.join("in/2027")).unwrap();
    // As Excel writes it in many countries.
    fs::write(dir.join("in/2027/january.csv"), "\u{feff}v;k\r\n7;5\r\n8;6\r\n").unwrap();
    fs::write(dir.join("in/new.csv"), "id:i64,s:utf8?\n1,a\n2,\n").unwrap();
    fs::write(dir.join("in/bare.csv"), "9,9,x\n").unwrap();
    let s = start_loading(&disk, &dir, Options::default());
    let mut c = Client::new(&s);
    assert_eq!(c.sql("COPY t FROM '2027/january.csv' (DELIMITER ';')"), ["DONE 2 loaded"]);
    assert_eq!(c.sql("COPY t FROM 'bare.csv' (HEADER FALSE)"), ["DONE 1 loaded"]);
    assert_eq!(c.sql("SELECT * FROM t WHERE k > 4 ORDER BY k")[1..4], ["ROW 5\t7\t\\N", "ROW 6\t8\t\\N", "ROW 9\t9\tx"]);
    assert_eq!(c.sql("CREATE TABLE new AS FROM 'new.csv'"), ["DONE 2 created"]);
    assert_eq!(c.sql("COPY new FROM 'new.csv'"), ["DONE 2 loaded"]);
    assert_eq!(c.sql("CREATE TABLE IF NOT EXISTS new AS FROM 'missing.csv'"), ["DONE 0 unchanged"]);
    assert_eq!(c.sql("CREATE OR REPLACE TABLE big AS FROM 'new.csv'"), ["DONE 2 replaced"]);
    // A file that does not fit changes nothing, and the message says where.
    fs::write(dir.join("in/bad.csv"), "k,v\n10,1\n11,x\n").unwrap();
    assert_error(&c.sql("COPY t FROM 'bad.csv'"), "file cannot load 'bad.csv': csv record 3: 'x' is not i64");
    assert_error(&c.sql("COPY t FROM 'new.csv'"), "file cannot load 'new.csv': csv record 1: the table has no column 'id:i64'");
    assert_error(&c.sql("COPY t FROM 'bad.csv' (FORMAT PARQUET)"), "file cannot load 'bad.csv': ");
    assert_error(&c.sql("CREATE TABLE x AS FROM 'bad.csv'"), "file cannot load 'bad.csv': csv record 1: 'k' lacks a type");
    let check = |s: &ServerHandle| {
        let mut c = Client::new(s);
        assert_eq!(c.sql("SELECT count(*), sum(k) FROM t")[1], "ROW 7\t30");
        assert_eq!(c.sql("SELECT count(*), sum(id), count(s) FROM new")[1], "ROW 4\t6\t2");
        assert_eq!(c.sql("SELECT id, s FROM big ORDER BY id")[1..3], ["ROW 1\ta", "ROW 2\t\\N"]);
    };
    check(&s);
    s.shutdown();
    check(&start(&disk, Options::default()));
}

#[test]
fn only_files_in_the_directory_can_be_read() {
    let (dir, disk) = (fresh("load-paths"), disk());
    let secret = dir.join("secret.csv");
    fs::write(&secret, "id:i64\n1\n").unwrap();
    fs::create_dir(dir.join("in/sub.csv")).unwrap();
    // Its name begins with that of the directory.
    fs::create_dir(dir.join("in-side")).unwrap();
    fs::write(dir.join("in-side/secret.csv"), "id:i64\n1\n").unwrap();
    let s = start_loading(&disk, &dir, Options::default());
    let mut c = Client::new(&s);
    let absolute = secret.to_str().unwrap();
    let mut names = vec![absolute, "../secret.csv", "sub.csv/../../secret.csv", "../in-side/secret.csv", "/etc/passwd", "", ".", "..", "/"];
    if cfg!(windows) {
        names.extend(["..\\secret.csv", "C:secret.csv", "C:\\secret.csv", "\\\\localhost\\C$\\secret.csv", "\\\\.\\pipe\\x", "sub.csv:x"]);
    }
    for name in names {
        assert_error(&c.sql(&format!("CREATE TABLE x AS FROM '{name}'")), &format!("file cannot load '{}': only paths", name.replace('\\', "\\\\")));
    }
    for name in ["missing.csv", "sub.csv", "NUL", "a\0b"] {
        assert_error(&c.sql(&format!("CREATE TABLE x AS FROM '{name}'")), "file cannot load '");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::write(dir.join("in/real.csv"), "id:i64\n1\n").unwrap();
        symlink(&secret, dir.join("in/out.csv")).unwrap();
        symlink(&dir, dir.join("in/up")).unwrap();
        symlink("real.csv", dir.join("in/same.csv")).unwrap();
        for name in ["out.csv", "up/secret.csv"] {
            assert_error(&c.sql(&format!("CREATE TABLE x AS FROM '{name}'")), &format!("file cannot load '{name}': it is a link"));
        }
        assert_eq!(c.sql("CREATE TABLE y AS FROM 'same.csv'"), ["DONE 1 created"]);
        // Nobody writes to it, so opening it would never end.
        let pipe = dir.join("in/pipe.csv");
        assert!(std::process::Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert_error(&c.sql("CREATE TABLE x AS FROM 'pipe.csv'"), "file cannot load 'pipe.csv': it is not a regular file");
    }
    drop(s);
    // Not without being told to.
    let s = start(&disk, Options::default());
    assert_error(&Client::new(&s).sql("COPY t FROM 'real.csv'"), "file this server has no directory for files");
    drop(s);
    let missing = Writes { files: Some(dir.join("nowhere")), ..writes(&disk, vectorized()) };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(serve_writes(listener, missing, Options::default(), vectorized()).is_err());
}

#[test]
fn a_transaction_loads_files() {
    let (dir, disk) = (fresh("load-transaction"), disk());
    fs::write(dir.join("in/t.csv"), "k,v\n5,1\n6,1\n").unwrap();
    let s = start_loading(&disk, &dir, Options::default());
    let (mut a, mut b) = (Client::new(&s), Client::new(&s));
    let count = "SELECT count(*) FROM t";
    for (end, done, rows) in [("ROLLBACK", "DONE 0 rolled back", 4), ("COMMIT", "DONE 7 committed", 2)] {
        assert_eq!(a.sql("BEGIN"), ["DONE 0 begun"]);
        // Empty the table and fill it again: others see both or nothing.
        assert_eq!(a.sql("DELETE FROM t WHERE k > 0"), ["DONE 4 deleted"]);
        assert_eq!(a.sql("COPY t FROM 't.csv'"), ["DONE 2 loaded"]);
        assert_eq!(a.sql("UPDATE t SET v = 2 WHERE k = 5"), ["DONE 1 updated"]);
        assert_eq!((a.sql(count)[1].as_str(), b.sql(count)[1].as_str()), ("ROW 2", "ROW 4"));
        assert_eq!(a.sql(end), [done]);
        assert_eq!(b.sql(count)[1], format!("ROW {rows}"));
    }
    assert_eq!(b.sql("SELECT k, v FROM t ORDER BY k")[1..3], ["ROW 5\t2", "ROW 6\t1"]);
    a.sql("BEGIN READ ONLY");
    assert_error(&a.sql("COPY t FROM 't.csv'"), "read-only");
    a.sql("ROLLBACK");
    a.sql("BEGIN");
    fs::write(dir.join("in/typed.csv"), "k:i64,v:i64\n5,1\n6,1\n").unwrap();
    assert_eq!(a.sql("CREATE OR REPLACE TABLE t AS FROM 'typed.csv'"), ["DONE 2 replaced"]);
    assert_eq!(a.sql("CREATE TABLE x AS FROM 'typed.csv'"), ["DONE 2 created"]);
    assert_eq!(a.sql("CREATE TABLE IF NOT EXISTS x AS FROM 'nope.csv'"), ["DONE 0 unchanged"]);
    assert_eq!(a.sql("COPY x FROM 't.csv'"), ["DONE 2 loaded"]);
    assert_error(&b.sql("SELECT * FROM x"), "sql");
    assert_eq!(a.sql("COMMIT"), ["DONE 6 committed"]);
    assert_eq!(b.sql("SELECT count(*), sum(k) FROM x")[1], "ROW 4\t22");
    assert_eq!(b.sql("SELECT k, v FROM t ORDER BY k")[1..3], ["ROW 5\t1", "ROW 6\t1"]);
}

#[test]
fn others_go_on_while_files_are_loaded() {
    let (dir, disk) = (fresh("load-beside"), disk());
    let rows: String = (0..50_000).map(|i| format!("{i},1\n")).collect();
    fs::write(dir.join("in/f.csv"), "k:i64,v:i64\n".to_string() + &rows).unwrap();
    let s = start_loading(&disk, &dir, Options::default());
    assert_eq!(Client::new(&s).sql("CREATE TABLE f AS FROM 'f.csv'"), ["DONE 50000 created"]);
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let loaders: Vec<_> = (0..3).map(|_| scope.spawn(|| {
            let mut c = Client::new(&s);
            for _ in 0..5 {
                assert_eq!(c.sql("COPY f FROM 'f.csv'"), ["DONE 50000 loaded"]);
            }
        })).collect();
        scope.spawn(|| {
            let mut c = Client::new(&s);
            while !done.load(Ordering::SeqCst) {
                let r = c.sql("SELECT sum(v) FROM f");
                let n: u64 = r[1][4..].parse().unwrap();
                assert!(n.is_multiple_of(50_000), "part of a file: {n}");
                assert_eq!(c.sql("UPDATE t SET v = v + 1 WHERE k = 1"), ["DONE 1 updated"]);
            }
        });
        loaders.into_iter().for_each(|l| l.join().unwrap());
        done.store(true, Ordering::SeqCst);
    });
    assert_eq!(Client::new(&s).sql("SELECT sum(v) FROM f")[1], "ROW 800000");
}

#[test]
fn loading_stops_at_the_time_limit() {
    let (dir, disk) = (fresh("load-timeout"), disk());
    let rows = "1,1\n".repeat(20_000_000);
    fs::write(dir.join("in/f.csv"), "k:i64,v:i64\n".to_string() + &rows).unwrap();
    let options = Options { query_timeout: Some(Duration::from_millis(5)), ..Options::default() };
    let s = start_loading(&disk, &dir, options);
    assert_error(&Client::new(&s).sql("CREATE TABLE f AS FROM 'f.csv'"), "timeout");
    s.shutdown();
    fs::remove_dir_all(&dir).unwrap();
    assert!(disk.store().database().table("f").is_none());
}
