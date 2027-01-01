//! Every write, sync, rename and removal fails once in every way, and recovery
//! must yield the acknowledged operations, or those and the interrupted one.

use crate::data::{Op, Rng, beside, content, op};
use crate::salvage::Lost;
use crate::sim::{Fault, Sim};
use jssdb_persist::{Error, Store};
use jssdb_storage::Database;
use std::cell::Cell;

#[derive(Clone, Copy, Debug)]
enum Kind {
    /// The process dies.
    Process,
    /// The process dies and unsynced data is lost or torn.
    Power,
    /// One operation reports an error; the process goes on, with or without opening again.
    Error,
    /// The same for some operations in a row, as while the disk is full.
    Errors,
}

fn history(seed: u64, len: usize) -> Vec<Op> {
    let (mut r, mut db) = (Rng(seed), Database::default());
    (0..len)
        .map(|_| {
            // Some entries span several sectors, others share one.
            let rows = [3, 60][r.below(2)];
            let op = op(&mut r, &db, rows);
            op.model(&mut db);
            op
        })
        .collect()
}

impl Kind {
    fn goes_on(self) -> bool {
        matches!(self, Kind::Error | Kind::Errors)
    }
}

fn restart(disk: &Sim, kind: Kind) {
    match kind {
        Kind::Power => disk.lose_power(),
        _ => disk.restart_process(),
    }
}

/// Open despite damage; sometimes recovery itself is interrupted first.
fn reopen(disk: &Sim, r: &mut Rng, kind: Kind) -> Store {
    while r.below(3) == 0 {
        disk.fail_in(1 + r.below(6), if kind.goes_on() { Fault::Once } else { Fault::Crash });
        match disk.open_salvage() {
            Err(e) => assert!(matches!(e, Error::Io(_)), "{e}"),
            Ok(s) => drop(s),
        }
        restart(disk, kind);
    }
    disk.open_salvage().unwrap()
}

/// What can be opened after losing the manifest. `None` if its copy is not usable.
fn without_manifest(disk: &Sim) -> Option<Store> {
    let (old, new) = (disk.fork(), Sim::new(0));
    // The crash may have hidden in an ignored removal.
    old.restart_process();
    old.put("MANIFEST", None);
    match Store::copy_remains_in(&old, Box::new(new.clone())) {
        Ok(_) => Some(new.open_salvage().unwrap()),
        Err(Error::Corrupt(m)) if m.contains("MANIFEST.copy") => None,
        Err(e) => panic!("{e}"),
    }
}

