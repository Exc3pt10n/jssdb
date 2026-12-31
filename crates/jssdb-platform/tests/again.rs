//! Files that repeat what came before, and what a model tells about itself. A climbing hall, all made up.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Hall(PathBuf);

impl Hall {
    /// The visits either add up or replace each other, as `kind` says.
    fn new(kind: &str) -> Hall {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let h = Hall(std::env::temp_dir().join(format!("jssdb-again-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        let _ = fs::remove_dir_all(&h.0);
        h.write("merkmale/wand.yaml", "merkmal: wand\ntyp: text\nbezeichnung: Kletterwand\n");
        h.write("merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\nerlaubt: monate\n");
        h.write("tabellen/eintritte_roh.yaml", "tabelle: eintritte_roh\nart: rohdaten\ndatei: daten/eintritte.csv\nfelder: {wand: text, tag: datum, uhrzeit: text, betrag: 'dezimal(15,2)'}\n");
        h.write("tabellen/eintritte.yaml", &format!("tabelle: eintritte\n{kind}\naus: umrechnungen/eintritte.sql\n"));
        h.write("umrechnungen/eintritte.sql", "SELECT wand, EXTRACT(YEAR FROM tag) * 100 + EXTRACT(MONTH FROM tag) AS monat, betrag AS erloes FROM eintritte_roh");
        h.write("sichten/halle.yaml", "sicht: halle\nvereint: [eintritte]\n");
        h.write("berichte/je_wand.yaml", "bericht: je_wand\nsicht: halle\nzeilen: [wand]\nkennzahlen: [erloes]\n");
        h
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, &text.replacen(from, to, 1));
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<String> = args.iter().map(ToString::to_string).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    /// Visits `from..to`, no two alike.
    fn visits(&self, file: &str, visits: std::ops::Range<usize>) {
        let line = |i: usize| format!("Wand {},2027-{:02}-{:02},{:02}:{:02},{}.50\n", i % 7, i / 28 % 12 + 1, i % 28 + 1, i % 13 + 9, i % 60, i % 9 + 8);
        self.write(file, &std::iter::once("wand,tag,uhrzeit,betrag\n".to_string()).chain(visits.map(line)).collect::<String>());
    }
}

impl Drop for Hall {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p}\nis missing in\n{text}");
    }
}

const MOVEMENTS: &str = "art: bewegungen\nmerkmale: [wand, monat]\nkennzahlen: {erloes: {typ: 'dezimal(15,2)', bezeichnung: Erlös}}";
const SUMS: &str = "art: bestand\nschluessel: [wand, monat]\nkennzahlen: {erloes: {typ: 'dezimal(15,2)', aktualisieren: addieren, bezeichnung: Erlös}}";
const TWICE: &str = "zählt sie doppelt";

#[test]
fn a_file_that_has_everything_again_is_noticed() {
    for kind in [MOVEMENTS, SUMS] {
        let h = Hall::new(kind);
        h.visits("daten/eintritte.csv", 0..240);
        assert!(!h.ok(&["ausfuehren"]).contains(TWICE));
        h.visits("daten/eintritte.csv", 0..243);
        for command in ["vorschau", "ausfuehren"] {
            has(&h.ok(&[command]), &["Lieferung 2 enthält 240 der 240 Zeilen von Lieferung 1 noch einmal, und 'eintritte' zählt sie doppelt.",
                "tabellen/eintritte_roh.yaml um 'lieferung: vollstaendig'"]);
        }
        has(&h.ok(&["laeufe"]), &[TWICE]);
        // Following the advice makes it right.
        h.change("tabellen/eintritte_roh.yaml", "felder:", "lieferung: vollstaendig\nfelder:");
        assert!(!h.ok(&["ausfuehren"]).contains(TWICE));
        let cents: usize = (0..243).map(|i| (i % 9 + 8) * 100 + 50).sum();
        let report = h.ok(&["bericht", "je_wand"]);
        has(&report.replace('.', ""), &[&format!("{},{:02}", cents / 100, cents % 100)]);
    }
}

#[test]
fn files_beside_each_other_can_repeat_each_other_too() {
    let h = Hall::new(MOVEMENTS);
    h.change("tabellen/eintritte_roh.yaml", "eintritte.csv", "eintritte_*.csv");
    h.visits("daten/eintritte_01.csv", 0..100);
    h.visits("daten/eintritte_02.csv", 100..200);
    assert!(!h.ok(&["ausfuehren"]).contains(TWICE));
    // A window that moves on.
    h.visits("daten/eintritte_03.csv", 130..230);
    has(&h.ok(&["vorschau"]), &["Lieferung 3 enthält 70 der 100 Zeilen von Lieferung 2 noch einmal"]);
    // Large ones are compared by a sample.
    h.visits("daten/eintritte_03.csv", 0..1);
    let many = |n: usize| (0..n).map(|i| format!("Wand 1,2027-01-01,Karte {i},9.50\n")).collect::<String>();
    h.write("daten/eintritte_04.csv", &format!("wand,tag,uhrzeit,betrag\n{}", many(30_000)));
    assert!(!h.ok(&["ausfuehren"]).contains(TWICE));
    h.write("daten/eintritte_05.csv", &format!("wand,tag,uhrzeit,betrag\n{}", many(30_010)));
    has(&h.ok(&["vorschau"]), &["Lieferung 5 enthält etwa 100 % der Zeilen von Lieferung 4 noch einmal"]);
}

#[test]
fn equal_rows_that_are_normal_raise_no_alarm() {
    let h = Hall::new(MOVEMENTS);
    let day = |seed: usize| (0..150).map(|i| (i * 7919 + seed * 104_729) % 1_000_003 % 40).map(|n| format!("Wand {},2027-01-01,,{}.50\n", n % 5, n % 8 + 8)).collect::<String>();
    for seed in 1..5 {
        h.write("daten/eintritte.csv", &format!("wand,tag,uhrzeit,betrag\n{}", day(seed)));
        assert!(!h.ok(&["ausfuehren"]).contains(TWICE), "{seed}");
    }
    // Whoever replaces rows by their key counts nothing twice.
    let h = Hall::new("art: bestand\nschluessel: [wand, monat]\nkennzahlen: {erloes: {typ: 'dezimal(15,2)', aktualisieren: ueberschreiben}}");
    h.change("umrechnungen/eintritte.sql", "betrag AS erloes FROM eintritte_roh", "SUM(betrag) AS erloes FROM eintritte_roh GROUP BY wand, EXTRACT(YEAR FROM tag) * 100 + EXTRACT(MONTH FROM tag)");
    h.visits("daten/eintritte.csv", 0..240);
    h.ok(&["ausfuehren"]);
    h.visits("daten/eintritte.csv", 0..243);
    assert!(!h.ok(&["ausfuehren"]).contains(TWICE));
}

#[test]
fn other_words_and_parts_of_the_time_are_found() {
    let h = Hall::new(MOVEMENTS);
    h.visits("daten/eintritte.csv", 0..50);
    has(&h.ok(&["suche", "Umsatz", "Einnahmen", "Quartal"]), &["Umsatz: Kennzahl 'erloes' in eintritte. Heißt hier anders, prüf, ob es dasselbe meint", "Einnahmen: Kennzahl 'erloes'",
        "Quartal: 'quartal' folgt aus dem Merkmal 'monat'", "merkmale/quartal.yaml anlegen: merkmal: quartal, zeit: {aus: monat, teil: quartal}"]);
    assert!(!h.ok(&["suche", "Erlös"]).contains("Heißt hier anders"));
    // The same help where somebody has just written the word.
    h.change("berichte/je_wand.yaml", "[wand]", "[quartal]");
    h.change("berichte/je_wand.yaml", "[erloes]", "[umsatz]");
    let wrong = h.app(&["pruefen"]).unwrap_err();
    has(&wrong, &["meinst du 'erloes'?", "Es folgt aus 'monat': leg merkmale/quartal.yaml an mit 'merkmal: quartal' und 'zeit: {aus: monat, teil: quartal}'"]);
    h.write("merkmale/quartal.yaml", "merkmal: quartal\nzeit: {aus: monat, teil: quartal}\n");
    h.change("berichte/je_wand.yaml", "[umsatz]", "[erloes]");
    h.ok(&["pruefen"]);
}

#[test]
fn a_proposal_asks_for_names_that_are_there() {
    let h = Hall::new(MOVEMENTS);
    h.write("neu/kurse.csv", "Kurs,Datum,Umsatz\nVorstieg,2027-01-03,120.00\nToprope,2027-01-03,80.00\nVorstieg,2027-01-03,60.50\n");
    let file = h.0.join("neu/kurse.csv").display().to_string();
    has(&h.ok(&["vorschlag", &file]), &["Meint 'umsatz' dasselbe wie Kennzahl 'erloes' in eintritte?", "Nur ein Vorschlag, falls niemand danach gefragt hat: berichte/kurse_bericht.yaml",
        "'lieferung: vollstaendig', sonst zählen sie doppelt"]);
}

#[test]
fn what_nothing_uses_is_told() {
    let h = Hall::new(MOVEMENTS);
    let out = h.ok(&["pruefen"]);
    assert!(!out.contains("Hinweis") && !out.contains("in keinem Bericht"), "{out}");
    h.change("tabellen/eintritte.yaml", "kennzahlen: {", "kennzahlen: {besuche: ganzzahl, ");
    h.change("umrechnungen/eintritte.sql", "betrag AS erloes", "betrag AS erloes, 1 AS besuche");
    h.write("sichten/alt.yaml", "sicht: alt\nvereint: [eintritte]\n");
    has(&h.ok(&["pruefen"]), &["Hinweis: In sichten/alt.yaml, Zeile 1: 'alt' nutzt kein Bericht und keine Planung.", "Schon geladen, aber noch in keinem Bericht: besuche (Tabelle eintritte)"]);
}

#[test]
fn an_empty_text_is_called_empty() {
    let h = Hall::new(MOVEMENTS);
    h.change("tabellen/eintritte.yaml", "bezeichnung: Erlös", "einheit: \"\"");
    has(&h.app(&["pruefen"]).unwrap_err(), &["'einheit' ist leer. Schreib etwas hinein oder lass die Angabe weg"]);
}
