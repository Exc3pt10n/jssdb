//! Opening, using and repairing a database with damaged table files.

use crate::data::{Op, Rng, content, dump, op, rows, some_rows, table};
use crate::sim::Sim;
use jssdb_persist::{Change, Error, Store, TableReport, TableState};
use jssdb_storage::{Database, Table};
use std::collections::BTreeMap;

/// A damaged table: what is known about it, and its content before the damage.
#[derive(Clone)]
struct LostTable {
    report: TableReport,
    good: Vec<u8>,
    /// `None` if the file is missing.
    bad: Option<Vec<u8>>,
    content: Table,
}

/// The damaged tables of a database.
#[derive(Clone, Default)]
pub struct Lost(BTreeMap<String, LostTable>);

impl Lost {
    /// Whether the operation replaces or drops a damaged table.
    pub fn concerns(&self, op: &Op) -> bool {
        settles(op).iter().any(|n| self.0.contains_key(*n))
    }
    pub fn after(&mut self, op: &Op) {
        settles(op).iter().for_each(|n| drop(self.0.remove(*n)));
    }
    /// Whether an interrupted operation has done to damaged tables what it should.
    pub fn is_settled(&self, op: &Op, s: &Store) -> bool {
        !self.concerns(op) || s.damaged().len() < self.0.len()
    }
    /// The store reports exactly these tables, and their files are as they were.
    pub fn verify(&self, disk: &Sim, s: &Store, context: &str) {
        let got: Vec<_> = s.damaged().iter().map(facts).collect();
        let want: Vec<_> = self.0.values().map(|l| facts(&l.report)).collect();
        assert_eq!(got, want, "{context}");
        for l in self.0.values() {
            assert!(s.database().table(&l.report.table).is_none(), "{context}");
            let there = disk.files().contains(&l.report.file).then(|| disk.content(&l.report.file));
            assert!(there == l.bad, "{context}: {} was touched", l.report.file);
        }
    }
    /// Put the good files back.
    pub fn heal(&self, disk: &Sim, model: &mut Database) {
        for (name, l) in &self.0 {
            disk.put(&l.report.file, Some(l.good.clone()));
            model.insert(name, l.content.clone());
        }
    }
}

/// The tables that an operation replaces or drops.
fn settles(op: &Op) -> Vec<&'static str> {
    match op {
        Op::Replace(n, _) | Op::Drop(n) => vec![*n],
        Op::Switch(changes) | Op::Both(_, changes) => changes.iter().map(|(n, _)| *n).collect(),
        _ => vec![],
    }
}

fn facts(r: &TableReport) -> (&str, &str, u64, u64, u64) {
    assert!(matches!(&r.state, TableState::Damaged(m) if !m.is_empty()));
    (&r.table, &r.file, r.rows, r.logged_rows, r.removed_rows)
}

pub fn batch(r: &mut Rng, t: &Table, n: usize) -> Table {
    let fields = t.schema().fields.clone();
    Table::from_rows(fields.clone(), &rows(r, &fields, n)).unwrap()
}

/// Tables a, b and c, each with rows in its file and in the log. Entries of
/// different tables alternate.
fn sample(r: &mut Rng) -> (Sim, Database, BTreeMap<String, TableReport>) {
    let disk = Sim::new(r.next());
    let mut s = disk.open().unwrap();
    for name in ["a", "b", "c"] {
        let shape = table(r, 1);
        let rows = 3 + r.below(6);
        let t = batch(r, &shape, rows);
        s.create_table(name, t).unwrap();
    }
    for name in ["b", "a", "c", "a", "b"] {
        let t = batch(r, s.database().table(name).unwrap(), 2);
        s.append(name, &t).unwrap();
    }
    // Each table loses a row of its file, and one gets a row in return, all in one entry.
    let changes = ["c", "a", "b"].map(|name| {
        let t = s.database().table(name).unwrap();
        let (last, added) = (t.rows() - 1, batch(r, t, usize::from(name == "a")));
        Change { table: name.into(), removed: vec![1..2, last..last + 1], added }
    });
    s.commit(&changes).unwrap();
    let model = s.database().clone();
    drop(s);
    let check = disk.check().unwrap();
    assert!(check.is_intact());
    assert_eq!(check.log.unwrap().replayed, 6);
    let reports: BTreeMap<_, _> = check.tables.into_iter().map(|t| (t.table.clone(), t)).collect();
    for (name, r) in &reports {
        assert_eq!((r.logged_rows, r.removed_rows), ([5, 4, 2][name.as_bytes()[0] as usize - 97], 2));
        assert_eq!(r.rows + r.logged_rows - r.removed_rows, model.table(name).unwrap().rows() as u64);
    }
    (disk, model, reports)
}

