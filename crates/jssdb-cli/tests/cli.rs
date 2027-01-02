//! The command line from end to end, as separate processes.
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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
fn the_version_names_the_build() {
    let v = jssdb(&["version"]).unwrap();
    assert!(v.starts_with(concat!("jssdb ", env!("CARGO_PKG_VERSION"), " (")) && v.lines().count() == 1, "{v}");
    assert_eq!(jssdb(&["--version"]).unwrap(), v);
}

/// Cargo.toml names the next version, and the list of changes begins with it.
#[test]
fn the_list_of_changes_begins_with_this_version() {
    let list = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../CHANGELOG.md")).unwrap();
    assert_eq!(list.lines().find(|l| l.starts_with("## ")), Some(concat!("## ", env!("CARGO_PKG_VERSION"))));
}

/// The example that the installer for Windows brings along, and the sums its guide promises.
#[test]
fn the_example_of_the_installer_gives_the_sums_in_its_guide() {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
            let to = to.join(e.file_name());
            if e.path().is_dir() {
                copy(&e.path(), &to);
            } else {
                std::fs::copy(e.path(), to).unwrap();
            }
        }
    }
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packaging/windows");
    // Not below the build directory: as administrator the platform refuses folders in those of others.
    let folder = std::env::temp_dir().join(format!("jssdb-installer-example-{}", std::process::id()));
    copy(&source.join("beispiel"), &folder);
    let project = folder.to_str().unwrap();
    jssdb(&["app", "pruefen", project]).unwrap();
    jssdb(&["app", "ausfuehren", project]).unwrap();
    let report = jssdb(&["app", "bericht", project, "umsatz_warengruppe"]).unwrap();
    let guide = std::fs::read_to_string(source.join("Anleitung.html")).unwrap();
    for group in ["Espresso", "Filterkaffee", "Tee", "Zubehör"] {
        let line: Vec<&str> = report.lines().find(|l| l.starts_with(group)).unwrap().split_whitespace().collect();
        let row = format!("<td>{group}</td><td>{} €</td><td>{} €</td>", line[1], line[4]);
        assert!(guide.contains(&row), "{row} is not in the guide\n{report}");
    }
    // Not part of the model yet, and proposed without trouble.
    let costs = format!("{project}/daten/Kosten_2026.csv");
    jssdb(&["app", "vorschlag", project, &costs]).unwrap();
    jssdb(&["app", "pruefen", project]).unwrap();
    std::fs::remove_dir_all(folder).unwrap();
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
fn dates_survive_import_and_are_shown() {
    let dir = fresh("dates");
    let file = dir.join("e.csv");
    std::fs::write(&file, "d:date,t:timestamp?\n2013-07-14,2013-07-14 20:38:47\n2013-07-15,\n").unwrap();
    let data = dir.join("db");
    let data = data.to_str().unwrap();
    jssdb(&["import", "e", file.to_str().unwrap(), "--data", data]).unwrap();
    let out = jssdb(&["sql", "SELECT d, t, d - DATE '2013-07-01' AS n FROM e ORDER BY d", "--data", data]).unwrap();
    assert_eq!(out, "d:date\tt:timestamp\tn:i64\n2013-07-14\t2013-07-14 20:38:47\t13\n2013-07-15\tNULL\t14\n");
    std::fs::write(&file, "d:i64,t:i64?\n1,2\n").unwrap();
    assert!(jssdb(&["append", "e", file.to_str().unwrap(), "--data", data]).unwrap_err().contains("schema"));
}

/// Nobody can read it with SQL, but it must not get in the way of a SELECT without FROM.
#[test]
fn a_table_without_a_name_is_one_like_others() {
    let dir = fresh("nameless");
    let file = dir.join("t.csv");
    std::fs::write(&file, "x:i64\n1\n2\n").unwrap();
    let (file, data) = (file.to_str().unwrap(), dir.join("db"));
    let data = data.to_str().unwrap();
    jssdb(&["import", "t", file, "--data", data]).unwrap();
    assert!(jssdb(&["append", "", file, "--data", data]).unwrap_err().contains("no table ''"));
    jssdb(&["import", "", file, "--data", data]).unwrap();
    jssdb(&["append", "", file, "--data", data]).unwrap();
    assert_eq!(jssdb(&["sql", "SELECT 3 AS a", "--data", data]).unwrap(), "a:i64\n3\n");
    jssdb(&["drop", "", "--data", data]).unwrap();
    assert_eq!(jssdb(&["sql", "SELECT 3 AS a", "--data", data]).unwrap(), "a:i64\n3\n");
    // A plan can be written down and read again.
    let plan = dir.join("plan");
    std::fs::write(&plan, jssdb(&["plan", "SELECT 3 AS a", "--data", data]).unwrap()).unwrap();
    assert_eq!(jssdb(&["run", plan.to_str().unwrap(), "--data", data]).unwrap(), "a:i64\n3\n");
}

