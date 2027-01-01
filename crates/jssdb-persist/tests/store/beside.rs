//! Checkpoints that are written while the store is in use.

use crate::data::{Op, Rng, check_derived, content, op};
use crate::disk::Temp;
use crate::sim::{Fault, Sim};
use jssdb_persist::{Checkpoint, Error, Store};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};

fn numbers(from: i64, n: i64) -> Table {
    let fields = vec![Field::new("a", DataType::Int64, false), Field::new("b", DataType::Int64, false)];
    Table::from_rows(fields, &(from..from + n).map(|i| [i, 2 * i].map(Value::Int64).to_vec()).collect::<Vec<_>>()).unwrap()
}

/// A disk on which tables are read only when somebody needs them.
fn lazy(seed: u64) -> Sim {
    let disk = Sim::new(seed);
    disk.state().at_once = 0;
    disk
}

fn table_files(disk: &Sim) -> Vec<String> {
    disk.files().into_iter().filter(|f| f.starts_with("table-")).collect()
}

/// Afterwards the tables are read from the new files, with what has changed meanwhile.
#[test]
fn changes_during_a_checkpoint_are_kept() {
    let mut moved = 0;
    for seed in 0..400 {
        let (disk, mut r) = (lazy(seed * 2), Rng(seed));
        let (mut s, mut model) = (disk.open().unwrap(), Database::default());
        let some = |s: &mut Store, model: &mut Database, r: &mut Rng, n: usize| {
            for _ in 0..n {
                let o = op(r, model, 12);
                if matches!(o, Op::Checkpoint) {
                    // Gives back what was read, so that some tables are in memory and others are not.
                    s.release(0);
                    continue;
                }
                o.run(s).unwrap();
                o.model(model);
                assert_eq!(s.database().tables().count(), model.tables().count());
            }
        };
        some(&mut s, &mut model, &mut r, 6);
        for _ in 0..2 {
            let Some(mut c) = s.begin_checkpoint().unwrap() else { continue };
            let n = r.below(4);
            some(&mut s, &mut model, &mut r, n);
            c.write().unwrap();
            let n = r.below(3);
            some(&mut s, &mut model, &mut r, n);
            let since = s.bytes_since_checkpoint();
            s.finish_checkpoint(c).unwrap();
            assert!(s.log_bytes() <= since, "seed {seed}: more than the entries since");
            assert_eq!(s.bytes_since_checkpoint(), 0);
            if s.log_bytes() > 0 {
                s.release(0);
                // What is only in memory cannot be given back.
                moved += s.database().tables().filter(|(_, t)| t.rows() > 0 && t.columns().iter().all(|c| !c.is_loaded())).count();
            }
            assert_eq!(content(s.database()), content(&model), "seed {seed}");
            check_derived(s.database());
            assert_eq!(table_files(&disk).len(), model.tables().count(), "seed {seed}");
        }
        some(&mut s, &mut model, &mut r, 2);
        drop(s);
        let mut s = disk.open().unwrap();
        assert_eq!(content(s.database()), content(&model), "seed {seed} opened again");
        s.checkpoint().unwrap();
        assert_eq!(content(disk.open().unwrap().database()), content(&model), "seed {seed}");
    }
    assert!(moved > 200, "only {moved} tables had both a new file and changes");
}

/// The rows of the log leave the memory, even if the table is changed all the time.
#[test]
fn a_table_that_never_rests_still_moves_to_its_new_file() {
    let disk = lazy(2);
    let mut s = disk.open().unwrap();
    s.create_table("t", numbers(0, 1000)).unwrap();
    for i in 0..5 {
        s.append("t", &numbers(i, 100)).unwrap();
        let mut c = s.begin_checkpoint().unwrap().unwrap();
        s.replace_rows("t", &[0..1, 7..9], &numbers(i, 2)).unwrap();
        c.write().unwrap();
        s.finish_checkpoint(c).unwrap();
        s.release(0);
        let t = s.database().table("t").unwrap();
        assert!(t.columns().iter().all(|c| !c.is_loaded() && c.stored_added().unwrap().len() == 2));
        assert_eq!(t.rows(), 1000 + 100 * (i as usize + 1) - (i as usize + 1));
    }
}

