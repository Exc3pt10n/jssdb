//! Damaged and hostile files: an error or the original content, never a panic,
//! wrong data, or memory use out of proportion to the files.

use crate::data::{Rng, check_derived, dump, encoded, noise, rows, special_tables, table};
use crate::sim::Sim;
use jssdb_persist::{Change, Error, crc32c};
use jssdb_storage::{Column, Object, Table};
use jssdb_types::{Check, DataType, Field, Foreign, Key, Rules, Schema, Value, View};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Records the largest single allocation of the whole test process.
struct Watch;
static LARGEST: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to `System` unchanged.
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        LARGEST.fetch_max(l.size(), Ordering::Relaxed);
        // SAFETY: the caller's guarantees are passed on.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        // SAFETY: the caller's guarantees are passed on.
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static WATCH: Watch = Watch;

/// Table files in both representations and a log with appends to live,
/// replaced and dropped tables. Also the content after each logged append.
fn sample() -> (Sim, Vec<String>) {
    let disk = Sim::new(7);
    let mut r = Rng(7);
    let mut s = disk.open().unwrap();
    for (name, t) in special_tables() {
        s.create_table(name, t).unwrap();
    }
    s.create_table("gone", table(&mut r, 9)).unwrap();
    let view = |sql: &str, columns: &[&str]| Some(Object::View(View { sql: sql.into(), columns: columns.iter().map(|c| c.to_string()).collect() }));
    s.commit_with(&[], vec![("view".into(), view("SELECT 1 FROM full", &[])), ("other view".into(), view("SELECT * FROM view", &["ä", "b"]))]).unwrap();
    let fields: Vec<_> = s.database().table("full").unwrap().schema().fields.iter().map(|f| f.name.clone()).collect();
    let key = |name: &str, n: usize, primary| Key { name: name.into(), columns: fields[..n].to_vec(), primary };
    let rules = Rules {
        defaults: vec![("f64".into(), Value::Float64(-0.0)), ("utf8".into(), Value::Utf8("ä".into()))],
        checks: vec![Check { name: "check".into(), sql: "x > 'ü'".into() }],
        keys: vec![key("one", 1, true), key("two", 2, false)],
        foreign: vec![Foreign { name: "foreign".into(), columns: fields[..1].to_vec(), table: "mixed".into(), to: fields[1..2].to_vec() }],
    };
    let t = s.database().table("full").unwrap().clone().with_rules(rules);
    s.commit_with(&[], vec![("full".into(), Some(t.into()))]).unwrap();
    for name in ["mixed", "gone", "mixed encoded", "full encoded", "empty", "mixed"] {
        let fields = s.database().table(name).unwrap().schema().fields.clone();
        let batch = Table::from_rows(fields.clone(), &rows(&mut r, &fields, 5)).unwrap();
        s.append(name, &encoded(&batch)).unwrap();
    }
    for name in ["gone", "mixed", "full encoded", "mixed"] {
        let t = s.database().table(name).unwrap();
        let new = Table::from_rows(t.schema().fields.clone(), &rows(&mut r, &t.schema().fields, 2)).unwrap();
        let gone = [0..1, 3..5, 40..60];
        s.replace_rows(name, &gone[..if t.rows() < 60 { 2 } else { 3 }], &new).unwrap();
    }
    s.drop_table("gone").unwrap();
    let last = dump(s.database());
    drop(s);
    // The content after each prefix of the log, found by cutting it.
    let log = log_name(&disk);
    let bytes = disk.content(&log);
    let mut states: Vec<String> = Vec::new();
    for n in 0..bytes.len() {
        let cut = disk.fork();
        cut.put(&log, Some(bytes[..n].to_vec()));
        if let Ok(s) = cut.open() {
            assert!(!s.recovery().sealed);
            let d = dump(s.database());
            if states.last() != Some(&d) {
                states.push(d);
            }
        }
    }
    assert_eq!(states.len(), 9, "eight entries of live tables");
    assert_eq!(states.last(), Some(&last));
    (disk, states)
}

/// The files that opening relies on.
fn needed(disk: &Sim) -> Vec<String> {
    disk.files().into_iter().filter(|f| f != "MANIFEST.copy").collect()
}

fn log_name(disk: &Sim) -> String {
    disk.files().into_iter().find(|f| f.starts_with("log-")).unwrap()
}

/// Open a copy with one file changed. True if it opened, with unchanged content.
fn survives(disk: &Sim, name: &str, content: Option<Vec<u8>>, want: &str, what: &str) -> bool {
    let copy = disk.fork();
    copy.put(name, content);
    match copy.open_all() {
        Ok(s) => {
            assert_eq!(dump(s.database()), want, "{name}: {what}");
            true
        }
        Err(Error::Corrupt(_) | Error::Version(_)) => false,
        Err(e) => panic!("{name}: {what}: {e}"),
    }
}