#[test]
fn a_time_limit_stops_a_query() {
    let dir = fresh("timeout");
    let file = dir.join("t.csv");
    std::fs::write(&file, format!("k:i64\n{}", "1\n".repeat(3000))).unwrap();
    let table = format!("t={}", file.to_str().unwrap());
    // 81 * 10^12 rows.
    let sql = "SELECT count(*) FROM t a JOIN t b ON a.k = b.k JOIN t c ON a.k = c.k JOIN t d ON a.k = d.k";
    for b in ["vectorized", "portable", "auto"] {
        let e = jssdb(&["sql", sql, "--table", &table, "--backend", b, "--timeout", "200"]).unwrap_err();
        assert!(e.contains("time limit"), "{b}: {e}");
    }
    let quick = |ms| jssdb(&["sql", "SELECT count(*) n FROM t", "--table", &table, "--timeout", ms]);
    assert_eq!(quick("60000").unwrap(), "n:i64\n3000\n");
    assert_eq!(quick("0").unwrap(), "n:i64\n3000\n");
    assert!(quick("soon").is_err());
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
fn rows_are_deleted_and_updated() {
    let dir = fresh("changes");
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "k:i64,s:utf8?,\"p:decimal(9,2)\"\n1,x,1.00\n2,,2.50\n3,x,3.00\n4,y,4.00\n").unwrap();
    let (data, new) = (dir.join("db"), dir.join("new"));
    let [csv, data, new] = [&csv, &data, &new].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    let all = || on(&["sql", "SELECT * FROM t ORDER BY k"]).unwrap().lines().skip(1).collect::<Vec<_>>().join("; ");
    on(&["import", "t", csv]).unwrap();
    assert_eq!(on(&["sql", "DELETE FROM t WHERE k = 1"]).unwrap(), "t: 1 rows deleted\n");
    assert_eq!(on(&["sql", "UPDATE t SET p = p * 2, s = 'z' WHERE k < 4", "--check"]).unwrap(), "t: 2 rows updated\n");
    let want = "2\tz\t5.00; 3\tz\t6.00; 4\ty\t4.00";
    assert_eq!(all(), want);
    assert_eq!(on(&["sql", "DELETE FROM t WHERE k > 100"]).unwrap(), "t: 0 rows deleted\n");
    assert!(on(&["check"]).unwrap().contains("t (table-2.dat, 4 rows and 2 in the log, 3 of these deleted or replaced): intact"));

    // Nothing that fails changes anything.
    for (args, part) in [
        (&["sql", "UPDATE t SET k = NULL"][..], "NULL in non-nullable column 'k'"),
        (&["sql", "UPDATE t SET k = 1 / (k - 3)"], "division by zero"),
        (&["sql", "DELETE FROM t", "--backend", "gpu"], "backend 'gpu'"),
        (&["sql", "DELETE FROM t", "--memory", "0"], "memory"),
        (&["plan", "DELETE FROM t"], "only be read"),
    ] {
        let e = on(args).unwrap_err();
        assert!(e.contains(part), "{args:?}: {e}");
    }
    let e = jssdb(&["sql", "DELETE FROM orders", "--table", ORDERS]).unwrap_err();
    assert!(e.contains("--data"), "{e}");
    assert_eq!(all(), want);

    // Without the table file, the updated rows are still in the log.
    let file = Path::new(data).join("table-2.dat");
    let good = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    assert!(on(&["sql", "DELETE FROM t", "--salvage"]).unwrap_err().contains("unknown table 't'"));
    assert!(on(&["recover", "t"]).unwrap().ends_with("t: 2 rows can be recovered, 1 are lost\n"));
    std::fs::write(&file, good).unwrap();

    // With the first entry damaged, the second one cannot be applied.
    let log = Path::new(data).join("log-1.wal");
    let good = std::fs::read(&log).unwrap();
    let mut bad = good.clone();
    bad[60] ^= 1;
    std::fs::write(&log, bad).unwrap();
    let copied = on(&["recover", "--into", new]).unwrap();
    assert!(copied.contains("t: 1 deletes or updates cannot be applied"), "{copied}");
    let sum = jssdb(&["sql", "SELECT sum(k), sum(p) FROM t", "--data", new]).unwrap();
    assert!(sum.ends_with("\n10\t10.50\n"), "{sum}");
    std::fs::write(&log, good).unwrap();

    on(&["checkpoint"]).unwrap();
    assert_eq!(all(), want);
    assert_eq!(on(&["sql", "DELETE FROM t"]).unwrap(), "t: 3 rows deleted\n");
    assert_eq!(all(), "");
}

#[test]
fn tables_are_created_replaced_and_dropped() {
    let dir = fresh("define");
    std::fs::create_dir(dir.join("db")).unwrap();
    let data = dir.join("db");
    let on = |args: &[&str]| jssdb(&[args, &["--data", data.to_str().unwrap()]].concat());
    // An empty directory becomes a database.
    assert_eq!(on(&["sql", "CREATE TABLE t (k BIGINT NOT NULL, s TEXT)"]).unwrap(), "t: created with 0 rows\n");
    on(&["sql", "INSERT INTO t VALUES (1, 'a'), (2, 'b'), (3, 'b')"]).unwrap();
    assert_eq!(on(&["sql", "CREATE TABLE n AS SELECT s, count(*) AS n FROM t GROUP BY s ORDER BY s", "--check"]).unwrap(), "n: created with 2 rows\n");
    assert_eq!(on(&["sql", "SELECT * FROM n ORDER BY s"]).unwrap(), "s:utf8\tn:i64\na\t1\nb\t2\n");
    assert_eq!(on(&["sql", "CREATE OR REPLACE TABLE t AS SELECT k FROM t WHERE k > 1"]).unwrap(), "t: replaced, now with 2 rows\n");
    assert!(on(&["sql", "CREATE TABLE t (k BIGINT)"]).unwrap_err().contains("exists"));
    assert_eq!(on(&["sql", "DROP TABLE n"]).unwrap(), "n: dropped\n");
    assert_eq!(on(&["sql", "DROP TABLE IF EXISTS n"]).unwrap(), "n: unchanged\n");
    assert!(on(&["schema"]).unwrap().ends_with(" 2 rows\n  0 k:i64?\n"));
    assert!(jssdb(&["sql", "CREATE TABLE t (k BIGINT)"]).unwrap_err().contains("need --data DIR"));
    assert_eq!(on(&["sql", "CREATE VIEW v (twice) AS SELECT k * 2 FROM t"]).unwrap(), "v: created\n");
    assert_eq!(on(&["sql", "CREATE VIEW w AS SELECT sum(twice) AS n FROM v"]).unwrap(), "w: created\n");
    assert_eq!(on(&["sql", "SELECT n FROM w"]).unwrap(), "n:i64\n10\n");
    assert!(on(&["schema"]).unwrap().ends_with("v view: SELECT k * 2 FROM t\n  0 twice:i64?\nw view: SELECT sum(twice) AS n FROM v\n  0 n:i64?\n"));
    assert!(on(&["sql", "DROP VIEW v"]).unwrap_err().contains("the view 'w' needs 'v'"));
    assert_eq!(on(&["sql", "DROP VIEW v CASCADE"]).unwrap(), "v: dropped, and with it the views w\n");

    assert_eq!(on(&["sql", "ALTER TABLE t ADD s TEXT, RENAME TO u"]).unwrap(), "t: altered, is now called u, has the columns k, s\n");
    assert_eq!(on(&["sql", "ALTER TABLE u DROP s, RENAME TO t"]).unwrap(), "u: altered, is now called t, has the columns k\n");

    // Rules hold for the statements and for the commands.
    let csv = dir.join("rows.csv");
    std::fs::write(&csv, "k:i64?\n7\n1\n").unwrap();
    let csv = csv.to_str().unwrap();
    assert_eq!(on(&["sql", "CREATE TABLE p (k BIGINT UNIQUE, n BIGINT DEFAULT 5)"]).unwrap(), "p: created with 0 rows\n");
    assert_eq!(on(&["sql", "INSERT INTO p (k) SELECT k FROM t GROUP BY k"]).unwrap().split(':').next(), Some("p"));
    on(&["sql", "DELETE FROM p"]).unwrap();
    on(&["sql", "INSERT INTO p (k) VALUES (7)"]).unwrap();
    assert!(on(&["sql", "INSERT INTO p (k) VALUES (7)"]).unwrap_err().contains("unique constraint 'p_k_key'"));
    let e = on(&["sql", &format!("COPY p FROM '{csv}'")]).unwrap_err();
    assert!(e.contains("p_k_key"), "{e}");
    assert!(on(&["import", "p", csv]).unwrap_err().contains("use 'append'"));
    on(&["sql", "CREATE TABLE q (k BIGINT REFERENCES p (k))"]).unwrap();
    let merge = |k| on(&["sql", &format!("MERGE INTO q USING (SELECT {k} AS k) s ON q.k = s.k WHEN NOT MATCHED THEN INSERT VALUES (s.k)")]);
    assert!(merge(8).unwrap_err().contains("foreign key 'q_k_fkey'"));
    merge(7).unwrap();
    assert!(on(&["sql", "DELETE FROM p USING q WHERE p.k = q.k"]).unwrap_err().contains("still refer to"));
    assert!(on(&["append", "q", csv]).unwrap_err().contains("'p' has no row with (k) = (1)"));
    assert!(on(&["drop", "p"]).unwrap_err().contains("foreign key"));
    assert_eq!(on(&["sql", "SELECT count(*) AS n FROM p"]).unwrap(), "n:i64\n1\n");
    on(&["drop", "q"]).unwrap();
    on(&["drop", "p"]).unwrap();

    // SQL leaves a damaged table alone, 'drop' does not.
    let file = std::fs::read_dir(&data).unwrap().map(|f| f.unwrap().path()).find(|p| p.extension().is_some_and(|e| e == "dat")).unwrap();
    std::fs::write(&file, "x").unwrap();
    for q in ["CREATE OR REPLACE TABLE t (k BIGINT)", "DROP TABLE IF EXISTS t"] {
        assert!(on(&["sql", q, "--salvage"]).unwrap_err().contains("is damaged"));
    }
    assert!(file.exists());
    on(&["drop", "t", "--salvage"]).unwrap();
    assert!(!file.exists());
}

