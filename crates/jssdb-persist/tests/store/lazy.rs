//! Columns that are read when somebody needs them, and given back when memory is short.

use crate::data::{Op, Rng, check_derived, content, dump, op, some_rows, special_tables, table};
use crate::sim::Sim;
use jssdb_execution::{Backend, Limits, execute};
use jssdb_jqir::{AggFunc, build::*, validate};
use jssdb_persist::{Change, Error, Store};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};
use std::sync::atomic::{AtomicBool, Ordering};

fn lazy(seed: u64) -> Sim {
    let disk = Sim::new(seed);
    disk.state().at_once = 0;
    disk
}

/// Which columns of a table are loaded.
fn loaded(db: &Database, table: &str) -> Vec<bool> {
    db.table(table).unwrap().columns().iter().map(|c| c.is_loaded()).collect()
}

fn numbers(from: i64, n: i64) -> Table {
    let fields = ["a", "b", "c"].map(|n| Field::new(n, DataType::Int64, false)).to_vec();
    Table::from_rows(fields, &(from..from + n).map(|i| [i, 2 * i, 3 * i].map(Value::Int64).to_vec()).collect::<Vec<_>>()).unwrap()
}

/// The sum of a column.
fn sum(db: &Database, table: &str, column: usize) -> jssdb_types::Result<Value> {
    let plan = scan(table, &[column]).aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(col(0)))]);
    let plan = validate(plan.into_plan(db), db)?;
    execute(&plan, db, Backend::Vectorized(Default::default()), Limits::default()).map(|r| r.rows[0][0].clone())
}

#[test]
fn only_what_a_query_reads_is_loaded() {
    let disk = lazy(1);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 100)).unwrap();
    assert_eq!(loaded(s.database(), "t"), [true; 3], "it was in memory anyway");
    drop(s);
    let mut s = disk.open().unwrap();
    assert_eq!(loaded(s.database(), "t"), [false; 3]);
    let snapshot = s.database().clone();
    assert_eq!(sum(&snapshot, "t", 1).unwrap(), Value::Int64(9900));
    assert_eq!(loaded(s.database(), "t"), [false, true, false], "a snapshot and the store share it");
    // Small changes load nothing.
    s.append("t", &numbers(100, 1)).unwrap();
    s.replace_rows("t", &[0..2, 100..101], &numbers(7, 1)).unwrap();
    assert_eq!(loaded(s.database(), "t"), [false, true, false]);
    assert_eq!(s.database().table("t").unwrap().rows(), 99);
    assert_eq!(sum(s.database(), "t", 2).unwrap(), Value::Int64(3 * (4950 - 1 + 7)));
    assert_eq!(sum(s.database(), "t", 1).unwrap(), Value::Int64(2 * (4950 - 1 + 7)));
    assert_eq!(sum(&snapshot, "t", 2).unwrap(), Value::Int64(3 * 4950));
    // Neither does opening with a log, nor a checkpoint.
    drop(s);
    let mut s = disk.open().unwrap();
    assert_eq!(s.recovery().replayed, 2);
    assert_eq!(loaded(s.database(), "t"), [false; 3]);
    s.checkpoint().unwrap();
    assert_eq!(loaded(s.database(), "t"), [false; 3]);
    assert_eq!(sum(s.database(), "t", 0).unwrap(), Value::Int64(4950 - 1 + 7));
    assert_eq!(loaded(s.database(), "t"), [true, false, false]);
}

#[test]
fn memory_is_given_back_in_the_order_of_use() {
    let disk = lazy(1);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 1000)).unwrap();
    s.create_table("u", numbers(0, 1000)).unwrap();
    drop(s);
    let mut s = disk.open().unwrap();
    assert!(!s.release(0), "nothing is loaded");
    for (t, c) in [("t", 0), ("u", 1), ("t", 2), ("t", 0)] {
        sum(s.database(), t, c).unwrap();
    }
    let all = s.database().releasable_bytes();
    assert!(!s.release(all));
    let snapshot = s.database().clone();
    assert!(s.release(all - 1));
    assert_eq!((loaded(s.database(), "t"), loaded(s.database(), "u")), (vec![true, false, true], vec![false; 3]));
    assert_eq!(loaded(&snapshot, "u"), [false, true, false], "a snapshot keeps what it has");
    assert_eq!(sum(s.database(), "u", 1).unwrap(), sum(&snapshot, "u", 1).unwrap());
    // Changes that are only in memory and in the log stay.
    s.append("t", &numbers(5, 1)).unwrap();
    s.release(0);
    assert_eq!(s.database().releasable_bytes(), 0);
    assert_eq!(loaded(s.database(), "t"), [true, false, true]);
    // After a checkpoint they are in a file again.
    s.checkpoint().unwrap();
    assert!(s.release(0));
    assert_eq!(loaded(s.database(), "t"), [false; 3]);
    assert_eq!(sum(s.database(), "t", 0).unwrap(), Value::Int64(499_500 + 5));
}

