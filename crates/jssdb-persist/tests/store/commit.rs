//! Changes of several tables in one entry of the log.

use crate::data::{Rng, content, encoded, rows, special_tables};
use crate::sim::Sim;
use jssdb_persist::{Change, Error, Store, TableState};
use jssdb_jqir::Catalog;
use jssdb_storage::{Object, Table};
use jssdb_types::{DataType, Field, Key, Rules, Value, View};

fn ints(values: &[i64]) -> Table {
    let rows: Vec<_> = values.iter().map(|v| vec![Value::Int64(*v)]).collect();
    Table::from_rows(vec![Field::new("i", DataType::Int64, false)], &rows).unwrap()
}

fn change(table: &str, removed: Vec<std::ops::Range<usize>>, added: &[i64]) -> Change {
    Change { table: table.into(), removed, added: ints(added) }
}

/// Tables a to z with the rows 0, 1 and 2, in as many files.
fn tables(names: &[&str]) -> (Sim, Store) {
    let disk = Sim::new(1);
    let mut s = disk.open().unwrap();
    names.iter().for_each(|n| s.create_table(n, ints(&[0, 1, 2])).unwrap());
    (disk, s)
}

#[test]
fn a_commit_is_one_entry_that_is_there_or_not() {
    let (disk, mut s) = tables(&["a", "b"]);
    let before = content(s.database());
    let steps = disk.state().steps;
    s.commit(&[change("a", vec![0..1], &[7]), change("b", vec![], &[8, 9])]).unwrap();
    assert_eq!(disk.state().steps - steps, 3, "the entry, one sync and the end mark");
    let after = content(s.database());
    drop(s);
    let log = "log-1.wal";
    let whole = disk.content(log);
    let end = whole.len() - 20;
    for cut in 32..=end {
        let copy = disk.fork();
        copy.put(log, Some(whole[..cut].to_vec()));
        let s = copy.open().unwrap();
        assert_eq!(content(s.database()), if cut < end { &*before } else { &*after }, "cut at {cut}");
        assert_eq!(s.recovery().replayed, usize::from(cut == end));
    }
}

#[test]
fn a_rejected_commit_changes_no_table() {
    let (disk, mut s) = tables(&["a", "b"]);
    let (before, steps) = (content(s.database()), disk.state().steps);
    let good = change("a", vec![0..1], &[7]);
    let other = Table::from_rows(vec![Field::new("x", DataType::Bool, true)], &[]).unwrap();
    for bad in [
        change("nope", vec![], &[1]),
        change("b", vec![2..4], &[]),
        change("a", vec![], &[1]),
        Change { table: "b".into(), removed: vec![], added: other },
    ] {
        assert!(matches!(s.commit(&[good.clone(), bad]), Err(Error::Rejected(_))));
    }
    s.commit(&[]).unwrap();
    s.commit(&[change("a", vec![], &[]), change("b", vec![], &[])]).unwrap();
    assert_eq!((content(s.database()), disk.state().steps), (before, steps));
}

#[test]
fn a_commit_can_also_switch_tables() {
    let (disk, mut s) = tables(&["a", "b", "c", "d"]);
    s.commit(&[change("a", vec![0..1], &[7]), change("b", vec![], &[8])]).unwrap();
    // The entry above also has a part for b, whose new table must not get it.
    let switches = || vec![("b".to_string(), Some(ints(&[5]).into())), ("c".into(), None), ("new".into(), Some(ints(&[6]).into()))];
    s.commit_with(&[change("a", vec![0..2], &[9]), change("d", vec![], &[4])], switches()).unwrap();
    s.commit(&[change("a", vec![0..1], &[]), change("b", vec![], &[1]), change("new", vec![0..1], &[])]).unwrap();
    let want = content(s.database());
    let (before, steps) = (want.clone(), disk.state().steps);
    for (changes, switches) in [
        (vec![change("b", vec![], &[1])], switches()),
        (vec![change("a", vec![9..10], &[])], vec![("b".to_string(), None)]),
        (vec![change("a", vec![], &[1])], vec![("nope".to_string(), None)]),
        (vec![], vec![("b".to_string(), None), ("b".into(), None)]),
    ] {
        assert!(matches!(s.commit_with(&changes, switches), Err(Error::Rejected(_))));
    }
    assert_eq!((content(s.database()), disk.state().steps), (before, steps));
    drop(s);
    let s = disk.open().unwrap();
    assert_eq!((content(s.database()), s.recovery().replayed), (want, 3));
    let values = |t: &str| s.database().table(t).map(|t| (0..t.rows()).map(|r| t.columns()[0].get(r)).collect::<Vec<_>>());
    let ints = |v: &[i64]| Some(v.iter().map(|v| Value::Int64(*v)).collect::<Vec<_>>());
    assert_eq!([values("a"), values("b"), values("c"), values("new"), values("d")], [ints(&[9]), ints(&[5, 1]), None, ints(&[]), ints(&[0, 1, 2, 4])]);
}