#[test]
fn rows_are_inserted_completely_or_not_at_all() {
    let dir = fresh("inserts");
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "k:i64,s:utf8?,\"p:decimal(9,2)?\"\n1,x,1.00\n").unwrap();
    let data = dir.join("db");
    let [csv, data] = [&csv, &data].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    let all = || on(&["sql", "SELECT * FROM t ORDER BY k, s"]).unwrap().lines().skip(1).collect::<Vec<_>>().join("; ");
    on(&["import", "t", csv]).unwrap();
    assert_eq!(on(&["sql", "INSERT INTO t VALUES (2, 'y', 0.5), (1 + 2, NULL, 3)", "--check"]).unwrap(), "t: 2 rows inserted\n");
    let before = "1\tx\t1.00; 2\ty\t0.50; 3\tNULL\t3.00";
    assert_eq!(all(), before);
    let log = Path::new(data).join("log-1.wal");
    let start = std::fs::read(&log).unwrap().len();
    // It reads the table that it changes.
    assert_eq!(on(&["sql", "INSERT INTO t (k, s) SELECT k + 10, s FROM t"]).unwrap(), "t: 3 rows inserted\n");
    let after = format!("{before}; 11\tx\tNULL; 12\ty\tNULL; 13\tNULL\tNULL");
    assert_eq!(all(), after);

    // A crash while the entry was written leaves a part of it.
    let whole = std::fs::read(&log).unwrap();
    assert!(whole.len() > start + 40);
    for cut in (start..whole.len()).step_by(7) {
        std::fs::write(&log, &whole[..cut]).unwrap();
        let found = all();
        // The entry ends before the mark that follows it.
        assert!(found == before || found == after && cut >= whole.len() - 20, "{cut} of {}: {found}", whole.len());
    }
    std::fs::write(&log, &whole).unwrap();

    // Nothing that fails changes anything.
    for (args, part) in [
        (&["sql", "INSERT INTO t (k) VALUES (4), (NULL)"][..], "NULL in non-nullable column 'k'"),
        (&["sql", "INSERT INTO t (k) SELECT 1 / (k - 3) FROM t"], "division by zero"),
        (&["sql", "INSERT INTO t (s) VALUES ('a')"], "'k' needs a value"),
        (&["sql", "INSERT INTO t (k) VALUES (4)", "--backend", "gpu"], "backend 'gpu'"),
        (&["sql", "INSERT INTO t SELECT * FROM t", "--memory", "0"], "memory"),
        (&["plan", "INSERT INTO t (k) VALUES (4)"], "only be read"),
    ] {
        let e = on(args).unwrap_err();
        assert!(e.contains(part), "{args:?}: {e}");
    }
    let e = jssdb(&["sql", "INSERT INTO orders SELECT * FROM orders", "--table", ORDERS]).unwrap_err();
    assert!(e.contains("--data"), "{e}");
    assert_eq!(all(), after);
    on(&["checkpoint"]).unwrap();
    assert_eq!(on(&["sql", "INSERT INTO t SELECT * FROM t WHERE k > 100"]).unwrap(), "t: 0 rows inserted\n");
    assert_eq!(all(), after);
}

#[test]
fn a_damaged_table_is_reported_and_does_not_block_the_others() {
    let dir = fresh("damaged");
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "k:i64\n1\n2\n").unwrap();
    let data = dir.join("db");
    let [csv, data] = [&csv, &data].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    assert!(on(&["check"]).is_err());
    assert!(!Path::new(data).exists());
    for name in ["bad", "good"] {
        on(&["import", name, csv]).unwrap();
        on(&["append", name, csv]).unwrap();
    }
    assert_eq!(on(&["check"]).unwrap().matches("intact").count(), 3);
    let file = Path::new(data).join("table-2.dat");
    std::fs::write(&file, "short").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(["check", "--data", data]).output().unwrap();
    assert!(!out.status.success());
    let report = String::from_utf8(out.stdout).unwrap();
    assert!(report.contains("bad (table-2.dat, 2 rows and 2 in the log): DAMAGED"), "{report}");
    assert!(report.contains("good (table-3.dat, 2 rows and 2 in the log): intact"), "{report}");

    let sum = ["sql", "SELECT sum(k) FROM good"];
    assert!(on(&sum).unwrap_err().contains("--salvage"));
    assert!(on(&["drop", "bad"]).is_err());
    assert!(on(&["sql", "SELECT sum(k) FROM good", "--salvage"]).unwrap().ends_with("\n6\n"));
    let e = on(&["sql", "SELECT sum(k) FROM bad", "--salvage"]).unwrap_err();
    assert!(e.contains("warning: left out: bad"), "{e}");
    assert!(on(&["append", "bad", csv, "--salvage"]).unwrap_err().contains("is damaged"));
    on(&["checkpoint", "--salvage"]).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"short");
    assert!(on(&["check"]).is_err());
    on(&["import", "bad", csv, "--salvage"]).unwrap();
    assert!(!file.exists());
    on(&["check"]).unwrap();
    assert!(on(&sum).unwrap().ends_with("\n6\n"));
    // Dropping is the other way out.
    let file = std::fs::read_dir(data).unwrap().map(|e| e.unwrap().path()).max_by_key(|p| {
        let name = p.file_name().unwrap().to_str().unwrap();
        name.strip_prefix("table-").map(|n| n.trim_end_matches(".dat").parse::<u64>().unwrap())
    });
    std::fs::remove_file(file.unwrap()).unwrap();
    assert!(on(&["check"]).is_err());
    on(&["drop", "bad", "--salvage"]).unwrap();
    on(&["check"]).unwrap();
}