/// Damage a table's file. Takes the table out of `model`.
fn damage(disk: &Sim, model: &mut Database, report: &TableReport, bad: Option<Vec<u8>>, lost: &mut Lost) {
    let good = disk.content(&report.file);
    disk.put(&report.file, bad.clone());
    let report = TableReport { state: TableState::Damaged("some reason".into()), ..report.clone() };
    let content = model.remove(&report.table).unwrap();
    lost.0.insert(report.table.clone(), LostTable { report, good, bad, content });
}

/// A database with `n` damaged tables, and the content of the others.
pub fn damaged_start(r: &mut Rng, n: usize) -> (Sim, Database, Lost) {
    let (disk, mut model, reports) = sample(r);
    let mut lost = Lost::default();
    while lost.0.len() < n {
        let report = &reports[r.pick(&["a", "b", "c"])];
        if lost.0.contains_key(&report.table) {
            continue;
        }
        let mut bad = disk.content(&report.file);
        let at = r.below(bad.len());
        let bad = match r.below(3) {
            0 => None,
            1 => Some(bad[..at].to_vec()),
            _ => {
                bad[at] ^= 1 << r.below(8);
                Some(bad)
            }
        };
        damage(&disk, &mut model, report, bad, &mut lost);
    }
    (disk, model, lost)
}

/// Operations that succeed. Some damaged tables are replaced or dropped late.
pub fn history(r: &mut Rng, model: &Database, lost: &Lost, len: usize) -> Vec<Op> {
    // For choosing operations, damaged tables exist.
    let (mut db, mut lost) = (model.clone(), lost.clone());
    lost.0.iter().for_each(|(n, l)| db.insert(n, l.content.clone()));
    let mut ops = Vec::new();
    while ops.len() < len {
        let next = if r.below(4) == 0 { Op::Checkpoint } else { op(r, &db, 8) };
        let concerned = |(n, ..): &(&str, _, _)| lost.0.contains_key(*n);
        let changes_lost = match &next {
            Op::Append(n, _) | Op::ReplaceRows(n, ..) => lost.0.contains_key(*n),
            Op::Commit(changes) | Op::Both(changes, _) => changes.iter().any(concerned),
            _ => false,
        };
        if changes_lost || lost.concerns(&next) && ops.len() < len / 2 {
            continue;
        }
        next.model(&mut db);
        lost.after(&next);
        ops.push(next);
    }
    ops
}

/// Damage one file; the others must open unchanged, and nothing be written.
fn one_bad_file(disk: &Sim, model: &Database, report: &TableReport, bad: Option<Vec<u8>>, what: &str) {
    let context = format!("{}: {what}", report.file);
    let (disk, mut model, mut lost) = (disk.fork(), model.clone(), Lost::default());
    damage(&disk, &mut model, report, bad, &mut lost);
    let steps = disk.state().steps;
    match disk.open_all().err() {
        Some(Error::Corrupt(m)) => assert!(m.contains(&report.file), "{context}: {m}"),
        e => panic!("{context}: {e:?}"),
    }
    // If the damage is only found when the table is read, the database has been opened.
    let refused = disk.state().steps == steps;
    assert!(refused || disk.state().at_once == 0, "{context}: a refused opening wrote something");
    let check = disk.check().unwrap();
    assert!(!check.is_intact(), "{context}");
    let s = disk.open_salvage().unwrap();
    assert_eq!(dump(s.database()), dump(&model), "{context}");
    lost.verify(&disk, &s, &context);
    let bad: Vec<_> = check.tables.into_iter().filter(|t| t.state != TableState::Intact).collect();
    assert_eq!(bad, s.damaged(), "{context}: check and open disagree");
}