/// Run `ops` on a copy of `start`, whose intact content is `model`, with a fault
/// at step `at`. Returns false if there are fewer steps.
#[allow(clippy::too_many_arguments)]
fn run(start: &Sim, model: &Database, mut lost: Lost, ops: &[Op], at: usize, kind: Kind, seed: u64, went_on: &Cell<usize>) -> bool {
    let context = format!("step {at} {kind:?} seed {seed}");
    let disk = start.fork();
    disk.state().rng = Rng(seed);
    let first = disk.state().steps;
    let mut r = Rng(seed ^ 0xabcd);
    let fault = match kind {
        Kind::Error => Fault::Once,
        Kind::Errors => Fault::For(1 + r.below(12)),
        _ => Fault::Crash,
    };
    disk.fail_in(at, fault);
    let mut model = model.clone();
    let mut store = disk.open_salvage().ok();
    let mut hit = store.is_none();
    if hit {
        restart(&disk, kind);
        store = Some(reopen(&disk, &mut r, kind));
    }
    let mut store = store.unwrap();
    // A process that dies takes it along.
    let mut open = None;
    let mut i = 0;
    while i < ops.len() {
        let result = ops[i].run_beside(&mut store, &mut open);
        let before = content(&model);
        if result.is_ok() {
            ops[i].model(&mut model);
            lost.after(&ops[i]);
            lost.verify(&disk, &store, &context);
            // Every acknowledged operation is in the copy of the manifest.
            // Some steps have nothing to do and succeed although the store has failed.
            if !store.has_failed() {
                assert_eq!(content(without_manifest(&disk).unwrap().database()), content(&model), "{context}");
            }
            i += 1;
            continue;
        }
        if hit && matches!(ops[i], Op::Finish) && matches!(&result, Err(Error::Io(m)) if m.contains("given up")) {
            assert_eq!(content(store.database()), before, "{context}");
            i += 1;
            continue;
        }
        let again = hit && matches!(kind, Kind::Errors);
        let known = matches!(result, Err(Error::Io(_))) || again && matches!(result, Err(Error::Failed));
        assert!((!hit || again) && known, "{context}: {result:?}");
        hit = true;
        assert_eq!(content(store.database()), before, "{context}: reads after a failed write");
        lost.verify(&disk, &store, &context);
        assert!(!store.has_failed() || !matches!(kind, Kind::Error), "{context}: a single failure is taken back");
        if matches!(kind, Kind::Errors) && store.has_failed() && r.below(4) > 0 {
            // It is not known what is in the files, but the next write tries again.
            went_on.set(went_on.get() + 1);
            continue;
        }
        if !store.has_failed() {
            assert!(kind.goes_on() || !matches!(ops[i], Op::Append(..) | Op::ReplaceRows(..)), "{context}");
            if kind.goes_on() && r.below(4) == 0 {
                // Nothing has happened, whatever happens next.
                open = None;
                drop(store);
                if r.below(2) == 0 { disk.lose_power() } else { disk.restart_process() }
                store = reopen(&disk, &mut r, kind);
                assert_eq!(content(store.database()), before, "{context}: taken back");
                lost.verify(&disk, &store, &context);
                hit = true;
                // A checkpoint that is gone cannot be written or finished.
                while i < ops.len() && matches!(ops[i], Op::Write | Op::Finish) {
                    i += 1;
                }
                continue;
            }
            if matches!(kind, Kind::Error) && open.is_none() {
                // A full disk needs the room. A damaged table may be one without a file.
                let tables = store.database().tables().count() + store.damaged().len();
                assert!(disk.files().len() <= 3 + tables, "{context}: {:?}", disk.files());
            }
            if kind.goes_on() {
                // Nothing has happened, so the same store goes on, with or without another try.
                assert_eq!(content(without_manifest(&disk).unwrap().database()), before, "{context}");
                went_on.set(went_on.get() + 1);
                // Later operations may need this one, unless it is a checkpoint.
                i += if matches!(ops[i], Op::Checkpoint | Op::Write | Op::Finish) { r.below(2) } else { 0 };
                continue;
            }
        } else if !kind.goes_on() {
            assert_eq!(store.checkpoint(), Err(Error::Failed), "{context}");
            if !matches!(ops[i], Op::Finish) {
                assert_eq!(ops[i].run(&mut store), Err(Error::Failed), "{context}");
            }
        }
        open = None;
        drop(store);
        restart(&disk, kind);
        let mut after = model.clone();
        ops[i].model(&mut after);
        // Should the manifest be lost right after the fault, too, then the copy
        // has one of the two states, or is itself incomplete and refused.
        if let Some(s) = without_manifest(&disk) {
            let got = content(s.database());
            assert!(got == before || got == content(&after), "{context}: the copy after a fault");
        }
        store = reopen(&disk, &mut r, kind);
        let got = content(store.database());
        if got == content(&after) && lost.is_settled(&ops[i], &store) {
            model = after;
            lost.after(&ops[i]);
            i += 1;
        } else {
            assert_eq!(got, before, "{context}: neither before nor after {:?}", ops[i]);
        }
        lost.verify(&disk, &store, &context);
    }
    assert!(open.is_none());
    drop(store);
    // A crash may also have hidden in an ignored removal.
    let steps = disk.state().steps - first;
    restart(&disk, kind);
    disk.lose_power();
    // With the good files back, damaged tables must have all their rows, which
    // proves that no logged one was lost.
    lost.verify(&disk, &disk.open_salvage().unwrap(), &context);
    lost.heal(&disk, &mut model);
    let store = disk.open().unwrap_or_else(|e| panic!("{context}: {e}"));
    assert_eq!(content(store.database()), content(&model), "{context}: at the end");
    assert_eq!(store.recovery().discarded_bytes, 0, "{context}");
    drop(store);
    // The log, the manifest, its copy and one file per table: nothing else is left over.
    assert_eq!(disk.content("MANIFEST.copy"), disk.content("MANIFEST"), "{context}");
    assert_eq!(disk.files().len(), 3 + model.tables().count(), "{context}: {:?}", disk.files());
    steps >= at
}