#[test]
fn only_one_checkpoint_at_a_time() {
    let (disk, other) = (lazy(0), lazy(0));
    let mut s = disk.open().unwrap();
    assert!(s.begin_checkpoint().unwrap().is_none(), "nothing to do");
    s.create_table("t", numbers(0, 10)).unwrap();
    s.append("t", &numbers(0, 1)).unwrap();
    let files = disk.files();
    let mut first = s.begin_checkpoint().unwrap().unwrap();
    first.write().unwrap();
    assert!(s.is_checkpoint_open());
    let refused = |r: Result<Option<Checkpoint>, Error>| assert!(matches!(r, Err(Error::Rejected(_))));
    refused(s.begin_checkpoint());
    assert!(matches!(s.checkpoint(), Err(Error::Rejected(_))));
    s.append("t", &numbers(1, 1)).unwrap();
    assert!(s.bytes_since_checkpoint() > 0);
    // Without its end nothing has happened.
    drop(first);
    assert!(!s.is_checkpoint_open() && s.bytes_since_checkpoint() == 0);
    assert_eq!(disk.files(), files);
    // One that is not complete, and that of another store.
    let c = s.begin_checkpoint().unwrap().unwrap();
    assert!(matches!(s.finish_checkpoint(c), Err(Error::Rejected(_))));
    let mut o = other.open().unwrap();
    o.create_table("t", numbers(0, 10)).unwrap();
    o.append("t", &numbers(0, 1)).unwrap();
    let (mut mine, mut theirs) = (s.begin_checkpoint().unwrap().unwrap(), o.begin_checkpoint().unwrap().unwrap());
    theirs.write().unwrap();
    mine.write().unwrap();
    assert!(matches!(s.finish_checkpoint(theirs), Err(Error::Rejected(_))));
    s.finish_checkpoint(mine).unwrap();
    assert_eq!((s.log_bytes(), s.database().table("t").unwrap().rows()), (0, 12));
}

/// Changes of several tables that were made together are still one entry of the new log.
#[test]
fn what_was_written_together_stays_together() {
    let disk = lazy(0);
    let mut s = disk.open().unwrap();
    for t in ["a", "b", "c"] {
        s.create_table(t, numbers(0, 10)).unwrap();
    }
    // Only these two get a new file.
    s.append("a", &numbers(0, 1)).unwrap();
    s.append("b", &numbers(0, 1)).unwrap();
    let mut c = s.begin_checkpoint().unwrap().unwrap();
    let change = |t: &str| jssdb_persist::Change { table: t.into(), removed: vec![0..2], added: numbers(7, 1) };
    s.commit(&["a", "b", "c"].map(change)).unwrap();
    s.commit(&["c", "a"].map(change)).unwrap();
    c.write().unwrap();
    s.finish_checkpoint(c).unwrap();
    let model = content(s.database());
    drop(s);
    let s = disk.open().unwrap();
    assert_eq!(s.recovery().replayed, 2);
    assert_eq!(content(s.database()), model);
}

