//! Workbooks with several sheets: proposals for all of them, and hints on rows that two of them have.

use rust_xlsxwriter::{ExcelDateTime, Format, Workbook};
use std::fs;
use std::path::PathBuf;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

type Sale<'a> = (&'a str, (u16, u8, u8), i32, f64);

const OLD: [Sale; 5] = [("R1", (2025, 11, 3), 2, 1.5), ("R2", (2025, 11, 20), 1, 4.0), ("R3", (2025, 12, 1), 5, 2.0), ("R3", (2025, 12, 1), 5, 2.0), ("R4", (2025, 12, 2), 3, 2.5)];
const NEW: [Sale; 5] = [("R3", (2025, 12, 1), 5, 2.0), ("R3", (2025, 12, 1), 5, 2.0), ("R4", (2025, 12, 2), 3, 2.5), ("R5", (2026, 1, 7), 1, 9.0), ("R6", (2026, 2, 7), 4, 1.0)];

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-sheets-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }

    /// `@name` is a path in this folder.
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let args: Vec<String> = args.iter().map(|a| a.strip_prefix('@').map_or(a.to_string(), |n| self.0.join(n).display().to_string())).collect();
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out).map(|()| String::from_utf8(out).unwrap())
    }

    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }

    fn change(&self, file: &str, old: &str, new: &str) {
        let text = self.read(file);
        assert!(text.contains(old), "{text}");
        fs::write(self.0.join(file), text.replacen(old, new, 1)).unwrap();
    }

    fn total(&self, report: &str) -> String {
        self.ok(&["bericht", "@p", report]).lines().find_map(|l| l.strip_prefix("Gesamt: ").map(String::from)).unwrap()
    }
}

/// A sheet with sales. With `turned` the columns have another order.
fn sales(book: &mut Workbook, name: &str, rows: &[Sale], turned: bool) {
    let date = Format::new().set_num_format("dd.mm.yyyy");
    let sheet = book.add_worksheet().set_name(name).unwrap();
    let at = |c: u16| if turned { 3 - c } else { c };
    for (c, h) in ["Beleg", "Datum", "Menge", "Preis"].iter().enumerate() {
        sheet.write(0, at(c as u16), *h).unwrap();
    }
    for (r, (bill, (y, m, d), count, price)) in rows.iter().enumerate() {
        let r = r as u32 + 1;
        sheet.write(r, at(0), *bill).unwrap();
        sheet.write_with_format(r, at(1), ExcelDateTime::from_ymd(*y, *m, *d).unwrap(), &date).unwrap();
        sheet.write(r, at(2), *count).unwrap();
        sheet.write(r, at(3), *price).unwrap();
    }
}

fn list(book: &mut Workbook, name: &str, rows: &[&[&str]]) {
    let sheet = book.add_worksheet().set_name(name).unwrap();
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            match v.parse::<f64>() {
                Ok(n) => sheet.write(r as u32, c as u16, n).unwrap(),
                Err(_) => sheet.write(r as u32, c as u16, *v).unwrap(),
            };
        }
    }
}

