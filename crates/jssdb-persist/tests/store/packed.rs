//! Compressed columns that consist of several pieces, and databases from before there were any.

use crate::data::{Rng, check_derived, content, noise};
use crate::sim::Sim;
use jssdb_persist::{Error, crc32c};
use jssdb_storage::{Column, Database, Table, ZONE_ROWS};
use jssdb_types::{DataType, Field, Meaning, Schema, Value, time};

/// Exact, unlike `Value`'s comparison of floats.
fn bits(v: Value) -> String {
    if let Value::Float64(x) = v { format!("{:x}", x.to_bits()) } else { format!("{v:?}") }
}

/// Columns of all kinds that a piece can have, with and without NULLs.
fn wide(rows: usize, seed: i64) -> Table {
    type Make = fn(i64) -> Value;
    let kinds: [(&str, DataType, Make); 14] = [
        ("ascending", DataType::Int64, |i| Value::Int64(i * 3 - 7)),
        ("runs", DataType::Int64, |i| Value::Int64(noise(i / 900) % 50)),
        ("small", DataType::Int64, |i| Value::Int64(noise(i) % 1000)),
        ("any", DataType::Int64, |i| Value::Int64(noise(i))),
        // Every piece in another form.
        ("mixed", DataType::Int64, |i| Value::Int64([noise(i), 5, i64::MIN + i, noise(i) >> 40][i as usize / ZONE_ROWS % 4])),
        ("price", DataType::Float64, |i| Value::Float64((noise(i) % 100_000) as f64 / 100.0)),
        ("float", DataType::Float64, |i| Value::Float64(f64::from_bits(noise(i) as u64))),
        ("zeros", DataType::Float64, |i| Value::Float64([0.0, -0.0, f64::NAN][i as usize % 3])),
        ("bool", DataType::Bool, |i| Value::Bool(noise(i) & 1 == 1)),
        ("true", DataType::Bool, |_| Value::Bool(true)),
        ("few", DataType::Utf8, |i| Value::Utf8(["", "é", "Straße", "日本"][noise(i) as usize % 4].into())),
        ("number", DataType::Utf8, |i| Value::Utf8(format!("B{i:09}"))),
        ("text", DataType::Utf8, |i| Value::Utf8(format!("{:x}", noise(i)))),
        ("sentence", DataType::Utf8, |i| Value::Utf8(format!("the order {} was sent on day {}", i % 1777, noise(i) % 30))),
    ];
    let (mut fields, mut columns) = (Vec::new(), Vec::new());
    for (name, ty, make) in kinds {
        // None, some, a whole piece, or all.
        for (n, null) in [|_| false, |i| noise(i) % 5 == 0, |i| i as usize / ZONE_ROWS == 1, |_| true].into_iter().enumerate() {
            let null: fn(i64) -> bool = null;
            let value = |i: i64| if null(i + seed) { Value::Null } else { make(i + seed) };
            let c = Column::from_values(ty, (0..rows as i64).map(value)).unwrap();
            let c = match (ty, name) {
                (DataType::Utf8, "few" | "number") => c.dictionary_encode(usize::MAX).unwrap_or(c),
                (DataType::Int64 | DataType::Float64, _) => c.narrow().unwrap_or(c),
                _ => c,
            };
            fields.push(Field::new(format!("{name}{n}"), ty, n > 0));
            columns.push(c);
        }
    }
    Table::new(Schema::new(fields), columns).unwrap()
}

fn same(got: &Table, want: &Table, what: &str) {
    assert_eq!(got.rows(), want.rows(), "{what}");
    for ((g, w), f) in got.columns().iter().zip(want.columns()).zip(&want.schema().fields) {
        g.load().unwrap();
        assert!((0..want.rows()).all(|r| bits(g.get(r)) == bits(w.get(r))), "{what}: {}", f.name);
    }
}

#[test]
fn columns_of_several_pieces_come_back() {
    // Around the ends of pieces and words.
    for rows in [1, 64, ZONE_ROWS, 2 * ZONE_ROWS + 1000] {
        let disk = Sim::new(rows as u64);
        let t = wide(rows, 5);
        let mut s = disk.open().unwrap();
        s.create_table("t", t.clone()).unwrap();
        drop(s);
        let file = disk.content("table-2.dat");
        let all = disk.open_all().unwrap();
        same(all.database().table("t").unwrap(), &t, "whole");
        check_derived(all.database());
        drop(all);

        disk.state().at_once = 0;
        let mut s = disk.open().unwrap();
        let mut r = Rng(rows as u64);
        let read = s.database().table("t").unwrap().clone();
        for (g, w) in read.columns().iter().zip(t.columns()) {
            for i in 0..12 {
                let edge = |r: &mut Rng| (r.below(5) * ZONE_ROWS + r.below(3)).saturating_sub(1).min(rows);
                let (a, b) = if i % 2 == 0 { (edge(&mut r), edge(&mut r)) } else { (r.below(rows + 1), r.below(rows + 1)) };
                let range = a.min(b)..a.max(b);
                let piece = g.piece(range.clone()).unwrap();
                assert_eq!(piece.len(), range.len());
                assert!(range.enumerate().all(|(i, row)| bits(piece.get(i)) == bits(w.get(row))));
            }
            assert!(!g.is_loaded());
            assert_eq!(format!("{:?}", g.zones()), format!("{:?}", w.zones()));
        }

        // Without room, a table is written from the pieces of its file, which gives the same bytes.
        s.set_room(0);
        s.create_table("copy", read).unwrap();
        let copy = disk.files().into_iter().filter(|f| f.starts_with("table-")).max().unwrap();
        assert!(disk.content(&copy) == file, "{rows} rows");

        // With rows removed and added in between, pieces begin anywhere in the file.
        if rows > 1000 {
            let mut want = t.clone();
            let gone = [1..2, 500..600, rows - 700..rows - 650];
            let more = wide(70, 1);
            want.replace_rows("t", &gone, &more);
            s.replace_rows("t", &gone, &more).unwrap();
            s.checkpoint().unwrap();
            drop(s);
            let s = disk.open().unwrap();
            assert_eq!(s.log_bytes(), 0);
            same(s.database().table("t").unwrap(), &want, "changed");
            check_derived(s.database());
        }
    }
}