#[test]
fn flipped_bytes() {
    let (disk, states) = sample();
    let want = states.last().unwrap();
    let log = log_name(&disk);
    let mut opened = 0;
    for (name, at_once) in needed(&disk).into_iter().flat_map(|n| [(n.clone(), 0), (n, u64::MAX)]) {
        disk.state().at_once = at_once;
        let good = disk.content(&name);
        for i in 0..good.len() {
            for mask in [1, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[i] ^= mask;
                if survives(&disk, &name, Some(bad), want, &format!("byte {i} ^ {mask}")) {
                    assert!(name == log && i >= good.len() - 20, "{name} byte {i}");
                    opened += 1;
                }
            }
        }
    }
    assert_eq!(opened, 120, "only damage to the final seal is harmless");
}

#[test]
fn cut_extended_blanked_and_swapped_files() {
    let (disk, states) = sample();
    let want = states.last().unwrap();
    let log = log_name(&disk);
    let files = needed(&disk);
    for name in &files {
        let good = disk.content(name);
        for n in 0..good.len() {
            let mut blank = good.clone();
            let end = good.len().min(n + 64);
            blank[n..end].fill(0);
            if *name == log {
                // A cut log looks like an interrupted append. It may lose
                // entries from the end, which `sealed` reports.
                for bad in [good[..n].to_vec(), blank] {
                    let copy = disk.fork();
                    copy.put(name, Some(bad));
                    if let Ok(s) = copy.open() {
                        let content = dump(s.database());
                        assert!(states.contains(&content), "log cut at {n}");
                        assert!(content == *want || !s.recovery().sealed);
                    }
                }
                continue;
            }
            assert!(!survives(&disk, name, Some(good[..n].to_vec()), want, &format!("cut at {n}")));
            survives(&disk, name, Some(blank), want, &format!("zeros at {n}"));
        }
        for extra in [vec![0], vec![0; 600], vec![0x5a; 30], good.clone()] {
            if extra.is_empty() {
                // The file of a table without rows.
                continue;
            }
            let longer = [good.clone(), extra].concat();
            let ok = survives(&disk, name, Some(longer), want, "extended");
            assert_eq!(ok, *name == log, "{name} extended");
        }
        assert!(!survives(&disk, name, None, want, "removed"));
        for other in files.iter().filter(|o| disk.content(o) != good) {
            assert!(!survives(&disk, name, Some(disk.content(other)), want, "swapped"));
        }
    }
}

#[test]
fn damage_before_intact_log_entries_is_an_error() {
    let (disk, _) = sample();
    let log = log_name(&disk);
    let good = disk.content(&log);
    for n in 32..good.len() - 20 {
        let mut bad = good.clone();
        let end = (n + 100).min(good.len() - 20);
        bad[n..end].fill(0);
        let copy = disk.fork();
        copy.put(&log, Some(bad));
        assert!(matches!(copy.open(), Err(Error::Corrupt(_))), "zeros at {n}");
    }
}

#[test]
fn damage_in_any_block_of_a_large_file() {
    const BLOCK: usize = 1 << 20;
    let disk = Sim::new(1);
    let ints = Column::from_values(DataType::Int64, (0..300_000).map(|i| Value::Int64(noise(i)))).unwrap();
    let schema = Schema::new(vec![Field::new("i", DataType::Int64, false)]);
    disk.state().at_once = 0;
    let mut s = disk.open().unwrap();
    s.create_table("t", Table::new(schema, vec![ints]).unwrap()).unwrap();
    let want = dump(s.database());
    drop(s);
    assert_eq!(dump(disk.open().unwrap().database()), want);
    let good = disk.content("table-2.dat");
    assert!(good.len() > 2_400_000, "{}", good.len());
    for i in [0, BLOCK - 1, BLOCK, 2 * BLOCK - 1, 2 * BLOCK, good.len() - 1] {
        let mut bad = good.clone();
        bad[i] ^= 4;
        assert!(!survives(&disk, "table-2.dat", Some(bad), &want, "flipped"));
    }
    let swapped = [&good[BLOCK..2 * BLOCK], &good[..BLOCK], &good[2 * BLOCK..]].concat();
    assert!(!survives(&disk, "table-2.dat", Some(swapped), &want, "swapped blocks"));
}

fn sign(bytes: &mut [u8]) {
    let n = bytes.len() - 4;
    let crc = crc32c(&bytes[..n]);
    bytes[n..].copy_from_slice(&crc.to_le_bytes());
}

fn mutate(r: &mut Rng, b: &mut [u8]) {
    for _ in 0..1 + r.below(2) {
        let at = r.below(b.len());
        let word = [u64::MAX, 1 << 40, 1 << 61, r.next() >> r.below(64), 0, 1, 65][r.below(7)];
        if r.below(3) == 0 && at + 8 <= b.len() {
            b[at..at + 8].copy_from_slice(&word.to_le_bytes());
        } else {
            b[at] = [word as u8, b[at] ^ 1 << r.below(8), b[at].wrapping_add(1)][r.below(3)];
        }
    }
}

