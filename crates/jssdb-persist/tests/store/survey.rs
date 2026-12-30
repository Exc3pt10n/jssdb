//! Reading databases with a damaged manifest or log.

use crate::data::{Rng, dump, some_rows};
use crate::salvage::{batch, damaged_start};
use crate::sim::{Fault, Sim};
use jssdb_persist::{Error, Store, Survey, TableState};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};

const COPY: &str = "MANIFEST.copy";
const LOG: &str = "log-1.wal";

fn ints(values: &[i64]) -> Table {
    let rows: Vec<_> = values.iter().map(|v| vec![Value::Int64(*v)]).collect();
    Table::from_rows(vec![Field::new("i", DataType::Int64, false)], &rows).unwrap()
}

/// Copy what is left. The old files must stay as they are.
fn rescue(disk: &Sim) -> (Survey, Sim) {
    let new = Sim::new(3);
    let steps = disk.state().steps;
    let survey = Store::copy_remains_in(disk, Box::new(new.clone())).unwrap();
    assert_eq!(Store::survey_in(disk).unwrap(), survey);
    assert_eq!(disk.state().steps, steps, "the damaged database was written to");
    (survey, new)
}

fn values(disk: &Sim, table: &str) -> Vec<i64> {
    let s = disk.open().unwrap();
    let c = &s.database().table(table).unwrap().columns()[0];
    (0..c.len()).map(|r| if let Value::Int64(v) = c.get(r) { v } else { panic!() }).collect()
}

/// Table t with 0 in its file and 1 to 5 in five log entries, each with its bytes.
fn logged() -> (Sim, Vec<std::ops::Range<usize>>) {
    let disk = Sim::new(1);
    let mut s = disk.open().unwrap();
    s.create_table("t", ints(&[0])).unwrap();
    let mut at = 32;
    let mut entries = Vec::new();
    for v in 1..=5 {
        s.append("t", &ints(&[v])).unwrap();
        let end = 32 + s.log_bytes() as usize;
        entries.push(at..end);
        at = end;
    }
    assert_eq!(disk.content(LOG).len(), at + 20);
    (disk, entries)
}

#[test]
fn the_copy_replaces_a_damaged_manifest() {
    let (disk, model, lost) = damaged_start(&mut Rng(21), 1);
    // An intact manifest and log need no rescue, whatever the tables are like.
    let refused = Store::copy_remains_in(&disk, Box::new(Sim::new(1)));
    assert!(matches!(refused, Err(Error::Rejected(m)) if m.contains("nothing was copied")));
    assert!(!Store::survey_in(&disk).unwrap().is_damaged());

    let good = disk.content("MANIFEST");
    let flipped = (0..good.len()).map(|i| {
        let mut b = good.clone();
        b[i] ^= 0x10;
        Some(b)
    });
    let cut = (0..good.len()).step_by(7).map(|n| Some(good[..n].to_vec()));
    for bad in flipped.chain(cut).chain([None, Some(vec![0; good.len()])]) {
        let disk = disk.fork();
        disk.put("MANIFEST", bad);
        let steps = disk.state().steps;
        assert!(matches!(disk.open(), Err(Error::Corrupt(_) | Error::Version(_))));
        assert!(matches!(disk.open_salvage(), Err(Error::Corrupt(_) | Error::Version(_))));
        assert_eq!(disk.state().steps, steps, "a refused opening wrote something");
        let (survey, new) = rescue(&disk);
        assert!(survey.manifest.is_some() && survey.log.damage.is_none() && survey.unknown.is_empty());
        assert_eq!((survey.log.entries, &survey.log.lost[..], survey.log.sealed), (8, &[][..], true));
        assert!(new.open().is_err(), "the damaged table is still damaged");
        let s = new.open_salvage().unwrap();
        assert_eq!(dump(s.database()), dump(&model));
        lost.verify(&new, &s, "copied");
        assert_eq!(new.content("MANIFEST"), good);
    }

    // Without either, nothing can be done.
    disk.put("MANIFEST", None);
    disk.put(COPY, Some(good[..9].to_vec()));
    let e = Store::survey_in(&disk).unwrap_err();
    assert!(matches!(&e, Error::Corrupt(m) if m.contains("MANIFEST: the file") && m.contains(COPY)), "{e}");
}