#[test]
fn any_damage_to_one_file_leaves_the_other_tables() {
    let (disk, model, reports) = sample(&mut Rng(5));
    for report in reports.values() {
        let good = disk.content(&report.file);
        for i in 0..good.len() {
            for mask in [1, 0xff] {
                let mut bad = good.clone();
                bad[i] ^= mask;
                one_bad_file(&disk, &model, report, Some(bad), &format!("byte {i} ^ {mask}"));
            }
            one_bad_file(&disk, &model, report, Some(good[..i].to_vec()), &format!("cut at {i}"));
        }
        one_bad_file(&disk, &model, report, Some([&good[..], &[0]].concat()), "extended");
        one_bad_file(&disk, &model, report, None, "missing");
    }
}

/// Every pair of tables, and all three, with a reopening after each operation.
#[test]
fn histories_with_damage_match_a_model() {
    for seed in 0..300 {
        let context = format!("seed {seed}");
        let mut r = Rng(seed);
        let (disk, mut model, mut lost) = damaged_start(&mut r, 1 + seed as usize % 3);
        for op in history(&mut r, &model, &lost, 16) {
            let mut s = disk.open_salvage().unwrap();
            op.run(&mut s).unwrap();
            op.model(&mut model);
            lost.after(&op);
            for s in [s, disk.open_salvage().unwrap()] {
                assert_eq!(content(s.database()), content(&model), "{context}: {op:?}");
                lost.verify(&disk, &s, &context);
            }
            assert_eq!(disk.open_all().is_ok(), lost.0.is_empty(), "{context}");
        }
        lost.heal(&disk, &mut model);
        assert_eq!(content(disk.open().unwrap().database()), content(&model), "{context}: healed");
    }
}

#[test]
fn a_damaged_table_can_only_be_replaced_or_dropped() {
    let mut r = Rng(8);
    let (disk, model, lost) = damaged_start(&mut r, 2);
    let mut s = disk.open_salvage().unwrap();
    let steps = disk.state().steps;
    let (name, t) = model.tables().next().unwrap();
    let intact = Change { table: name.into(), removed: vec![0..1], added: t.clone() };
    for (name, l) in &lost.0 {
        let one = l.content.clone();
        let none = Table::from_rows(one.schema().fields.clone(), &[]).unwrap();
        for result in [
            s.create_table(name, one.clone()),
            s.append(name, &one),
            s.append(name, &none),
            s.append_rows(name, &[]),
            s.replace_rows(name, &some_rows(&mut r, one.rows()), &none),
            s.commit(&[intact.clone(), Change { table: name.clone(), removed: vec![], added: one.clone() }]),
        ] {
            assert!(matches!(&result, Err(Error::Rejected(m)) if m.contains("damaged")), "{result:?}");
        }
    }
    assert_eq!(disk.state().steps, steps, "a rejected request wrote something");
    assert_eq!(dump(s.database()), dump(&model));
    lost.verify(&disk, &s, "rejected");
}

#[test]
fn a_checkpoint_moves_logged_rows_of_damaged_tables() {
    let (disk, mut model, reports) = sample(&mut Rng(9));
    let mut lost = Lost::default();
    damage(&disk, &mut model, &reports["a"], None, &mut lost);
    let mut s = disk.open_salvage().unwrap();
    let all = s.log_bytes();
    s.checkpoint().unwrap();
    assert_eq!(s.log_bytes(), 0);
    // Nothing is left to fold, so another one does nothing.
    let steps = disk.state().steps;
    s.checkpoint().unwrap();
    assert_eq!(disk.state().steps, steps);
    // The new log takes entries behind the moved ones.
    let t = batch(&mut Rng(1), s.database().table("b").unwrap(), 3);
    s.append("b", &t).unwrap();
    model.table_mut("b").unwrap().append(&t).unwrap();
    assert!(s.log_bytes() > 0 && s.log_bytes() < all);
    drop(s);
    let s = disk.open_salvage().unwrap();
    assert_eq!(s.recovery().replayed, 4, "three of a, one of b");
    assert!(s.recovery().sealed);
    lost.verify(&disk, &s, "after a checkpoint");
    drop(s);
    let healed = disk.fork();
    lost.heal(&healed, &mut model);
    assert_eq!(dump(healed.open().unwrap().database()), dump(&model));
    // Dropping the table gives its entries up, and a checkpoint removes them.
    let mut s = disk.open_salvage().unwrap();
    s.drop_table("a").unwrap();
    s.checkpoint().unwrap();
    drop(s);
    let s = disk.open().unwrap();
    assert_eq!((s.recovery().replayed, s.log_bytes()), (0, 0));
}