/// Changes with matching checksums reach the checks behind them.
#[test]
fn hostile_files_with_valid_checksums() {
    let (disk, _) = sample();
    let files = disk.files();
    let manifest = disk.content("MANIFEST");
    // The same tables with a log that begins with an entry that removes rows.
    let changed = disk.fork();
    let mut s = changed.open().unwrap();
    s.checkpoint().unwrap();
    let t = s.database().table("mixed").unwrap().select(&[0..2, 9..10]).unwrap();
    s.replace_rows("mixed", &[1..2, 5..90, 97..98], &t).unwrap();
    drop(s);
    // And one that begins with a group.
    let grouped = disk.fork();
    let mut s = grouped.open().unwrap();
    s.checkpoint().unwrap();
    let change = |(name, removed): (&str, _)| {
        let added = s.database().table(name).unwrap().select(&[0..2, 9..10]).unwrap();
        Change { table: name.into(), removed, added }
    };
    let changes = [("mixed", vec![1..2, 5..90]), ("full", vec![]), ("full encoded", vec![0..1])].map(change);
    s.commit(&changes).unwrap();
    drop(s);
    let mut r = Rng(99);
    let (mut opened, mut refused) = ([0; 3], [0; 3]);
    for i in 0..60_000 {
        let kind = i % 3;
        let disk = if kind == 2 { [&disk, &changed, &grouped][i / 3 % 3] } else { &disk };
        let copy = disk.fork();
        if kind == 0 {
            let mut m = manifest.clone();
            let n = m.len() - 4;
            mutate(&mut r, &mut m[12..n]);
            sign(&mut m);
            copy.put("MANIFEST", Some(m));
        } else if kind == 1 {
            let name = &files[r.below(files.len())];
            let mut b = disk.content(name);
            if !name.starts_with("table-") || b.is_empty() {
                continue;
            }
            let old = crc32c(&b).to_le_bytes();
            mutate(&mut r, &mut b);
            let mut m = manifest.clone();
            let at = m.windows(4).position(|w| w == old).unwrap();
            m[at..at + 4].copy_from_slice(&crc32c(&b).to_le_bytes());
            sign(&mut m);
            copy.put(name, Some(b));
            copy.put("MANIFEST", Some(m));
        } else {
            // One frame with a changed payload, then no seal.
            let log = log_name(disk);
            let mut b = disk.content(&log);
            let len = u64::from_le_bytes(b[36..44].try_into().unwrap()) as usize;
            b.truncate(52 + len);
            mutate(&mut r, &mut b[52..]);
            let crc = crc32c(&b[52..]);
            b[44..48].copy_from_slice(&crc.to_le_bytes());
            let head = [&b[32..48], &b[20..28], &32u64.to_le_bytes()].concat();
            b[48..52].copy_from_slice(&crc32c(&head).to_le_bytes());
            copy.put(&log, Some(b));
        }
        copy.state().at_once = if i % 2 == 0 { 0 } else { u64::MAX };
        match copy.open_all() {
            Ok(s) => {
                check_derived(s.database());
                opened[kind] += 1;
            }
            Err(Error::Corrupt(_)) => {
                refused[kind] += 1;
                // The same without the table files, whose sizes then limit nothing.
                files.iter().filter(|f| f.starts_with("table-")).for_each(|f| copy.put(f, None));
                let Ok(s) = copy.open_salvage() else { continue };
                for d in s.damaged() {
                    let _ = s.recover_table(&d.table, &[]);
                }
            }
            Err(e) => panic!("{e}"),
        }
    }
    println!("opened {opened:?}, refused {refused:?}");
    assert!(opened.iter().chain(&refused).all(|n| *n > 500), "{opened:?} {refused:?}");
    let largest = LARGEST.load(Ordering::Relaxed);
    assert!(largest < 64 << 20, "an allocation of {largest} bytes");
}

#[test]
fn other_versions_and_foreign_directories_are_refused() {
    let (disk, _) = sample();
    for (name, version) in [("MANIFEST".to_string(), 4), (log_name(&disk), 2)] {
        let mut b = disk.content(&name);
        b[8] = version;
        let copy = disk.fork();
        copy.put(&name, Some(b));
        assert_eq!(copy.open().err(), Some(Error::Version(version.into())));
    }
    let foreign = Sim::new(1);
    foreign.put("letter.txt", Some(vec![1]));
    assert!(matches!(foreign.open(), Err(Error::Corrupt(_))));
    assert_eq!(foreign.files(), ["letter.txt"]);
}

#[test]
fn checksum_is_crc32c() {
    assert_eq!(crc32c(b"123456789"), 0xe306_9283);
    assert_eq!(crc32c(&[0; 32]), 0x8a91_36aa);
}
