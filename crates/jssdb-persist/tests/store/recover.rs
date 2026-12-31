//! Recovering the intact rows of damaged tables from a store.
// Lists of lost ranges often have one element.
#![allow(clippy::single_range_in_vec_init)]

use crate::data::{Op, Rng, dump, noise, op, rows, some_rows, table};
use crate::salvage::batch;
use crate::sim::Sim;
use jssdb_persist::{Error, Store, crc32c};
use jssdb_storage::{Column, Database, Table};
use jssdb_types::{DataType, Field, Schema, Value};
use std::ops::Range;

const BLOCK: usize = 1 << 20;

/// With text in plain form, since appending to a small dictionary may turn it into that.
fn content(t: &Table) -> String {
    let plain = t.columns().iter().map(|c| c.dictionary_decode().unwrap_or_else(|| c.clone()));
    let mut db = Database::default();
    db.insert("t", Table::new(t.schema().clone(), plain.collect()).unwrap());
    dump(&db)
}

/// The rows of `t` that are not in `lost`.
fn without(t: &Table, lost: &[Range<u64>]) -> Table {
    let kept = |r: &usize| !lost.iter().any(|l| l.contains(&(*r as u64)));
    let values = |c: &Column| (0..t.rows()).filter(kept).map(|r| c.get(r)).collect::<Vec<_>>();
    let columns = t.columns().iter().map(|c| Column::from_values(c.data_type(), values(c)).unwrap());
    Table::new(t.schema().clone(), columns.collect()).unwrap()
}

/// 200,000 rows, which is 4 pieces, in blocks 0 and 1 (`i`), 1 to 4 (`s`) and 4 (`d`), and 3 in the log.
/// The values do not compress.
fn large() -> (Sim, Table) {
    let disk = Sim::new(3);
    let n = 200_000;
    let ints = Column::from_values(DataType::Int64, (0..n).map(|r| Value::Int64(noise(r)))).unwrap();
    let text = |r: i64| if r % 10 == 0 { Value::Null } else { Value::Utf8(format!("{:016x}", noise(r))) };
    let few = |r: i64| text(r % 1000);
    let texts = Column::from_values(DataType::Utf8, (0..n).map(text)).unwrap();
    let coded = Column::from_values(DataType::Utf8, (0..n).map(few)).unwrap().dictionary_encode(usize::MAX).unwrap();
    let field = |n: &str, ty| Field::new(n, ty, ty == DataType::Utf8);
    let schema = Schema::new(vec![field("i", DataType::Int64), field("s", DataType::Utf8), field("d", DataType::Utf8)]);
    let mut s = disk.open().unwrap();
    s.create_table("t", Table::new(schema, vec![ints, texts, coded]).unwrap()).unwrap();
    s.create_table("other", batch(&mut Rng(1), &table(&mut Rng(1), 1), 5)).unwrap();
    let logged: Vec<_> = (0..3).map(|r| vec![Value::Int64(-r), Value::Null, text(r + 1)]).collect();
    s.append_rows("t", &logged).unwrap();
    let whole = s.database().table("t").unwrap().clone();
    drop(s);
    assert_eq!(disk.content("table-2.dat").len().div_ceil(BLOCK), 5);
    (disk, whole)
}

/// A copy with some blocks of the large table broken.
fn broken(disk: &Sim, blocks: &[usize]) -> (Sim, Store) {
    let disk = disk.fork();
    let mut bad = disk.content("table-2.dat");
    blocks.iter().for_each(|b| bad[b * BLOCK + 77] ^= 1);
    disk.put("table-2.dat", Some(bad));
    let s = disk.open_salvage().unwrap();
    assert_eq!(s.damaged().len(), 1);
    (disk, s)
}

