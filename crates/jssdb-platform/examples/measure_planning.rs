//! How long one planning entry takes, from the typed value to a form with new sums.
//! `cargo run --release --example measure_planning DIR [ROWS]`; DIR must not exist.
//! `measure_planning.py` does the same with DuckDB.

use jssdb_persist::Store;
use jssdb_platform::{Reach, Entry, Project, Table, actual, check, copy_actual, enter, mask};
use jssdb_storage::{Column, Database, Table as Stored};
use jssdb_types::{Schema, Value};
use std::fs;
use std::path::Path;
use std::time::Instant;

const FILES: [(&str, &str); 8] = [
    ("merkmale/produkt.yaml", "merkmal: produkt\ntyp: text\n"),
    ("merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n"),
    ("merkmale/beleg.yaml", "merkmal: beleg\ntyp: ganzzahl\n"),
    ("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\ndatei: roh.csv\nfelder: {produkt: text, monat: ganzzahl, beleg: ganzzahl, menge: ganzzahl}\n"),
    ("tabellen/absatz.yaml", "tabelle: absatz\nart: bewegungen\nmerkmale: [produkt, monat, beleg]\nkennzahlen: {menge: ganzzahl}\naus: absatz.sql\n"),
    ("absatz.sql", "SELECT produkt, monat, beleg, menge FROM roh\n"),
    ("sichten/sicht.yaml", "sicht: sicht\nvereint: [absatz]\n"),
    ("planungen/p.yaml", "planung: p\nbasis: sicht\nmerkmale: [produkt, monat]\nkennzahl: menge\nversionen: [plan]\n"),
];

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let dir = Path::new(args.get(1).expect("DIR"));
    let rows: i64 = args.get(2).map_or(10_000_000, |n| n.parse().expect("ROWS"));
    assert!(!dir.exists(), "DIR exists");
    for (file, text) in FILES {
        let path = dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fs::write(dir.join("roh.csv"), "produkt,monat,beleg,menge\n").unwrap();
    let (p, problems) = Project::read(dir).unwrap();
    assert_eq!(check(&p, problems), []);
    let mut store = Store::open(dir.join("datenbank")).unwrap();
    let changes = jssdb_platform::compute(&p, store.database(), jssdb_platform::Load::All, &jssdb_platform::Progress::default()).unwrap();
    jssdb_platform::store(changes, &mut store).unwrap();

    let _: &Table = &p.tables["absatz"];
    let fields = store.database().table("absatz").unwrap().schema().fields.clone();
    let value = |c: usize, i: i64| match c {
        0 => Value::Utf8(format!("P{:03}", i * 7919 % 500)),
        1 => Value::Int64(202601 + i / 500 % 12),
        2 => Value::Int64(i),
        _ => Value::Int64(i * 31 % 100),
    };
    let columns = (0..4).map(|c| Column::from_values(fields[c].ty, (0..rows).map(|i| value(c, i))).unwrap()).collect();
    let mut one = Database::default();
    one.insert("absatz", Stored::new(Schema { fields }, columns).unwrap());
    one.encode_text();
    one.narrow_numbers();
    store.replace_table("absatz", one.remove("absatz").unwrap()).unwrap();
    copy_actual(&p, "p", "plan", "ich", &mut store).unwrap();

    for keep in [false, true] {
        let kept = actual(&p, "p", store.database()).unwrap();
        let mut times = Vec::new();
        for n in 0..60 {
            let m = mask(&p, "p", "plan", &kept, &Reach::All, store.database()).unwrap();
            let line = &m.lines[n * 7 % m.lines.len()];
            let seen = line.1[n % 12].plan.unwrap().to_string();
            let new = (line.1[n % 12].plan.unwrap() + 1).to_string();
            let key = vec![Some(line.0[0].to_string()), Some(m.across[n % 12].to_string())];
            let e = Entry { planning: "p", version: "plan", key, seen: &seen, new: &new, user: "ich" };
            let start = Instant::now();
            enter(&p, &e, &Reach::All, &mut store).unwrap();
            let entered = start.elapsed();
            let anew = (!keep).then(|| actual(&p, "p", store.database()).unwrap());
            let after = mask(&p, "p", "plan", anew.as_ref().unwrap_or(&kept), &Reach::All, store.database()).unwrap();
            times.push((start.elapsed(), entered));
            assert_eq!(after.totals.1.plan, m.totals.1.plan.map(|v| v + 1));
        }
        // The first ones warm up.
        let mut times = times.split_off(10);
        times.sort();
        let how = if keep { "sums of ist kept" } else { "all sums anew" };
        println!("{rows} rows, {how}: median {:.1?} (entry {:.1?}), slowest {:.1?}", times[25].0, times[25].1, times[49].0);
    }
}