#[test]
fn views_share_their_names_with_tables() {
    let (disk, mut s) = tables(&["a", "b"]);
    let view = |sql: &str| Some(Object::View(View { sql: sql.into(), columns: vec!["x".into()] }));
    let version = || disk.content("MANIFEST")[8];
    assert_eq!(version(), 2);
    // A view takes the place of a table whose rows are in the log, together with a change of another one.
    s.append("b", &ints(&[9])).unwrap();
    s.commit_with(&[change("a", vec![0..1], &[7])], vec![("b".into(), view("one")), ("v".into(), view("two"))]).unwrap();
    assert_eq!(version(), 3);
    let want = content(s.database());
    drop(s);
    let mut s = disk.open().unwrap();
    assert_eq!(content(s.database()), want);
    assert_eq!(s.database().view("b").map(|v| &*v.sql), Some("one"));
    assert_eq!(s.database().tables().map(|(n, _)| n).collect::<Vec<_>>(), ["a"]);
    for r in [s.create_table("v", ints(&[1])), s.append("v", &ints(&[1])), s.commit_with(&[change("v", vec![], &[1])], vec![])] {
        assert!(matches!(r, Err(Error::Rejected(_))), "{r:?}");
    }
    // A checkpoint keeps them, and without views the older format is back.
    s.append("a", &ints(&[8])).unwrap();
    s.checkpoint().unwrap();
    assert_eq!((s.database().views().count(), version()), (2, 3));
    s.drop_table("v").unwrap();
    s.replace_table("b", ints(&[1])).unwrap();
    assert_eq!((s.database().views().count(), version()), (0, 2));
    let want = content(s.database());
    drop(s);
    assert_eq!(content(disk.open().unwrap().database()), want);
}

/// Other rules and another name need no new file of the rows, also if some of them are still in the log.
#[test]
fn rules_and_names_change_without_the_rows() {
    let (disk, mut s) = tables(&["a", "b"]);
    let files = || disk.files().into_iter().filter(|n| n.starts_with("table-")).collect::<Vec<_>>();
    let before = files();
    s.append("a", &ints(&[3, 4])).unwrap();
    s.replace_rows("a", &[0..1, 3..4], &ints(&[5])).unwrap();
    let rules = Rules { keys: vec![Key { name: "k".into(), columns: vec!["i".into()], primary: true }], ..Rules::default() };
    let keyed = |t: &Table| t.clone().with_rules(rules.clone());
    // Together with a change of another table, then under another name, whose old place a third one takes.
    let t = keyed(s.database().table("a").unwrap());
    s.commit_with(&[change("b", vec![1..2], &[])], vec![("a".into(), Some(t.into()))]).unwrap();
    assert_eq!((files(), disk.content("MANIFEST")[8]), (before.clone(), 3));
    s.append("a", &ints(&[6])).unwrap();
    let (a, b) = (s.database().table("a").unwrap().clone(), s.database().table("b").unwrap().clone());
    s.commit_with(&[], vec![("a".into(), Some(b.into())), ("b".into(), None), ("c".into(), Some(a.into()))]).unwrap();
    assert_eq!(files(), before);
    s.append("c", &ints(&[7])).unwrap();
    s.append("a", &ints(&[8])).unwrap();
    let want = content(s.database());
    drop(s);
    let mut s = disk.open().unwrap();
    assert_eq!(content(s.database()), want);
    assert_eq!(s.database().table("c").unwrap().rules().map(|r| &**r), Some(&rules));
    assert_eq!((s.database().table("c").unwrap().rows(), s.database().table("a").unwrap().rows()), (6, 3));
    // While a checkpoint is open, which has the old rules in its new files.
    let mut open = s.begin_checkpoint().unwrap().unwrap();
    open.write().unwrap();
    let t = s.database().table("c").unwrap().clone().with_rules(Rules::default());
    s.commit_with(&[], vec![("c".into(), None), ("d".into(), Some(t.into()))]).unwrap();
    s.append("d", &ints(&[9])).unwrap();
    let want = content(s.database());
    s.finish_checkpoint(open).unwrap();
    assert_eq!(content(s.database()), want);
    s.checkpoint().unwrap();
    // Without rules the older format is back.
    assert_eq!((content(s.database()), disk.content("MANIFEST")[8]), (want.clone(), 2));
    drop(s);
    assert_eq!(content(disk.open().unwrap().database()), want);
}