#[test]
fn a_missing_or_old_copy_is_reported_and_renewed() {
    let (disk, _) = logged();
    let good = disk.content(COPY);
    assert!(disk.check().unwrap().manifest_copy);
    for bad in [None, Some(vec![]), Some(good[1..].to_vec())] {
        disk.put(COPY, bad.clone());
        let check = disk.check().unwrap();
        assert!(check.is_intact() && !check.manifest_copy);
        assert_eq!(disk.files().contains(&COPY.into()), bad.is_some(), "a check wrote the copy");
        // Not being able to write it does not matter for reading.
        let full = disk.fork();
        // Behind the two steps that opening always takes.
        full.fail_in(3, Fault::Once);
        full.open().unwrap();
        assert_ne!(full.files().contains(&COPY.into()).then(|| full.content(COPY)), Some(good.clone()));
        drop(disk.open().unwrap());
        assert_eq!(disk.content(COPY), good);
        let steps = disk.state().steps;
        drop(disk.open().unwrap());
        assert_eq!(disk.state().steps, steps + 2, "only what opening always does");
    }
}

/// An older version of JSSDB changed the database and left the copy as it was.
#[test]
fn an_outdated_copy_does_not_hide_newer_files() {
    let (disk, _) = logged();
    let old = disk.content(COPY);
    let mut s = disk.open().unwrap();
    s.create_table("new", ints(&[7])).unwrap();
    s.append("new", &ints(&[8])).unwrap();
    drop(s);
    disk.put(COPY, Some(old.clone()));
    disk.put("MANIFEST", None);
    let (survey, new) = rescue(&disk);
    assert_eq!(survey.unknown, ["table-3.dat"]);
    // The entry of the unknown table counts as lost.
    assert_eq!((survey.log.entries, survey.log.lost.len()), (5, 1));
    assert!(survey.log.damage.is_some());
    assert_eq!(values(&new, "t"), [0, 1, 2, 3, 4, 5]);

    // After a checkpoint, the files that the copy names are gone.
    let (disk, _) = logged();
    disk.open().unwrap().checkpoint().unwrap();
    disk.put(COPY, Some(old));
    disk.put("MANIFEST", None);
    let survey = Store::survey_in(&disk).unwrap();
    assert_eq!(survey.unknown, ["log-4.wal", "table-3.dat"]);
    assert!(matches!(survey.tables[0].state, TableState::Damaged(_)));
    assert!(survey.log.damage.unwrap().contains("missing"));
}

/// Every stretch of zeros costs the entries it touches and no others.
#[test]
fn entries_on_both_sides_of_the_damage_are_kept() {
    let (disk, entries) = logged();
    let good = disk.content(LOG);
    let seal = good.len() - 20;
    let mut refused = 0;
    for size in [1, 30, 100] {
        for from in 0..seal {
            let to = (from + size).min(good.len());
            let mut bad = good.clone();
            bad[from..to].iter_mut().for_each(|b| *b = !*b);
            let copy = disk.fork();
            copy.put(LOG, Some(bad));
            let hit = |r: &std::ops::Range<usize>| r.start < to && from < r.end;
            let mut want = vec![0];
            want.extend((1..=5).filter(|v| !hit(&entries[*v as usize - 1])));
            let context = format!("{from}..{to}");
            let opened = copy.fork().open();
            let survey = Store::survey_in(&copy).unwrap();
            assert_eq!(survey.log.damage.is_some(), opened.is_err(), "{context}");
            assert_eq!(survey.log.sealed, to <= seal, "{context}");
            assert_eq!(survey.log.entries, want.len() - 1, "{context}");
            assert_eq!(survey.tables[0].logged_rows, want.len() as u64 - 1, "{context}");
            // The lost bytes are exactly the entries that were hit.
            let bytes: u64 = survey.log.lost.iter().map(|r| r.end - r.start).sum();
            let end = if to > seal { good.len() - seal } else { 0 };
            let hit_bytes: usize = entries.iter().filter(|r| hit(r)).map(|r| r.len()).sum();
            assert_eq!(bytes as usize, hit_bytes + end, "{context}: {:?}", survey.log.lost);
            if opened.is_ok() {
                continue;
            }
            refused += 1;
            let (_, new) = rescue(&copy);
            assert_eq!(values(&new, "t"), want, "{context}");
            assert!(new.open().unwrap().recovery().sealed);
        }
    }
    assert!(refused > 500, "{refused}");
}

#[test]
fn a_log_that_is_gone_leaves_the_table_files() {
    let (disk, _) = logged();
    let good = disk.content(LOG);
    for bad in [None, Some(vec![]), Some(good[..20].to_vec()), Some(vec![0; good.len()])] {
        disk.put(LOG, bad);
        let (survey, new) = rescue(&disk);
        assert!(survey.log.damage.is_some() && survey.log.entries == 0 && !survey.log.sealed);
        assert_eq!(values(&new, "t"), [0]);
    }
    // A log of another database has nothing to say about this one's tables, but
    // its entries can only be told apart by their content.
    disk.put(LOG, Some(disk.content("MANIFEST")));
    assert_eq!(values(&rescue(&disk).1, "t"), [0]);
}