/// The present file is damaged, which shows only when it is copied.
#[test]
fn damage_found_beside_changes_costs_none_of_them() {
    let disk = lazy(4);
    let mut s = disk.open().unwrap();
    s.create_table("bad", numbers(0, 1000)).unwrap();
    s.create_table("good", numbers(0, 1000)).unwrap();
    let file = "table-2.dat";
    let good = disk.content(file);
    drop(s);
    let mut bad = good.clone();
    let at = bad.len() / 2;
    bad[at] ^= 1;
    disk.put(file, Some(bad));
    let mut s = disk.open().unwrap();
    let change = |s: &mut Store| {
        for t in ["bad", "good"] {
            s.append(t, &numbers(5, 3)).unwrap();
            s.replace_rows(t, &[1..2], &numbers(0, 0)).unwrap();
        }
        let both = ["good", "bad"].map(|t| jssdb_persist::Change { table: t.into(), removed: vec![0..1], added: numbers(8, 1) });
        s.commit(&both).unwrap();
    };
    change(&mut s);
    let mut c = s.begin_checkpoint().unwrap().unwrap();
    change(&mut s);
    c.write().unwrap();
    change(&mut s);
    assert!(matches!(s.finish_checkpoint(c), Err(Error::Corrupt(m)) if m.contains(file)));
    assert!(!s.has_failed());
    change(&mut s);
    drop(s);
    disk.put(file, Some(good));
    let s = disk.open_all().unwrap();
    let mut model = Database::default();
    for t in ["bad", "good"] {
        let mut m = numbers(0, 1000);
        for _ in 0..4 {
            m.append(&numbers(5, 3)).unwrap();
            m.remove(&[1..2]).unwrap();
            m.remove(&[0..1]).unwrap();
            m.append(&numbers(8, 1)).unwrap();
        }
        model.insert(t, m);
    }
    assert_eq!(content(s.database()), content(&model));
}

/// A failed write of the manifest leaves unknown which names in the directory are durable, and a later sync that
/// works does not tell. So the files of a checkpoint from before must not be used.
#[test]
fn a_checkpoint_is_given_up_after_a_manifest_that_failed() {
    let (mut given_up, mut finished) = (0, 0);
    for step in 1.. {
        let disk = lazy(6);
        let mut s = disk.open().unwrap();
        s.create_table("t", numbers(0, 1000)).unwrap();
        s.append("t", &numbers(5, 3)).unwrap();
        let mut c = s.begin_checkpoint().unwrap().unwrap();
        c.write().unwrap();
        let before = disk.state().steps;
        disk.fail_in(step, Fault::Once);
        let failed = s.create_table("u", numbers(0, 10)).is_err();
        let steps = disk.state().steps - before;
        disk.restart_process();
        match s.finish_checkpoint(c) {
            Ok(()) => finished += 1,
            Err(Error::Io(m)) if failed && m.contains("given up") => given_up += 1,
            e => panic!("{e:?}"),
        }
        assert_eq!(s.database().table("t").unwrap().rows(), 1003);
        if steps < step {
            break;
        }
    }
    // Creating, writing and syncing the table file, syncing the directory, then the same with the manifest and its copy.
    assert!(given_up >= 9 && finished >= 4, "{given_up} {finished}");
}

/// On the real file system, with a thread that writes the files.
#[test]
fn writes_go_on_while_another_thread_writes_the_files() {
    let dir = Temp::new("beside");
    let mut s = Store::open(&dir.0).unwrap();
    s.create_table("t", numbers(0, 300_000)).unwrap();
    let (mut rows, mut beside) = (300_000, 0);
    for _ in 0..5 {
        s.append("t", &numbers(rows, 1)).unwrap();
        rows += 1;
        let mut c = s.begin_checkpoint().unwrap().unwrap();
        let writer = std::thread::spawn(move || c.write().map(|()| c));
        while !writer.is_finished() {
            s.append("t", &numbers(rows, 1)).unwrap();
            rows += 1;
            beside += 1;
        }
        s.finish_checkpoint(writer.join().unwrap().unwrap()).unwrap();
    }
    assert!(beside > 0, "no write came in between");
    // The directory belongs to the checkpoint, too.
    let c = s.begin_checkpoint().unwrap().unwrap();
    drop(s);
    assert_eq!(Store::open(&dir.0).err(), Some(Error::Locked));
    drop(c);
    let s = Store::open(&dir.0).unwrap();
    let t = s.database().table("t").unwrap();
    assert_eq!(t.rows() as i64, rows);
    assert!((0..rows as usize).step_by(777).chain([rows as usize - 1]).all(|r| t.columns()[0].get(r) == Value::Int64(r as i64)));
}