fn every_step(kind: Kind, first_history: u64, is_beside: bool) {
    let (mut runs, went_on) = (0, Cell::new(0));
    for h in 0..6 {
        let ops = history(first_history + h, if is_beside { 9 } else { 14 });
        let ops = if is_beside { beside(&mut Rng(h), ops) } else { ops };
        let (start, empty) = (Sim::new(0), Database::default());
        let go = |at, seed| run(&start, &empty, Lost::default(), &ops, at, kind, seed, &went_on);
        let mut at = 1;
        while (0..5).fold(false, |more, seed| go(at, seed * 1000 + h) | more) {
            at += 1;
            runs += 5;
        }
        assert!(at > 40, "only {at} steps");
    }
    assert_eq!(went_on.get() > 10, kind.goes_on(), "{went_on:?} operations failed harmlessly");
    println!("{runs} faults of kind {kind:?}");
}

#[test]
fn process_crash_at_every_step() {
    every_step(Kind::Process, 0, false);
}

#[test]
fn power_loss_at_every_step() {
    every_step(Kind::Power, 100, false);
}

#[test]
fn single_error_at_every_step() {
    every_step(Kind::Error, 200, false);
}

#[test]
fn several_errors_at_every_step() {
    every_step(Kind::Errors, 700, false);
}

#[test]
fn several_errors_at_every_step_beside_a_checkpoint() {
    every_step(Kind::Errors, 800, true);
}

/// The same with checkpoints that are written beside other operations.
#[test]
fn process_crash_at_every_step_beside_a_checkpoint() {
    every_step(Kind::Process, 400, true);
}

#[test]
fn power_loss_at_every_step_beside_a_checkpoint() {
    every_step(Kind::Power, 500, true);
}

#[test]
fn single_error_at_every_step_beside_a_checkpoint() {
    every_step(Kind::Error, 600, true);
}

/// The same with one or two damaged tables from the start.
fn every_step_with_damage(kind: Kind) {
    let (mut runs, went_on) = (0, Cell::new(0));
    let mut settled = 0;
    for h in 0..8 {
        let mut r = Rng(300 + h);
        let (start, model, lost) = crate::salvage::damaged_start(&mut r, 1 + h as usize % 2);
        let ops = crate::salvage::history(&mut r, &model, &lost, 10);
        // Every other history has checkpoints beside other operations.
        let ops = if h % 4 < 2 { ops } else { beside(&mut r, ops) };
        settled += ops.iter().filter(|op| lost.concerns(op)).count();
        let go = |at, seed| run(&start, &model, lost.clone(), &ops, at, kind, seed, &went_on);
        let mut at = 1;
        while (0..5).fold(false, |more, seed| go(at, seed * 1000 + h) | more) {
            at += 1;
            runs += 5;
        }
        assert!(at > 25, "only {at} steps");
    }
    assert!(settled > 3, "only {settled} damaged tables were replaced or dropped");
    assert_eq!(went_on.get() > 10, kind.goes_on(), "{went_on:?} operations failed harmlessly");
    println!("{runs} faults of kind {kind:?} with damage");
}

#[test]
fn process_crash_at_every_step_with_damage() {
    every_step_with_damage(Kind::Process);
}

#[test]
fn power_loss_at_every_step_with_damage() {
    every_step_with_damage(Kind::Power);
}

#[test]
fn single_error_at_every_step_with_damage() {
    every_step_with_damage(Kind::Error);
}

#[test]
fn several_errors_at_every_step_with_damage() {
    every_step_with_damage(Kind::Errors);
}