#[test]
fn intact_rows_of_a_damaged_table_are_recovered() {
    let dir = fresh("recover");
    let (csv, more) = (dir.join("t.csv"), dir.join("more.csv"));
    let rows: String = (0..200_000).map(|i| format!("{},{}\n", noise(i), i % 2)).collect();
    std::fs::write(&csv, format!("k:i64,f:i64\n{rows}")).unwrap();
    std::fs::write(&more, "k:i64,f:i64\n-5,7\n").unwrap();
    let data = dir.join("db");
    let [csv, more, data] = [&csv, &more, &data].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    on(&["import", "t", csv]).unwrap();
    on(&["append", "t", more]).unwrap();
    assert!(on(&["recover", "t"]).unwrap_err().contains("not damaged"));
    // The first of two blocks, which two pieces of k with 65,536 rows each need. f is in the second.
    let file = Path::new(data).join("table-2.dat");
    let mut bytes = std::fs::read(&file).unwrap();
    bytes[1000] ^= 1;
    std::fs::write(&file, &bytes).unwrap();

    assert!(on(&["check"]).is_err());
    let report = "  k:i64 lost in 131072 rows: 1-131072\n  f:i64 intact\n";
    let want = format!("{report}t: 68929 rows can be recovered, 131072 are lost\n");
    assert_eq!(on(&["recover", "t"]).unwrap(), want);
    assert_eq!(on(&["recover", "t", "--into", "rest"]).unwrap(), format!("{want}rest: 68929 rows stored\n"));
    assert!(on(&["recover", "t", "--into", "rest"]).unwrap_err().contains("exists"));
    assert!(on(&["recover", "t", "--into", "x", "--replace"]).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), bytes, "the damaged file is kept");
    let ends = |table: &str, columns: &str| on(&["sql", &format!("SELECT {columns} FROM {table}"), "--salvage"]).unwrap();
    let max = (131_072..200_000).map(noise).max().unwrap();
    assert!(ends("rest", "count(*), max(k)").ends_with(&format!("\n68929\t{max}\n")));

    let all = on(&["recover", "t", "--without", "k", "--replace"]).unwrap();
    assert!(all.contains("k:i64 (left out) lost in") && all.ends_with("t: 200001 rows stored\n"), "{all}");
    assert!(!file.exists());
    on(&["check"]).unwrap();
    assert!(ends("t", "count(*), sum(f)").ends_with("\n200001\t100007\n"));

    // Nothing left of a table must not look like a rescue.
    on(&["import", "gone", csv]).unwrap();
    let check = on(&["check"]).unwrap();
    let file = check.split_once("gone (").unwrap().1.split_once(',').unwrap().0;
    let file = Path::new(data).join(file);
    std::fs::write(&file, "").unwrap();
    assert!(on(&["recover", "gone"]).unwrap().contains("gone: 0 rows can be recovered, 200000 are lost"));
    assert!(on(&["recover", "gone", "--replace"]).unwrap_err().contains("nothing was stored"));
    assert!(file.exists());
}

#[test]
fn a_database_with_damaged_manifest_and_log_is_copied() {
    let dir = fresh("remains");
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "k:i64\n1\n2\n").unwrap();
    let (data, new) = (dir.join("db"), dir.join("new"));
    let [csv, data, new] = [&csv, &data, &new].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    for name in ["a", "b"] {
        on(&["import", name, csv]).unwrap();
        on(&["append", name, csv]).unwrap();
    }
    assert!(on(&["recover"]).unwrap().contains("neither the manifest nor the log is damaged"));
    assert!(on(&["recover", "--into", new]).unwrap_err().contains("nothing was copied"));
    assert!(!Path::new(new).exists());

    let copy = Path::new(data).join("MANIFEST.copy");
    let good = std::fs::read(&copy).unwrap();
    std::fs::remove_file(&copy).unwrap();
    assert!(on(&["check"]).unwrap().contains("copy of the manifest is missing"));
    assert!(!copy.exists());
    std::fs::write(&copy, good).unwrap();

    // The first of two entries.
    let log = Path::new(data).join("log-1.wal");
    let mut bytes = std::fs::read(&log).unwrap();
    bytes[60] ^= 1;
    std::fs::write(&log, &bytes).unwrap();
    assert!(on(&["sql", "SELECT sum(k) FROM b", "--salvage"]).is_err());
    assert!(on(&["check"]).unwrap_err().contains("jssdb recover"));
    std::fs::write(Path::new(data).join("MANIFEST"), "x").unwrap();
    assert!(on(&["check"]).unwrap_err().contains("jssdb recover"));

    assert!(on(&["recover", "--replace"]).unwrap_err().contains("NAME"));
    let report = on(&["recover"]).unwrap();
    for part in ["MANIFEST: DAMAGED", "a (table-2.dat, 2 rows): intact", "b (table-3.dat, 2 rows and 2 in the log)",
        "log-1.wal: DAMAGED", "1 entries are intact", "any table may have lost"] {
        assert!(report.contains(part), "{part}: {report}");
    }
    let copied = on(&["recover", "--into", new]).unwrap();
    assert!(copied.contains("2 tables copied"), "{copied}");
    assert_eq!(std::fs::read(&log).unwrap(), bytes, "the damaged database stays");
    jssdb(&["check", "--data", new]).unwrap();
    let sum = |t: &str| jssdb(&["sql", &format!("SELECT sum(k) FROM {t}"), "--data", new]).unwrap();
    assert!(sum("a").ends_with("\n3\n") && sum("b").ends_with("\n6\n"));
    assert!(on(&["recover", "--into", new]).unwrap_err().contains("not empty"));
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

/// A server for this directory, and its address.
fn serve_writes(data: &str, options: &[&str]) -> (std::process::Child, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jssdb"))
        .args(["serve", "--write", "--data", data]).args(options)
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let addr = line.split([' ', ';']).nth(2).expect("the server did not start").to_string();
    (child, addr)
}

/// The last line of the answer; `None` once the server is gone.
fn ask(c: &mut BufReader<std::net::TcpStream>, sql: &str) -> Option<String> {
    write!(c.get_mut(), "SQL {}\n{sql}", sql.len()).ok()?;
    loop {
        let mut line = String::new();
        if c.read_line(&mut line).ok()? == 0 || !line.ends_with('\n') {
            return None;
        }
        if ["END ", "DONE ", "ERROR "].iter().any(|s| line.starts_with(s)) {
            return Some(line.trim_end().into());
        }
    }
}