#[test]
fn sheets_with_the_same_columns_become_one_table() {
    let f = Folder::new("all");
    let mut book = Workbook::new();
    list(&mut book, "Info", &[&["Stand: Februar"]]);
    sales(&mut book, "Jahr 2025", &OLD, false);
    sales(&mut book, "Jahr 2026", &NEW, true);
    list(&mut book, "Belege", &[&["Beleg", "Kunde"], &["R1", "K1"], &["R2", "K2"], &["R3", "K1"]]);
    book.save(f.0.join("Verkauf.xlsx")).unwrap();
    let out = f.ok(&["vorschlag", "@p", "@Verkauf.xlsx"]);
    for part in [
        "Die Blätter 'Jahr 2025' und 'Jahr 2026' haben dieselben Spalten und kommen zusammen in eine Tabelle",
        "von 01.12.2025 bis 02.12.2025, und 3 Zeilen sind gleich. Damit sie nicht doppelt zählen, kommen sie nur aus 'Jahr 2026'",
        "weitere Blätter mit anderen Spalten: 'Belege'",
        "daten/verkauf.xlsx --blatt \"Belege\"",
        "In 'Info' finde ich keine Tabelle",
    ] {
        assert!(out.contains(part), "{part}\n{out}");
    }
    let raw = f.read("p/tabellen/verkauf_roh.yaml");
    assert!(raw.contains("blatt: [\"Jahr 2025\", \"Jahr 2026\"]") && raw.contains("  blatt: {typ: text, aus_blatt: ja}"), "{raw}");
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("verkauf_roh: 10 Zeilen") && out.contains("verkauf: 7 Zeilen") && !out.contains("Achtung"), "{out}");
    assert_eq!(f.total("verkauf_bericht"), "betrag 47,50, menge 21");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("Datei ist schon Lieferung 1"));
    assert!(f.app(&["vorschlag", "@p", "@Verkauf.xlsx"]).unwrap_err().contains("die Blätter 'Jahr 2025' und 'Jahr 2026' liest schon die Tabelle 'verkauf_roh'"));

    // Without the condition the run says what is counted twice.
    f.change("p/umrechnungen/verkauf.sql", "WHERE", "-- WHERE");
    let out = f.ok(&["vorschau", "@p"]);
    assert!(!out.contains("Achtung: Die Blätter"), "only what changes is looked at: {out}");
    fs::remove_dir_all(f.0.join("p/datenbank")).unwrap();
    f.change("p/umrechnungen/verkauf.sql", "-- WHERE \"blatt\" <> 'Jahr 2025' OR \"datum\" IS NULL OR \"datum\" < DATE '2025-12-01'", "");
    let out = f.ok(&["vorschau", "@p"]);
    assert!(out.contains("Achtung: Die Blätter 'Jahr 2025' und 'Jahr 2026' haben 3 Zeilen gemeinsam, von 2025-12-01 bis 2025-12-02, und 'verkauf' zählt sie doppelt"), "{out}");
    let end = out.split("WHERE ").nth(1).unwrap().lines().next().unwrap();
    f.change("p/umrechnungen/verkauf.sql", "FROM \"verkauf_roh\"", &format!("FROM \"verkauf_roh\"\nWHERE {end}"));
    assert!(!f.ok(&["ausfuehren", "@p"]).contains("Achtung"));
    assert_eq!(f.total("verkauf_bericht"), "betrag 47,50, menge 21");

    f.change("p/tabellen/verkauf_roh.yaml", "  blatt: {typ: text, aus_blatt: ja}\n", "");
    f.change("p/umrechnungen/verkauf.sql", &format!("WHERE {end}"), "");
    assert!(f.ok(&["pruefen", "@p"]).contains("'verkauf_roh' liest mehrere Blätter, aber kein Feld sagt"));
    f.change("p/tabellen/verkauf_roh.yaml", "felder:\n", "felder:\n  blatt: {typ: text, aus_blatt: ja}\n");

    // The other sheet gets a name of its own.
    let out = f.ok(&["vorschlag", "@p", "@p/daten/verkauf.xlsx", "--blatt", "Belege"]);
    assert!(out.contains("tabellen/belege.yaml") && f.read("p/tabellen/belege_roh.yaml").contains("blatt: \"Belege\""), "{out}");
    f.ok(&["ausfuehren", "@p"]);
}

#[test]
fn a_further_sheet_comes_into_the_table_that_is_there() {
    let f = Folder::new("more");
    let mut book = Workbook::new();
    sales(&mut book, "A", &OLD, false);
    sales(&mut book, "B", &NEW, true);
    book.save(f.0.join("Verkauf.xlsx")).unwrap();
    f.ok(&["vorschlag", "@p", "@Verkauf.xlsx", "--blatt", "A"]);
    f.ok(&["ausfuehren", "@p"]);
    let out = f.ok(&["vorschlag", "@p", "@Verkauf.xlsx", "--blatt", "B"]);
    assert!(out.contains("Das Blatt 'B' hat dieselben Spalten wie die Tabelle 'verkauf_roh', die schon 'A' liest") && out.contains("+ blatt: [\"A\", \"B\"]"), "{out}");
    assert!(f.read("p/umrechnungen/verkauf.sql").ends_with("WHERE \"blatt\" <> 'A' OR \"datum\" IS NULL OR \"datum\" < DATE '2025-12-01'\n"));
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("verkauf: 7 Zeilen"), "{out}{}", f.read("p/tabellen/verkauf.yaml"));
    assert_eq!(f.total("verkauf_bericht"), "betrag 47,50, menge 21");
    assert!(f.app(&["vorschlag", "@p", "@Verkauf.xlsx", "--blatt", "B"]).unwrap_err().contains("das Blatt 'B' liest schon die Tabelle 'verkauf_roh'"));

    // A model of its own, as it was made before. Both tables in one view count the same rows.
    f.ok(&["vorschlag", "@q", "@Verkauf.xlsx", "--blatt", "A"]);
    f.ok(&["vorschlag", "@q", "@Verkauf.xlsx", "--blatt", "B", "--name", "neu"]);
    assert!(!f.ok(&["vorschau", "@q"]).contains("gemeinsam"));
    f.change("q/sichten/verkauf_sicht.yaml", "[verkauf]", "[verkauf, neu]");
    let out = f.ok(&["vorschau", "@q"]);
    let wanted = "'verkauf' und 'neu' haben 3 Zeilen gemeinsam, von 2025-12-01 bis 2025-12-02. Berichte auf der Sicht 'verkauf_sicht' zählen sie doppelt: menge 13";
    assert!(out.contains(wanted), "{out}");
    f.change("q/tabellen/verkauf.yaml", "art:", "beschreibung: Mit Absicht neben neu\nart:");
    assert!(!f.ok(&["vorschau", "@q"]).contains("gemeinsam"));
}

