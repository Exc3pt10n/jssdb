//! Tests on the real file system.

use crate::data::{Op, Rng, check_derived, content, dump, encoded, op, special_tables};
use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{AggFunc, CmpOp, Node, SortKey, build::*, validate};
use jssdb_persist::{Checkpoint, Error, Recovery, Store};
use jssdb_storage::{ColumnData, Database, Object, Table, ZONE_ROWS};
use jssdb_types::{DataType, Field, Value, View};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// A directory that does not exist yet and is removed at the end.
pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(name: &str) -> Temp {
        let path = std::env::temp_dir().join(format!("jssdb-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Temp(path)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn round_trips_all_types_and_representations() {
    let dir = Temp::new("types");
    let mut model = Database::default();
    let mut s = Store::open(&dir.0).unwrap();
    assert_eq!(s.recovery(), Recovery { replayed: 0, discarded_bytes: 0, sealed: true });
    for (name, t) in special_tables() {
        s.create_table(name, t.clone()).unwrap();
        model.insert(name, t);
    }
    drop(s);
    let mut s = Store::open(&dir.0).unwrap();
    assert_eq!(dump(s.database()), dump(&model));
    // The same through the log, onto tables of either representation.
    for (name, t) in special_tables().into_iter().filter(|(n, _)| n.starts_with("mixed")) {
        s.append(name, &t).unwrap();
        model.table_mut(name).unwrap().append(&t).unwrap();
        s.append(name, &encoded(&t)).unwrap();
        model.table_mut(name).unwrap().append(&t).unwrap();
    }
    drop(s);
    let mut s = Store::open(&dir.0).unwrap();
    assert_eq!(s.recovery(), Recovery { replayed: 4, discarded_bytes: 0, sealed: true });
    assert_eq!(dump(s.database()), dump(&model));
    check_derived(s.database());
    s.checkpoint().unwrap();
    assert_eq!(s.log_bytes(), 0);
    drop(s);
    let s = Store::open(&dir.0).unwrap();
    assert_eq!(s.recovery().replayed, 0);
    assert_eq!(dump(s.database()), dump(&model));
}

#[test]
fn random_histories_match_a_model() {
    std::thread::scope(|scope| {
        for seed in 0..8 {
            scope.spawn(move || {
                let dir = Temp::new(&format!("history{seed}"));
                let mut r = Rng(seed);
                let mut model = Database::default();
                let mut s = Store::open(&dir.0).unwrap();
                for _ in 0..80 {
                    let op = op(&mut r, &model, 40);
                    op.run(&mut s).unwrap();
                    op.model(&mut model);
                    if r.below(4) == 0 {
                        drop(s);
                        s = Store::open(&dir.0).unwrap();
                        assert_eq!(content(s.database()), content(&model));
                        assert!(s.recovery().sealed);
                    }
                }
                check_derived(s.database());
            });
        }
    });
}

#[test]
fn a_full_disk_has_its_own_error() {
    let error = |kind: std::io::ErrorKind| Error::from(std::io::Error::from(kind));
    assert!(matches!(error(std::io::ErrorKind::StorageFull), Error::Full(_)));
    assert!(matches!(error(std::io::ErrorKind::PermissionDenied), Error::Io(_)));
}

#[test]
fn rejected_requests_change_nothing() {
    let dir = Temp::new("rejected");
    let mut s = Store::open(&dir.0).unwrap();
    let t = Table::from_rows(vec![Field::new("a", DataType::Int64, false)], &[vec![Value::Int64(1)]]).unwrap();
    let other = Table::from_rows(vec![Field::new("b", DataType::Int64, false)], &[]).unwrap();
    s.create_table("t", t.clone()).unwrap();
    let before = dump(s.database());
    let rejected = |r| assert!(matches!(r, Err(Error::Rejected(_))), "{r:?}");
    rejected(s.create_table("t", t.clone()));
    rejected(s.replace_table("u", t.clone()));
    rejected(s.drop_table("u"));
    rejected(s.append("u", &t));
    rejected(s.append("t", &other));
    rejected(s.append_rows("t", &[vec![Value::Null]]));
    rejected(s.append_rows("t", &[vec![Value::Bool(true)]]));
    rejected(s.append_rows("t", &[vec![]]));
    assert_eq!(dump(s.database()), before);
    s.append_rows("t", &[vec![Value::Int64(2)]]).unwrap();
}

#[test]
fn queries_on_reopened_tables_match_the_reference_on_the_originals() {
    let mut r = Rng(3);
    let fields = vec![
        Field::new("id", DataType::Int64, false),
        Field::new("x", DataType::Float64, true),
        Field::new("s", DataType::Utf8, true),
        Field::new("b", DataType::Bool, true),
    ];
    let n = ZONE_ROWS + 9000;
    let mut row = |id: usize| {
        let floats = [f64::NAN, -0.0, 0.0, 0.1, 1e16, -1e16, f64::INFINITY, 2.5];
        let x = if id < 60_000 { id as f64 / 8.0 } else { r.pick(&floats) };
        let mut row = vec![
            Value::Int64(id as i64),
            Value::Float64(x),
            Value::Utf8(r.pick(&["red", "green", "", "é"]).into()),
            Value::Bool(r.below(2) == 0),
        ];
        if r.below(10) == 0 {
            row[1 + r.below(3)] = Value::Null;
        }
        row
    };
    let mut all: Vec<_> = (0..n).map(&mut row).collect();
    // The last rows bring a new string, so the dictionary has to grow.
    all[n - 1][2] = Value::Utf8("blue".into());
    let mut original = Database::default();
    original.insert("t", Table::from_rows(fields.clone(), &all).unwrap());

    let dir = Temp::new("queries");
    let mut s = Store::open(&dir.0).unwrap();
    let base = Table::from_rows(fields, &all[..n - 15_000]).unwrap();
    s.create_table("t", encoded(&base)).unwrap();
    s.append_rows("t", &all[n - 15_000..n - 10]).unwrap();
    s.append_rows("t", &all[n - 10..]).unwrap();
    drop(s);

    let t = || scan("t", &[0, 1, 2, 3]);
    let first = |c| vec![SortKey { column: c, descending: true, nulls_first: false }];
    let aggs = || {
        vec![
            agg("n", AggFunc::Count, None),
            agg("sum", AggFunc::Sum, Some(col(1))),
            agg("lo", AggFunc::Min, Some(col(2))),
            agg("hi", AggFunc::Max, Some(col(1))),
        ]
    };
    let small = || t().filter(cmp(CmpOp::Ge, col(0), int(n as i64 - 40)));
    let plans: Vec<Node> = vec![
        t().filter(cmp(CmpOp::Gt, col(0), int(n as i64 - 5))),
        t().filter(cmp(CmpOp::Lt, col(1), float(3.0))).aggregate(vec![], aggs()),
        t().filter(cmp(CmpOp::Eq, col(1), float(f64::NAN))).aggregate(vec![], aggs()),
        t().filter(cmp(CmpOp::Eq, col(2), text("blue"))),
        t().filter(cmp(CmpOp::Lt, col(2), text("green"))).aggregate(vec![("b", col(3))], aggs()),
        t().aggregate(vec![("s", col(2))], aggs()),
        t().sort(first(1)).limit(20),
        small().join(small().project(vec![("k", col(2))]), &[(2, 0)]),
    ];
    let check = |db: &Database| {
        for (i, p) in plans.iter().enumerate() {
            let plan = validate(p.clone().into_plan(&original), &original).unwrap();
            let want = execute(&plan, &original, Backend::Reference, Limits::default()).unwrap();
            assert!(!want.rows.is_empty(), "plan {i} is a poor test");
            for backend in [Backend::Reference, Backend::Vectorized(VectorOptions::default())] {
                let got = execute(&plan, db, backend, Limits::default()).unwrap();
                assert!(got.same_as(&want), "plan {i} {backend:?}");
            }
        }
    };
    let mut s = Store::open(&dir.0).unwrap();
    let text_column = s.database().table("t").unwrap().columns()[2].data();
    assert!(matches!(text_column, ColumnData::Dictionary { .. }));
    check(s.database());
    s.checkpoint().unwrap();
    drop(s);
    check(Store::open(&dir.0).unwrap().database());
}

/// Run one of the ignored tests below in a process of its own.
fn child(test: &str, dir: &Path, start: u64) -> Child {
    Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--ignored", "--nocapture"])
        .env("JSSDB_TEST_DIR", dir)
        .env("JSSDB_TEST_START", start.to_string())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap()
}

fn child_input() -> Option<(PathBuf, u64)> {
    let dir = std::env::var_os("JSSDB_TEST_DIR")?;
    Some((dir.into(), std::env::var("JSSDB_TEST_START").ok()?.parse().ok()?))
}

fn say(line: &str) {
    let mut out = std::io::stdout();
    writeln!(out, "{line}").unwrap();
    out.flush().unwrap();
}

/// The `i`th operation of the kill test.
fn numbered_op(i: u64) -> Op {
    let fields = vec![Field::new("i", DataType::Int64, false), Field::new("s", DataType::Utf8, false)];
    let row = |k: u64| vec![Value::Int64(i as i64), Value::Utf8(format!("{i}/{k}").repeat(20))];
    let t = |rows| Table::from_rows(fields.clone(), &(0..rows).map(row).collect::<Vec<_>>()).unwrap();
    match i {
        0 => Op::Create("t", t(1)),
        1 => Op::Create("r", t(3)),
        _ if i % 7 == 3 => Op::Checkpoint,
        _ if i % 7 == 5 => Op::Replace("r", t(3)),
        // Table t has at least two rows from the start of the log.
        _ if i % 7 == 4 => Op::ReplaceRows("t", vec![0..1, 1..2], t(2 + i % 3)),
        _ => Op::Append("t", t(1 + i % 200)),
    }
}

#[test]
#[ignore = "started by killed_process_keeps_acknowledged_operations"]
fn child_writes_until_killed() {
    let Some((dir, start)) = child_input() else { return };
    let mut s = Store::open(dir).unwrap();
    say("\nready");
    for i in start..=u64::MAX {
        numbered_op(i).run(&mut s).unwrap();
        say(&format!("ack {i}"));
    }
}

/// The same, but another thread writes the files of the checkpoints.
#[test]
#[ignore = "started by a_process_killed_beside_a_checkpoint_keeps_acknowledged_operations"]
fn child_writes_beside_checkpoints_until_killed() {
    let Some((dir, start)) = child_input() else { return };
    let mut s = Store::open(dir).unwrap();
    let mut writer: Option<std::thread::JoinHandle<Checkpoint>> = None;
    say("\nready");
    for i in start..=u64::MAX {
        match numbered_op(i) {
            Op::Checkpoint if writer.is_none() => {
                writer = s.begin_checkpoint().unwrap().map(|mut c| {
                    std::thread::spawn(move || {
                        c.write().unwrap();
                        c
                    })
                });
            }
            Op::Checkpoint => {}
            o => o.run(&mut s).unwrap(),
        }
        say(&format!("ack {i}"));
        if let Some(w) = writer.take_if(|w| w.is_finished()) {
            s.finish_checkpoint(w.join().unwrap()).unwrap();
        }
    }
}

#[test]
fn killed_process_keeps_acknowledged_operations() {
    kill("kill", "disk::child_writes_until_killed");
}

#[test]
fn a_process_killed_beside_a_checkpoint_keeps_acknowledged_operations() {
    kill("kill-beside", "disk::child_writes_beside_checkpoints_until_killed");
}

fn kill(name: &str, test: &str) {
    let dir = Temp::new(name);
    let mut r = Rng(std::process::id().into());
    let (mut model, mut done) = (Database::default(), 0);
    for round in 0..12 {
        let mut c = child(test, &dir.0, done);
        let mut lines = BufReader::new(c.stdout.take().unwrap()).lines().map(Result::unwrap);
        lines.find(|l| l == "ready").expect("the child opened the store");
        let acks = lines.by_ref().take(3 + r.below(20)).filter(|l| l.starts_with("ack ")).count() as u64;
        std::thread::sleep(std::time::Duration::from_micros(r.below(4000) as u64));
        c.kill().unwrap();
        c.wait().unwrap();
        // Acknowledgements that were still in the pipe.
        let acks = acks + lines.filter(|l| l.starts_with("ack ")).count() as u64;
        assert!(acks > 0);
        for i in done..done + acks {
            numbered_op(i).model(&mut model);
        }
        done += acks;
        let s = Store::open(&dir.0).unwrap();
        let mut after = model.clone();
        numbered_op(done).model(&mut after);
        let got = content(s.database());
        if got == content(&after) {
            (model, done) = (after, done + 1);
        } else {
            assert_eq!(got, content(&model), "round {round}, {done} operations");
        }
    }
}

#[test]
#[ignore = "started by a_second_store_is_locked_out"]
fn child_tries_to_open() {
    let Some((dir, _)) = child_input() else { return };
    say(&format!("\n{:?}", Store::open(dir).err()));
}

#[test]
fn a_second_store_is_locked_out() {
    let dir = Temp::new("lock");
    let child_says = || {
        let out = child("disk::child_tries_to_open", &dir.0, 0).wait_with_output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let s = Store::open(&dir.0).unwrap();
    assert_eq!(Store::open(&dir.0).err(), Some(Error::Locked));
    assert!(child_says().contains("Some(Locked)"));
    drop(s);
    assert!(child_says().contains("\nNone"));
    Store::open(&dir.0).unwrap();
}

/// On Unix a new process shares all open files, and with them the lock, until it runs its program.
#[test]
fn a_closed_store_is_free_even_while_processes_start() {
    let dir = Temp::new("free");
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    let mut c = Command::new(std::env::current_exe().unwrap());
                    c.args(["no such test", "--exact"]).stdout(Stdio::null()).status().unwrap();
                }
            });
        }
        let failed = (0..500).find_map(|i| Some((i, Store::open(&dir.0).err()?)));
        done.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(failed, None);
    });
}