/// Bytes that look like entries, inside an entry.
#[test]
fn a_log_stored_as_text_is_not_read_as_entries() {
    let (_, entries) = logged();
    let disk = Sim::new(9);
    let mut s = disk.open().unwrap();
    let text = |t: String| {
        Table::from_rows(vec![Field::new("s", DataType::Utf8, false)], &[vec![Value::Utf8(t)]]).unwrap()
    };
    s.create_table("t", text("first".into())).unwrap();
    // Kind and length are valid here, only the checksum is not.
    let fake = "JFRM\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0JEND\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".repeat(50);
    s.append("t", &text(fake)).unwrap();
    s.append("t", &text("last".into())).unwrap();
    drop(s);
    let mut bad = disk.content(LOG);
    bad[..entries[0].start + 20].fill(0);
    disk.put(LOG, Some(bad));
    let (survey, new) = rescue(&disk);
    assert_eq!((survey.log.entries, survey.log.lost.len()), (1, 1));
    let s = new.open().unwrap();
    let t = s.database().table("t").unwrap();
    assert_eq!((t.rows(), t.columns()[0].get(1)), (2, Value::Utf8("last".into())));
}

#[test]
fn random_damage_never_yields_wrong_rows() {
    let mut rescued = 0;
    for seed in 0..3000 {
        let mut r = Rng(seed);
        let (disk, _) = logged();
        let mut s = disk.open().unwrap();
        s.create_table("u", ints(&[100])).unwrap();
        let u = batch(&mut r, s.database().table("u").unwrap(), 0);
        s.append("u", &u).unwrap();
        for v in 6..9 {
            s.append("t", &ints(&[v])).unwrap();
            s.append("u", &ints(&[100 + v])).unwrap();
        }
        drop(s);
        for name in ["MANIFEST", LOG] {
            let mut b = disk.content(name);
            for _ in 0..r.below(4) {
                let (at, n) = (r.below(b.len()), 1 + r.below(40));
                match r.below(4) {
                    0 => b.truncate(at.max(1)),
                    1 => drop(b.splice(at..at, vec![0x5a; n])),
                    2 => drop(b.drain(at..(at + n).min(b.len() - 1).max(at))),
                    _ => b.iter_mut().skip(at).take(n).for_each(|b| *b = r.next() as u8),
                }
            }
            disk.put(name, Some(b));
        }
        if !Store::survey_in(&disk).unwrap().is_damaged() {
            continue;
        }
        rescued += 1;
        let (_, new) = rescue(&disk);
        for (table, first) in [("t", 0), ("u", 100)] {
            let got = values(&new, table);
            assert_eq!(got[0], first, "seed {seed}");
            assert!(got.is_sorted_by(|a, b| a < b), "seed {seed}: {got:?}");
            assert!(got.iter().all(|v| (first..first + 9).contains(v)), "seed {seed}: {got:?}");
        }
    }
    assert!(rescued > 1500, "{rescued}");
}

#[test]
fn an_unreadable_file_is_not_given_up() {
    let (disk, _) = logged();
    for (denied, damaged) in [("MANIFEST", LOG), (LOG, "MANIFEST"), ("table-2.dat", "MANIFEST"), (COPY, "MANIFEST")] {
        let disk = disk.fork();
        disk.put(damaged, None);
        disk.state().denied = Some(denied.into());
        let new = Sim::new(1);
        let result = Store::copy_remains_in(&disk, Box::new(new.clone()));
        assert!(matches!(&result, Err(Error::Io(m)) if m.contains(denied)), "{denied}: {result:?}");
        assert!(new.files().is_empty(), "{denied}");
    }
}

/// A new directory is either complete or refused.
#[test]
fn an_interrupted_copy_is_not_taken_for_a_database() {
    let (disk, _) = logged();
    disk.put("MANIFEST", None);
    let mut complete = 0;
    for at in 1..100 {
        for (fault, power) in [(Fault::Crash, true), (Fault::Crash, false), (Fault::Once, false)] {
            let new = Sim::new(at as u64);
            new.fail_in(at, fault);
            let result = Store::copy_remains_in(&disk, Box::new(new.clone()));
            if power { new.lose_power() } else { new.restart_process() }
            if result.is_ok() {
                complete += 1;
            } else if new.files().is_empty() || new.files().iter().all(|f| f == LOG || f == "MANIFEST.tmp") {
                // As empty as a directory in which a first start was interrupted.
                continue;
            } else if new.open().is_err() {
                assert!(!new.files().contains(&"MANIFEST".into()));
                continue;
            }
            assert_eq!(values(&new, "t"), [0, 1, 2, 3, 4, 5], "step {at}");
        }
    }
    assert!(complete > 200);
}