/// Any columns are loaded and given back at any time, and snapshots stay as they are, also when their files are gone.
#[test]
fn random_histories_with_snapshots_match_a_model() {
    for seed in 0..400 {
        let mut r = Rng(seed);
        let disk = lazy(seed);
        let (mut model, mut snapshots) = (Database::default(), Vec::new());
        let mut s = disk.open().unwrap();
        for _ in 0..30 {
            let op = op(&mut r, &model, 12);
            op.run(&mut s).unwrap();
            op.model(&mut model);
            for (_, t) in s.database().tables() {
                t.columns().iter().filter(|_| r.below(4) == 0).for_each(|c| c.load().unwrap());
            }
            match r.below(8) {
                0 => {
                    drop(s);
                    s = disk.open().unwrap();
                }
                1 | 2 => drop(s.release(r.below(300))),
                3 => snapshots.push((s.database().clone(), model.clone())),
                _ => {}
            }
            if r.below(3) == 0 {
                assert_eq!(content(s.database()), content(&model), "seed {seed}");
            }
        }
        snapshots.push((s.database().clone(), model));
        drop(s);
        for (db, model) in &snapshots {
            in_pieces(db, model, &mut r);
            assert_eq!(content(db), content(model), "seed {seed}");
            check_derived(db);
        }
    }
}

/// Reads random rows of columns that are not loaded, which leaves them so.
fn in_pieces(db: &Database, model: &Database, r: &mut Rng) {
    for (name, t) in db.tables() {
        for (c, want) in t.columns().iter().zip(model.table(name).unwrap().columns()) {
            let loaded = c.is_loaded();
            for _ in 0..3 {
                let start = r.below(t.rows() + 1);
                let rows = start..start + r.below(t.rows() - start + 1);
                let got = c.piece(rows.clone()).unwrap();
                assert_eq!(got.len(), rows.len());
                // Bit by bit, since NaN and -0.0 count.
                let text = |v: Value| if let Value::Float64(x) = v { format!("{:x}", x.to_bits()) } else { format!("{v:?}") };
                assert!(rows.enumerate().all(|(i, row)| text(got.get(i)) == text(want.get(row))), "table {name}");
            }
            assert_eq!(c.is_loaded(), loaded);
        }
    }
}

/// A database whose table `t` is damaged in column `b`, and has changes in the log like `u`.
fn damaged() -> (Sim, String, Vec<u8>) {
    let disk = lazy(3);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 200_000)).unwrap();
    s.create_table("u", numbers(0, 10)).unwrap();
    let file = disk.files().into_iter().find(|f| f.starts_with("table-") && disk.content(f).len() > 1 << 20).unwrap();
    s.append("t", &numbers(200_000, 1)).unwrap();
    s.replace_rows("t", &[0..1], &numbers(0, 0)).unwrap();
    s.commit(&["u", "t"].map(|t| Change { table: t.into(), removed: vec![], added: numbers(1, 1) })).unwrap();
    drop(s);
    let good = disk.content(&file);
    assert_eq!(good.len(), 4_800_000);
    let mut bad = good.clone();
    // In the third block, which has values of no other column.
    bad[2_500_000] ^= 1;
    disk.put(&file, Some(bad));
    (disk, file, good)
}

