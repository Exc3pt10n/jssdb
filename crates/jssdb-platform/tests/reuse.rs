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
        let _ = fs::remove_dir_all(self.0.with_extension("neu"));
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
    f.ok(&["ausfuehren"]);
    f.change("strukturen/gebiete.yaml", "region: Nord", "region: West");
    has(&f.ok(&["vorschau"]), &["  Struktur gebiete: ", "  Bericht gebiete_bericht: berichte/gebiete_bericht.yaml:3\n"]);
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

impl Folder {
    /// Suggest a model for a new file, which must work.
    fn suggest(&self, name: &str, text: &str) -> String {
        let said = self.ok(&["vorschlag", &self.outside(name, text)]);
        self.ok(&["pruefen"]);
        said
    }
    /// A file that is not in the project yet.
    fn outside(&self, name: &str, text: &str) -> String {
        let folder = self.0.with_extension("neu");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(name), text).unwrap();
        folder.join(name).display().to_string()
    }
    /// All files of the model.
    fn model(&self) -> Vec<(String, String)> {
        let mut all = Vec::new();
        for folder in ["merkmale", "tabellen", "umrechnungen", "sichten", "berichte", "planungen"] {
            for f in fs::read_dir(self.0.join(folder)).unwrap() {
                let name = format!("{folder}/{}", f.unwrap().file_name().to_str().unwrap());
                all.push((name.clone(), self.read(&name)));
            }
        }
        all.sort();
        all
    }
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p}\nis missing in\n{text}");
    }
}

const MORE: &str = "\
Nr,kunde,datum,betrag,preis,status,Gewicht (kg),Liefertermin
B1,K1,2027-01-05,100.00,10.00,offen,2.5,2027-01-09
B2,K2,2027-01-07,50.00,25.00,offen,1.0,2027-01-10
B5,K3,2027-03-02,70.00,7.00,offen,3.5,2027-03-05
";

#[test]
fn a_known_file_with_more_columns_extends_its_tables() {
    let f = Folder::new(SHOP);
    f.ok(&["ausfuehren"]);
    let old = f.read("daten/bestellungen.csv");
    let said = f.suggest("bestellungen.csv", MORE);
    has(&said, &["Ergänzt:", "statt ein zweites Modell anzulegen", "In daten/bestellungen.csv liegt noch die alte Datei"]);
    assert_eq!(f.read("daten/bestellungen.csv"), old, "a delivery is not replaced");
    has(&f.read("tabellen/bestellungen_roh.yaml"), &["  status: text\n", "  gewicht_kg: {typ: \"dezimal(15,2)\", spalte: \"Gewicht (kg)\"}\n"]);
    has(&f.read("tabellen/bestellungen.yaml"), &["felder: [kunde, monat, liefertermin]", "gewicht_kg: {typ: \"dezimal(15,2)\", einheit: \"kg\", bezeichnung: \"Gewicht\"}"]);
    assert_eq!(fs::read_dir(f.0.join("tabellen")).unwrap().count(), 5, "no new table");

    // From a place that the table does not read.
    let g = Folder::new(SHOP);
    g.write("neu/bestellungen.csv", MORE);
    has(&g.ok(&["vorschlag", g.0.join("neu/bestellungen.csv").to_str().unwrap()]), &["liest daten/bestellungen.csv, nicht neu/bestellungen.csv"]);

    f.write("daten/bestellungen.csv", MORE);
    f.ok(&["ausfuehren"]);
    f.write("berichte/gewicht.yaml", "bericht: gewicht\nsicht: shop\nzeilen: [region]\nkennzahlen: [umsatz, gewicht_kg]\n");
    has(&f.ok(&["bericht", "gewicht"]), &["200,00        6,00"]);
    let again = f.app(&["vorschlag", &f.outside("bestellungen.csv", MORE)]).unwrap_err();
    has(&again, &["weitere Lieferung der Tabelle 'bestellungen_roh'"]);
}