#[test]
fn only_rows_in_broken_blocks_are_lost() {
    let (disk, whole) = large();
    // A piece takes a bit more than half a block, so the first two need block 0.
    let ints = (BLOCK / 8) as u64;
    let (_, s) = broken(&disk, &[0]);
    let got = s.recover_table("t", &[]).unwrap();
    assert_eq!(got.lost, [0..ints]);
    let lost: Vec<_> = got.columns.iter().map(|(f, l)| (&*f.name, l.clone())).collect();
    assert_eq!(lost, [("i", vec![0..ints]), ("s", vec![]), ("d", vec![])]);
    assert_eq!(content(&got.table), content(&without(&whole, &got.lost)));

    for blocks in [&[1][..], &[2], &[3], &[4], &[0, 2], &[1, 3], &[0, 1, 2, 3, 4]] {
        let (disk, s) = broken(&disk, blocks);
        let steps = disk.state().steps;
        let got = s.recover_table("t", &[]).unwrap();
        assert!(got.lost_rows() > 0 && got.table.rows() >= 3, "{blocks:?}");
        assert_eq!(got.table.rows() as u64 + got.lost_rows(), whole.rows() as u64);
        assert_eq!(content(&got.table), content(&without(&whole, &got.lost)), "{blocks:?}");
        assert_eq!(disk.state().steps, steps, "recovering wrote something");
    }

    // Leaving out the broken column saves every row.
    let (_, s) = broken(&disk, &[0]);
    let got = s.recover_table("t", &["i"]).unwrap();
    assert!(got.lost.is_empty() && got.columns[0].1 == [0..ints]);
    assert_eq!(got.table.rows(), whole.rows());
    let names: Vec<_> = got.table.schema().fields.iter().map(|f| &*f.name).collect();
    assert_eq!(names, ["s", "d"]);
}

#[test]
fn cut_extended_and_missing_files() {
    let (disk, whole) = large();
    let good = disk.content("table-2.dat");
    let recover = |file: Option<Vec<u8>>| {
        let copy = disk.fork();
        copy.put("table-2.dat", file);
        let got = copy.open_salvage().unwrap().recover_table("t", &[]).unwrap();
        assert_eq!(content(&got.table), content(&without(&whole, &got.lost)));
        got
    };
    assert_eq!(recover(Some([&good[..], &[0; 9]].concat())).lost, []);
    // Then the last block is broken, which has all of `d` and some pieces of `s`.
    let cut = recover(Some(good[..good.len() - 1].to_vec()));
    assert_eq!((cut.table.rows(), &cut.lost), (3, &vec![0..200_000]));
    assert_eq!(cut.columns.iter().map(|c| c.1.clone()).collect::<Vec<_>>(), [vec![], vec![131_072..200_000], vec![0..200_000]]);
    for empty in [recover(None), recover(Some(vec![]))] {
        assert_eq!((empty.lost, empty.table.rows()), (vec![0..200_000], 3));
    }
}

#[test]
fn recovered_rows_are_stored_beside_or_instead_of_the_damaged_table() {
    let (disk, whole) = large();
    let (disk, mut s) = broken(&disk, &[0]);
    let bad = disk.content("table-2.dat");
    let got = s.recover_table("t", &[]).unwrap();
    s.create_table("rest", got.table.clone()).unwrap();
    // The table stays recoverable, also after a checkpoint has moved its logged rows.
    s.append("rest", &batch(&mut Rng(2), &got.table, 1)).unwrap();
    s.checkpoint().unwrap();
    drop(s);
    let mut s = disk.open_salvage().unwrap();
    assert_eq!(disk.content("table-2.dat"), bad);
    assert_eq!(s.database().table("rest").unwrap().rows(), got.table.rows() + 1);
    assert_eq!(content(&s.recover_table("t", &[]).unwrap().table), content(&got.table));

    s.replace_table("t", got.table.clone()).unwrap();
    assert!(matches!(s.recover_table("t", &[]), Err(Error::Rejected(m)) if m.contains("not damaged")));
    drop(s);
    assert!(!disk.files().contains(&"table-2.dat".into()));
    let s = disk.open().unwrap();
    assert_eq!(content(s.database().table("t").unwrap()), content(&without(&whole, &got.lost)));
}

