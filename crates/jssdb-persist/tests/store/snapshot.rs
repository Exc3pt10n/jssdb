//! Copies of the files of a store that goes on working.

use crate::data::{Op, Rng, content, op};
use crate::sim::Sim;
use jssdb_persist::{Error, Snapshot};
use jssdb_storage::Database;
use std::collections::BTreeMap;

/// Copy what a snapshot has to a new disk. Files with a known print come from `known`, as in a backup that saves only changes.
fn copy(snapshot: &Snapshot, known: &mut BTreeMap<String, Vec<u8>>) -> Option<Sim> {
    let to = Sim::new(0);
    for p in snapshot.parts() {
        let bytes = match p.print.as_ref().and_then(|print| known.get(print)) {
            Some(b) => b.clone(),
            None => {
                let mut bytes = Vec::new();
                let add = &mut |b: &[u8]| {
                    bytes.extend_from_slice(b);
                    Ok(())
                };
                if !snapshot.read(p, add).unwrap() {
                    return None;
                }
                known.extend(p.print.clone().map(|print| (print, bytes.clone())));
                bytes
            }
        };
        to.put(&p.name, Some(bytes));
    }
    Some(to)
}

#[test]
fn a_snapshot_has_what_was_there_when_it_was_taken() {
    let (mut copied, mut reused) = (0, 0);
    for seed in 0..300 {
        let (disk, mut r) = (Sim::new(seed), Rng(seed));
        let (mut s, mut model) = (disk.open().unwrap(), Database::default());
        let mut known = BTreeMap::new();
        for _ in 0..4 {
            let n = r.below(6);
            let mut folding = None;
            for i in 0..n {
                if i == 1 && r.below(2) == 0 {
                    folding = s.begin_checkpoint().unwrap();
                }
                let o = op(&mut r, &model, 12);
                if !matches!(o, Op::Checkpoint) {
                    o.run(&mut s).unwrap();
                    o.model(&mut model);
                }
            }
            let snapshot = s.snapshot(|print| known.contains_key(print)).unwrap();
            let then = content(&model);
            reused += snapshot.parts().iter().filter(|p| p.print.as_ref().is_some_and(|p| known.contains_key(p))).count();
            // The store goes on, and removes files that the snapshot names.
            if let Some(mut c) = folding {
                c.write().unwrap();
                s.finish_checkpoint(c).unwrap();
            }
            for _ in 0..r.below(5) {
                let o = op(&mut r, &model, 12);
                o.run(&mut s).unwrap();
                o.model(&mut model);
            }
            let restored = copy(&snapshot, &mut known).expect("all files were open").open().unwrap();
            assert_eq!(content(restored.database()), then, "seed {seed}");
            // As after an orderly end.
            assert!(restored.recovery().sealed && restored.recovery().discarded_bytes == 0);
            copied += 1;
        }
    }
    assert!(copied == 1200 && reused > 300, "{reused} files were known already");
}

/// A copy that is damaged from the beginning would only be noticed when it is needed.
#[test]
fn damage_gets_into_no_copy() {
    let (disk, mut r) = (Sim::new(1), Rng(6));
    let (mut s, mut model) = (disk.open().unwrap(), Database::default());
    // What a history leaves depends on chance, and here there has to be a log.
    for n in 0.. {
        if n >= 12 && s.log_bytes() > 0 {
            break;
        }
        let o = op(&mut r, &model, 12);
        o.run(&mut s).unwrap();
        o.model(&mut model);
    }
    let names: Vec<String> = s.snapshot(|_| false).unwrap().parts().iter().map(|p| p.name.clone()).collect();
    assert!(names.len() > 2 && s.log_bytes() > 0, "{names:?}");
    for name in names.iter().filter(|n| *n != "MANIFEST") {
        let good = disk.content(name);
        for at in 0..good.len() {
            let mut bad = good.clone();
            bad[at] ^= 1;
            disk.put(name, Some(bad));
            let snapshot = s.snapshot(|_| false).unwrap();
            let part = snapshot.parts().iter().find(|p| p.name == *name).unwrap();
            let done = snapshot.read(part, &mut |_| Ok(()));
            // The mark behind the log is made anew.
            let is_mark = name.starts_with("log-") && at + 20 >= good.len();
            assert!(if is_mark { done.is_ok() } else { matches!(done, Err(Error::Corrupt(_) | Error::Version(_))) }, "{name}, byte {at}: {done:?}");
        }
        disk.put(name, Some(good));
    }
}