#[test]
fn a_query_that_sums_up_is_left_alone() {
    let f = Folder::new(SHOP);
    let sql = "umrechnungen/bestellungen.sql";
    let sum = "SELECT bestellung, kunde, 202701 AS monat, SUM(betrag) AS umsatz, MAX(preis) AS preis FROM bestellungen_roh GROUP BY bestellung, kunde\n";
    f.write(sql, sum);
    let said = f.suggest("bestellungen.csv", MORE);
    has(&said, &["In die Tabelle 'bestellungen' kommen die neuen Spalten noch nicht"]);
    assert_eq!(f.read(sql), sum);
    has(&f.read("tabellen/bestellungen_roh.yaml"), &["gewicht_kg"]);
}

#[test]
fn attributes_go_to_the_master_data_that_are_there() {
    let f = Folder::new(SHOP);
    let said = f.suggest("branchen.csv", "kunde,branche\nK1,Handel\nK2,Bau\nK4,Handel\n");
    has(&said, &["statt eine zweite Beschreibung daneben zu stellen"]);
    has(&f.read("tabellen/kunden.yaml"), &["felder: [kundenname, region, branche]"]);
    assert!(!f.0.join("sichten/branchen_sicht.yaml").exists());
    f.ok(&["ausfuehren"]);
    f.write("berichte/branche.yaml", "bericht: branche\nsicht: shop\nzeilen: [branche]\nkennzahlen: [umsatz]\n");
    let shown = f.ok(&["bericht", "branche"]);
    // K1 has 100 and K2 has 50. K3 has 30 and no line in the new file.
    has(&shown, &["Handel", "100", "Bau", "50", "30"]);

    // A Merkmal without any gets them.
    has(&f.suggest("regionen.csv", "region,leitung\nNord,Anna\nSüd,Bert\n"), &["'regionen' jetzt dessen 'stammdaten'"]);
    has(&f.read("merkmale/region.yaml"), &["bezeichnung: Region\nstammdaten: regionen\n"]);

    // The same columns from elsewhere change nothing.
    let before = f.read("tabellen/kunden.yaml");
    has(&f.suggest("adressen.csv", "kunde,kundenname,region\nK1,Adler,Nord\nK2,Biber,Süd\n"), &["Ist sie eine andere Quelle für dasselbe?"]);
    assert_eq!(f.read("tabellen/kunden.yaml"), before);
}