#[test]
fn invalid_requests_and_unreadable_files() {
    let (disk, _) = large();
    let (disk, s) = broken(&disk, &[0]);
    for (name, without, message) in [
        ("other", &[][..], "not damaged"), ("nope", &[], "no table"), ("t", &["x"], "no column 'x'"),
        ("t", &["d", "i", "s"], "no column is left"),
    ] {
        let e = s.recover_table(name, without).unwrap_err();
        assert!(matches!(&e, Error::Rejected(m) if m.contains(message)), "{e}");
    }
    // Not the same as a missing file: nothing may be taken for lost.
    disk.state().denied = Some("table-2.dat".into());
    assert!(matches!(s.recover_table("t", &[]), Err(Error::Io(m)) if m.contains("table-2.dat")));
}

/// Small files of one block: all of it is lost, or, if the checksum was made to
/// match, whatever breaks no rule comes back as a valid table.
#[test]
fn hostile_files_yield_valid_tables() {
    let (mut damaged, mut kept) = (0, 0);
    for seed in 0..6000 {
        let mut r = Rng(seed);
        let disk = Sim::new(seed);
        let mut s = disk.open().unwrap();
        let shape = table(&mut r, 9);
        let fields = shape.schema().fields.clone();
        s.create_table("t", shape).unwrap();
        s.append_rows("t", &rows(&mut r, &fields, 2)).unwrap();
        drop(s);
        let mut bytes = disk.content("table-2.dat");
        if bytes.is_empty() {
            continue;
        }
        let old = crc32c(&bytes).to_le_bytes();
        for _ in 0..1 + r.below(3) {
            let at = r.below(bytes.len());
            bytes[at] = [0, 1, 0xff, bytes[at] ^ 1 << r.below(8), bytes[at].wrapping_add(1)][r.below(5)];
        }
        let mut m = disk.content("MANIFEST");
        let (at, end) = (m.windows(4).position(|w| w == old).unwrap(), m.len() - 4);
        m[at..at + 4].copy_from_slice(&crc32c(&bytes).to_le_bytes());
        let sum = crc32c(&m[..end]).to_le_bytes();
        m[end..].copy_from_slice(&sum);
        disk.put("table-2.dat", Some(bytes));
        disk.put("MANIFEST", Some(m));
        let s = disk.open_salvage().unwrap();
        if s.damaged().is_empty() {
            continue;
        }
        damaged += 1;
        match s.recover_table("t", &[]) {
            Ok(got) => {
                assert_eq!(got.table.rows() as u64 + got.lost_rows(), s.damaged()[0].rows + 2, "seed {seed}");
                kept += usize::from(got.table.rows() > 2);
                let mut db = Database::default();
                db.insert("t", got.table);
                crate::data::check_derived(&db);
            }
            Err(Error::Corrupt(m)) => assert!(m.contains("dictionary"), "seed {seed}: {m}"),
            Err(e) => panic!("seed {seed}: {e}"),
        }
    }
    println!("{damaged} damaged, {kept} with rows from the file");
    assert!(damaged > 1000 && kept > 300, "{damaged} {kept}");
}