#[test]
fn all_types_survive_in_a_group() {
    let (disk, r) = (Sim::new(1), &mut Rng(4));
    let mut s = disk.open().unwrap();
    let mut changes = Vec::new();
    for (name, t) in special_tables() {
        let fields = &t.schema().fields;
        let added = Table::from_rows(fields.clone(), &rows(r, fields, 5)).unwrap();
        let removed = if t.rows() > 3 { vec![1..3] } else { vec![] };
        changes.push(Change { table: name.into(), removed, added: encoded(&added) });
        s.create_table(name, t).unwrap();
    }
    s.commit(&changes).unwrap();
    let want = content(s.database());
    drop(s);
    assert_eq!(content(disk.open().unwrap().database()), want);
}

/// Parts of a group are moved one by one, and what is in the new files must not be applied again.
#[test]
fn a_checkpoint_splits_a_group_of_damaged_and_intact_tables() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let (disk, mut s) = tables(&names);
    let changes = |v| names.map(|n| change(n, vec![0..1], &[v]));
    s.commit(&changes(7)).unwrap();
    s.commit(&changes(8)).unwrap();
    let mut want = s.database().clone();
    drop(s);
    let files: Vec<_> = (3..=12).map(|i| format!("table-{i}.dat")).collect();
    let good: Vec<_> = files.iter().map(|f| disk.content(f)).collect();
    files.iter().for_each(|f| disk.put(f, None));

    let mut s = disk.open_salvage().unwrap();
    assert_eq!(s.damaged().len(), 10);
    assert!(s.damaged().iter().all(|d| matches!(d.state, TableState::Damaged(_)) && d.logged_rows == 2));
    assert!(s.log_bytes() > 0, "two tables can be folded");
    s.checkpoint().unwrap();
    assert_eq!(s.log_bytes(), 0);
    let steps = disk.state().steps;
    s.checkpoint().unwrap();
    assert_eq!(disk.state().steps, steps);
    s.commit(&[change("a", vec![0..1], &[9]), change("l", vec![], &[9])]).unwrap();
    drop(s);
    for (name, gone) in [("a", vec![0..1]), ("l", vec![])] {
        want.replace_rows(name, &gone, &ints(&[9])).unwrap();
    }
    let s = disk.open_salvage().unwrap();
    assert_eq!(s.recovery().replayed, 21);
    assert_eq!(s.recover_table("b", &[]).unwrap().table.rows(), 2);
    drop(s);
    files.iter().zip(good).for_each(|(f, g)| disk.put(f, Some(g)));
    assert_eq!(content(disk.open().unwrap().database()), content(&want));
}

/// Behind a lost entry of one table, a group still counts for the others.
#[test]
fn recovering_uses_the_parts_of_a_group_that_fit() {
    let (disk, mut s) = tables(&["a", "b"]);
    s.append("a", &ints(&[3])).unwrap();
    let lost = 32..32 + s.log_bytes() as usize;
    s.commit(&[change("a", vec![0..1], &[7]), change("b", vec![0..1], &[8])]).unwrap();
    drop(s);
    let mut log = disk.content("log-1.wal");
    log[lost.end - 1] ^= 1;
    disk.put("log-1.wal", Some(log));
    let new = Sim::new(2);
    let survey = Store::copy_remains_in(&disk, Box::new(new.clone())).unwrap();
    assert_eq!(survey.log.lost, [lost.start as u64..lost.end as u64]);
    assert_eq!(survey.log.unusable, [("a".to_string(), 1)]);
    let s = new.open().unwrap();
    let values = |t: &str| {
        let c = &s.database().table(t).unwrap().columns()[0];
        (0..c.len()).map(|r| c.get(r)).collect::<Vec<_>>()
    };
    assert_eq!(values("a"), [0, 1, 2].map(Value::Int64));
    assert_eq!(values("b"), [1, 2, 8].map(Value::Int64));
}