#[test]
fn the_server_changes_stored_tables_only_if_told_to() {
    let dir = fresh("serve-write");
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "k:i64,s:utf8?\n1,x\n2,y\n").unwrap();
    let data = dir.join("db");
    let [csv, data] = [&csv, &data].map(|p| p.to_str().unwrap());
    let on = |args: &[&str]| jssdb(&[args, &["--data", data]].concat());
    on(&["import", "t", csv]).unwrap();
    assert!(jssdb(&["serve", "--write", "--table", ORDERS]).unwrap_err().contains("--write needs --data"));
    // Enough changes to refresh what the automatic choice knows about the table.
    for backend in ["vectorized", "auto"] {
        let (mut child, addr) = serve_writes(data, &["--backend", backend]);
        let mut c = BufReader::new(std::net::TcpStream::connect(&addr).unwrap());
        for k in 10..30 {
            let mut ask = |sql: &str| ask(&mut c, sql).unwrap();
            assert_eq!(ask(&format!("INSERT INTO t VALUES ({k}, 'new')")), "DONE 1 inserted");
            assert_eq!(ask("SELECT s, count(*) AS n FROM t GROUP BY s"), "END 3 unordered");
            assert_eq!(ask("UPDATE t SET s = 'z' WHERE k >= 10"), "DONE 1 updated");
            assert_eq!(ask("DELETE FROM t WHERE k >= 10"), "DONE 1 deleted");
        }
        assert_eq!(ask(&mut c, "INSERT INTO t SELECT k + 2, s FROM t WHERE k < 3").unwrap(), "DONE 2 inserted");
        // Nobody else can change the tables meanwhile.
        assert!(on(&["sql", "DELETE FROM t"]).unwrap_err().contains("open elsewhere"));
        child.stdin.take().unwrap().write_all(b"\n").unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(on(&["sql", "DELETE FROM t WHERE k = 4"]).unwrap(), "t: 1 rows deleted\n");
        assert_eq!(on(&["sql", "DELETE FROM t WHERE k = 3"]).unwrap(), "t: 1 rows deleted\n");
    }
    assert_eq!(on(&["sql", "SELECT * FROM t ORDER BY k"]).unwrap(), "k:i64\ts:utf8\n1\tx\n2\ty\n");
}

#[test]
fn a_killed_server_has_stored_what_it_acknowledged_and_no_half_statement() {
    kill_servers("serve-kill", 3, 10, &[]);
}

#[test]
fn a_server_killed_among_checkpoints_has_stored_what_it_acknowledged() {
    // Some 30 KB per statement, so there is a checkpoint before each kill.
    kill_servers("serve-kill-checkpoint", 2000, 40, &["--checkpoint", "1"]);
    let data = Path::new(env!("CARGO_TARGET_TMPDIR")).join("serve-kill-checkpoint/db");
    assert!(!data.join("log-1.wal").exists(), "there was no checkpoint");
    jssdb(&["check", "--data", data.to_str().unwrap()]).unwrap();
}

/// Four clients add `rows` rows per statement until the server is killed, several times. That
/// happens while they go on, soon after `statements` answers, however long these take.
fn kill_servers(name: &str, rows: usize, statements: usize, options: &[&str]) {
    const CLIENTS: usize = 4;
    let dir = fresh(name);
    let csv = dir.join("t.csv");
    std::fs::write(&csv, "client:i64,n:i64\n").unwrap();
    let data = dir.join("db");
    let [csv, data] = [&csv, &data].map(|p| p.to_str().unwrap());
    jssdb(&["import", "t", csv, "--data", data]).unwrap();
    for round in 1..=5u64 {
        let (mut child, addr) = serve_writes(data, options);
        let answers = AtomicUsize::new(0);
        let acknowledged: Vec<usize> = std::thread::scope(|s| {
            let clients: Vec<_> = (0..CLIENTS).map(|i| {
                let (addr, answers) = (&addr, &answers);
                s.spawn(move || {
                    let mut c = BufReader::new(std::net::TcpStream::connect(addr).unwrap());
                    if ask(&mut c, &format!("DELETE FROM t WHERE client = {i}")).is_none() {
                        return 0;
                    }
                    // Statement n adds rows with that number.
                    for n in 1.. {
                        let values = vec![format!("({i}, {n})"); rows].join(", ");
                        match ask(&mut c, &format!("INSERT INTO t VALUES {values}")) {
                            Some(a) => assert_eq!(a, format!("DONE {rows} inserted")),
                            None => return n - 1,
                        }
                        answers.fetch_add(1, Ordering::SeqCst);
                    }
                    unreachable!()
                })
            }).collect();
            let start = Instant::now();
            while answers.load(Ordering::SeqCst) < statements && start.elapsed() < Duration::from_secs(60) {
                std::thread::sleep(Duration::from_millis(1));
            }
            std::thread::sleep(Duration::from_millis(3 * round));
            child.kill().unwrap();
            child.wait().unwrap();
            clients.into_iter().map(|c| c.join().unwrap()).collect()
        });
        assert!(acknowledged.iter().sum::<usize>() >= statements, "too slow: {acknowledged:?}");
        let sql = "SELECT client, count(*) AS n, count(DISTINCT n) AS statements, max(n) AS last FROM t GROUP BY client ORDER BY client";
        let found = jssdb(&["sql", sql, "--data", data]).unwrap();
        for (i, told) in acknowledged.into_iter().enumerate().filter(|(_, told)| *told > 0) {
            let line = found.lines().find(|l| l.starts_with(&format!("{i}\t"))).expect("rows are lost");
            let n: Vec<usize> = line.split('\t').map(|x| x.parse().unwrap()).collect();
            // The last statement may have been stored without an answer.
            assert!(n[3] == told || n[3] == told + 1, "{told} acknowledged, {line}");
            assert_eq!((n[1], n[2]), (rows * n[3], n[3]), "{line}");
        }
    }
}

/// The only value that a query yields, or its error.
fn value(c: &mut BufReader<std::net::TcpStream>, sql: &str) -> Result<i64, String> {
    write!(c.get_mut(), "SQL {}\n{sql}", sql.len()).unwrap();
    let mut found = None;
    loop {
        let mut line = String::new();
        assert!(c.read_line(&mut line).unwrap() > 0, "closed: {sql}");
        if let Some(v) = line.strip_prefix("ROW ") {
            found = Some(v.trim().parse().unwrap());
        } else if line.starts_with("ERROR ") {
            return Err(line);
        } else if line.starts_with("END ") {
            return Ok(found.unwrap());
        }
    }
}

/// Values that do not compress, but are the same each time.
fn noise(i: i64) -> i64 {
    let x = (i as u64 ^ 0x5851_f42d_4c95_7f2d).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    ((x ^ x >> 29).wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ x >> 32) as i64
}

const LARGE: i64 = 200_000;
const SUM_K: &str = "SELECT sum(k) AS s FROM t";
const SUM_V: &str = "SELECT sum(v) AS s FROM t";

/// A database with a table whose file is large enough to be read on demand: k = 0.., v = 3 * k,
/// and between them x, which does not compress. So k is in the first block of the file and v in the second.
fn large_table(name: &str) -> String {
    let dir = fresh(name);
    let csv = dir.join("t.csv");
    let rows: String = (0..LARGE).map(|k| format!("{k},{},{}\n", noise(k), 3 * k)).collect();
    std::fs::write(&csv, format!("k:i64,x:i64,v:i64\n{rows}")).unwrap();
    let data = dir.join("db").to_str().unwrap().to_string();
    jssdb(&["import", "t", csv.to_str().unwrap(), "--data", &data]).unwrap();
    data
}

