//! Finding what a model has already, and extending it.

use jssdb_platform::Assistant;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Folder(PathBuf);

impl Folder {
    /// Shop orders with customers and goods, as text: `== file` before each content.
    fn new(files: &str) -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let f = Folder(std::env::temp_dir().join(format!("jssdb-reuse-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        let _ = fs::remove_dir_all(&f.0);
        for part in files.replace("\r\n", "\n").split("== ").skip(1) {
            let (name, text) = part.split_once('\n').unwrap();
            f.write(name, text);
        }
        f
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, &text.replacen(from, to, 1));
    }
    /// The second argument is the project.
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
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const SHOP: &str = include_str!("shop.txt");

#[test]
fn a_catalogue_tells_what_there_is() {
    let f = Folder::new(SHOP);
    f.ok(&["pruefen"]);
    let all = f.ok(&["katalog"]);
    for line in [
        "  kunde text: Kunde, Stammdaten: kunden. Wer bestellt und bezahlt",
        "  umsatz dezimal(15,2) in €: Umsatz, Summe. Ohne Steuer, auch Erlös genannt; in bestellungen (je bestellung), monatswerte (je region, monat)",
        "  preis dezimal(15,2): preis, Durchschnitt; in bestellungen (je bestellung)",
        "  bestellungen, Bestand je bestellung; Felder: kunde, monat; Kennzahlen: umsatz dezimal(15,2), preis dezimal(15,2); aus umrechnungen/bestellungen.sql (bestellungen_roh)",
        "  nach_region \"Umsatz nach Region\" auf shop; Zeilen: region; Spalten: monat; Kennzahlen: umsatz; berechnet: anteil",
        "  start: Shop; Berichte: nach_region",
    ] {
        assert!(all.lines().any(|l| l == line), "{line}\nis missing in\n{all}");
    }
}

#[test]
fn what_depends_on_a_part_is_told() {
    let f = Folder::new(SHOP);
    let show = |name: &str| f.ok(&["verwendung", name]);
    assert_eq!(show("bestellungen_roh.betrag"), "\
Spalte betrag in: Tabelle bestellungen_roh
Davon hängt ab:
  Tabelle bestellungen, nur umsatz: umrechnungen/bestellungen.sql:2
  Tabelle monatswerte, nur umsatz: umrechnungen/monatswerte.sql:1 (über bestellungen)
  Sicht monate, nur umsatz: sichten/monate.yaml:2 (über monatswerte)
  Sicht shop, nur umsatz: sichten/shop.yaml:2 (über bestellungen)
  Bericht nach_region: berichte/nach_region.yaml:6 (über shop)
  Bericht verlauf: berichte/verlauf.yaml:4 (über monate)
  Übersicht start: uebersichten/start.yaml:4 (über nach_region)
  Planung umsatzplan: planungen/umsatzplan.yaml:4 (über shop)
  Rolle vertrieb: rollen/vertrieb.yaml:2 (über nach_region)
");
    // Nobody shows it but a column of its own, though the row stays.
    assert_eq!(show("bestellungen.preis"), "Spalte preis in: Tabelle bestellungen\nBeruht auf: bestellungen_roh.preis\nDavon hängt ab:\n  Sicht shop, nur preis: sichten/shop.yaml:2\n");
    // An attribute reaches reports and stored tables, but not those that only have the customer.
    let region = show("kunden.region");
    assert!(region.contains("Tabelle monatswerte: umrechnungen/monatswerte.sql:1\n") || region.contains("Tabelle monatswerte, nur region"), "{region}");
    assert!(region.contains("Bericht nach_region") && !region.contains("Planung") && !region.contains("Tabelle bestellungen"), "{region}");
    // A condition decides about every row.
    assert!(show("bestellungen_roh.status").contains("  Tabelle bestellungen: umrechnungen/bestellungen.sql:3\n"));
    assert_eq!(show("start"), "Übersicht start: uebersichten/start.yaml\nBeruht auf: Bericht nach_region\nDavon hängt nichts ab.\n");
    let trait_ = show("region");
    assert!(trait_.contains("Tabelle kunden, nur region") && trait_.contains("Rolle vertrieb"), "{trait_}");
    assert!(f.app(&["verwendung", "umsaz"]).unwrap_err().contains("meinst du 'umsatz'?"));
    assert!(f.app(&["verwendung", "kunden.regio"]).unwrap_err().contains("meinst du 'region'?"));

    // With mistakes in the model, what remains is told.
    f.write("berichte/verlauf.yaml", "bericht: verlauf\nsicht: monat\n");
    let some = show("bestellungen_roh.betrag");
    assert!(some.starts_with("Achtung: Das Modell hat") && some.contains("Bericht nach_region"), "{some}");
}

/// Lines of their own select by `Merkmale` that the report does not name itself.
#[test]
fn lines_of_a_structure_depend_on_what_they_select() {
    let f = Folder::new(SHOP);
    f.write("strukturen/gebiete.yaml", "struktur: gebiete\nbezeichnung: Gebiete\nzeilen:\n  norden: {auswahl: {region: Nord}}\n  rest: {auswahl: {monat: 202601}}\n  alles: {formel: norden + rest}\n");
    f.write("berichte/gebiete_bericht.yaml", "bericht: gebiete_bericht\nsicht: shop\nzeilen: [gebiete]\nkennzahlen: [umsatz]\n");
    f.ok(&["pruefen"]);
    assert_eq!(f.ok(&["verwendung", "gebiete"]), "\
Struktur gebiete: strukturen/gebiete.yaml
Beruht auf: Merkmal monat, Merkmal region
Davon hängt ab:
  Bericht gebiete_bericht: berichte/gebiete_bericht.yaml:3
");
    let region = f.ok(&["verwendung", "kunden.region"]);
    assert!(region.contains("  Bericht gebiete_bericht: berichte/gebiete_bericht.yaml:3 (über shop)\n"), "{region}");
    assert!(f.ok(&["verwendung", "region"]).contains("  Struktur gebiete: strukturen/gebiete.yaml:4\n"));
    let all = f.ok(&["katalog"]);
    assert!(all.contains("\nStrukturen:\n  gebiete über monat, region: Gebiete; Zeilen: norden, rest, alles\n"), "{all}");
    // A period that is called like a Merkmal begins as that one says.
    f.write("merkmale/gj.yaml", "merkmal: gj\nzeit: {aus: monat, teil: jahr, beginnt: 4}\n");
    f.write("berichte/lauf.yaml", "bericht: lauf\nsicht: shop\nzeilen: [region]\nkennzahlen: [umsatz]\nfilter:\n  monat: {zeitraum: gj, bis: stichtag}\n");
    let used = f.ok(&["verwendung", "gj"]);
    assert!(used.contains("  Bericht lauf: berichte/lauf.yaml:6\n"), "{used}");
}

#[test]
fn a_wish_is_compared_with_the_model() {
    let f = Folder::new(SHOP);
    let search = |words: &[&str]| f.ok(&[&["suche"], words].concat());
    let has = |text: &str, lines: &[&str]| lines.iter().for_each(|l| assert!(text.lines().any(|t| t.trim() == *l), "{l}\nis missing in\n{text}"));

    let text = search(&["Erlös, Region", "Betrag"]);
    has(&text, &["Erlös: Kennzahl 'umsatz' in bestellungen, monatswerte. Ohne Steuer, auch Erlös genannt", "Region: Merkmal 'region' in kunden, monatswerte",
        "Betrag: Kennzahl 'umsatz' in bestellungen, monatswerte. Ohne Steuer, auch Erlös genannt", "Sicht 'shop' hat alles, was schon da ist",
        "Der Bericht 'nach_region' zeigt das schon alles (berichte/nach_region.yaml)"]);
    assert!(!text.contains("ergänzen") && !text.contains("Fehlt"), "{text}");

    // In the file, but not in the model. And something that nobody has.
    let text = search(&["Versandart", "Retouren", "Kunden-Nr", "Regionalleiter"]);
    has(&text, &["Kunden-Nr: Merkmal 'kunde' in bestellungen, kunden. Wer bestellt und bezahlt",
        "Versandart: Spalte \"Versandart\" in daten/bestellungen.csv, wird bisher nicht gelesen",
        "1. tabellen/bestellungen_roh.yaml, unter 'felder': versandart: {typ: \"text\", spalte: \"Versandart\"}. In Lieferungen, die nur noch in der Datenbank stehen, bleibt die Spalte leer",
        "4. umrechnungen/bestellungen.sql: 'versandart' mit ausgeben", "Fehlt:", "Retouren", "Regionalleiter. Ähnlich heißen: region"]);

    // The steps lead to a model that has it.
    f.change("tabellen/bestellungen_roh.yaml", "  status: text\n", "  status: text\n  versandart: {typ: \"text\", spalte: \"Versandart\"}\n");
    f.write("merkmale/versandart.yaml", "merkmal: versandart\ntyp: text\nbezeichnung: Versandart\n");
    f.change("tabellen/bestellungen.yaml", "[kunde, monat]", "[kunde, monat, versandart]");
    f.change("umrechnungen/bestellungen.sql", "preis\n", "preis, versandart\n");
    has(&search(&["Versandart", "Umsatz"]), &["Versandart: Merkmal 'versandart' in bestellungen", "Sicht 'shop' hat alles, was schon da ist"]);

    // Loaded, but not further. A month is there, the day is not.
    let text = search(&["Status", "Datum"]);
    has(&text, &["Status: Spalte 'status' der Rohdaten 'bestellungen_roh', geht bisher nicht weiter", "Datum: Merkmal 'monat' in bestellungen, monatswerte",
        "Datum: Spalte 'datum' der Rohdaten 'bestellungen_roh', steht so in keiner Tabelle dahinter"]);

    // Elsewhere in the model: figures of another table, and what a table says about its key.
    f.write("merkmale/versender.yaml", "merkmal: versender\ntyp: text\n");
    f.write("tabellen/versand.yaml", "tabelle: versand\nart: bestand\nschluessel: [versandart]\nfelder: [versender]\naus: umrechnungen/versand.sql\n");
    f.write("umrechnungen/versand.sql", "SELECT versandart, MIN(kunde) AS versender FROM bestellungen GROUP BY versandart");
    f.write("tabellen/besuche.yaml", "tabelle: besuche\nart: bewegungen\nmerkmale: [kunde]\nkennzahlen: {besuche: ganzzahl}\naus: umrechnungen/besuche.sql\n");
    f.write("umrechnungen/besuche.sql", "SELECT kunde, 1 AS besuche FROM kunden");
    has(&search(&["Versender", "Besuche", "Umsatz", "Monat"]), &["Sicht 'shop' hat am meisten davon",
        "Versender fehlt dort. merkmale/versandart.yaml: 'stammdaten: versand' ergänzen. Dann kennt es jeder Bericht mit 'versandart'",
        "Besuche fehlt dort. sichten/shop.yaml: 'besuche' bei 'vereint' ergänzen. Gemeinsam sind: kunde, kundenname, region. Leer bliebe dort: versender, monat"]);
}

#[test]
fn assistants_can_ask_too() {
    let f = Folder::new(SHOP);
    let search = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"suche","arguments":{"begriffe":"Umsatz, Versandart"}}}"#;
    let mut out = Vec::new();
    Assistant::new(&f.0, None, Vec::new()).unwrap().serve(search.as_bytes(), &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    // Files are none of their business.
    assert!(text.contains("Kennzahl 'umsatz'") && text.contains("Fehlt:\\n  Versandart") && !text.contains("daten/"), "{text}");
    let ask = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"verwendung","arguments":{"name":"kunde"}}}"#;
    let mut out = Vec::new();
    Assistant::new(&f.0, None, Vec::new()).unwrap().serve(ask.as_bytes(), &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("Merkmal kunde: merkmale/kunde.yaml"));
}

fn repairs(first: i64, year: i32, who: &[&str]) -> String {
    let line = |(i, k): (usize, &&str)| format!("{};{k};0{}.03.{year};{},50\n", first + i as i64, i % 9 + 1, 10 * (i + 1) + year as usize % 7);
    format!("Auftragsnummer;Werkstatt;Datum;Kosten\n{}", who.iter().enumerate().map(line).collect::<String>())
}

#[test]
fn numbers_that_begin_again_replace_nothing() {
    let f = Folder::new(SHOP);
    let suggest = |name: &str, text: &str| {
        f.write(&format!("daten/{name}"), text);
        f.ok(&["vorschlag", f.0.join("daten").join(name).to_str().unwrap()])
    };
    let said = suggest("Reparaturen 2030.csv", &repairs(1, 2030, &["Ost", "West", "Ost", "Mitte", "West"]));
    assert!(said.contains("Die Nummern in 'auftragsnummer' beginnen bei 1") && said.contains("eindeutig durch: dateijahr, auftragsnummer"), "{said}");
    f.ok(&["ausfuehren"]);
    f.write("daten/Reparaturen 2031.csv", &repairs(1, 2031, &["West", "Mitte"]));
    let run = f.ok(&["ausfuehren"]);
    assert!(run.contains("reparaturen: 7 Zeilen (vorher 5), 2 Zeilen neu, 0 geändert") && !run.contains("Beginnen die Nummern"), "{run}");

    // A model without the year tells what happens, at once and with a file that comes later.
    f.change("tabellen/reparaturen_roh.yaml", "  dateijahr: {typ: ganzzahl, aus_dateiname: ja}\n", "");
    f.change("tabellen/reparaturen.yaml", "dateijahr, ", "");
    f.change("umrechnungen/reparaturen.sql", "  \"dateijahr\",\n", "");
    let run = f.ok(&["ausfuehren"]);
    assert!(run.contains("2 Zeilen späterer Lieferungen haben ältere mit demselben Schlüssel (auftragsnummer) ersetzt"), "{run}");
    f.write("daten/Reparaturen 2032.csv", &repairs(1, 2032, &["Nord", "Ost", "West", "Nord", "Mitte", "Ost", "Ost", "West", "Ost", "Ost", "West", "Ost"]));
    let run = f.ok(&["ausfuehren"]);
    assert!(run.contains("5 Zeilen späterer Lieferungen haben"), "{run}");
    // One more file that corrects a row and brings new ones is as usual.
    let old = repairs(1, 2032, &["Nord", "Ost", "West", "Nord", "Mitte", "Ost", "Ost", "West", "Ost", "Ost", "West", "Süd", "Ost"]);
    f.write("daten/Reparaturen 2033.csv", &old);
    let run = f.ok(&["ausfuehren"]);
    assert!(run.contains("1 Zeilen neu, 12 geändert") && !run.contains("Beginnen die Nummern"), "{run}");

    // Months, a text before the number, and numbers that go on.
    let said = suggest("Pannen_2030-04.csv", "Fall;Ort;Tag\nP-001;Ulm;01.04.2030\nP-002;Kiel;02.04.2030\nP-003;Ulm;02.04.2030\n");
    assert!(said.contains("eindeutig durch: dateizeitraum, fall"), "{said}");
    // A list of things may be the same ones in each file.
    let said = suggest("Teile 2030.csv", "Teile-Nr;Bezeichnung\n1;Rahmen\n2;Sattel\n3;Klingel\n");
    assert!(said.contains("Meint die nächste Datei mit denselben Nummern dasselbe?") && f.read("merkmale/teile_nr.yaml").contains("stammdaten: teile"), "{said}");
    let said = suggest("Kontrollen 2030.csv", &repairs(5001, 2030, &["Ost", "West", "Ost"]).replace("Auftragsnummer", "Kontrolle"));
    assert!(!said.contains("beginnen bei 1"), "{said}");
    f.ok(&["pruefen"]);
    f.ok(&["ausfuehren"]);
}