trait Replace {
    fn replace_rows(&mut self, name: &str, gone: &[std::ops::Range<usize>], more: &Table);
}

impl Replace for Table {
    fn replace_rows(&mut self, name: &str, gone: &[std::ops::Range<usize>], more: &Table) {
        let mut db = Database::default();
        db.insert(name, self.clone());
        db.replace_rows(name, gone, more).unwrap();
        *self = db.table(name).unwrap().clone();
    }
}

/// Bounds let queries leave out pieces, so wrong ones must not go unnoticed when the column is read.
#[test]
fn wrong_bounds_in_an_index_are_damage() {
    let disk = Sim::new(1);
    let ints = Column::from_values(DataType::Int64, (0..100_000).map(|i| Value::Int64(noise(i)))).unwrap();
    let t = Table::new(Schema::new(vec![Field::new("i", DataType::Int64, false)]), vec![ints]).unwrap();
    disk.open().unwrap().create_table("t", t).unwrap();
    let mut bytes = disk.content("table-2.dat");
    let old = crc32c(&bytes).to_le_bytes();
    let n = bytes.len();
    // The largest value of the second and last piece.
    bytes[n - 8..].copy_from_slice(&5i64.to_le_bytes());
    let mut m = disk.content("MANIFEST");
    let (at, end) = (m.windows(4).position(|w| w == old).unwrap(), m.len() - 4);
    m[at..at + 4].copy_from_slice(&crc32c(&bytes).to_le_bytes());
    let sum = crc32c(&m[..end]).to_le_bytes();
    m[end..].copy_from_slice(&sum);
    disk.put("table-2.dat", Some(bytes));
    disk.put("MANIFEST", Some(m));
    assert!(matches!(disk.open_all(), Err(Error::Corrupt(m)) if m.contains("bounds")));
}

/// The files in `tests/fixtures/version-1` were written by the last build before columns were
/// compressed: 300 rows by `jssdb import`, then in the log 8 more, 67 removed ones, and a second table.
fn version_1() -> (Sim, Database) {
    let disk = Sim::new(1);
    macro_rules! files {
        ($($name:literal)*) => {
            $(disk.put($name, Some(include_bytes!(concat!("../fixtures/version-1/", $name)).to_vec()));)*
        };
    }
    files!("MANIFEST" "MANIFEST.copy" "log-1.wal" "table-2.dat" "table-3.dat");
    let text = |s: String| if s.is_empty() { Value::Null } else { Value::Utf8(s) };
    let row = |i: i64| {
        let code = if i % 7 == 0 { String::new() } else { format!("k{:x}", i * 7919) };
        vec![
            Value::Int64(i * i - 50), text(["Köln", "Ulm", "", "Bonn"][i as usize % 4].into()), text(code),
            Value::Int64(i * 100 + i % 100), Value::Float64(1.0 / (i + 1) as f64), Value::Bool(i % 3 > 0),
            Value::Int64(time::parse_date("1990-01-01").unwrap() + 11 * i),
        ]
    };
    let field = |n: &str, ty| Field::new(n, ty, ty == DataType::Utf8);
    let fields = vec![
        field("id", DataType::Int64), field("town", DataType::Utf8), field("code", DataType::Utf8),
        field("price", DataType::Int64).meaning(Meaning::Decimal(2)), field("share", DataType::Float64),
        field("open", DataType::Bool), field("day", DataType::Int64).meaning(Meaning::Date),
    ];
    let rows: Vec<_> = (0..300).chain(0..8).filter(|i| i % 4 != 1 || i * i - 50 <= 1000).map(row).collect();
    let mut want = Database::default();
    want.insert("t", Table::from_rows(fields, &rows).unwrap());
    let few = [vec![Value::Int64(1), Value::Utf8("eins".into())], vec![Value::Null; 2]];
    let fields = vec![Field::new("n", DataType::Int64, true), Field::new("s", DataType::Utf8, true)];
    want.insert("few", Table::from_rows(fields, &few).unwrap());
    (disk, want)
}

