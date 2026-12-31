//! Tables that are kept up to date from changes: which one counts, and what is gone.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-changes-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Folder(dir)
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn query(&self, sql: &str) -> Vec<String> {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        r.rows.iter().map(|row| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|")).collect()
    }
    /// Orders as somebody else changes them, with a table that has them as they are now.
    fn orders(name: &str) -> Folder {
        let f = Folder::new(name);
        for (name, ty) in [("auftrag", "text"), ("kunde", "text")] {
            f.write(&format!("merkmale/{name}.yaml"), &format!("merkmal: {name}\ntyp: {ty}\n"));
        }
        f.write("tabellen/roh.yaml", "tabelle: roh\nart: rohdaten\ndatei: a.csv\nfelder: {nr: ganzzahl, was: text, auftrag: text, kunde: text, menge: ganzzahl, dazu: ganzzahl}\n");
        f.write("tabellen/auftraege.yaml", "tabelle: auftraege\nart: bestand\nschluessel: auftrag\nfelder: kunde\n\
            kennzahlen: {menge: ganzzahl, dazu: {typ: ganzzahl, aktualisieren: addieren}}\nreihenfolge: nr\ngeloescht: weg\naus: auftraege.sql\n");
        f.write("auftraege.sql", "SELECT auftrag, kunde, menge, dazu, nr, was = 'D' AS weg FROM roh");
        f.write("tabellen/je_kunde.yaml", "tabelle: je_kunde\nart: bestand\nschluessel: kunde\nkennzahlen: {menge: ganzzahl}\naus: je_kunde.sql\n");
        f.write("je_kunde.sql", "SELECT kunde, SUM(menge) AS menge FROM auftraege GROUP BY kunde");
        f
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const HEAD: &str = "nr,was,auftrag,kunde,menge,dazu\n";

#[test]
fn the_last_change_counts_and_deleted_rows_go() {
    let mut seed = 7u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for round in 0..6 {
        let f = Folder::orders("random");
        // What must come out: customer, quantity, and what was added up since the order was created.
        let mut want: BTreeMap<String, (String, u64, u64)> = BTreeMap::new();
        let mut nr = 0;
        for step in 0..5 {
            let mut lines = Vec::new();
            for _ in 0..random(12) + 1 {
                nr += 1;
                let (order, customer, amount, more) = (format!("a{}", random(5)), format!("k{}", random(3)), random(100), random(9));
                if random(3) == 0 {
                    want.remove(&order);
                    lines.push(format!("{nr},D,{order},,,\n"));
                } else {
                    let e = want.entry(order.clone()).or_default();
                    *e = (customer.clone(), amount, e.2 + more);
                    lines.push(format!("{nr},U,{order},{customer},{amount},{more}\n"));
                }
            }
            // The numbers say what came last, not the lines.
            lines.reverse();
            f.write("a.csv", &(HEAD.to_string() + &lines.concat()));
            f.app(&["ausfuehren"]).unwrap();
            let check = |when: &str| {
                let all: Vec<_> = want.iter().map(|(o, (c, a, m))| format!("{o}|{c}|{a}|{m}")).collect();
                assert_eq!(f.query("SELECT * FROM auftraege ORDER BY auftrag"), all, "round {round} step {step} {when}");
                let mut sums: BTreeMap<&str, u64> = BTreeMap::new();
                want.values().for_each(|(c, a, _)| *sums.entry(c).or_default() += a);
                let all: Vec<_> = sums.iter().map(|(c, a)| format!("{c}|{a}")).collect();
                assert_eq!(f.query("SELECT * FROM je_kunde ORDER BY kunde"), all, "round {round} step {step} {when}");
            };
            check("added");
            f.app(&["ausfuehren", "--neu"]).unwrap();
            check("anew");
        }
    }
}

#[test]
fn what_leaves_the_order_open_is_refused() {
    let f = Folder::orders("open");
    let run = |lines: &str| {
        f.write("a.csv", &(HEAD.to_string() + lines));
        f.app(&["ausfuehren"])
    };
    let e = run("1,U,a,k,5,0\n1,U,a,k,6,0\n").unwrap_err();
    assert!(e.contains("zu auftrag a zwei Werte für 'menge': 5 und 6"), "{e}");
    let e = run("1,U,a,k,5,0\n1,D,a,,,\n").unwrap_err();
    assert!(e.contains("auftrag a gelöscht und zugleich nicht gelöscht"), "{e}");
    let e = run(",U,a,k,5,0\n").unwrap_err();
    assert!(e.contains("'nr' steht in 'reihenfolge', ist aber leer zu auftrag a"), "{e}");
    assert!(run("1,U,a,k,5,0\n2,D,b,,,\n").unwrap().contains("auftraege: 1 Zeilen (neu)"));
    let out = run("3,D,a,,,\n").unwrap();
    assert!(out.contains("0 Zeilen neu, 0 geändert, 1 gelöscht"), "{out}");

    f.write("tabellen/auftraege.yaml", &fs::read_to_string(f.0.join("tabellen/auftraege.yaml")).unwrap().replace("reihenfolge: nr", "reihenfolge: was"));
    f.write("auftraege.sql", "SELECT auftrag, kunde, menge, dazu, was, was AS weg FROM roh");
    let e = f.app(&["pruefen"]).unwrap_err();
    assert!(e.contains("auftraege.yaml:6: 'reihenfolge' braucht eine Spalte vom Typ ganzzahl, datum oder zeitpunkt, 'was' ist text"), "{e}");
    assert!(e.contains("auftraege.yaml:7: 'geloescht' braucht eine Spalte, die wahr oder falsch ist"), "{e}");
    f.write("auftraege.sql", "SELECT auftrag, kunde, menge, dazu, nr FROM roh");
    let e = f.app(&["pruefen"]).unwrap_err();
    assert!(e.contains("liefert 'weg' nicht"), "{e}");
}

/// The time of the last change is a column that people want to see as well.
#[test]
fn a_column_of_the_table_can_give_the_order() {
    let f = Folder::orders("own");
    f.write("merkmale/stand.yaml", "merkmal: stand\ntyp: ganzzahl\n");
    f.write("tabellen/auftraege.yaml", "tabelle: auftraege\nart: bestand\nschluessel: auftrag\nfelder: [kunde, stand]\n\
        kennzahlen: {menge: ganzzahl}\nreihenfolge: stand\naus: auftraege.sql\n");
    f.write("auftraege.sql", "SELECT auftrag, kunde, nr AS stand, menge FROM roh");
    f.write("a.csv", &(HEAD.to_string() + "2,U,a,k,5,0\n1,U,a,j,6,0\n"));
    f.app(&["ausfuehren"]).unwrap();
    assert_eq!(f.query("SELECT * FROM auftraege"), ["a|k|2|5"]);
}