#[test]
fn the_target_must_be_empty_and_the_source_a_database() {
    let (disk, _) = logged();
    disk.put("MANIFEST", None);
    let used = Sim::new(1);
    used.put("letter.txt", Some(vec![1]));
    let e = Store::copy_remains_in(&disk, Box::new(used.clone())).unwrap_err();
    assert!(matches!(e, Error::Rejected(m) if m.contains("letter.txt")));
    assert_eq!(used.files(), ["letter.txt"]);
    assert!(matches!(Store::survey_in(&Sim::new(1)), Err(Error::Rejected(_))));
    assert!(matches!(Store::survey_in(&used), Err(Error::Corrupt(_))));

    let dir = std::env::temp_dir().join(format!("jssdb-survey-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let (old, new) = (dir.join("old"), dir.join("new"));
    let mut s = Store::open(&old).unwrap();
    s.create_table("t", ints(&[1, 2])).unwrap();
    s.append("t", &ints(&[3])).unwrap();
    assert_eq!(Store::survey(&old), Err(Error::Locked));
    let want: String = dump(s.database());
    drop(s);
    std::fs::write(old.join("MANIFEST"), "").unwrap();
    assert!(Store::copy_remains(&old, &old).is_err());
    let survey = Store::copy_remains(&old, &new).unwrap();
    assert_eq!(survey, Store::survey(&old).unwrap());
    assert_eq!(dump(Store::open(&new).unwrap().database()), want);
    assert!(Store::copy_remains(&old, &new).is_err(), "the new directory is in use now");
    assert_ne!(want, dump(&Database::default()));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Entries that name rows by position are only used if no earlier one of their table is lost.
#[test]
fn changes_behind_a_lost_entry_are_reported_and_not_applied() {
    let mut unusable = 0;
    for seed in 0..400 {
        let r = &mut Rng(seed);
        let disk = Sim::new(seed);
        let mut s = disk.open().unwrap();
        for name in ["t", "u"] {
            s.create_table(name, ints(&[0, 1, 2, 3, 4])).unwrap();
        }
        // What each entry did, and where it is.
        let (mut done, mut at, mut fresh) = (Vec::new(), 32, 5);
        for _ in 0..8 {
            let name = r.pick(&["t", "u"]);
            let gone = if r.below(3) == 0 { vec![] } else { some_rows(r, s.database().table(name).unwrap().rows()) };
            let new: Vec<i64> = (fresh..fresh + 1 + r.below(3) as i64).collect();
            fresh += new.len() as i64;
            s.replace_rows(name, &gone, &ints(&new)).unwrap();
            let end = 32 + s.log_bytes() as usize;
            done.push((name, gone, new, at..end));
            at = end;
        }
        drop(s);
        let mut bad = disk.content(LOG);
        let hit: Vec<bool> = done.iter().map(|_| r.below(4) == 0).collect();
        for ((.., bytes), _) in done.iter().zip(&hit).filter(|(_, hit)| **hit) {
            let at = bytes.start + r.below(bytes.len());
            bad[at] ^= 1 << r.below(8);
        }
        disk.put(LOG, Some(bad));
        // An unfinished entry at the end is no damage. Without the manifest there is a copy to make.
        disk.put("MANIFEST", None);
        let (survey, new) = rescue(&disk);
        let mut want_unusable = Vec::new();
        for name in ["t", "u"] {
            let (mut want, mut complete, mut skipped) = (vec![0, 1, 2, 3, 4], true, 0);
            for ((_, gone, new, _), hit) in done.iter().zip(&hit).filter(|((n, ..), _)| *n == name) {
                if *hit || !gone.is_empty() && !complete {
                    skipped += u64::from(!hit);
                    complete = false;
                    continue;
                }
                let mut i = 0..;
                want.retain(|_| {
                    let i = i.next().unwrap();
                    !gone.iter().any(|g| g.contains(&i))
                });
                want.extend(new);
            }
            assert_eq!(values(&new, name), want, "seed {seed}");
            let t = survey.tables.iter().find(|t| t.table == name).unwrap();
            assert_eq!(t.rows + t.logged_rows - t.removed_rows, want.len() as u64, "seed {seed}");
            if skipped > 0 {
                want_unusable.push((name.to_string(), skipped));
            }
            unusable += skipped;
        }
        assert_eq!(survey.log.unusable, want_unusable, "seed {seed}");
        // What was copied is a sound log, which can go on.
        let mut s = new.open().unwrap();
        s.replace_rows("t", std::slice::from_ref(&(0..1)), &ints(&[99])).unwrap();
        let want = dump(s.database());
        drop(s);
        assert_eq!(dump(new.open().unwrap().database()), want);
    }
    assert!(unusable > 100, "{unusable}");
}