#[test]
fn databases_of_version_1_are_read_and_changed() {
    for at_once in [0, u64::MAX] {
        let (disk, want) = version_1();
        disk.state().at_once = at_once;
        assert!(disk.check().unwrap().is_intact());
        let mut s = disk.open().unwrap();
        assert_eq!(content(s.database()), content(&want));
        // A new table of it is compressed, and the old file stays as it is.
        let old = disk.content("table-2.dat");
        s.create_table("new", want.table("t").unwrap().clone()).unwrap();
        assert_eq!((disk.content("MANIFEST")[8], disk.content("table-2.dat") == old), (2, true));
        drop(s);
        let mut s = disk.open().unwrap();
        same(s.database().table("new").unwrap(), want.table("t").unwrap(), "new");
        assert_eq!(content_of(s.database(), "t"), content_of(&want, "t"));
        // The next checkpoint writes the other tables anew.
        s.checkpoint().unwrap();
        assert!(!disk.files().contains(&"table-2.dat".into()));
        drop(s);
        let s = disk.open_all().unwrap();
        assert_eq!(content_of(s.database(), "t"), content_of(&want, "t"));
        assert_eq!(content_of(s.database(), "few"), content_of(&want, "few"));
    }
}

fn content_of(db: &Database, name: &str) -> String {
    let mut one = Database::default();
    one.insert(name, db.table(name).unwrap().clone());
    content(&one)
}

/// Its plain columns are recovered value by value as before.
#[test]
fn damaged_files_of_version_1_are_recovered() {
    let (disk, want) = version_1();
    disk.state().at_once = 0;
    let mut bad = disk.content("table-2.dat");
    bad[100] ^= 1;
    disk.put("table-2.dat", Some(bad));
    let s = disk.open_salvage().unwrap();
    let got = s.recover_table("t", &[]).unwrap();
    // The file is one block, so the rows of the log are left.
    assert_eq!((got.table.rows() as u64, got.lost_rows()), (8, want.table("t").unwrap().rows() as u64 - 8));
}

/// The rows in the file are codes, and with the added ones there are too many texts for a dictionary.
#[test]
fn a_dictionary_that_would_get_too_large_is_given_up() {
    let texts = |rows: usize, text: &dyn Fn(usize) -> Value| {
        let c = Column::from_values(DataType::Utf8, (0..rows).map(text)).unwrap();
        Table::new(Schema::new(vec![Field::new("town", DataType::Utf8, true)]), vec![c]).unwrap()
    };
    let old = texts(100_000, &|i| if i % 91 == 0 { Value::Null } else { Value::Utf8(format!("town {}", i % 50)) });
    let coded = old.columns()[0].dictionary_encode(usize::MAX).unwrap();
    let old = Table::new(old.schema().clone(), vec![coded]).unwrap();
    for (more, kept) in [(60_000, true), (65_537, false)] {
        let disk = Sim::new(1);
        disk.open().unwrap().create_table("t", old.clone()).unwrap();
        disk.state().at_once = 0;
        let mut s = disk.open().unwrap();
        s.set_room(0);
        let new = texts(more, &|i| Value::Utf8(format!("new {i}")));
        s.append("t", &new).unwrap();
        s.checkpoint().unwrap();
        drop(s);
        let s = disk.open().unwrap();
        assert_eq!(s.log_bytes(), 0);
        let got = &s.database().table("t").unwrap().columns()[0];
        assert_eq!(got.stored_dictionary().unwrap().is_some(), kept);
        got.load().unwrap();
        assert!((0..old.rows()).all(|i| got.get(i) == old.columns()[0].get(i)));
        assert!((0..more).all(|i| got.get(old.rows() + i) == new.columns()[0].get(i)));
        check_derived(s.database());
    }
}

/// A query on an older version loads the column while it is written in pieces. In memory it is plain text then.
#[test]
fn a_column_that_is_loaded_while_it_is_written_stays_whole() {
    let text = |rows: usize, text: &dyn Fn(usize) -> String| Column::from_values(DataType::Utf8, (0..rows).map(|i| Value::Utf8(text(i)))).unwrap();
    let table = |c: Column| Table::new(Schema::new(vec![Field::new("town", DataType::Utf8, false)]), vec![c]).unwrap();
    let old = table(text(22_000, &|i| (i % 50).to_string()).dictionary_encode(usize::MAX).unwrap());
    let new = table(text(45_000, &|i| format!("a{i}")));
    let mut want = old.clone();
    want.append(&new).unwrap();
    for round in 0..20 {
        let disk = Sim::new(1);
        disk.open().unwrap().create_table("t", old.clone()).unwrap();
        disk.state().at_once = 0;
        let mut s = disk.open().unwrap();
        s.set_room(0);
        s.append("t", &new).unwrap();
        let before = s.database().clone();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(round));
                before.table("t").unwrap().columns()[0].load().unwrap();
            });
            s.checkpoint().unwrap();
        });
        drop(s);
        let s = disk.open().unwrap();
        s.database().table("t").unwrap().load().unwrap();
        same(s.database().table("t").unwrap(), &want, "written");
    }
}