#[test]
fn damage_is_found_when_the_column_is_read() {
    let (disk, file, good) = damaged();
    let mut s = disk.open().unwrap();
    let steps = disk.state().steps;
    let whole = 199_999 * 200_000 / 2 + 200_001;
    assert_eq!(sum(s.database(), "t", 0).unwrap(), Value::Int64(whole));
    for _ in 0..2 {
        let e = sum(s.database(), "t", 1).unwrap_err().to_string();
        assert!(e.contains(&file) && e.contains("table 't'") && e.contains("checksum"), "{e}");
    }
    assert_eq!(sum(s.database(), "t", 2).unwrap(), Value::Int64(3 * whole));
    let found = s.verifier()(&|| false);
    assert!(matches!(&found[..], [Error::Corrupt(m)] if m.contains(&file)), "{found:?}");
    assert!(s.verifier()(&|| false).is_empty(), "only once");
    assert!(!disk.check().unwrap().is_intact());
    assert_eq!(disk.state().steps, steps);

    // Rows can still be added, as they go to the log.
    s.append("t", &numbers(2, 1)).unwrap();
    // A checkpoint writes the other table and keeps the log of this one.
    let before = s.log_bytes();
    assert!(matches!(s.checkpoint(), Err(Error::Corrupt(m)) if m.contains(&file)));
    assert!(!s.has_failed() && s.log_bytes() < before && s.log_bytes() > 0);
    // Then there is nothing left to do.
    let steps = (disk.files(), s.log_bytes());
    assert!(matches!(s.checkpoint(), Err(Error::Corrupt(_))));
    assert_eq!((disk.files(), s.log_bytes()), steps);
    s.append("t", &numbers(3, 1)).unwrap();
    s.append("u", &numbers(3, 1)).unwrap();
    s.replace_rows("t", &[0..1], &numbers(0, 0)).unwrap();
    assert_eq!(sum(s.database(), "t", 0).unwrap(), Value::Int64(whole - 1 + 2 + 3));
    drop(s);

    let s = disk.open_salvage().unwrap();
    assert_eq!(s.damaged().iter().map(|d| (&*d.table, d.logged_rows, d.removed_rows)).collect::<Vec<_>>(), [("t", 4, 2)]);
    assert_eq!(sum(s.database(), "u", 0).unwrap(), Value::Int64(45 + 1 + 3));
    let found = s.recover_table("t", &["b"]).unwrap();
    assert_eq!(found.table.rows(), 200_002);
    drop(s);
    disk.put(&file, Some(good));
    let mut s = disk.open_all().unwrap();
    for (c, factor) in [(0, 1), (1, 2), (2, 3)] {
        assert_eq!(sum(s.database(), "t", c).unwrap(), Value::Int64(factor * (whole + 4)));
    }
    s.checkpoint().unwrap();
    assert_eq!(s.log_bytes(), 0);
}

/// Whatever is wrong with the file, a query yields the right result or an error.
#[test]
fn no_damaged_byte_changes_a_result() {
    let disk = lazy(4);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 40)).unwrap();
    s.append("t", &numbers(40, 2)).unwrap();
    s.replace_rows("t", &[3..5], &numbers(0, 0)).unwrap();
    let want = [0, 1, 2].map(|c| sum(s.database(), "t", c).unwrap());
    drop(s);
    let file = disk.files().into_iter().find(|f| f.starts_with("table-")).unwrap();
    let good = disk.content(&file);
    let mut errors = 0;
    for i in 0..good.len() {
        for change in [1, 0x80, 0xff] {
            let mut bad = good.clone();
            bad[i] ^= change;
            disk.put(&file, Some(bad));
            let s = disk.open().unwrap();
            // Without room, the same is read in pieces.
            let mut tight = s.database().clone();
            tight.set_room(0);
            let pieces = [0, 1, 2].map(|c| sum(&tight, "t", c));
            assert_eq!(loaded(&tight, "t"), [false; 3]);
            let found = [0, 1, 2].map(|c| sum(s.database(), "t", c));
            assert_eq!(pieces.each_ref().map(|r| r.as_ref().ok()), found.each_ref().map(|r| r.as_ref().ok()), "byte {i}");
            assert!(found.iter().zip(&want).all(|(f, w)| f.as_ref().is_err() || f.as_ref() == Ok(w)), "byte {i}: {found:?}");
            errors += usize::from(found.iter().any(Result::is_err));
        }
    }
    assert_eq!(errors, 3 * good.len(), "damage was not noticed");
}

#[test]
fn a_damaged_table_can_be_replaced_or_dropped() {
    for drops in [false, true] {
        let (disk, file, _) = damaged();
        let mut s = disk.open().unwrap();
        let _ = s.checkpoint();
        if drops { s.drop_table("t") } else { s.replace_table("t", numbers(0, 3)) }.unwrap();
        s.checkpoint().unwrap();
        assert!(!disk.files().contains(&file));
        drop(s);
        let s = disk.open_all().unwrap();
        assert_eq!((s.log_bytes(), s.database().table("t").map(Table::rows)), (0, if drops { None } else { Some(3) }));
    }
}