#[test]
fn foreign_directories_and_missing_manifests_are_refused() {
    let dir = Temp::new("foreign");
    std::fs::create_dir(&dir.0).unwrap();
    std::fs::write(dir.0.join("letter.txt"), "x").unwrap();
    assert!(matches!(Store::open(&dir.0), Err(Error::Corrupt(_))));
    std::fs::remove_file(dir.0.join("letter.txt")).unwrap();
    let mut s = Store::open(&dir.0).unwrap();
    s.create_table("t", special_tables().remove(0).1).unwrap();
    drop(s);
    std::fs::remove_file(dir.0.join("MANIFEST")).unwrap();
    assert!(matches!(Store::open(&dir.0), Err(Error::Corrupt(_))));
    assert!(matches!(Store::open(dir.0.join("no/parent")), Err(Error::Io(_))));
}

#[test]
fn checking_and_salvaging_a_real_directory() {
    let dir = Temp::new("salvage");
    assert!(Store::check(&dir.0).is_err());
    assert!(!dir.0.exists(), "a check creates nothing");
    let mut tables = special_tables();
    let mut s = Store::open(&dir.0).unwrap();
    for (name, t) in &tables {
        s.create_table(name, t.clone()).unwrap();
    }
    s.append("mixed", &tables[0].1).unwrap();
    assert_eq!(Store::check(&dir.0), Err(Error::Locked));
    assert_eq!(Store::read(&dir.0).err(), Some(Error::Locked));
    let all = dump(s.database());
    drop(s);
    let content = || {
        let files = std::fs::read_dir(&dir.0).unwrap().map(|e| e.unwrap());
        let mut all: Vec<_> = files
            .map(|f| (f.file_name(), f.metadata().unwrap().modified().unwrap(), std::fs::read(f.path()).unwrap()))
            .collect();
        all.sort();
        all
    };
    // Without the lock file too, which a check must not create.
    std::fs::remove_file(dir.0.join("LOCK")).unwrap();
    let before = content();
    let check = Store::check(&dir.0).unwrap();
    assert!(check.is_intact());
    assert_eq!(dump(&Store::read(&dir.0).unwrap()), all);
    assert_eq!(content(), before);
    let file = |name: &str| check.tables.iter().find(|t| t.table == name).unwrap().file.clone();
    std::fs::remove_file(dir.0.join(file("full"))).unwrap();
    std::fs::write(dir.0.join(file("mixed")), "short").unwrap();
    let before = content();
    assert!(!Store::check(&dir.0).unwrap().is_intact());
    assert!(matches!(Store::read(&dir.0), Err(Error::Corrupt(_))));
    assert_eq!(content(), before);
    assert!(matches!(Store::open(&dir.0), Err(Error::Corrupt(_))));

    let mut s = Store::open_salvage(&dir.0).unwrap();
    let damaged: Vec<_> = s.damaged().iter().map(|d| (&d.table[..], d.rows, d.logged_rows)).collect();
    assert_eq!(damaged, [("full", 64, 0), ("mixed", 130, 130)]);
    s.checkpoint().unwrap();
    s.drop_table("full").unwrap();
    assert_eq!(std::fs::read(dir.0.join(file("mixed"))).unwrap(), b"short");
    s.replace_table("mixed", tables[2].1.clone()).unwrap();
    assert!(s.damaged().is_empty() && !dir.0.join(file("mixed")).exists());
    drop(s);
    tables[0].1 = tables[2].1.clone();
    tables.remove(2);
    let mut model = Database::default();
    tables.into_iter().for_each(|(n, t)| model.insert(n, t));
    assert_eq!(dump(Store::open(&dir.0).unwrap().database()), dump(&model));
}