#[test]
fn an_unreadable_file_is_not_damage() {
    let (disk, mut model, reports) = sample(&mut Rng(10));
    let mut lost = Lost::default();
    damage(&disk, &mut model, &reports["b"], None, &mut lost);
    let file = reports["a"].file.clone();
    disk.state().denied = Some(file.clone());
    let steps = disk.state().steps;
    for result in [disk.open(), disk.open_salvage()] {
        assert!(matches!(result.err(), Some(Error::Io(m)) if m.contains(&file)));
    }
    assert_eq!(disk.state().steps, steps);
    let check = disk.check().unwrap();
    assert!(!check.is_intact());
    assert!(matches!(check.tables[0].state, TableState::Unreadable(_)));
    assert!(matches!(check.tables[1].state, TableState::Damaged(_)));
    assert_eq!(check.tables[2].state, TableState::Intact);
    disk.state().denied = None;
    let s = disk.open_salvage().unwrap();
    assert_eq!(dump(s.database()), dump(&model));
    lost.verify(&disk, &s, "readable again");
}

/// Salvaging does not extend to the files that say what there is.
#[test]
fn a_damaged_manifest_or_log_is_always_refused() {
    let (disk, _, lost) = damaged_start(&mut Rng(11), 1);
    for name in disk.files().into_iter().filter(|n| !n.starts_with("table-") && n != "MANIFEST.copy") {
        let good = disk.content(&name);
        let harmless = if name == "MANIFEST" { 0 } else { 20 };
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x10;
            let copy = disk.fork();
            copy.put(&name, Some(bad));
            let result = copy.check();
            if i >= good.len() - harmless {
                let log = result.unwrap().log.unwrap();
                assert!(!log.sealed && log.discarded_bytes > 0);
                lost.verify(&copy, &copy.open_salvage().unwrap(), "final seal");
                continue;
            }
            match copy.open_salvage().err() {
                Some(Error::Corrupt(_) | Error::Version(_)) => {}
                e => panic!("{name} byte {i}: {e:?}"),
            }
            if name == "MANIFEST" {
                assert!(result.is_err());
            } else {
                // The state of the tables is still reported.
                let check = result.unwrap();
                assert!(check.log.is_err() && !check.is_intact());
                assert_eq!(check.tables.len(), 3);
                assert_eq!(check.tables.iter().filter(|t| t.state != TableState::Intact).count(), 1);
            }
        }
    }
}

#[test]
fn a_check_reports_what_opening_would_do_and_does_not_do_it() {
    let empty = Sim::new(1);
    let check = empty.check().unwrap();
    assert!(check.is_intact() && check.manifest_copy && check.tables.is_empty());
    empty.put("letter.txt", Some(vec![1]));
    assert!(matches!(empty.check(), Err(Error::Corrupt(_))));

    let (disk, ..) = sample(&mut Rng(12));
    let log = disk.files().into_iter().find(|f| f.starts_with("log-")).unwrap();
    let mut torn = disk.content(&log);
    torn.truncate(torn.len() - 25);
    disk.put(&log, Some(torn.clone()));
    disk.put("table-99.dat", Some(vec![1]));
    let check = disk.check().unwrap();
    assert!(check.is_intact(), "an interruption is not damage");
    let found = check.log.unwrap();
    assert!(found.discarded_bytes > 0 && !found.sealed);
    assert_eq!(disk.content(&log), torn);
    assert!(disk.files().contains(&"table-99.dat".into()));
    assert_eq!(disk.open().unwrap().recovery(), found);
    assert!(!disk.files().contains(&"table-99.dat".into()));
}