fn table_files(data: &str) -> Vec<std::path::PathBuf> {
    let files = std::fs::read_dir(data).unwrap().map(|f| f.unwrap().path());
    files.filter(|f| f.file_name().unwrap().to_string_lossy().starts_with("table-")).collect()
}

/// The server keeps no column between queries, so a transaction reads its version again and again,
/// from a file that a checkpoint has replaced and deleted. Then the server is killed.
#[test]
fn a_transaction_keeps_its_version_when_its_file_is_gone_and_the_server_is_killed() {
    let data = large_table("lazy-kill");
    let sum_k = LARGE * (LARGE - 1) / 2;
    let mut sum_v = 3 * sum_k;
    let mut rows = LARGE;
    for round in 0..3 {
        let old = table_files(&data);
        assert_eq!(old.len(), 1);
        assert!(std::fs::metadata(&old[0]).unwrap().len() > 1 << 20);
        let (mut child, addr) = serve_writes(&data, &["--cache", "0", "--checkpoint", "1"]);
        let connect = || BufReader::new(std::net::TcpStream::connect(&addr).unwrap());
        let (mut a, mut b) = (connect(), connect());
        assert_eq!(ask(&mut a, "BEGIN").unwrap(), "DONE 0 begun");
        // Only one column is read before the file disappears.
        assert_eq!(value(&mut a, SUM_K), Ok(sum_k));
        assert_eq!(ask(&mut b, "UPDATE t SET v = v + 1").unwrap(), format!("DONE {rows} updated"));
        let start = Instant::now();
        while old[0].exists() {
            assert!(start.elapsed() < Duration::from_secs(60), "no checkpoint");
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..2 {
            assert_eq!(value(&mut a, SUM_V), Ok(sum_v), "round {round}");
            assert_eq!(value(&mut b, SUM_V), Ok(sum_v + rows), "round {round}");
            assert_eq!(value(&mut a, SUM_K), Ok(sum_k), "round {round}");
        }
        // It also changes its own version, which nobody may find later.
        assert_eq!(ask(&mut a, "DELETE FROM t WHERE k > 0 AND k < 10").unwrap(), "DONE 9 deleted");
        assert_eq!(value(&mut a, SUM_K), Ok(sum_k - 45));
        assert_eq!(ask(&mut b, "INSERT INTO t VALUES (0, 0, 7)").unwrap(), "DONE 1 inserted");
        sum_v += rows + 7;
        rows += 1;
        child.kill().unwrap();
        child.wait().unwrap();
        let sql = "SELECT count(*) AS n, sum(k) AS k, sum(v) AS v FROM t";
        let found = jssdb(&["sql", sql, "--data", &data]).unwrap();
        assert_eq!(found.lines().last().unwrap(), format!("{rows}\t{sum_k}\t{sum_v}"), "round {round}");
        jssdb(&["check", "--data", &data]).unwrap();
        // Opening it to write clears up whatever the kill left behind.
        jssdb(&["checkpoint", "--data", &data]).unwrap();
    }
}

#[test]
fn damage_ends_in_an_error_and_never_in_a_wrong_result() {
    let data = large_table("lazy-damage");
    let file = table_files(&data).remove(0);
    let good = std::fs::read(&file).unwrap();
    // In the last block, which belongs to the second column.
    let mut bad = good.clone();
    let at = bad.len() - 100;
    bad[at] ^= 1;
    let sum_k = LARGE * (LARGE - 1) / 2;
    // Changes the content of the file that the server has open.
    let put = |bytes: &[u8]| std::fs::OpenOptions::new().write(true).open(&file).unwrap().write_all(bytes).unwrap();

    let (mut child, addr) = serve_writes(&data, &["--cache", "0"]);
    let mut c = BufReader::new(std::net::TcpStream::connect(&addr).unwrap());
    assert_eq!(value(&mut c, SUM_V), Ok(3 * sum_k));
    for _ in 0..2 {
        put(&bad);
        for sql in [SUM_V, "SELECT count(*) AS n FROM t WHERE v = 3", "SELECT sum(k) AS s FROM t WHERE v > 5"] {
            let e = value(&mut c, sql).unwrap_err();
            assert!(e.contains("checksum") && e.contains("table 't'"), "{e}");
        }
        assert!(ask(&mut c, "UPDATE t SET v = v + 1").unwrap().starts_with("ERROR "));
        assert_eq!(value(&mut c, SUM_K), Ok(sum_k), "the other column is intact");
        put(&good);
        assert_eq!(value(&mut c, SUM_V), Ok(3 * sum_k), "nothing wrong is remembered");
    }
    put(&bad);
    child.kill().unwrap();
    child.wait().unwrap();
    let e = jssdb(&["sql", SUM_V, "--data", &data]).unwrap_err();
    assert!(e.contains("checksum") && e.contains("table 't'"), "{e}");
    assert!(jssdb(&["check", "--data", &data]).is_err());
}

#[test]
fn a_calibration_from_elsewhere_is_not_used() {
    let file = fresh("calibration").join("c.txt");
    let path = file.to_str().unwrap();
    jssdb(&["calibrate", path, "--rows", "2000"]).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    let run = |backend: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_jssdb"))
            .args(["sql", "SELECT count(*) n FROM orders", "--table", ORDERS, "--backend", backend, "--telemetry", path])
            .output().unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };
    let (ok, message) = run("auto");
    assert!(ok && !message.contains("another machine"), "{message}");
    std::fs::write(&file, text.replacen("build ", "build 0", 1)).unwrap();
    let (ok, message) = run("auto");
    assert!(ok && message.contains("another machine"), "{message}");
    assert_eq!(run("jit"), (true, String::new()));
    std::fs::write(&file, "k:i64\n1\n").unwrap();
    assert!(!run("auto").0);
}

#[test]
fn what_auto_learned_is_kept_in_a_file() {
    let dir = fresh("learned");
    let file = dir.join("learned.txt");
    let path = file.to_str().unwrap();
    let sql = |f: &str, b: &str| {
        jssdb(&["sql", "SELECT count(*) n FROM orders", "--table", ORDERS, "--backend", b, "--learned", f])
    };
    let read = || std::fs::read_to_string(&file).unwrap();
    // Runs of the only query, from its line.
    let runs = || read().lines().nth(2).unwrap().split(' ').nth(1).unwrap().to_string();
    let answer = sql(path, "auto").unwrap();
    assert_eq!(runs(), "1");
    assert_eq!(sql(path, "auto").unwrap(), answer);
    assert_eq!(runs(), "2");

    // A server goes on with the same file.
    let mut child = Command::new(env!("CARGO_BIN_EXE_jssdb"))
        .args(["serve", "--table", ORDERS, "--backend", "auto", "--learned", path])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let mut c = std::net::TcpStream::connect(line.split([' ', ';']).nth(2).unwrap()).unwrap();
    let query = "SELECT count(*) n FROM orders";
    write!(c, "SQL {}\n{query}", query.len()).unwrap();
    c.shutdown(std::net::Shutdown::Write).unwrap();
    c.read_to_string(&mut String::new()).unwrap();
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(runs(), "3");

    // Learned elsewhere: replaced by what is learned here.
    std::fs::write(&file, read().replacen("build ", "build 0", 1)).unwrap();
    assert_eq!(sql(path, "auto").unwrap(), answer);
    assert_eq!(runs(), "1");

    // Another file must not be overwritten.
    std::fs::write(&file, "k:i64\n1\n").unwrap();
    assert!(sql(path, "auto").unwrap_err().contains("jssdb-learned"));
    assert_eq!(read(), "k:i64\n1\n");
    assert!(sql(path, "jit").unwrap_err().contains("--backend auto"));
    // The answer counts more than the file.
    assert_eq!(sql(dir.join("none/x").to_str().unwrap(), "auto").unwrap(), answer);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left");
}