/// Rows removed by the log are neither there nor lost, and replaced ones are intact.
#[test]
fn logged_changes_apply_to_what_is_left() {
    let (disk, _) = large();
    for seed in 0..12 {
        let r = &mut Rng(seed);
        let disk = disk.fork();
        let mut s = disk.open().unwrap();
        for _ in 0..1 + r.below(4) {
            let t = s.database().table("t").unwrap();
            if t.rows() < 10 {
                break;
            }
            let gone = match r.below(3) {
                // Many short ranges, a few long ones, or one.
                0 => some_rows(r, t.rows()),
                1 => {
                    let mut ends: Vec<_> = (0..6).map(|_| r.below(t.rows())).collect();
                    ends.sort_unstable();
                    ends.dedup();
                    ends.as_chunks::<2>().0.iter().map(|[a, b]| *a..*b).collect()
                }
                _ => vec![t.rows() - 2..t.rows()],
            };
            let n = r.below(4);
            let new = batch(r, t, n);
            s.replace_rows("t", &gone, &new).unwrap();
        }
        let whole = s.database().table("t").unwrap().clone();
        drop(s);
        let report = disk.check().unwrap().tables.pop().unwrap();
        assert_eq!(report.rows + report.logged_rows - report.removed_rows, whole.rows() as u64);
        let blocks: Vec<_> = (0..5).filter(|_| r.below(3) == 0).collect();
        let (_, s) = broken(&disk, if blocks.is_empty() { &[1] } else { &blocks });
        assert_eq!(s.damaged()[0].removed_rows, report.removed_rows);
        let got = s.recover_table("t", &[]).unwrap();
        assert_eq!(got.table.rows() as u64 + got.lost_rows(), whole.rows() as u64, "seed {seed}");
        assert!(got.lost.windows(2).all(|w| w[0].end < w[1].start));
        assert_eq!(content(&got.table), content(&without(&whole, &got.lost)), "seed {seed}");
        // Per column as well.
        for (c, (_, lost)) in got.columns.iter().enumerate() {
            let one = |t: &Table| Table::new(select(t, c), vec![t.columns()[c].clone()]).unwrap();
            let others: Vec<_> = ["i", "s", "d"].into_iter().enumerate().filter(|(i, _)| *i != c).map(|(_, n)| n).collect();
            let alone = s.recover_table("t", &others).unwrap();
            assert_eq!(alone.lost, *lost);
            assert_eq!(content(&alone.table), content(&without(&one(&whole), lost)), "seed {seed}");
        }
    }
}

fn select(t: &Table, column: usize) -> Schema {
    Schema::new(vec![t.schema().fields[column].clone()])
}

/// Small tables whose file is gone: exactly the rows of the log are left.
#[test]
fn random_logs_of_a_missing_file() {
    for seed in 0..500 {
        let r = &mut Rng(seed);
        let disk = Sim::new(seed);
        let mut s = disk.open().unwrap();
        let t = table(r, 20);
        let mut model = Database::default();
        model.insert("a", t.clone());
        // Which rows come from the log, as a table that sees the same changes.
        let mark = |rows: usize, logged| {
            Table::from_rows(vec![Field::new("m", DataType::Bool, false)], &vec![vec![Value::Bool(logged)]; rows]).unwrap()
        };
        let mut origin = mark(t.rows(), false);
        s.create_table("a", t).unwrap();
        for _ in 0..12 {
            match op(r, &model, 6) {
                o @ Op::Append("a", _) => {
                    o.run(&mut s).unwrap();
                    o.model(&mut model);
                    let Op::Append(_, new) = o else { unreachable!() };
                    origin.append(&mark(new.rows(), true)).unwrap();
                }
                o @ Op::ReplaceRows("a", ..) => {
                    o.run(&mut s).unwrap();
                    o.model(&mut model);
                    let Op::ReplaceRows(_, gone, new) = o else { unreachable!() };
                    origin.remove(&gone).unwrap();
                    origin.append(&mark(new.rows(), true)).unwrap();
                }
                _ => {}
            }
        }
        drop(s);
        disk.put("table-2.dat", None);
        let got = disk.open_salvage().unwrap().recover_table("a", &[]).unwrap();
        let lost: Vec<u64> = got.lost.iter().cloned().flatten().collect();
        let want = (0..origin.rows()).filter(|i| origin.columns()[0].get(*i) == Value::Bool(false));
        assert_eq!(lost, want.map(|i| i as u64).collect::<Vec<_>>(), "seed {seed}");
        let whole = model.table("a").unwrap();
        assert_eq!(content(&got.table), content(&without(whole, &got.lost)), "seed {seed}");
    }
}