#[test]
fn a_model_that_would_break_stays_as_it_is() {
    let f = Folder::new(SHOP);
    // Nothing can be put around this query.
    f.write("umrechnungen/kunden.sql", "SELECT kunde, kundenname, region FROM kunden_roh ORDER BY kunde LIMIT 9; -- Ende\n");
    f.ok(&["pruefen"]);
    let before = f.model();
    let said = f.suggest("branchen.csv", "kunde,branche\nK1,Handel\nK2,Bau\n");
    has(&said, &["Dort ist deshalb nichts geändert"]);
    assert!(!said.contains("Ergänzt:") && !said.contains("Ich habe"), "{said}");
    let after = f.model();
    for old in before {
        assert!(after.contains(&old), "{} was changed", old.0);
    }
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

#[test]
fn a_preview_tells_what_a_change_touches() {
    let f = Folder::new(SHOP);
    assert!(!f.ok(&["vorschau"]).contains("Geändert seit"), "nothing to compare with");
    f.ok(&["ausfuehren"]);
    assert!(!f.ok(&["vorschau"]).contains("Geändert seit"));
    let after = |f: &Folder| f.ok(&["vorschau"]).split_once("\nGeändert seit dem letzten Lauf:\n").expect("a change").1.to_string();

    // Only one column is computed in another way.
    f.change("umrechnungen/bestellungen.sql", "betrag AS umsatz", "betrag * 2 AS umsatz");
    assert_eq!(after(&f), "  \
Tabelle bestellungen: anders berechnet umsatz
Davon betroffen, bitte ansehen:
  Tabelle monatswerte, nur umsatz: umrechnungen/monatswerte.sql:1
  Sicht monate, nur umsatz: sichten/monate.yaml:2 (über monatswerte)
  Sicht shop, nur umsatz: sichten/shop.yaml:2
  Bericht nach_region: berichte/nach_region.yaml:6 (über shop)
  Bericht verlauf: berichte/verlauf.yaml:4 (über monate)
  Übersicht start: uebersichten/start.yaml:4 (über nach_region)
  Planung umsatzplan: planungen/umsatzplan.yaml:4 (über shop)
  Rolle vertrieb: rollen/vertrieb.yaml:2 (über nach_region)

Das ist nur eine Vorschau, es wurde nichts geändert.
");
    // Other rows change everything, and spaces nothing.
    f.change("umrechnungen/bestellungen.sql", "WHERE status <> 'storniert'", "");
    assert!(after(&f).starts_with("  Tabelle bestellungen: andere Zeilen\n"));
    f.write("umrechnungen/bestellungen.sql", "select bestellung, kunde,\nEXTRACT(YEAR FROM datum) * 100 + EXTRACT(MONTH FROM datum) AS monat, betrag umsatz, preis FROM bestellungen_roh WHERE status <> 'storniert' -- so\n");
    let text = f.ok(&["vorschau"]);
    assert!(!text.contains("andere Zeilen"), "{text}");

    // What extends the model touches nothing that was there.
    let f = Folder::new(SHOP);
    f.ok(&["ausfuehren"]);
    f.suggest("bestellungen.csv", MORE);
    f.write("daten/bestellungen.csv", MORE);
    f.suggest("branchen.csv", "kunde,branche\nK1,Handel\nK2,Bau\nK4,Handel\n");
    let text = after(&f);
    has(&text, &["Tabelle bestellungen: neu liefertermin, gewicht_kg\n", "Tabelle kunden: neu branche\n", "Davon ist nichts betroffen, was es schon gab."]);
    f.ok(&["ausfuehren"]);
    assert!(!f.ok(&["vorschau"]).contains("Geändert seit"));

    // Removed parts.
    fs::remove_file(f.0.join("planungen/umsatzplan.yaml")).unwrap();
    f.change("sichten/monate.yaml", "[monatswerte]", "[monatswerte, bestellungen]");
    let text = after(&f);
    has(&text, &["Planung umsatzplan: entfernt. Was dort eingegeben wurde, bleibt gespeichert", "Sicht monate: neu bei 'vereint' bestellungen", "Bericht verlauf: "]);
    assert!(!text.contains("Bericht nach_region"), "{text}");
}

#[test]
fn what_is_there_twice_is_pointed_out() {
    let f = Folder::new(SHOP);
    assert!(!f.ok(&["pruefen"]).contains("Hinweis"));
    // Some tables here are read by nobody, which is another matter.
    let twice = |f: &Folder| f.ok(&["pruefen"]).lines().filter(|l| !l.contains("liest niemand")).map(|l| format!("{l}\n")).collect::<String>();
    let only = |f: &Folder, parts: &[&str]| {
        let out = twice(f);
        assert_eq!(out.matches("Hinweis: In ").count(), 1, "{out}");
        has(&out, parts);
    };

    // The same file, whatever its capitals are.
    let raw = f.read("tabellen/kunden_roh.yaml");
    f.write("tabellen/zweite.yaml", &raw.replace("kunden_roh", "zweite").replace("kunden.csv", "K*.csv"));
    only(&f, &["Hinweis: In tabellen/zweite.yaml, Zeile 1: 'zweite' lädt dasselbe wie 'kunden_roh'"]);
    // Who says how they differ, means it.
    f.write("tabellen/zweite.yaml", &(raw.replace("kunden_roh", "zweite") + "beschreibung: Wie kunden_roh, aber nur zum Vergleich\n"));
    assert!(!twice(&f).contains("Hinweis"));
    fs::remove_file(f.0.join("tabellen/zweite.yaml")).unwrap();

    // A second table for the customers.
    f.write("tabellen/adressen.yaml", "tabelle: adressen\nart: bestand\nschluessel: [kunde]\nfelder: [region]\naus: umrechnungen/adressen.sql\n");
    f.write("umrechnungen/adressen.sql", "SELECT kunde, region FROM kunden_roh\n");
    only(&f, &["'adressen' und 'kunden' haben beide eine Zeile je kunde und haben beide region"]);
    // It is no second one if it is computed from the first.
    f.write("umrechnungen/adressen.sql", "SELECT kunde, region FROM kunden\n");
    assert!(!twice(&f).contains("Hinweis"));
    fs::remove_file(f.0.join("tabellen/adressen.yaml")).unwrap();
    fs::remove_file(f.0.join("umrechnungen/adressen.sql")).unwrap();

    // The same figure in another way, and the same column under another name.
    let sums = |how: &str| format!("SELECT kunde, SUM({how}) AS umsatz FROM bestellungen_roh AS b GROUP BY kunde\n");
    f.write("tabellen/summen.yaml", "tabelle: summen\nart: bestand\nschluessel: [kunde]\nkennzahlen:\n  umsatz: {typ: \"dezimal(15,2)\", aktualisieren: addieren}\naus: umrechnungen/summen.sql\n");
    f.write("umrechnungen/summen.sql", &sums("b.betrag"));
    assert!(!twice(&f).contains("Hinweis"), "a sum of the same is the same");
    f.write("umrechnungen/summen.sql", &sums("betrag * 1.19"));
    only(&f, &["In tabellen/summen.yaml, Zeile 5: 'umsatz' wird zweimal verschieden berechnet: 'bestellungen' mit betrag, 'summen' mit betrag * 1.19"]);
    f.write("umrechnungen/summen.sql", &sums("betrag - preis"));
    only(&f, &["'bestellungen' aus betrag, 'summen' aus betrag, preis"]);
    f.write("merkmale/kunden_nr.yaml", "merkmal: kunden_nr\ntyp: text\n");
    f.write("umrechnungen/summen.sql", &sums("betrag").replace("SELECT kunde", "SELECT kunde AS kunden_nr"));
    f.change("tabellen/summen.yaml", "[kunde]", "[kunden_nr]");
    only(&f, &["die Spalte 'kunde' aus 'bestellungen_roh' heißt hier 'kunden_nr' und in 'bestellungen' 'kunde'"]);
    // Rows that the other table leaves out can be about something else.
    f.write("umrechnungen/summen.sql", &sums("betrag").replace("SELECT kunde", "SELECT kunde AS kunden_nr").replace("GROUP", "WHERE status = 'storniert' GROUP"));
    only(&f, &["klingen nach demselben Merkmal"]);
    fs::remove_file(f.0.join("tabellen/summen.yaml")).unwrap();
    fs::remove_file(f.0.join("umrechnungen/summen.sql")).unwrap();
    only(&f, &["'kunden_nr' und 'kunde' klingen nach demselben Merkmal"]);
    fs::remove_file(f.0.join("merkmale/kunden_nr.yaml")).unwrap();

    // One name for two formulas.
    f.write("berichte/zwei.yaml", "bericht: zwei\nsicht: shop\nzeilen: [region]\nkennzahlen: [umsatz]\nberechnet:\n  anteil: 100*umsatz/umsatz\n");
    assert!(!twice(&f).contains("Hinweis"));
    f.change("berichte/zwei.yaml", "100*", "");
    only(&f, &["In berichte/zwei.yaml, Zeile 6: 'anteil' rechnet hier anders als im Bericht 'nach_region'"]);
}

#[test]
fn new_figures_can_join_a_view_that_is_there() {
    let f = Folder::new(SHOP);
    let said = f.suggest("rueckgaben.csv", "Vorgang;kunde;Gewicht\nR7;K1;1,5\nR9;K3;2,5\n");
    has(&said, &["neben denen aus der Sicht 'shop' zeigen? Gemeinsam ist: kunde. Dann ergänze in sichten/shop.yaml bei 'vereint' die Tabelle 'rueckgaben'"]);
    has(&f.suggest("kreditrahmen.csv", "kunde;Betrag\nK1;100,50\nK2;20,50\nK3;70,00\n"), &["Beschreiben ihre Zahlen 'kunde' selbst"]);
}

/// An animal shelter: what its files have in common is found, though they write it in different ways.
#[test]
fn things_are_known_again_however_a_file_writes_them() {
    let f = Folder::new("");
    let suggest = |file: &str, text: &str| f.suggest(file, text);
    suggest("pfleger.csv", "Pfleger;Name\n00101;Ada\n00102;Ben\n00103;Cem\n00104;Dora\n");
    // Codes of stations are texts, because one of them has a letter.
    suggest("stationen.csv", "Station;Haus\nE10;Nord\n410;Nord\n420;Ost\n430;Ost\n");
    let out = suggest("boxen.csv", "Box;Bezeichnung;Station;Fläche\nB1;Eingang links;410;4,5\nB2;Eingang rechts;420;5\nB3;Garten;430;5\n");
    // These numbers are stations, and a name of a box is not the name of anything else.
    assert!(f.read("tabellen/boxen_roh.yaml").contains("station: {typ: \"text\"") && !out.contains("anderer Bedeutung"), "{out}");
    assert!(f.read("merkmale/box.yaml").contains("stammdaten: boxen\ntext: boxen_bezeichnung\n"));
    assert!(f.read("merkmale/pfleger.yaml").contains("stammdaten: pfleger\ntext: pfleger_name\n"));
    let out = suggest("tiere.csv", "Tier;Bezeichnung;Gewicht\nT1;Kater Leo;4,5\nT2;Hündin Mia;20\n");
    assert!(!out.contains("Gemeinsam ist"), "{out}");

    let feeding = "Datum;Tier;Betreuer-Nr;Menge\n01.03.2030;T1;101;200\n01.03.2030;T2;102;900\n02.03.2030;T1;103;210\n02.03.2030;T2;104;880\n";
    let out = suggest("fuetterung.csv", feeding);
    has(&out, &["\"Betreuer-Nr\" dasselbe wie das Merkmal 'pfleger'", "LPAD(\"betreuer_nr\", 5, '0') AS \"pfleger\""]);
    // Nobody answered, so the next file with it asks again.
    let out = suggest("dienste.csv", "Datum;Betreuer-Nr;Stunden\n01.03.2030;101;8,5\n01.03.2030;102;4\n02.03.2030;103;8\n02.03.2030;104;7,5\n");
    has(&out, &["Das Merkmal 'betreuer_nr' gibt es schon, aber ohne Stammdaten. Ist es dasselbe wie 'pfleger'?"]);
    // What it says works.
    for (table, view) in [("fuetterung", "fuetterung_sicht"), ("dienste", "dienste_sicht")] {
        f.change(&format!("umrechnungen/{table}.sql"), "\"betreuer_nr\"", "LPAD(\"betreuer_nr\", 5, '0') AS \"pfleger\"");
        f.change(&format!("tabellen/{table}.yaml"), "betreuer_nr", "pfleger");
        f.write("berichte/wer.yaml", &format!("bericht: wer\nsicht: {view}\nzeilen: [pfleger]\nkennzahlen: [{}]\n", if table == "dienste" { "stunden" } else { "menge" }));
        let _ = fs::remove_file(f.0.join(format!("berichte/{table}_bericht.yaml")));
        let _ = fs::remove_file(f.0.join(format!("planungen/{table}_planung.yaml")));
    }
    fs::remove_file(f.0.join("merkmale/betreuer_nr.yaml")).unwrap();
    f.ok(&["ausfuehren"]);
    has(&f.ok(&["bericht", "wer"]), &["00101 Ada", "8,5"]);
    has(&f.ok(&["suche", "Zeichnung"]), &["Zeichnung: Merkmal 'boxen_bezeichnung' in boxen"]);
}

/// A proposal never leaves a project behind that does not work.
#[test]
fn a_proposal_that_does_not_fit_leaves_nothing() {
    let f = Folder::new(SHOP);
    f.write("berichte/monatsenden.yaml", "bericht: monatsenden\nsicht: shop\nzeilen: [region]\nkennzahlen: [umsatz]\nverlauf: {schritt: monat, anzahl: 3}\n");
    f.ok(&["pruefen"]);
    let out = f.suggest("inventur.csv", "Stichtag;Regal;Menge\n31.01.2030;R1;5\n28.02.2030;R1;6\n31.01.2030;R2;7\n");
    has(&out, &["Deshalb nenne ich die neue Spalte 'inventur_stichtag'", "menge ({letzter: inventur_stichtag})"]);
    f.ok(&["pruefen"]);

    // A name that the model uses for something else, which only the whole model knows.
    f.write("hierarchien/lage.yaml", "hierarchie: lage\nmerkmal: region\nbaum:\n  Alle: [Nord]\n");
    f.ok(&["pruefen"]);
    let files = |f: &Folder| ["merkmale", "tabellen", "umrechnungen", "sichten", "berichte", "planungen", "daten"].map(|d| fs::read_dir(f.0.join(d)).map_or(0, Iterator::count));
    let before = files(&f);
    let from = f.0.with_extension("neu");
    fs::create_dir_all(&from).unwrap();
    fs::write(from.join("flaechen.csv"), "Lage;Miete\nMitte;5\nRand;3\n").unwrap();
    let e = f.app(&["vorschlag", &from.join("flaechen.csv").display().to_string()]).unwrap_err();
    fs::remove_dir_all(&from).unwrap();
    has(&e, &["deshalb wurde nichts angelegt"]);
    assert_eq!(files(&f), before);
    f.ok(&["pruefen"]);
}

/// If a file has nothing but amounts, one of them has to say what a row is. It gets a name of its own then.
#[test]
fn an_amount_that_becomes_a_key_does_not_take_the_name_of_a_figure() {
    let f = Folder::new(SHOP);
    let out = f.suggest("staffel.csv", "Umsatz;Nachlass\n10,5;1,5\n20,5;2,5\n50,5;4,5\n");
    has(&out, &["Ich nehme 'staffel_umsatz'"]);
    f.ok(&["pruefen"]);
    f.ok(&["ausfuehren"]);
    has(&f.read("merkmale/staffel_umsatz.yaml"), &["merkmal: staffel_umsatz"]);
}

/// A tree without names does not care what the `Merkmal` with the name for names is.
#[test]
fn a_tree_does_not_need_names() {
    let f = Folder::new("== merkmale/bezeichnung.yaml\nmerkmal: bezeichnung\ntyp: datum\n");
    let out = f.suggest("teile.csv", "Teil;Darüber;Menge\nT0;;1,5\nT1;T0;2,5\nT2;T0;3,5\nT3;T1;4,5\n");
    has(&out, &["hierarchien/teile_struktur.yaml"]);
    f.ok(&["ausfuehren"]);
    // One that has them does.
    f.change("tabellen/teile_baum.yaml", "felder: [eltern]", "felder: [eltern, bezeichnung]");
    has(&f.app(&["pruefen"]).unwrap_err(), &["alle vom Typ text"]);
}