#[test]
fn a_query_that_needs_too_much_memory_is_stopped() {
    let dir = fresh("memory");
    let file = dir.join("t.csv");
    let rows: String = (0..200_000).map(|i| format!("{i}\n")).collect();
    std::fs::write(&file, format!("a:i64\n{rows}")).unwrap();
    let table = format!("t={}", file.display());
    let run = |b: &str, mib| {
        jssdb(&["sql", "SELECT a FROM t ORDER BY a DESC", "--table", &table, "--backend", b, "--memory", mib])
    };
    for b in ["vectorized", "auto", "reference"] {
        let e = run(b, "2").unwrap_err();
        assert!(e.contains("more than 2097152 bytes of memory"), "{b}: {e}");
        assert!(run(b, "200").unwrap().starts_with("a:i64\n199999\n"));
    }
}

/// Files written by DuckDB, whose program `JSSDB_DUCKDB` names, compared with what it reads from them itself.
#[test]
fn parquet_files_load_like_in_duckdb() {
    let Ok(exe) = std::env::var("JSSDB_DUCKDB") else {
        println!("skipped: JSSDB_DUCKDB is not set");
        return;
    };
    let dir = fresh("parquet");
    let duckdb = |sql: &str| {
        let args = ["-no-agent", "-batch", "-bail", "-noheader", "-list", "-separator", "\t", "-nullvalue", "NULL", "-c", sql];
        let out = Command::new(&exe).args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{sql}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().replace('\r', "")
    };
    // Every eighth value is NULL, each time in other rows.
    let columns = [
        ("b", "i % 3 = 0"),
        ("i8", "(i % 256 - 128)::tinyint"),
        ("u8", "(i % 256)::utinyint"),
        ("i16", "(i * 6 - 30_000)::smallint"),
        ("u16", "(i * 6)::usmallint"),
        ("i32", "(i * 214_000 - 2_000_000_000)::integer"),
        ("u32", "(i * 429_000)::uinteger"),
        ("i64", "(hash(i) >> 1)::bigint - 4_611_686_018_427_387_904"),
        ("u64", "(i * 1_000_000_007)::ubigint"),
        ("f32", "(i / 7)::float"),
        ("f64", "CASE i % 50 WHEN 0 THEN 'nan' WHEN 1 THEN 'inf' WHEN 2 THEN '-0' ELSE i / 7 END::double"),
        ("d", "DATE '0001-01-01' + (i * 365)::integer"),
        ("ts", "TIMESTAMP '1900-01-01' + to_microseconds(i * 123_456_789_012)"),
        ("ts_s", "(TIMESTAMP '1900-01-01' + to_seconds(i * 12_345))::timestamp_s"),
        ("ts_ms", "(TIMESTAMP '1900-01-01' + to_milliseconds(i * 12_345_678))::timestamp_ms"),
        ("ts_ns", "(TIMESTAMP '1900-01-01' + to_microseconds(i * 12_345_678))::timestamp_ns"),
        ("dec4", "(i / 100 - 40)::decimal(4,2)"),
        ("dec9", "(i / 7)::decimal(9,3)"),
        ("dec18", "(i * 1_000_000_007_123 / 7)::decimal(18,1)"),
        ("e", "(['red', 'green', 'blue'])[i % 3 + 1]::enum('red', 'green', 'blue')"),
        ("few", "'Größe ' || i % 10"),
        ("many", "repeat(md5(i::varchar), (i % 4)::integer)"),
        // Like the file of ClickBench: text, dates and times that are not called that.
        ("raw", "encode('日本' || i % 100)"),
        ("days", "(15_000 + i % 1000)::usmallint"),
        ("secs", "1_373_000_000 + i * 60"),
        ("tz", "make_timestamptz(1_373_000_000_000_000 + i * 1_000_001)"),
    ];
    let list = |f: &dyn Fn(&str, &str) -> String| columns.iter().map(|(n, e)| f(n, e)).collect::<Vec<_>>().join(", ");
    let null = |n: &str| n.bytes().map(usize::from).sum::<usize>() % 8;
    let made = list(&|n, e| format!("CASE WHEN i % 8 <> {} THEN {e} END AS {n}", null(n)));
    let read = list(&|n, _| match n {
        "raw" => "decode(raw)".into(),
        "days" => "DATE '1970-01-01' + days::integer".into(),
        "secs" => "make_timestamp(secs * 1_000_000)".into(),
        "tz" => "tz AT TIME ZONE 'UTC'".into(),
        _ => n.into(),
    });
    let forms = [
        "COMPRESSION snappy",
        "COMPRESSION zstd, ROW_GROUP_SIZE 2048, PARQUET_VERSION v2",
        "COMPRESSION gzip, ROW_GROUP_SIZE 2048",
        "COMPRESSION lz4_raw, PARQUET_VERSION v2",
        "COMPRESSION uncompressed",
    ];
    for form in forms {
        // In files of version 2, DuckDB may start a page with an unsigned number above the i32
        // range in a way that the decoder refuses. See docs/known-limitations.md.
        let made = if form.contains("v2") { made.replace("i * 429_000", "i * 214_000") } else { made.clone() };
        duckdb(&format!(
            "CREATE TABLE t AS SELECT i, {made} FROM range(10_000) r(i); COPY t TO 't.parquet' (FORMAT parquet, {form})"
        ));
        let want = duckdb(&format!("SELECT i, {read} FROM 't.parquet' ORDER BY i"));
        let table = format!("t={}", dir.join("t.parquet").to_str().unwrap());
        let got = jssdb(&[
            "sql", "SELECT * FROM t ORDER BY i", "--table", &table, "--as", "raw=utf8", "--as", "days=date",
            "--as", "secs=timestamp_s", "--as", "tz=timestamp",
        ]);
        let got = got.unwrap();
        let (header, got) = got.split_once('\n').unwrap();
        let (names, types): (Vec<_>, Vec<_>) = header.split('\t').map(|h| h.split_once(':').unwrap()).unzip();
        assert_eq!((got.lines().count(), want.lines().count()), (10_000, 10_000), "{form}");
        for (g, w) in got.lines().zip(want.lines()) {
            let (g, w): (Vec<_>, Vec<_>) = (g.split('\t').collect(), w.split('\t').collect());
            assert_eq!((g.len(), w.len()), (columns.len() + 1, columns.len() + 1), "{g:?} {w:?}");
            let row = g[0];
            for (c, (g, w)) in g.iter().zip(&w).enumerate() {
                let bits = |s: &str| s.parse::<f64>().unwrap().to_bits();
                let f32_bits = |s: &str| (s.parse::<f64>().unwrap() as f32).to_bits();
                let same = g == w
                    || *g != "NULL" && *w != "NULL" && match names[c] {
                        "f32" => f32_bits(g) == f32_bits(w),
                        _ => types[c] == "f64" && bits(g) == bits(w),
                    };
                assert!(same, "{form}, row {}, {}: {g} instead of {w}", row, names[c]);
            }
        }
    }
    // What is refused is named, and import takes the same options.
    let (file, data) = (dir.join("t.parquet"), dir.join("db"));
    let (file, data) = (file.to_str().unwrap(), data.to_str().unwrap());
    let e = jssdb(&["import", "t", file, "--data", data]).unwrap_err();
    assert!(e.contains("raw: binary") && !e.contains("tz:") && e.contains("--as"), "{e}");
    let import = |cmd| jssdb(&[cmd, "t", file, "--data", data, "--binary-as-utf8", "--without", "tz"]).unwrap();
    assert_eq!((import("import"), import("append")), ("t: 10000 rows\n".into(), "t: 20000 rows\n".into()));
}

