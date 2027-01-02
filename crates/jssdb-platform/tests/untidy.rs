//! Files as SAP, Excel and people deliver them. Each is either read right or something is said about it. Nothing
//! may come in wrong in silence, so whoever finds such a file adds it here.

use rust_xlsxwriter::{Formula, Workbook};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("jssdb-untidy-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("p/daten")).unwrap();
        Folder(dir)
    }
    fn write(&self, file: &str, text: impl AsRef<[u8]>) {
        fs::write(self.0.join(file), text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = self.read(file);
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, text.replacen(from, to, 1));
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let path = |a: &&str| a.strip_prefix('@').map_or(a.to_string(), |p| self.0.join(p).display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args.iter().map(path).collect::<Vec<_>>(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn run(&self) -> Result<String, String> {
        self.app(&["ausfuehren", "@p"])
    }
    fn query(&self, sql: &str) -> Vec<String> {
        let store = jssdb_persist::Store::open(self.0.join("p/datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        r.rows.iter().map(show).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

enum Then<'a> {
    /// All columns of the first delivery, in this order.
    Loads(&'a [&'a str]),
    /// The run stops and says this.
    Stops(&'a str),
    /// There is not even a proposal.
    Refuses(&'a str),
}
use Then::{Loads, Refuses, Stops};

/// Propose a model for the file and load it. `asks` has parts of the questions, each of them another one.
fn check(what: &str, ending: &str, bytes: &[u8], asks: &[&str], then: &Then) -> Folder {
    let f = Folder::new();
    let file = format!("p/daten/posten.{ending}");
    f.write(&file, bytes);
    let out = match (f.app(&["vorschlag", "@p", &format!("@{file}")]), then) {
        (Err(e), Refuses(why)) => {
            assert!(e.contains(why), "{what}: {e}");
            return f;
        }
        (Ok(out), Refuses(_)) => panic!("{what}: {out}"),
        (out, _) => out.unwrap_or_else(|e| panic!("{what}: {e}")),
    };
    for a in asks {
        assert!(out.contains(a), "{what} lacks {a}: {out}");
    }
    // What is read without a question must not be asked about by accident.
    let odd = ["vermutlich", "wohl", "Ich lasse", "nicht in einer Schreibweise", "andere Spalten", "nur eine Spalte", "Dezimalzeichen", "zum Beispiel", "ist leer"];
    if asks.is_empty() {
        assert!(!odd.iter().any(|o| out.contains(o)), "{what}: {out}");
    }
    match (f.run(), then) {
        (Ok(_), Loads(rows)) => {
            let fields = f.read("p/tabellen/posten_roh.yaml");
            let names: Vec<&str> = fields.split_once("felder:\n").unwrap().1.lines().map(|l| l.trim().split(':').next().unwrap()).collect();
            assert_eq!(f.query(&format!("SELECT {} FROM posten_roh", names.join(", "))), *rows, "{what}");
        }
        (Err(e), Stops(why)) => assert!(e.contains(why), "{what}: {e}"),
        (Ok(out), _) => panic!("{what}: {out}"),
        (Err(e), _) => panic!("{what}: {e}"),
    }
    f
}

fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

fn latin(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(c).unwrap()).collect()
}

const PAGES: &str = "01.02.2026              Dynamische Listausgabe                 1

---------------------------------------------
| |BuKr|Konto     |Buch.dat. |        Betrag|
---------------------------------------------
| |1000|0000400000|01.02.2026|      1.250,50 |
| |1000|0000400010|02.02.2026|        100,00-|
|*|1000|          |          |      1.150,50 |
---------------------------------------------
01.02.2026              Dynamische Listausgabe                 2

---------------------------------------------
| |BuKr|Konto     |Buch.dat. |        Betrag|
---------------------------------------------
| |2000|0000400000|00.00.0000|         50,00 |
|*|2000|          |          |         50,00 |
---------------------------------------------
|**|   |          |          |      1.200,50 |
---------------------------------------------
";

#[test]
fn text_files() {
    let plain: &Then = &Loads(&["A|5|1.50", "B|7|2.50"]);
    let titled = "Die Überschriften stehen vermutlich in Zeile 4, darüber ein Titel";
    for (what, bytes, asks, then) in [
        ("a list of SAP on two pages", PAGES.into(), &["Zeile 4, darüber ein Titel", "Zeilen 8 (\"*\"), 16 (\"*\"), 18 (\"**\") sind jeweils wohl die Summe"][..],
            &Loads(&["1000|0000400000|2026-02-01|1250.50", "1000|0000400010|2026-02-02|-100.00", "2000|0000400000|NULL|50.00"])),
        ("UTF-16 with a mark", [&[0xff, 0xfe][..], &utf16("Ort\tMenge\nKöln\t5\n北\t7\n")].concat(), &[], &Loads(&["Köln|5", "北|7"])),
        ("UTF-16 without one", utf16("Ort\tMenge\nKöln\t5\nBonn\t7\n"), &[], &Refuses("UTF-16 ohne Kennzeichen")),
        ("lines of the Mac", b"Ort;Menge;Wert\rA;5;1,50\rB;7;2,50\r".to_vec(), &[], plain),
        ("lines that end twice", b"Ort;Menge;Wert\r\r\nA;5;1,50\r\r\nB;7;2,50\r\r\n".to_vec(), &[], plain),
        ("the separator in the first line", "\u{feff}sep=;\r\nOrt;Menge;Wert\r\nA;5;1,50\r\nB;7;2,50\r\n".into(), &[], plain),
        ("titles in cells", "Umsatzbericht;;\nStand: 01.02.2026;;\n;;\nOrt;Menge;Wert\nA;5;1,50\nB;7;2,50\n".into(), &[titled], plain),
        ("titles alone", "Umsatzbericht\nStand: 01.02.2026\n\nOrt;Menge;Wert\nA;5;1,50\nB;7;2,50\n".into(), &[titled], plain),
        ("separators at the end", "Ort;Menge;Wert;\nA;5;1,50;\nB;7;2,50;\n".into(), &[], plain),
        ("only behind the values", "Ort;Menge;Wert\nA;5;1,50;;\nB;7;2,50\n".into(), &[], plain),
        ("only behind the headings", "Ort;Menge;Wert;;\nA;5;1,50\nB;7;2,50\n".into(), &[], plain),
        ("the end of a file in DOS", "Ort;Menge;Wert\nA;5;1,50\nB;7;2,50\n\x1a".into(), &[], plain),
        ("lines under the headings", "Ort;Menge;Wert\n---;-----;----\nA;5;1,50\nB;7;2,50\n".into(), &[], plain),
        ("files put together", "Ort;Menge;Wert\nA;5;1,50\n\u{feff}Ort;Menge;Wert\nB;7;2,50\n".into(), &["nur die Überschriften wiederholen"], plain),
        ("a note at the end", "Ort;Menge;Wert\nA;5;1,50\nB;7;2,50\n2 Zeilen selektiert\n".into(), &["Zeile 4 hat andere Spalten"], &Stops("Zeile 4: 1 Werte statt 3")),
        ("a separator in a text", "Ort;Menge;Wert\nA;5;1,50\nB;7;2,50\nC;D;7;2,50\n".into(), &["Zeile 4 hat andere Spalten"], &Stops("Zeile 4: 4 Werte statt 3")),
        ("a line that was cut", "Ort;Menge;Wert\nA;5;1,50\nB;7;2,50\nC;7".into(), &["Zeile 4 hat andere Spalten"], &Stops("Zeile 4: 2 Werte statt 3")),
        ("a column without a heading", "Ort;;Wert\nA;x;1,50\nB;y;2,50\n".into(), &["Spalte 2 hat keine Überschrift, aber Werte, zum Beispiel \"x\""], &Loads(&["A|1.50", "B|2.50"])),
        ("a heading twice", "Ort;Wert;Wert\nA;5;1,50\nB;7;2,50\n".into(), &[], &Refuses("die Überschrift \"Wert\" kommt mehrfach vor")),
        ("a heading in two lines", "Ort;Menge;\"Wert\n(EUR)\"\nA;5;1,50\nB;7;2,50\n".into(), &[], plain),
        ("inches", "Ort;Rohr\nA;\"2\" lang\"\nB;x\n".into(), &[], &Refuses("Zeile 2: nach einem schließenden Anführungszeichen")),
        ("nothing", Vec::new(), &[], &Refuses("die Datei ist leer")),
        ("only headings", "Ort;Menge\n".into(), &[], &Refuses("mindestens eine Zeile mit Werten")),
        ("a workbook by another name", book(&[&["Ort"], &["A"]]), &[], &Refuses("Dann gib ihr die Endung .xlsx")),
        ("sentences", "Bemerkung\nGut, aber teuer\nSchlecht, und teuer\nNa ja\n".into(), &["nur eine Spalte"], &Loads(&["Gut, aber teuer", "Schlecht, und teuer", "Na ja"])),
    ] {
        check(what, "csv", &bytes, asks, then);
    }
}

#[test]
fn old_character_sets() {
    let text = "Ort;Menge\nKöln;5\nFürth;7\n";
    let then = &Loads(&["Köln|5", "Fürth|7"]);
    check("Windows-1252", "csv", &latin(text), &["dann steht dort zum Beispiel \"Köln\""], then);
    // What DOS has for ö and ü.
    let dos: Vec<u8> = text.chars().map(|c| match c { 'ö' => 0x94, 'ü' => 0x81, c => c as u8 }).collect();
    check("DOS", "csv", &dos, &[], &Refuses("kommt sie aus einem alten Programm (DOS"));
    check("DOS without ü", "csv", b"Ort;Menge\nK\x94ln;5\nBonn;7\n", &["zum Beispiel \"K”ln\". Sind die Umlaute richtig?"], &Loads(&["K”ln|5", "Bonn|7"]));
    let twice: String = text.bytes().map(char::from).collect();
    let f = check("UTF-8 twice", "csv", twice.as_bytes(), &["In der Spalte \"Ort\" sind Umlaute zerstört, zum Beispiel \"KÃ¶ln\""], &Loads(&["KÃ¶ln|5", "FÃ¼rth|7"]));
    f.write("p/daten/posten.csv", format!("{twice}KÃ¶nig;8\n"));
    assert!(f.run().unwrap().contains("Achtung: daten/posten.csv: In der Spalte \"Ort\" sind Umlaute zerstört, zum Beispiel \"KÃ¶ln\" in Zeile 2 und in 2 weiteren"));

    // The next delivery has another one than the model says.
    for next in ["Ort;Menge\nMünchen;9\n".into(), [&[0xff, 0xfe][..], &utf16("Ort;Menge\nMünchen;9\n")].concat(), "\u{feff}Ort;Menge\nMünchen;9\n".into()] {
        let f = check("Windows-1252", "csv", &latin(text), &[""], then);
        f.write("p/daten/posten.csv", &next);
        f.run().unwrap();
        assert_eq!(f.query("SELECT ort FROM posten_roh WHERE menge = 9"), ["München"]);
    }
    let f = check("UTF-8", "csv", text.as_bytes(), &[], then);
    f.write("p/daten/posten.csv", latin("Ort;Menge\nMünchen;9\n"));
    assert!(f.run().unwrap_err().contains("vielleicht hilft zeichensatz: windows-1252"));
}

#[test]
fn values() {
    for (what, text, asks, then) in [
        ("amounts of SAP", "Konto;Betrag\nA;100,00-\nB; 1.250,50 \nC;+1,5\n", &[][..], &Loads(&["A|-100.00", "B|1250.50", "C|1.50"])),
        ("no day in SAP", "Konto;Datum;Zeit\nA;01.02.2026;01.02.2026 10:00:00\nB;00.00.0000;00.00.0000 00:00:00\n", &[], &Loads(&["A|2026-02-01|2026-02-01 10:00:00", "B|NULL|NULL"])),
        ("codes of zeros", "Konto;Code\nA;00000000\nB;00000000\n", &[], &Loads(&["A|00000000", "B|00000000"])),
        ("brackets for less than nothing", "Konto;Betrag\nA;(100,00)\nB;50,00\nC;2,00\n", &["nicht in einer Schreibweise, zum Beispiel \"(100,00)\""], &Loads(&["A|(100,00)", "B|50,00", "C|2,00"])),
        ("numbers that Excel has shortened", "EAN;Menge\n4,00123E+12;5\n4,00123E+12;7\n", &["hat Excel lange Nummern gekürzt, zum Beispiel \"4,00123E+12\""], &Loads(&["4,00123E+12|5", "4,00123E+12|7"])),
        ("days as numbers", "Konto;Datum;Betrag\nA;46054;5,00\nB;46060;7,00\n", &["So zählt Excel die Tage, gemeint ist wohl 2026-02-01"], &Loads(&["A|46054|5.00", "B|46060|7.00"])),
        ("errors of Excel", "Konto;Betrag\n#NV;5,00\nB;7,00\n", &["In der Spalte \"Konto\" stehen Fehler aus Excel statt Werten, zum Beispiel \"#NV\""], &Loads(&["#NV|5.00", "B|7.00"])),
        ("a narrow column", "Konto;Betrag\nA;5,00\nB;#######\nC;7,00\n", &["In der Spalte \"Betrag\" stehen Rauten statt Werten"], &Loads(&["A|5,00", "B|#######", "C|7,00"])),
        ("spaces", "Konto;Betrag\nA ;5,00\n\u{a0}A;7,00\n", &["In \"Konto\" haben Werte Leerzeichen am Rand, zum Beispiel \"A \""], &Loads(&["A|5.00", "A|7.00"])),
    ] {
        check(what, "csv", text.as_bytes(), asks, then);
    }
}

#[test]
fn lines_with_sums() {
    let data: &Then = &Loads(&["Nord|A|1.50", "Nord|B|2.50", "Süd|C|3.00", "Süd|D|4.00"]);
    for (what, text, asks) in [
        ("at the end", "Nord;A;1,50\nNord;B;2,50\nSüd;C;3,00\nSüd;D;4,00\nSumme;;11,00\n", "Zeile 6 (\"Summe\") ist wohl die Summe der anderen"),
        ("of each part", "Nord;A;1,50\nNord;B;2,50\nErgebnis Nord;;4,00\nSüd;C;3,00\nSüd;D;4,00\nSüd Ergebnis;;7,00\nGesamtergebnis;;11,00\n", "Zeilen 4 (\"Ergebnis Nord\"), 7 (\"Süd Ergebnis\"), 8 (\"Gesamtergebnis\")"),
        ("without a name", "Nord;A;1,50\nNord;B;2,50\nSüd;C;3,00\nSüd;D;4,00\n;;11,00\n", "Zeile 6 ist wohl die Summe der anderen"),
        ("above", "Gesamtergebnis;;11,00\nNord;A;1,50\nNord;B;2,50\nSüd;C;3,00\nSüd;D;4,00\n", "Zeile 2 (\"Gesamtergebnis\")"),
    ] {
        check(what, "csv", format!("Region;Kunde;Wert\n{text}").as_bytes(), &[asks], data);
    }
    // One that JSSDB cannot leave out is said at least.
    check("each part above", "csv", "Region;Kunde;Wert\nNord Ergebnis;;4,00\nNord;A;1,50\nNord;B;2,50\n".as_bytes(), &["Zeile 2 (\"Nord Ergebnis\") steht über den Zeilen"],
        &Loads(&["Nord Ergebnis|NULL|4.00", "Nord|A|1.50", "Nord|B|2.50"]));
    // Where the name of the sum stands, others have numbers.
    check("in a column with numbers", "csv", b"Nr;Ort;Wert\n1;A;1,50\n2;B;2,50\nSumme;;4,00\n", &["Zeile 4 (\"Summe\")"], &Loads(&["1|A|1.50", "2|B|2.50"]));
    // Somebody is called so.
    check("a name", "csv", b"Kunde;Wert\nAral;5,00\nTotal Energies;5,00\nShell;7,00\n", &[], &Loads(&["Aral|5.00", "Total Energies|5.00", "Shell|7.00"]));
    check("months side by side", "csv", b"Stelle;Jan;Feb;Mrz\nA;1,00;2,00;3,00\nB;4,00;5,00;\nSumme;5,00;7,00;3,00\n", &["Zeile 4 (\"Summe\")"],
        &Loads(&["A|1|1.00", "A|2|2.00", "A|3|3.00", "B|1|4.00", "B|2|5.00", "B|3|NULL"]));
}

#[test]
fn the_next_file_has_sums_too() {
    let first = "Region;Wert\nNord;1,50\nSüd;2,50\nSumme;4,00\n";
    let f = check("first", "csv", first.as_bytes(), &[""], &Loads(&["Nord|1.50", "Süd|2.50"]));
    f.write("p/daten/posten.csv", "Region;Wert\nNord;3,50\nWest;4,50\nOst;1,00\nSumme;9,00\n");
    let out = f.run().unwrap();
    assert!(out.contains("Lieferung 2, 1 Summenzeile weggelassen") && !out.contains("Achtung"), "{out}");
    // A line got lost on the way, and only the sum knows it.
    f.write("p/daten/posten.csv", "Region;Wert\nNord;30,50\nSumme;99,00\n");
    let e = f.run().unwrap_err();
    assert!(e.contains("Zeile 3: sie heißt \"Summe\", ist aber nicht die Summe der anderen Zeilen. Fehlen welche"), "{e}");
    assert_eq!(f.query("SELECT SUM(wert) FROM posten_roh"), ["13.00"]);

    // A model that says nothing about it loads them and warns.
    let f = check("without", "csv", b"Region;Wert\nNord;1,50\nWest;2,50\n", &[], &Loads(&["Nord|1.50", "West|2.50"]));
    f.write("p/daten/posten.csv", first);
    let out = f.run().unwrap();
    assert!(out.contains("Achtung: daten/posten.csv: Zeile 4 (\"Summe\") ist wohl die Summe anderer Zeilen und zählt mit"), "{out}");
    f.change("p/tabellen/posten_roh.yaml", "felder:", "summenzeilen: behalten\nfelder:");
    f.write("p/daten/posten.csv", format!("{first}\n\n"));
    assert!(!f.run().unwrap().contains("Achtung"));
    // Older models leave them out in the query.
    f.change("p/tabellen/posten_roh.yaml", "summenzeilen: behalten\n", "");
    let sql = f.read("p/umrechnungen/posten.sql");
    f.write("p/umrechnungen/posten.sql", format!("{} WHERE region <> 'Summe'\n", sql.trim_end().trim_end_matches(';')));
    f.write("p/daten/posten.csv", format!("{first}\n\n\n"));
    assert!(!f.run().unwrap().contains("Achtung"));
}

/// Texts are cells with texts, and everything that is a number is one. `=` begins a formula.
fn book(rows: &[&[&str]]) -> Vec<u8> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    for (r, row) in rows.iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            let (r, c) = (u32::try_from(r).unwrap(), u16::try_from(c).unwrap());
            if let Some(text) = v.strip_prefix('\'') {
                sheet.write_string(r, c, text).unwrap();
            } else if v.starts_with('=') {
                let (formula, result) = v.split_once(" -> ").unwrap_or((v, "?"));
                sheet.write_formula(r, c, Formula::new(formula).set_result(result)).unwrap();
            } else if let Ok(n) = v.parse::<f64>() {
                sheet.write_number(r, c, n).unwrap();
            } else if !v.is_empty() {
                sheet.write_string(r, c, *v).unwrap();
            }
        }
    }
    // Programs that compute nothing leave out the result.
    let bytes = book.save_to_buffer().unwrap();
    let mut from = zip::ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut to = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..from.len() {
        let mut file = from.by_index(i).unwrap();
        let (name, mut text) = (file.name().unwrap().to_string(), Vec::new());
        file.read_to_end(&mut text).unwrap();
        if name.contains("worksheets/") {
            text = String::from_utf8(text).unwrap().replace("<v>?</v>", "").replace("<v>@</v>", "<v></v>").into_bytes();
        }
        to.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
        to.write_all(&text).unwrap();
    }
    to.finish().unwrap().into_inner()
}

#[test]
fn workbooks() {
    let unclear = "nichts sagt, ob Punkt oder Komma das Dezimalzeichen ist";
    for (what, rows, asks, then) in [
        ("numbers as texts", &[&["Ort", "Wert", "Menge"][..], &["A", "1.234,50-", "'12"], &["B", "'12,5", "3"], &["C", "7.25", "4"]][..], &[][..], &Loads(&["A|-1234.50|12", "B|12.50|3", "C|7.25|4"])),
        ("others say what a point means", &[&["Ort", "Wert"], &["A", "'1.500"], &["B", "'12,50"]], &["Andere dort haben ein Komma als Dezimalzeichen, 1.500 in Zeile 2 ist also 1500"], &Loads(&["A|1500.00", "B|12.50"])),
        ("nobody says it", &[&["Ort", "Wert"], &["A", "'1.500"], &["B", "25"]], &[unclear], &Loads(&["A|1.500", "B|25"])),
        ("nor of a comma", &[&["Ort", "Wert"], &["A", "'1,500"], &["B", "2.5"]], &[unclear], &Loads(&["A|1,500", "B|2.5"])),
        ("days as texts", &[&["Ort", "Datum"], &["A", "'01.02.2026"], &["B", "'2026-02-02"]], &[], &Loads(&["A|2026-02-01", "B|2026-02-02"])),
        ("a formula without a result", &[&["Ort", "Menge", "Wert"], &["A", "5", "7"], &["B", "6", "=B3*2"]], &["stehen Formeln, deren Ergebnis nicht in der Datei steht, zuerst in Zeile 3"],
            &Stops("Zeile 3, Spalte \"Wert\": hier steht eine Formel, deren Ergebnis nicht in der Datei steht")),
        ("formulas with results", &[&["Ort", "Menge", "Wert"], &["A", "5", "=B2*2 -> 10"], &["B", "6", "=IF(B3>5,\"\",1) -> @"]], &[], &Loads(&["A|5|10", "B|6|NULL"])),
        ("errors", &[&["Ort", "Wert"], &["A", "5"], &["B", "#N/A"], &["C", "6"]], &["In der Spalte \"Wert\" stehen Fehler aus Excel"], &Loads(&["A|5", "B|#N/A", "C|6"])),
        ("sums of each part", &[&["Region", "Kunde", "Wert"], &["Nord", "A", "5.1"], &["Nord", "B", "6.2"], &["Nord Ergebnis", "", "11.3"], &["Süd", "B", "6"], &["Süd Ergebnis", "", "6"], &["Gesamtergebnis", "", "17.3"]],
            &["Zeilen 4 (\"Nord Ergebnis\"), 6 (\"Süd Ergebnis\"), 7 (\"Gesamtergebnis\")"], &Loads(&["Nord|A|5.10", "Nord|B|6.20", "Süd|B|6.00"])),
        ("a column without a heading", &[&["Ort", "", "Wert"], &["A", "x", "5"], &["B", "y", "6"]], &["Spalte 2 hat keine Überschrift"], &Loads(&["A|5", "B|6"])),
    ] {
        check(what, "xlsx", &book(rows), asks, then);
    }
    // SAP saves texts and web pages under such names.
    check("a text", "xls", &[&[0xff, 0xfe][..], &utf16("Ort\tMenge\nKöln\t5\n")].concat(), &[], &Refuses("enthält Text, wie SAP ihn manchmal so speichert. Gib ihr die Endung .csv"));
    check("a web page", "xls", b"<html><table><tr><td>5</td></tr></table></html>", &[], &Refuses("enthält eine Webseite"));
}

#[test]
fn the_next_workbook_has_texts() {
    let f = check("numbers", "xlsx", &book(&[&["Ort", "Wert"], &["A", "5.5"], &["B", "7.5"]]), &[], &Loads(&["A|5.50", "B|7.50"]));
    f.write("p/daten/posten.xlsx", book(&[&["Ort", "Wert"], &["C", "'1.500"], &["D", "2.5"]]));
    let e = f.run().unwrap_err();
    assert!(e.contains("Zeile 2, Spalte \"Wert\": '1.500' steht dort als Text und kann zwei Zahlen bedeuten"), "{e}");
    f.write("p/daten/posten.xlsx", book(&[&["Ort", "Wert"], &["C", "'1.500"], &["D", "'2,5"], &["E", "1.25"]]));
    f.run().unwrap();
    assert_eq!(f.query("SELECT ort, wert FROM posten_roh WHERE ort > 'B' ORDER BY ort"), ["C|1500.00", "D|2.50", "E|1.25"]);
}