#[test]
fn a_file_that_cannot_be_read_for_now_is_no_damage() {
    let disk = lazy(2);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 100)).unwrap();
    drop(s);
    let mut s = disk.open().unwrap();
    s.append("t", &numbers(100, 1)).unwrap();
    disk.state().unreadable = true;
    assert!(sum(s.database(), "t", 0).is_err());
    let files = disk.files();
    assert!(matches!(s.checkpoint(), Err(Error::Io(_))));
    assert_eq!(disk.files(), files);
    disk.state().unreadable = false;
    assert_eq!(sum(s.database(), "t", 0).unwrap(), Value::Int64(5050));
    s.checkpoint().unwrap();
    assert_eq!(s.log_bytes(), 0);
}

#[test]
fn threads_load_while_others_change_and_release() {
    let disk = lazy(5);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 20_000)).unwrap();
    drop(s);
    let mut s = disk.open().unwrap();
    let current = std::sync::Mutex::new((s.database().clone(), 20_000i64));
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for c in [0, 1, 2, 0] {
            let (current, done) = (&current, &done);
            scope.spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    let (db, n) = current.lock().unwrap().clone();
                    assert_eq!(sum(&db, "t", c).unwrap(), Value::Int64((c as i64 + 1) * n * (n - 1) / 2));
                }
            });
        }
        for i in 0..300 {
            let n = 20_000 + i;
            s.append("t", &numbers(n, 1)).unwrap();
            if i % 3 == 0 {
                s.release(0);
            }
            if i % 20 == 0 {
                s.checkpoint().unwrap();
                s.release(0);
            }
            *current.lock().unwrap() = (s.database().clone(), n + 1);
        }
        done.store(true, Ordering::Relaxed);
    });
}

/// On the real file system, with a table that is large enough.
#[test]
fn snapshots_survive_the_files_and_the_store() {
    let dir = std::env::temp_dir().join(format!("jssdb-lazy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = Store::open(&dir).unwrap();
    s.create_table("t", numbers(0, 100_000)).unwrap();
    s.create_table("small", numbers(0, 10)).unwrap();
    drop(s);
    let read = Store::read(&dir).unwrap();
    let mut s = Store::open(&dir).unwrap();
    assert_eq!((loaded(s.database(), "t"), loaded(s.database(), "small")), (vec![false; 3], vec![true; 3]));
    let first = s.database().clone();
    s.append("t", &numbers(0, 100_000)).unwrap();
    s.checkpoint().unwrap();
    let second = s.database().clone();
    s.drop_table("t").unwrap();
    let left = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().filter(|f| {
        f.as_ref().unwrap().file_name().to_string_lossy().starts_with("table-")
    }).count();
    assert_eq!(left(&dir), 1);
    drop(s);
    let sum = |db: &Database| sum(db, "t", 1).unwrap();
    assert_eq!((sum(&read), sum(&first)), (Value::Int64(9_999_900_000), Value::Int64(9_999_900_000)));
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(sum(&second), Value::Int64(2 * 9_999_900_000));
}

#[test]
fn what_is_only_copied_is_not_kept_in_memory() {
    let (from, to) = (lazy(1), lazy(2));
    let mut s = from.open().unwrap();
    let mut r = Rng(4);
    for (name, t) in special_tables() {
        s.create_table(name, t).unwrap();
    }
    s.create_table("a", table(&mut r, 50)).unwrap();
    let rows = s.database().table("a").unwrap().rows();
    let none = s.database().table("a").unwrap().select(&[]).unwrap();
    drop(s);
    let mut s = from.open().unwrap();
    Op::ReplaceRows("a", some_rows(&mut r, rows), none).run(&mut s).unwrap();
    let mut copy = to.open().unwrap();
    copy.switch_tables(s.database().tables().map(|(n, t)| (n.into(), Some(t.clone()))).collect()).unwrap();
    for db in [s.database(), copy.database()] {
        assert!(db.tables().all(|(_, t)| t.columns().iter().all(|c| !c.is_loaded())));
    }
    drop(copy);
    assert_eq!(dump(to.open().unwrap().database()), dump(s.database()));
}