#[test]
fn options_for_parquet_need_a_parquet_file() {
    for option in [&["--without", "id"][..], &["--as", "id=date"], &["--binary-as-utf8"]] {
        let e = jssdb(&[&["schema", "--table", ORDERS], option].concat()).unwrap_err();
        assert!(e.contains("Parquet files only"), "{e}");
    }
    assert!(jssdb(&["schema", "--table", ORDERS, "--as", "id=uuid"]).unwrap_err().contains("'uuid'"));
    let file = fresh("cut").join("t.PARQUET");
    std::fs::write(&file, "id:i64\n1\n").unwrap();
    let e = jssdb(&["schema", "--table", &format!("t={}", file.to_str().unwrap())]).unwrap_err();
    assert!(e.contains("not a parquet file"), "{e}");
}

/// With DuckDB, which also writes the Parquet file, and through the server too.
#[test]
fn copy_loads_what_duckdb_loads() {
    let dir = fresh("copy");
    let data = dir.join("db");
    std::fs::create_dir(&data).unwrap();
    let files = dir.join("files");
    std::fs::create_dir(&files).unwrap();
    std::fs::write(files.join("t.csv"), "d;n;k\n2027-01-01;1.50;1\n2027-01-02;;2\n").unwrap();
    let on = |sql: &str| jssdb(&["sql", sql, "--data", data.to_str().unwrap()]);
    let create = "CREATE TABLE t (k BIGINT, n DECIMAL(18,2), d DATE)";
    assert_eq!(on(create).unwrap(), "t: created with 0 rows\n");
    let csv = files.join("t.csv");
    let csv = csv.to_str().unwrap();
    let copy = format!("COPY t FROM '{csv}' (DELIMITER ';')");
    assert_eq!(on(&copy).unwrap(), "t: 2 rows loaded\n");
    assert!(on("COPY t FROM 'missing.csv'").unwrap_err().contains("missing.csv"));
    let e = jssdb(&["sql", &copy, "--table", ORDERS]).unwrap_err();
    assert!(e.contains("unknown table 't'"), "{e}");
    assert!(jssdb(&["serve", "--files", "x", "--data", data.to_str().unwrap()]).unwrap_err().contains("--files needs --write"));
    let mut rows = 2;
    if let Ok(exe) = std::env::var("JSSDB_DUCKDB") {
        let parquet = files.join("t.parquet");
        let parquet = parquet.to_str().unwrap();
        let make = format!("COPY (SELECT DATE '2027-01-03' + i::INTEGER AS d, i AS k FROM range(1000) r(i)) TO '{parquet}' (FORMAT parquet)");
        assert!(Command::new(exe).args(["-no-agent", "-batch", "-bail", "-c", &make]).stdin(Stdio::null()).status().unwrap().success());
        assert_eq!(on(&format!("COPY t FROM '{parquet}'")).unwrap(), "t: 1000 rows loaded\n");
        assert_eq!(on(&format!("CREATE TABLE p AS FROM '{parquet}'")).unwrap(), "p: created with 1000 rows\n");
        assert!(on(&format!("COPY t FROM '{parquet}' (HEADER)")).unwrap_err().contains("for CSV files"));
        let sum = "SELECT count(*), sum(k), count(n), max(d) FROM t";
        assert_eq!(on(sum).unwrap().lines().nth(1), Some("1002\t499503\t1\t2029-09-28"));
        rows = 1002;
    }
    let (mut child, addr) = serve_writes(data.to_str().unwrap(), &["--files", files.to_str().unwrap()]);
    let mut c = BufReader::new(std::net::TcpStream::connect(&addr).unwrap());
    assert_eq!(ask(&mut c, "COPY t FROM 't.csv' (DELIMITER ';')").unwrap(), "DONE 2 loaded");
    assert!(ask(&mut c, &copy).unwrap().starts_with("ERROR file"));
    if rows > 2 {
        assert_eq!(ask(&mut c, "COPY t FROM 't.parquet'").unwrap(), "DONE 1000 loaded");
        rows += 1000;
    }
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(child.wait().unwrap().success());
    assert_eq!(on("SELECT count(*) FROM t").unwrap().lines().nth(1), Some((rows + 2).to_string().as_str()));
}

#[test]
fn the_server_also_speaks_the_protocol_of_postgresql() {
    // A port that was free a moment ago.
    let port = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap().local_addr().unwrap().port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_jssdb"))
        .args(["serve", "--table", ORDERS, "--postgres", &port.to_string()])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut lines = [String::new(), String::new()];
    for l in &mut lines {
        out.read_line(l).unwrap();
    }
    assert_eq!(lines[1].trim_end(), format!("clients of PostgreSQL: 127.0.0.1:{port}"));
    let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    c.write_all(b"\0\0\0\x11\0\x03\0\0user\0me\0\0").unwrap();
    c.write_all(b"Q\0\0\0\x20SELECT count(*) FROM orders\0X\0\0\0\x04").unwrap();
    let mut answer = Vec::new();
    c.read_to_end(&mut answer).unwrap();
    assert!(String::from_utf8_lossy(&answer).contains("SELECT 1\0"), "{answer:?}");
    child.stdin.take().unwrap().write_all(b"\n").unwrap();
    assert!(child.wait().unwrap().success());
}