#[test]
fn sheets_without_a_date_are_told_apart() {
    let f = Folder::new("places");
    let mut book = Workbook::new();
    list(&mut book, "Nord", &[&["Artikel", "Menge"], &["a1", "3"], &["A1", "4"]]);
    list(&mut book, "Süd", &[&["Artikel", "Menge"], &["a1", "5"], &["B2", "x"]]);
    book.save(f.0.join("Lager.xlsx")).unwrap();
    f.ok(&["vorschlag", "@p", "@Lager.xlsx", "--blatt", "Nord"]);
    let _ = fs::remove_dir_all(f.0.join("p"));
    let out = f.ok(&["vorschlag", "@p", "@Lager.xlsx"]);
    assert!(out.contains("sagt das Merkmal 'blatt', woher eine Zeile ist"), "{out}");
    assert!(out.contains("In 'artikel' steht ein Wert in verschiedener Schreibweise, etwa A1 und a1"), "{out}");
    f.change("p/tabellen/lager_roh.yaml", "menge: {typ: \"text\"", "menge: {typ: ganzzahl");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("Zeile 3, Spalte \"Menge\": 'x' ist kein Wert vom Typ ganzzahl (Blatt 'Süd')"));

    f.change("p/tabellen/lager_roh.yaml", "[\"Nord\", \"Süd\"]", "[Nord, Ost]");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("das Blatt 'Ost' gibt es nicht. Vorhanden sind: Nord, Süd"));
    let mut book = Workbook::new();
    list(&mut book, "Nord", &[&["Artikel", "Menge"], &["a1", "3"]]);
    list(&mut book, "Ost", &[&["Artikel", "Anzahl"], &["a1", "5"]]);
    book.save(f.0.join("p/daten/lager.xlsx")).unwrap();
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("dem Blatt 'Ost' fehlt die Spalte \"Menge\", die das Blatt 'Nord' hat"));
}

#[test]
fn what_cannot_be_decided_is_asked() {
    let f = Folder::new("asked");
    let mut book = Workbook::new();
    sales(&mut book, "A", &OLD, false);
    // One row of the same time was corrected.
    let mut new = NEW;
    new[2].2 = 7;
    sales(&mut book, "B", &new, false);
    book.save(f.0.join("Verkauf.xlsx")).unwrap();
    let out = f.ok(&["vorschlag", "@p", "@Verkauf.xlsx"]);
    assert!(out.contains("von 01.12.2025 bis 02.12.2025, 3 und 3, davon nur 2 gleich. Alle zählen. Stimmt das"), "{out}");
    assert!(!f.read("p/umrechnungen/verkauf.sql").contains("WHERE"));

    let mut book = Workbook::new();
    sales(&mut book, "Alle", &[OLD.to_vec(), NEW[3..].to_vec()].concat(), false);
    sales(&mut book, "Dezember", &OLD[2..], false);
    book.save(f.0.join("Verkauf2.xlsx")).unwrap();
    let out = f.ok(&["vorschlag", "@q", "@Verkauf2.xlsx"]);
    assert!(out.contains("3 und 3, und 3 Zeilen sind gleich. So zählen sie doppelt. Welches Blatt gilt"), "{out}");
}