/// An update must not cut off the way back: the program from before refuses a database of version 2.
#[test]
fn a_database_of_version_1_is_kept_when_it_changes_to_version_2() {
    let dir = Temp::new("kept");
    let files = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/version-1");
    let contents = |dir: &Path| {
        let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_file() && !p.ends_with("LOCK"));
        files.map(|p| (p.file_name().unwrap().to_owned(), std::fs::read(&p).unwrap())).collect::<std::collections::BTreeMap<_, _>>()
    };
    std::fs::create_dir(&dir.0).unwrap();
    for (name, bytes) in contents(&files) {
        std::fs::write(dir.0.join(name), bytes).unwrap();
    }
    // What an update that was cut off, or an earlier way back, may have left.
    let kept = dir.0.join("format-1");
    for old in [&kept, &dir.0.join("format-1.tmp")] {
        std::fs::create_dir(old).unwrap();
        std::fs::write(old.join("table-9.dat"), "old").unwrap();
    }
    let mut s = Store::open(&dir.0).unwrap();
    // A row that only the log has belongs to it too.
    let row = Table::from_rows(s.database().table("few").unwrap().schema().fields.clone(), &[vec![Value::Int64(2), Value::Null]]).unwrap();
    s.append("few", &row).unwrap();
    let before = content(s.database());
    let old = contents(&dir.0);
    s.checkpoint().unwrap();
    assert_eq!((contents(&kept) == old, dir.0.join("format-1.tmp").exists()), (true, false));
    // Neither later changes nor opening again touch it, and a new database has none.
    s.append("few", &row).unwrap();
    s.checkpoint().unwrap();
    drop(s);
    let s = Store::open(&dir.0).unwrap();
    assert_eq!(s.database().table("few").unwrap().rows(), 4);
    drop(s);
    assert!(contents(&kept) == old);
    // The way back: take the folder in the place of the database.
    let back = Temp::new("kept-back");
    std::fs::rename(&kept, &back.0).unwrap();
    let mut s = Store::open(&back.0).unwrap();
    assert_eq!(content(s.database()), before);
    s.drop_table("t").unwrap();
    s.drop_table("few").unwrap();
    s.create_table("t", special_tables().remove(0).1).unwrap();
    assert!(!back.0.join("format-1").exists());
}

/// The first view does the same to one of version 2.
#[test]
fn a_database_of_version_2_is_kept_when_it_gets_a_view() {
    let dir = Temp::new("kept-2");
    let mut s = Store::open(&dir.0).unwrap();
    s.create_table("t", special_tables().remove(0).1).unwrap();
    let before = content(s.database());
    let view = |sql: &str| vec![("v".to_string(), Some(Object::View(View { sql: sql.into(), columns: vec![] })))];
    s.commit_with(&[], view("one")).unwrap();
    s.commit_with(&[], view("two")).unwrap();
    drop(s);
    let kept = dir.0.join("format-2");
    assert!(!dir.0.join("format-1").exists());
    assert_eq!(std::fs::read(kept.join("MANIFEST")).unwrap()[8], 2);
    let back = Temp::new("kept-2-back");
    std::fs::rename(&kept, &back.0).unwrap();
    assert_eq!(content(Store::open(&back.0).unwrap().database()), before);
    assert_eq!(Store::read(&dir.0).unwrap().views().count(), 1);
}
