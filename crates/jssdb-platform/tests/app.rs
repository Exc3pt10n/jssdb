//! Whole projects, from a file nobody described to reports.

use jssdb_persist::Store;
use jssdb_platform::{Assistant, Cell, CellUnit, Locks, Mask, spread, Reviewer, Step, comment, comments_in, load, preview_file, lock, save, take};
use jssdb_platform::{Call, Choice, Limit, Place, Options, Reach, Rights, Tls, Users, report, Entry, Project, Refused, actual, enter, mask, run_function};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("jssdb-app-{name}-{}-{number}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn write(&self, file: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = self.read(file);
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, text.replacen(from, to, 1));
    }
    /// Run a command; an argument with `@` in front is a path in the folder.
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let path = |a: &&str| a.strip_prefix('@').map_or(a.to_string(), |p| self.0.join(p).display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args.iter().map(path).collect::<Vec<_>>(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    /// A report without the line with the sums of everything.
    fn grid(&self, report: &str) -> String {
        let all = self.ok(&["bericht", "@p", report]);
        all.split_inclusive('\n').filter(|l| !l.starts_with("Gesamt: ")).collect()
    }

    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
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

/// The rights of somebody with these roles, where neither the name nor the data decide.
fn rights_of<'a>(p: &'a Project, roles: &[String]) -> Rights<'a> {
    Rights::of(p, roles, "", &jssdb_storage::Database::default())
}

const SALES: &str = "\u{feff}Buchungsdatum;Produkt-Nr;Produktname;Region;Menge;Umsatz (€)
05.01.2027;0010;Schraube;Nord;100;1.250,50
05.01.2027;0020;Mutter;Nord;50;80,00
05.01.2027;0010;Schraube;Süd;10;125,05
07.02.2027;0010;Schraube;Nord;-5;-62,53
07.02.2027;0020;Mutter;Süd;200;320,00
08.02.2027;0020;Mutter;Nord;1;1,60
";

#[test]
fn a_proposal_multiplies_quantity_and_price_and_leaves_planning_to_whoever_asks() {
    let f = Folder::new("product");
    f.write("Online Verkäufe.csv", "Beleg-Nr;Artikel-Nr;Datum;Menge;Einzelpreis (€);Land\nR1;A1;01.12.2026;3;2,55;DE\nR1;A2;01.12.2026;1;3,005;DE\nR2;A1;03.01.2027;-3;2,55;FR\n");
    let out = f.ok(&["vorschlag", "@p", "@Online Verkäufe.csv"]);
    assert!(out.contains("'betrag' ergänzt: menge mal einzelpreis"), "{out}");
    assert!(out.contains("Eine Planung ist nicht dabei") && out.contains("\n    planung: online_verkaeufe_planung\n"), "{out}");
    assert!(!f.0.join("p/planungen").exists());
    assert!(f.read("p/berichte/online_verkaeufe_bericht.yaml").contains("titel: \"Online Verkäufe nach "));
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT betrag FROM online_verkaeufe ORDER BY betrag"), ["-7.650", "3.005", "7.650"]);

    // What is there already, prices of everything, and two that fit.
    for (name, head) in [("a", "Menge;Preis;Umsatz"), ("b", "Menge;Gesamtpreis;Land"), ("c", "Menge;Preis;Listenpreis")] {
        f.write(&format!("{name}.csv"), format!("Nr;{head}\n1;2;3,5;7\n2;3;4,5;13,5\n"));
        let out = f.ok(&["vorschlag", &format!("@{name}"), &format!("@{name}.csv"), "--name", "verkauf"]);
        assert!(!out.contains("ergänzt: menge"), "{out}");
    }
}

#[test]
fn a_planning_can_be_turned_off() {
    let f = sales();
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let file = "p/planungen/absatz_planung.yaml";
    f.write(file, &(f.read(file) + "aktiv: nein\n"));
    f.ok(&["pruefen", "@p"]);
    assert!(f.ok(&["katalog", "@p"]).contains("Versionen: plan; abgeschaltet"));
    let off = Project::read(&f.0.join("p")).unwrap().0;
    for (p, open) in [(&p, true), (&off, false)] {
        let rights = rights_of(p, &["alles".into()]);
        for reach in [rights.planning(p, "absatz_planung"), rights.change(p, "absatz_planung")] {
            assert_eq!(reach == Reach::All, open);
        }
        assert!(!rights.approve(p, "absatz_planung") || open);
    }
    f.change(file, "aktiv: nein", "aktiv: vielleicht");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("absatz_planung.yaml:7: 'aktiv' kann nicht 'vielleicht' sein"));
}

const TICKETS: &str = "ticket_id,opened,priority,agent,minutes,solved
1,2027-01-03,high,Kim,30,true
2,2027-01-03,low,Kim,12,true
3,2027-01-04,low,Lee,,false
4,2027-01-04,low,Lee,45,true
";

fn sales() -> Folder {
    let f = Folder::new("sales");
    f.write("Absatz.csv", SALES);
    f.ok(&["vorschlag", "@p", "@Absatz.csv", "--mit-planung"]);
    f
}

#[test]
fn a_german_sales_file_becomes_a_report() {
    let f = sales();
    let table = f.read("p/tabellen/absatz.yaml");
    assert!(table.contains("art: bestand\nschluessel: [buchungsdatum, produkt_nr, region]\nfelder: [produktname, monat]"), "{table}");
    assert!(table.contains("umsatz: {typ: \"dezimal(15,2)\""), "{table}");
    assert!(f.read("p/merkmale/produkt_nr.yaml").contains("typ: text"), "leading zeros must stay");
    assert!(f.read("p/planungen/absatz_planung.yaml").contains("merkmale: [produkt_nr, monat]"));

    let preview = f.ok(&["vorschau", "@p"]);
    assert!(preview.contains("absatz: 6 Zeilen (neu)"), "{preview}");
    assert!(!f.0.join("p/datenbank").exists(), "a preview changes nothing");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "absatz_bericht"]);
    let want = "\
produkt_nr  202701 menge  202701 umsatz  202702 menge  202702 umsatz
0010                 110       1.375,55            -5         -62,53
0020                  50          80,00           201         321,60
Gesamt: menge 356, umsatz 1.714,62
";
    assert_eq!(report, want);
}

#[test]
fn charts_that_are_hard_to_read_are_pointed_out() {
    let f = Folder::new("advice");
    let rows: String = (1..=9).map(|i| format!("0{i}.02.2027;K{i};1\n")).collect();
    f.write("absatz.csv", format!("Datum;Kunde;Menge\n{rows}"));
    f.ok(&["vorschlag", "@p", "@absatz.csv"]);
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: absatz_sicht\nzeilen: [kunde]\nspalten: monat\nkennzahlen: [menge]\ndiagramm: linien\n");
    f.write("p/berichte/ohne.yaml", "bericht: ohne\nsicht: absatz_sicht\nzeilen: [kunde]\nkennzahlen: [menge]\ndiagramm: balken\n");
    assert!(!f.ok(&["pruefen", "@p"]).contains("Hinweis"));
    f.write("p/uebersichten/u.yaml", "uebersicht: u\nkacheln:\n  - ohne\n  - {bericht: b, als: balken}\n  - {bericht: b, als: tabelle}\n");
    let out = f.ok(&["pruefen", "@p"]);
    assert!(out.starts_with("In Ordnung") && out.matches("Hinweis").count() == 1, "{out}");
    assert!(out.contains("Hinweis: In uebersichten/u.yaml, Zeile 4: 'balken' zeichnet einen Balken je 'monat'"), "{out}");
    f.ok(&["ausfuehren", "@p"]);
    let out = f.ok(&["bericht", "@p", "b"]);
    assert!(out.contains("Gesamt: menge 9\nHinweis: Als 'linien' zeigt das Diagramm nur die 8 größten von 9 Reihen."), "{out}");
    assert_eq!(out.matches("Hinweis").count(), 1, "one month makes one bar for each: {out}");
    assert!(!f.ok(&["bericht", "@p", "ohne"]).contains("Hinweis"));
}

#[test]
fn an_english_ticket_file_becomes_another_model() {
    let f = Folder::new("tickets");
    f.write("tickets.csv", TICKETS);
    f.ok(&["vorschlag", "@p", "@tickets.csv"]);
    let table = f.read("p/tabellen/tickets.yaml");
    assert!(table.contains("schluessel: [ticket_id]\nfelder: [opened, priority, agent, solved, monat]\n"), "{table}");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "tickets_bericht"]);
    assert_eq!(report, "priority  202701\nhigh          30\nlow           57\nGesamt: minutes 87\n");
    // A second file joins the same project and shares what has the same name.
    f.write("agenten.csv", "agent;team\nKim;A\nLee;B\n");
    f.ok(&["vorschlag", "@p", "@agenten.csv"]);
    f.ok(&["ausfuehren", "@p"]);
    let sql = "SELECT a.team, SUM(t.minutes) FROM tickets t JOIN agenten a ON a.agent = t.agent GROUP BY a.team ORDER BY a.team";
    assert_eq!(f.query(sql), ["A|42", "B|45"]);
    assert!(f.app(&["vorschlag", "@p", "@agenten.csv"]).unwrap_err().contains("weitere Lieferung der Tabelle 'agenten_roh'"));
}

#[test]
fn numbers_that_name_something_are_not_summed() {
    let f = Folder::new("names");
    let orders = "Auftrag;Position;Kunde;Menge\n50001;1;K1;5\n50001;2;K1;7\n50002;1;K2;5\n";
    f.write("Auftraege_1.csv", orders);
    f.write("Auftraege_2.csv", orders.replace("5000", "6000"));
    f.write("Stellen.csv", "Kostenstelle;Bezeichnung\n1000;Lager\n2000;Verkauf\n");
    assert!(!f.ok(&["vorschlag", "@p", "@Auftraege_1.csv"]).contains("nächste Lieferung"));
    let table = f.read("p/tabellen/auftraege_1.yaml");
    assert!(table.contains("schluessel: [auftrag, position]\nfelder: [kunde]\nkennzahlen:\n  menge:"), "{table}");
    // The product belongs to the line of the order, not to the key.
    f.write("Lieferscheine.csv", "Auftrag;Position;Artikel-Nr;Menge\n1;1;0010;5\n1;2;0020;7\n2;1;0020;5\n2;2;0020;5\n");
    f.ok(&["vorschlag", "@p", "@Lieferscheine.csv"]);
    let table = f.read("p/tabellen/lieferscheine.yaml");
    assert!(table.contains("schluessel: [auftrag, position]\nfelder: [artikel_nr]"), "{table}");
    f.ok(&["vorschlag", "@p", "@Stellen.csv"]);
    assert!(f.read("p/merkmale/kostenstelle.yaml").contains("stammdaten: stellen"));
    let out = f.ok(&["vorschlag", "@p", "@Auftraege_2.csv"]);
    assert!(out.contains("dieselben Spalten wie die Tabelle 'auftraege_1_roh'") && out.contains("daten/auftraege_1.csv"), "{out}");
}

#[test]
fn columns_that_mean_the_same_get_one_name() {
    let f = Folder::new("same");
    f.write("Auftraege.csv", "Auftrag;Kunde;Datum;Umsatz\n1;K10;01.02.2026;5,00\n2;K11;01.02.2026;6,00\n3;K12;02.02.2026;7,00\n4;K10;03.02.2026;8,00\n");
    f.ok(&["vorschlag", "@p", "@Auftraege.csv"]);
    let customers = "Kunden-Nr;Ort\nK10;Bonn\nK11;Kiel\nK12;Ulm\nK13;Bonn\n";
    f.write("Kunden.csv", customers);
    let out = f.ok(&["vorschlag", "@p", "@Kunden.csv"]);
    assert!(out.contains("halte ich für das Merkmal 'kunde'") && out.contains("3 Werte kommen in beiden vor (hier gibt es 4 verschiedene, dort 3)"), "{out}");
    assert!(f.read("p/merkmale/kunde.yaml").contains("\nstammdaten: kunden\n"), "{out}");
    assert!(f.read("p/umrechnungen/kunden.sql").contains("\"kunden_nr\" AS \"kunde\"") && !f.0.join("p/merkmale/kunden_nr.yaml").exists());

    // Only the values say so: that is a question, and its answer works as described.
    f.write("Mahnungen.csv", "Debitor;Stufe\nK10;hoch\nK11;hoch\nK13;tief\n");
    let out = f.ok(&["vorschlag", "@p", "@Mahnungen.csv"]);
    assert!(out.contains("Ist die Spalte \"Debitor\" dasselbe wie das Merkmal 'kunde'?") && out.contains("\"debitor\" AS \"kunde\""), "{out}");
    f.change("p/umrechnungen/mahnungen.sql", "\"debitor\"", "\"debitor\" AS \"kunde\"");
    f.change("p/tabellen/mahnungen.yaml", "debitor", "kunde");
    fs::remove_file(f.0.join("p/merkmale/debitor.yaml")).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT COUNT(*) FROM mahnungen m JOIN kunden k ON m.kunde = k.kunde"), ["3"]);

    // Two columns for one Merkmal play different roles.
    f.write("Transporte.csv", "Transport;Kunden-ID;Kunden-Nummer\nT1;K10;K11\nT2;K11;K12\nT3;K12;K10\n");
    let out = f.ok(&["vorschlag", "@p", "@Transporte.csv"]);
    assert_eq!(out.matches("dasselbe wie das Merkmal 'kunde'").count(), 2, "{out}");
    assert!(f.0.join("p/merkmale/kunden_id.yaml").exists());
}

#[test]
fn a_report_shows_only_what_has_values() {
    let f = Folder::new("sparse");
    f.write("erloese.csv", "kunde,monat,umsatz\nA,202601,5\n");
    f.write("kosten.csv", "stelle,monat,kosten\nX,202602,7\n");
    f.ok(&["vorschlag", "@p", "@erloese.csv"]);
    f.ok(&["vorschlag", "@p", "@kosten.csv"]);
    f.write("p/sichten/alles.yaml", "sicht: alles\nvereint: [erloese, kosten]\n");
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: alles\nzeilen: [stelle]\nspalten: monat\nkennzahlen: [kosten]\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.ok(&["bericht", "@p", "b"]), "stelle  202602\nX            7\nGesamt: kosten 7\n");
}

/// The costs have their months side by side, the hours as text. Both must end as the same numbers.
#[test]
fn months_in_text_become_numbers() {
    let f = Folder::new("months");
    f.write("Kosten_2026.csv", "stelle;Jan;Feb\n1000;5,50;7,25\n");
    f.write("stunden.csv", "stelle;Periode;Stunden\n1000;01.2026;2\n1000;02.2026;3\n1100;01.2026;4\n");
    // Each proposal names the files that are left.
    let left = "Im selben Ordner liegen noch ohne Modell: ";
    assert!(f.ok(&["vorschlag", "@p", "@Kosten_2026.csv"]).contains(&format!("{left}stunden.csv\n")));
    assert!(!f.ok(&["vorschlag", "@p", "@stunden.csv"]).contains(left));
    let read = |file: &str| std::fs::read_to_string(f.0.join("p").join(file)).unwrap();
    assert!(read("tabellen/stunden_roh.yaml").contains("datumsformat: MM.JJJJ"));
    assert!(read("tabellen/stunden.yaml").contains("schluessel: [stelle, monat]"));
    f.write("p/sichten/alles.yaml", "sicht: alles\nvereint: [kosten, stunden]\n");
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: alles\nzeilen: [monat]\nkennzahlen: [stunden]\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.ok(&["bericht", "@p", "b"]), "monat   stunden\n202601        6\n202602        3\nGesamt: stunden 9\n");
}

/// Plans 2027 beside the orders of 2026. The orders name a customer that the master data lack.
fn next_year() -> Folder {
    let f = Folder::new("year");
    f.write("umsatz.csv", "kunde,monat,umsatz\nA,202511,5\nA,202612,10\nB,202612,30\nX,202612,1\n");
    f.write("kunden.csv", "kunde,ort\nA,Ulm\nB,Bonn\nNeu,Kiel\n");
    f.ok(&["vorschlag", "@p", "@umsatz.csv"]);
    f.ok(&["vorschlag", "@p", "@kunden.csv"]);
    f.write("p/merkmale/kunde.yaml", "merkmal: kunde\ntyp: text\nstammdaten: kunden\nerlaubt: stammdaten\n");
    f.write("p/merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\nerlaubt: monate\n");
    f.write("p/planungen/p.yaml", "planung: p\nbasis: umsatz_sicht\nmerkmale: [kunde, monat]\nkennzahl: umsatz\nversionen: [plan]\nzeigen: {von: 202612, bis: 202702}\nplanen: {von: 202701, bis: 202702}\n");
    f
}

#[test]
fn a_planning_has_its_own_months() {
    use jssdb_platform::{Done, spread, take_back};
    use jssdb_types::Value;
    let f = next_year();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let plan = |key: [&str; 2], all: [bool; 2], new: &str, store: &mut Store| {
        let ist = actual(&p, "p", store.database()).unwrap();
        let mut e = Entry { planning: "p", version: "plan", key: Vec::new(), seen: "", new, user: "u" };
        e.key = key.iter().zip(all).map(|(k, a)| (!a).then(|| k.to_string())).collect();
        if all == [false; 2] { enter(&p, &e, &Reach::All, store) } else { spread(&p, &e, &all, &ist, &Reach::All, store) }
    };
    let show = |store: &Store| {
        let ist = actual(&p, "p", store.database()).unwrap();
        mask(&p, "p", "plan", &ist, &Reach::All, store.database()).unwrap()
    };
    let m = show(&store);
    // The months are offered although nothing is planned, and those outside do not count.
    assert_eq!(m.across, [Value::Int64(202_612), Value::Int64(202_701), Value::Int64(202_702)]);
    assert!(m.complete && m.lines.len() == 3 && m.totals.1.actual == Some(41));

    let refused = |r: Result<Done, Refused>| if let Err(Refused::Wrong(m)) = r { m } else { panic!("{r:?}") };
    for month in ["202511", "202612", "202703"] {
        assert!(refused(plan(["A", month], [false; 2], "1", &mut store)).contains("außerhalb"));
        assert!(refused(plan(["", month], [true, false], "1", &mut store)).contains("außerhalb"));
    }
    assert_eq!(refused(plan(["Neuu", "202701"], [false; 2], "1", &mut store)), "kunde: 'Neuu' steht nicht in den Stammdaten 'kunden', meinst du 'Neu'?");
    assert!(refused(plan(["Neuu", ""], [false, true], "1", &mut store)).contains("Stammdaten"));
    // X is not in the master data, but in the actuals, so its line can be planned.
    let done = plan(["X", "202702"], [false; 2], "3", &mut store).unwrap();
    take_back(&p, "p", "plan", &done, &Reach::All, "u", &mut store).unwrap();
    // A sum of everything goes to all open months, with the shares of the rows.
    plan(["", ""], [true; 2], "82", &mut store).unwrap();
    let m = show(&store);
    assert_eq!(m.lines.iter().map(|l| l.1.iter().map(|c| c.plan).collect::<Vec<_>>()).collect::<Vec<_>>(),
        [[None, Some(10), Some(10)], [None, Some(30), Some(30)], [None, Some(1), Some(1)]]);
    // A new customer that the master data know, and the row of one customer.
    plan(["Neu", "202701"], [false; 2], "7", &mut store).unwrap();
    assert_eq!(show(&store).totals.0[1].plan, Some(48));
}

#[test]
fn a_run_names_values_that_the_master_data_lack() {
    let f = next_year();
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("Achtung: kunde: 'X' steht nicht in den Stammdaten 'kunden'. Betroffene Zeilen in 'umsatz': 1."), "{out}");
    // Nothing is said again about what has not changed.
    assert!(!f.ok(&["ausfuehren", "@p"]).contains("Achtung"));
}

#[test]
fn wrong_limits_of_values_are_found() {
    let f = next_year();
    f.change("p/planungen/p.yaml", "bis: 202702}\nplanen", "bis: 202701}\nplanen");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("'planen' muss innerhalb von 'zeigen' liegen"));
    f.change("p/planungen/p.yaml", "von: 202612", "von: 202712");
    f.change("p/merkmale/monat.yaml", "monate", "[202701, x]");
    f.change("p/merkmale/kunde.yaml", "stammdaten: kunden\n", "");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    for part in ["in 'zeigen' liegt 'von' hinter 'bis'", "'x' ist kein Wert vom Typ ganzzahl", "'erlaubt: stammdaten' braucht"] {
        assert!(e.contains(part), "{e}");
    }
}

#[test]
fn deliveries_replace_add_and_are_not_loaded_twice() {
    let f = sales();
    f.change("p/tabellen/absatz.yaml", "umsatz: {typ: \"dezimal(15,2)\", aktualisieren: ueberschreiben", "umsatz: {typ: \"dezimal(15,2)\", aktualisieren: addieren");
    f.ok(&["ausfuehren", "@p"]);
    assert!(f.ok(&["ausfuehren", "@p"]).contains("Datei ist schon Lieferung 1"));
    let first = f.read("p/daten/absatz.csv");
    f.write(
        "p/daten/absatz.csv",
        "Region;Produkt-Nr;Produktname;Buchungsdatum;Menge;Umsatz (€);Neu\nNord;0010;Schraube;05.01.2027;90;1,00;x\nOst;0010;Schraube;05.01.2027;7;2,00;x\n",
    );
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("absatz_roh: 8 Zeilen (vorher 6), Lieferung 2") && out.contains("absatz: 7 Zeilen (vorher 6)"), "{out}");
    let sql = "SELECT region, menge, umsatz FROM absatz WHERE produkt_nr = '0010' AND monat = 202701 ORDER BY region";
    assert_eq!(f.query(sql), ["Nord|90|1251.50", "Ost|7|2.00", "Süd|10|125.05"]);
    // The first file again changes nothing, and that is said.
    let second = f.read("p/daten/absatz.csv");
    f.write("p/daten/absatz.csv", &first);
    assert!(f.ok(&["ausfuehren", "@p"]).contains("gleicht wieder Lieferung 1, danach kam aber Lieferung 2"));
    assert_eq!(f.query(sql).len(), 3);
    f.write("p/daten/absatz.csv", &second);
    assert!(!f.ok(&["ausfuehren", "@p"]).contains("Achtung"));
    // The database holds all deliveries, so the file may go.
    fs::remove_file(f.0.join("p/daten/absatz.csv")).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query(sql).len(), 3);

    // A new column can still come, but none may go while only the database has its values.
    f.change("p/tabellen/absatz_roh.yaml", "felder:\n", "felder:\n  neu: {typ: text, spalte: Neu}\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT COUNT(*), COUNT(neu) FROM absatz_roh"), ["8|0"]);
    f.change("p/tabellen/absatz_roh.yaml", "  neu: {typ: text, spalte: Neu}\n", "");
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("die Spalte 'neu' (utf8) wurde entfernt"), "{e}");
}

#[test]
fn a_wrong_key_is_named_with_an_example() {
    let f = sales();
    f.change("p/tabellen/absatz.yaml", "schluessel: [buchungsdatum, produkt_nr, region]\nfelder: [", "schluessel: [buchungsdatum, produkt_nr]\nfelder: [region, ");
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("buchungsdatum 2027-01-05, produkt_nr 0010 zwei Werte für 'region': Nord und Süd"), "{e}");
    let store = jssdb_persist::Store::open(f.0.join("p/datenbank")).unwrap();
    assert!(store.database().table("absatz_roh").is_none(), "nothing is stored after an error");
}

#[test]
fn all_mistakes_are_reported_with_file_and_line() {
    let f = sales();
    f.change("p/tabellen/absatz.yaml", "schluessel: [buchungsdatum, produkt_nr", "schlussel: [buchungsdatum, produkt_nummer");
    f.change("p/umrechnungen/absatz.sql", "\"region\"", "\"regoin\"");
    f.change("p/berichte/absatz_bericht.yaml", "zeilen: [produkt_nr]", "zeilen: [produktnam]");
    f.write("p/sichten/x.yaml", "sicht: x\nvereint: [absatz_roh, absaz]\n");
    f.write("p/tabellen/kaputt.yaml", "tabelle: kaputt\nart: [\n");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    for part in [
        "tabellen/absatz.yaml:3: unbekannte Angabe 'schlussel', meinst du 'schluessel'?",
        "umrechnungen/absatz.sql:5: SQL: ",
        "berichte/absatz_bericht.yaml:4: das Merkmal 'produktnam' gibt es dort nicht, meinst du 'produktname'?",
        "sichten/x.yaml:2: Rohdaten gehören nicht in eine Sicht",
        "sichten/x.yaml:2: die Tabelle 'absaz' gibt es nicht, meinst du 'absatz'?",
        "tabellen/kaputt.yaml:",
    ] {
        assert!(e.contains(part), "{part}\n\n{e}");
    }
    // The plugin of AICA reads these lines, so each must be `file:line: message`.
    let lines: Vec<&str> = e.lines().filter(|l| l.contains(".yaml") || l.contains(".sql")).collect();
    assert!(lines.len() >= 6, "{e}");
    for l in lines {
        let mut parts = l.splitn(3, ':');
        let (file, line, message) = (parts.next().unwrap(), parts.next().unwrap(), parts.next().unwrap_or(""));
        assert!(f.0.join("p").join(file).is_file() && line.parse::<usize>().is_ok_and(|n| n > 0) && message.starts_with(' '), "{l}");
    }
}

#[test]
fn bad_values_name_their_line() {
    let f = sales();
    f.write("p/daten/absatz.csv", SALES.replace("1,60", "1,6O"));
    let e = f.app(&["vorschau", "@p"]).unwrap_err();
    assert!(e.contains("daten/absatz.csv: Zeile 7, Spalte \"Umsatz (€)\": '1,6O' ist kein Wert vom Typ dezimal(15,2)"), "{e}");
}

#[test]
fn rows_without_a_key_all_count() {
    let f = Folder::new("movements");
    f.write("kasse.csv", "Konto;Betrag\nBar;1,00\nBar;1,00\n");
    let out = f.ok(&["vorschlag", "@p", "@kasse.csv"]);
    assert!(out.contains("keinen eindeutigen Schlüssel"), "{out}");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.ok(&["bericht", "@p", "kasse_bericht"]), "konto  betrag\nBar      2,00\nGesamt: betrag 2,00\n");
}

#[test]
fn entries_of_a_planning_survive_a_run() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let schema = "SELECT COUNT(*) FROM absatz_planung_journal WHERE version = 'plan' AND monat = 1 AND produkt_nr = 'x' AND differenz = 1";
    assert_eq!(f.query(schema), ["0"]);
    {
        let mut store = jssdb_persist::Store::open(f.0.join("p/datenbank")).unwrap();
        let v = |s: &str| jssdb_types::Value::Utf8(s.into());
        let n = jssdb_types::Value::Int64;
        store.append_rows("absatz_planung_journal", &[vec![v("plan"), v("0020"), n(202701), n(5), v("ich"), n(0)]]).unwrap();
    }
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT differenz FROM absatz_planung_journal"), ["5"]);
    // Another type cannot be carried over.
    f.change("p/planungen/absatz_planung.yaml", "kennzahl: menge", "kennzahl: umsatz");
    let wrong = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(wrong.contains("der Typ der Kennzahl passt nicht mehr zu den 1 Eingaben"), "{wrong}");
}

/// A planning of products and months with three entries, and its file.
fn planned() -> (Folder, &'static str) {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    for (key, new) in [(["0010", "202701"], "100"), (["0020", "202701"], "20"), (["0010", "202702"], "3")] {
        enter(&p, &entry(key, "", new), &Reach::All, &mut store).unwrap();
    }
    // Taken back, so there is nothing to add up.
    enter(&p, &entry(["0020", "202702"], "", "7"), &Reach::All, &mut store).unwrap();
    enter(&p, &entry(["0020", "202702"], "7", "0"), &Reach::All, &mut store).unwrap();
    (f, "p/planungen/absatz_planung.yaml")
}

/// What the form shows, as `value value: plan`.
fn plans(f: &Folder) -> Vec<String> {
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let m = mask(&p, "absatz_planung", "plan", &actual(&p, "absatz_planung", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
    let mut out = Vec::new();
    for (key, cells, _) in &m.lines {
        for (across, cell) in m.across.iter().zip(cells).filter(|(_, c)| c.plan.is_some_and(|p| p != 0)) {
            let key: Vec<_> = key.iter().chain(m.column.as_ref().map(|_| across)).map(ToString::to_string).collect();
            out.push(format!("{}: {}", key.join(" "), cell.plan.unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn a_planning_gets_more_traits_and_goes_back() {
    let (f, file) = planned();
    let old = plans(&f);
    assert_eq!(old, ["0010 202701: 100", "0010 202702: 3", "0020 202701: 20"]);
    f.change(file, "[produkt_nr, monat]", "[produkt_nr, region, monat]");
    let preview = f.ok(&["vorschau", "@p"]);
    assert!(preview.contains("absatz_planung_journal: 5 Zeilen (vorher 5), Merkmale geändert: 'region' ist neu, die bisherigen Eingaben stehen bei 'region' unter '(leer)'"), "{preview}");
    assert!(preview.contains("neu bei 'merkmale' region"), "{preview}");
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz_planung_journal"), ["5"]);
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f), ["0010 NULL 202701: 100", "0010 NULL 202702: 3", "0020 NULL 202701: 20"]);
    // A run that has nothing to do leaves it alone.
    assert!(!f.ok(&["ausfuehren", "@p"]).contains("journal"));
    let put = |key: &[Option<&str>], new: &str| {
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        let key = key.iter().map(|k| k.map(String::from)).collect();
        enter(&p, &Entry { planning: "absatz_planung", version: "plan", key, seen: "", new, user: "ich" }, &Reach::All, &mut store).unwrap();
    };
    // Without values that meet, the way back needs no consent.
    put(&[Some("0099"), Some("Nord"), Some("202701")], "1");
    f.change(file, "[produkt_nr, region, monat]", "[produkt_nr, monat]");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f), ["0010 202701: 100", "0010 202702: 3", "0020 202701: 20", "0099 202701: 1"]);
    put(&[Some("0099"), Some("202702")], "5");
    // And forth again: what was entered with a region still has it.
    f.change(file, "[produkt_nr, monat]", "[region, produkt_nr, monat]");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("'region' ist wieder da"));
    assert_eq!(plans(&f), ["NULL 0010 202701: 100", "NULL 0010 202702: 3", "NULL 0020 202701: 20", "NULL 0099 202702: 5", "Nord 0099 202701: 1"]);
    f.change(file, "[region, produkt_nr, monat]", "[produkt_nr, region, monat]");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("andere Reihenfolge"));
    assert_eq!(plans(&f).len(), 5);

    // Now two values would meet.
    put(&[Some("0010"), Some("Süd"), Some("202701")], "11");
    f.change(file, "[produkt_nr, region, monat]", "[produkt_nr, monat]");
    let refused = f.app(&["vorschau", "@p"]).unwrap_err();
    for part in ["ohne 'region' in 'merkmale': 2 geplante Werte fallen zu 1 zusammen, zum Beispiel 2 bei version plan, produkt_nr 0010, monat 202701", "'entfallen: [region]'"] {
        assert!(refused.contains(part), "{refused}");
    }
    assert_eq!(f.app(&["ausfuehren", "@p"]).unwrap_err(), refused);
    f.change(file, "merkmale:", "entfallen: [region]\nmerkmale:");
    let preview = f.ok(&["vorschau", "@p"]);
    assert!(preview.contains("Achtung: ohne 'region': 2 geplante Werte fallen zu 1 zusammen"), "{preview}");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f)[0], "0010 202701: 111");
    // Nothing is lost even so.
    f.change(file, "entfallen: [region]\n", "");
    f.change(file, "[produkt_nr, monat]", "[produkt_nr, region, monat]");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f)[..2], ["0010 NULL 202701: 100", "0010 NULL 202702: 3"]);
    assert!(plans(&f).contains(&"0010 Süd 202701: 11".to_string()));
}

#[test]
fn values_that_meet_are_found_when_one_trait_replaces_another() {
    let f = sales();
    let file = "p/planungen/absatz_planung.yaml";
    f.change(file, "[produkt_nr, monat]", "[region, produkt_nr, monat]");
    f.ok(&["ausfuehren", "@p"]);
    {
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        for (product, month, new) in [("0010", "202701", "5"), ("0010", "202702", "1"), ("0020", "202702", "4")] {
            let key = ["Nord", product, month].map(|k| Some(k.to_string())).to_vec();
            enter(&p, &Entry { planning: "absatz_planung", version: "plan", key, seen: "", new, user: "ich" }, &Reach::All, &mut store).unwrap();
        }
    }
    f.change(file, "merkmale: [region, produkt_nr, monat]", "entfallen: [monat]\nmerkmale: [region, produkt_nr]");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f), ["Nord 0010: 6", "Nord 0020: 4"]);
    // The months are back, and in the second of them two products meet.
    f.change(file, "entfallen: [monat]\nmerkmale: [region, produkt_nr]", "merkmale: [region, monat]");
    let refused = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(refused.contains("2 geplante Werte fallen zu 1 zusammen, zum Beispiel 2 bei version plan, region Nord, monat 202702"), "{refused}");
}

#[test]
fn earlier_entries_get_a_value_that_the_planning_shows() {
    let (f, file) = planned();
    f.change(file, "merkmale: [produkt_nr, monat]", "merkmale: [produkt_nr, region, monat]\nbisher: {region: Nord}");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("unter 'Nord'"));
    assert_eq!(plans(&f), ["0010 Nord 202701: 100", "0010 Nord 202702: 3", "0020 Nord 202701: 20"]);

    let (f, file) = planned();
    f.change(file, "merkmale: [produkt_nr, monat]", "merkmale: [produkt_nr, region, monat]\nfilter: {region: [Nord, Süd]}");
    let refused = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(refused.contains("3 geplante Werte von vorher stünden dort unter '(leer)'") && refused.contains("'bisher: {region: WERT}'"), "{refused}");
    f.change(file, "filter:", "bisher: {region: West}\nfilter:");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("unter 'West'"));
    f.change(file, "West", "Süd");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f).len(), 3);

    // What makes no sense is found before anything runs.
    for (from, to, why) in [("{region: Süd}", "{regio: Süd}", "'regio' aus 'bisher' steht nicht in 'merkmale'"), ("{regio: Süd}", "{monat: bald}", "'bald' ist kein Wert vom Typ"), ("bisher: {monat: bald}", "entfallen: [region]", "steht auch in 'merkmale'")] {
        f.change(file, from, to);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
}

#[test]
fn comments_and_locks_follow_the_traits_of_a_planning() {
    let (f, file) = planned();
    let open = || (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
    let form = |p: &Project, store: &Store| mask(p, "absatz_planung", "plan", &actual(p, "absatz_planung", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
    let found = || {
        let (p, store) = open();
        comments_in("absatz_planung", "plan", &form(&p, &store), store.database()).into_iter().map(|c| format!("{} {}", c.what, c.text)).collect::<Vec<_>>()
    };
    {
        let (p, mut store) = open();
        let m = form(&p, &store);
        comment("absatz_planung", "plan", &[Some("0010"), Some("202701")], "eins", &m, "ich", &mut store).unwrap();
        lock("absatz_planung", &p.plannings["absatz_planung"], "plan", Some(&jssdb_types::Value::Int64(202701)), true, "ich", &mut store).unwrap();
    }
    assert_eq!(found(), ["[\"0010\",\"202701\"] eins"]);
    f.change(file, "[produkt_nr, monat]", "[region, produkt_nr, monat]");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(found(), ["[null,\"0010\",\"202701\"] eins"]);
    let locked = |p: &Project, store: &Store| Locks::read("absatz_planung", &p.plannings["absatz_planung"], "plan", store.database()).any();
    {
        let (p, mut store) = open();
        assert!(locked(&p, &store));
        let m = form(&p, &store);
        comment("absatz_planung", "plan", &[None, Some("0020"), Some("202701")], "zwei", &m, "ich", &mut store).unwrap();
    }
    f.change(file, "[region, produkt_nr, monat]", "[monat, produkt_nr]");
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("Achtung: 1 gesperrter Wert von 'monat' gilt nicht mehr"), "{out}");
    assert_eq!(found(), ["[\"202701\",\"0010\"] eins", "[\"202701\",\"0020\"] zwei"]);
    f.change(file, "[monat, produkt_nr]", "[produkt_nr, monat]");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(found(), ["[\"0010\",\"202701\"] eins", "[\"0020\",\"202701\"] zwei"]);
    let (p, store) = open();
    assert!(locked(&p, &store), "they are back");
}

/// Every file shown in the documentation, as one project.
/// Write the examples of a text, which name their file in the first line, and return how many there are.
fn write_examples(text: &str, f: &Folder) -> usize {
    let text = text.replace("\r\n", "\n");
    let mut files = 0;
    for block in text.split("```").skip(1).step_by(2) {
        let Some((_, text)) = block.split_once('\n') else { continue };
        let first = text.lines().next().unwrap_or("").trim_start_matches(['#', '-', ' ']);
        let path = first.split(':').next().unwrap();
        if path.ends_with(".yaml") || path.ends_with(".sql") {
            f.write(&format!("p/{path}"), text);
            files += 1;
        }
    }
    f.write("p/daten/absatz.csv", "datum;Produkt-Nr;menge\n31.01.2027;A;1.000\n01.01.2027;A;1\n01.02.2027;B;2\n");
    files
}

#[test]
fn the_documented_example_works() {
    let f = Folder::new("docs");
    assert_eq!(write_examples(include_str!("../../../docs/platform.md"), &f), 12);
    f.write("p/merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "absatz_bericht"]);
    assert_eq!(report, "produkt  202701  202702\nA         1.001\nB                     2\nGesamt: menge 1.003\n");
}

#[test]
fn documented_sources_fit_the_format() {
    for text in [include_str!("../../../docs/platform.md"), include_str!("../src/quellen.md")] {
        let text = text.replace("\r\n", "\n");
        let block = text.split("```yaml\n").find(|b| b.contains("\nquelle: erp")).unwrap().split("```").next().unwrap();
        let f = Folder::new("source_example");
        f.write("p/tabellen/auftrag_roh.yaml", block);
        f.write("p/abfragen/auftrag_roh.sql", "SELECT 1");
        f.ok(&["pruefen", "@p"]);
        f.write("p/zugang/quellen.yaml", "{\"erp\": {adresse: \"postgresql://a@b/c\", passwort: geheim123}}");
        let a = ask_tools(&f, &[], &[("modell", "", ""), ("datei", "name", "abfragen/auftrag_roh.sql"), ("datei", "name", "zugang/quellen.yaml")]);
        assert!(a[0].0.contains("auftrag_roh, Rohdaten aus der Datenbank 'erp', abfragen/auftrag_roh.sql") && a[1].1, "{a:?}");
        assert!(!a[2].1 && a.iter().all(|a| !a.0.contains("geheim123")), "{a:?}");
        f.change("p/tabellen/auftrag_roh.yaml", "neu_ab: geaendert_am", "neu_ab: geandert_am");
        assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("meinst du 'geaendert_am'?"));
        f.change("p/tabellen/auftrag_roh.yaml", "neu_ab: geandert_am", "falsche_zeilen: aussortieren");
        assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("'ueberlappung' braucht 'neu_ab'"));
    }
}

#[test]
fn assistants_get_a_guide_whose_examples_work() {
    const GUIDE: &str = ".agents/skills/jssdb-modell/SKILL.md";
    let f = Folder::new("guide");
    f.write("neu.csv", "Produkt,Menge\nA,1\n");
    f.ok(&["vorschlag", "@p", "@neu.csv"]);
    let path = f.0.join("p").join(GUIDE);
    let guide = std::fs::read_to_string(&path).unwrap();
    let planning = std::fs::read_to_string(f.0.join("p/.agents/skills/jssdb-planung/SKILL.md")).unwrap();
    let beside = |file: &str| std::fs::read_to_string(path.with_file_name(file)).unwrap();
    // AICA loads at most this many characters at once.
    assert!([&guide, &planning, &beside("bereiche.md"), &beside("quellen.md"), &beside("stichtage.md"), &beside("strukturen.md"), &beside("testdaten.md")].iter().all(|g| g.replace("\r\n", "\n").chars().count() < 16_000));
    f.write(&format!("p/{GUIDE}"), "alt");
    f.write("noch.csv", "Kunde,Betrag\nA,1\n");
    f.ok(&["vorschlag", "@p", "@noch.csv"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "alt");
    f.ok(&["anleitung", "@p"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), guide);

    let f = Folder::new("guide_examples");
    let lines = std::fs::read_to_string(path.with_file_name("strukturen.md")).unwrap();
    assert_eq!(write_examples(&(guide + &planning + &lines), &f), 19);
    f.write("p/daten/produkte.csv", "produkt,produktname,produktgruppe\nA,Apfel,Obst\nB,Brot,Backwaren\n");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "absatz_bericht"]);
    assert!(report.contains("A Apfel") && report.contains("1.001") && report.contains("Summe"), "{report}");

    // A file beside it has relations: a unit with two positions, one person on both.
    let days = std::fs::read_to_string(path.with_file_name("stichtage.md")).unwrap();
    assert_eq!(write_examples(&days, &f), 4);
    for (name, ty) in [("objekt", "text"), ("ziel", "text"), ("gueltig_ab", "datum"), ("gueltig_bis", "datum"), ("abteilung", "text"), ("stelle", "text"), ("person", "text")] {
        f.write(&format!("p/merkmale/{name}.yaml"), format!("merkmal: {name}\ntyp: {ty}\n"));
    }
    f.write("p/tabellen/beziehungen_roh.yaml", "tabelle: beziehungen_roh\nart: rohdaten\ndatei: daten/b.csv\nlieferung: vollstaendig\nfelder: {objekt: text, ziel: text, gueltig_ab: datum, gueltig_bis: datum}\n");
    f.write("p/umrechnungen/beziehungen.sql", "SELECT objekt, ziel, gueltig_ab, gueltig_bis FROM beziehungen_roh");
    f.write("p/daten/b.csv", "objekt,ziel,gueltig_ab,gueltig_bis\nE,S1,20260101,99991231\nE,S2,20260101,99991231\nS1,P,20260101,\nS2,P,20260101,20260531\n");
    f.ok(&["ausfuehren", "@p"]);
    let show = |day: &str| f.ok(&["bericht", "@p", "besetzung_verlauf", "--stichtag", day]);
    let last = |text: String| text.lines().rfind(|l| !l.starts_with("Gesamt: ")).unwrap().split_whitespace().rev().take(2).collect::<Vec<_>>().join(" ");
    assert_eq!((last(show("2026-05-31")), last(show("2026-06-01"))), ("1 2".into(), "1 1".into()));
}

fn entry<'a>(key: [&str; 2], seen: &'a str, new: &'a str) -> Entry<'a> {
    let key = key.map(|k| (!k.is_empty()).then(|| k.to_string())).to_vec();
    Entry { planning: "absatz_planung", version: "plan", key, seen, new, user: "ich" }
}

#[test]
fn entries_become_differences() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let mut put = |key, seen, new| enter(&p, &entry(key, seen, new), &Reach::All, &mut store);
    put(["0010", "202701"], "", "1.200").unwrap();
    put(["0010", "202701"], "1.200", "900").unwrap();
    put(["0010", "202701"], "900", "900").unwrap();
    // A month and a product that do not exist yet, and rows without a product.
    put(["0099", "202712"], "0", "7").unwrap();
    put(["", "202712"], "", "1").unwrap();
    // Somebody else was faster.
    assert!(matches!(put(["0010", "202701"], "1.200", "5"), Err(Refused::Changed(m)) if m.contains("auf 900 ")));
    for (key, seen, new) in [(["0010", "x"], "", "1"), (["0010", "202701"], "900", "1,5"), (["0010", "202701"], "900", "viel")] {
        assert!(matches!(put(key, seen, new), Err(Refused::Wrong(_))), "{key:?} {new}");
    }
    let m = mask(&p, "absatz_planung", "plan", &actual(&p, "absatz_planung", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
    let cells: Vec<Vec<_>> = m.lines.iter().map(|l| l.1.iter().map(|c| (c.actual, c.plan)).collect()).collect();
    assert_eq!(m.across.iter().map(ToString::to_string).collect::<Vec<_>>(), ["202701", "202702", "202712"]);
    let none = (None, None);
    assert_eq!(cells, [
        [(Some(110), Some(900)), (Some(-5), None), none],
        [(Some(50), None), (Some(201), None), none],
        [none, none, (None, Some(7))],
        [none, none, (None, Some(1))],
    ]);
    assert_eq!((m.totals.1.actual, m.totals.1.plan), (Some(356), Some(908)));
    drop(store);
    assert_eq!(f.query("SELECT differenz, nutzer FROM absatz_planung_journal WHERE monat = 202701"), ["1200|ich", "-300|ich"]);
}

#[test]
fn sums_are_spread_over_the_cells_below() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    // None stands for the sum.
    let put = |key: [Option<&str>; 2], seen, new, reach: &Reach, store: &mut Store| {
        let e = Entry { planning: "plan", version: "plan", key: key.map(|k| k.map(String::from)).to_vec(), seen, new, user: "x" };
        jssdb_platform::spread(&p, &e, &key.map(|k| k.is_none()), &ist, reach, store).map(|d| d.message)
    };
    let plan = |store: &Store| {
        let m = mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap();
        m.lines.iter().map(|l| l.1.iter().map(|c| c.plan.unwrap_or(0)).collect::<Vec<_>>()).collect::<Vec<_>>()
    };
    // Ist: A 11 and 0, B 100 and 1000, C 10000 and 0.
    let done = put([None, Some("1")], "", "20.222", &Reach::All, &mut store).unwrap();
    assert_eq!((done.as_str(), plan(&store)), ("Verteilt wie das Ist. Geänderte Werte: 3.", vec![vec![22, 0], vec![200, 0], vec![20000, 0]]));
    // Now along the plan, although ist is different.
    assert!(put([None, None], "20.222", "10.111", &Reach::All, &mut store).unwrap().contains("wie der bisherige Plan"));
    assert_eq!(plan(&store), [[11, 0], [100, 0], [10000, 0]]);
    assert!(matches!(put([None, None], "20.222", "1", &Reach::All, &mut store), Err(Refused::Changed(m)) if m.contains("auf 10.111 ")));
    // A month that nobody has planned yet, with the shares of the others.
    let done = put([None, Some("3")], "", "1.011", &Reach::All, &mut store).unwrap();
    assert!(done.contains("mit den Anteilen der übrigen"), "{done}");
    assert_eq!(plan(&store), [[11, 0, 1], [100, 0, 10], [10000, 0, 1000]]);
    // Nothing goes to cells that somebody may not see, nor does the sum tell of them.
    let reach = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    assert!(matches!(put([None, Some("1")], "10.111", "5", &reach, &mut store), Err(Refused::Changed(m)) if m.contains("auf 11 ")));
    put([None, None], "12", "24", &reach, &mut store).unwrap();
    assert_eq!(plan(&store), [[22, 0, 2], [100, 0, 10], [10000, 0, 1000]]);
    for key in ["B", "neu"] {
        assert!(matches!(put([Some(key), None], "", "5", &reach, &mut store), Err(Refused::Wrong(m)) if m.contains("keine Werte")));
    }
    // To nothing.
    put([None, None], "11.134", "", &Reach::All, &mut store).unwrap();
    assert!(plan(&store).iter().flatten().all(|v| *v == 0));
}

#[test]
fn scenarios_build_on_versions() {
    let f = with_roles();
    f.change("p/planungen/plan.yaml", "versionen: [plan]\n", "versionen: [plan, forecast]\nszenarien: {gut: plan, sehr_gut: gut}\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let mut put = |version, seen, new| {
        let e = Entry { planning: "plan", version, key: vec![Some("A".into()), Some("1".into())], seen, new, user: "x" };
        enter(&p, &e, &Reach::All, &mut store).unwrap();
        ["plan", "forecast", "gut", "sehr_gut"].map(|v| mask(&p, "plan", v, &ist, &Reach::All, store.database()).unwrap().totals.1.plan)
    };
    assert_eq!(put("plan", "", "100"), [Some(100), None, Some(100), Some(100)]);
    assert_eq!(put("gut", "100", "120"), [Some(100), None, Some(120), Some(120)]);
    assert_eq!(put("sehr_gut", "120", "150"), [Some(100), None, Some(120), Some(150)]);
    // What changes below comes through.
    assert_eq!(put("plan", "100", "90"), [Some(90), None, Some(110), Some(140)]);
    assert_eq!(put("forecast", "", "1"), [Some(90), Some(1), Some(110), Some(140)]);
    drop(store);
    assert_eq!(f.query("SELECT version, differenz FROM plan_journal ORDER BY zeit"), ["plan|100", "gut|20", "sehr_gut|30", "plan|-10", "forecast|1"]);
    for (wrong, message) in [("{a: b, b: plan}", "braucht eine Version"), ("{plan: forecast}", "gibt es schon"), ("{ist: plan}", "gibt es schon"), ("{a: a}", "braucht eine Version"), ("[a]", "muss so aussehen")] {
        f.change("p/planungen/plan.yaml", "{gut: plan, sehr_gut: gut}", wrong);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains("plan.yaml:6") && e.contains(message), "{e}");
        f.change("p/planungen/plan.yaml", wrong, "{gut: plan, sehr_gut: gut}");
    }
}

#[test]
fn locks_hold_and_entries_can_be_taken_back() {
    use jssdb_platform::{lock, spread, take_back};
    use jssdb_types::Value;
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let plan = &p.plannings["plan"];
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let entry = |product: Option<&str>, month: Option<&str>, seen, new| Entry {
        planning: "plan", version: "plan", key: vec![product.map(String::from), month.map(String::from)], seen, new, user: "x",
    };
    let total = |store: &Store| mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap().totals.1.plan.unwrap_or(0);
    let all = &Reach::All;
    let whole = spread(&p, &entry(None, None, "", "11.111"), &[true, true], &ist, all, &mut store).unwrap();
    assert_eq!(whole.entries.len(), 4);

    // The first month is closed. A new total goes to the others alone.
    lock("plan", plan, "plan", Some(&Value::Int64(1)), true, "x", &mut store).unwrap();
    assert!(matches!(enter(&p, &entry(Some("A"), Some("1"), "11", "5"), all, &mut store), Err(Refused::Wrong(m)) if m.contains("gesperrt")));
    assert!(matches!(spread(&p, &entry(None, Some("1"), "10.111", "5"), &[true, false], &ist, all, &mut store), Err(Refused::Wrong(m)) if m.contains("gesperrt")));
    let done = spread(&p, &entry(None, None, "11.111", "12.111"), &[true, true], &ist, all, &mut store).unwrap();
    assert!(done.message.ends_with("Gesperrt und deshalb geblieben: 3.") && done.entries.len() == 1, "{done:?}");
    assert!(matches!(take_back(&p, "plan", "plan", &whole, all, "x", &mut store), Err(Refused::Wrong(m)) if m.contains("gesperrt")));
    take_back(&p, "plan", "plan", &done, all, "x", &mut store).unwrap();
    assert_eq!(total(&store), 11111);
    // It outlives the program, and a run.
    drop(store);
    f.ok(&["ausfuehren", "@p"]);
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    assert!(enter(&p, &entry(Some("A"), Some("1"), "11", "5"), all, &mut store).is_err());
    lock("plan", plan, "plan", Some(&Value::Int64(1)), false, "x", &mut store).unwrap();
    let mine = enter(&p, &entry(Some("A"), Some("1"), "11", "5"), all, &mut store).unwrap();
    lock("plan", plan, "plan", None, true, "x", &mut store).unwrap();
    assert!(enter(&p, &entry(Some("B"), Some("2"), "1.000", "5"), all, &mut store).is_err());
    lock("plan", plan, "plan", None, false, "x", &mut store).unwrap();

    // Not over the head of somebody who changed it since, nor without rights.
    let reach = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    assert!(matches!(take_back(&p, "plan", "plan", &whole, &reach, "x", &mut store), Err(Refused::Wrong(m)) if m.contains("keine Rechte")));
    enter(&p, &entry(Some("A"), Some("1"), "5", "6"), all, &mut store).unwrap();
    assert!(matches!(take_back(&p, "plan", "plan", &mine, all, "x", &mut store), Err(Refused::Changed(_))));
    assert_eq!(total(&store), 11106);

    // Only who sees everything may lock.
    let may = |roles: &[&str]| rights_of(&p, &roles.iter().map(|r| r.to_string()).collect::<Vec<_>>()).lock(&p, "plan");
    assert!(may(&["alles"]) && !may(&["obst"]) && !may(&["nord"]));
}

#[test]
fn drafts_are_private_until_they_are_published() {
    use jssdb_platform::{discard, draft, lock, publish, take_back};
    use jssdb_types::Value;
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    // A name that would end a text in SQL.
    let (anna, ben) = (draft("plan", "o'anna"), draft("plan", "ben"));
    let set = |version: &str, product: &str, month: &str, seen, new, store: &mut Store| {
        let key = vec![Some(product.to_string()), Some(month.to_string())];
        enter(&p, &Entry { planning: "plan", version, key, seen, new, user: "x" }, &Reach::All, store)
    };
    let see = |version: &str, reach: &Reach, store: &Store| mask(&p, "plan", version, &ist, reach, store.database()).unwrap();
    let total = |version: &str, store: &Store| see(version, &Reach::All, store).totals.1.plan.unwrap_or(0);
    let all = &Reach::All;
    set("plan", "A", "1", "", "10", &mut store).unwrap();
    set(&anna, "A", "1", "10", "15", &mut store).unwrap();
    set(&anna, "B", "2", "", "100", &mut store).unwrap();
    set(&ben, "A", "1", "10", "11", &mut store).unwrap();
    assert_eq!([&*anna, &ben, "plan"].map(|v| total(v, &store)), [115, 11, 10]);
    assert_eq!(see(&anna, all, &store).lines.iter().flat_map(|l| &l.1).filter(|c| c.draft).count(), 2);

    // Somebody else changes a value below. Nobody publishes a sum that they have not seen.
    let seen = see(&anna, all, &store).state;
    set("plan", "A", "1", "10", "20", &mut store).unwrap();
    assert!(matches!(publish(&p, "plan", &anna, &seen, (all, all), "x", &mut store), Err(Refused::Changed(_))));
    assert_eq!((total(&anna, &store), total("plan", &store)), (125, 20));

    // What is locked meanwhile stays in the draft, and so does what is beyond the rights.
    let plan = &p.plannings["plan"];
    lock("plan", plan, "plan", Some(&Value::Int64(1)), true, "x", &mut store).unwrap();
    assert!(set(&anna, "A", "1", "25", "5", &mut store).is_err());
    let few = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    let state = see(&anna, &few, &store).state;
    assert!(matches!(publish(&p, "plan", &anna, &state, (&few, &few), "x", &mut store), Err(Refused::Wrong(_))));
    let state = see(&anna, all, &store).state;
    let done = publish(&p, "plan", &anna, &state, (all, all), "x", &mut store).unwrap();
    assert!(done.message.ends_with("Rechte: 1."), "{done:?}");
    assert_eq!([&*anna, &ben, "plan"].map(|v| total(v, &store)), [125, 121, 120]);
    take_back(&p, "plan", "plan", &done, all, "x", &mut store).unwrap();
    assert_eq!((total(&anna, &store), total("plan", &store)), (25, 20));

    // Drafts outlive a run. An empty one has nothing to publish.
    drop(store);
    f.ok(&["ausfuehren", "@p"]);
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    discard(&p, "plan", &anna, "x", &mut store).unwrap();
    assert_eq!([&*anna, &ben, "plan"].map(|v| total(v, &store)), [20, 21, 20]);
    let state = see(&anna, all, &store).state;
    assert!(matches!(publish(&p, "plan", &anna, &state, (all, all), "x", &mut store), Err(Refused::Wrong(m)) if m.contains("ändert nichts")));
}

/// The tree `sortiment` over the products A and B; C is in no node.
fn with_hierarchy() -> Folder {
    let f = with_roles();
    f.write("p/hierarchien/sortiment.yaml", "hierarchie: sortiment\nmerkmal: produkt\nbezeichnung: Sortiment\nbaum:\n  Essen:\n    - Frisch: [A, Z]\n    - B\n  Leer: [Y]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [sortiment]\nkennzahlen: [menge]\nzwischensummen: ja\n");
    f.change("p/planungen/plan.yaml", "kennzahl", "hierarchie: sortiment\nkennzahl");
    f.change("p/rollen/nord.yaml", "werte: {region: [Nord]}", "planungen: alle\nwerte: {sortiment: [Frisch]}");
    f
}

#[test]
fn hierarchies_of_any_depth_have_sums_for_their_nodes() {
    let f = with_hierarchy();
    f.ok(&["ausfuehren", "@p"]);
    let want = "\
sortiment            menge
Essen                1.111
  Frisch                11
    A                   11
  B                  1.100
(nicht zugeordnet)  10.000
  C                 10.000
Summe               11.111
";
    assert_eq!(f.ok(&["bericht", "@p", "summe"]), want);
    // Below another Merkmal, above another one, and beside a plan.
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [region, sortiment, monat]\nkennzahlen: [menge]\nzwischensummen: ja\n");
    let out = f.ok(&["bericht", "@p", "summe"]);
    let lines: Vec<_> = out.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    assert_eq!(lines, [
        "Nord Essen 1 101", "Nord Essen Summe 101", "Nord Frisch 1 1", "Nord Frisch Summe 1", "Nord A 1 1", "Nord A Summe 1",
        "Nord B 1 100", "Nord B Summe 100", "Nord (nicht zugeordnet) 1 10.000", "Nord (nicht zugeordnet) Summe 10.000",
        "Nord C 1 10.000", "Nord C Summe 10.000", "Nord Summe 10.101",
        "West Essen 1 10", "West Essen 2 1.000", "West Essen Summe 1.010", "West Frisch 1 10", "West Frisch Summe 10", "West A 1 10", "West A Summe 10",
        "West B 2 1.000", "West B Summe 1.000", "West Summe 1.010", "Summe 11.111",
    ]);
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [sortiment]\nspalten: monat\nkennzahlen: [menge]\nplan: {plan: [plan]}\n");
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    // A role that sees a node sees what is below it.
    let reach = rights_of(&p, &["nord".into()]).report(&p, "summe");
    let r = report(&p, "summe", &reach, store.database()).unwrap();
    assert_eq!(r.lines.iter().map(|(k, _)| r.head(k).join("")).collect::<Vec<_>>(), ["Essen", "Frisch", "A"]);
    assert_eq!(r.places, [(0, true), (1, true), (2, false)]);
}

#[test]
fn hierarchies_come_from_tables_too() {
    let f = with_hierarchy();
    // B has something below it and values of its own. The parent `Alles` has no row.
    f.write("p/daten/h.csv", "knoten,eltern,bezeichnung\nB,Alles,\nA,B,\nC,X,\nX,Alles,Rest\n");
    f.write("p/tabellen/h_roh.yaml", "tabelle: h_roh\nart: rohdaten\ndatei: daten/h.csv\nfelder: {knoten: text, eltern: text, bezeichnung: text}\n");
    f.write("p/tabellen/h.yaml", "tabelle: h\nart: bestand\nschluessel: [knoten]\nfelder: [eltern, bezeichnung]\naus: umrechnungen/h.sql\n");
    f.write("p/umrechnungen/h.sql", "SELECT knoten, eltern, bezeichnung FROM h_roh");
    for n in ["knoten", "eltern", "bezeichnung"] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: text\n"));
    }
    f.write("p/hierarchien/sortiment.yaml", "hierarchie: sortiment\nmerkmal: produkt\ntabelle: h\n");
    f.ok(&["ausfuehren", "@p"]);
    let want = "sortiment   menge\nAlles      11.111\n  B         1.111\n    B       1.100\n    A          11\n  X Rest   10.000\n    C      10.000\nSumme      11.111\n";
    assert_eq!(f.ok(&["bericht", "@p", "summe"]), want);
    // The same table with days: A moves to the rest.
    let state = |f: &Folder, key: &str, column: &str| {
        f.write("p/tabellen/h.yaml", format!("tabelle: h\nart: bestand\nschluessel: [{key}]\nfelder: [eltern, bezeichnung]\naus: umrechnungen/h.sql\n"));
        f.write("p/tabellen/h_roh.yaml", format!("tabelle: h_roh\nart: rohdaten\ndatei: daten/h.csv\nfelder: {{knoten: text, {column}eltern: text, bezeichnung: text}}\n"));
        f.write("p/umrechnungen/h.sql", format!("SELECT {key}, eltern, bezeichnung FROM h_roh"));
        let _ = fs::remove_dir_all(f.0.join("p/datenbank"));
    };
    f.write("p/merkmale/gueltig_ab.yaml", "merkmal: gueltig_ab\ntyp: datum\n");
    f.write("p/daten/h.csv", "knoten,gueltig_ab,eltern,bezeichnung\nA,2020-01-01,B,\nC,2020-01-01,X,\nX,2020-01-01,,Rest\nX,2026-01-01,,Neu\nA,2026-01-01,X,\nA,2999-01-01,B,\n");
    state(&f, "knoten, gueltig_ab", "gueltig_ab: datum, ");
    f.ok(&["ausfuehren", "@p"]);
    let short = |f: &Folder| f.ok(&["bericht", "@p", "summe"]).lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("/");
    assert_eq!(short(&f), "sortiment menge/X Neu 10.011/A 11/C 10.000/(nicht zugeordnet) 1.100/B 1.100/Summe 11.111");
    f.change("p/berichte/summe.yaml", "zeilen", "stichtag: 2025-12-31\nzeilen");
    assert_eq!(short(&f), "sortiment menge/B 1.111/B 1.100/A 11/X Rest 10.000/C 10.000/Summe 11.111");
    f.change("p/berichte/summe.yaml", "stichtag: 2025-12-31\n", "");
    state(&f, "knoten", "");
    f.write("p/daten/h.csv", "knoten,eltern,bezeichnung\nX,C,\nC,X,\nB,,\n");
    f.ok(&["ausfuehren", "@p"]);
    let error = f.app(&["bericht", "@p", "summe"]).unwrap_err();
    assert!(error.contains("im Kreis: X, C"), "{error}");
}

#[test]
fn a_running_sum_begins_anew_for_a_node_and_a_value_of_the_same_name() {
    let f = with_hierarchy();
    // C 10.000 in month 1, B 100 in month 1 and 1.000 in month 2.
    f.write("p/hierarchien/sortiment.yaml", "hierarchie: sortiment\nmerkmal: produkt\nbaum:\n  C: [C]\n  B:\n    - B\n    - Frisch: [A]\n");
    let report = |more: &str| {
        f.write("p/berichte/summe.yaml", format!("bericht: summe\nsicht: s\nzeilen: [sortiment, monat]\nkennzahlen: [menge]\nberechnet: {{bisher: {{kumuliert: menge}}}}\n{more}"));
        f.ok(&["bericht", "@p", "summe"]).lines().skip(1).filter(|l| !l.starts_with("Gesamt")).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>()
    };
    f.ok(&["ausfuehren", "@p"]);
    let want = ["C 1 10.000 10.000", "C 1 10.000 10.000", "B 1 111 111", "B 2 1.000 1.111", "B 1 100 100", "B 2 1.000 1.100", "Frisch 1 11 11", "A 1 11 11"];
    assert_eq!(report(""), want);
    let with_sums = report("zwischensummen: ja\n");
    assert_eq!(with_sums.iter().filter(|l| !l.contains("Summe")).collect::<Vec<_>>(), want.iter().collect::<Vec<_>>());
}

#[test]
fn a_value_that_a_table_spells_in_two_ways_does_not_count_twice() {
    let f = with_hierarchy();
    f.write("p/daten/h.csv", "knoten,eltern\n1,Q1\n01,Q1\n2,Q1\n");
    f.write("p/tabellen/h_roh.yaml", "tabelle: h_roh\nart: rohdaten\ndatei: daten/h.csv\nfelder: {knoten: text, eltern: text}\n");
    f.write("p/tabellen/h.yaml", "tabelle: h\nart: bestand\nschluessel: [knoten]\nfelder: [eltern]\naus: umrechnungen/h.sql\n");
    f.write("p/umrechnungen/h.sql", "SELECT knoten, eltern FROM h_roh");
    for n in ["knoten", "eltern"] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: text\n"));
    }
    f.write("p/hierarchien/kalender.yaml", "hierarchie: kalender\nmerkmal: monat\ntabelle: h\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [kalender]\nkennzahlen: [menge]\n");
    f.ok(&["ausfuehren", "@p"]);
    let out = f.app(&["bericht", "@p", "summe"]);
    assert!(out.as_ref().is_err_and(|e| e.contains("'1' steht mehrfach in der Hierarchie 'kalender'")), "{out:?}");
}

#[test]
fn a_sum_is_spread_below_a_node() {
    let f = with_hierarchy();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let put = |node: &str, month: Option<&str>, seen, new, reach: &Reach, store: &mut Store| {
        let key = vec![Some(node.to_string()), month.map(String::from)];
        let e = Entry { planning: "plan", version: "plan", key, seen, new, user: "x" };
        jssdb_platform::spread(&p, &e, &[true, month.is_none()], &ist, reach, store).map(|d| d.message)
    };
    let show = |reach: &Reach, store: &Store| {
        let m = mask(&p, "plan", "plan", &ist, reach, store.database()).unwrap();
        let sum = |cells: &[jssdb_platform::Cell], total: jssdb_platform::Cell| {
            cells.iter().chain([&total]).map(|c| c.plan.map_or("-".into(), |v| v.to_string())).collect::<Vec<_>>().join(" ")
        };
        let line = |place: &Place| match place {
            Place::Line(i, level) => format!("{level} {} {}", m.lines[*i].0[0], sum(&m.lines[*i].1, m.lines[*i].2)),
            Place::Node(n) => format!("{} {}: {}", n.level, n.name, sum(&n.cells, n.total)),
        };
        m.hierarchy.as_ref().unwrap().1.iter().map(line).collect::<Vec<_>>()
    };
    let all = &Reach::All;
    // As `ist`: A 11 and B 100 in month 1, B 1000 in month 2.
    put("Essen", None, "", "2.222", all, &mut store).unwrap();
    assert_eq!(show(all, &store), ["0 Essen: 222 2000 2222", "1 Frisch: 22 - 22", "2 A 22 - 22", "1 B 200 2000 2200", "0 (nicht zugeordnet): - - -", "1 C - - -"]);
    put("Frisch", Some("1"), "22", "30", all, &mut store).unwrap();
    put("(nicht zugeordnet)", None, "", "7", all, &mut store).unwrap();
    // A new month gets the shares of the others, but only below the node.
    put("Essen", Some("3"), "", "223", all, &mut store).unwrap();
    assert_eq!(show(all, &store), ["0 Essen: 230 2000 223 2453", "1 Frisch: 30 - 3 33", "2 A 30 - 3 33", "1 B 200 2000 220 2420", "0 (nicht zugeordnet): 7 - - 7", "1 C 7 - - 7"]);
    assert!(matches!(put("Frisch", Some("1"), "22", "1", all, &mut store), Err(Refused::Changed(_))));
    assert!(matches!(put("Gibts nicht", None, "", "1", all, &mut store), Err(Refused::Wrong(m)) if m.contains("den Knoten")));
    // Whoever sees only a part spreads only over that.
    let few = rights_of(&p, &["nord".into()]).planning(&p, "plan");
    put("Essen", Some("1"), "30", "31", &few, &mut store).unwrap();
    assert_eq!(show(&few, &store), ["0 Essen: 31 3 34", "1 Frisch: 31 3 34", "2 A 31 3 34"]);
    assert!(show(all, &store)[0].starts_with("0 Essen: 231 "));
}

#[test]
fn wrong_hierarchies_are_found() {
    let f = with_hierarchy();
    let check = || {
        let (p, problems) = Project::read(&f.0.join("p")).unwrap();
        jssdb_platform::check(&p, problems).iter().map(|p| p.to_string()).collect::<Vec<_>>()
    };
    assert_eq!(check(), [""; 0]);
    let good = f.read("p/hierarchien/sortiment.yaml");
    for (from, to, want) in [
        ("[A, Z]", "[A, B]", "sortiment.yaml:7: 'B' steht mehrfach"),
        ("Leer", "Frisch", "den Knoten 'Frisch' gibt es mehrfach"),
        ("Leer", "(nicht zugeordnet)", "ein Knoten kann nicht"),
        ("[A, Z]", "", "hier fehlen Werte"),
        ("Frisch", "Kalt", "hat keinen Knoten 'Frisch'"),
        ("merkmal: produkt", "merkmal: produgt", "meinst du 'produkt'"),
        ("merkmal: produkt", "merkmal: monat", "'A' ist kein Wert vom Typ ganzzahl"),
        ("merkmal: produkt", "merkmal: monat", "das hier nicht in den Zeilen steht"),
        ("baum:", "tabelle: a\nbaum:", "entweder 'baum' oder 'tabelle'"),
    ] {
        f.change("p/hierarchien/sortiment.yaml", from, to);
        assert!(check().iter().any(|m| m.contains(want)), "{want}: {:?}", check());
        f.write("p/hierarchien/sortiment.yaml", &good);
    }
    f.write("p/hierarchien/sortiment.yaml", "hierarchie: sortiment\nmerkmal: produkt\ntabelle: a\n");
    assert!(check().iter().any(|m| m.contains("muss ein Bestand mit schluessel: [knoten]")));
    f.write("p/hierarchien/sortiment.yaml", &good);
    f.write("p/berichte/geheim.yaml", "bericht: geheim\nsicht: s\nzeilen: [sortiment, produkt]\nkennzahlen: [menge]\n");
    assert!(check().iter().any(|m| m.contains("kann nicht noch einmal vorkommen")), "{:?}", check());
    f.write("p/merkmale/sortiment.yaml", "merkmal: sortiment\ntyp: text\n");
    assert!(check().iter().any(|m| m.contains("heißt schon ein Merkmal")));
}

#[test]
fn reports_show_what_is_planned() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    f.change("p/planungen/plan.yaml", "versionen: [plan]", "versionen: [plan]\nszenarien: {mehr: plan}");
    f.change("p/rollen/nord.yaml", "[summe]", "[geheim]");
    let with = |rows: &str, more: &str| {
        f.write("p/berichte/summe.yaml", format!("bericht: summe\nsicht: s\nzeilen: {rows}\nkennzahlen: [menge]\n{more}"));
        Project::read(&f.0.join("p")).unwrap().0
    };
    let p = with("[gruppe, monat]", "plan: {plan: [plan, mehr]}\nabweichung: ja\nzwischensummen: ja\n");
    assert_eq!(jssdb_platform::check(&p, Vec::new()), []);
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let mut set = |version: &str, product: &str, month: &str, seen, new| {
        let key = vec![Some(product.to_string()), Some(month.to_string())];
        enter(&p, &Entry { planning: "plan", version, key, seen, new, user: "x" }, &Reach::All, &mut store).unwrap();
    };
    set("plan", "A", "1", "", "15");
    set("plan", "B", "3", "", "40");
    set("mehr", "A", "1", "15", "20");
    // Nobody finds a draft in a report.
    set("plan/x", "A", "1", "15", "999");
    let show = |p: &Project, reach: &Reach| {
        let r = report(p, "summe", reach, store.database()).unwrap();
        let line = |(k, v): &(Vec<jssdb_types::Value>, Vec<jssdb_types::Value>)| {
            let all = r.head(k).into_iter().chain(v.iter().map(|v| if *v == jssdb_types::Value::Null { "-".into() } else { v.to_string() }));
            all.collect::<Vec<_>>().join(" ")
        };
        (r.measures.iter().map(|m| m.name.clone()).collect::<Vec<_>>().join(", "), r.lines.iter().map(line).collect::<Vec<_>>())
    };
    let (head, lines) = show(&p, &Reach::All);
    assert_eq!(head, "menge, menge plan, menge Abweichung zu plan, menge mehr, menge Abweichung zu mehr");
    assert_eq!(lines, [
        "Brot 1 100 - 100 - 100", "Brot 2 1000 - 1000 - 1000", "Brot 3 - 40 -40 40 -40", "Brot Summe 1100 40 1060 40 1060",
        "Obst 1 11 15 -4 20 -9", "Obst Summe 11 15 -4 20 -9",
        "(leer) 1 10000 - 10000 - 10000", "(leer) Summe 10000 - 10000 - 10000",
        "Summe  11111 55 11056 60 11051",
    ]);
    let few = rights_of(&p, &["obst".into()]).report(&p, "summe");
    assert_eq!(show(&p, &few).1, ["Obst 1 11 15 -4 20 -9", "Obst Summe 11 15 -4 20 -9", "Summe  11 15 -4 20 -9"]);
    let p = with("[produkt]", "spalten: monat\nplan: {plan: plan}\n");
    assert_eq!(show(&p, &Reach::All).1, ["A 11 15 - - - -", "B 100 - 1000 - - 40", "C 10000 - - - - -"]);

    // This role is limited by a Merkmal that nobody plans by.
    f.change("p/rollen/nord.yaml", "[geheim]", "[summe]");
    for (rows, more, want) in [
        ("[region]", "plan: {plan: [plan]}\n", "nach 'region' lässt sich die Planung 'plan' nicht aufteilen"),
        ("[monat]", "plan: {plan: [plan]}\n", "'werte' beschränkt 'region', aber die Planung 'plan' im Bericht 'summe'"),
        ("[monat]", "plan: {plan: [paln]}\n", "hat keine Version 'paln', meinst du 'plan'"),
        ("[monat]", "plan: {pln: [plan]}\n", "die Planung 'pln' gibt es nicht"),
        ("[monat]", "plan: [plan]\n", "'plan' muss so aussehen"),
        ("[monat]", "abweichung: ja\n", "'abweichung' braucht 'plan'"),
    ] {
        with(rows, more);
        let (p, problems) = Project::read(&f.0.join("p")).unwrap();
        let problems = jssdb_platform::check(&p, problems);
        assert!(problems.iter().any(|p| p.message.contains(want)), "{want}: {problems:?}");
    }
}

/// A long log is folded into the table files while people plan, and no entry gets lost.
#[test]
fn people_plan_while_the_log_is_folded() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let files = root.join("datenbank");
    let mut store = Store::open(&files).unwrap();
    let field = |n: &str| jssdb_types::Field::new(n, jssdb_types::DataType::Int64, false);
    let many = |n: i64| {
        let numbers = |f: i64| jssdb_storage::Column::from_values(jssdb_types::DataType::Int64, (0..n).map(|i| jssdb_types::Value::Int64(i.wrapping_mul(f) ^ 0x5bd1_e995_1234_5678))).unwrap();
        jssdb_storage::Table::new(jssdb_types::Schema::new(vec![field("a"), field("b")]), vec![numbers(0x5851_f42d_4c95_7f2d >> 24), numbers(77_777_777_777)]).unwrap()
    };
    store.create_table("gross", many(0)).unwrap();
    let part = many(900_000);
    while store.log_bytes() < 65 << 20 {
        store.append("gross", &part).unwrap();
    }
    let rows = store.database().table("gross").unwrap().rows();
    let log = || {
        let names = std::fs::read_dir(&files).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap());
        let mut logs: Vec<_> = names.filter(|n| n.starts_with("log-")).collect();
        logs.sort();
        logs
    };
    let before = log();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let r = root.clone();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&r).unwrap().0, store, Options::default()));
    let ask = move |method: &str, path: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let at = "name=absatz_planung&version=plan";
    let cell = |answer: &str| answer.split_once(r#"["110",""#).unwrap().1.split('"').next().unwrap().to_string();
    let begin = std::time::Instant::now();
    let (mut entries, mut left) = (0, 5);
    // Some more after the end.
    while left > 0 {
        let seen = cell(&ask("GET", &format!("/api/planung?{at}"), ""));
        entries += 1;
        let answer = ask("POST", "/api/planung", &format!("{at}&merkmal=0010&merkmal=202701&gesehen={seen}&neu={entries}"));
        assert!(answer.contains("200 OK"), "{answer}");
        assert!(begin.elapsed().as_secs() < 60, "the log is still there");
        left -= usize::from(log() != before);
    }
    assert_eq!(cell(&ask("GET", &format!("/api/planung?{at}"), "")), entries.to_string());
    // What a new start would find, since the server has the original.
    let copy = f.0.join("kopie");
    std::fs::create_dir(&copy).unwrap();
    for f in std::fs::read_dir(&files).unwrap().map(|f| f.unwrap()).filter(|f| f.file_name() != "LOCK") {
        std::fs::copy(f.path(), copy.join(f.file_name())).unwrap();
    }
    let s = Store::open(&copy).unwrap();
    assert_eq!(s.database().table("gross").unwrap().rows(), rows);
    assert!(s.log_bytes() < 1 << 20, "{}", s.log_bytes());
}

/// Five people add to the same few cells at once, some in a draft that they publish. Whoever is
/// refused looks again and repeats it. In the end nothing may be missing.
#[test]
fn no_entry_is_lost_when_many_plan_at_once() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let store = Store::open(root.join("datenbank")).unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let ask = move |path: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        let (method, path, body) = if path == "GET" { ("GET", format!("/api/planung?{body}"), "") } else { ("POST", path.to_string(), body) };
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let at = "name=absatz_planung&version=plan";
    let after = |answer: &str, mark: &str| answer.split_once(mark).unwrap().1.split('"').next().unwrap().to_string();
    // The plan of one product in one month, which has the only cell with this `ist`.
    let cell = move |answer: &str| after(answer, r#"["110",""#);
    let number = |s: &str| s.replace('.', "").parse::<i64>().unwrap_or(0);
    let refused = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for person in 0..5 {
            let refused = &refused;
            scope.spawn(move || {
                // All drafts here belong to the same user, so only one of them works in it.
                let mode = if person == 0 { "&entwurf=ja" } else { "" };
                for _ in 0..20 {
                    loop {
                        let seen = cell(&ask("GET", &format!("{at}{mode}")));
                        let new = number(&seen) + 1;
                        let answer = ask("/api/planung", &format!("{at}{mode}&merkmal=0010&merkmal=202701&gesehen={seen}&neu={new}"));
                        if answer.contains("200 OK") {
                            break;
                        }
                        assert!(answer.starts_with("HTTP/1.1 409"), "{answer}");
                        refused.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    loop {
                        if person > 0 {
                            break;
                        }
                        let state = after(&ask("GET", &format!("{at}{mode}")), r#""stand":""#);
                        let answer = ask("/api/veroeffentlichen", &format!("{at}{mode}&stand={state}"));
                        if answer.contains("200 OK") {
                            break;
                        }
                        assert!(answer.starts_with("HTTP/1.1 409"), "{answer}");
                    }
                }
            });
        }
    });
    assert_eq!(cell(&ask("GET", at)), "100", "refused: {refused:?}");
}

#[test]
fn the_browser_is_served_and_other_pages_are_not() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let store = Store::open(root.join("datenbank")).unwrap();
    // The thread ends with the test.
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let ask = |method: &str, path: &str, headers: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let host = format!("Host: {addr}\r\n");
    let ours = format!("{host}Origin: http://{addr}\r\nX-JSSDB: 1\r\n");
    let mask = "/api/planung?name=absatz_planung&version=plan";
    assert!(ask("GET", "/", &host, "").contains("<html data-farben=\"blau\" lang=\"de\">"));
    assert!(ask("GET", "/api/app", &host, "").contains(r#"{"name":"absatz_planung","titel":"Planung Absatz","versionen":["plan"],"szenarien":{},"aendern":true,"uebernehmen":true,"funktionen":[]}"#));
    let report = ask("GET", "/api/bericht?name=absatz_bericht", &host, "");
    assert!(report.contains(r#""110""#), "{report}");
    assert!(ask("POST", "/api/uebernehmen", &ours, "name=absatz_planung&version=plan").contains("200 OK"));
    assert!(ask("POST", "/api/uebernehmen", &ours, "name=absatz_planung&version=plan").contains("steht schon etwas"));
    let cell = "name=absatz_planung&version=plan&merkmal=0010&merkmal=202701&gesehen=110&neu=";
    let answer = ask("POST", "/api/planung", &ours, &format!("{cell}1.000"));
    assert!(answer.contains(r#""gesamt":["356","1.246"]"#), "{answer}");
    assert!(ask("POST", "/api/planung", &ours, &format!("{cell}5")).starts_with("HTTP/1.1 409"));
    let sum = "name=absatz_planung&version=plan&alle=&alle=&gesehen=1.246&neu=2.492";
    let answer = ask("POST", "/api/planung", &ours, sum);
    assert!(answer.contains(r#""meldung":"Verteilt"#) && answer.contains(r#""gesamt":["356","2.492"]"#), "{answer}");
    let at = "name=absatz_planung&version=plan";
    let answer = ask("POST", "/api/rueckgaengig", &ours, at);
    assert!(answer.contains(r#""gesamt":["356","1.246"]"#) && answer.contains(r#""rueckgaengig":true"#), "{answer}");
    assert!(ask("POST", "/api/rueckgaengig", &ours, at).contains(r#""gesamt":["356","356"]"#));
    assert!(ask("POST", "/api/rueckgaengig", &ours, at).contains(r#""rueckgaengig":false"#));
    assert!(ask("POST", "/api/rueckgaengig", &ours, at).starts_with("HTTP/1.1 400"));
    assert!(ask("POST", "/api/sperren", &ours, &format!("{at}&sperren=ja&merkmal=202702")).contains(r#""spalten_gesperrt":[false,true]"#));
    assert!(ask("POST", "/api/uebernehmen", &ours, at).contains("ist etwas gesperrt"));
    assert!(ask("POST", "/api/sperren", &ours, &format!("{at}&sperren=nein&merkmal=202702")).contains(r#""spalten_gesperrt":[false,false]"#));
    // The copy was taken back, so it can be made again.
    assert!(ask("POST", "/api/uebernehmen", &ours, at).contains(r#""gesamt":["356","356"]"#));
    let entry = ask("POST", "/api/planung", &ours, &format!("{cell}1.110&entwurf=ja"));
    assert!(entry.contains(r#"["110","1.110",true]"#) && entry.contains(r#""gesamt":["356","1.356"]"#), "{entry}");
    assert!(ask("GET", mask, &host, "").contains(r#""gesamt":["356","356"]"#));
    let state = |answer: &str| answer.split(r#""stand":""#).nth(1).unwrap()[..16].to_string();
    assert!(ask("POST", "/api/veroeffentlichen", &ours, &format!("{at}&entwurf=ja&stand=0")).starts_with("HTTP/1.1 409"));
    let answer = ask("POST", "/api/veroeffentlichen", &ours, &format!("{at}&entwurf=ja&stand={}", state(&entry)));
    assert!(answer.contains(r#""rueckgaengig":false"#) && !answer.contains(",true]"), "{answer}");
    assert!(ask("GET", mask, &host, "").contains(r#""gesamt":["356","1.356"]"#));
    // Not the draft of somebody else.
    for path in ["/api/planung", "/api/verwerfen", "/api/rueckgaengig"] {
        let method = if path == "/api/planung" { "GET" } else { "POST" };
        let other = "name=absatz_planung&version=plan/anna";
        let answer = if method == "GET" { ask(method, &format!("{path}?{other}"), &host, "") } else { ask(method, path, &ours, other) };
        assert!(answer.starts_with("HTTP/1.1 400") && answer.contains("gibt es nicht"), "{answer}");
    }

    // Another page, another name for this computer, a form without the header.
    for headers in [
        format!("{host}Origin: http://example.org\r\nX-JSSDB: 1\r\n"),
        "Host: example.org\r\nX-JSSDB: 1\r\n".into(),
        host.clone(),
    ] {
        assert!(ask("POST", "/api/planung", &headers, cell).starts_with("HTTP/1.1 403"), "{headers}");
    }
    for name in ["example.org", "localhost.example.org:4080", "localhost:80.example.org", "localhost:", "localhost:+80"] {
        assert!(ask("GET", mask, &format!("Host: {name}\r\n"), "").starts_with("HTTP/1.1 403"), "{name}");
    }
    // Through a tunnel of SSH the browser may use another port, but a page on another port is not this one.
    assert!(ask("GET", mask, "Host: localhost:4999\r\n", "").contains("200 OK"));
    let tunnel = |origin: &str| ask("POST", "/api/sperren", &format!("Host: localhost:4999\r\nOrigin: {origin}\r\nX-JSSDB: 1\r\n"), &format!("{at}&sperren=nein&merkmal=202702"));
    assert!(tunnel("http://localhost:4999").contains("200 OK"));
    for other in ["http://localhost:3000", "http://127.0.0.1:4999", "https://localhost:4999", "null"] {
        assert!(tunnel(other).starts_with("HTTP/1.1 403"), "{other}");
    }

    // The model changes while the server runs.
    f.change("p/berichte/absatz_bericht.yaml", "kennzahlen: [menge", "kennzahlen: [mege");
    assert!(ask("POST", "/api/ausfuehren", &ours, "").contains("meinst du 'menge'"));
    f.change("p/berichte/absatz_bericht.yaml", "[mege, umsatz]", "[menge]");
    f.change("p/tabellen/absatz.yaml", "menge: {typ: \"ganzzahl\"", "menge: {typ: \"ganzzahl\", einheit: Stück");
    // Not in the view, so its unit is not the one to show.
    f.write("p/tabellen/a.yaml", "tabelle: a\nart: bewegungen\nmerkmale: [region]\nkennzahlen:\n  menge: {typ: ganzzahl, einheit: Kilo}\naus: umrechnungen/a.sql\n");
    f.write("p/umrechnungen/a.sql", "SELECT region, menge FROM absatz_roh");
    assert!(ask("POST", "/api/ausfuehren", &ours, "").contains("200 OK"));
    assert!(ask("GET", "/api/bericht?name=absatz_bericht", &host, "").contains(r#""kennzahlen":["Menge (Stück)"]"#));
}

/// The page of the runs says what they did, and loads one table anew.
#[test]
fn the_page_shows_what_runs_did() {
    let f = sales();
    f.write("p/daten/absatz.csv", SALES.replace("1,60", "1,6O"));
    f.change("p/tabellen/absatz_roh.yaml", "felder:", "falsche_zeilen: aussortieren\nfelder:");
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let store = Store::open(root.join("datenbank")).unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let bytes = |method: &str, path: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).unwrap();
        answer
    };
    let ask = |method: &str, path: &str, body: &str| String::from_utf8(bytes(method, path, body)).unwrap();
    let all = ask("GET", "/api/laeufe", "");
    for part in ["\"laufend\":null", "\"anlass\":\"Befehl\"", "[\"absatz_roh\",\"daten/absatz.csv\",6,5,0,0,1,5,", "\"mehr\":false", "\"fehler_seit\":null", "\"aussortiert\":[],\"aussortiert_alle\":0"] {
        assert!(all.contains(part), "{part}: {all}");
    }
    let one = ask("GET", "/api/laeufe?tabelle=absatz_roh", "");
    assert!(one.contains("'1,6O'") || one.contains("\"1,6O\""), "{one}");
    assert!(one.contains("\"aussortiert_alle\":1") && !one.contains("\"tabelle\":\"absatz\""), "{one}");
    let file = bytes("GET", "/api/aussortiert.xlsx?tabelle=absatz_roh", "");
    let body = file.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    assert!(file.starts_with(b"HTTP/1.1 200") && file[body..].starts_with(b"PK"));
    assert!(ask("GET", "/api/laeufe?tabelle=nichts", "").starts_with("HTTP/1.1 400"));

    // One table anew: the page says so, and open pages notice it.
    let state = || ask("GET", "/api/zustand?laeufe=alle", "").split("\r\n\r\n").nth(1).unwrap().to_string();
    let before = state();
    assert_eq!(state(), before);
    f.write("p/daten/absatz.csv", SALES);
    assert!(ask("POST", "/api/ausfuehren", "tabelle=absatz_roh").contains("200 OK"));
    assert_ne!(state(), before);
    let all = ask("GET", "/api/laeufe", "");
    assert!(all.contains("\"anlass\":\"Seite, nur absatz_roh\"") && all.contains("neu eingelesen"), "{all}");
    assert!(ask("GET", "/api/laeufe?anzahl=1", "").contains("\"mehr\":true"));
    assert!(ask("POST", "/api/ausfuehren", "tabelle=nichts").contains("'nichts' gibt es im Modell nicht"));

    // A failure stays on the table until it loads again.
    f.write("p/daten/absatz.csv", "falsch\n1\n");
    assert!(ask("POST", "/api/ausfuehren", "").starts_with("HTTP/1.1 400"));
    let failed = ask("GET", "/api/laeufe", "");
    assert!(!failed.contains("\"fehler_seit\":null,\"fehler\":\"\",\"bis\":null,\"aussortiert\":0},{\"tabelle\":\"absatz_roh\"") && failed.contains("\"ergebnis\":\"Fehler\""), "{failed}");
    assert!(ask("GET", "/api/laeufe?tabelle=absatz_roh", "").contains("\"fehler_seit\":\""));
}

/// An open page asks for the state of what it shows. It has to change with everything that the
/// page shows, and should not with anything else.
#[test]
fn the_state_changes_with_what_a_page_shows() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let store = Store::open(root.join("datenbank")).unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let ask = |method: &str, path: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        assert!(answer.contains("200 OK"), "{path}: {answer}");
        answer
    };
    // App, report and planning.
    let states = || {
        let answer = ask("GET", "/api/zustand?bericht=absatz_bericht&planung=absatz_planung&bericht=x", "");
        let found: Vec<_> = answer.split('"').filter(|p| p.len() == 32 && p.bytes().all(|b| b.is_ascii_hexdigit())).map(String::from).collect();
        assert!(answer.ends_with(",null]}") && found.len() == 3, "{answer}");
        // The same as with the data.
        for (path, state) in ["app", "bericht?name=absatz_bericht", "planung?name=absatz_planung&version=plan"].iter().zip(&found) {
            assert!(ask("GET", &format!("/api/{path}"), "").contains(&format!("{{\"zustand\":\"{state}\"")), "{path}");
        }
        assert!(ask("GET", "/api/gesamt?name=absatz_bericht", "").contains(&found[1]));
        found
    };
    let mut before = states();
    let mut changed = || {
        let now = states();
        let changed: Vec<_> = now.iter().zip(&before).map(|(a, b)| a != b).collect();
        before = now;
        changed
    };
    assert_eq!(changed(), [false; 3]);
    let at = "name=absatz_planung&version=plan";
    ask("POST", "/api/planung", &format!("{at}&merkmal=0010&merkmal=202701&gesehen=&neu=5"));
    assert_eq!(changed(), [false, false, true]);
    ask("POST", "/api/kommentar", &format!("{at}&merkmal=0010&merkmal=202701&text=gut"));
    assert_eq!(changed(), [false, false, true]);
    ask("POST", "/api/sperren", &format!("{at}&sperren=ja"));
    assert_eq!(changed(), [false, false, true]);
    // A run with nothing new is only a line in the log.
    ask("POST", "/api/ausfuehren", "");
    assert_eq!(changed(), [true, false, false]);
    f.write("p/daten/absatz.csv", SALES.replace("8.02.2027;0020", "8.02.2027;0030"));
    ask("POST", "/api/ausfuehren", "");
    assert_eq!(changed(), [true, true, true]);
    f.change("p/berichte/absatz_bericht.yaml", "[menge, umsatz]", "[menge]");
    ask("POST", "/api/ausfuehren", "");
    assert_eq!(changed(), [true, true, true]);
}

/// Random deliveries taken in one by one must give what all of them together give.
#[test]
fn increments_equal_computing_anew() {
    let mut seed = 1u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    for round in 0..12 {
        let f = Folder::new("increments");
        for (name, ty) in [("produkt", "text"), ("monat", "ganzzahl"), ("gruppe", "text")] {
            f.write(&format!("p/merkmale/{name}.yaml"), format!("merkmal: {name}\ntyp: {ty}\n"));
        }
        let raw = "art: rohdaten\nfelder: {produkt: text, monat: ganzzahl, menge: ganzzahl, preis: \"dezimal(15,2)\"}\n";
        f.write("p/tabellen/roh.yaml", format!("tabelle: roh\ndatei: a.csv\n{raw}"));
        f.write("p/tabellen/gruppen_roh.yaml", "tabelle: gruppen_roh\nart: rohdaten\ndatei: g.csv\nfelder: {produkt: text, gruppe: text}\n");
        f.write("p/tabellen/gruppen.yaml", "tabelle: gruppen\nart: bestand\nschluessel: produkt\nfelder: gruppe\naus: gruppen.sql\n");
        f.write("p/gruppen.sql", "SELECT produkt, gruppe FROM gruppen_roh");
        let measures = "kennzahlen: {menge: {typ: ganzzahl, aktualisieren: addieren}, preis: \"dezimal(15,2)\"}\n";
        f.write("p/tabellen/stand.yaml", format!("tabelle: stand\nart: bestand\nschluessel: [produkt, monat]\nfelder: gruppe\n{measures}aus: stand.sql\n"));
        // One query reads another table too, which changes now and then.
        f.write("p/stand.sql", "SELECT r.produkt, monat, gruppe, SUM(menge) AS menge, MAX(preis) AS preis\nFROM roh r LEFT JOIN gruppen g ON g.produkt = r.produkt GROUP BY r.produkt, monat, gruppe");
        f.write("p/tabellen/alle.yaml", "tabelle: alle\nart: bewegungen\nmerkmale: [produkt, monat]\nkennzahlen: {menge: ganzzahl}\naus: alle.sql\n");
        f.write("p/alle.sql", "SELECT produkt, monat, menge FROM roh WHERE menge > 2");
        f.write("p/tabellen/summe.yaml", "tabelle: summe\nart: bestand\nschluessel: gruppe\nkennzahlen: {menge: ganzzahl}\naus: summe.sql\n");
        f.write("p/summe.sql", "SELECT CASE WHEN gruppe IS NULL THEN 'ohne' ELSE gruppe END AS gruppe, SUM(menge) AS menge FROM stand GROUP BY 1");

        let content = |f: &Folder| {
            let sql = |t: &str| f.query(&format!("SELECT * FROM {t}"));
            ["roh", "gruppen", "stand", "alle", "summe"].map(|t| {
                let mut rows = sql(t);
                rows.sort();
                rows
            })
        };
        let mut partly = 0;
        for step in 0..6 {
            if step == 0 || random(4) == 0 {
                let lines: String = (0..5).filter(|_| random(3) > 0).map(|p| format!("p{p},g{}\n", (p + step) % 3)).collect();
                f.write("p/g.csv", format!("produkt,gruppe\n{lines}"));
            }
            let mut line = |_| format!("p{},{},{},{}.5\n", random(6), random(3), random(9), random(20));
            f.write("p/a.csv", format!("produkt,monat,menge,preis\n{}", (0..round * 3).map(&mut line).collect::<String>()));
            let out = f.ok(&["ausfuehren", "@p"]);
            partly += usize::from(out.lines().any(|l| l.starts_with("stand:") && l.contains("Zeilen neu")));
            let got = content(&f);
            assert!(f.ok(&["ausfuehren", "@p"]).contains("stand: ") && content(&f) == got, "nothing new");
            // Every other round compares only at the end, to have longer chains of increments.
            if round % 2 == 0 || step == 5 {
                f.ok(&["ausfuehren", "@p", "--neu"]);
                assert_eq!(content(&f), got, "round {round} step {step}");
            }
        }
        assert!(round == 0 || partly > 0);
    }
}

/// Tables that read only other tables follow their changes. Whatever the query, they must hold what
/// it yields on the present tables.
#[test]
fn computed_tables_follow_others() {
    let mut seed = 7u64;
    let mut random = move |n: u64| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) % n
    };
    // Name, whether a change may be followed at all, query. All yield produkt, monat, gruppe, menge.
    let queries = [
        ("einfach", true, "SELECT produkt, monat, gruppe, menge + 1 AS menge FROM stand WHERE menge > 3"),
        ("gruppiert", true, "SELECT 'x' AS produkt, 0 AS monat, gruppe, SUM(menge) AS menge FROM stand GROUP BY gruppe"),
        ("verbunden", true, "SELECT s.produkt, 0 AS monat, g.gruppe, SUM(s.menge) AS menge FROM stand s JOIN gruppen g ON g.produkt = s.produkt GROUP BY s.produkt, g.gruppe"),
        ("links", true, "SELECT s.produkt, s.monat, s.gruppe, a.menge FROM stand s LEFT JOIN (SELECT produkt, SUM(menge) AS menge FROM alle GROUP BY produkt) a ON a.produkt = s.produkt"),
        ("rechte_spalte", true, "SELECT g.produkt, s.monat, s.gruppe, s.menge FROM stand s LEFT JOIN gruppen g ON g.produkt = s.produkt"),
        ("vereint", true, "SELECT produkt, monat, gruppe, menge FROM stand UNION ALL SELECT produkt, monat, 'alle' AS gruppe, menge FROM alle"),
        ("vertauscht", true, "SELECT produkt, monat, gruppe, menge FROM stand UNION ALL SELECT gruppe, monat, produkt, menge FROM stand"),
        ("fenster", true, "SELECT produkt, monat, gruppe, SUM(menge) OVER (PARTITION BY produkt) AS menge FROM stand"),
        ("rang", true, "SELECT produkt, monat, gruppe, RANK() OVER (PARTITION BY monat ORDER BY menge) AS menge FROM stand"),
        ("rang_aller", false, "SELECT produkt, monat, gruppe, RANK() OVER (ORDER BY menge) AS menge FROM stand"),
        ("enthalten", true, "SELECT produkt, monat, gruppe, menge FROM stand WHERE produkt IN (SELECT produkt FROM alle WHERE menge > 6)"),
        ("nicht_enthalten", true, "SELECT produkt, monat, gruppe, menge FROM stand s WHERE NOT EXISTS (SELECT 1 FROM alle a WHERE a.produkt = s.produkt AND a.menge > 6)"),
        ("nicht_in", false, "SELECT produkt, monat, gruppe, menge FROM stand WHERE produkt NOT IN (SELECT produkt FROM alle WHERE menge > 6)"),
        ("nicht_in_leer", false, "SELECT 'x' AS produkt, 0 AS monat, 'x' AS gruppe, menge FROM stand WHERE gruppe NOT IN (SELECT gruppe FROM alle WHERE menge > 6)"),
        ("anteil", false, "SELECT produkt, monat, gruppe, (SELECT SUM(menge) FROM stand) AS menge FROM stand"),
        ("erste", false, "SELECT produkt, monat, gruppe, menge FROM stand ORDER BY menge DESC, produkt, monat LIMIT 3"),
        ("mit_sich", true, "SELECT a.produkt, a.monat, b.gruppe, b.menge FROM stand a JOIN stand b ON a.produkt = b.produkt AND a.monat < b.monat"),
        ("mit_sich_quer", false, "SELECT a.produkt, a.monat, b.gruppe, b.menge FROM stand a JOIN stand b ON a.produkt = b.gruppe"),
        ("verschiedene", true, "SELECT DISTINCT produkt, 0 AS monat, gruppe, 0 AS menge FROM stand"),
        ("gerechnet", true, "SELECT 'x' AS produkt, monat + 1 AS monat, 'x' AS gruppe, SUM(menge) AS menge FROM stand GROUP BY monat + 1"),
        ("gerechnet_zwei", true, "SELECT k AS produkt, 0 AS monat, 'x' AS gruppe, SUM(menge) AS menge FROM (SELECT CASE WHEN gruppe IS NULL THEN 'ohne' ELSE gruppe || produkt END AS k, menge FROM stand) a GROUP BY k"),
        ("gerechnet_gleich", true, "SELECT a.k AS produkt, 0 AS monat, b.gruppe, a.menge FROM (SELECT produkt || monat AS k, menge FROM stand) a JOIN (SELECT produkt || monat AS k, gruppe FROM stand) b ON a.k = b.k"),
        ("gerechnet_ungleich", false, "SELECT a.k AS produkt, 0 AS monat, b.gruppe, a.menge FROM (SELECT produkt || monat AS k, menge FROM stand) a JOIN (SELECT gruppe || monat AS k, gruppe FROM stand) b ON a.k = b.k"),
        ("gemischt", false, "SELECT 'x' AS produkt, SUM(menge) + 1 AS monat, 'x' AS gruppe, COUNT(*) AS menge FROM stand"),
        ("zwei_wege", true, "SELECT s.produkt || s.monat AS produkt, 0 AS monat, g.gruppe || g.produkt AS gruppe, SUM(s.menge) AS menge FROM stand s JOIN gruppen g ON g.produkt = s.produkt GROUP BY s.produkt || s.monat, g.gruppe || g.produkt"),
        ("zwei_wege_links", true, "SELECT s.produkt || s.monat AS produkt, 0 AS monat, g.gruppe, s.menge FROM stand s LEFT JOIN gruppen g ON g.produkt = s.produkt"),
        ("nach_ganzer", true, "SELECT produkt, monat, gruppe, menge FROM rang_aller WHERE menge > 3"),
        ("stufen", false, "WITH RECURSIVE r AS (SELECT gruppe, 0 AS tiefe FROM stand WHERE menge > 9 UNION SELECT gruppe, tiefe + 1 AS tiefe FROM r WHERE tiefe < 3) \
            SELECT s.produkt, s.monat, r.gruppe, s.menge FROM stand s JOIN r ON r.tiefe = s.monat"),
        ("kette", true, "SELECT produkt, monat, gruppe, SUM(menge) AS menge FROM vereint GROUP BY produkt, monat, gruppe HAVING SUM(menge) > 2"),
        ("kette_zwei", true, "SELECT k.produkt, k.monat, k.gruppe, k.menge - f.menge AS menge FROM kette k JOIN fenster f ON f.produkt = k.produkt AND f.monat = k.monat"),
    ];
    let mut followed = std::collections::BTreeMap::new();
    // Steps in which a table without a column that comes from both of two changed tables followed them, and in which one
    // that was computed as a whole was not stored as one.
    let (mut both, mut partly) = (0, 0);
    for round in 0..8 {
        let f = Folder::new("follow");
        for (name, ty) in [("produkt", "text"), ("monat", "ganzzahl"), ("gruppe", "text")] {
            f.write(&format!("p/merkmale/{name}.yaml"), format!("merkmal: {name}\ntyp: {ty}\n"));
        }
        f.write("p/tabellen/roh.yaml", "tabelle: roh\ndatei: a.csv\nart: rohdaten\nfelder: {produkt: text, monat: ganzzahl, gruppe: text, menge: ganzzahl}\n");
        f.write("p/tabellen/gruppen_roh.yaml", "tabelle: gruppen_roh\nart: rohdaten\ndatei: g.csv\nfelder: {produkt: text, gruppe: text}\n");
        f.write("p/tabellen/gruppen.yaml", "tabelle: gruppen\nart: bestand\nschluessel: produkt\nfelder: gruppe\naus: gruppen.sql\n");
        f.write("p/gruppen.sql", "SELECT produkt, gruppe FROM gruppen_roh");
        let measure = "kennzahlen: {menge: {typ: ganzzahl, aktualisieren: addieren}}\n";
        f.write("p/tabellen/stand.yaml", format!("tabelle: stand\nart: bestand\nschluessel: [produkt, monat]\nfelder: gruppe\n{measure}aus: stand.sql\n"));
        f.write("p/stand.sql", "SELECT produkt, monat, MAX(gruppe) AS gruppe, SUM(menge) AS menge FROM roh GROUP BY produkt, monat");
        for (name, sql) in queries.iter().map(|q| (q.0, q.2)).chain([("alle", "SELECT produkt, monat, gruppe, menge FROM roh")]) {
            f.write(&format!("p/tabellen/{name}.yaml"), format!("tabelle: {name}\nart: bewegungen\nmerkmale: [produkt, monat, gruppe]\nkennzahlen: {{menge: ganzzahl}}\naus: {name}.sql\n"));
            f.write(&format!("p/{name}.sql"), sql);
        }
        // The key does not hold every column that the query passes on.
        f.write("p/tabellen/je_produkt.yaml", format!("tabelle: je_produkt\nart: bestand\nschluessel: produkt\n{measure}aus: je_produkt.sql\n"));
        f.write("p/je_produkt.sql", "SELECT produkt, menge FROM stand");
        for step in 0..6 {
            if step == 0 || step == 3 || random(3) == 0 {
                let lines: String = (0..20).filter(|p| random(4) > 0 || *p == 3).map(|p| format!("p{p},g{}\n", (p * 7 + usize::from(p % 6 == step)) % 3)).collect();
                f.write("p/g.csv", format!("produkt,gruppe\n{lines}"));
            }
            let count = if step == 0 { 80 } else { random(4) };
            let mut line = |_| format!("p{},{},{},{}\n", random(20), random(4), ["", "g0", "g1", "p1"][random(4) as usize], random(9) as i64 - 1);
            // In this step p3 moves to another group and sells something.
            let both_change = if step == 3 { format!("p3,1,g0,{}\n", 20 + round) } else { String::new() };
            f.write("p/a.csv", format!("produkt,monat,gruppe,menge\n{}{both_change}", (0..count).map(&mut line).collect::<String>()));
            let out = f.ok(&["ausfuehren", "@p"]);
            for (name, sql) in queries.iter().map(|q| (q.0, q.2)).chain([("je_produkt", "SELECT produkt, SUM(menge) AS menge FROM stand GROUP BY produkt")]) {
                let (mut got, mut want) = (f.query(&format!("SELECT * FROM {name}")), f.query(sql));
                got.sort();
                want.sort();
                assert_eq!(got, want, "{name} in round {round} step {step}: {out}");
                let line = out.lines().find(|l| l.starts_with(&format!("{name}: "))).unwrap();
                *followed.entry(name).or_insert(0) += usize::from(line.contains("Zeilen neu berechnet") || line.contains("betreffen sie nicht"));
            }
            let says = |table: &str, what: &str| out.lines().any(|l| l.starts_with(&format!("{table}: ")) && l.contains(what));
            both += usize::from(step > 0 && says("gruppen", "geändert") && says("stand", "geändert") && says("zwei_wege", "Zeilen neu berechnet"));
            partly += usize::from(says("rang_aller", "Zeilen davon anders"));
        }
    }
    for (name, may, _) in queries {
        assert_eq!(followed[name] > 0, may, "{name}: {followed:?}");
    }
    assert!(followed["je_produkt"] > 0 && both > 0 && partly > 0, "{followed:?} {both} {partly}");
}

#[test]
fn a_run_stores_everything_or_nothing_and_only_what_is_new() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let out = f.ok(&["vorschau", "@p"]);
    assert!(out.contains("absatz: 6 Zeilen (vorher 6), unverändert") && !out.contains("plattform_stand"), "{out}");
    f.write("p/daten/absatz.csv", SALES.replace("8.02.2027;0020", "8.02.2027;0030").replace("05.01.2027;0020;Mutter;Nord;50", "05.01.2027;0020;Mutter;Nord;51"));
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("absatz: 7 Zeilen (vorher 6), 1 Zeilen neu, 1 geändert"), "{out}");
    // How the file is written was wrong: what it still holds is read again.
    f.change("p/tabellen/absatz_roh.yaml", "umsatz: {typ: \"dezimal(15,2)\"", "umsatz: {typ: text");
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("SQL"), "{e}");
    f.change("p/tabellen/absatz_roh.yaml", "umsatz: {typ: text", "umsatz: {typ: \"dezimal(15,2)\"");
    f.change("p/umrechnungen/absatz.sql", "\"menge\"", "\"menge\" * 2 AS menge");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("absatz: 7 Zeilen (vorher 7), neu berechnet"));
    assert_eq!(f.query("SELECT menge FROM absatz WHERE produkt_nr = '0030'"), ["2"]);
}

#[test]
fn wrong_lines_are_set_aside_and_rules_are_kept() {
    let f = sales();
    f.write("p/daten/absatz.csv", SALES.replace("1,60", "1,6O") + "zu;wenig\n");
    f.change("p/tabellen/absatz_roh.yaml", "felder:", "falsche_zeilen: aussortieren\nfelder:");
    f.change("p/tabellen/absatz.yaml", "aus:", "regeln:\n  region_da: region IS NOT NULL\n  menge_positiv: {bedingung: menge >= 0, bei_verstoss: warnen}\naus:");
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("absatz_roh: 5 Zeilen (neu)") && out.contains("Achtung: 2 von 7 Zeilen aussortiert"), "{out}");
    assert!(out.contains("Regel 'menge_positiv': 1 Zeilen verstoßen dagegen, zum Beispiel: buchungsdatum 2027-02-07, produkt_nr 0010"), "{out}");
    let errors = "SELECT lieferung, zeile, spalte, wert, grund FROM plattform_fehler ORDER BY zeile";
    assert_eq!(f.query(errors), ["1|7|Umsatz (€)|1,6O|ist kein Wert vom Typ dezimal(15,2)", "1|8|||2 Werte statt 6"]);
    // A repaired file is another delivery, and the old errors stay with the old one.
    f.write("p/daten/absatz.csv", SALES);
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query(errors).len(), 2);
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz"), ["6"]);
    // Reading a delivery again replaces its errors.
    f.write("p/daten/absatz.csv", SALES.replace("1,60", "1,6O") + "zu;wenig\n");
    f.ok(&["ausfuehren", "@p", "--neu"]);
    assert_eq!(f.query(errors).len(), 2);

    f.change("p/tabellen/absatz.yaml", ", bei_verstoss: warnen", "");
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("tabellen/absatz.yaml:10: Regel 'menge_positiv'"), "{e}");
    f.change("p/tabellen/absatz.yaml", "menge >= 0", "mege >= 0");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("tabellen/absatz.yaml:10: die Regel 'menge_positiv' geht nicht: SQL: "), "{e}");
}

/// A workbook as people keep it: a title, an empty line, dates and sums of formulas.
fn workbook(path: &std::path::Path, title: &str, last: f64) {
    use rust_xlsxwriter::{ExcelDateTime, Format, Workbook};
    let mut book = Workbook::new();
    book.add_worksheet().set_name("Notizen").unwrap().write(0, 0, "nichts").unwrap();
    let sheet = book.add_worksheet().set_name("Kosten 2027").unwrap();
    sheet.write(0, 0, title).unwrap();
    for (i, h) in ["Kostenstelle", "Datum", "Kosten (€)", "Geprüft"].iter().enumerate() {
        sheet.write(2, i as u16, *h).unwrap();
    }
    let date = Format::new().set_num_format("dd.mm.yyyy");
    for (i, (place, month, cost)) in [("K1", 1, 0.1 + 0.2), ("K1", 2, 1250.5), ("K2", 1, last)].into_iter().enumerate() {
        let r = 3 + i as u32;
        sheet.write(r, 0, place).unwrap();
        sheet.write_with_format(r, 1, ExcelDateTime::from_ymd(2027, month, 15).unwrap(), &date).unwrap();
        sheet.write(r, 2, cost).unwrap();
        sheet.write(r, 3, i == 0).unwrap();
    }
    book.save(path).unwrap();
}

#[test]
fn a_workbook_is_a_source() {
    let f = Folder::new("excel");
    let file = f.0.join("Kosten.xlsx");
    workbook(&file, "Kosten je Monat", 7.0);
    let e = f.app(&["vorschlag", "@p", "@Kosten.xlsx", "--blatt", "Notizen"]).unwrap_err();
    assert!(e.contains("mindestens eine Zeile mit Werten"), "this sheet has no table: {e}");
    let out = f.ok(&["vorschlag", "@p", "@Kosten.xlsx"]);
    assert!(out.contains("In 'Notizen' finde ich keine Tabelle"), "{out}");
    assert!(out.contains("Überschriften stehen vermutlich in Zeile 3"), "{out}");
    let raw = f.read("p/tabellen/kosten_roh.yaml");
    assert!(raw.contains("blatt: \"Kosten 2027\"\nkopfzeile: 3\nfelder:") && !raw.contains("trennzeichen"), "{raw}");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT kostenstelle, datum, kosten, geprueft, monat FROM kosten ORDER BY 1, 2"), [
        "K1|2027-01-15|0.30|true|202701",
        "K1|2027-02-15|1250.50|false|202702",
        "K2|2027-01-15|7.00|false|202701",
    ]);
    // Saved again, with the same table, it is no new delivery.
    workbook(&f.0.join("p/daten/kosten.xlsx"), "Kosten je Monat, Stand März", 7.0);
    assert!(f.ok(&["ausfuehren", "@p"]).contains("Datei ist schon Lieferung 1"));
    workbook(&f.0.join("p/daten/kosten.xlsx"), "Kosten je Monat", 8.0);
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT kosten FROM kosten WHERE kostenstelle = 'K2'"), ["8.00"]);

    f.change("p/tabellen/kosten_roh.yaml", "kopfzeile: 3", "kopfzeile: 0\ntrennzeichen: \";\"");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("'trennzeichen' gibt es nur für CSV-Dateien") && e.contains("'kopfzeile' muss"), "{e}");
}

#[test]
fn files_of_one_kind_are_deliveries_in_the_order_of_their_names() {
    let f = Folder::new("pattern");
    f.write("Absatz_2025.csv", "Produkt,Menge\nA,1\nB,1\n");
    f.ok(&["vorschlag", "@p", "@Absatz_2025.csv"]);
    assert!(f.read("p/tabellen/absatz_roh.yaml").contains("datei: \"daten/absatz_*.csv\""));
    f.write("Absatz_2027.csv", "Produkt,Menge\nA,7\n");
    let e = f.app(&["vorschlag", "@p", "@Absatz_2027.csv"]).unwrap_err();
    assert!(e.contains("weitere Lieferung der Tabelle 'absatz_roh'. Lege sie als daten/absatz_2027.csv ab"), "{e}");
    f.write("p/daten/Absatz_2026_02.CSV", "Produkt,Menge\nA,3\n");
    f.write("p/daten/Absatz_2026_01.csv", "Produkt,Menge\nA,2\nC,5\n");
    f.write("p/daten/~$Absatz_2026_01.csv", "x");
    f.write("p/daten/absatz.csv", "x");
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("Lieferungen 1 bis 3: daten/absatz_2025.csv, daten/Absatz_2026_01.csv, daten/Absatz_2026_02.CSV"), "{out}");
    let all = || f.query("SELECT produkt, menge FROM absatz ORDER BY produkt");
    assert_eq!(all(), ["A|3", "B|1", "C|5"]);
    let out = f.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("keine neue Datei") && !out.contains("Achtung"), "{out}");
    // Files may go, and one that comes later counts later.
    fs::remove_file(f.0.join("p/daten/Absatz_2026_01.csv")).unwrap();
    f.write("p/daten/absatz_2024.csv", "Produkt,Menge\nB,9\n");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("Lieferung 4: daten/absatz_2024.csv"));
    assert_eq!(all(), ["A|3", "B|9", "C|5"]);
    // The name becomes a column. The delivery whose file is gone has no value there.
    f.change("p/tabellen/absatz_roh.yaml", "felder:\n", "felder:\n  stand: {typ: text, aus_dateiname: ja}\n");
    f.ok(&["ausfuehren", "@p"]);
    let names = || f.query("SELECT DISTINCT ladung, stand FROM absatz_roh ORDER BY ladung");
    assert_eq!(names(), ["1|2025", "2|NULL", "3|2026_02", "4|2024"]);
    assert_eq!(all(), ["A|3", "B|9", "C|5"]);
    assert!(f.ok(&["ausfuehren", "@p"]).contains("keine neue Datei"));

    f.write("p/daten/absatz_x.csv", "Produkt,Menge\nA,viel\n");
    f.change("p/tabellen/absatz_roh.yaml", "felder:\n", "falsche_zeilen: aussortieren\nfelder:\n");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("absatz_x.csv: keine Zeile ist brauchbar"));
    f.change("p/tabellen/absatz_roh.yaml", "stand: {typ: text", "stand: {typ: ganzzahl");
    assert!(f.app(&["ausfuehren", "@p"]).is_err());
    f.change("p/tabellen/absatz_roh.yaml", "daten/absatz_*.csv", "daten*/absatz.csv");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("ein einziges *"), "{e}");
}

#[test]
fn files_stay_the_same_deliveries_when_the_model_reads_their_names_differently() {
    let f = Folder::new("renamed");
    f.write("Absatz_2025.csv", "Produkt,Menge\nA,1\nB,1\n");
    f.ok(&["vorschlag", "@p", "@Absatz_2025.csv"]);
    // The same content under two names is two deliveries, if the name says something.
    f.write("p/daten/absatz_2026.csv", "Produkt,Menge\nA,1\nB,1\n");
    f.write("p/daten/absatz_2027.csv", "Produkt,Menge\nA,7\n");
    let all = |jahr: &str| {
        f.ok(&["ausfuehren", "@p"]);
        f.query(&format!("SELECT ladung, {jahr}, COUNT(*) FROM absatz_roh GROUP BY ladung, {jahr} ORDER BY ladung"))
    };
    f.change("p/tabellen/absatz_roh.yaml", "felder:\n", "felder:\n  jahr: {typ: text, aus_dateiname: ja}\n");
    assert_eq!(all("jahr"), ["1|2025|2", "2|2026|2", "3|2027|1"]);
    // Another pattern, with which the * stands for something else.
    f.change("p/tabellen/absatz_roh.yaml", "absatz_*.csv", "absatz_20*.csv");
    assert_eq!(all("jahr"), ["1|25|2", "2|26|2", "3|27|1"]);
    f.change("p/tabellen/absatz_roh.yaml", "absatz_20*.csv", "abs*.csv");
    assert_eq!(all("jahr"), ["1|atz_2025|2", "2|atz_2026|2", "3|atz_2027|1"]);
    f.change("p/tabellen/absatz_roh.yaml", "  jahr: {typ: text, aus_dateiname: ja}\n", "");
    assert_eq!(all("'-'"), ["1|-|2", "2|-|2", "3|-|1"]);
    assert_eq!(all("'-'"), ["1|-|2", "2|-|2", "3|-|1"]);
    f.change("p/tabellen/absatz_roh.yaml", "felder:\n", "felder:\n  jahr: {typ: text, aus_dateiname: ja}\n");
    assert_eq!(all("jahr"), ["1|atz_2025|2", "2|atz_2026|2", "3|atz_2027|1"]);
}

#[test]
fn months_side_by_side_become_rows() {
    let f = Folder::new("months");
    f.write("Kosten_2026.csv", "Stelle;Art;Jan;Feb;Mrz;Summe\nK1;Miete;1.000,50;2,00;;1.002,50\nK2;Lohn;3,00;4,00;5,00;12,00\n");
    let out = f.ok(&["vorschlag", "@p", "@Kosten_2026.csv", "--mit-planung"]);
    assert!(out.contains("Das Jahr 2026 kommt aus dem Namen"), "{out}");
    let again = f.ok(&["vorschlag", "@q", "@Kosten_2026.csv"]) + &f.ok(&["vorschlag", "@q", "@Kosten_2026.csv", "--name", "zwei"]);
    assert!(again.contains("dieselben Spalten wie die Tabelle 'kosten_roh'"), "{again}");
    f.ok(&["ausfuehren", "@p"]);
    let all = "SELECT stelle, monat, wert FROM kosten ORDER BY stelle, monat";
    assert_eq!(f.query(all), ["K1|202601|1000.50", "K1|202602|2.00", "K1|202603|NULL", "K2|202601|3.00", "K2|202602|4.00", "K2|202603|5.00"]);
    f.write("p/daten/kosten_2027.csv", "Stelle;Art;Jan;Feb;Mrz\nK1;Miete;7,00;8,00;x\n");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("daten/kosten_2027.csv: Zeile 2, Spalte \"Mrz\": 'x'"));
    f.change("p/tabellen/kosten_roh.yaml", "felder:\n", "falsche_zeilen: aussortieren\nfelder:\n");
    assert!(f.ok(&["ausfuehren", "@p"]).contains("1 von 3 Zeilen aussortiert"));
    assert_eq!(f.query("SELECT monat, wert FROM kosten WHERE monat > 202612 ORDER BY monat"), ["202701|7.00", "202702|8.00"]);

    // With the years in the headings, and without any.
    f.write("Plan.csv", "Ort,01.2026,02.2026,01.2027\nA,1,2,3\n");
    f.ok(&["vorschlag", "@q", "@Plan.csv", "--mit-planung"]);
    let raw = f.read("q/tabellen/plan_roh.yaml");
    assert!(raw.contains("\"01.2026\": 202601, \"02.2026\": 202602, \"01.2027\": 202701"), "{raw}");
    f.ok(&["ausfuehren", "@q"]);
    f.write("Stunden.csv", "Ort,Jan,Feb,März\nA,1,2,3\n");
    assert!(f.ok(&["vorschlag", "@r", "@Stunden.csv"]).contains("Zu welchem Jahr gehören sie?"));
    f.ok(&["ausfuehren", "@r"]);

    f.change("r/tabellen/stunden_roh.yaml", "wert: wert", "wert: wertt");
    assert!(f.app(&["pruefen", "@r"]).unwrap_err().contains("'wertt' steht nicht in 'felder', meinst du 'wert'?"));
}

#[test]
fn a_parquet_file_is_a_source() {
    let f = Folder::new("parquet");
    f.write("lager.parquet", include_bytes!("lager.parquet"));
    f.ok(&["vorschlag", "@p", "@lager.parquet"]);
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT artikel, stichtag, bestand, wert FROM lager ORDER BY 1, 2"), [
        "A1|2027-01-31|10|12.50", "A1|2027-02-28|NULL|0.00", "Ü2|2027-01-31|-3|1000.25",
    ]);
}

#[test]
fn reports_use_master_data() {
    let f = sales();
    f.write("produkte.csv", "Produkt-Nr;Name;Gruppe\n0010;Schraube M4;Verbinder\n0020;Mutter M4;Verbinder\n0030;Hammer;Werkzeug\n");
    let out = f.ok(&["vorschlag", "@p", "@produkte.csv"]);
    assert!(f.read("p/merkmale/produkt_nr.yaml").contains("\nstammdaten: produkte\ntext: produkte_name\n") && out.contains("steht in Berichten jetzt 'produkte_name'"), "{out}");
    // The group has master data of its own.
    f.write("gruppen.csv", "Gruppe;Bereich\nVerbinder;Metall\nWerkzeug;Handel\n");
    f.ok(&["vorschlag", "@p", "@gruppen.csv"]);
    let group = f.read("p/merkmale/gruppe.yaml");
    f.write("p/merkmale/gruppe.yaml", group.replace("text: bereich\n", ""));
    let report = "bericht: b\nsicht: absatz_sicht\nzeilen: [bereich, gruppe, produkt_nr]\nspalten: region\nkennzahlen: [menge]\nzwischensummen: ja\n";
    f.write("p/berichte/b.yaml", report);
    f.write("p/daten/absatz.csv", format!("{SALES}09.02.2027;0040;Neu;Nord;3;1,00\n"));
    f.ok(&["ausfuehren", "@p"]);
    let want = "\
bereich  gruppe     produkt_nr        Nord  Süd
Metall   Verbinder  0010 Schraube M4    95   10
Metall   Verbinder  0020 Mutter M4      51  200
Metall   Verbinder  Summe              146  210
Metall   Summe                         146  210
(leer)   (leer)     0040                 3
(leer)   (leer)     Summe                3
(leer)   Summe                           3
Summe                                  149  210
Gesamt: menge 359
";
    assert_eq!(f.ok(&["bericht", "@p", "b"]), want);
    // Planning on the group that only the master data know.
    f.write("p/planungen/g.yaml", "planung: g\nbasis: absatz_sicht\nmerkmale: [gruppe, monat]\nkennzahl: menge\nversionen: [plan]\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let m = mask(&p, "g", "plan", &actual(&p, "g", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
    assert_eq!(m.lines.iter().map(|l| l.2.actual).collect::<Vec<_>>(), [Some(356), Some(3)]);
    drop(store);

    f.change("p/merkmale/produkt_nr.yaml", "text: produkte_name", "text: produkte_nam");
    f.change("p/merkmale/gruppe.yaml", "stammdaten: gruppen", "stammdaten: absatz");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("'produkte_nam' steht nicht in 'felder' der Tabelle 'produkte', meinst du 'produkte_name'?"), "{e}");
    assert!(e.contains("merkmale/gruppe.yaml:4: Stammdaten müssen ein Bestand mit dem Schlüssel [gruppe] sein"), "{e}");
}

#[test]
fn master_data_change_over_time() {
    let f = sales();
    f.write("p/merkmale/gueltig_ab.yaml", "merkmal: gueltig_ab\ntyp: datum\n");
    f.write("p/merkmale/leitung.yaml", "merkmal: leitung\ntyp: text\n");
    f.write("p/tabellen/regionen_roh.yaml", "tabelle: regionen_roh\nart: rohdaten\ndatei: daten/r.csv\nfelder: {region: text, gueltig_ab: datum, leitung: text}\n");
    f.write("p/daten/r.csv", "region,gueltig_ab,leitung\nNord,2020-01-01,Kim\nNord,2026-07-01,Lee\nNord,2999-01-01,Max\nSüd,2026-08-01,Kim\n");
    f.write("p/tabellen/regionen.yaml", "tabelle: regionen\nart: bestand\nschluessel: [region, gueltig_ab]\nfelder: leitung\naus: r.sql\n");
    f.write("p/r.sql", "SELECT * FROM (SELECT region, gueltig_ab, leitung FROM regionen_roh) AS r");
    f.change("p/merkmale/region.yaml", "typ:", "stammdaten: regionen\ntyp:");
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: absatz_sicht\nzeilen: leitung\nkennzahlen: menge\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.ok(&["bericht", "@p", "b"]), "leitung  menge\nKim        210\nLee        146\nGesamt: menge 356\n");
    f.change("p/berichte/b.yaml", "zeilen", "stichtag: 2026-06-30\nzeilen");
    assert_eq!(f.ok(&["bericht", "@p", "b"]), "leitung  menge\nKim        146\n(leer)     210\nGesamt: menge 356\n");
}

#[test]
fn runs_are_written_down_and_start_by_themselves() {
    let f = sales();
    f.write("p/zeitplan.yaml", "taeglich: [\"6:30\", \"24:00\"]\nalle_minuten: 0\n");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("zeitplan.yaml:1: '24:00' ist keine Uhrzeit") && e.contains("zeitplan.yaml:2: 'alle_minuten' muss"), "{e}");
    f.write("p/zeitplan.yaml", "alle_sekunden: 2\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("zeitplan.yaml:1: 'alle_sekunden' muss"));
    f.write("p/zeitplan.yaml", "alle_minuten: 9\nalle_sekunden: 10\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("zeitplan.yaml:2: 'alle_sekunden' lädt nur"));
    for (text, message) in [("farben: pink", "Erlaubt sind: blau, gruen, violett, orange, kontrast"), ("farbe: blau", "unbekannte Angabe 'farbe'"), ("", "die Datei ist leer")] {
        f.write("p/aussehen.yaml", format!("{text}\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains("aussehen.yaml:1: ") && e.contains(message), "{e}");
    }
    f.write("p/aussehen.yaml", "farben: orange\n");
    f.write("p/zeitplan.yaml", "alle_minuten: 1\n");
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/daten/absatz.csv", "leer");
    f.app(&["ausfuehren", "@p"]).unwrap_err();
    let log = "SELECT anlass, ergebnis, meldung FROM plattform_laeufe ORDER BY beginn";
    let got = f.query(log);
    assert_eq!(got[0], "Befehl|in Ordnung|");
    assert!(got[1].starts_with("Befehl|Fehler|daten/absatz.csv: die Spalte"), "{got:?}");

    // As if the last run were long ago: one is overdue when the platform starts.
    let root = f.0.join("p");
    let mut store = Store::open(root.join("datenbank")).unwrap();
    let rows = store.database().table("plattform_laeufe").unwrap().clone();
    let old: Vec<_> = rows.columns().iter().map(|c| c.get(0)).collect();
    let old = [vec![jssdb_types::Value::Int64(0); 2], old[2..].to_vec()].concat();
    let old = jssdb_storage::Table::from_rows(rows.schema().fields.clone(), &[old]).unwrap();
    store.replace_table("plattform_laeufe", old).unwrap();
    f.write("p/daten/absatz.csv", SALES.replace(";Nord;1;", ";West;1;"));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options::default()));
    let ask = |path: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let begin = std::time::Instant::now();
    while ask("/api/app").contains("01.01.1970") {
        assert!(begin.elapsed().as_secs() < 60, "the run did not start: {}", ask("/api/app"));
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let app = ask("/api/app");
    assert!(app.contains("in Ordnung") && !app.contains("\"naechster\":null"), "{app}");
}

#[test]
fn every_run_says_what_it_did_to_each_table() {
    let f = sales();
    f.write("p/daten/absatz.csv", SALES.replace("1,60", "1,6O"));
    f.change("p/tabellen/absatz_roh.yaml", "felder:", "falsche_zeilen: aussortieren\nfelder:");
    f.ok(&["ausfuehren", "@p"]);
    let steps = || f.query("SELECT tabelle, gelesen, neu, geaendert, entfernt, aussortiert, zeilen, ergebnis FROM plattform_schritte ORDER BY beginn, tabelle DESC");
    let first = ["absatz_roh|6|5|0|0|1|5|mit Hinweisen", "absatz|NULL|5|0|0|0|5|in Ordnung"];
    assert_eq!(steps(), first);
    // Tables without news are not worth a line.
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(steps(), first);
    // A run that fails says where, and what was computed before is not counted, because it is not stored.
    f.write("p/daten/absatz.csv", SALES);
    f.change("p/tabellen/absatz.yaml", "aus:", "regeln:\n  positiv: menge > 0\naus:");
    f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert_eq!(steps()[2..], ["absatz|NULL|0|0|0|0|5|Fehler"]);
    let all = f.ok(&["laeufe", "@p"]);
    assert!(all.contains("Befehl") && all.contains("absatz_roh aus daten/absatz.csv: 6 gelesen, 5 neu, 1 aussortiert"), "{all}");
    assert!(all.contains("  absatz_roh aus daten/absatz.csv: 5 Zeilen, zuletzt geändert") && all.contains(", 1 aussortiert\n") && all.contains(", Fehler seit"), "{all}");
    let one = f.ok(&["laeufe", "@p", "absatz_roh"]);
    assert!(one.contains("Aussortiert, 1 von 1:\n  Lieferung 1, Zeile 7, Umsatz (€): '1,6O': ist kein Wert") && !one.contains("Fehler seit"), "{one}");
    f.change("p/tabellen/absatz.yaml", "regeln:\n  positiv: menge > 0\n", "");
    f.ok(&["ausfuehren", "@p"]);
    assert!(!f.ok(&["laeufe", "@p"]).contains("Fehler seit"));

    // One table anew, with what follows from it. That comes out as before, so it is no news.
    let before = steps().len();
    assert!(f.ok(&["ausfuehren", "@p", "--tabelle", "absatz_roh"]).contains("absatz_roh: 11 Zeilen (vorher 11), neu eingelesen"));
    assert_eq!(steps().len(), before + 1);
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz"), ["6"]);
    let e = |args: &[&str]| f.app(args).unwrap_err();
    assert!(e(&["ausfuehren", "@p", "--tabelle", "absatz_rho"]).contains("'absatz_rho' gibt es im Modell nicht"));
    assert!(e(&["ausfuehren", "@p", "--tabelle", "absatz", "--neu"]).contains("Nimm eines von beiden"));
    assert!(e(&["laeufe", "@p", "nichts"]).contains("'nichts' gibt es im Modell nicht"));
}

/// Two regions, two product groups, and roles that are limited in different ways.
fn with_roles() -> Folder {
    let f = Folder::new("roles");
    f.write("p/daten/a.csv", "produkt,region,monat,menge\nA,Nord,1,1\nA,West,1,10\nB,Nord,1,100\nB,West,2,1000\nC,Nord,1,10000\n");
    f.write("p/daten/p.csv", "produkt,gruppe\nA,Obst\nB,Brot\n");
    for (n, ty, more) in [("produkt", "text", "stammdaten: produkte\n"), ("region", "text", ""), ("gruppe", "text", ""), ("monat", "ganzzahl", "")] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n{more}"));
    }
    f.write("p/tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {produkt: text, region: text, monat: ganzzahl, menge: ganzzahl}\n");
    f.write("p/tabellen/p_roh.yaml", "tabelle: p_roh\nart: rohdaten\ndatei: daten/p.csv\nfelder: {produkt: text, gruppe: text}\n");
    f.write("p/tabellen/a.yaml", "tabelle: a\nart: bestand\nschluessel: [produkt, region, monat]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/a.sql\n");
    f.write("p/tabellen/produkte.yaml", "tabelle: produkte\nart: bestand\nschluessel: [produkt]\nfelder: [gruppe]\naus: umrechnungen/produkte.sql\n");
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, menge FROM a_roh");
    f.write("p/umrechnungen/produkte.sql", "SELECT produkt, gruppe FROM p_roh");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [a]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [monat]\nkennzahlen: [menge]\n");
    f.write("p/berichte/geheim.yaml", "bericht: geheim\nsicht: s\nzeilen: [region]\nkennzahlen: [menge]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [produkt, monat]\nkennzahl: menge\nversionen: [plan]\n");
    f.write("p/rollen/nord.yaml", "rolle: nord\nberichte: [summe]\nwerte: {region: [Nord]}\n");
    f.write("p/rollen/obst.yaml", "rolle: obst\nberichte: [summe]\nplanungen: alle\nwerte: {gruppe: [Obst]}\n");
    f.write("p/rollen/lader.yaml", "rolle: lader\nladen: ja\n");
    f
}

#[test]
fn computed_figures_are_sorted_before_they_are_rounded() {
    let f = with_roles();
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [produkt]\nkennzahlen: [menge]\nberechnet:\n  anteil: {formel: menge / 1000000, nachkommastellen: 0}\n  mehr: {formel: anteil + 1, nachkommastellen: 0}\nsortierung: {nach: anteil, hoechstens: 2}\n");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "summe"]);
    let at = |t: &str| report.find(t).unwrap_or_else(|| panic!("{t}: {report}"));
    assert!(at("10.000") < at("1.100") && at("1.100") < at("Übrige (1)"), "{report}");
}

#[test]
fn roles_limit_the_rows_behind_every_sum() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let sums = |roles: &[&str], db: &jssdb_storage::Database| {
        let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        let reach = rights_of(&p, &roles).report(&p, "summe");
        report(&p, "summe", &reach, db).unwrap().to_text().split_whitespace().skip(2).collect::<Vec<_>>().join(" ")
    };
    let db = store.database();
    assert_eq!(sums(&["alles"], db), "1 10.111 2 1.000");
    assert_eq!(sums(&["nord"], db), "1 10.101");
    assert_eq!(sums(&["obst"], db), "1 11");
    assert_eq!(sums(&["nord", "obst"], db), "1 10.111");
    assert_eq!(sums(&["lader", "gibt_es_nicht"], db), "");
    let rights = rights_of(&p, &["nord".into()]);
    assert_eq!((rights.report(&p, "geheim"), rights.planning(&p, "plan"), rights.load()), (Reach::Nothing, Reach::Nothing, false));

    // In a planning, C has no group, so only those who see everything may see it.
    let reach = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    let entry = |key: &'static str, seen, new| Entry {
        planning: "plan", version: "plan", key: vec![Some(key.into()), Some("1".into())], seen, new, user: "x",
    };
    enter(&p, &entry("B", "", "7"), &Reach::All, &mut store).unwrap();
    enter(&p, &entry("A", "", "5"), &reach, &mut store).unwrap();
    for key in ["B", "C", "neu"] {
        // Neither changed nor told what is there.
        let e = enter(&p, &entry(key, "", "9"), &reach, &mut store).unwrap_err();
        assert_eq!(e, Refused::Wrong("für diese Merkmale hast du keine Rechte".into()));
    }
    let m = mask(&p, "plan", "plan", &actual(&p, "plan", store.database()).unwrap(), &reach, store.database()).unwrap();
    assert_eq!((m.lines.len(), m.across.len(), m.totals.1.actual, m.totals.1.plan), (1, 1, Some(11), Some(5)));
}

#[test]
fn roles_that_leave_something_open_are_refused() {
    let f = with_roles();
    f.ok(&["pruefen", "@p"]);
    let cases = [
        ("planungen: [plan]\nwerte: {region: [Nord]}", "'werte' beschränkt 'region', aber die Planung 'plan'"),
        ("berichte: [summe]\nwerte: {}", "'werte' muss Merkmale"),
        ("berichte: [summe]\nwerte: {region: []}", "'region' fehlt oder ist leer"),
        ("berichte: [summe]\nwerte: {regio: [Nord]}", "das Merkmal 'regio' gibt es nicht, meinst du 'region'?"),
        ("berichte: [summe]\nwerte: {monat: [Januar]}", "'Januar' ist kein Wert vom Typ ganzzahl"),
        ("berichte: [sume]", "den Bericht 'sume' gibt es nicht, meinst du 'summe'?"),
        ("bericht: [summe]", "unbekannte Angabe 'bericht'"),
    ];
    for (text, want) in cases {
        f.write("p/rollen/x.yaml", format!("rolle: x\n{text}\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(want) && e.contains("rollen/x.yaml:"), "{text}: {e}");
    }
    fs::remove_file(f.0.join("p/rollen/x.yaml")).unwrap();
    f.write("p/rollen/alles.yaml", "rolle: alles\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("gibt es immer"));
}

#[test]
fn values_of_roles_are_only_values() {
    let f = with_roles();
    f.write("p/rollen/nord.yaml", "rolle: nord\nberichte: [summe]\nwerte: {region: [\"x' OR '1' = '1\"], monat: [1]}\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let reach = rights_of(&p, &["nord".into()]).report(&p, "summe");
    assert!(report(&p, "summe", &reach, store.database()).unwrap().lines.is_empty());
}

/// Users that came after the start count as much as those before it.
#[test]
fn changes_of_rights_and_models_are_written_down() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let begun = f.ok(&["protokoll", "@p"]);
    assert!(begun.contains("Das Protokoll beginnt mit diesem Modell") && begun.contains("daten") && begun.contains("Lauf (Befehl)"), "{begun}");
    // A run without changes of the model is only a run.
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.ok(&["protokoll", "@p"]).matches("  modell  ").count(), 1);
    f.change("p/rollen/nord.yaml", "[Nord]", "[Nord, West]");
    f.change("p/berichte/summe.yaml", "zeilen: [monat]", "zeilen: [region]");
    // What does not run is not in force.
    f.write("p/berichte/x.yaml", "bericht: x\n");
    f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(!f.ok(&["protokoll", "@p"]).contains("geändert"));
    fs::remove_file(f.0.join("p/berichte/x.yaml")).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    let text = f.ok(&["protokoll", "@p"]);
    for part in ["Befehl: Rollen geändert\n    rollen/nord.yaml: geändert\n      - werte: {region: [Nord]}\n      + werte: {region: [Nord, West]}\n", "Befehl: Modell geändert\n    berichte/summe.yaml: geändert\n      - zeilen: [monat]\n      + zeilen: [region]\n"] {
        assert!(text.contains(part), "{text}");
    }
    f.ok(&["nutzer", "@p", "eva", "--rollen", "nord"]);
    f.ok(&["nutzer", "@p", "eva", "--rollen", "obst"]);
    // A line that a crash cut off costs only itself.
    let half = f.read("p/zugang/protokoll.jsonl") + "{\"zeit\":1";
    f.write("p/zugang/protokoll.jsonl", half);
    f.ok(&["nutzer", "@p", "eva", "--loeschen"]);
    let text = f.ok(&["protokoll", "@p"]);
    for part in ["Nutzer 'eva' angelegt, Rollen: nord", "Nutzer 'eva': Rollen jetzt obst, vorher nord", "Nutzer 'eva' gelöscht, Rollen waren: obst"] {
        assert!(text.contains(part), "{text}");
    }
    assert_eq!(f.ok(&["nutzer", "@p"]), "");
    // Without its line no change happens.
    fs::remove_file(f.0.join("p/zugang/protokoll.jsonl")).unwrap();
    fs::create_dir(f.0.join("p/zugang/protokoll.jsonl")).unwrap();
    f.app(&["nutzer", "@p", "max", "--rollen", "nord"]).unwrap_err();
    assert_eq!(f.ok(&["nutzer", "@p"]).matches("max").count(), 0);
}

/// A running platform with a user for each of `users`, and their sessions.
fn served(f: &Folder, users: &[(&str, &str)]) -> (std::net::SocketAddr, Vec<String>) {
    let passwords: Vec<_> = users.iter().map(|(name, roles)| {
        let out = f.ok(&["nutzer", "@p", name, "--rollen", roles]);
        out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string()
    }).collect();
    let root = f.0.join("p");
    let (store, project) = (Store::open(root.join("datenbank")).unwrap(), Project::read(&root).unwrap().0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
    let sessions = users.iter().zip(passwords).map(|((name, _), password)| {
        let answer = request(addr, "POST", "/api/anmelden", "", &format!("name={name}&passwort={password}")).1;
        answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_string()
    }).collect();
    (addr, sessions)
}

fn request(addr: std::net::SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> (String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    (answer[9..12].to_string(), answer)
}

#[test]
fn some_only_look_at_a_planning() {
    let f = with_roles();
    f.write("p/rollen/schau.yaml", "rolle: schau\nansehen: [plan]\nfreigeben: ja\n");
    f.change("p/planungen/plan.yaml", "versionen", "freigabe: ja\nversionen");
    f.write("p/funktionen/anheben.yaml", RAISE);
    f.write("p/funktionen/anheben.sql", "SELECT produkt, monat, menge + :prozent AS menge FROM ist");
    f.ok(&["ausfuehren", "@p"]);
    let (addr, who) = served(&f, &[("max", "schau"), ("eva", "obst,schau"), ("ole", "obst"), ("chef", "alles")]);
    let [max, eva, ole, chef] = &who[..] else { panic!() };
    let mask = |cookie: &str| request(addr, "GET", "/api/planung?name=plan&version=plan", cookie, "").1;
    let post = |cookie: &str, path: &str, more: &str| request(addr, "POST", path, cookie, &format!("name=plan&version=plan&{more}"));

    // Looking shows everything, and nothing can be changed by any way.
    for product in ["A", "B", "C"] {
        assert!(mask(max).contains(&format!("\"{product}\"")), "{}", mask(max));
    }
    assert!(request(addr, "GET", "/api/app", max, "").1.contains("\"aendern\":false,\"uebernehmen\":false"));
    let ways = [("/api/planung", "merkmal=A&merkmal=1&gesehen=&neu=3"), ("/api/planung", "alle=&alle=&gesehen=&neu=3"), ("/api/rueckgaengig", ""), ("/api/uebernehmen", ""),
        ("/api/funktion", "funktion=anheben&eingabe=2"), ("/api/einlesen?name=plan&version=plan", ""), ("/api/veroeffentlichen", "stand=0&entwurf=ja"), ("/api/verwerfen", "entwurf=ja")];
    for (path, more) in ways {
        assert_eq!(post(max, path, more).0, "403", "{path}");
    }
    assert!(post(max, "/api/freigabe", "schritt=eingereicht&bemerkung=").1.contains("ändern darf"));
    assert_eq!(post(max, "/api/kommentar", "merkmal=A&merkmal=1&text=Warum").0, "200");
    let before = mask(chef);

    // With both roles: all is there, but only fruit can be changed, and no sum with more in it.
    let mine = mask(eva);
    assert!(mine.contains(r#"["11",""]"#), "{mine}");
    assert!(mine.contains(r#"["100","",false,true]"#) && mine.contains(r#""gesamt":["11.111","",false,true]"#), "{mine}");
    assert_eq!(post(eva, "/api/planung", "merkmal=B&merkmal=1&gesehen=&neu=3").0, "400");
    assert_eq!(before, mask(chef));
    assert_eq!(post(eva, "/api/planung", "merkmal=A&merkmal=1&gesehen=&neu=3").0, "200");
    assert_eq!(post(chef, "/api/planung", "merkmal=B&merkmal=1&gesehen=&neu=50").0, "200");
    // The sum of the month is 53, of which only 3 are hers.
    assert_eq!(post(eva, "/api/planung", "alle=&merkmal=1&gesehen=53&neu=60").0, "409");
    assert_eq!(post(eva, "/api/planung", "merkmal=A&alle=&gesehen=3&neu=8").0, "200");
    // A function works on what she may change.
    let done = post(eva, "/api/funktion", "funktion=anheben&eingabe=2").1;
    assert!(done.contains("geänderte Werte: 1.") && done.contains(r#"["100","50",false,true]"#), "{done}");
    // Others with a part still see only that.
    assert!(!mask(ole).contains("\"B\"") && !mask(ole).contains("false,true"), "{}", mask(ole));
    // Her draft shows the values of others, and is published although they are not hers.
    let draft = post(eva, "/api/planung", "entwurf=ja&merkmal=A&merkmal=1&gesehen=13&neu=20").1;
    let state = draft.split("\"stand\":\"").nth(1).unwrap().split('"').next().unwrap();
    assert!(post(eva, "/api/veroeffentlichen", &format!("entwurf=ja&stand={state}")).1.contains("Veröffentlicht. Geänderte Werte: 1."), "{draft}");
    // Submitting needs all of it, approving only a look.
    assert!(post(eva, "/api/freigabe", "schritt=eingereicht&bemerkung=").1.contains("ändern darf"));
    assert_eq!((post(chef, "/api/freigabe", "schritt=eingereicht&bemerkung=").0, post(max, "/api/freigabe", "schritt=freigegeben&bemerkung=").0), ("200".into(), "200".into()));

    f.write("p/rollen/schau.yaml", "rolle: schau\nansehen: [plam]\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("rollen/schau.yaml:2: die Planung 'plam' gibt es nicht"));
}

#[test]
fn figures_are_hidden_everywhere() {
    let f = with_roles();
    f.write("p/daten/a.csv", "produkt,region,monat,menge,marge\nA,Nord,1,1,777\nA,West,1,10,\nB,Nord,1,100,888\nB,West,2,1000,999\nC,Nord,1,,543\n");
    f.change("p/tabellen/a_roh.yaml", "menge: ganzzahl", "menge: ganzzahl, marge: ganzzahl");
    f.change("p/tabellen/a.yaml", "menge: ganzzahl", "menge: ganzzahl, marge: ganzzahl");
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, menge, marge FROM a_roh");
    f.write("p/planungen/margenplan.yaml", "planung: margenplan\nbasis: s\nmerkmale: [produkt, monat]\nkennzahl: marge\nversionen: [plan]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [produkt]\naufriss: [monat]\nkennzahlen: [menge, marge]\nplan: {plan: [plan], margenplan: [plan]}\nabweichung: ja\n\
        berechnet:\n  quote: {formel: marge / menge, bezeichnung: Quote}\n  doppelt: {formel: quote * 2}\n  halb: {formel: menge / 2}\n  rest: {formel: marge.plan - 1}\n\
        diagramm: {art: linien, kennzahlen: [marge]}\nsortierung: {nach: quote, richtung: absteigend, hoechstens: 1}\n");
    f.write("p/berichte/geheim.yaml", "bericht: geheim\nsicht: s\nzeilen: [region]\nkennzahlen: [marge]\n");
    f.write("p/uebersichten/alle.yaml", "uebersicht: alle\nkacheln: [{bericht: summe, als: zahl}, geheim]\n");
    f.write("p/rollen/ohne.yaml", "rolle: ohne\nberichte: alle\nplanungen: alle\nverborgen: [marge]\n");
    f.write("p/rollen/nord.yaml", "rolle: nord\nberichte: [summe]\nverborgen: [marge]\nwerte: {gruppe: [Obst]}\n");
    f.write("p/rollen/obst.yaml", "rolle: obst\nberichte: [summe]\nwerte: {gruppe: [Obst]}\n");
    f.write("p/rollen/voll.yaml", "rolle: voll\nberichte: [summe]\n");
    f.ok(&["ausfuehren", "@p"]);
    let told = ask_tools(&f, &["ohne"], &[("bericht", "name", "summe"), ("bericht", "name", "geheim")]);
    let users = [("max", "ohne"), ("eva", "ohne,obst"), ("ole", "ohne,voll"), ("ida", "nord,obst"), ("chef", "alles")];
    let (addr, who) = served(&f, &users);
    let get = |cookie: &str, path: &str| request(addr, "GET", path, cookie, "");
    // Fingerprints have any digits, by chance also these.
    let fingerprint = |t: &str| t.len() >= 16 && t.bytes().all(|b| b.is_ascii_hexdigit());
    let parts = |text: &str| text.split('"').filter(|t| !fingerprint(t)).map(String::from).collect::<Vec<_>>();
    let secret = |text: &str| {
        parts(text).iter().any(|t| ["777", "888", "999", "543", "arge", "uote", "doppelt", "rest"].iter().any(|s| t.contains(s)))
    };
    assert!(told[0].0.contains("menge") && !secret(&told[0].0), "{told:?}");
    assert!(told[1].0.contains("nicht freigegeben. Freigegeben sind: summe"), "{told:?}");
    // Obst shows the figure, but not for all rows, so the sum of both must not have it.
    for person in [&who[0], &who[1]] {
        for path in ["/api/app", "/api/bericht?name=summe", "/api/gesamt?name=summe", "/api/bericht?name=summe&zeile=monat", "/api/werte?name=summe&merkmal=produkt", "/api/export?name=summe&format=csv"] {
            let (status, text) = get(person, path);
            assert!(status == "200" && !secret(&text), "{path}: {text}");
        }
        let shown = get(person, "/api/bericht?name=summe").1;
        assert!(shown.contains("halb") && shown.contains("1.100") && shown.contains("Abweichung"), "{shown}");
        // C has nothing but the hidden figure.
        assert!(!get(person, "/api/werte?name=summe&merkmal=produkt").1.contains("\"C\""));
        for path in ["/api/bericht?name=summe&sortiert=marge", "/api/bericht?name=summe&sortiert=quote", "/api/bericht?name=summe&sortiert=marge+plan"] {
            let (status, text) = get(person, path);
            assert!(status == "400" && !text.contains("777"), "{text}");
        }
        for path in ["/api/bericht?name=geheim", "/api/gesamt?name=geheim", "/api/werte?name=geheim&merkmal=region", "/api/planung?name=margenplan&version=plan", "/api/vorlage?name=margenplan&version=plan"] {
            assert_eq!(get(person, path).0, "403", "{path}");
        }
        assert_eq!(request(addr, "POST", "/api/planung", person, "name=margenplan&version=plan&merkmal=A&merkmal=1&gesehen=&neu=3").0, "403");
        assert_eq!(get(person, "/api/planung?name=plan&version=plan").0, "200");
    }
    // Another role shows it for the same rows or for all.
    for person in &who[2..] {
        assert!(parts(&get(person, "/api/bericht?name=summe&sortiert=").1).iter().any(|t| t.contains("777")));
    }
    let shown = parts(&get(&who[3], "/api/bericht?name=summe&sortiert=").1);
    assert!(!shown.iter().any(|t| t.contains("888")), "{shown:?}");
    // One role hides the quote, the other one what it is made of. So neither shows it, and both together do not either.
    f.write("p/rollen/quotenlos.yaml", "rolle: quotenlos\nberichte: [summe]\nverborgen: [quote]\n");
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let shown = rights_of(&p, &["ohne".into(), "quotenlos".into()]).open(&p, "summe").unwrap().0;
    assert!(shown.measures.iter().any(|m| m.0 == "marge"));
    assert_eq!(shown.computed.iter().map(|c| &*c.name).collect::<Vec<_>>(), ["halb", "rest"]);

    f.write("p/rollen/ohne.yaml", "rolle: ohne\nberichte: [geheim]\nplanungen: [margenplan]\nverborgen: [marge]\n");
    f.write("p/rollen/voll.yaml", "rolle: voll\nberichte: [summe]\nverborgen: [marje, quote]\n");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    for part in ["ohne.yaml:2: im Bericht 'geheim' bleibt keine Kennzahl", "ohne.yaml:3: die Planung 'margenplan' plant, was", "voll.yaml:3: die Kennzahl 'marje' gibt es dort nicht, meinst du 'marge'"] {
        assert!(e.contains(part), "{e}");
    }
    assert!(!e.contains("'quote'"), "{e}");
}

#[test]
fn a_door_once_closed_stays_closed() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let (store, project) = (Store::open(root.join("datenbank")).unwrap(), Project::read(&root).unwrap().0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
    let status = || {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET /api/app HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer[9..12].to_string()
    };
    assert_eq!(status(), "200");
    f.ok(&["nutzer", "@p", "chef", "--rollen", "alles"]);
    assert_eq!(status(), "401");
    fs::remove_file(f.0.join("p/zugang/nutzer.yaml")).unwrap();
    assert_eq!(status(), "401");
}

#[test]
fn users_sign_in_and_get_what_their_roles_allow() {
    let f = with_roles();
    f.write("p/funktionen/anheben.yaml", RAISE);
    f.write("p/funktionen/anheben.sql", "SELECT produkt, monat, menge + :prozent AS menge FROM ist");
    f.write("p/uebersichten/alle.yaml", "uebersicht: alle\ntitel: Alles\nfilter: [monat]\nkacheln: [{bericht: summe, als: zahl, breite: ganz, titel: Zusammen}, geheim, summe]\n");
    f.change("p/berichte/geheim.yaml", "zeilen", "aufriss: [monat]\nzeilen");
    f.write("p/uebersichten/chef.yaml", "uebersicht: chef\nkacheln: [geheim]\n");
    f.change("p/berichte/summe.yaml", "sicht", "diagramm: linien\nsicht");
    f.ok(&["ausfuehren", "@p"]);
    assert!(f.ok(&["nutzer", "@p"]).contains("keine Nutzer"));
    assert!(f.app(&["nutzer", "@p", "anna"]).unwrap_err().contains("fehlt --rollen"));
    assert!(f.app(&["nutzer", "@p", "anna", "--rollen", "nort"]).unwrap_err().contains("lader, nord, obst, alles"));
    let password = |out: String| out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string();
    let anna = password(f.ok(&["nutzer", "@p", "Anna", "--rollen", "nord, obst"]));
    let chef = password(f.ok(&["nutzer", "@p", "chef", "--rollen", "alles"]));
    assert_eq!(f.ok(&["nutzer", "@p"]), "anna: nord, obst\nchef: alles\n");
    let file = f.read("p/zugang/nutzer.yaml");
    assert!(file.contains("$argon2id$") && !file.contains(&anna));
    assert_eq!(f.read("p/zugang/.gitignore"), "*\n");

    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let project = Project::read(&root).unwrap().0;
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
    let ask = |method: &str, path: &str, cookie: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        let head = format!("Host: {addr}\r\nX-JSSDB: 1\r\nCookie: a=b; {cookie}\r\nContent-Length: {}", body.len());
        write!(s, "{method} {path} HTTP/1.1\r\n{head}\r\n\r\n{body}").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        (answer[9..12].to_string(), answer)
    };
    let enter = |name: &str, password: &str| {
        let (status, answer) = ask("POST", "/api/anmelden", "", &format!("name={name}&passwort={password}"));
        let cookie = answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap_or("").to_string();
        assert_eq!(status == "200", cookie.ends_with("; Path=/; HttpOnly; SameSite=Strict"), "{answer}");
        cookie.split(';').next().unwrap().to_string()
    };

    // Without a session there is nothing but the page itself.
    assert_eq!(ask("GET", "/", "", "").0, "200");
    let all = [("GET", "/api/app"), ("GET", "/api/bericht?name=summe"), ("GET", "/api/gesamt?name=summe"), ("GET", "/api/planung?name=plan&version=plan"), ("POST", "/api/planung"),
        ("GET", "/api/vorlage?name=plan&version=plan"), ("POST", "/api/einlesen?name=plan&version=plan"), ("POST", "/api/kommentar"), ("POST", "/api/freigabe"), ("POST", "/api/stand"), ("POST", "/api/uebernehmen"), ("POST", "/api/funktion"), ("POST", "/api/ausfuehren"), ("POST", "/api/passwort"), ("GET", "/api/protokoll"), ("GET", "/api/laeufe"), ("GET", "/api/aussortiert.xlsx?tabelle=a_roh"), ("GET", "/api/anderes")];
    let nobody = format!("jssdb_{}=", addr.port());
    for (method, path) in all {
        for cookie in ["", &nobody, &format!("{nobody}{}", "0".repeat(64))] {
            assert_eq!(ask(method, path, cookie, "").0, "401", "{path}");
        }
    }
    assert_eq!(enter("anna", "falsch"), "");
    assert_eq!(enter("anna", &chef), "");

    let (a, c) = (enter("ANNA", &anna), enter("chef", &chef));
    let app = ask("GET", "/api/app", &a, "").1;
    assert!(app.contains("\"nutzer\":\"anna\",\"protokoll\":false,\"freigabe\":false,\"laden\":false") && app.contains("\"berichte\":[[\"summe\",\"summe\"]]") && app.contains("\"uebernehmen\":false"), "{app}");
    assert!(app.contains(r#""uebersichten":[["alle","Alles",[["summe","zahl",true,"Zusammen",[]],["summe","linien",false,null,[]]],[["monat","monat","bereich",[]]],null]]"#), "{app}");
    assert!(ask("GET", "/api/app", &c, "").1.contains(r#"["geheim","tabelle",false,null,[]],["summe","linien",false,null,[]]],[["monat","monat","bereich",[]]],null],["chef","chef",[["geheim","tabelle",false,null,[]]],[],null]]"#));
    // The sum of everything has only the rows that somebody may see.
    let total = |cookie: &str| ask("GET", "/api/gesamt?name=summe", cookie, "").1;
    assert!(total(&a).ends_with(r#""summen":[["menge","10.111",false]]}"#) && total(&c).ends_with(r#""summen":[["menge","11.111",false]]}"#), "{}", total(&a));
    let filtered = ask("GET", "/api/gesamt?name=summe&filter=monat&von=2", &c, "").1;
    assert!(filtered.ends_with(r#""filter":["monat: von 2"],"summen":[["menge","1.000",false]]}"#), "{filtered}");
    let but = |more: &str| ask("GET", &format!("/api/gesamt?name=summe&filter=monat&{more}"), &c, "");
    assert!(but("ausser=2&ausser=3").1.ends_with(r#""filter_ganz":null,"filter":["monat: alle außer 2, 3"],"summen":[["menge","10.111",false]]}"#));
    assert!(but("ausser=2&ausser=3&ausser=4&ausser=5&ausser=6&ausser=7").1.contains(r#""filter_ganz":"monat: alle außer 2, 3, 4, 5, 6, 7","filter":["monat: alle außer 2, 3, 4 und 3 weitere"]"#));
    assert_eq!((but("ausser=2&wert=1").0, but("wert=1&ausser=2").0, but("ausser=x").0), ("400".into(), "400".into(), "400".into()));
    assert_eq!(ask("GET", "/api/gesamt?name=summe&filter=produkt&wert=A", &c, "").0, "400");
    let ranked = ask("GET", "/api/bericht?name=summe&sortiert=menge&richtung=absteigend&hoechstens=1", &c, "").1;
    assert!(ranked.contains(r#""sortierung":["menge","absteigend",1,""]"#) && ranked.contains(r#""uebrige":1,"#), "{ranked}");
    for wrong in ["richtung=absteigend", "sortiert=menge&richtung=quer", "sortiert=menge&hoechstens=0", "sortiert=produkt"] {
        assert_eq!(ask("GET", &format!("/api/bericht?name=summe&{wrong}"), &c, "").0, "400", "{wrong}");
    }
    assert_eq!(ask("GET", "/api/gesamt?name=geheim", &a, "").0, "403");
    assert!(ask("GET", "/api/bericht?name=summe", &a, "").1.contains("10.111"));
    assert!(ask("GET", "/api/bericht?name=summe", &c, "").1.contains("1.000"));
    let (hidden, missing) = (ask("GET", "/api/bericht?name=geheim", &a, ""), ask("GET", "/api/bericht?name=fehlt0", &a, ""));
    assert_eq!((hidden.0.as_str(), hidden.1.replace("geheim", "fehlt0")), ("403", missing.1));
    assert_eq!(ask("POST", "/api/uebernehmen", &a, "name=plan&version=plan").0, "403");
    assert_eq!(ask("POST", "/api/sperren", &a, "name=plan&version=plan&sperren=ja").0, "403");
    assert_eq!(ask("POST", "/api/ausfuehren", &a, "").0, "403");
    assert_eq!((ask("GET", "/api/laeufe", &a, "").0, ask("GET", "/api/aussortiert.xlsx?tabelle=a_roh", &a, "").0), ("403".into(), "403".into()));
    assert_eq!(ask("GET", "/api/laeufe", &c, "").0, "200");
    let mine = ask("GET", "/api/planung?name=plan&version=plan", &a, "").1;
    assert!(mine.contains("\"A\"") && !mine.contains("\"B\"") && !mine.contains("\"C\""), "{mine}");
    let entry = |product: &str| format!("name=plan&version=plan&merkmal={product}&merkmal=1&gesehen=&neu=3");
    assert_eq!((ask("POST", "/api/planung", &a, &entry("A")).0, ask("POST", "/api/planung", &a, &entry("B")).0), ("200".into(), "400".into()));

    let function = |name: &str| ask("POST", "/api/funktion", &a, &format!("name={name}&version=plan&funktion=anheben&eingabe=2,5"));
    let done = function("plan").1;
    assert!(done.contains("geänderte Werte: 1.") && done.contains("[\"11\",\"14\"]"), "{done}");
    assert_eq!(function("andere").0, "403");

    // A new password ends the other sessions, and only the right old one lets it change.
    let other = enter("anna", &anna);
    assert_eq!(ask("POST", "/api/passwort", &a, "alt=falsch&neu=ein+neues+Passwort").0, "400");
    assert_eq!(ask("POST", "/api/passwort", &a, &format!("alt={anna}&neu=kurz")).0, "400");
    assert_eq!(ask("POST", "/api/passwort", &a, &format!("alt={anna}&neu=ein+neues+Passwort")).0, "200");
    assert_eq!((ask("GET", "/api/app", &a, "").0, ask("GET", "/api/app", &other, "").0), ("200".into(), "401".into()));
    assert_eq!(enter("anna", &anna), "");
    assert_ne!(enter("anna", "ein+neues+Passwort"), "");

    // Who did all this is written down, for those who may see everything.
    assert_eq!(ask("GET", "/api/protokoll", &a, "").0, "403");
    let all = ask("GET", "/api/protokoll", &c, "").1;
    for part in ["\"anna\",\"rechte\",\"Nutzer 'anna': neues Passwort\"", "Nutzer 'anna' angelegt, Rollen: nord, obst", "\"daten\",\"Lauf (", "\"anna\",\"planung\",\"plan, Version plan: geänderte Werte: 1\""] {
        assert!(all.contains(part), "{part}: {all}");
    }
    assert!(!all.contains("argon2") && !all.contains(&anna) && !all.contains("ein neues Passwort"), "{all}");
    let planned = ask("GET", "/api/protokoll?art=planung", &c, "").1;
    assert!(planned.contains("geänderte Werte") && !planned.contains("\"rechte\"") && planned.contains("\"mehr\":false"), "{planned}");
    assert!(ask("GET", "/api/protokoll?vor=0", &c, "").1.contains("\"zeilen\":[]"));
    assert_eq!((ask("GET", "/api/protokoll?vor=x", &c, "").0, ask("POST", "/api/protokoll", &c, "").0), ("400".into(), "404".into()));

    // Changes from the command line hold at once.
    f.ok(&["nutzer", "@p", "anna", "--rollen", "lader"]);
    assert_eq!((ask("GET", "/api/bericht?name=summe", &a, "").0, ask("POST", "/api/ausfuehren", &a, "").0), ("403".into(), "200".into()));
    f.ok(&["nutzer", "@p", "anna", "--loeschen"]);
    assert_eq!(ask("GET", "/api/app", &a, "").0, "401");
    assert_eq!(ask("POST", "/api/abmelden", &c, "").0, "200");
    assert_eq!(ask("GET", "/api/app", &c, "").0, "401");
    // Neither a broken file nor none opens the door again.
    let c = enter("chef", &chef);
    let file = f.read("p/zugang/nutzer.yaml");
    f.write("p/zugang/nutzer.yaml", "nutzer: {chef");
    assert_eq!(ask("GET", "/api/app", &c, "").0, "500");
    fs::remove_file(f.0.join("p/zugang/nutzer.yaml")).unwrap();
    assert_eq!(ask("GET", "/api/app", "", "").0, "401");
    f.write("p/zugang/nutzer.yaml", file);
    assert_eq!(ask("GET", "/api/app", &c, "").0, "200");
    assert!(Users::of(&f.0.join("p")).read().unwrap().is_some_and(|u| u.len() == 1));
}

#[test]
fn other_computers_need_encryption_and_users() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let make = |name: &str| {
        let made = rcgen::generate_simple_self_signed(vec![name.to_string()]).unwrap();
        f.write("cert.pem", made.cert.pem());
        f.write("key.pem", made.signing_key.serialize_pem());
        made.cert.der().clone()
    };
    let first = make("erster.test");
    let (cert, key) = (f.0.join("cert.pem"), f.0.join("key.pem"));
    let open = [&["starten", "@p", "--port", "0", "--adresse", "0.0.0.0"][..], &["--zertifikat", "@cert.pem", "--schluessel", "@key.pem"]];
    for args in [open[0].to_vec(), open.concat()] {
        assert!(f.app(&args).unwrap_err().contains("braucht es ein Zertifikat"));
    }
    f.ok(&["nutzer", "@p", "anna", "--rollen", "alles"]);
    assert!(f.app(open[0]).unwrap_err().contains("braucht es ein Zertifikat"));
    assert!(f.app(&["starten", "@p", "--zertifikat", "@cert.pem"]).unwrap_err().contains("gehören zusammen"));
    assert!(f.app(&["starten", "@p", "--zertifikat", "@key.pem", "--schluessel", "@key.pem"]).unwrap_err().contains("kein Zertifikat"));

    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("0.0.0.0:0").unwrap();
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], listener.local_addr().unwrap().port()));
    let tls = Tls::read(&cert, &key).unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, Options { tls: Some(tls), ..Options::default() }));
    let ask = |root: &rustls::pki_types::CertificateDer<'static>, name: &'static str, head: &str| -> std::io::Result<String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(root.clone()).unwrap();
        let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions().unwrap().with_root_certificates(roots).with_no_client_auth();
        let connection = rustls::ClientConnection::new(std::sync::Arc::new(config), name.try_into().unwrap()).unwrap();
        let mut s = rustls::StreamOwned::new(connection, TcpStream::connect(addr).unwrap());
        write!(s, "{head}\r\n\r\n")?;
        let mut answer = String::new();
        s.read_to_string(&mut answer)?;
        Ok(answer)
    };
    let page = "GET / HTTP/1.1\r\nHost: erster.test";
    assert!(ask(&first, "erster.test", page).unwrap().starts_with("HTTP/1.1 200"));
    assert!(ask(&first, "erster.test", "GET /api/app HTTP/1.1\r\nHost: erster.test").unwrap().starts_with("HTTP/1.1 401"));
    let leave = |origin: &str| ask(&first, "erster.test", &format!("POST /api/abmelden HTTP/1.1\r\nHost: erster.test\r\nX-JSSDB: 1\r\nOrigin: {origin}")).unwrap();
    let answer = leave("https://erster.test");
    assert!(answer.starts_with("HTTP/1.1 200") && answer.contains("; Secure"), "{answer}");
    for origin in ["https://anderer.test", "http://erster.test", "null"] {
        assert!(leave(origin).starts_with("HTTP/1.1 403"));
    }
    // Without encryption there is no answer.
    let mut plain = TcpStream::connect(addr).unwrap();
    write!(plain, "{page}\r\n\r\n").unwrap();
    plain.shutdown(std::net::Shutdown::Write).unwrap();
    let mut got = Vec::new();
    let _ = plain.read_to_end(&mut got);
    assert!(!got.starts_with(b"HTTP"));

    // A renewed certificate is used without a restart, a broken one is not.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let second = make("zweiter.test");
    assert!(ask(&second, "zweiter.test", "GET / HTTP/1.1\r\nHost: zweiter.test").is_ok());
    assert!(ask(&first, "erster.test", page).is_err());
    std::thread::sleep(std::time::Duration::from_millis(50));
    f.write("cert.pem", "kaputt");
    let again = "GET / HTTP/1.1\r\nHost: zweiter.test";
    assert!(ask(&second, "zweiter.test", again).is_ok());
    // What was in the way may be put right without a new time of the file, such as its rights.
    let third = make("dritter.test");
    let (secret, time) = (fs::read(&key).unwrap(), fs::metadata(&key).unwrap().modified().unwrap());
    let key_file = |bytes: &[u8]| {
        fs::write(&key, bytes).unwrap();
        fs::File::options().append(true).open(&key).unwrap().set_modified(time).unwrap();
    };
    key_file(b"kaputt");
    assert!(ask(&second, "zweiter.test", again).is_ok());
    key_file(&secret);
    assert!(ask(&third, "dritter.test", "GET / HTTP/1.1\r\nHost: dritter.test").is_ok());
}

#[test]
fn a_backup_becomes_a_project_again() {
    let f = with_roles();
    f.write("p/.git/config", "x");
    assert!(f.app(&["sichern", "@p", "@s"]).unwrap_err().contains("gibt es nicht"));
    f.ok(&["ausfuehren", "@p"]);
    f.ok(&["nutzer", "@p", "anna", "--rollen", "nord"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let entry = Entry { planning: "plan", version: "plan", key: vec![Some("A".into()), Some("1".into())], seen: "", new: "5", user: "x" };
    enter(&p, &entry, &Reach::All, &mut Store::open(f.0.join("p/datenbank")).unwrap()).unwrap();
    assert!(f.app(&["sichern", "@p", "@p/s"]).unwrap_err().contains("liegt im Projekt selbst"));
    f.ok(&["sichern", "@p", "@s"]);
    let made = fs::read_dir(f.0.join("s")).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    assert!(made.starts_with("p-20") && !f.0.join("s").join(&made).join(".git").exists());

    // The project is lost.
    let queries = ["SELECT * FROM a ORDER BY menge", "SELECT produkt, differenz, nutzer FROM plan_journal", "SELECT COUNT(*) FROM plattform_laeufe"];
    let before = queries.map(|q| f.query(q));
    let report = f.ok(&["bericht", "@p", "summe"]);
    fs::remove_dir_all(f.0.join("p")).unwrap();
    f.ok(&["wiederherstellen", &format!("@s/{made}"), "@p"]);
    assert_eq!((queries.map(|q| f.query(q)), f.ok(&["bericht", "@p", "summe"])), (before, report));
    assert!(!f.0.join("p/sicherung.txt").exists());
    assert_eq!(f.ok(&["nutzer", "@p"]), "anna: nord\n");
    let again = f.ok(&["ausfuehren", "@p"]);
    assert!(again.contains("a: 5 Zeilen (vorher 5), unverändert"), "{again}");
    assert!(f.app(&["wiederherstellen", &format!("@s/{made}"), "@p"]).unwrap_err().contains("gibt es schon"));

    // A damaged backup is noticed before it takes the place of anything.
    let dir = f.0.join("s").join(&made).join("datenbank");
    let table = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "dat"))
        .max_by_key(|p| fs::metadata(p).unwrap().len()).unwrap();
    let mut bytes = fs::read(&table).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::write(&table, bytes).unwrap();
    let refused = f.app(&["wiederherstellen", &format!("@s/{made}"), "@neu"]).unwrap_err();
    assert!(refused.contains("damaged") && refused.contains(&made), "{refused}");
    // Nothing is left of it, for it may be tried often.
    assert!(!f.0.join("neu").exists() && !f.0.join("neu.unfertig").exists());
}

#[test]
fn a_backup_that_was_cut_off_is_cleared_away() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let mark = |project: &str| format!("Projekt: {}\n", f.0.canonicalize().unwrap().join(project).display());
    f.write("s/p-2026-01-01-000000.unfertig/sicherung.txt", mark("p"));
    f.write("s/p-2026-01-02-000000.unfertig/sicherung.txt", mark("anderswo/p"));
    f.ok(&["sichern", "@p", "@s"]);
    let left = |name: &str| f.0.join("s").join(name).exists();
    assert!(!left("p-2026-01-01-000000.unfertig") && left("p-2026-01-02-000000.unfertig"));
    assert_eq!(fs::read_dir(f.0.join("s")).unwrap().count(), 2);
}

#[test]
fn the_running_platform_makes_backups_and_keeps_some() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let mark = |project: &str| format!("Projekt: {}\n", f.0.canonicalize().unwrap().join(project).display());
    for i in 10..30 {
        f.write(&format!("s/p-2026-01-{i}-000000/sicherung.txt"), mark("p"));
    }
    // Another project of the same name uses the same folder. Its backups do not replace this one's.
    f.write("s/p-2026-01-02-000000/sicherung.txt", mark("anderswo/p"));
    f.write("s/p-2999-01-01-000000/sicherung.txt", mark("anderswo/p"));
    // Neither of these is a backup of this project.
    f.write("s/p-2026-01-01-000000/wichtig.txt", "x");
    f.write("s/p-alt-2026-01-01-000000/sicherung.txt", "x");
    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let into = f.0.join("s");
    let options = Options { tls: None, backups: Some(into.clone()), ..Options::default() };
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, options));
    let names = || {
        let mut n: Vec<_> = fs::read_dir(&into).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        // Beside them is what is saved every few minutes.
        n.retain(|n| n != "p-laufend");
        n.sort();
        n
    };
    let begin = std::time::Instant::now();
    while names().len() != 18 {
        assert!(begin.elapsed().as_secs() < 60, "{:?}", names());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let names = names();
    assert!(names[..3] == ["p-2026-01-01-000000", "p-2026-01-02-000000", "p-2026-01-17-000000"] && names[16] == "p-2999-01-01-000000" && names[17].starts_with("p-alt"), "{names:?}");
    assert!(Store::check(into.join(&names[15]).join("datenbank")).unwrap().is_intact());
}

/// Everything is lost while people plan, and only what was saved a moment ago is left.
#[test]
fn the_platform_saves_what_changes_and_any_point_comes_back() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let root = f.0.join("p");
    let enter_one = |product: &str, new: &str| {
        let p = Project::read(&root).unwrap().0;
        let entry = Entry { planning: "plan", version: "plan", key: vec![Some("A".into()), Some(product.into())], seen: "", new, user: "x" };
        enter(&p, &entry, &Reach::All, &mut Store::open(root.join("datenbank")).unwrap()).unwrap();
    };
    enter_one("1", "5");
    let before = (f.ok(&["bericht", "@p", "summe"]), f.query("SELECT produkt, differenz, nutzer FROM plan_journal"));
    let (into, project) = (f.0.join("s"), root.clone());
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&project).unwrap().0, store, Options { backups: Some(into), ..Options::default() }));
    // The start saves at once.
    let begin = std::time::Instant::now();
    while f.app(&["staende", "@s/p-laufend"]).map_or(0, |t| t.lines().count()) < 2 {
        assert!(begin.elapsed().as_secs() < 60);
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let state = f.ok(&["staende", "@s/p-laufend"]);
    assert!(state.contains("KB") && state.ends_with("entsteht kein neuer\n"), "{state}");

    f.ok(&["wiederherstellen", "@s/p-laufend", "@neu"]);
    assert_eq!(f.ok(&["bericht", "@neu", "summe"]), before.0);
    // It works as any other project, also where `query` looks.
    f.ok(&["wiederherstellen", "@s/p-laufend", "@q/p"]);
    let back = Folder(f.0.join("q"));
    assert_eq!((back.query("SELECT produkt, differenz, nutzer FROM plan_journal"), before.1.len()), (before.1, 1));

    fs::create_dir(f.0.join("platz")).unwrap();
    let trial = f.ok(&["probe", "@s/p-laufend", "@platz"]);
    assert!(trial.contains("Letzte Eingabe in einer Planung: ") && trial.contains("Alle 2 Berichte lassen sich rechnen") && trial.contains("Die Probe ist gelungen"), "{trial}");
    assert_eq!(fs::read_dir(f.0.join("platz")).unwrap().count(), 0);

    // What people get wrong.
    let wrong = |args: &[&str], part: &str| {
        let e = f.app(args).unwrap_err();
        assert!(e.contains(part), "{e}");
    };
    wrong(&["wiederherstellen", "@s/p-laufend", "@neu"], "gibt es schon");
    wrong(&["wiederherstellen", "@s/p-laufend", "@neu2", "--zeitpunkt", "2020-01-01 10:00"], "der erste Stand ist vom");
    wrong(&["wiederherstellen", "@s/p-laufend", "@neu2", "--zeitpunkt", "gestern"], "kein Zeitpunkt");
    wrong(&["wiederherstellen", "@s", "@neu2"], "p-laufend");
    wrong(&["wiederherstellen", "@platz", "@neu2"], "ist keine Sicherung");
    wrong(&["staende", "@nirgends"], "gibt es nicht");
    wrong(&["starten", "@p", "--zeitpunkt", "x"], "gehört nur zu");
    let daily = fs::read_dir(f.0.join("s")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).find(|n| n.starts_with("p-20")).unwrap();
    wrong(&["wiederherstellen", &format!("@s/{daily}"), "@neu2", "--zeitpunkt", "2027-01-01 10:00"], "eines einzigen Zeitpunkts");
    assert!(!f.0.join("neu2").exists() && !f.0.join("neu2.unfertig").exists());
    // The trial works with the other kind, too.
    assert!(f.ok(&["probe", &format!("@s/{daily}"), "@platz"]).contains("Die Probe ist gelungen"));
}

/// Another table may call a column like a `Kennzahl` and store it in another way.
#[test]
fn only_the_tables_of_a_view_decide_about_its_types() {
    for (other, value) in [("dezimal(15,4)", "12,5000"), ("text", "zwölf")] {
        let f = Folder::new("types");
        f.write("p/daten/a.csv", format!("region;umsatz;stand\nNord;{value};12,50\n"));
        f.write("p/tabellen/a_roh.yaml", format!(
            "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\ntrennzeichen: \";\"\ndezimalzeichen: \",\"\nfelder:\n  \
             region: text\n  umsatz: {other}\n  stand: dezimal(15,2)\n"));
        f.write("p/merkmale/region.yaml", "merkmal: region\ntyp: text\n");
        f.write("p/tabellen/verkauf.yaml", "tabelle: verkauf\nart: bewegungen\nmerkmale: [region]\nkennzahlen:\n  umsatz: dezimal(15,2)\naus: umrechnungen/verkauf.sql\n");
        f.write("p/umrechnungen/verkauf.sql", "SELECT region, stand AS umsatz FROM a_roh");
        f.write("p/tabellen/personal.yaml", "tabelle: personal\nart: bewegungen\nmerkmale: [region]\nkennzahlen:\n  koepfe: ganzzahl\naus: umrechnungen/personal.sql\n");
        f.write("p/umrechnungen/personal.sql", "SELECT region, 3 AS koepfe FROM a_roh");
        f.write("p/sichten/alles.yaml", "sicht: alles\nvereint: [verkauf, personal]\n");
        f.write("p/berichte/b.yaml", "bericht: b\nsicht: alles\nzeilen: region\nkennzahlen: [umsatz, koepfe]\n");
        f.write("p/planungen/plan.yaml", "planung: plan\nbasis: alles\nmerkmale: region\nkennzahl: umsatz\nversionen: v1\n");
        f.ok(&["ausfuehren", "@p"]);
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        jssdb_platform::copy_actual(&p, "plan", "v1", "ich", &mut store).unwrap();
        let m = mask(&p, "plan", "v1", &actual(&p, "plan", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
        assert_eq!((m.totals.1.actual, m.totals.1.plan), (Some(1250), Some(1250)));
        drop(store);
        assert_eq!(f.ok(&["bericht", "@p", "b"]), "region  umsatz  koepfe\nNord     12,50       3\nGesamt: umsatz 12,50, koepfe 3\n");
    }
}

#[test]
fn answers_that_are_kept_show_nobody_the_rows_of_others() {
    let f = with_roles();
    f.write("p/daten/z.csv", "nutzer,region\nanna,Nord\nben,West\n");
    f.write("p/merkmale/nutzer.yaml", "merkmal: nutzer\ntyp: text\n");
    f.write("p/tabellen/z_roh.yaml", "tabelle: z_roh\nart: rohdaten\ndatei: daten/z.csv\nfelder: {nutzer: text, region: text}\n");
    f.write("p/tabellen/z.yaml", "tabelle: z\nart: bestand\nschluessel: [nutzer, region]\naus: umrechnungen/z.sql\n");
    f.write("p/umrechnungen/z.sql", "SELECT nutzer, region FROM z_roh");
    f.write("p/rollen/eigene.yaml", "rolle: eigene\nberichte: [summe, geheim]\nwerte: {region: {aus: z}}\n");
    f.ok(&["ausfuehren", "@p"]);
    let names = ["anna", "ben", "cleo", "chef"];
    let passwords = names.map(|n| f.ok(&["nutzer", "@p", n, "--rollen", if n == "chef" { "alles" } else { "eigene" }]));
    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let project = Project::read(&root).unwrap().0;
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
    let ask = |method: &str, path: &str, cookie: &str, body: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let cookies: Vec<String> = names.iter().zip(&passwords).map(|(name, out)| {
        let password = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap();
        let answer = ask("POST", "/api/anmelden", "", &format!("name={name}&passwort={password}"));
        answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_string()
    }).collect();
    let sums = |want: [&str; 4]| std::thread::scope(|s| {
        for round in 0..12 {
            let (cookie, want, ask) = (&cookies[round % 4], want[round % 4], &ask);
            s.spawn(move || {
                let sum = ask("GET", "/api/gesamt?name=summe", cookie, "");
                assert!(sum.ends_with(&format!("\"summen\":{want}}}")), "{} {sum}", names[round % 4]);
                let (values, report) = (ask("GET", "/api/werte?name=geheim&merkmal=region", cookie, ""), ask("GET", "/api/bericht?name=geheim", cookie, ""));
                for (region, who) in [("Nord", [0, 3]), ("West", [1, 3])] {
                    assert_eq!((values.contains(region), report.contains(region)), (who.contains(&(round % 4)), who.contains(&(round % 4))), "{values} {report}");
                }
            });
        }
    });
    sums([r#"[["menge","10.101",false]]"#, r#"[["menge","1.010",false]]"#, "[]", r#"[["menge","11.111",false]]"#]);
    // New rows count at once.
    f.write("p/daten/a.csv", "produkt,region,monat,menge\nA,Nord,1,2\nA,West,1,10\nB,Nord,1,100\nB,West,2,1000\nC,Nord,1,10000\n");
    assert!(ask("POST", "/api/ausfuehren", &cookies[3], "").starts_with("HTTP/1.1 200"));
    sums([r#"[["menge","10.102",false]]"#, r#"[["menge","1.010",false]]"#, "[]", r#"[["menge","11.112",false]]"#]);
}

#[test]
fn a_model_is_shipped_to_a_server() {
    let f = with_roles();
    let git = |args: &[&str]| {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        assert!(std::process::Command::new("git").arg("-C").arg(f.0.join("p")).args(id).args(args).output().unwrap().status.success());
    };
    f.write("p/.gitignore", "/daten/\n/datenbank/\n");
    f.ok(&["ausfuehren", "@p"]);
    // The server begins as a copy.
    f.ok(&["sichern", "@p", "@s"]);
    let made = fs::read_dir(f.0.join("s")).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    f.ok(&["wiederherstellen", &format!("@s/{made}"), "@server"]);
    let password = |out: String| out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string();
    let chef = password(f.ok(&["nutzer", "@server", "chef", "--rollen", "alles"]));
    let anna = password(f.ok(&["nutzer", "@server", "anna", "--rollen", "lader"]));
    let root = f.0.join("server");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let options = Options { tls: None, backups: Some(f.0.join("vorher")), ..Options::default() };
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, options));
    let ship = |user: &str, password: &str, more: &[&str]| {
        let version = jssdb_platform::shipping::version(&f.0.join("p"))?;
        let files = jssdb_platform::shipping::files(&f.0.join("p"))?;
        jssdb_platform::shipping::Client::new(&url, None)?.ship(&f.0.join("p"), (user, password), &version, (&files, None), more.first().copied(), &[])
    };

    assert!(ship("chef", &chef, &[]).unwrap_err().contains("nur ein Stand aus Git"));
    git(&["init", "-q"]);
    git(&["add", "-A"]);
    git(&["commit", "-qm", "1"]);
    assert!(ship("chef", &chef, &[]).unwrap().contains("keine Datei ist anders"));
    // Twice as much, a new report, and one less.
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, menge * 2 AS menge FROM a_roh");
    assert!(ship("chef", &chef, &[]).unwrap_err().contains("noch nicht in Git"));
    f.write("p/berichte/neu.yaml", "bericht: neu\nsicht: s\nzeilen: [produkt]\nkennzahlen: [menge]\n");
    fs::remove_file(f.0.join("p/berichte/geheim.yaml")).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-qm", "2"]);
    assert!(ship("anna", &anna, &[]).unwrap_err().contains("die Rolle 'alles'"));
    assert!(ship("chef", "falsch", &[]).unwrap_err().contains("stimmt nicht"));
    let preview = ship("chef", &chef, &[]).unwrap();
    for part in ["umrechnungen/a.sql: geändert", "berichte/neu.yaml: neu", "berichte/geheim.yaml: gelöscht", "a: 5 Zeilen (vorher 5), neu berechnet"] {
        assert!(preview.contains(part), "{preview}");
    }
    assert!(f.read("server/umrechnungen/a.sql").ends_with("menge FROM a_roh") && !f.read("server/umrechnungen/a.sql").contains('*'));
    let print = preview.rsplit("--ja ").next().unwrap().trim();
    assert!(ship("chef", &chef, &["0"]).unwrap_err().contains("noch einmal an"));
    let done = ship("chef", &chef, &[print]).unwrap();
    assert!(done.starts_with("Ausgeliefert."), "{done}");
    assert!(f.read("server/umrechnungen/a.sql").contains('*') && !f.0.join("server/berichte/geheim.yaml").exists());
    assert!(!f.0.join("server/.alt").exists() && !f.0.join("server/.neu").exists() && f.0.join("server/zugang/nutzer.yaml").exists());

    // A backup from before is there, and it has the old model and the old data.
    let before = fs::read_dir(f.0.join("vorher")).unwrap().map(|e| e.unwrap().path()).filter(|p| !p.ends_with("server-laufend")).max().unwrap();
    assert!(before.join("berichte/geheim.yaml").exists() && Store::check(before.join("datenbank")).unwrap().is_intact());
    // A model that does not work changes nothing.
    f.write("p/umrechnungen/a.sql", "SELECT produkt FROM a_roh");
    git(&["commit", "-qam", "3"]);
    assert!(ship("chef", &chef, &[]).unwrap_err().contains("liefert 'region' nicht"));
    assert!(f.read("server/umrechnungen/a.sql").contains('*'));
}

#[test]
fn a_planning_with_other_traits_is_shipped_and_taken_back() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    {
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        for (product, new) in [("A", "5"), ("B", "7")] {
            let key = vec![Some(product.to_string()), Some("1".to_string())];
            enter(&p, &Entry { planning: "plan", version: "plan", key, seen: "", new, user: "ich" }, &Reach::All, &mut store).unwrap();
        }
    }
    f.ok(&["sichern", "@p", "@s"]);
    let made = fs::read_dir(f.0.join("s")).unwrap().next().unwrap().unwrap().file_name().into_string().unwrap();
    f.ok(&["wiederherstellen", &format!("@s/{made}"), "@server"]);
    let out = f.ok(&["nutzer", "@server", "chef", "--rollen", "alles"]);
    let chef = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap();
    let root = f.0.join("server");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let options = Options { tls: None, backups: Some(f.0.join("vorher")), ..Options::default() };
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, options));
    f.write("p/.gitignore", "/daten/\n/datenbank/\n/zugang/\n");
    let git = |args: &[&str]| {
        let id = ["-c", "user.name=t", "-c", "user.email=t@example.com"];
        assert!(std::process::Command::new("git").arg("-C").arg(f.0.join("p")).args(id).args(args).output().unwrap().status.success());
    };
    git(&["init", "-q"]);
    let ship = |ok: Option<&str>| {
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "x"]);
        let version = jssdb_platform::shipping::version(&f.0.join("p"))?;
        let files = jssdb_platform::shipping::files(&f.0.join("p"))?;
        jssdb_platform::shipping::Client::new(&url, None)?.ship(&f.0.join("p"), ("chef", chef), &version, (&files, None), ok, &[])
    };
    let agreed = || {
        let preview = ship(None).unwrap();
        let done = ship(Some(preview.rsplit("--ja ").next().unwrap().trim())).unwrap();
        assert!(done.starts_with("Ausgeliefert."), "{done}");
        preview
    };
    let file = "p/planungen/plan.yaml";
    f.change(file, "[produkt, monat]", "[monat]");
    fs::remove_file(f.0.join("p/rollen/obst.yaml")).unwrap();
    assert!(ship(None).unwrap_err().contains("2 geplante Werte fallen zu 1 zusammen"));
    f.change(file, "merkmale:", "entfallen: [produkt]\nmerkmale:");
    let preview = agreed();
    assert!(preview.contains("Achtung: ohne 'produkt': 2 geplante Werte fallen zu 1 zusammen"), "{preview}");
    f.change(file, "entfallen: [produkt]\nmerkmale: [monat]", "merkmale: [produkt, monat]");
    let preview = agreed();
    assert!(preview.contains("'produkt' ist wieder da"), "{preview}");
    // Nothing is left to do, and the entries are as they were: taking one away again would add up the same two values.
    assert!(ship(None).unwrap().contains("keine Datei ist anders"));
    f.change(file, "[produkt, monat]", "[monat]");
    assert!(ship(None).unwrap_err().contains("zum Beispiel 2 bei version plan, monat 1"));
}

#[test]
fn a_server_can_begin_with_nothing_but_users() {
    let f = with_roles();
    assert!(f.app(&["nutzer", "@server", "chef", "--rollen", "alles"]).unwrap_err().contains("gibt es nicht"));
    let root = f.0.join("server");
    fs::create_dir(&root).unwrap();
    assert!(f.app(&["starten", "@server", "--port", "0"]).is_err());
    let out = f.ok(&["nutzer", "@server", "chef", "--rollen", "alles"]);
    let password = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap();
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let options = Options { tls: None, backups: Some(f.0.join("vorher")), ..Options::default() };
    std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, options));
    let files = jssdb_platform::shipping::files(&f.0.join("p")).unwrap();
    let ship = |agreed: Option<&str>| jssdb_platform::shipping::Client::new(&url, None).unwrap().ship(&f.0.join("p"), ("chef", password), "1", (&files, None), agreed, &[]);
    let missing = ship(None).unwrap_err();
    assert!(missing.contains("fehlen noch Lieferungen") && missing.contains("daten/"), "{missing}");
    fs::create_dir(f.0.join("server/daten")).unwrap();
    for file in fs::read_dir(f.0.join("p/daten")).unwrap().map(|e| e.unwrap().path()) {
        fs::copy(&file, f.0.join("server/daten").join(file.file_name().unwrap())).unwrap();
    }
    let preview = ship(None).unwrap();
    let print = preview.rsplit("--ja ").next().unwrap().trim();
    assert!(ship(Some(print)).unwrap().starts_with("Ausgeliefert."));
    assert!(f.0.join("server/umrechnungen/a.sql").exists());
}

/// Only does something for an administrator, since nobody else can give files away.
#[cfg(target_os = "linux")]
#[test]
fn an_administrator_does_not_work_in_folders_of_others() {
    let f = with_roles();
    let (project, link) = (f.0.join("p"), f.0.join("link"));
    std::os::unix::fs::symlink(&project, &link).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    if std::os::unix::fs::chown(&project, Some(65534), None).is_err() {
        return;
    }
    let refused: [&[&str]; 6] = [&["nutzer", "@p", "anna", "--rollen", "alles"], &["nutzer", "@link", "anna", "--rollen", "alles"], &["ausfuehren", "@p"],
        &["sichern", "@p", "@s"], &["wiederherstellen", "@x", "@p/neu/dort"], &["starten", "@p"]];
    for args in refused {
        let e = f.app(args).unwrap_err();
        assert!(e.contains("gehört nicht root"), "{args:?}: {e}");
    }
    assert!(!project.join("zugang/nutzer.yaml").exists());
    f.ok(&["pruefen", "@p"]);
    std::os::unix::fs::chown(&project, Some(0), None).unwrap();
    f.ok(&["nutzer", "@link", "anna", "--rollen", "alles"]);
}

#[test]
fn whoever_ships_learns_that_the_end_is_unknown() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    // Signs in, and is gone when the model comes.
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().enumerate() {
            let mut stream = stream.unwrap();
            let mut got: Vec<u8> = Vec::new();
            while !got.windows(4).any(|w| w == b"\r\n\r\n") {
                let mut some = [0; 1000];
                let n = stream.read(&mut some).unwrap();
                got.extend(&some[..n]);
            }
            if n % 3 == 0 {
                stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n{}").unwrap();
            }
        }
    });
    let ship = |agreed| jssdb_platform::shipping::Client::new(&url, None).unwrap().ship(std::path::Path::new("."), ("a", "b"), "1", (&std::collections::BTreeMap::default(), None), agreed, &[]).unwrap_err();
    assert!(ship(Some("0")).contains("ohne --ja"));
    assert!(!ship(None).contains("--ja"));
}

#[test]
fn git_never_sees_the_database() {
    let f = with_roles();
    // A project that had a file of its own already.
    f.write("p/.gitignore", "*.pyc\n");
    f.ok(&["ausfuehren", "@p"]);
    let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(f.0.join("p")).args(args).output().unwrap();
    assert!(git(&["init", "-q"]).status.success());
    let seen = String::from_utf8(git(&["status", "--porcelain", "-uall"]).stdout).unwrap();
    assert!(seen.contains("tabellen/") && !seen.contains("datenbank"), "{seen}");
}

#[test]
fn two_backups_in_one_second_do_not_collide() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    for _ in 0..3 {
        f.ok(&["sichern", "@p", "@s"]);
    }
    assert_eq!(fs::read_dir(f.0.join("s")).unwrap().count(), 3);
}

/// Ask the access for assistants, each question with the name of a tool and one argument.
fn ask_tools(f: &Folder, roles: &[&str], questions: &[(&str, &str, &str)]) -> Vec<(String, bool)> {
    let assistant = Assistant::new(&f.0.join("p"), None, roles.iter().map(|r| r.to_string()).collect()).unwrap();
    let ask = |(tool, name, value): &(&str, &str, &str)| {
        serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": {*name: value}}}).to_string()
    };
    let mut out = Vec::new();
    assistant.serve(questions.iter().map(ask).collect::<Vec<_>>().join("\n").as_bytes(), &mut out).unwrap();
    let answer = |line: &str| {
        let a: serde_json::Value = serde_json::from_str(line).unwrap();
        match a["error"]["message"].as_str() {
            Some(e) => (e.to_string(), false),
            None => (a["result"]["content"][0]["text"].as_str().unwrap().to_string(), a["result"]["isError"] == false),
        }
    };
    let answers: Vec<_> = String::from_utf8(out).unwrap().lines().map(answer).collect();
    assert_eq!(answers.len(), questions.len());
    answers
}

#[test]
fn assistants_shake_hands_and_see_only_tools_they_can_use() {
    let f = with_roles();
    let talk = |roles: &[&str], text: &str| {
        let a = Assistant::new(&f.0.join("p"), None, roles.iter().map(|r| r.to_string()).collect()).unwrap();
        let mut out = Vec::new();
        a.serve(text.as_bytes(), &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        out.lines().map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<serde_json::Value>>()
    };
    let hello = |version: &str| format!("{{\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"{version}\"}}}}\n");
    let all = talk(&[], &format!(
        "{}{}{{\"method\":\"notifications/initialized\"}}\r\n\n{{\"id\":\"x\",\"method\":\"server/discover\"}}\nno\n[]\n{{\"id\":2,\"method\":\"ping\"}}",
        hello("2025-06-18"), hello("2099-01-01")
    ));
    assert_eq!(all.len(), 6);
    assert_eq!((&all[0]["result"]["protocolVersion"], &all[1]["result"]["protocolVersion"]), (&"2025-06-18".into(), &"2025-11-25".into()));
    assert_eq!((&all[2]["id"], &all[2]["error"]["code"]), (&"x".into(), &(-32601).into()));
    assert_eq!((&all[3]["error"]["code"], &all[4]["error"]["code"]), (&(-32700).into(), &(-32600).into()));
    assert_eq!(all[5]["result"], serde_json::json!({}));
    for (roles, want) in [
        (&[][..], &["modell", "suche", "verwendung", "datei"][..]),
        (&["nord"], &["modell", "suche", "verwendung", "datei", "bericht", "prognose"]),
        (&["nord", "alles"], &["modell", "suche", "verwendung", "datei", "bericht", "prognose", "tabellen", "abfrage"]),
    ] {
        let tools = talk(roles, "{\"id\":1,\"method\":\"tools/list\"}").remove(0)["result"]["tools"].take();
        assert_eq!(tools.as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>(), want);
    }
    assert!(Assistant::new(&f.0.join("p"), None, vec!["sued".into()]).err().unwrap().contains("die Rolle 'sued' gibt es nicht"));
}

#[test]
fn assistants_without_a_role_see_the_model_and_no_data() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    f.ok(&["nutzer", "@p", "anna", "--rollen", "nord"]);
    f.write("p/docker.yaml", "passwort: geheim123");
    f.write("p/deploy/x.yaml", "passwort: geheim123");
    let questions = [
        ("modell", "", ""), ("datei", "name", "tabellen/a.yaml"), ("bericht", "name", "summe"), ("abfrage", "sql", "SELECT menge FROM a"), ("tabellen", "", ""),
        ("datei", "name", "zugang/nutzer.yaml"), ("datei", "name", "docker.yaml"), ("datei", "name", "deploy/x.yaml"),
        ("datei", "name", "daten/a.csv"), ("datei", "name", "tabellen/../zugang/nutzer.yaml"), ("datei", "", ""),
    ];
    let a = ask_tools(&f, &[], &questions);
    assert!(a[0].1 && a[0].0.starts_with("Das Modell ist in Ordnung.") && a[0].0.contains("a, Bestand je produkt, region, monat"), "{}", a[0].0);
    assert!(a[0].0.contains("s vereint a; Merkmale: produkt, region, monat, gruppe; Kennzahlen: menge"), "{}", a[0].0);
    assert!(a[0].0.contains("umrechnungen/a.sql") && !a[0].0.contains("nutzer") && !a[0].0.contains("docker"), "{}", a[0].0);
    assert!(a[1].1 && a[1].0.starts_with("tabelle: a\n"));
    assert!(a[2..5].iter().all(|a| a.0 == "unknown tool"), "{a:?}");
    for (text, fine) in &a[5..] {
        assert!(!fine && !text.contains("argon2") && !text.contains("geheim123"), "{text}");
    }

    f.write("p/hierarchien/sortiment.yaml", "hierarchie: sortiment\nmerkmal: produkt\nbezeichnung: Sortiment\nbaum:\n  alles: [A, B, C]\n");
    let a = ask_tools(&f, &[], &[("modell", "", ""), ("datei", "name", "hierarchien/sortiment.yaml")]);
    assert!(a[0].0.contains("in Ordnung") && a[0].0.contains("sortiment über produkt: Sortiment; aus der eigenen Datei") && a[1].1, "{a:?}");

    // Mistakes are named, and the rest is still there. Where the project is stays unknown.
    f.change("p/berichte/summe.yaml", "zeilen: [monat]", "zeilen: [mont]");
    let a = ask_tools(&f, &["alles"], &[("modell", "", ""), ("bericht", "name", "summe")]);
    assert!(a[0].1 && a[0].0.starts_with("1 Fehler im Modell") && a[0].0.contains("meinst du 'monat'") && a[0].0.contains("geheim auf s"), "{}", a[0].0);
    assert!(!a[1].1 && a[1].0.contains("meinst du 'monat'"));
    f.change("p/berichte/summe.yaml", "mont", "monat");
    f.write("p/.alt/vollstaendig", "");
    let a = ask_tools(&f, &[], &[("modell", "", "")]);
    assert!(!a[0].1 && a[0].0.starts_with("PROJEKT: hier wird gerade"), "{}", a[0].0);
}

#[test]
fn assistants_see_the_data_of_their_roles_but_neither_users_nor_drafts() {
    let f = with_roles();
    let a = ask_tools(&f, &["alles"], &[("bericht", "name", "summe"), ("tabellen", "", "")]);
    assert!(a.iter().all(|a| a.0.contains("noch keine Daten")) && !f.0.join("p/datenbank").exists());
    f.ok(&["ausfuehren", "@p"]);
    let a = ask_tools(&f, &["nord"], &[("bericht", "name", "summe"), ("bericht", "name", "geheim"), ("abfrage", "sql", "SELECT menge FROM a")]);
    assert_eq!(a[0], ("monat   menge\n1      10.101\nGesamt: menge 10.101".into(), true));
    assert!(!a[1].1 && a[1].0.ends_with("Freigegeben sind: summe") && a[2].0 == "unknown tool", "{a:?}");
    assert!(!ask_tools(&f, &["lader"], &[("bericht", "name", "summe")])[0].1);

    // Entries of a user, one of them in a draft.
    let (p, dir) = (Project::read(&f.0.join("p")).unwrap().0, f.0.join("p/datenbank"));
    let mut store = Store::open(&dir).unwrap();
    for (version, seen, new) in [("plan", "", "5"), (&jssdb_platform::draft("plan", "anna"), "5", "77")] {
        let e = Entry { planning: "plan", version, key: vec![Some("A".into()), Some("1".into())], seen, new, user: "anna" };
        enter(&p, &e, &Reach::All, &mut store).unwrap_or_else(|_| panic!("{version}"));
    }
    let a = ask_tools(&f, &["alles"], &[("bericht", "name", "summe"), ("modell", "", "")]);
    assert!(a[0].0.contains("anderswo geöffnet") && a[1].1, "{a:?}");
    drop(store);
    let before = f.query("SELECT COUNT(*) FROM plan_journal");
    let a = ask_tools(&f, &["alles"], &[
        ("abfrage", "sql", "SELECT * FROM plan_journal"), ("abfrage", "sql", "SELECT nutzer FROM plattform_laeufe"), ("tabellen", "", ""),
        ("abfrage", "sql", "DELETE FROM a"), ("abfrage", "sql", "DROP TABLE a"), ("abfrage", "sql", "SELECT produkt, menge FROM a ORDER BY menge LIMIT 2"),
    ]);
    assert!(a[0].1 && a[0].0.starts_with("Zeilen: 1\nversion\tprodukt\tmonat\tdifferenz\tzeit\nplan\tA\t1\t5\t"), "{}", a[0].0);
    assert!(!a[1].1 && !a[3].1 && !a[4].1, "{a:?}");
    assert!(a[2].0.contains("plan_journal (1 Zeilen)") && !a[2].0.contains("nutzer"), "{}", a[2].0);
    assert_eq!(a[5].0, "Zeilen: 2\nprodukt\tmenge\nA\t1\nA\t10");
    assert_eq!((f.query("SELECT COUNT(*) FROM plan_journal"), f.query("SELECT COUNT(*) FROM a")), (before, vec!["5".into()]));
}

#[test]
fn projects_offer_the_model_to_assistants_and_never_data() {
    let f = sales();
    let offer = f.read("p/.mcp.json");
    let json: serde_json::Value = serde_json::from_str(&offer).unwrap();
    assert_eq!(json["mcpServers"]["jssdb"]["args"], serde_json::json!(["app", "mcp", "."]));
    f.write("p/.mcp.json", "eigene");
    f.ok(&["anleitung", "@p"]);
    assert_eq!(f.read("p/.mcp.json"), "eigene");
    std::fs::remove_file(f.0.join("p/.mcp.json")).unwrap();
    f.ok(&["anleitung", "@p"]);
    assert_eq!(f.read("p/.mcp.json"), offer);
}

const RAISE: &str = "funktion: anheben\nplanung: plan\nbezeichnung: Vorjahr plus Prozent\neingaben:\n  prozent: {typ: \"dezimal(5,2)\", vorgabe: 2.5, bezeichnung: Prozent}\naus: funktionen/anheben.sql\n";

fn with_function(sql: &str) -> Folder {
    let f = with_roles();
    f.write("p/funktionen/anheben.yaml", RAISE);
    f.write("p/funktionen/anheben.sql", sql);
    f.change("p/planungen/plan.yaml", "[plan]", "[plan, forecast]");
    f.ok(&["ausfuehren", "@p"]);
    f
}

struct Planned {
    p: Project,
    store: Store,
}

impl Planned {
    fn of(f: &Folder) -> Planned {
        Planned { p: Project::read(&f.0.join("p")).unwrap().0, store: Store::open(f.0.join("p/datenbank")).unwrap() }
    }
    fn run(&mut self, version: &str, inputs: &[&str], reach: &Reach) -> Result<jssdb_platform::Done, Refused> {
        let ist = actual(&self.p, "plan", self.store.database()).unwrap();
        let inputs: Vec<_> = inputs.iter().map(|i| i.to_string()).collect();
        run_function(&self.p, &Call { function: "anheben", version, inputs: &inputs, user: "x" }, &ist, reach, &mut self.store)
    }
    /// `Merkmale` and plan of all cells with one.
    fn cells(&self, version: &str) -> Vec<String> {
        let ist = actual(&self.p, "plan", self.store.database()).unwrap();
        let m = mask(&self.p, "plan", version, &ist, &Reach::All, self.store.database()).unwrap();
        let line = |l: &(Vec<jssdb_types::Value>, Vec<jssdb_platform::Cell>, jssdb_platform::Cell)| {
            let cells = l.1.iter().zip(&m.across).filter_map(|(c, a)| Some(format!("{} {a} {}", l.0[0], c.plan?)));
            cells.collect::<Vec<_>>()
        };
        m.lines.iter().flat_map(line).collect()
    }
}

#[test]
fn a_function_computes_new_values() {
    let f = with_function("SELECT produkt, monat + 12 AS monat, menge * (100 + :prozent) / 100 AS menge -- :egal\nFROM ist");
    let mut t = Planned::of(&f);
    let done = t.run("plan", &["5,5"], &Reach::All).unwrap();
    assert_eq!(done.message, "Vorjahr plus Prozent: geänderte Werte: 4.");
    // 11, 100, 1.000 and 10.000, rounded to whole pieces.
    assert_eq!(t.cells("plan"), ["A 13 12", "B 13 106", "B 14 1055", "C 13 10550"]);
    assert!(t.cells("forecast").is_empty());
    // Running it again replaces the values, and the same values are no change.
    assert_eq!(t.run("plan", &["5,5"], &Reach::All).unwrap().entries.len(), 0);
    let done = t.run("plan", &["-100"], &Reach::All).unwrap();
    // Columns with nothing but zeros are not shown.
    assert_eq!((done.entries.len(), t.cells("plan").len()), (4, 0));
    jssdb_platform::take_back(&t.p, "plan", "plan", &done, &Reach::All, "x", &mut t.store).unwrap();
    assert_eq!(t.cells("plan"), ["A 13 12", "B 13 106", "B 14 1055", "C 13 10550"]);
    for (inputs, message) in [(&["viel"][..], "kein Wert"), (&[" "], "'Prozent' fehlt"), (&[], "Lade die Seite neu"), (&["1,555"], "kein Wert")] {
        assert!(matches!(t.run("plan", inputs, &Reach::All), Err(Refused::Wrong(m)) if m.contains(message)), "{inputs:?}");
    }
}

#[test]
fn a_function_keeps_to_rights_and_locks() {
    // With all of `ist` in sight, the share would be another one.
    let f = with_function("SELECT i.produkt, i.monat, 100.0 * i.menge / s.summe AS menge FROM ist i CROSS JOIN (SELECT SUM(menge) AS summe FROM ist) s WHERE :prozent > 0");
    let mut t = Planned::of(&f);
    let reach = rights_of(&t.p, &["obst".into()]).planning(&t.p, "plan");
    t.run("plan", &["1"], &reach).unwrap();
    assert_eq!(t.cells("plan"), ["A 1 100"]);
    let plan = t.p.plannings["plan"].clone();
    jssdb_platform::lock("plan", &plan, "plan", Some(&jssdb_types::Value::Int64(1)), true, "x", &mut t.store).unwrap();
    let done = t.run("plan", &["1"], &Reach::All).unwrap();
    assert_eq!(done.message, "Vorjahr plus Prozent: geänderte Werte: 1. Gesperrt und deshalb geblieben: 3.");
    assert_eq!(t.cells("plan"), ["A 1 100", "B 2 9"]);
    jssdb_platform::lock("plan", &plan, "forecast", None, true, "x", &mut t.store).unwrap();
    assert_eq!(t.run("forecast", &["1"], &reach).unwrap_err(), Refused::Wrong("hier ist die Planung gesperrt".into()));
    jssdb_platform::lock("plan", &plan, "forecast", None, false, "x", &mut t.store).unwrap();
    // A table that does not know the rights.
    drop(t);
    f.write("p/funktionen/anheben.sql", "SELECT produkt, 3 AS monat, MAX(menge) AS menge FROM a GROUP BY produkt");
    let mut t = Planned::of(&f);
    let done = t.run("forecast", &["1"], &reach).unwrap();
    assert!(done.message.ends_with("Werte außerhalb deiner Rechte sind geblieben."), "{}", done.message);
    assert_eq!(t.cells("forecast"), ["A 3 10"]);
}

#[test]
fn a_function_reads_other_versions_and_drafts() {
    let f = with_function("SELECT p.produkt, p.monat, p.menge + CASE WHEN a.menge IS NULL THEN 0 ELSE a.menge END AS menge FROM plan p LEFT JOIN aktuell a ON a.produkt = p.produkt AND a.monat = p.monat");
    let mut t = Planned::of(&f);
    let put = |t: &mut Planned, version: &str, new| {
        let e = Entry { planning: "plan", version, key: vec![Some("A".into()), Some("1".into())], seen: "", new, user: "x" };
        enter(&t.p, &e, &Reach::All, &mut t.store).unwrap();
    };
    put(&mut t, "plan", "5");
    put(&mut t, "forecast", "20");
    let draft = jssdb_platform::draft("forecast", "x");
    t.run(&draft, &["1"], &Reach::All).unwrap();
    assert_eq!((t.cells("forecast"), t.cells(&draft)), (vec!["A 1 20".to_string()], vec!["A 1 25".to_string()]));
    t.run(&draft, &["1"], &Reach::All).unwrap();
    assert_eq!(t.cells(&draft), ["A 1 30"]);
}

#[test]
fn wrong_functions_are_found() {
    let sql = "SELECT produkt, monat, menge FROM ist";
    let f = with_function(sql);
    let refused = |message: &str| {
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{message}: {e}");
    };
    for (sql, message) in [
        ("SELECT produkt,\nmonat, menge * :prozet AS menge FROM ist", "funktionen/anheben.sql:2: ':prozet' steht nicht in 'eingaben', meinst du 'prozent'?"),
        ("SELECT produkt, monat FROM ist", "liefert 'menge' nicht"),
        ("SELECT produkt, monat, menge, 1 AS mengen FROM ist", "liefert 'mengen', das die Planung nicht hat, meinst du 'menge'?"),
        ("SELECT produkt, produkt AS monat, menge FROM ist", "'monat' muss vom Typ ganzzahl sein, nicht text"),
        ("SELECT produkt, monat, produkt AS menge FROM ist", "'menge' muss eine Zahl sein"),
        ("SELECT produkt, monat, menge\nFROM budget", "funktionen/anheben.sql:2: SQL"),
    ] {
        f.write("p/funktionen/anheben.sql", sql);
        refused(message);
    }
    f.write("p/funktionen/anheben.sql", sql);
    for (from, to, message) in [
        ("planung: plan", "planung: plam", "die Planung 'plam' gibt es nicht, meinst du 'plan'?"),
        ("vorgabe: 2.5", "vorgabe: viel", "'viel' ist kein Wert vom Typ"),
        ("vorgabe", "vorgaben", "unbekannte Angabe 'vorgaben'"),
    ] {
        f.change("p/funktionen/anheben.yaml", from, to);
        refused(message);
        f.write("p/funktionen/anheben.yaml", RAISE);
    }
    f.change("p/planungen/plan.yaml", "forecast", "aktuell");
    refused("braucht einen anderen Namen");
    f.change("p/planungen/plan.yaml", "aktuell", "forecast");
    f.ok(&["pruefen", "@p"]);
    // Two rows for one cell: which one counts would be chance.
    f.write("p/funktionen/anheben.sql", "SELECT produkt, 1 AS monat, menge FROM ist");
    assert!(matches!(Planned::of(&f).run("plan", &["1"], &Reach::All), Err(Refused::Wrong(m)) if m.contains("für B, 1 mehrere Werte")));
}

fn chosen_report(f: &Folder, choice: &Choice, reach: &Reach) -> Result<String, String> {
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let r = jssdb_platform::chosen(&p, "summe", choice)?;
    let text = jssdb_platform::run_report(&p, &r, reach, store.database())?.to_text();
    Ok(text.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("/"))
}

fn values_of(all: &[&str]) -> Limit {
    Limit::Values(all.iter().map(|v| (v.to_string(), 0)).collect())
}

#[test]
fn readers_lay_out_and_filter_a_report() {
    let f = with_roles();
    f.change("p/berichte/summe.yaml", "kennzahlen", "aufriss: [region, gruppe]\nkennzahlen");
    f.ok(&["ausfuehren", "@p"]);
    let rows = |rows: &[&str]| Some(rows.iter().map(|r| r.to_string()).collect::<Vec<_>>());
    let show = |rows, column: Option<Option<&str>>, filters: &[(&str, Limit)], reach: &Reach| {
        let filters = filters.iter().map(|(n, l)| (n.to_string(), l.clone())).collect();
        chosen_report(&f, &Choice { rows, column: column.map(|c| c.map(String::from)), filters, sort: None, unit: None, day: None }, reach)
    };
    let all = Reach::All;
    assert_eq!(show(None, None, &[], &all).unwrap(), "monat menge/1 10.111/2 1.000");
    assert_eq!(show(rows(&["gruppe"]), Some(Some("region")), &[], &all).unwrap(), "gruppe Nord West/Brot 100 1.000/Obst 1 10/(leer) 10.000");
    assert_eq!(show(None, None, &[("region", values_of(&["Nord"]))], &all).unwrap(), "monat menge/1 10.101");
    assert_eq!(show(None, None, &[("gruppe", values_of(&["(leer)", "Obst"]))], &all).unwrap(), "monat menge/1 10.011");
    let range = |from: Option<&str>, to: Option<&str>| Limit::Range(from.map(|v| (v.into(), 0)), to.map(|v| (v.into(), 0)));
    assert_eq!(show(None, None, &[("monat", range(Some("2"), None))], &all).unwrap(), "monat menge/2 1.000");
    assert_eq!(show(None, None, &[("monat", range(None, Some("1"))), ("region", values_of(&["West"]))], &all).unwrap(), "monat menge/1 10");
    // All but some: rows without a value stay, unless they are named too.
    let but = |all: &[&str]| Limit::Except(all.iter().map(|v| (v.to_string(), 0)).collect());
    for (of, without, want) in [("region", &["Nord"][..], "1 10/2 1.000"), ("gruppe", &["Obst"], "1 10.100/2 1.000"), ("gruppe", &["Obst", "(leer)"], "1 100/2 1.000"),
        ("gruppe", &["(leer)"], "1 111/2 1.000"), ("monat", &["2"], "1 10.111"), ("region", &["Nord", "West"], "")]
    {
        let want = if want.is_empty() { "monat menge".to_string() } else { format!("monat menge/{want}") };
        assert_eq!(show(None, None, &[(of, but(without))], &all).unwrap(), want, "{of} {without:?}");
    }
    // Rights and filters hold together.
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let nord = rights_of(&p, &["nord".into()]).report(&p, "summe");
    assert_eq!(show(rows(&["region"]), None, &[("gruppe", values_of(&["Obst", "Brot"]))], &nord).unwrap(), "region menge/Nord 101");
    // What the model does not name for the report could show more than it is meant to.
    for (r, column, filters, message) in [
        (rows(&["produkt"]), None, vec![], "nach 'produkt' lässt sich dieser Bericht nicht aufteilen"),
        (None, Some(Some("produkt")), vec![], "nicht aufteilen"),
        (None, None, vec![("produkt", values_of(&["A"]))], "nach 'produkt' lässt sich dieser Bericht nicht filtern"),
        (None, Some(Some("monat")), vec![], "nur einmal"),
        (rows(&[]), None, vec![], "mindestens ein Merkmal"),
        (None, None, vec![("monat", values_of(&["x' OR 1=1"]))], "kein Wert vom Typ ganzzahl"),
        (None, None, vec![("monat", range(None, None))], "braucht 'von' oder 'bis'"),
    ] {
        assert!(show(r, column, &filters, &all).unwrap_err().contains(message), "{message}");
    }
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let found = jssdb_platform::values(&p, "summe", "region", None, &nord, store.database()).unwrap();
    assert_eq!(found, (vec![("Nord".to_string(), "Nord".to_string())], false));
    assert!(jssdb_platform::values(&p, "summe", "produkt", None, &all, store.database()).is_err());
}

#[test]
fn filters_of_the_model_hold_for_plans_too() {
    let f = with_roles();
    fs::remove_file(f.0.join("p/rollen/nord.yaml")).unwrap();
    let report = f.read("p/berichte/summe.yaml");
    f.change("p/berichte/summe.yaml", "kennzahlen", "filter: {gruppe: Obst, monat: {bis: 1}}\nplan: {plan: plan}\nkennzahlen");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    {
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        for (product, month) in [("A", "1"), ("A", "2"), ("B", "1")] {
            let key = vec![Some(product.into()), Some(month.into())];
            enter(&p, &Entry { planning: "plan", version: "plan", key, seen: "", new: "7", user: "x" }, &Reach::All, &mut store).unwrap();
        }
    }
    assert_eq!(chosen_report(&f, &Choice::default(), &Reach::All).unwrap(), "monat menge menge plan/1 11 7");
    // Below a node or not: what the tree does not know and what has no value is not below it.
    f.write("p/hierarchien/baum.yaml", "hierarchie: baum\nmerkmal: produkt\nbaum: {Alles: {Eins: [A], Zwei: [B]}}\n");
    for (filter, want) in [("baum: {ausser: [Eins]}", "1 10.100 7/2 1.000"), ("baum: {ausser: [Eins, B]}", "1 10.000"), ("gruppe: {ausser: [Brot]}", "1 10.011 7/2 7"), ("produkt: {ausser: [A, C]}", "1 100 7/2 1.000")] {
        f.write("p/berichte/summe.yaml", report.replacen("kennzahlen", &format!("filter: {{{filter}}}\nplan: {{plan: plan}}\nkennzahlen"), 1));
        assert_eq!(chosen_report(&f, &Choice::default(), &Reach::All).unwrap(), format!("monat menge menge plan/{want}"), "{filter}");
    }
    f.write("p/berichte/summe.yaml", report.replacen("kennzahlen", "filter: {baum: {ausser: [Drei]}}\nkennzahlen", 1));
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("hat keinen Knoten 'Drei'"));
    let many = (1..=16).map(|n| format!("R{n}")).collect::<Vec<_>>().join(", ");
    f.write("p/berichte/summe.yaml", report.replacen("kennzahlen", &format!("filter: {{region: [{many}]}}\nkennzahlen"), 1));
    assert!(f.ok(&["pruefen", "@p"]).contains("In berichte/summe.yaml, Zeile 4: der Filter zählt 16 Werte von 'region' auf"));
    // A planning about all but something takes nothing else.
    f.write("p/berichte/summe.yaml", &report);
    f.change("p/planungen/plan.yaml", "kennzahl:", "filter: {gruppe: {ausser: [Obst]}}\nkennzahl:");
    let p = Project::read(&f.0.join("p")).unwrap().0;
    for (product, fits) in [("A", false), ("B", true), ("C", true)] {
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        let key = vec![Some(product.into()), Some("3".into())];
        assert_eq!(enter(&p, &Entry { planning: "plan", version: "plan", key, seen: "", new: "7", user: "x" }, &Reach::All, &mut store).is_ok(), fits, "{product}");
    }
    for (filter, message) in [
        ("filter: {regoin: Nord}", "berichte/summe.yaml:4: das Merkmal 'regoin' gibt es dort nicht, meinst du 'region'?"),
        ("filter: {monat: Januar}", "'Januar' ist kein Wert vom Typ ganzzahl"),
        ("filter: {monat: {}}", "braucht 'von' oder 'bis'"),
        ("filter: {monat: {ausser: [Januar]}}", "'Januar' ist kein Wert vom Typ ganzzahl"),
        ("filter: {monat: {ausser: [1], von: 2}}", "'ausser' steht allein"),
        ("filter: {monat: {ausser: []}}", "ausser"),
        ("filter: {monat: {ab: 1}}", "unbekannte Angabe 'ab'"),
        ("aufriss: [monat]", "'monat' steht schon im Bericht"),
        ("plan: {plan: plan}\naufriss: [region]", "nach 'region' lässt sich die Planung 'plan' nicht aufteilen"),
    ] {
        f.write("p/berichte/summe.yaml", report.replacen("kennzahlen", &format!("{filter}\nkennzahlen"), 1));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{filter}: {e}");
    }
}

#[test]
fn a_report_is_exported() {
    use calamine::{Data, Reader};
    let f = with_roles();
    f.change("p/berichte/summe.yaml", "sicht", "titel: Absatz; je Monat\naufriss: [region]\nsicht");
    f.change("p/tabellen/a.yaml", "{menge: ganzzahl}", "{menge: {typ: \"dezimal(15,2)\", bezeichnung: Menge, einheit: Stück}}");
    
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, CAST(menge AS DECIMAL(15,2)) AS menge FROM a_roh");
    f.write("p/merkmale/region.yaml", "merkmal: region\ntyp: text\nbezeichnung: \"Region; Land\"\n");
    f.ok(&["ausfuehren", "@p"]);
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let project = Project::read(&f.0.join("p")).unwrap().0;
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
    let get = |path: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).unwrap();
        let at = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        (String::from_utf8(answer[..at].to_vec()).unwrap(), answer[at..].to_vec())
    };
    let choice = "name=summe&zeile=region&zeile=monat&spalte=&filter=monat&von=1&bis=1";
    let (_, body) = get(&format!("/api/export?format=csv&{choice}"));
    assert_eq!(String::from_utf8(body).unwrap(), "\u{feff}\"Region; Land\";monat;Menge (Stück)\r\nNord;1;10101,00\r\nWest;1;10,00\r\n");
    let (head, body) = get(&format!("/api/export?format=xlsx&{choice}"));
    assert!(head.contains("spreadsheetml.sheet\r\n"), "{head}");
    let mut book: calamine::Xlsx<_> = calamine::open_workbook_from_rs(std::io::Cursor::new(body)).unwrap();
    let sheet = book.worksheet_range("Bericht").unwrap();
    assert_eq!(sheet.rows().nth(1).unwrap(), [Data::String("Nord".into()), Data::Float(1.0), Data::Float(10101.0)]);
    let about: Vec<_> = book.worksheet_range("Angaben").unwrap().rows().map(|r| r[0].to_string()).collect();
    assert_eq!((about[0].as_str(), about[2].as_str()), ("Absatz; je Monat", "monat: von 1 bis 1"));
    assert!(get("/api/export?format=csv&name=summe&zeile=produkt").0.starts_with("HTTP/1.1 400"));
    assert!(get("/api/export?format=pdf&name=summe").0.starts_with("HTTP/1.1 400"));
    assert!(String::from_utf8(get("/api/werte?name=summe&merkmal=region").1).unwrap().contains(r#"{"werte":[["Nord","Nord"],["West","West"]],"mehr":false}"#));
}

#[test]
fn reports_compute_figures_from_their_sums() {
    let f = with_roles();
    fs::remove_file(f.0.join("p/rollen/nord.yaml")).unwrap();
    f.write("p/daten/a.csv", "produkt,region,monat,menge,umsatz\nA,Nord,1,2,10.50\nA,Nord,2,4,20.00\nB,Nord,1,0,5.00\nB,Nord,3,8,40.00\n");
    f.change("p/tabellen/a_roh.yaml", "menge: ganzzahl", "menge: ganzzahl, umsatz: \"dezimal(15,2)\"");
    f.change("p/tabellen/a.yaml", "menge: ganzzahl", "menge: ganzzahl, umsatz: \"dezimal(15,2)\"");
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, menge, umsatz FROM a_roh");
    let write = |layout: &str, computed: &str| {
        f.write("p/berichte/summe.yaml", format!("bericht: summe\nsicht: s\n{layout}\nkennzahlen: [umsatz]\nzwischensummen: ja\nberechnet:\n{computed}"));
    };
    write("zeilen: [produkt, monat]", "  preis: {formel: umsatz / menge, nachkommastellen: 3}\n  laufend: {kumuliert: umsatz}\n");
    f.ok(&["ausfuehren", "@p"]);
    let show = || chosen_report(&f, &Choice::default(), &Reach::All).unwrap();
    // The price of a sum is not the sum of prices, and nothing is divided by 0.
    assert_eq!(show(), "produkt monat umsatz preis laufend/A 1 10,50 5,250 10,50/A 2 20,00 5,000 30,50/A Summe 30,50 5,083 30,50/\
                        B 1 5,00 5,00/B 3 40,00 5,000 45,00/B Summe 45,00 5,625 45,00/Summe 75,50 5,393 75,50");
    write("zeilen: [produkt]\nspalten: monat", "  laufend: {kumuliert: menge}\n");
    assert_eq!(show(), "produkt 1 umsatz 1 laufend 2 umsatz 2 laufend 3 umsatz 3 laufend/A 10,50 2 20,00 6 6/B 5,00 0 0 40,00 8/Summe 15,50 2 20,00 6 40,00 14");
    // With plan values, which a formula names with a point.
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [produkt]\nkennzahlen: [menge]\nplan: {plan: plan}\nberechnet:\n  erreicht: {formel: 100 * menge / menge.plan, nachkommastellen: 0}\n");
    {
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        let key = vec![Some("A".into()), Some("1".into())];
        enter(&p, &Entry { planning: "plan", version: "plan", key, seen: "", new: "8", user: "x" }, &Reach::All, &mut store).unwrap();
    }
    assert_eq!(show(), "produkt menge menge plan erreicht/A 6 8 75/B 8");
    for (computed, message) in [
        ("  x: umsatz - kosten\n", "summe.yaml:7: die Kennzahl 'kosten' gibt es dort nicht"),
        ("  x: umsatz -\n", "summe.yaml:7: die Formel ist unvollständig"),
        ("  menge: umsatz * 2\n", "'menge' heißt schon"),
        ("  x: {formel: umsatz, kumuliert: umsatz}\n", "'formel', 'kumuliert' oder 'anteil' mit 'an'"),
        ("  x: {formel: umsatz, nachkommastellen: 9}\n", "von 0 bis 6"),
        ("  x: y\n  y: umsatz\n", "die Kennzahl 'y' gibt es dort nicht"),
    ] {
        write("zeilen: [produkt]", computed);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{computed}: {e}");
    }
}

#[test]
fn charts_and_overviews_are_checked() {
    let f = with_roles();
    let report = f.read("p/berichte/summe.yaml");
    for (chart, message) in [
        ("diagramm: torte", "summe.yaml:2: 'art' kann nicht 'torte' sein. Erlaubt sind: linien, saeulen, balken"),
        ("diagramm: {kennzahlen: [menge]}", "'art' fehlt"),
        ("diagramm: {art: linien, kennzahlen: [umsatz]}", "'umsatz' steht weder in 'kennzahlen' noch in 'berechnet'"),
    ] {
        f.write("p/berichte/summe.yaml", report.replacen("sicht", &format!("{chart}\nsicht"), 1));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{chart}: {e}");
    }
    f.write("p/berichte/summe.yaml", &report);
    for (tiles, message) in [
        ("kacheln: []", "'kacheln' muss eine Liste sein"),
        ("kacheln: [sume]", "uebersichten/u.yaml:2: den Bericht 'sume' gibt es nicht, meinst du 'summe'?"),
        ("kacheln: [{bericht: summe, als: bild}]", "'als' kann nicht 'bild' sein"),
        ("kacheln: [{als: zahl}]", "'bericht' fehlt"),
        ("kacheln: [summe]\nfilter: [monat, region]", "u.yaml:3: nach 'region' lässt sich der Bericht 'summe' nicht filtern"),
    ] {
        f.write("p/uebersichten/u.yaml", format!("uebersicht: u\n{tiles}\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{tiles}: {e}");
    }
    f.write("p/uebersichten/u.yaml", "uebersicht: u\nkacheln: [summe, {bericht: geheim, als: balken}]\n");
    assert!(f.ok(&["pruefen", "@p"]).contains("2 Berichte, 1 Übersichten, 1 Planungen"));
}

/// Revenue by month, costs by year, and a planning by month.
fn calendar() -> Folder {
    let f = Folder::new("calendar");
    f.write("umsatz.csv", "Tag;Region;Umsatz\n31.12.2026;Nord;5\n15.01.2027;Nord;10\n01.04.2027;Süd;20\n30.06.2027;Süd;1\n");
    f.write("miete.csv", "Jahr;Region;Miete\n2026;Nord;3\n2027;Nord;4\n");
    f.ok(&["vorschlag", "@p", "@umsatz.csv"]);
    f.ok(&["vorschlag", "@p", "@miete.csv"]);
    f.write("p/sichten/alles.yaml", "sicht: alles\nvereint: [umsatz, miete]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: alles\nmerkmale: [region, monat]\nkennzahl: umsatz\nversionen: [plan]\n");
    f
}

#[test]
fn year_and_quarter_follow_from_the_month() {
    let f = calendar();
    f.write("p/berichte/je_jahr.yaml", "bericht: je_jahr\nsicht: alles\nzeilen: [jahr]\nkennzahlen: [umsatz, miete]\nplan: {plan: [plan]}\n");
    f.write("p/berichte/je_quartal.yaml", "bericht: je_quartal\nsicht: alles\nzeilen: [quartal]\nfilter: {jahr: [2027]}\nkennzahlen: [umsatz]\nplan: {plan: [plan]}\n");
    f.write("p/merkmale/wochenmonat.yaml", "merkmal: wochenmonat\nzeit: {aus: tag, teil: monat}\n");
    f.write("p/merkmale/kalendermonat.yaml", "merkmal: kalendermonat\nzeit: {aus: wochenmonat, teil: kalendermonat}\n");
    f.write("p/berichte/vergleich.yaml", "bericht: vergleich\nsicht: umsatz_sicht\nzeilen: [kalendermonat]\nspalten: jahr\nkennzahlen: [umsatz]\n");
    f.ok(&["ausfuehren", "@p"]);
    let (p, _) = Project::read(&f.0.join("p")).unwrap();
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    enter(&p, &Entry { planning: "plan", version: "plan", key: vec![Some("Nord".into()), Some("202702".into())], seen: "", new: "7", user: "test" }, &Reach::All, &mut store).unwrap();
    drop(store);
    // The costs know only the year, and the plan only the month.
    assert_eq!(f.ok(&["bericht", "@p", "je_jahr"]), "\
jahr  umsatz  umsatz plan  miete
2026       5                   3
2027      31            7      4
Gesamt: umsatz 36, umsatz plan 7, miete 7
");
    assert_eq!(f.ok(&["bericht", "@p", "je_quartal"]), "\
quartal  umsatz  umsatz plan
20271        10            7
20272        21
Gesamt: umsatz 31, umsatz plan 7
");
    assert_eq!(f.ok(&["bericht", "@p", "vergleich"]), "\
kalendermonat  2026  2027
1 Januar               10
4 April                20
6 Juni                  1
12 Dezember       5
Gesamt: umsatz 36
");

    // A role can be limited by the year, in a planning too.
    f.write("p/rollen/neu.yaml", "rolle: neu\nberichte: [je_quartal]\nplanungen: [plan]\nwerte: {jahr: [2027]}\n");
    f.ok(&["pruefen", "@p"]);
    let (p, _) = Project::read(&f.0.join("p")).unwrap();
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let reach = rights_of(&p, &["neu".to_string()]).planning(&p, "plan");
    let m = mask(&p, "plan", "plan", &actual(&p, "plan", store.database()).unwrap(), &reach, store.database()).unwrap();
    assert!(!format!("{m:?}").contains("202612"), "{m:?}");
}

#[test]
fn numbers_of_materials_are_no_amounts() {
    let f = Folder::new("stock");
    f.write("material.csv", "Material;Bezeichnung;Gruppe\n10010;Blech;Metall\n10020;Schraube;Metall\n10030;Lack;Farbe\n");
    let out = f.ok(&["vorschlag", "@p", "@material.csv"]);
    assert!(out.contains("Ich halte sie für Nummern"), "{out}");
    assert!(f.read("p/tabellen/material.yaml").contains("schluessel: [material]"));
    assert!(f.read("p/merkmale/material.yaml").contains("text: material_bezeichnung"));
    f.write("zaehler.csv", "Zähler;Anlage\nA1;Presse\nA2;Presse\nB1;Ofen\nB2;Ofen\n");
    f.ok(&["vorschlag", "@p", "@zaehler.csv"]);
    assert!(!f.read("p/merkmale/zaehler.yaml").contains("text:"), "a machine is no name of a meter");
}

#[test]
fn wrong_times_are_reported() {
    let f = calendar();
    let wrong = |text: &str, says: &str| {
        f.write("p/merkmale/teil.yaml", format!("merkmal: teil\n{text}\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains("merkmale/teil.yaml") && e.contains(says), "{text}: {e}");
    };
    wrong("zeit: {aus: monatt, teil: jahr}", "meinst du 'monat'");
    wrong("zeit: {aus: monat, teil: woche}", "kalendermonat");
    wrong("zeit: {aus: monat}", "'teil' fehlt");
    wrong("zeit: {aus: monat, teil: monat}", "ein Monat folgt nur aus");
    wrong("zeit: {aus: region, teil: jahr}", "erlaubt: monate");
    wrong("zeit: {aus: jahr, teil: quartal}", "erlaubt: monate");
    wrong("typ: text\nzeit: {aus: monat, teil: jahr}", "ganzzahl");
    wrong("zeit: {aus: tag, teil: stunde}", "nur aus einem Zeitpunkt");
    wrong("zeit: {aus: monat, teil: wochentag}", "nur aus einem Datum");
    wrong("zeit: {aus: monat, teil: jahr, beginnt: 13}", "von 1 bis 12");
    wrong("zeit: {aus: tag, teil: monat, beginnt: 4}", "passt nur zu jahr");
    wrong("zeit: {aus: monat, teil: jahr, benannt_nach: ende}", "braucht 'beginnt'");
    f.write("p/merkmale/teil.yaml", "merkmal: teil\nzeit: {aus: monat, teil: jahr}\n");
    f.change("p/planungen/plan.yaml", "[region, monat]", "[region, jahr, monat]");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("können sich in einer Planung widersprechen"));
    f.change("p/planungen/plan.yaml", "[region, jahr, monat]", "[region, quartal]");
    f.ok(&["pruefen", "@p"]);
}

/// The sheets of a workbook as lines of cells, changed by `edit` and written again, as another program would.
fn edited(file: &[u8], edit: impl Fn(&str, &mut Vec<Vec<calamine::Data>>)) -> Vec<u8> {
    use calamine::{Data, Reader};
    let mut book: calamine::Xlsx<_> = calamine::open_workbook_from_rs(std::io::Cursor::new(file)).unwrap();
    let mut out = rust_xlsxwriter::Workbook::new();
    for name in book.sheet_names() {
        let mut rows: Vec<Vec<Data>> = book.worksheet_range(&name).unwrap().rows().map(<[Data]>::to_vec).collect();
        edit(&name, &mut rows);
        let sheet = out.add_worksheet();
        sheet.set_name(&name).unwrap();
        for (r, row) in rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let (r, c) = (r as u32, c as u16);
                match cell {
                    Data::Empty => {}
                    Data::Float(v) => drop(sheet.write_number(r, c, *v).unwrap()),
                    Data::String(s) if s.starts_with('=') => drop(sheet.write_formula(r, c, rust_xlsxwriter::Formula::new(s)).unwrap()),
                    other => drop(sheet.write_string(r, c, other.to_string()).unwrap()),
                }
            }
        }
    }
    out.save_to_buffer().unwrap()
}

/// The workbook with its formulas as programs write them that do not compute.
fn without_results(file: &[u8]) -> Vec<u8> {
    use std::io::{Cursor, Read, Write};
    let mut book = zip::ZipArchive::new(Cursor::new(file)).unwrap();
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for i in 0..book.len() {
        let mut part = book.by_index(i).unwrap();
        let mut text = String::new();
        part.read_to_string(&mut text).unwrap();
        out.start_file(part.name().unwrap(), zip::write::SimpleFileOptions::default()).unwrap();
        out.write_all(text.replace("</f><v>0</v>", "</f><v></v>").as_bytes()).unwrap();
    }
    out.finish().unwrap().into_inner()
}

/// Load a filled form as people do, who look at the changes first.
fn load_file(p: &Project, name: &str, file: &[u8], (ist, reach): (&jssdb_platform::Actual, &Reach), take: &[&str], store: &mut Store) -> Result<jssdb_platform::Done, Refused> {
    let seen = preview_file(p, (name, "plan"), file, ist, reach, store.database())?;
    let done = load(p, (name, "plan"), file, (&seen.print, take), ist, reach, "x", store)?;
    assert_eq!(done.entries.len(), seen.changes.iter().filter(|c| c.conflict.is_none() || take.contains(&c.place.as_str())).count());
    Ok(done)
}

#[test]
fn a_planning_form_goes_to_excel_and_back() {
    use calamine::Data;
    let f = with_roles();
    f.change("p/tabellen/a.yaml", "{menge: ganzzahl}", "{menge: \"dezimal(15,2)\"}");
    f.write("p/umrechnungen/a.sql", "SELECT produkt, region, monat, CAST(menge AS DECIMAL(15,2)) AS menge FROM a_roh");
    f.change("p/merkmale/produkt.yaml", "stammdaten: produkte", "bezeichnung: Produkt\nstammdaten: produkte\ntext: gruppe");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let one = |product: &str, month: &str, seen: &str, new: &str, store: &mut Store| {
        let key = vec![Some(product.into()), Some(month.into())];
        enter(&p, &Entry { planning: "plan", version: "plan", key, seen, new, user: "x" }, &Reach::All, store).map(drop)
    };
    one("A", "1", "", "0,10", &mut store).unwrap();
    one("B", "2", "", "1234,56", &mut store).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let file = |store: &Store, reach: &Reach| {
        let m = mask(&p, "plan", "plan", &ist, reach, store.database()).unwrap();
        save(&p, "plan", "plan", &m, &Locks::read("plan", &p.plannings["plan"], "plan", store.database())).unwrap()
    };
    let shown = |store: &Store| {
        let m = mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap();
        m.lines.iter().map(|(k, cells, _)| format!("{:?} {:?}", k[0], cells.iter().map(|c| c.plan).collect::<Vec<_>>())).collect::<Vec<_>>().join("/")
    };
    let read = |bytes: &[u8], reach: &Reach, store: &mut Store| load_file(&p, "plan", bytes, (&ist, reach), &[], store);
    let set = |rows: &mut Vec<Vec<Data>>, row: usize, column: usize, v: f64| rows[row][column] = Data::Float(v);

    // Produkt, its text, the months 1 and 2, and the sum.
    let first = file(&store, &Reach::All);
    edited(&first, |sheet, rows| if sheet == "Planung" {
        let line: Vec<_> = rows[1].iter().map(ToString::to_string).collect();
        assert_eq!((rows[0][1].to_string(), line.join("|")), ("Produkt (Text)".into(), "A|Obst|0.1||0.1".into()));
    });
    assert!(read(&first, &Reach::All, &mut store).unwrap().entries.is_empty(), "nothing was changed");
    // Lines and columns in another order, a new line, a new month, a result with too many places, and an emptied cell.
    let new = edited(&first, |sheet, rows| if sheet == "Planung" {
        set(rows, 1, 2, 0.1 * 3.0 + 0.004);
        rows[2][3] = Data::Empty;
        rows[0].push(Data::Float(3.0));
        rows[1].push(Data::Float(7.0));
        rows.push(vec![Data::String("Neu".into()), Data::Empty, Data::Float(5.0)]);
        rows[1..].reverse();
        rows.iter_mut().for_each(|r| r.swap(0, 2));
    });
    let done = read(&new, &Reach::All, &mut store).unwrap();
    assert_eq!(done.message, "Eingelesen, geänderte Werte: 4.");
    let after = r#"Utf8("A") [Some(30), None, Some(700)]/Utf8("B") [None, Some(0), None]/Utf8("C") [None, None, None]/Utf8("Neu") [Some(500), None, None]"#;
    assert_eq!(shown(&store), after);
    // The same file again changes nothing, though it was saved before these values.
    assert!(read(&new, &Reach::All, &mut store).unwrap().entries.is_empty());

    // Somebody else was faster with one value: it stays unless it is chosen.
    let second = file(&store, &Reach::All);
    one("A", "1", "0,30", "9", &mut store).unwrap();
    let both = edited(&second, |sheet, rows| if sheet == "Planung" { set(rows, 1, 2, 1.0); set(rows, 2, 2, 2.0); });
    let seen = |store: &Store| {
        let v = preview_file(&p, ("plan", "plan"), &both, &ist, &Reach::All, store.database()).unwrap();
        (v.changes.iter().map(|c| (c.place.clone(), c.before, c.after, c.fresh, c.conflict)).collect::<Vec<_>>(), v.print)
    };
    let (changes, print) = seen(&store);
    assert_eq!(changes, [("C2".into(), Some(900), 100, false, Some(30)), ("C3".into(), None, 200, false, None)]);
    let before = shown(&store);
    // Neither without having looked, nor if something has changed since.
    let apply = |print: &str, take: &[&str], store: &mut Store| load(&p, ("plan", "plan"), &both, (print, take), &ist, &Reach::All, "x", store);
    assert!(matches!(apply("", &["C2"], &mut store), Err(Refused::Changed(_))));
    one("A", "1", "9", "8", &mut store).unwrap();
    assert!(matches!(apply(&print, &["C2"], &mut store), Err(Refused::Changed(m)) if m.contains("noch einmal an")));
    one("A", "1", "8", "9", &mut store).unwrap();
    assert_eq!((shown(&store), seen(&store).1), (before.clone(), print.clone()));
    assert_eq!(apply(&print, &[], &mut store).unwrap().entries.len(), 1);
    assert_eq!(shown(&store), before.replace(r#"("B") [None"#, r#"("B") [Some(200)"#));
    let print = seen(&store).1;
    assert_eq!(apply(&print, &["C2", "Z99"], &mut store).unwrap().entries.len(), 1);
    assert!(shown(&store).starts_with(r#"Utf8("A") [Some(100)"#), "{}", shown(&store));
    // What they did not touch is no conflict.
    let other = edited(&second, |sheet, rows| if sheet == "Planung" { set(rows, 2, 3, 2.5); });
    assert_eq!(read(&other, &Reach::All, &mut store).unwrap().entries.len(), 1);

    // Rights and locks hold as in the form.
    let fruit = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    let third = file(&store, &Reach::All);
    edited(&file(&store, &fruit), |_, rows| assert!(!rows.iter().flatten().any(|c| *c == "B")));
    let two = edited(&third, |sheet, rows| if sheet == "Planung" { set(rows, 1, 2, 4.0); set(rows, 2, 2, 3.0); });
    let done = read(&two, &fruit, &mut store).unwrap();
    assert_eq!(done.message, "Eingelesen, geänderte Werte: 1. Werte außerhalb deiner Rechte sind geblieben.");
    // Nobody can find out a hidden value by guessing it.
    one("B", "2", "2,50", "77", &mut store).unwrap();
    let guess = |v: f64| {
        let file = edited(&third, |sheet, rows| if sheet == "Planung" { set(rows, 2, 3, v); });
        let seen = preview_file(&p, ("plan", "plan"), &file, &ist, &fruit, store.database()).unwrap();
        (seen.changes.len(), seen.notes, seen.print)
    };
    assert_eq!(guess(77.0), guess(78.0));
    assert!(guess(77.0).1.contains("außerhalb deiner Rechte"));
    lock("plan", &p.plannings["plan"], "plan", Some(&jssdb_types::Value::Int64(1)), true, "x", &mut store).unwrap();
    // Some programs write formulas without computing them. They must not count as 0.
    let formula = edited(&third, |s, rows| if s == "Planung" { rows[2][3] = Data::String("=1+1".into()) });
    let e = read(&without_results(&formula), &Reach::All, &mut store).unwrap_err();
    assert!(matches!(&e, Refused::Wrong(m) if m.contains("die Formel in D3 hat noch kein Ergebnis")), "{e:?}");
    let e = read(&edited(&third, |s, rows| if s == "Planung" { set(rows, 2, 2, 4.0) }), &Reach::All, &mut store).unwrap_err();
    assert_eq!(e, Refused::Wrong("hier ist die Planung gesperrt".into()));

    let text = |s: &str| Data::String(s.into());
    type Edit<'a> = &'a dyn Fn(&mut Vec<Vec<Data>>);
    let wrong: [(&str, Edit, &str); 7] = [
        ("Planung", &|r| r[2][3] = text("1.234"), "in D3 steht '1.234' statt einer Zahl"),
        ("Planung", &|r| r[0][0] = text("Artikel"), "in A1 steht 'Artikel', das ist kein Wert vom Typ ganzzahl"),
        ("Planung", &|r| r[0][3] = Data::Float(1.0), "die Spalte '1' steht doppelt"),
        ("Planung", &|r| r[2][0] = text("A"), "die Zeilen 2 und 3 haben dieselben Merkmale"),
        ("Planung", &|r| r[2][0] = Data::Empty, "in A3 fehlt ein Wert für 'produkt'"),
        ("Planung", &|r| r[1][2] = Data::Float(1e300), "die Zahl in C2 ist zu groß"),
        ("Stand", &|r| r[0][1] = text("forecast"), "die Datei gehört zur Planung 'plan', Version 'forecast'"),
    ];
    let before = shown(&store);
    for (of, change, message) in wrong {
        let bad = edited(&third, |sheet, rows| if sheet == of { change(rows) });
        let e = format!("{:?}", read(&bad, &Reach::All, &mut store).unwrap_err());
        assert!(e.contains(message), "{message}: {e}");
    }
    assert!(read(b"no workbook", &Reach::All, &mut store).is_err());
    assert_eq!(shown(&store), before);
}

#[test]
fn a_submitted_version_is_closed_until_somebody_decides() {
    let f = with_roles();
    f.change("p/planungen/plan.yaml", "versionen", "freigabe: vier_augen\nversionen");
    f.write("p/rollen/chef.yaml", "rolle: chef\nplanungen: [plan]\nfreigeben: ja\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let plan = &p.plannings["plan"];
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    // Whoever sees only some values can neither submit nor approve.
    let may = |role: &str| rights_of(&p, &[role.into()]).approve(&p, "plan");
    assert!(may("alles") && may("chef") && !may("obst") && !may("nord"));
    let who = |name, all, approves| Reviewer { name, all, approves };
    let (anna, chef, part) = (who("anna", true, false), who("chef", true, true), who("teil", false, false));
    let write = |store: &mut Store, version: &str| {
        let key = vec![Some("A".into()), Some("1".into())];
        enter(&p, &Entry { planning: "plan", version, key, seen: "", new: "0", user: "anna" }, &Reach::All, store).map(drop)
    };
    let mut go = |step, said: &str, who: &Reviewer| {
        take("plan", plan, "plan", step, said, who, &mut store)?;
        // Closed for everything that writes, drafts too.
        Ok::<_, String>((write(&mut store, "plan").is_err(), write(&mut store, "plan/anna").is_err()))
    };
    let mut refused = |step, said: &str, who: &Reviewer, why: &str| {
        let e = go(step, said, who).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    refused(Step::Approve, "", &chef, "nicht eingereicht");
    refused(Step::Submit, "", &part, "alle Werte");
    assert_eq!(go(Step::Submit, " fertig ", &anna), Ok((true, true)));
    let mut refused = |step, said: &str, who: &Reviewer, why: &str| {
        let e = go(step, said, who).unwrap_err();
        assert!(e.contains(why), "{e}");
    };
    refused(Step::Submit, "", &anna, "schon eingereicht");
    refused(Step::Approve, "", &anna, "keine Rechte");
    refused(Step::Approve, "", &who("anna", true, true), "jemand anderes");
    refused(Step::Withdraw, "", &chef, "nur, wer eingereicht hat");
    refused(Step::Return, " ", &chef, "schreib dazu");
    assert_eq!(go(Step::Return, "Bitte noch einmal", &chef), Ok((false, false)));
    assert_eq!(go(Step::Submit, "", &anna), Ok((true, true)));
    assert_eq!(go(Step::Withdraw, "", &anna), Ok((false, false)));
    assert_eq!(go(Step::Submit, "", &anna), Ok((true, true)));
    assert_eq!(go(Step::Approve, "", &chef), Ok((true, true)));
    // Only whoever approves can open it again.
    assert!(go(Step::Withdraw, "", &anna).is_err());
    assert_eq!(go(Step::Return, "Neue Preise", &chef), Ok((false, false)));
    drop(store);
    let rows = f.query("SELECT schritt, bemerkung, nutzer FROM plattform_freigaben ORDER BY zeit LIMIT 2");
    assert_eq!(rows, ["eingereicht|fertig|anna", "zurueckgegeben|Bitte noch einmal|chef"]);
    f.change("p/planungen/plan.yaml", "vier_augen", "drei_augen");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("Erlaubt sind: ja, vier_augen, nein"));
}

#[test]
fn comments_are_seen_by_those_who_see_the_value() {
    let f = with_roles();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let fruit = rights_of(&p, &["obst".into()]).planning(&p, "plan");
    let form = |reach: &Reach, store: &Store| mask(&p, "plan", "plan", &ist, reach, store.database()).unwrap();
    let (all, some) = (form(&Reach::All, &store), form(&fruit, &store));
    comment("plan", "plan", &[Some("A"), Some("1")], " \"Neu\" & <b> ", &all, "anna", &mut store).unwrap();
    comment("plan", "plan", &[Some("B"), Some("1")], "geheim", &all, "anna", &mut store).unwrap();
    for (key, said, why) in [(vec![Some("B"), Some("1")], "x", "nur einzelne Werte"), (vec![Some("A")], "x", "nur einzelne Werte"), (vec![Some("A"), Some("1")], " ", "leer")] {
        let e = comment("plan", "plan", &key, said, &some, "otto", &mut store).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
    assert!(comment("plan", "plan", &[Some("A"), Some("1")], &"ä".repeat(1001), &all, "anna", &mut store).is_err());
    let seen = |m, store: &Store| comments_in("plan", "plan", m, store.database()).into_iter().map(|c| c.what + &c.text).collect::<Vec<_>>();
    assert_eq!(seen(&all, &store), [r#"["A","1"]"Neu" & <b>"#, r#"["B","1"]geheim"#]);
    assert_eq!(seen(&some, &store), [r#"["A","1"]"Neu" & <b>"#]);
    assert!(comments_in("plan", "forecast", &all, store.database()).is_empty());
}

#[test]
fn reports_are_sorted_and_cut_to_the_largest() {
    let f = with_roles();
    f.change("p/berichte/summe.yaml", "zeilen: [monat]", "zeilen: [produkt]\naufriss: [region, monat, gruppe]\nberechnet: {halb: {formel: 100 / menge}, lauf: {kumuliert: menge}}");
    f.ok(&["ausfuehren", "@p"]);
    let sort = |by: &str, descending, most| Some(Some(jssdb_platform::Sort { by: by.into(), across: None, descending, most, line: 0 }));
    let show = |rows: &[&str], column: Option<&str>, sort| {
        let rows = Some(rows.iter().map(|r| r.to_string()).collect());
        chosen_report(&f, &Choice { rows, column: Some(column.map(String::from)), sort, ..Choice::default() }, &Reach::All)
    };
    let head = "produkt menge halb lauf";
    assert_eq!(show(&["produkt"], None, sort("menge", true, None)).unwrap(), format!("{head}/C 10.000 0,01 10.000/B 1.100 0,09 11.100/A 11 9,09 11.111"));
    // By a computed figure, and what is left out is computed for itself.
    assert_eq!(show(&["produkt"], None, sort("halb", true, Some(1))).unwrap(), format!("{head}/A 11 9,09 11/Übrige (2) 11.100 0,01 11.111"));
    assert_eq!(show(&["produkt"], None, sort("menge", false, Some(3))).unwrap(), format!("{head}/A 11 9,09 11/B 1.100 0,09 1.111/C 10.000 0,01 11.111"));
    // Groups by their own sums, then the lines within them.
    let head = "region produkt menge halb lauf";
    assert_eq!(show(&["region", "produkt"], None, sort("menge", true, None)).unwrap(),
        format!("{head}/Nord C 10.000 0,01 10.000/Nord B 100 1,00 10.100/Nord A 1 100,00 10.101/West B 1.000 0,10 1.000/West A 10 10,00 1.010"));
    assert_eq!(show(&["region", "produkt"], None, sort("menge", false, Some(1))).unwrap(),
        format!("{head}/West A 10 10,00 10/West B 1.000 0,10 1.010/Übrige (1) Summe 10.101 0,01 10.101"));
    // With columns the sum over them counts: A has 1 and 10, B 100 and 1.000.
    let lines = show(&["produkt"], Some("monat"), sort("menge", true, Some(1))).unwrap();
    assert!(lines.contains("/C 10.000 0,01 10.000 10.000/Übrige (2) 111 0,90 111 1.000 0,10 1.111"), "{lines}");
    // The sum of everything holds what is left out, too.
    f.change("p/berichte/summe.yaml", "kennzahlen", "zwischensummen: ja\nsortierung: {nach: menge, hoechstens: 1}\nkennzahlen");
    let lines = show(&["region", "produkt"], None, None).unwrap();
    assert!(lines.ends_with("/Nord Summe 10.101 0,01 10.101/Übrige (1) Summe 1.010 0,10 1.010/Summe 11.111 0,01 11.111"), "{lines}");
    // A missing figure is neither large nor small.
    assert!(show(&["gruppe"], None, sort("menge", true, Some(1))).unwrap().contains("/(leer) 10.000 "));
    for (by, message) in [("lauf", "laufende Summe"), ("umsatz", "nur nach: menge, halb")] {
        assert!(show(&["produkt"], None, sort(by, true, None)).unwrap_err().contains(message), "{message}");
    }
    for (from, to, message) in [("hoechstens: 1", "hoechstens: 0", "ganze Zahl von 1 bis 1000"), ("nach: menge", "nach: mange", "nur nach: menge, halb")] {
        f.change("p/berichte/summe.yaml", from, to);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{e}");
        f.change("p/berichte/summe.yaml", to, from);
    }
}

#[test]
fn an_excel_form_keeps_to_the_allowed_values() {
    use calamine::Data;
    let f = next_year();
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "p", store.database()).unwrap();
    let m = mask(&p, "p", "plan", &ist, &Reach::All, store.database()).unwrap();
    let file = save(&p, "p", "plan", &m, &Locks::read("p", &p.plannings["p"], "plan", store.database())).unwrap();
    // The value of a cell in the column of a month, in the line of X or a new one.
    let mut enter = |customer: &str, month: &str| {
        let file = edited(&file, |sheet, rows| if sheet == "Planung" {
            let column = rows[0].iter().position(|c| format!("{c}") == month).unwrap();
            let mut line = vec![Data::Empty; rows[0].len()];
            line[0] = Data::String(customer.into());
            line[column] = Data::Float(5.0);
            rows.retain(|r| r[0] != customer);
            rows.push(line);
        });
        load_file(&p, "p", &file, (&ist, &Reach::All), &[], &mut store).map(|d| d.entries.len())
    };
    // X is not in the master data, but in the actuals, so it can be planned.
    assert_eq!(enter("X", "202701"), Ok(1));
    assert_eq!(enter("Neu", "202702"), Ok(1));
    assert_eq!(enter("Neuu", "202701"), Err(Refused::Wrong("kunde: 'Neuu' steht nicht in den Stammdaten 'kunden', meinst du 'Neu'?".into())));
    assert!(matches!(enter("A", "202612"), Err(Refused::Wrong(m)) if m.contains("außerhalb")));
}

/// Stocks by day: they must not be summed over days, but over places.
fn stocks(rows: &str) -> Folder {
    let f = Folder::new("totals");
    f.write("p/daten/lager.csv", format!("tag,ort,ware,bestand,grad\n{rows}"));
    f.write("p/tabellen/lager_roh.yaml", "tabelle: lager_roh\nart: rohdaten\ndatei: daten/lager.csv\nfelder:\n  tag: datum\n  ort: text\n  ware: text\n  bestand: ganzzahl\n  grad: \"dezimal(9,1)\"\n");
    f.write("p/tabellen/lager.yaml", "tabelle: lager\nart: bewegungen\nmerkmale: [tag, ort, ware]\nkennzahlen:
  menge: ganzzahl
  bestand: {typ: ganzzahl, zusammenfassen: {letzter: tag}}
  spitze: {typ: ganzzahl, zusammenfassen: {maximum: tag}}
  mittel: {typ: ganzzahl, zusammenfassen: {durchschnitt: tag}}
  kleinster: {typ: ganzzahl, zusammenfassen: minimum}
  grad: {typ: \"dezimal(9,1)\", zusammenfassen: durchschnitt}
  orte: {typ: ganzzahl, zusammenfassen: {verschiedene: ort}}
aus: umrechnungen/lager.sql\n");
    f.write("p/umrechnungen/lager.sql", "SELECT tag, ort, ware, bestand AS menge, bestand, bestand AS spitze, bestand AS mittel, bestand AS kleinster, grad, bestand AS orte FROM lager_roh");
    f.write("p/merkmale/tag.yaml", "merkmal: tag\ntyp: datum\n");
    f.write("p/merkmale/monat.yaml", "merkmal: monat\nzeit: {aus: tag, teil: monat}\n");
    f.write("p/merkmale/ort.yaml", "merkmal: ort\ntyp: text\n");
    f.write("p/merkmale/ware.yaml", "merkmal: ware\ntyp: text\n");
    f.write("p/hierarchien/baum.yaml", "hierarchie: baum\nmerkmal: ware\nbaum: {Alles: {Obst: [A, B], Rest: [C]}}\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [lager]\n");
    f
}

#[test]
fn stocks_and_temperatures_are_not_summed() {
    let f = stocks("2027-01-01,N,A,10,20.0\n2027-01-01,S,A,5,10.0\n2027-01-02,N,A,20,21.0\n2027-01-02,S,A,,\n2027-01-02,N,B,7,0.5\n2027-02-01,S,B,1,1.0\n");
    let report = |more: &str| {
        f.write("p/berichte/b.yaml", format!("bericht: b\nsicht: s\n{more}\n"));
        f.ok(&["ausfuehren", "@p"]);
        f.grid("b")
    };
    let all = "kennzahlen: [menge, bestand, spitze, mittel, kleinster, grad]";
    assert_eq!(report(&format!("zeilen: [monat, ort]\nzwischensummen: ja\n{all}")), "\
monat   ort    menge  bestand  spitze  mittel  kleinster   grad
202701  N         37       27      27   18,50          7  13,83
202701  S          5        5       5    5,00          5  10,00
202701  Summe     42       27      27   21,00          5  12,88
202702  S          1        1       1    1,00          1   1,00
202702  Summe      1        1       1    1,00          1   1,00
Summe             43        1      27   14,33          1  10,50
");
    // A formula uses the totals of its line. Nodes and what is left out go back to the rows too.
    assert_eq!(report("zeilen: [baum]\nkennzahlen: [bestand, spitze]\nberechnet:\n  anteil: {formel: 100 * bestand / spitze, nachkommastellen: 0}"), "\
baum    bestand  spitze  anteil
Alles         1      27       4
  Obst        1      27       4
    A        20      20     100
    B         1       7      14
");
    assert_eq!(report("zeilen: [tag]\nkennzahlen: [spitze, mittel]\nsortierung: {nach: spitze, hoechstens: 1}\nzwischensummen: ja"), "\
tag         spitze  mittel
2027-01-02      27   27,00
Übrige (2)      15    8,00
Summe           27   14,33
");
    // Nothing to count among rows that are there is 0, so a rate of it is 0 too. Without rows nobody knows.
    let sql = "p/umrechnungen/lager.sql";
    let counted = f.read(sql);
    f.change(sql, "bestand AS orte", "CASE WHEN ort = 'N' THEN 1 END AS orte");
    assert_eq!(report("zeilen: [ware]\nspalten: monat\nkennzahlen: [menge, orte]\nberechnet:\n  quote: {formel: 100 * orte / menge, nachkommastellen: 1}"), "\
ware  202701 menge  202701 orte  202701 quote  202702 menge  202702 orte  202702 quote
A               35            1           2,9
B                7            1          14,3             1            0           0,0
");
    assert_eq!(report("zeilen: [ort]\nkennzahlen: [menge, orte]\nsortierung: {nach: orte, richtung: aufsteigend}"), "\
ort  menge  orte
S        6     0
N       37     1
");
    f.write(sql, counted);
    let wrong = |file: &str, from: &str, to: &str, says: &str| {
        let old = f.read(file);
        f.change(file, from, to);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(says), "{to}: {e}");
        f.write(file, old);
    };
    wrong("p/tabellen/lager.yaml", "{letzter: tag}", "letzter", "'letzter' braucht ein Merkmal");
    wrong("p/tabellen/lager.yaml", "{letzter: tag}", "{letzter: tagg}", "meinst du 'tag'");
    wrong("p/tabellen/lager.yaml", "{letzter: tag}", "{summe: tag}", "nennt kein Merkmal");
    wrong("p/tabellen/lager.yaml", "{verschiedene: ort}", "verschiedene", "braucht das Merkmal, dessen Werte");
    wrong("p/tabellen/lager.yaml", "orte: {typ: ganzzahl", "orte: {typ: \"dezimal(9,2)\"", "braucht 'typ: ganzzahl'");
    wrong("p/tabellen/lager.yaml", "{letzter: tag}", "median", "Erlaubt sind: summe");
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [tag]\nkennzahlen: [bestand]\nberechnet: {lauf: {kumuliert: bestand}}\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("nicht aufsummieren"));
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [tag]\nkennzahlen: [bestand]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [ort, tag]\nkennzahl: bestand\nversionen: [plan]\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("lässt sich nicht planen"));
}

/// Rows with different units: a sum over several of them would mean nothing.
#[test]
fn different_units_are_not_summed() {
    let f = Folder::new("units");
    f.write("p/daten/v.csv", "monat,zaehler,einheit,menge\n202701,A,kWh,10\n202701,B,m3,5\n202702,A,kWh,20\n202702,B,m3,\n202702,C,,7\n202703,A,kWh,1\n");
    f.write("p/tabellen/v_roh.yaml", "tabelle: v_roh\nart: rohdaten\ndatei: daten/v.csv\nfelder:\n  monat: ganzzahl\n  zaehler: text\n  einheit: text\n  menge: ganzzahl\n");
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bewegungen\nmerkmale: [monat, zaehler, einheit]\nkennzahlen:
  menge: {typ: ganzzahl, einheit: {merkmal: einheit}}
  spitze: {typ: ganzzahl, einheit: {merkmal: einheit}, zusammenfassen: maximum}
  zahl: ganzzahl\naus: umrechnungen/v.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT monat, zaehler, einheit, menge, menge AS spitze, menge AS zahl FROM v_roh");
    f.write("p/merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n");
    f.write("p/merkmale/zaehler.yaml", "merkmal: zaehler\ntyp: text\n");
    f.write("p/merkmale/einheit.yaml", "merkmal: einheit\ntyp: text\n");
    f.write("p/hierarchien/baum.yaml", "hierarchie: baum\nmerkmal: zaehler\nbaum: {Alles: {Strom: [A], Rest: [B, C]}}\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    let report = |more: &str| {
        f.write("p/berichte/b.yaml", format!("bericht: b\nsicht: s\n{more}\n"));
        f.ok(&["ausfuehren", "@p"]);
        f.grid("b")
    };
    // An unknown unit is different from every other one. A row without a value does not count.
    assert_eq!(report("zeilen: [monat]\nkennzahlen: [menge, spitze, zahl]\nberechnet: {doppelt: {formel: 2 * menge, nachkommastellen: 0}}"), "\
monat   menge  spitze  zahl  doppelt
202701      *       *    15
202702      *       *    27
202703  1 kWh   1 kWh     1        2
");
    assert!(f.ok(&["bericht", "@p", "b"]).ends_with("\nGesamt: menge *, spitze *, zahl 43\n"));
    assert_eq!(report("zeilen: [zaehler]\nspalten: monat\nkennzahlen: [menge]\nzwischensummen: ja"), "\
zaehler  202701            202702  202703
A        10 kWh            20 kWh   1 kWh
B          5 m3
C                7 (ohne Einheit)
Summe         *                 *   1 kWh
");
    assert_eq!(report("zeilen: [baum]\nkennzahlen: [menge]"), "\
baum                menge
Alles                   *
  Strom            31 kWh
    A              31 kWh
  Rest                  *
    B                5 m3
    C    7 (ohne Einheit)
");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [monat, zaehler]\nkennzahl: menge\nversionen: [plan]\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("planungen/plan.yaml:4: die Einheit von 'menge' steht in 'einheit'. Nimm 'einheit' in 'merkmale' auf"));
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [monat, zaehler, einheit]\nkennzahl: spitze\nversionen: [plan]\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("lässt sich nicht planen"));
    fs::remove_file(f.0.join("p/planungen/plan.yaml")).unwrap();
    f.change("p/tabellen/v.yaml", "menge: {typ: ganzzahl, einheit: {merkmal: einheit}}", "menge: {typ: ganzzahl, einheit: {merkmal: einheitt}}");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("das 'menge' braucht, meinst du 'einheit'"), "{e}");
}

/// The unit comes from master data, as that of a material does.
#[test]
fn plans_have_the_units_of_what_they_plan() {
    let f = Folder::new("plan_units");
    f.write("p/daten/v.csv", "monat,ware,menge\n1,Mehl,10\n1,Milch,5\n1,Eier,12\n2,Mehl,20\n2,Milch,6\n");
    f.write("p/daten/w.csv", "ware,mass\nMehl,kg\nZucker,kg\nMilch,l\n");
    f.write("p/tabellen/v_roh.yaml", "tabelle: v_roh\nart: rohdaten\ndatei: daten/v.csv\nfelder: {monat: ganzzahl, ware: text, menge: ganzzahl}\n");
    f.write("p/tabellen/w_roh.yaml", "tabelle: w_roh\nart: rohdaten\ndatei: daten/w.csv\nfelder: {ware: text, mass: text}\n");
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bewegungen\nmerkmale: [monat, ware]\nkennzahlen:\n  menge: {typ: ganzzahl, einheit: {merkmal: mass}}\naus: umrechnungen/v.sql\n");
    f.write("p/tabellen/waren.yaml", "tabelle: waren\nart: bestand\nschluessel: [ware]\nfelder: [mass]\naus: umrechnungen/w.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT monat, ware, menge FROM v_roh");
    f.write("p/umrechnungen/w.sql", "SELECT ware, mass FROM w_roh");
    f.write("p/merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\n");
    f.write("p/merkmale/ware.yaml", "merkmal: ware\ntyp: text\nstammdaten: waren\n");
    f.write("p/merkmale/mass.yaml", "merkmal: mass\ntyp: text\n");
    f.write("p/hierarchien/baum.yaml", "hierarchie: baum\nmerkmal: ware\nbaum: {Trocken: [Mehl, Zucker], Kalt: [Milch, Eier]}\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [ware, monat]\nkennzahl: menge\nversionen: [plan]\nhierarchie: baum\n");
    f.ok(&["ausfuehren", "@p"]);
    {
        let (p, mut store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        let ist = actual(&p, "plan", store.database()).unwrap();
        let shown = |c: &Cell, m: &Mask| match c.unit {
            CellUnit::Same => "-".to_string(),
            CellUnit::One(i) => format!("{}/{} {}", c.actual.unwrap_or(0), c.plan.unwrap_or(0), m.units[i]),
            CellUnit::Several => "*".into(),
        };
        let form = |store: &Store| {
            let m = mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap();
            let lines: Vec<_> = m.lines.iter().map(|l| shown(&l.2, &m)).collect();
            let nodes: Vec<_> = m.hierarchy.as_ref().unwrap().1.iter().filter_map(|p| if let Place::Node(n) = p { Some(format!("{} {}", n.name, shown(&n.total, &m))) } else { None }).collect();
            (lines.join(", "), nodes.join(", "), shown(&m.totals.1, &m), m.lines.iter().map(|l| shown(&l.1[1], &m)).collect::<Vec<_>>().join(", "))
        };
        // Nobody knows the unit of eggs, which are cold like milk. A field without a value has its unit, too.
        assert_eq!(form(&store), ("12/0 (ohne Einheit), 30/0 kg, 11/0 l".into(), "Trocken 30/0 kg, Kalt *".into(), "*".into(), "0/0 (ohne Einheit), 20/0 kg, 6/0 l".into()));
        let one = |store: &mut Store, ware: &str, monat: &str, new: &str| enter(&p, &Entry { planning: "plan", ..entry([ware, monat], "0", new) }, &Reach::All, store).unwrap();
        one(&mut store, "Mehl", "1", "15");
        one(&mut store, "Zucker", "2", "4");
        one(&mut store, "Milch", "1", "7");
        // Something of another unit that was taken back does not count.
        one(&mut store, "Eier", "2", "9");
        enter(&p, &Entry { planning: "plan", ..entry(["Eier", "2"], "9", "0") }, &Reach::All, &mut store).unwrap();
        assert_eq!(form(&store).1, "Trocken 30/19 kg, Kalt *");
        let sum = |store: &mut Store, key: [Option<&str>; 2], all: [bool; 2], seen: &str, new: &str| {
            let e = Entry { planning: "plan", version: "plan", key: key.iter().map(|k| k.map(String::from)).collect(), seen, new, user: "x" };
            spread(&p, &e, &all, &ist, &Reach::All, store)
        };
        for (key, all) in [([None, Some("1")], [true, false]), ([None, None], [true, true]), ([Some("Kalt"), None], [true, true])] {
            assert!(matches!(sum(&mut store, key, all, "0", "50"), Err(Refused::Wrong(m)) if m.contains("verschiedene Einheiten")), "{key:?}");
        }
        assert!(sum(&mut store, [Some("Trocken"), None], [true, true], "19", "38").unwrap().message.contains("Geänderte Werte: 2."));
        let book = save(&p, "plan", "plan", &mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap(), &Locks::read("plan", &p.plannings["plan"], "plan", store.database())).unwrap();
        assert!(load_file(&p, "plan", &book, (&ist, &Reach::All), &[], &mut store).unwrap().entries.is_empty());
    }
    let report = |more: &str| {
        f.write("p/berichte/b.yaml", format!("bericht: b\nsicht: s\nkennzahlen: [menge]\nplan: {{plan: [plan]}}\nabweichung: ja\n{more}\n"));
        f.ok(&["bericht", "@p", "b"]).split_inclusive('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") + "\n").collect::<String>()
    };
    assert_eq!(report("zeilen: [ware]\nzwischensummen: ja\nberechnet: {anteil: {formel: 100 * menge / menge.plan, nachkommastellen: 0}}"), "\
ware menge menge plan menge Abweichung zu plan anteil
Eier 12 (ohne Einheit) 0 12 (ohne Einheit)
Mehl 30 kg 30 kg 0 kg 100
Milch 11 l 7 l 4 l 157
Zucker 8 kg -8 kg
Summe * * *
");
    // The same, put together from single lines instead of by the database.
    assert_eq!(report("zeilen: [mass, ware]\nzwischensummen: ja\nsortierung: {nach: menge plan}"), "\
mass ware menge menge plan menge Abweichung zu plan
kg Mehl 30 kg 30 kg 0 kg
kg Zucker 8 kg -8 kg
kg Summe 30 kg 38 kg -8 kg
l Milch 11 l 7 l 4 l
l Summe 11 l 7 l 4 l
(leer) Eier 12 (ohne Einheit) 0 12 (ohne Einheit)
(leer) Summe 12 (ohne Einheit) 0 12 (ohne Einheit)
Summe * * *
");
    assert_eq!(report("zeilen: [baum]\nspalten: monat"), "\
baum 1 menge 1 menge plan 1 menge Abweichung zu plan 2 menge 2 menge plan 2 menge Abweichung zu plan
Trocken 10 kg 30 kg -20 kg 20 kg 8 kg 12 kg
Mehl 10 kg 30 kg -20 kg 20 kg 20 kg
Zucker 8 kg -8 kg
Kalt * 7 l * 6 l 0 6 l
Milch 5 l 7 l -2 l 6 l 6 l
Eier 12 (ohne Einheit) 12 (ohne Einheit) 0 0
Gesamt: menge *, menge plan *, menge Abweichung zu plan *
");
}

#[test]
fn units_are_converted_with_a_table_of_rates() {
    let f = Folder::new("rates");
    f.write("p/daten/v.csv", "monat,ware,waehrung,umsatz,mass,menge\n1,Mehl,EUR,10.00,St,4\n1,Eier,USD,10.05,St,50\n1,Mehl,USD,10.05,kg,3\n2,Mehl,USD,10.00,St,1\n3,Mehl,USD,1.00,St,1\n2,Eier,JPY,500.00,St,100\n");
    f.write("p/daten/k.csv", "von,nach,ab,kurs\nUSD,EUR,1,0.9\nUSD,EUR,2,0.8\nEUR,USD,1,1.1\n");
    f.write("p/daten/g.csv", "ware,von,nach,faktor\nMehl,St,kg,2\nEier,St,kg,0.06\n");
    let raw = |name: &str, fields: &str| f.write(&format!("p/tabellen/{name}_roh.yaml"), format!("tabelle: {name}_roh\nart: rohdaten\ndatei: daten/{name}.csv\nfelder: {{{fields}}}\n"));
    raw("v", "monat: ganzzahl, ware: text, waehrung: text, umsatz: \"dezimal(15,2)\", mass: text, menge: ganzzahl");
    raw("k", "von: text, nach: text, ab: ganzzahl, kurs: \"dezimal(12,4)\"");
    raw("g", "ware: text, von: text, nach: text, faktor: \"dezimal(12,4)\"");
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bewegungen\nmerkmale: [monat, ware, waehrung, mass]\nkennzahlen:\n  umsatz: {typ: \"dezimal(15,2)\", einheit: {merkmal: waehrung}}\n  menge: {typ: ganzzahl, einheit: {merkmal: mass}}\naus: umrechnungen/v.sql\n");
    f.write("p/tabellen/k.yaml", "tabelle: k\nart: bestand\nschluessel: [von, nach, ab]\nkennzahlen: {kurs: \"dezimal(12,4)\"}\naus: umrechnungen/k.sql\n");
    f.write("p/tabellen/g.yaml", "tabelle: g\nart: bestand\nschluessel: [ware, von, nach]\nkennzahlen: {faktor: \"dezimal(12,4)\"}\naus: umrechnungen/g.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT monat, ware, waehrung, mass, umsatz, menge FROM v_roh");
    f.write("p/umrechnungen/k.sql", "SELECT von, nach, ab, kurs FROM k_roh");
    f.write("p/umrechnungen/g.sql", "SELECT ware, von, nach, faktor FROM g_roh");
    for (n, ty) in [("monat", "ganzzahl"), ("ab", "ganzzahl"), ("ware", "text"), ("waehrung", "text"), ("mass", "text"), ("von", "text"), ("nach", "text")] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n"));
    }
    f.write("p/kurse/geld.yaml", "kurse: geld\nmerkmal: waehrung\ntabelle: k\nvon: von\nnach: nach\nfaktor: kurs\nab: ab\n");
    f.write("p/kurse/gewicht.yaml", "kurse: gewicht\nmerkmal: mass\ntabelle: g\nvon: von\nnach: nach\nfaktor: faktor\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [waehrung, monat]\nkennzahl: umsatz\nversionen: [plan]\n");
    let report = |more: &str| {
        f.write("p/berichte/summe.yaml", format!("bericht: summe\nsicht: s\n{more}\n"));
        f.ok(&["bericht", "@p", "summe"]).split_inclusive('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") + "\n").collect::<String>()
    };
    f.ok(&["ausfuehren", "@p"]);
    {
        let (p, mut store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        for (seen, new, monat) in [("0", "0,01", "2"), ("0,01", "0,02", "2"), ("0,02", "100", "2"), ("0", "5", "3")] {
            enter(&p, &Entry { planning: "plan", ..entry(["USD", monat], seen, new) }, &Reach::All, &mut store).unwrap();
        }
    }
    const TO: &str = "umrechnung: {kurse: geld, in: [EUR, USD], zum: monat}";
    // Each row is rounded: 10.05 at 0.9 is 9.05. The last rate goes on. Without a rate the value stays what it is.
    assert_eq!(report(&format!("zeilen: [waehrung, monat]\nkennzahlen: [umsatz, menge]\nzwischensummen: ja\n{TO}")), "\
waehrung monat umsatz menge
EUR 1 10,00 EUR 4 St
EUR Summe 10,00 EUR 4 St
JPY 2 500,00 JPY 100 St
JPY Summe 500,00 JPY 100 St
USD 1 18,10 EUR *
USD 2 8,00 EUR 1 St
USD 3 0,80 EUR 1 St
USD Summe 26,90 EUR *
Summe * *
");
    // The same sums in another layout, put together from lines, with what is planned: 100 at 0.8 and 5 at 0.8.
    assert_eq!(report(&format!("zeilen: [monat]\nkennzahlen: [umsatz]\nzwischensummen: ja\nfilter: {{waehrung: [EUR, USD]}}\nplan: {{plan: [plan]}}\nabweichung: ja\nsortierung: umsatz\nberechnet: {{doppelt: {{formel: 2 * umsatz}}}}\n{TO}")), "\
monat umsatz umsatz plan umsatz Abweichung zu plan doppelt
1 28,10 EUR 28,10 EUR 56,20
2 8,00 EUR 80,00 EUR -72,00 EUR 16,00
3 0,80 EUR 4,00 EUR -3,20 EUR 1,60
Summe 36,90 EUR 84,00 EUR -47,10 EUR 73,80
");
    // A budget has rates of its own, which stand beside others in a table and hold for all months.
    f.write("p/daten/b.csv", "von,nach,art,kurs\nUSD,EUR,B,0.5\nUSD,EUR,X,9\n");
    raw("b", "von: text, nach: text, art: text, kurs: \"dezimal(12,4)\"");
    f.write("p/tabellen/b.yaml", "tabelle: b\nart: bestand\nschluessel: [von, nach, art]\nkennzahlen: {kurs: \"dezimal(12,4)\"}\naus: umrechnungen/b.sql\n");
    f.write("p/umrechnungen/b.sql", "SELECT von, nach, art, kurs FROM b_roh");
    f.write("p/merkmale/art.yaml", "merkmal: art\ntyp: text\n");
    f.write("p/kurse/budget.yaml", "kurse: budget\nmerkmal: waehrung\ntabelle: b\nvon: von\nnach: nach\nfaktor: kurs\nfilter: {art: B}\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(report("zeilen: [monat]\nkennzahlen: [umsatz]\nfilter: {waehrung: [EUR, USD]}\nplan: {plan: [plan]}\numrechnung: {kurse: geld, in: [EUR], zum: monat, plankurse: budget}"), "\
monat umsatz umsatz plan
1 28,10 EUR
2 8,00 EUR 50,00 EUR
3 0,80 EUR 2,50 EUR
Gesamt: umsatz 36,90 EUR, umsatz plan 52,50 EUR
");
    // A factor for each article. What is in kg already stays.
    assert_eq!(report("zeilen: [ware]\nkennzahlen: [menge]\nzwischensummen: ja\numrechnung: {kurse: gewicht, in: kg}"), "\
ware menge
Eier 9 kg
Mehl 15 kg
Summe 24 kg
");
    report(&format!("zeilen: [monat]\nkennzahlen: [umsatz]\n{TO}"));
    let sum = |unit: Option<&str>| {
        let choice = Choice { filters: vec![("waehrung".into(), Limit::Values(vec![("EUR".into(), 0)]))], unit: unit.map(String::from), ..Choice::default() };
        chosen_report(&f, &choice, &Reach::All)
    };
    f.change("p/berichte/summe.yaml", "kennzahlen", "aufriss: [waehrung]\nkennzahlen");
    assert!(sum(None).unwrap().contains("10,00 EUR") && sum(Some("USD")).unwrap().contains("11,00 USD") && sum(Some("")).unwrap().contains("10,00 EUR"));
    assert!(sum(Some("JPY")).unwrap_err().contains("lässt sich dieser Bericht nicht umrechnen"));

    let wrong = |file: &str, from: &str, to: &str, says: &str| {
        let old = f.read(file);
        f.change(file, from, to);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(says), "{to}: {e}");
        f.write(file, old);
    };
    wrong("p/berichte/summe.yaml", "kurse: geld", "kurse: gelt", "berichte/summe.yaml:6: die Kurse 'gelt' gibt es nicht, meinst du 'geld'");
    wrong("p/berichte/summe.yaml", ", zum: monat", "", "die Kurse gelten ab 'ab'. Nenne mit 'zum'");
    wrong("p/berichte/summe.yaml", "zum: monat", "zum: ware", "braucht denselben Typ wie 'ab'");
    wrong("p/berichte/summe.yaml", TO, "umrechnung: {kurse: geld, in: EUR, zum: monat, plankurse: gewicht}\nplan: {plan: [plan]}", "'gewicht' rechnet 'mass' um, 'geld' aber 'waehrung'");
    wrong("p/berichte/summe.yaml", TO, "umrechnung: {kurse: geld, in: EUR, zum: monat, plankurse: budget}", "'plankurse' braucht 'plan'");
    wrong("p/kurse/budget.yaml", "{art: B}", "{art: [B, X]}", "genau einen Wert");
    wrong("p/berichte/summe.yaml", TO, "umrechnung: EUR", "'umrechnung' muss so aussehen");
    wrong("p/berichte/summe.yaml", TO, "umrechnung: {kurse: gewicht, in: kg}\nplan: {plan: [paln]}", "hat keine Version");
    wrong("p/kurse/geld.yaml", "faktor: kurs", "faktor: kurz", "kurse/geld.yaml:6: eine Dezimalzahl oder ganze Zahl 'kurz' gibt es dort nicht, meinst du 'kurs'");
    wrong("p/kurse/geld.yaml", "ab: ab", "ab: monat", "im Schlüssel der Tabelle das Merkmal 'monat'");
    wrong("p/tabellen/v.yaml", "umsatz: {typ: \"dezimal(15,2)\", einheit: {merkmal: waehrung}}", "umsatz: {typ: \"dezimal(15,2)\"}", "keine Kennzahl der Sicht hat ihre Einheit in 'waehrung'");
}

/// A planning for some rows only, chosen by what the master data say.
#[test]
fn a_planning_is_about_what_its_filter_lets_through() {
    let f = with_roles();
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [produkt, region, monat]\nkennzahl: menge\nversionen: [plan, zwei]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [produkt]\nkennzahlen: [menge]\nplan: {plan: [plan]}\n");
    f.write("p/funktionen/alles.yaml", "funktion: alles\nplanung: plan\naus: funktionen/alles.sql\n");
    f.write("p/funktionen/alles.sql", "SELECT produkt, region, monat, menge * 2 AS menge FROM a");
    f.ok(&["ausfuehren", "@p"]);
    let project = || Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let put = |p: &Project, store: &mut Store, key: [&str; 3], seen, new| {
        let e = Entry { planning: "plan", version: "plan", key: key.map(|k| Some(k.to_string())).to_vec(), seen, new, user: "ich" };
        enter(p, &e, &Reach::All, store).map(|d| d.message)
    };
    let p = project();
    for (key, new) in [(["A", "Nord", "1"], "5"), (["B", "Nord", "1"], "70"), (["A", "West", "1"], "9")] {
        put(&p, &mut store, key, "0", new).unwrap();
    }
    f.change("p/planungen/plan.yaml", "versionen", "filter: {gruppe: [Obst], region: {von: Nord, bis: Nz}}\nversionen");
    let p = project();
    let shown = |p: &Project, version: &str, store: &Store| {
        let db = store.database();
        let m = mask(p, "plan", version, &actual(p, "plan", db).unwrap(), &Reach::All, db).unwrap();
        (m.lines.iter().map(|l| format!("{:?}", l.0)).collect::<String>(), m.totals.1.actual, m.totals.1.plan)
    };
    // Only A in the north is left, also of what is there already.
    let (lines, ist, plan) = shown(&p, "plan", &store);
    assert!(lines.contains("\"A\"") && !lines.contains("West") && !lines.contains("\"B\""), "{lines}");
    assert_eq!((ist, plan), (Some(1), Some(5)));
    let e = put(&p, &mut store, ["B", "Nord", "1"], "70", "80").unwrap_err();
    assert_eq!(e, Refused::Wrong("diese Werte gehören nicht zu der Planung, sie ist auf andere begrenzt".into()));
    put(&p, &mut store, ["A", "Nord", "2"], "0", "3").unwrap();
    // The other rows of the view still stand beside what is planned.
    let text = report(&p, "summe", &Reach::All, store.database()).unwrap().to_text();
    let line = |of: &str| text.lines().find(|l| l.starts_with(of)).unwrap().split_whitespace().skip(1).collect::<Vec<_>>().join(" ");
    assert_eq!((line("A"), line("B")), ("11 8".into(), "1.100".into()), "{text}");
    // A sum goes only to what belongs to it, and a function writes nothing else.
    let e = Entry { planning: "plan", version: "plan", key: vec![None, None, None], seen: "8", new: "16", user: "ich" };
    let now = actual(&p, "plan", store.database()).unwrap();
    assert_eq!(spread(&p, &e, &[true, true, true], &now, &Reach::All, &mut store).unwrap().entries.len(), 2);
    let call = Call { function: "alles", version: "plan", inputs: &[], user: "ich" };
    let done = run_function(&p, &call, &now, &Reach::All, &mut store).unwrap();
    assert!(done.message.contains("geänderte Werte: 1.") && done.message.contains("Nicht Teil dieser Planung und deshalb ausgelassen: 4."), "{}", done.message);
    assert_eq!(jssdb_platform::copy_actual(&p, "plan", "zwei", "ich", &mut store).unwrap().entries.len(), 1);
    // Nothing was deleted.
    f.change("p/planungen/plan.yaml", "filter: {gruppe: [Obst], region: {von: Nord, bis: Nz}}\n", "");
    assert_eq!(shown(&project(), "plan", &store).2, Some(2 + 6 + 70 + 9));

    for (filter, says) in [
        ("{gruppen: [Obst]}", "planungen/plan.yaml:4: in dieser Planung das Merkmal 'gruppen' gibt es dort nicht, meinst du 'gruppe'"),
        ("{monat: [1]}", "'monat' steht in den Spalten. Die begrenzt 'zeigen'"),
        ("{region: {}}", "braucht 'von' oder 'bis'"),
    ] {
        f.write("p/planungen/plan.yaml", format!("planung: plan\nbasis: s\nmerkmale: [produkt, region, monat]\nfilter: {filter}\nkennzahl: menge\nversionen: [plan, zwei]\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(says), "{e}");
    }
}

/// Without `zum` the rate of the day that is shown counts, in a course that of each of its days.
#[test]
fn rates_follow_the_day() {
    let f = Folder::new("rate_days");
    f.write("p/daten/v.csv", "konto,waehrung,saldo\n1,USD,100.00\n2,EUR,10.00\n");
    f.write("p/daten/k.csv", "von,nach,ab,kurs\nUSD,EUR,2026-01-01,0.9\nUSD,EUR,2026-06-15,0.8\n");
    for (name, fields) in [("v", "konto: ganzzahl, waehrung: text, saldo: \"dezimal(15,2)\""), ("k", "von: text, nach: text, ab: datum, kurs: \"dezimal(12,4)\"")] {
        f.write(&format!("p/tabellen/{name}_roh.yaml"), format!("tabelle: {name}_roh\nart: rohdaten\ndatei: daten/{name}.csv\nfelder: {{{fields}}}\n"));
    }
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bestand\nschluessel: [konto]\nfelder: [waehrung]\nkennzahlen:\n  saldo: {typ: \"dezimal(15,2)\", einheit: {merkmal: waehrung}}\naus: umrechnungen/v.sql\n");
    f.write("p/tabellen/k.yaml", "tabelle: k\nart: bestand\nschluessel: [von, nach, ab]\nkennzahlen: {kurs: \"dezimal(12,4)\"}\naus: umrechnungen/k.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT konto, waehrung, saldo FROM v_roh");
    f.write("p/umrechnungen/k.sql", "SELECT von, nach, ab, kurs FROM k_roh");
    for (n, ty) in [("konto", "ganzzahl"), ("ab", "datum"), ("waehrung", "text"), ("von", "text"), ("nach", "text")] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n"));
    }
    f.write("p/kurse/geld.yaml", "kurse: geld\nmerkmal: waehrung\ntabelle: k\nvon: von\nnach: nach\nfaktor: kurs\nab: ab\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [konto]\nkennzahlen: [saldo]\nstichtag: waehlbar\nverlauf: {schritt: monat, anzahl: 3}\numrechnung: {kurse: geld, in: EUR}\n");
    f.ok(&["ausfuehren", "@p"]);
    let day = jssdb_types::time::parse_date("2026-07-10");
    let on = |column| chosen_report(&f, &Choice { day, column, ..Choice::default() }, &Reach::All).unwrap();
    let course = on(None);
    assert!(course.contains("1 90,00 EUR 80,00 EUR 80,00 EUR/2 10,00 EUR 10,00 EUR 10,00 EUR"), "{course}");
    let one = on(Some(None));
    assert!(one.contains("1 80,00 EUR/2 10,00 EUR"), "{one}");
}

/// Customer and supplier both have a country, and countries have a continent.
#[test]
fn the_same_column_of_two_master_data() {
    let f = Folder::new("attributes");
    let table = |name: &str, key: &str, fields: &str, data: &str| {
        let all: Vec<&str> = key.split(", ").chain(fields.split(", ")).collect();
        let list: String = all.iter().map(|c| format!("  {c}: {}\n", if *c == "gueltig_ab" { "datum" } else { "text" })).collect();
        f.write(&format!("p/daten/{name}.csv"), format!("{}\n{data}", all.join(",")));
        f.write(&format!("p/tabellen/{name}_roh.yaml"), format!("tabelle: {name}_roh\nart: rohdaten\ndatei: daten/{name}.csv\nfelder:\n{list}"));
        f.write(&format!("p/tabellen/{name}.yaml"), format!("tabelle: {name}\nart: bestand\nschluessel: [{key}]\nfelder: [{fields}]\naus: umrechnungen/{name}.sql\n"));
        f.write(&format!("p/umrechnungen/{name}.sql"), format!("SELECT {} FROM {name}_roh", all.join(", ")));
    };
    table("kunden", "kunde", "land", "K1,DE\nK2,US\n");
    table("lieferanten", "lieferant, gueltig_ab", "land", "L1,2020-01-01,US\nL1,2021-01-01,FR\nL2,2020-01-01,US\n");
    table("laender", "land", "landname, kontinent", "DE,Deutschland,Europa\nFR,Frankreich,Europa\nUS,USA,Amerika\n");
    f.write("p/daten/v.csv", "kunde,lieferant,wert\nK1,L1,1\nK1,L2,2\nK2,L1,4\nK2,L9,8\n");
    f.write("p/tabellen/v_roh.yaml", "tabelle: v_roh\nart: rohdaten\ndatei: daten/v.csv\nfelder: {kunde: text, lieferant: text, wert: ganzzahl}\n");
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bewegungen\nmerkmale: [kunde, lieferant]\nkennzahlen: {wert: ganzzahl}\naus: umrechnungen/v.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT kunde, lieferant, wert FROM v_roh");
    f.write("p/merkmale/kunde.yaml", "merkmal: kunde\ntyp: text\nstammdaten: kunden\n");
    f.write("p/merkmale/lieferant.yaml", "merkmal: lieferant\ntyp: text\nstammdaten: lieferanten\n");
    f.write("p/merkmale/land.yaml", "merkmal: land\ntyp: text\nstammdaten: laender\ntext: landname\n");
    f.write("p/merkmale/gueltig_ab.yaml", "merkmal: gueltig_ab\ntyp: datum\n");
    f.write("p/merkmale/landname.yaml", "merkmal: landname\ntyp: text\n");
    f.write("p/merkmale/kontinent.yaml", "merkmal: kontinent\ntyp: text\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    let checked = f.ok(&["pruefen", "@p"]);
    assert!(checked.contains("\nHinweis: In merkmale/lieferant.yaml, Zeile 3: 'land' kommt in der Sicht 's' aus den Stammdaten von 'kunde'"), "{checked}");

    f.write("p/merkmale/lieferland.yaml", "merkmal: lieferland\nattribut: {von: lieferant, feld: land}\n");
    f.write("p/merkmale/lieferkontinent.yaml", "merkmal: lieferkontinent\nattribut: {von: lieferland, feld: kontinent}\n");
    let checked = f.ok(&["pruefen", "@p"]);
    assert!(!checked.contains("Hinweis"), "{checked}");
    f.ok(&["ausfuehren", "@p"]);
    let report = |more: &str| {
        f.write("p/berichte/b.yaml", format!("bericht: b\nsicht: s\nkennzahlen: [wert]\n{more}\n"));
        f.grid("b")
    };
    assert_eq!(report("zeilen: [land, lieferland]"), "\
land            lieferland     wert
DE Deutschland  FR Frankreich     1
DE Deutschland  US USA            2
US USA          FR Frankreich     4
US USA          (leer)            8
");
    assert_eq!(report("zeilen: [kontinent, lieferkontinent]\nfilter: {lieferkontinent: [Europa]}"), "\
kontinent  lieferkontinent  wert
Amerika    Europa              4
Europa     Europa              1
");
    assert_eq!(report("zeilen: [lieferland]\nstichtag: 2020-06-01"), "\
lieferland  wert
US USA         7
(leer)         8
");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [lieferland]\nkennzahl: wert\nversionen: [plan]\n");
    f.ok(&["pruefen", "@p"]);

    let wrong = |text: &str, says: &str| {
        f.write("p/merkmale/falsch.yaml", format!("merkmal: falsch\n{text}\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains("merkmale/falsch.yaml:") && e.contains(says), "{text}: {e}");
    };
    wrong("attribut: {von: lieferannt, feld: land}", "meinst du 'lieferant'");
    wrong("attribut: {von: lieferant, feld: lannd}", "meinst du 'land'");
    wrong("attribut: {von: kontinent, feld: land}", "keine Stammdaten");
    wrong("attribut: {von: lieferant}", "'feld' fehlt");
    wrong("attribut: lieferant", "muss so aussehen");
    wrong("typ: text\nattribut: {von: lieferant, feld: land}", "gehen nicht zusammen");
}

/// Every line of random reports against the rows that it stands for.
#[test]
fn totals_agree_with_the_rows_behind_them() {
    let mut state = 0x5EED_1234_u64;
    let mut next = |n: u64| {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) % n
    };
    let mut rows = Vec::new();
    for _ in 0..400 {
        let value = (next(6) > 0).then(|| next(200) as i64 - 60);
        rows.push((format!("2027-0{}-{:02}", 1 + next(3), 1 + next(12)), ["N", "S", ""][next(3) as usize], ["A", "B", "C", "D"][next(4) as usize], value));
    }
    let text: String = rows.iter().map(|(t, o, w, v)| format!("{t},{o},{w},{},\n", v.map_or(String::new(), |v| v.to_string()))).collect();
    let f = stocks(&text);
    let (kinds, dims) = (["menge", "bestand", "spitze", "mittel", "kleinster", "orte"], ["monat", "ort", "ware", "baum", "tag"]);
    let mut checked = 0;
    for _ in 0..60 {
        let mut order: Vec<usize> = (0..5).collect();
        (0..5).for_each(|i| order.swap(i, next(5) as usize));
        // The tree replaces the goods, so only one of both.
        order.retain(|d| *d != if next(2) == 0 { 2 } else { 3 });
        let mut order: Vec<&str> = order.iter().map(|d| dims[*d]).collect();
        if order.contains(&"ware") && order.contains(&"baum") {
            order.retain(|d| *d != "ware");
        }
        let count = 1 + next(3) as usize;
        let across = (next(2) == 0 && order[count.min(order.len() - 1)] != "baum").then(|| order[count.min(order.len() - 1)]);
        let down: Vec<&str> = order[..count].iter().copied().filter(|d| Some(*d) != across).collect();
        if down.is_empty() {
            continue;
        }
        let columns = across.map_or(String::new(), |a| format!("spalten: {a}\n"));
        let text = format!("bericht: b\nsicht: s\nzeilen: [{}]\n{columns}zwischensummen: ja\nkennzahlen: [{}]\n", down.join(", "), kinds.join(", "));
        f.write("p/berichte/b.yaml", &text);
        f.ok(&["ausfuehren", "@p"]);
        let (p, problems) = Project::read(&f.0.join("p")).unwrap();
        assert!(problems.is_empty(), "{text}: {problems:?}");
        let store = Store::open(f.0.join("p/datenbank")).unwrap();
        let found = report(&p, "b", &Reach::All, store.database()).unwrap();
        // Whether a row belongs to a value that a line or column shows.
        let fits = |dim: &str, shown: &str, r: &(String, &str, &str, Option<i64>)| match dim {
            "monat" => r.0[..7].replace('-', "") == shown,
            "tag" => r.0 == shown,
            "ort" => r.1 == shown || r.1.is_empty() && shown == "NULL",
            "ware" => r.2 == shown,
            _ => match shown {
                "Alles" => r.2 != "D",
                "Obst" => r.2 == "A" || r.2 == "B",
                "Rest" => r.2 == "C",
                "(nicht zugeordnet)" => r.2 == "D",
                leaf => r.2 == leaf,
            },
        };
        for (keys, cells) in &found.lines {
            for (c, column) in found.across.iter().enumerate() {
                let inside: Vec<_> = rows.iter().filter(|r| {
                    let line = keys.iter().zip(&down).zip(&found.rows).all(|((k, d), field)| fits(d, field.show(k).as_str(), r));
                    line && across.is_none_or(|a| fits(a, found.column.as_ref().unwrap().show(column).as_str(), r))
                }).collect();
                let mut days: std::collections::BTreeMap<&str, i64> = Default::default();
                inside.iter().filter_map(|r| Some((r.0.as_str(), r.3?))).for_each(|(t, v)| *days.entry(t).or_default() += v);
                let values: Vec<i64> = inside.iter().filter_map(|r| r.3).collect();
                let mean = |sum: i64, n: i64| ((sum * 100) as f64 / n as f64).round() as i64;
                let want = [
                    values.iter().copied().reduce(|a, b| a + b),
                    days.values().last().copied(),
                    days.values().max().copied(),
                    (!days.is_empty()).then(|| mean(days.values().sum(), days.len() as i64)),
                    values.iter().min().copied(),
                    (!values.is_empty()).then(|| {
                        let places: std::collections::BTreeSet<_> = inside.iter().filter(|r| r.3.is_some() && !r.1.is_empty()).map(|r| r.1).collect();
                        places.len() as i64
                    }),
                ];
                for (i, want) in want.iter().enumerate() {
                    let got = &cells[c * kinds.len() + i];
                    let want = want.map_or("NULL".to_string(), |w| w.to_string());
                    assert_eq!(got.to_string(), want, "{} in {keys:?} {column:?} of\n{text}", kinds[i]);
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 5000, "{checked}");
}

#[test]
fn parts_of_a_time_and_a_financial_year() {
    let f = Folder::new("times");
    f.write("p/daten/m.csv", "zeit,wert\n1969-12-31 23:30:00,1\n2027-01-01 00:00:00,2\n2027-03-31 23:59:59,4\n2027-04-01 07:15:00,8\n2027-04-04 07:45:00,16\n,32\n");
    f.write("p/tabellen/m_roh.yaml", "tabelle: m_roh\nart: rohdaten\ndatei: daten/m.csv\nfelder: {zeit: zeitpunkt, wert: ganzzahl}\n");
    f.write("p/tabellen/m.yaml", "tabelle: m\nart: bewegungen\nmerkmale: [zeit]\nkennzahlen: {wert: ganzzahl}\naus: umrechnungen/m.sql\n");
    f.write("p/umrechnungen/m.sql", "SELECT zeit, wert FROM m_roh");
    f.write("p/merkmale/zeit.yaml", "merkmal: zeit\ntyp: zeitpunkt\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [m]\n");
    for (name, how) in [("tag", "aus: zeit, teil: tag"), ("monat", "aus: tag, teil: monat"), ("stunde", "aus: zeit, teil: stunde"), ("wochentag", "aus: tag, teil: wochentag"),
        ("gj", "aus: monat, teil: jahr, beginnt: 4"), ("gj_ende", "aus: tag, teil: jahr, beginnt: 4, benannt_nach: ende"), ("gq", "aus: monat, teil: quartal, beginnt: 4"), ("periode", "aus: zeit, teil: kalendermonat, beginnt: 4")] {
        f.write(&format!("p/merkmale/{name}.yaml"), format!("merkmal: {name}\nzeit: {{{how}}}\n"));
    }
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [tag, stunde, wochentag, monat, gj, gj_ende, gq, periode]\nkennzahlen: [wert]\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.grid("b"), "\
tag         stunde  wochentag     monat   gj      gj_ende  gq      periode     wert
1969-12-31  23      3 Mittwoch    196912  1969    1970     19693   9 Dezember     1
2027-01-01  0       5 Freitag     202701  2026    2027     20264   10 Januar      2
2027-03-31  23      3 Mittwoch    202703  2026    2027     20264   12 März        4
2027-04-01  7       4 Donnerstag  202704  2027    2028     20271   1 April        8
2027-04-04  7       7 Sonntag     202704  2027    2028     20271   1 April       16
(leer)      (leer)  (leer)        (leer)  (leer)  (leer)   (leer)  (leer)        32
");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [wochentag, stunde]\nkennzahl: wert\nversionen: [plan]\n");
    f.ok(&["pruefen", "@p"]);
    f.change("p/planungen/plan.yaml", "[wochentag, stunde]", "[gj, monat]");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("widersprechen"));
}

/// Accounts with their sums by region and month; revenue is negative, as in accounting.
fn statement(name: &str) -> Folder {
    let f = Folder::new(name);
    f.write("p/daten/b.csv", "konto,region,monat,betrag\n40,Nord,1,-100\n40,Nord,2,-300\n41,Nord,1,-20\n40,West,1,-50\n50,Nord,1,30\n50,Nord,2,60\n51,West,1,80\n10,Nord,1,999\n99,West,2,7\n");
    f.write("p/tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\ndatei: daten/b.csv\nfelder: {konto: ganzzahl, region: text, monat: ganzzahl, betrag: ganzzahl}\n");
    f.write("p/tabellen/b.yaml", "tabelle: b\nart: bewegungen\nmerkmale: [konto, region, monat]\nkennzahlen: {betrag: ganzzahl}\naus: umrechnungen/b.sql\n");
    f.write("p/umrechnungen/b.sql", "SELECT konto, region, monat, betrag FROM b_roh");
    for (n, ty) in [("konto", "ganzzahl"), ("monat", "ganzzahl"), ("region", "text")] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n"));
    }
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [b]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [region, konto, monat]\nkennzahl: betrag\nversionen: [plan]\n");
    f.write("p/strukturen/guv.yaml", STATEMENT);
    f
}

const STATEMENT: &str = "\
struktur: guv
bezeichnung: Ergebnis
umfang: {konto: {von: 40, bis: 99}}
zeilen:
  umsatz: {bezeichnung: Umsatz, auswahl: {konto: {von: 40, bis: 49}}, vorzeichen: umgekehrt}
  davon: {bezeichnung: davon Nord 41, auswahl: [{konto: 41, region: Nord}], vorzeichen: umgekehrt}
  kosten: {bezeichnung: Kosten, auswahl: [{konto: 50}, {konto: 51}]}
  leer: {bezeichnung: Steuern, auswahl: {konto: 60}}
  ergebnis: {bezeichnung: Ergebnis, formel: umsatz - kosten - leer}
  marge: {bezeichnung: Marge, formel: 100 * ergebnis / umsatz, nachkommastellen: 1, einheit: \"%\"}
";

#[test]
fn structures_have_lines_of_their_own() {
    let f = statement("structure");
    let report = |more: &str| {
        f.write("p/berichte/r.yaml", format!("bericht: r\nsicht: s\nkennzahlen: [betrag]\n{more}\n"));
        f.ok(&["bericht", "@p", "r"]).split_inclusive('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") + "\n").collect::<String>()
    };
    f.ok(&["ausfuehren", "@p"]);
    // A ratio is that of the sums, also up to a month, and never the sum of ratios.
    assert_eq!(report("zeilen: [guv]\nspalten: monat\nzwischensummen: ja\nberechnet: {bis: {kumuliert: betrag}, anteil: {anteil: betrag, an: umsatz, nachkommastellen: 0}}"), "\
guv 1 betrag 1 bis 1 anteil 2 betrag 2 bis 2 anteil
Umsatz 170 170 100 300 470 100
davon Nord 41 20 20 12 20
Kosten 110 110 65 60 170 20
Steuern
Ergebnis 60 60 35 240 300 80
Marge 35,3 % 35,3 % 80,0 % 63,8 %
(nicht zugeordnet) 7 7 2
");
    // Behind the structure each line is split and has its sum, in front of it each region has all lines.
    assert_eq!(report("zeilen: [guv, region]\nzwischensummen: ja"), "\
guv region betrag
Umsatz Nord 420
Umsatz West 50
Umsatz Summe 470
davon Nord 41 Nord 20
davon Nord 41 Summe 20
Kosten Nord 90
Kosten West 80
Kosten Summe 170
Ergebnis Nord 330
Ergebnis West -30
Ergebnis Summe 300
Marge Nord 78,6 %
Marge West -60,0 %
Marge Summe 63,8 %
(nicht zugeordnet) West 7
(nicht zugeordnet) Summe 7
");
    let by_region = report("zeilen: [region, guv]\nzwischensummen: ja\nfilter: {region: West}");
    assert_eq!(by_region, "\
region guv betrag
West Umsatz 50
West davon Nord 41
West Kosten 80
West Steuern
West Ergebnis -30
West Marge -60,0 %
West (nicht zugeordnet) 7
");
    // Single accounts below the lines, unless they stand in the report anyway.
    f.write("p/strukturen/guv.yaml", STATEMENT.replace("zeilen:", "einzeln: konto\nzeilen:"));
    assert_eq!(f.ok(&["bericht", "@p", "r"]), "\
region  guv                  betrag
West    Umsatz                   50
West      40                     50
West    davon Nord 41
West    Kosten                   80
West      51                     80
West    Steuern
West    Ergebnis                -30
West    Marge               -60,0 %
West    (nicht zugeordnet)        7
West      99                      7
");
    // What is planned and the deviation get the same signs, and formulas of the report work on the lines.
    {
        let (p, mut store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        for (konto, new) in [("40", "-400"), ("60", "10")] {
            enter(&p, &Entry { planning: "plan", key: ["Nord", konto, "1"].map(|k| Some(k.to_string())).to_vec(), ..entry(["", ""], "0", new) }, &Reach::All, &mut store).unwrap();
        }
    }
    f.write("p/strukturen/guv.yaml", STATEMENT);
    assert_eq!(report("zeilen: [guv]\nplan: {plan: [plan]}\nabweichung: ja\nberechnet: {proz: {formel: 100 * betrag.plan / betrag, nachkommastellen: 0}}"), "\
guv betrag betrag plan betrag Abweichung zu plan proz
Umsatz 470 400 70 85
davon Nord 41 20 20
Kosten 170 170
Steuern 10 -10
Ergebnis 300 390 -90 130
Marge 63,8 % 97,5 % -33,7 % 153
(nicht zugeordnet) 7 7
");
}

/// Planning in the lines of a profit and loss statement, with the signs that it shows.
#[test]
fn plannings_can_have_the_lines_of_a_structure() {
    let f = statement("plan_structure");
    f.write("p/strukturen/guv.yaml", STATEMENT.replace("zeilen:", "einzeln: konto\nzeilen:"));
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [region, konto, monat]\nstruktur: guv\nkennzahl: betrag\nversionen: [plan]\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "plan", store.database()).unwrap();
    let form = |store: &Store| mask(&p, "plan", "plan", &ist, &Reach::All, store.database()).unwrap();
    let shown = |store: &Store| {
        let m = form(store);
        let cell = |c: &Cell| [c.actual, c.plan].map(|v| v.map_or("-".into(), |v| v.to_string())).join("/");
        let all = |keys: String, cells: &[Cell], total: &Cell| format!("{keys} {} = {}\n", cells.iter().map(cell).collect::<Vec<_>>().join(" "), cell(total));
        m.hierarchy.as_ref().unwrap().1.iter().map(|place| match place {
            Place::Line(i, _) => all(format!("  {:?}", m.lines[*i].0[1]), &m.lines[*i].1, &m.lines[*i].2),
            Place::Node(n) => all(format!("{:?} {}", n.before[0], n.name), &n.cells, &n.total),
        }).collect::<String>()
    };
    let put = |store: &mut Store, key: [Option<&str>; 3], all: [bool; 3], seen, new| {
        let e = Entry { planning: "plan", version: "plan", key: key.map(|k| k.map(String::from)).to_vec(), seen, new, user: "ich" };
        if all.contains(&true) { spread(&p, &e, &all, &ist, &Reach::All, store) } else { enter(&p, &e, &Reach::All, store) }.map(|d| d.message)
    };
    // The balance account 10 is not within the statement.
    put(&mut store, [Some("Nord"), Some("40"), Some("1")], [false; 3], "", "200").unwrap();
    // Revenue of the year, spread like the actuals: 40 has a plan already.
    put(&mut store, [Some("Nord"), Some("umsatz"), None], [false, true, true], "200", "1000").unwrap();
    put(&mut store, [Some("Nord"), Some("kosten"), Some("2")], [false, true, false], "", "500").unwrap();
    put(&mut store, [Some("West"), Some("(nicht zugeordnet)"), Some("2")], [false, true, false], "", "9").unwrap();
    assert_eq!(shown(&store).replace("Utf8(\"", "").replace("\")", "").replace("Int64", ""), "\
Nord umsatz 120/1000 300/- = 420/1000
  (40) 100/1000 300/- = 400/1000
  (41) 20/- -/- = 20/-
Nord davon 20/- -/- = 20/-
  (41) 20/- -/- = 20/-
Nord kosten 30/- 60/500 = 90/500
  (50) 30/- 60/500 = 90/500
Nord leer -/- -/- = -/-
Nord ergebnis 90/1000 240/-500 = 330/500
Nord marge 750/1000 800/- = 786/500
West umsatz 50/- -/- = 50/-
  (40) 50/- -/- = 50/-
West davon -/- -/- = -/-
West kosten 80/- -/- = 80/-
  (51) 80/- -/- = 80/-
West leer -/- -/- = -/-
West ergebnis -30/- -/- = -30/-
West marge -600/- -/- = -600/-
West (nicht zugeordnet) -/- 7/9 = 7/9
  (99) -/- 7/9 = 7/9
");
    let m = form(&store);
    let book = save(&p, "plan", "plan", &m, &Locks::read("plan", &p.plannings["plan"], "plan", store.database())).unwrap();
    // Nothing has changed in the file, and then one value of the revenue.
    let read = |file: &[u8], store: &mut Store| load_file(&p, "plan", file, (&ist, &Reach::All), &[], store);
    assert!(read(&book, &mut store).unwrap().entries.is_empty());
    let more = edited(&book, |sheet, rows| if sheet == "Planung" {
        let line = rows.iter_mut().find(|r| r[0] == "Nord" && r[1] == 40.0).unwrap();
        assert_eq!(line[2], calamine::Data::Float(1000.0));
        line[3] = calamine::Data::Float(250.0);
    });
    let done = read(&more, &mut store).unwrap();
    // The journal has the signs of the bookings.
    assert_eq!((done.entries.len(), done.entries[0].1, done.entries[0].2), (1, -250, -250));
    // What others see is the number of the form too.
    let e = put(&mut store, [Some("Nord"), Some("umsatz"), None], [false, true, true], "5", "1").unwrap_err();
    assert!(matches!(&e, Refused::Changed(m) if m.contains("auf 1.250 geändert")), "{e:?}");
    let e = put(&mut store, [Some("Nord"), Some("40"), Some("2")], [false; 3], "0", "1").unwrap_err();
    assert!(matches!(&e, Refused::Changed(m) if m.contains("auf 250 geändert")), "{e:?}");
    assert!(put(&mut store, [Some("Nord"), Some("ergebnis"), None], [false, true, true], "750", "1").is_err());
    put(&mut store, [Some("Nord"), Some("40"), None], [false, false, true], "1250", "2500").unwrap();
    assert!(shown(&store).contains("100/2000 300/500 = 400/2500"));
    drop(store);

    // The page gets the numbers of computed lines with their own places and unit.
    let (addr, who) = served(&f, &[("chef", "alles")]);
    let text = request(addr, "GET", "/api/planung?name=plan&version=plan", &who[0], "").1;
    assert!(text.contains(r#"["75,0","100,0",false,true,"%"]"#) && text.contains(r#""struktur":true"#), "{text}");

    let good = f.read("p/strukturen/guv.yaml");
    for (statement, planning, says) in [
        (good.replace("einzeln: konto\n", ""), "struktur: guv", "plan.yaml:4: die Struktur 'guv' braucht dafür 'einzeln'"),
        (good.replace("einzeln: konto", "einzeln: monat"), "struktur: guv", "'monat' steht in der Struktur unter 'einzeln', aber nicht in den Zeilen dieser Planung"),
        (good.replace("region: Nord", "monat: 1"), "struktur: guv", "wählt nach 'monat' aus, das die Zeilen dieser Planung nicht kennen"),
        (good.clone(), "struktur: gvu", "die Struktur 'gvu' gibt es nicht, meinst du 'guv'?"),
    ] {
        f.write("p/strukturen/guv.yaml", statement);
        f.write("p/planungen/plan.yaml", format!("planung: plan\nbasis: s\nmerkmale: [region, konto, monat]\n{planning}\nkennzahl: betrag\nversionen: [plan]\n"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(says), "{e}");
    }
}

#[test]
fn structures_do_not_mix_units() {
    let f = statement("structure_units");
    f.write("p/daten/b.csv", "konto,region,monat,betrag\n40,EUR,1,-100\n40,USD,2,-300\n50,EUR,1,30\n50,EUR,2,60\n");
    f.write("p/tabellen/b.yaml", "tabelle: b\nart: bewegungen\nmerkmale: [konto, region, monat]\nkennzahlen: {betrag: {typ: ganzzahl, einheit: {merkmal: region}}}\naus: umrechnungen/b.sql\n");
    f.write("p/strukturen/guv.yaml", STATEMENT.replace("region: Nord", "monat: 1"));
    f.write("p/berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [guv]\nspalten: monat\nkennzahlen: [betrag]\nberechnet: {anteil: {anteil: betrag, an: umsatz}}\n");
    f.ok(&["ausfuehren", "@p"]);
    // Dollars minus euros is nothing, nor is a share of one in the other.
    assert_eq!(f.ok(&["bericht", "@p", "r"]), "\
guv            1 betrag  1 anteil  2 betrag  2 anteil
Umsatz          100 EUR    100,00   300 USD    100,00
davon Nord 41
Kosten           30 EUR     30,00    60 EUR
Steuern
Ergebnis         70 EUR     70,00         *
Marge            70,0 %                   *
");
}

#[test]
fn structures_are_checked() {
    let f = statement("structure_checks");
    let report = "bericht: r\nsicht: s\nzeilen: [guv]\nkennzahlen: [betrag]\n";
    let wrong = |file: &str, text: String, message: &str| {
        f.write("p/strukturen/guv.yaml", STATEMENT);
        f.write("p/berichte/r.yaml", report);
        f.write(&format!("p/{file}"), text);
        let found = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(found.contains(message), "{message}: {found}");
    };
    let line = |l: &str| format!("{STATEMENT}  {l}\n");
    for (text, message) in [
        (line("neu: {formel: umsatz - spaeter}"), "weiter oben die Zeile 'spaeter'"),
        (line("neu: {formel: 1 + 1}"), "nennt keine Zeile"),
        (line("neu: {auswahl: {konto: x}}"), "'x' ist kein Wert"),
        (line("neu: {auswahl: {kunde: x}}"), "'kunde'"),
        (line("neu: {auswahl: []}"), "ist leer"),
        (line("neu: {bezeichnung: Umsatz, auswahl: {konto: 1}}"), "eine Zeile 'Umsatz' gibt es schon"),
        (line("neu: {formel: umsatz, vorzeichen: umgekehrt}"), "gehört zu einer 'auswahl'"),
        (line("neu: {auswahl: {konto: 1}, einheit: x}"), "'einheit' gehört zu einer 'formel'"),
        (line("neu: umsatz"), "'auswahl' oder 'formel'"),
        ("struktur: guv\n".into(), "'zeilen' fehlt"),
    ] {
        wrong("strukturen/guv.yaml", text, message);
    }
    for (more, message) in [
        ("berechnet: {a: {anteil: betrag, an: umsat}}", "keine Zeile 'umsat'"),
        ("berechnet: {a: {kumuliert: betrag}}", "läuft über das letzte Merkmal"),
        ("spalten: monat\nberechnet: {a: 2 * betrag, b: {kumuliert: a}}", "nur eine Kennzahl der Sicht"),
        ("sortierung: betrag", "lässt sich ein Bericht nicht sortieren"),
        ("spalten: monat\nsortierung: {nach: betrag, spalte: x}", "gehört zu einer Struktur in den Spalten"),
    ] {
        wrong("berichte/r.yaml", format!("{report}{more}\n"), message);
    }
    wrong("berichte/r.yaml", report.replace("[guv]", "[region]") + "berechnet: {a: {anteil: betrag, an: umsatz}}\n", "braucht eine in 'zeilen'");
    wrong("uebersichten/u.yaml", "uebersicht: u\nkacheln: [{bericht: r, als: zahl}]\n".into(), "keine Gesamtsumme");
}

#[test]
fn structures_that_count_twice_are_pointed_out() {
    let f = statement("structure_doubled");
    let hints = |lines: &str| {
        f.write("p/strukturen/x.yaml", format!("struktur: x\nzeilen:\n{lines}"));
        let all = f.ok(&["pruefen", "@p"]);
        all.lines().filter_map(|l| l.strip_prefix("Hinweis: In strukturen/x.yaml, ").map(String::from)).collect::<Vec<_>>()
    };
    let sales = "  umsatz: {auswahl: {konto: {von: 40, bis: 49}}, vorzeichen: umgekehrt}\n";
    // Both signs count: the costs hold account 49 as well.
    assert_eq!(hints(&format!("{sales}  kosten: {{auswahl: {{konto: {{von: 49, bis: 59}}}}}}\n  ergebnis: {{formel: umsatz - kosten}}\n  nochmal: {{formel: 2 * ergebnis}}\n  marge: {{formel: 100 * (umsatz - kosten) / umsatz}}\n")),
        ["Zeile 5: konto 49 steht in 'umsatz' und in 'kosten', und 'ergebnis' zählt beide zusammen, also doppelt"]);
    // Only within a ratio, a list of selections, open ranges.
    assert_eq!(hints(&format!("{sales}  rest: {{auswahl: [{{konto: 99}}, {{konto: {{von: 45}}}}], vorzeichen: umgekehrt}}\n  anteil: {{formel: 100 * umsatz / (umsatz + rest)}}\n")),
        ["Zeile 5: konto 45 bis 49 steht in 'umsatz' und in 'rest', und 'anteil' zählt beide zusammen, also doppelt"]);
    // A part that is taken away or compared, other regions, and nothing that both name.
    for fine in [
        "  nord: {auswahl: {konto: 40}, vorzeichen: umgekehrt}\n  ohne: {formel: umsatz - nord}\n  anteil: {formel: 100 * nord / umsatz}\n",
        "  nord: {auswahl: {region: Nord}, vorzeichen: umgekehrt}\n  x: {formel: umsatz + nord}\n",
        "  kosten: {auswahl: {konto: {von: 50, bis: 59}}}\n  ergebnis: {formel: umsatz - kosten}\n",
        "  a: {auswahl: {konto: 60, region: Nord}}\n  b: {auswahl: {konto: 60, region: West}}\n  x: {formel: a + b}\n",
    ] {
        assert_eq!(hints(&format!("{sales}{fine}")), [""; 0], "{fine}");
    }
}

#[test]
fn structures_can_stand_in_the_columns() {
    let f = statement("structure_columns");
    f.write("p/strukturen/zeit.yaml", "\
struktur: zeit
zeilen:
  jan: {bezeichnung: Januar, auswahl: {monat: 1}}
  feb: {bezeichnung: Februar, auswahl: {monat: 2}}
  gut: {bezeichnung: Gutschrift, auswahl: {monat: 2, konto: 40}, vorzeichen: umgekehrt}
  mehr: {bezeichnung: Mehr, formel: feb - jan}
  prozent: {bezeichnung: Veränderung, formel: 100 * (feb - jan) / jan, nachkommastellen: 0, einheit: \"%\"}
");
    let report = |more: &str| {
        f.write("p/berichte/r.yaml", format!("bericht: r\nsicht: s\nkennzahlen: [betrag]\nspalten: zeit\n{more}\n"));
        f.ok(&["bericht", "@p", "r"]).split_inclusive('\n').map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ") + "\n").collect::<String>()
    };
    f.ok(&["ausfuehren", "@p"]);
    // Lines first, then columns: the change of a margin is in percentage points.
    assert_eq!(report("zeilen: [guv]"), "\
guv Januar Februar Gutschrift Mehr Veränderung
Umsatz 170 300 -300 130 76 %
davon Nord 41 20 -20 -100 %
Kosten 110 60 -50 -45 %
Steuern
Ergebnis 60 240 -300 180 300 %
Marge 35,3 % 80,0 % 100,0 % 44,7 % 127 %
(nicht zugeordnet) 7 7
");
    // Beside other Merkmale, with sums, and formulas of the report behind each column.
    assert_eq!(report("zeilen: [region, konto]\nzwischensummen: ja\nberechnet: {doppelt: 2 * betrag}\nfilter: {region: West}"), "\
region konto Januar betrag Januar doppelt Februar betrag Februar doppelt Gutschrift betrag Gutschrift doppelt Mehr betrag Mehr doppelt Veränderung betrag Veränderung doppelt
West 40 -50 -100,00 50 100,00 -100 % -200,00
West 51 80 160,00 -80 -160,00 -100 % -200,00
West 99 7 14,00 7 14,00
West Summe 30 60,00 7 14,00 -23 -46,00 -77 % -154,00
Summe 30 60,00 7 14,00 -23 -46,00 -77 % -154,00
");
    // By a column, also one that is computed. Groups stand where their own figure belongs.
    let order = |more: &str| report(more).lines().skip(1).map(|l| l.split(' ').take(2).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>();
    let rows = "zeilen: [region, konto]\n";
    assert_eq!(order(&format!("{rows}sortierung: {{nach: betrag, spalte: mehr}}")), ["West 40", "West 99", "West 51", "Nord 50", "Nord 41", "Nord 40", "Nord 10"]);
    assert_eq!(order(&format!("{rows}sortierung: {{nach: betrag, spalte: prozent, richtung: aufsteigend}}")), ["Nord 10", "Nord 41", "Nord 50", "Nord 40", "West 40", "West 51", "West 99"]);
    assert_eq!(order(&format!("{rows}berechnet: {{doppelt: 2 * betrag}}\nsortierung: {{nach: doppelt, spalte: jan}}")), ["Nord 10", "Nord 50", "Nord 41", "Nord 40", "West 51", "West 40", "West 99"]);
    assert_eq!(report("zeilen: [konto]\nsortierung: {nach: betrag, spalte: jan, hoechstens: 2}"), "\
konto Januar Februar Gutschrift Mehr Veränderung
10 999 -999 -100 %
51 80 -80 -100 %
Übrige (4) -140 -233 300 -93 66 %
");
    // What does not add up is computed for each column from its rows, as if there was a report for it.
    f.change("p/tabellen/b.yaml", "{betrag: ganzzahl}", "{betrag: {typ: ganzzahl, zusammenfassen: maximum}}");
    fs::remove_file(f.0.join("p/planungen/plan.yaml")).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/strukturen/zeit.yaml", "struktur: zeit\nzeilen:\n  alle: {auswahl: {monat: [1, 2]}}\n  jan: {auswahl: {monat: 1}}\n");
    assert_eq!(report("zeilen: [region]\nzwischensummen: ja"), "region alle jan\nNord 999 999\nWest 80 80\nSumme 999 999\n");
    for (more, message) in [("sortierung: betrag", "eine 'spalte', nämlich eine von: alle, jan"), ("sortierung: {nach: betrag, spalte: x}", "keine Spalte 'x'"), ("berechnet: {a: {kumuliert: betrag}}", "")] {
        f.write("p/berichte/r.yaml", format!("bericht: r\nsicht: s\nkennzahlen: [betrag]\nzeilen: [region]\nspalten: zeit\n{more}\n"));
        assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains(message));
    }
}

/// People see few decimal places, files keep the exact value.
#[test]
fn numbers_are_shown_with_few_decimal_places() {
    use calamine::{Data, Reader};
    let f = Folder::new("places");
    f.write("p/daten/m.csv", "ort,wert\nA,636.35\nB,-0.0012351\nC,1234567.891\nD,-0.0004\nD,0.0004\n");
    f.write("p/tabellen/m_roh.yaml", "tabelle: m_roh\nart: rohdaten\ndatei: daten/m.csv\nfelder:\n  ort: text\n  wert: \"dezimal(18,7)\"\n");
    f.write("p/tabellen/m.yaml", "tabelle: m\nart: bewegungen\nmerkmale: [ort]\nkennzahlen:
  wert: gleitkomma
  ganz: {typ: gleitkomma, nachkommastellen: 0}
  preis: {typ: \"dezimal(18,4)\", nachkommastellen: 1}
aus: umrechnungen/m.sql\n");
    f.write("p/umrechnungen/m.sql", "SELECT ort, CAST(wert AS DOUBLE) / 3 AS wert, CAST(wert AS DOUBLE) AS ganz, CAST(wert AS DECIMAL(18,4)) AS preis FROM m_roh");
    f.write("p/merkmale/ort.yaml", "merkmal: ort\ntyp: text\n");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [m]\n");
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [ort]\nkennzahlen: [wert, ganz, preis]\nberechnet: {doppelt: 2 * preis}\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.grid("b"), "\
ort        wert       ganz        preis       doppelt
A        212,12        636        636,4      1.272,70
B     -0,000412          0          0,0          0,00
C    411.522,63  1.234.568  1.234.567,9  2.469.135,78
D          0,00          0          0,0          0,00
");
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, p, store, Options::default()));
    let get = |path: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).unwrap();
        answer.split_off(answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4)
    };
    let page = String::from_utf8(get("/api/bericht?name=b")).unwrap();
    assert!(page.contains(r#"["212,12","636","636,4","1.272,70"]"#), "{page}");
    let csv = String::from_utf8(get("/api/export?format=csv&name=b")).unwrap();
    assert!(csv.contains("\r\nA;212,11666666666"), "{csv}");
    assert!(csv.contains(";636,35;636,3500;1272,70\r\n"), "{csv}");
    let file = get("/api/export?format=xlsx&name=b");
    let mut book: calamine::Xlsx<_> = calamine::open_workbook_from_rs(std::io::Cursor::new(file)).unwrap();
    let sheet = book.worksheet_range("Bericht").unwrap();
    assert_eq!(sheet.rows().nth(1).unwrap()[2..4], [Data::Float(636.35), Data::Float(636.35)]);
    f.change("p/tabellen/m.yaml", "nachkommastellen: 0", "nachkommastellen: 7");
    let e = f.app(&["pruefen", "@p"]).unwrap_err();
    assert!(e.contains("m.yaml:6: 'nachkommastellen' ist eine Zahl von 0 bis 6"), "{e}");
}

/// One row for each day of three years, so a sum is the number of days in a period.
#[test]
fn filters_and_columns_follow_the_key_date() {
    use jssdb_types::time::{format_date, parse_date};
    let f = Folder::new("periods");
    let days = parse_date("2025-01-01").unwrap()..=parse_date("2027-12-31").unwrap();
    f.write("p/daten/t.csv", format!("zeit,tage\n{}", days.map(|d| format!("{} 23:59:59.5,1\n", format_date(d))).collect::<String>()));
    f.write("p/tabellen/t_roh.yaml", "tabelle: t_roh\nart: rohdaten\ndatei: daten/t.csv\nfelder: {zeit: zeitpunkt, tage: ganzzahl}\n");
    f.write("p/tabellen/t.yaml", "tabelle: t\nart: bewegungen\nmerkmale: [zeit, periode, ort]\nkennzahlen: {tage: ganzzahl}\naus: umrechnungen/t.sql\n");
    f.write("p/umrechnungen/t.sql", "SELECT zeit, EXTRACT(YEAR FROM zeit) * 100 + EXTRACT(MONTH FROM zeit) AS periode, 'A' AS ort, tage FROM t_roh");
    f.write("p/merkmale/zeit.yaml", "merkmal: zeit\ntyp: zeitpunkt\n");
    f.write("p/merkmale/periode.yaml", "merkmal: periode\ntyp: ganzzahl\nerlaubt: monate\n");
    f.write("p/merkmale/ort.yaml", "merkmal: ort\ntyp: text\n");
    for (name, rest) in [("tag", "teil: tag"), ("monat", "teil: monat"), ("gj", "teil: jahr, beginnt: 4"), ("gq", "teil: quartal, beginnt: 4"), ("wochentag", "teil: wochentag")] {
        f.write(&format!("p/merkmale/{name}.yaml"), format!("merkmal: {name}\nzeit: {{aus: {}, {rest}}}\n", if name == "tag" { "zeit" } else { "tag" }));
    }
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [t]\n");
    let write = |more: &str| f.write("p/berichte/b.yaml", format!("bericht: b\nsicht: s\nkennzahlen: [tage]\nstichtag: 2027-05-10\n{more}\n"));
    write("zeilen: [ort]");
    f.ok(&["ausfuehren", "@p"]);
    let sum = |filter: &str| {
        write(&format!("zeilen: [ort]\nfilter: {{{filter}}}"));
        f.grid("b").split_whitespace().last().unwrap().to_string()
    };
    for (filter, days) in [
        ("zeit: {zeitraum: monat}", "31"),
        ("zeit: {zeitraum: tag}", "1"),
        ("tag: {zeitraum: woche, letzte: 2}", "14"),
        ("zeit: {zeitraum: jahr, bis: stichtag}", "130"),
        ("monat: {zeitraum: jahr, bis: stichtag}", "151"),
        ("periode: {zeitraum: jahr, bis: stichtag, vor: 1}", "151"),
        ("tag: {zeitraum: jahr, bis: stichtag, vor: 1}", "130"),
        ("periode: {zeitraum: quartal, vor: 1}", "90"),
        ("periode: {zeitraum: monat, letzte: 12}", "365"),
        // From April.
        ("tag: {zeitraum: gj, bis: stichtag}", "40"),
        ("periode: {zeitraum: gj, vor: 1}", "365"),
        ("gj: {zeitraum: gj, vor: 1}", "365"),
        ("gq: {zeitraum: gj}", "275"),
        ("gq: {zeitraum: gq}", "91"),
        // Quarters are the same whether the year begins in January or April.
        ("gq: {zeitraum: jahr, vor: 1}", "365"),
    ] {
        assert_eq!(sum(filter), days, "{filter}");
    }
    for (filter, message) in [
        ("ort: {zeitraum: monat}", "passt nur zu Tagen"),
        ("wochentag: {zeitraum: monat}", "passt nur zu Tagen"),
        ("gj: {zeitraum: jahr}", "zu grob"),
        ("gj: {zeitraum: monat}", "zu grob"),
        ("gj: {zeitraum: gj, bis: stichtag}", "zu grob"),
        ("monat: {zeitraum: woche}", "zu grob"),
        ("monat: {zeitraum: jahrzehnt}", "tag, woche, monat"),
        ("monat: {zeitraum: jahr, bis: 202701}", "Erlaubt sind: stichtag"),
        ("monat: {zeitraum: jahr, von: 202701}", "gehen nicht zusammen"),
        ("monat: {zeitraum: jahr, vor: 2000}", "von 0 bis 1000"),
        ("monat: {letzte: 3}", "braucht 'zeitraum'"),
    ] {
        write(&format!("zeilen: [ort]\nfilter: {{{filter}}}"));
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message) && e.contains("b.yaml:6"), "{filter}: {e}");
    }
    write("zeilen: [ort]\nfilter: {monat: {zeitraum: jahr}}");
    assert!(f.ok(&["pruefen", "@p"]).contains("Hinweis: In berichte/b.yaml, Zeile 6: 'zeitraum: jahr' beginnt hier im Januar"));

    // Side by side, and each day of a course has its own.
    f.write("p/strukturen/v.yaml", "struktur: v\nzeilen:
  monat_jetzt: {bezeichnung: Monat, auswahl: {tag: {zeitraum: monat, bis: stichtag}}}
  jahr_jetzt: {bezeichnung: Jahr, auswahl: {tag: {zeitraum: gj, bis: stichtag}}}
  vorjahr: {bezeichnung: Vorjahr, auswahl: {tag: {zeitraum: gj, bis: stichtag, vor: 1}}}
  mehr: {bezeichnung: Mehr, formel: jahr_jetzt - vorjahr}\n");
    write("zeilen: [ort]\nspalten: v");
    assert_eq!(f.grid("b"), "ort  Monat  Jahr  Vorjahr  Mehr\nA       10    40       40     0\n");
    f.change("p/berichte/b.yaml", "2027-05-10", "waehlbar");
    assert!(f.ok(&["bericht", "@p", "b", "--stichtag", "2027-04-01"]).contains("A        1     1        1     0\n"));
    write("zeilen: [ort]\nverlauf: {schritt: monat, anzahl: 3}\nfilter: {tag: {zeitraum: jahr, bis: stichtag}}");
    let shown = f.grid("b");
    assert_eq!(shown.lines().nth(1).unwrap().split_whitespace().collect::<Vec<_>>(), ["A", "90", "120", "130"], "{shown}");

    // Tiles have filters of their own, and a structure in the columns gives several numbers.
    f.write("p/berichte/b.yaml", "bericht: b\nsicht: s\nkennzahlen: [tage]\nstichtag: 2027-05-10\nzeilen: [ort]\naufriss: [tag, monat]\n");
    f.write("p/berichte/v.yaml", "bericht: v\nsicht: s\nkennzahlen: [tage]\nstichtag: 2027-05-10\nzeilen: [ort]\nspalten: v\n");
    let tiles = |tile: &str| f.write("p/uebersichten/u.yaml", format!("uebersicht: u\nkacheln:\n  - {{bericht: v, als: zahl}}\n  - {tile}\n"));
    for (tile, message) in [
        ("{bericht: b, filter: {gj: {zeitraum: gj}}}", "u.yaml:4: nach 'gj' lässt sich der Bericht 'b' nicht filtern"),
        ("{bericht: b, filter: {monat: {zeitraum: tag}}}", "u.yaml:4: 'monat' ist zu grob"),
    ] {
        tiles(tile);
        let e = f.app(&["pruefen", "@p"]).unwrap_err();
        assert!(e.contains(message), "{e}");
    }
    tiles("{bericht: b, als: zahl, filter: {monat: {zeitraum: gj, bis: stichtag, vor: 1}}}");
    f.ok(&["pruefen", "@p"]);
    let (p, store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, p, store, Options::default()));
    let get = |path: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n\r\n").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let app = get("/api/app");
    assert!(app.contains(r#"["b","zahl",false,null,[["filter","monat"],["zeitraum","gj"],["bis","stichtag"],["vor","1"]]]"#), "{app}");
    let sums = get("/api/gesamt?name=v");
    assert!(sums.contains(r#""summen":[["Monat","10",false],["Jahr","40",false],["Vorjahr","40",false],["Mehr","0",false]]"#), "{sums}");
    // April and May of the year before, then with a second filter, as from the page.
    let sums = |more: &str| get(&format!("/api/gesamt?name=b&{more}"));
    let year = "filter=monat&zeitraum=gj&bis=stichtag&vor=1";
    assert!(sums(year).contains(r#"[["tage","61",false]]"#), "{}", sums(year));
    assert!(sums(&format!("{year}&filter=monat&wert=202604")).contains(r#"[["tage","30",false]]"#));
    assert!(sums("filter=tag&zeitraum=monat&letzte=2").contains(r#"[["tage","61",false]]"#));
    for wrong in ["filter=tag&zeitraum=monat&letzte=0", "filter=tag&zeitraum=monat&bis=2027-01-01", "filter=tag&vor=1", "filter=gj&zeitraum=gj"] {
        assert!(sums(wrong).starts_with("HTTP/1.1 400"), "{wrong}");
    }
    let page = get("/api/bericht?name=b");
    assert!(page.contains(r#"["gj bis zum Stichtag",[["zeitraum","gj"],["bis","stichtag"]]]"#), "{page}");
    assert!(page.contains(r#"["ort","ort",0,"werte",[]]"#), "{page}");

    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [ort, periode]\nkennzahl: tage\nversionen: [plan]\nfilter: {ort: {zeitraum: monat}}\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("'zeitraum' gibt es nur in Berichten"));
    f.write("p/strukturen/v.yaml", "struktur: v\neinzeln: ort\nzeilen: {jetzt: {auswahl: {periode: {zeitraum: monat}}}}\n");
    f.change("p/planungen/plan.yaml", "filter: {ort: {zeitraum: monat}}", "struktur: v");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("Das geht nur in Berichten"));
}

#[test]
fn a_sum_for_a_year_does_not_end_up_in_the_only_month_with_values() {
    use jssdb_platform::{Basis, Question, spread, spread_by};
    let f = next_year();
    let mut rows = String::from("kunde,monat,umsatz\n");
    // A sells twice as much from July on, B nothing in May. The new year has only a January, and only of A.
    for m in 1..=12 {
        rows += &format!("A,{},{}\n", 202_600 + m, if m > 6 { 20 } else { 10 });
        if m != 5 {
            rows += &format!("B,{},10\n", 202_600 + m);
        }
    }
    f.write("umsatz.csv", format!("{rows}A,202701,99\n"));
    f.write("p/daten/umsatz.csv", format!("{rows}A,202701,99\n"));
    f.write("p/planungen/p.yaml", "planung: p\nbasis: umsatz_sicht\nmerkmale: [kunde, monat]\nkennzahl: umsatz\nversionen: [plan, zwei]\nzeigen: {von: 202701, bis: 202712}\nplanen: {von: 202701, bis: 202712}\n");
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
    let ist = actual(&p, "p", store.database()).unwrap();
    let entry = |key: [Option<&str>; 2], seen: &'static str, new: &'static str| Entry { planning: "p", version: "plan", key: key.map(|k| k.map(String::from)).to_vec(), seen, new, user: "u" };
    let put = |key: [Option<&str>; 2], seen, new, basis, store: &mut Store| {
        spread_by(&p, &entry(key, seen, new), (&key.map(|k| k.is_none()), basis), &ist, &Reach::All, store)
    };
    let show = |store: &Store| {
        let m = mask(&p, "p", "plan", &ist, &Reach::All, store.database()).unwrap();
        m.lines.iter().map(|l| l.1.iter().map(|c| c.plan.unwrap_or(0)).collect::<Vec<_>>()).collect::<Vec<_>>()
    };
    let year = [vec![10, 10, 10, 10, 10, 10, 20, 20, 20, 20, 20, 20], vec![10, 10, 10, 10, 0, 10, 10, 10, 10, 10, 10, 10]];

    // Nothing is saved before somebody has seen by what it goes.
    let asked = spread(&p, &entry([None, None], "", "290"), &[true; 2], &ist, &Reach::All, &mut store);
    let Err(Refused::Basis(Question { why, offered, proposed })) = asked else { panic!("{asked:?}") };
    assert_eq!(why, "Die Ist-Werte sind lückenhaft: Es fehlen 202702, 202703, 202704 und 8 weitere.");
    assert_eq!((offered, proposed), (vec![Basis::Actual, Basis::YearBefore, Basis::Equal], Basis::YearBefore));
    assert_eq!(show(&store).concat().iter().sum::<i64>(), 0);
    let done = put([None, None], "", "290", Some(Basis::YearBefore), &mut store).unwrap();
    assert_eq!((done.message.as_str(), show(&store)), ("Verteilt wie das Ist im Vorjahr. Geänderte Werte: 23.", year.to_vec()));

    // The plan has every month now. B had no May in the year before either, so that is no gap.
    assert!(put([None, None], "290", "580", None, &mut store).unwrap().message.contains("wie der bisherige Plan"));
    put([Some("B"), None], "220", "110", None, &mut store).unwrap();
    assert_eq!(show(&store)[1], year[1]);

    // Evenly, exact to the last digit, and not to what is locked.
    jssdb_platform::lock("p", &p.plannings["p"], "plan", Some(&jssdb_types::Value::Int64(202_701)), true, "u", &mut store).unwrap();
    put([Some("A"), None], "360", "120", Some(Basis::Equal), &mut store).unwrap();
    let a = show(&store)[0].clone();
    assert_eq!((a[0], a.iter().sum::<i64>()), (20, 120));
    assert!(a[1..].iter().all(|v| [9, 10].contains(v)), "{a:?}");
    // What was chosen may be gone.
    assert!(matches!(put([Some("A"), None], "120", "5", Some(Basis::PlanBefore), &mut store), Err(Refused::Wrong(m)) if m.contains("nicht mehr verteilen")));

    // A month of the new year goes by the same one of the year before, and only by what somebody may see.
    let fresh = |new, key: [Option<&str>; 2], reach: &Reach, store: &mut Store| {
        let e = Entry { version: "zwei", ..entry(key, "", new) };
        spread(&p, &e, &key.map(|k| k.is_none()), &ist, reach, store)
    };
    let done = fresh("60", [None, Some("202707")], &Reach::All, &mut store).unwrap();
    assert_eq!((done.message.as_str(), done.entries.iter().map(|e| e.2).collect::<Vec<_>>()), ("Verteilt wie das Ist im Vorjahr. Geänderte Werte: 2.", vec![40, 20]));
    let only_b = Reach::Some(vec![vec![("kunde".into(), vec![jssdb_types::Value::Utf8("B".into())])]]);
    let done = fresh("22", [None, Some("202708")], &only_b, &mut store).unwrap();
    assert_eq!(done.entries.len(), 1);

    // A row that has nothing yet, but had something in the year before, is a gap as well.
    enter(&p, &Entry { version: "zwei", ..entry([Some("A"), Some("202703")], "", "7") }, &Reach::All, &mut store).unwrap();
    let asked = fresh("30", [None, Some("202703")], &Reach::All, &mut store);
    assert!(matches!(&asked, Err(Refused::Changed(_))));
    let e = Entry { version: "zwei", ..entry([None, Some("202703")], "7", "30") };
    let asked = spread(&p, &e, &[true, false], &ist, &Reach::All, &mut store);
    assert!(matches!(&asked, Err(Refused::Basis(q)) if q.why == "Der bisherige Plan ist lückenhaft: Es fehlt B, mit Werten im Vorjahr."), "{asked:?}");
    // For somebody who sees only A there is none.
    let only_a = Reach::Some(vec![vec![("kunde".into(), vec![jssdb_types::Value::Utf8("A".into())])]]);
    assert!(spread(&p, &e, &[true, false], &ist, &only_a, &mut store).unwrap().message.contains("wie der bisherige Plan"));
}

/// A planning over 2027 of the rows in `v.csv`, whose figure has the unit of its row.
fn with_gaps(rows: &str, limits: &str) -> (Folder, Project, Store) {
    let f = Folder::new("gaps");
    f.write("v.csv", format!("ware,waehrung,monat,wert\n{rows}"));
    f.ok(&["vorschlag", "@p", "@v.csv"]);
    for part in ["berichte", "planungen", "sichten"] {
        let _ = fs::remove_dir_all(f.0.join("p").join(part));
    }
    f.write("p/merkmale/waehrung.yaml", "merkmal: waehrung\ntyp: text\n");
    f.write("p/merkmale/monat.yaml", "merkmal: monat\ntyp: ganzzahl\nerlaubt: monate\n");
    f.write("p/tabellen/v.yaml", "tabelle: v\nart: bewegungen\nmerkmale: [ware, waehrung, monat]\nkennzahlen:\n  wert: {typ: ganzzahl, einheit: {merkmal: waehrung}}\naus: umrechnungen/v.sql\n");
    f.write("p/umrechnungen/v.sql", "SELECT ware, waehrung, monat, wert FROM v_roh");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [v]\n");
    f.write("p/planungen/p.yaml", format!("planung: p\nbasis: s\nmerkmale: [ware, waehrung, monat]\nkennzahl: wert\nversionen: [plan]\n{limits}"));
    f.ok(&["ausfuehren", "@p"]);
    let p = Project::read(&f.0.join("p")).unwrap().0;
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    (f, p, store)
}

#[test]
fn a_gap_counts_even_if_the_year_before_has_it_too() {
    use jssdb_platform::{Basis, spread};
    let limits = "zeigen: {von: 202701, bis: 202712}\nplanen: {von: 202701, bis: 202712}\n";
    let e = |new| Entry { planning: "p", version: "plan", key: vec![None; 3], seen: "", new, user: "u" };
    // The first data are of February, and the new year has only a February.
    let (_f, p, mut store) = with_gaps("A,EUR,202602,5\nA,EUR,202702,7\n", limits);
    let ist = actual(&p, "p", store.database()).unwrap();
    let asked = spread(&p, &e("1200"), &[true; 3], &ist, &Reach::All, &mut store);
    let Err(Refused::Basis(q)) = asked else { panic!("{asked:?}") };
    assert_eq!((q.why.as_str(), q.proposed), ("Die Ist-Werte sind lückenhaft: Es fehlen 202701, 202703, 202704 und 8 weitere.", Basis::Equal));
}

#[test]
fn spreading_does_not_change_the_unit() {
    use jssdb_platform::{Basis, spread_by};
    let limits = "zeigen: {von: 202701, bis: 202712}\nplanen: {von: 202701, bis: 202712}\n";
    let year: String = (1..=12).map(|m| format!("B,USD,{},10\n", 202_600 + m)).collect();
    let (_f, p, mut store) = with_gaps(&year, limits);
    let ist = actual(&p, "p", store.database()).unwrap();
    let key = |k: [&str; 3]| k.map(|k| Some(k.to_string())).to_vec();
    enter(&p, &Entry { planning: "p", version: "plan", key: key(["A", "EUR", "202701"]), seen: "", new: "100", user: "u" }, &Reach::All, &mut store).unwrap();
    let e = Entry { planning: "p", version: "plan", key: vec![None; 3], seen: "100", new: "1200", user: "u" };
    // Neither the dollars of the year before nor all rows alike are offered beside euros.
    let asked = spread_by(&p, &e, (&[true; 3], None), &ist, &Reach::All, &mut store);
    assert!(matches!(&asked, Err(Refused::Basis(q)) if q.offered == [Basis::Plan] && q.proposed == Basis::Plan), "{asked:?}");
    for basis in [Basis::YearBefore, Basis::Equal] {
        assert!(matches!(spread_by(&p, &e, (&[true; 3], Some(basis)), &ist, &Reach::All, &mut store), Err(Refused::Wrong(m)) if m.contains("verschiedene Einheiten")));
    }
    let done = spread_by(&p, &e, (&[true; 3], Some(Basis::Plan)), &ist, &Reach::All, &mut store).unwrap();
    assert_eq!(done.entries.iter().map(|e| e.2).collect::<Vec<_>>(), [1200]);
}

#[test]
fn a_chosen_basis_does_not_let_a_wrong_month_in() {
    use jssdb_platform::{Basis, spread_by};
    let (_f, p, mut store) = with_gaps("A,EUR,202612,5\n", "");
    let ist = actual(&p, "p", store.database()).unwrap();
    let e = |month: &str| Entry { planning: "p", version: "plan", key: vec![None, None, Some(month.into())], seen: "", new: "12", user: "u" };
    let refused = spread_by(&p, &e("202713"), (&[true, true, false], Some(Basis::Equal)), &ist, &Reach::All, &mut store);
    assert!(matches!(&refused, Err(Refused::Wrong(m)) if m.contains("202713")), "{refused:?}");
    spread_by(&p, &e("202701"), (&[true, true, false], Some(Basis::Equal)), &ist, &Reach::All, &mut store).unwrap();
}

/// Rents per flat, and lists of the flats and houses with numbers in them.
#[test]
fn lists_with_sizes_describe_things() {
    let f = Folder::new("flats");
    let mut rents = String::from("Fällig am;Wohnung;Miete €\n");
    for month in ["01", "02"] {
        for flat in 1..=60 {
            rents += &format!("01.{month}.2026;W{flat:03};{},50\n", 400 + flat);
        }
    }
    f.write("Mieten.csv", rents);
    let flats: String = (1..=60).map(|n| format!("W{n:03};H{};{};{}\n", n % 3, n % 4 + 1, 40 + n)).collect();
    f.write("Wohnungen.csv", format!("Wohnung;Haus;Zimmer;Wohnfläche m²\n{flats}"));
    f.write("Haeuser.csv", "Haus;Name;Baujahr\nH0;Am Markt;1998\nH1;Am Tor;2004\nH2;Am Wall;1971\n");
    // More values than a table shows well are still better than no report.
    f.ok(&["vorschlag", "@p", "@Mieten.csv", "--mit-planung"]);
    assert!(f.read("p/berichte/mieten_bericht.yaml").contains("zeilen: [wohnung]\nspalten: monat\n"));
    assert!(f.0.join("p/planungen/mieten_planung.yaml").exists());
    let out = f.ok(&["vorschlag", "@p", "@Wohnungen.csv"]);
    assert!(f.read("p/merkmale/wohnung.yaml").contains("\nstammdaten: wohnungen\n") && out.contains("(zimmer, wohnflaeche_m2) zeigt noch kein Bericht"), "{out}");
    assert!(f.read("p/tabellen/wohnungen.yaml").contains("einheit: \"m²\", bezeichnung: \"Wohnfläche\""));
    f.ok(&["vorschlag", "@p", "@Haeuser.csv"]);
    // A year is no amount.
    assert!(f.read("p/tabellen/haeuser.yaml").contains("felder: [haeuser_name, baujahr]"));
    assert!(!f.0.join("p/planungen/haeuser_planung.yaml").exists());
    f.write("p/berichte/h.yaml", "bericht: h\nsicht: mieten_sicht\nzeilen: [haus]\nkennzahlen: [miete]\n");
    f.ok(&["ausfuehren", "@p"]);
    // Flats 1, 4, ... 58 twice: 2 * (20 * 400.5 + 590).
    assert!(f.ok(&["bericht", "@p", "h"]).contains("17.200,00"), "{}", f.ok(&["bericht", "@p", "h"]));

    // Taken in first, a list waits for what counts something by its things.
    let out = f.ok(&["vorschlag", "@r", "@Wohnungen.csv"]);
    assert!(out.contains("ist eine Liste, die 'wohnung' beschreibt"), "{out}");
    f.ok(&["vorschlag", "@r", "@Haeuser.csv"]);
    assert!(["sichten", "berichte", "planungen"].iter().all(|d| !f.0.join("r").join(d).exists()));
    f.ok(&["vorschlag", "@r", "@Mieten.csv"]);
    f.write("r/berichte/h.yaml", "bericht: h\nsicht: mieten_sicht\nzeilen: [haus]\nkennzahlen: [miete]\n");
    f.ok(&["ausfuehren", "@r"]);
    assert!(f.ok(&["bericht", "@r", "h"]).contains("17.200,00"));

    // Amounts per order do not describe it.
    f.write("Bons.csv", "Bon;Kasse;Betrag\nA1;K1;5,00\nA2;K1;6,00\nA3;K2;5,00\n");
    f.ok(&["vorschlag", "@q", "@Bons.csv"]);
    assert!(!f.read("q/merkmale/bon.yaml").contains("stammdaten"));
}

#[test]
fn figures_of_last_year_are_no_years() {
    let f = Folder::new("years");
    f.write("Umsatz.csv", "Kunde;Umsatz lfd. Jahr;Umsatz Vorjahr;Vorjahr;Baujahr\nK1;500;410;1990;1998\nK2;700;650;2010;2004\nK3;500;410;2005;1998\n");
    f.ok(&["vorschlag", "@p", "@Umsatz.csv"]);
    let table = f.read("p/tabellen/umsatz.yaml");
    assert!(["umsatz_lfd_jahr", "umsatz_vorjahr", "vorjahr"].iter().all(|n| table.contains(&format!("\n  {n}: {{typ:"))), "{table}");
    assert!(table.contains("felder: [baujahr]"), "{table}");
    // A heading that is nothing but the year is one, however it is written.
    f.write("Kurz.csv", "Kunde;Jahr;Menge\nK1;25;5\nK1;26;6\nK2;25;7\n");
    f.ok(&["vorschlag", "@q", "@Kurz.csv"]);
    assert!(f.read("q/tabellen/kurz.yaml").contains("[kunde, jahr]"));
    f.write("Zufall.csv", "Kunde;Umsatz lfd. Jahr;Baujahr\nK1;1900;1998\nK2;2010;2004\nK3;1850;1998\n");
    let said = f.ok(&["vorschlag", "@r", "@Zufall.csv"]);
    assert!(said.contains("In \"Umsatz lfd. Jahr\" sehen alle Zahlen wie Jahre aus") && !said.contains("In \"Baujahr\""), "{said}");
}

#[test]
fn values_that_meet_in_a_scenario_need_consent_too() {
    let f = sales();
    let file = "p/planungen/absatz_planung.yaml";
    f.change(file, "versionen: [plan]", "versionen: [plan]\nszenarien: {gut: plan}");
    f.change(file, "[produkt_nr, monat]", "[produkt_nr, region]");
    f.ok(&["ausfuehren", "@p"]);
    let put = |version, region: &str, new| {
        let p = Project::read(&f.0.join("p")).unwrap().0;
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        let key = vec![Some("0010".to_string()), Some(region.to_string())];
        enter(&p, &Entry { planning: "absatz_planung", version, key, seen: "", new, user: "ich" }, &Reach::All, &mut store).unwrap();
    };
    put("plan", "Nord", "5");
    put("gut/anna", "Süd", "3");
    f.change(file, "[produkt_nr, region]", "[produkt_nr]");
    let draft = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(draft.contains("2 geplante Werte fallen zu 1 zusammen, zum Beispiel 2 bei version gut in einem Entwurf, produkt_nr 0010."), "{draft}");
    assert!(!draft.contains("anna"), "{draft}");
    f.change(file, "[produkt_nr]", "[produkt_nr, region]");
    put("gut", "Süd", "4");
    f.change(file, "[produkt_nr, region]", "[produkt_nr]");
    assert!(f.app(&["ausfuehren", "@p"]).unwrap_err().contains("bei version gut, produkt_nr 0010."));
}

#[test]
fn a_changed_planning_loses_nothing_before_and_after_its_run() {
    let (f, file) = planned();
    let open = || (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
    // The data are older than the model: nothing may get into the columns by their place.
    f.change(file, "[produkt_nr, monat]", "[monat, produkt_nr]");
    {
        let (p, mut store) = open();
        let e = enter(&p, &Entry { planning: "absatz_planung", version: "plan", key: vec![Some("202701".into()), Some("0010".into())], seen: "100", new: "1", user: "ich" }, &Reach::All, &mut store);
        assert!(matches!(e, Err(Refused::Wrong(m)) if m.contains("Lade die Daten neu")));
    }

    // A value that the trait does not allow.
    let (f, file) = planned();
    f.write("p/merkmale/region.yaml", "merkmal: region\ntyp: text\nerlaubt: [Nord, Süd]\n");
    f.change(file, "merkmale: [produkt_nr, monat]", "merkmale: [produkt_nr, region, monat]\nbisher: {region: Nrod}");
    let typo = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(typo.contains("region: 'Nrod' ist nicht erlaubt, meinst du 'Nord'?"), "{typo}");

    // A filter on something that follows from the new trait.
    let f = sales();
    f.change(file, "[produkt_nr, monat]", "[produkt_nr, region]");
    f.ok(&["ausfuehren", "@p"]);
    {
        let (p, mut store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        enter(&p, &Entry { planning: "absatz_planung", version: "plan", key: vec![Some("0010".into()), Some("Nord".into())], seen: "", new: "1", user: "ich" }, &Reach::All, &mut store).unwrap();
    }
    f.change(file, "merkmale: [produkt_nr, region]", "merkmale: [monat, produkt_nr, region]\nfilter: {quartal: [20271]}");
    let hidden = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(hidden.contains("1 geplanter Wert von vorher stünde dort unter '(leer)', und das zeigt die Planung nicht"), "{hidden}");
    f.change(file, "filter:", "bisher: {monat: 202702}\nfilter:");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(plans(&f), ["202702 0010 Nord: 1"]);
}

#[test]
fn comments_of_a_planning_without_entries_move_as_well() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    let all = |said: Option<&str>| {
        let (p, mut store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        let m = mask(&p, "absatz_planung", "plan", &actual(&p, "absatz_planung", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
        let done = said.map(|said| comment("absatz_planung", "plan", &[Some("0010"), Some("202701")], said, &m, "ich", &mut store));
        (done, comments_in("absatz_planung", "plan", &m, store.database()).into_iter().map(|c| c.what).collect::<Vec<_>>())
    };
    assert_eq!(all(Some("eins")).1, ["[\"0010\",\"202701\"]"]);
    f.change("p/planungen/absatz_planung.yaml", "[produkt_nr, monat]", "[monat, produkt_nr]");
    {
        let (p, store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        assert!(actual(&p, "absatz_planung", store.database()).unwrap_err().contains("Lade die Daten neu"));
    }
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(all(None).1, ["[\"202701\",\"0010\"]"]);
}

/// Random changes of the `merkmale` of a planning with entries, a scenario and drafts, against a model.
mod carried {
    use super::*;
    use std::collections::BTreeMap;
    type Cell = BTreeMap<Vec<Option<String>>, i64>;
    const DIMS: [&str; 3] = ["produkt_nr", "region", "monat"];
    struct Rng(u64);
    impl Rng { fn below(&mut self, n: usize) -> usize { self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407); ((self.0 >> 33) % n as u64) as usize } }

    fn form(p: &Project, store: &Store, version: &str) -> Cell {
        let m = mask(p, "absatz_planung", version, &actual(p, "absatz_planung", store.database()).unwrap(), &Reach::All, store.database()).unwrap();
        let show = |v: &jssdb_types::Value| (*v != jssdb_types::Value::Null).then(|| v.to_string());
        let mut out = Cell::new();
        for (key, cells, _) in &m.lines {
            for (a, c) in m.across.iter().zip(cells) {
                if let Some(v) = c.plan.filter(|v| *v != 0) {
                    out.insert(key.iter().map(show).chain(m.column.as_ref().map(|_| show(a))).collect(), v);
                }
            }
        }
        out
    }
    /// Entries: version, value of each of DIMS, difference.
    type Entries = Vec<(String, [Option<String>; 3], i64)>;
    fn layers(v: &str) -> Vec<String> {
        let (b, d) = v.split_once('/').map_or((v, None), |(b, _)| (b, Some(v.to_string())));
        let mut l = match b { "gut" => vec!["plan".to_string(), "gut".into()], b => vec![b.to_string()] };
        l.extend(d); l
    }
    fn sums(e: &Entries, v: &str, by: &[usize]) -> Cell {
        let l = layers(v); let mut out = Cell::new();
        for (_, k, n) in e.iter().filter(|x| l.contains(&x.0)) { *out.entry(by.iter().map(|i| k[*i].clone()).collect()).or_default() += n; }
        out.retain(|_, n| *n != 0); out
    }
    /// Values that somebody sees in a version and that become one.
    fn meets(e: &Entries, v: &str, old: &[usize], new: &[usize]) -> usize {
        let both: Vec<usize> = (0..3).filter(|i| old.contains(i) || new.contains(i)).collect();
        let mut n: BTreeMap<Vec<Option<String>>, usize> = BTreeMap::new();
        for k in sums(e, v, &both).into_keys() { *n.entry(new.iter().map(|i| k[both.iter().position(|b| b == i).unwrap()].clone()).collect()).or_default() += 1; }
        n.into_values().filter(|n| *n > 1).sum()
    }
    #[test]
    fn nothing_is_lost_or_added_up_without_asking() {
        let env = |n: &str, or: u64| std::env::var(n).ok().and_then(|s| s.parse().ok()).unwrap_or(or);
        let (mut agreed, mut refused, mut plain) = (0, 0, 0);
        let first = env("SEED", 1) * 1000;
        for seed in first + 1..=first + env("RUNS", 40) {
            let mut r = Rng(seed * 7919); let f = sales(); let file = "p/planungen/absatz_planung.yaml";
            let text = f.read(file); let text = text.replace("versionen: [plan]", "versionen: [plan, forecast]\nszenarien: {gut: plan}"); assert!(text.contains("szenarien"), "{text}");
            let write = |by: &[usize], more: &str| f.write(file, text.replace("merkmale: [produkt_nr, monat]", &format!("merkmale: [{}]{more}", by.iter().map(|i| DIMS[*i]).collect::<Vec<_>>().join(", "))));
            let mut by = vec![0, 2]; write(&by, ""); f.ok(&["ausfuehren", "@p"]);
            let mut all: Entries = Vec::new();
            let versions = ["plan", "forecast", "gut", "plan/ich", "gut/ich"];
            for _ in 0..14 {
                {
                    let p = Project::read(&f.0.join("p")).unwrap().0; let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
                    for _ in 0..r.below(6) {
                        let v = versions[r.below(5)]; let now = form(&p, &store, v);
                        let pick = [Some(["0010", "0020", "0030"][r.below(3)]), [Some("Nord"), Some("Süd"), None][r.below(3)], Some(["202701", "202702", "202703"][r.below(3)])];
                        let mut key: Vec<Option<String>> = by.iter().map(|i| pick[*i].map(String::from)).collect();
                        if !now.is_empty() && r.below(2) == 0 { key = now.keys().nth(r.below(now.len())).unwrap().clone(); }
                        let (seen, new) = (now.get(&key).copied().unwrap_or(0), if r.below(3) == 0 { 0 } else { r.below(9) as i64 });
                        let (s, n) = (if seen == 0 { String::new() } else { seen.to_string() }, new.to_string());
                        enter(&p, &Entry { planning: "absatz_planung", version: v, key: key.clone(), seen: &s, new: &n, user: "ich" }, &Reach::All, &mut store).unwrap_or_else(|e| panic!("seed {seed} {v} {key:?} {seen} {new}: {e:?}"));
                        let mut full = [None, None, None]; by.iter().zip(key).for_each(|(i, k)| full[*i] = k);
                        if new != seen { all.push((v.into(), full, new - seen)); }
                    }
                }
                let mut next: Vec<usize> = (0..3).filter(|_| r.below(3) > 0).collect(); if next.is_empty() { next.push(r.below(3)) }
                if r.below(2) == 0 { next.reverse() }
                write(&next, "");
                let met: Vec<(&str, usize)> = versions.iter().map(|v| (*v, meets(&all, v, &by, &next))).filter(|m| m.1 > 0).collect();
                match f.app(&["ausfuehren", "@p"]) {
                    Ok(_) => {
                        assert!(met.is_empty(), "seed {seed} {by:?} -> {next:?}: {met:?} were added up without asking");
                        plain += 1;
                    }
                    Err(e) => {
                        assert!(e.contains("entfallen: ["), "seed {seed}: {e}"); refused += 1;
                        assert!(!met.is_empty(), "seed {seed} {by:?} -> {next:?}: {e}");
                        if r.below(2) == 0 { write(&by, ""); f.ok(&["ausfuehren", "@p"]); next = by.clone(); } else {
                            let gone: Vec<&str> = by.iter().filter(|i| !next.contains(i)).map(|i| DIMS[*i]).collect();
                            write(&next, &format!("\nentfallen: [{}]", gone.join(", "))); f.ok(&["ausfuehren", "@p"]); agreed += 1;
                        }
                    }
                }
                by = next;
                let p = Project::read(&f.0.join("p")).unwrap().0; let store = Store::open(f.0.join("p/datenbank")).unwrap();
                for v in versions { assert_eq!(form(&p, &store, v), sums(&all, v, &by), "seed {seed} {v} {by:?}"); }
            }
        }
        assert!(plain > 0 && refused > 0 && agreed > 0);
    }
}

#[test]
fn a_model_that_is_newer_than_its_data_says_so() {
    let (f, file) = planned();
    f.write("p/berichte/plan.yaml", "bericht: plan\nsicht: absatz_sicht\nzeilen: [produkt_nr]\nkennzahlen: [menge]\nplan: {absatz_planung: [plan]}\n");
    assert!(f.ok(&["bericht", "@p", "plan"]).contains("103"));
    let form = || {
        let (p, store) = (Project::read(&f.0.join("p")).unwrap().0, Store::open(f.0.join("p/datenbank")).unwrap());
        actual(&p, "absatz_planung", store.database()).map(|_| ())
    };
    let report = || f.app(&["bericht", "@p", "plan"]);
    f.change(file, "[produkt_nr, monat]", "[produkt_nr, region, monat]");
    for e in [form().unwrap_err(), report().unwrap_err()] {
        assert!(e.contains("die Merkmale dieser Planung wurden geändert") && e.contains("'Modell und Daten laden'") && !e.contains("unknown"), "{e}");
    }
    f.ok(&["ausfuehren", "@p"]);
    assert!(form().is_ok() && report().unwrap().contains("103"));

    // The same for a new field that only the model knows.
    f.write("p/merkmale/kanal.yaml", "merkmal: kanal\ntyp: text\n");
    f.change("p/tabellen/absatz.yaml", "felder: [produktname, monat]", "felder: [produktname, monat, kanal]");
    f.change("p/umrechnungen/absatz.sql", "SELECT", "SELECT 'x' AS kanal,");
    f.write("p/berichte/plan.yaml", "bericht: plan\nsicht: absatz_sicht\nzeilen: [kanal]\nkennzahlen: [menge]\n");
    let e = report().unwrap_err();
    assert!(e.contains("'kanal' fehlt noch in den Daten, weil das Modell seit dem letzten Laden geändert wurde"), "{e}");
    f.ok(&["ausfuehren", "@p"]);
    report().unwrap();
}

#[test]
fn a_number_with_the_other_decimal_sign_is_not_a_thousand_times_as_much() {
    let f = Folder::new("sign");
    f.write("g.csv", "Artikel;Preis;Gewicht kg;Umsatz\nA;12,50;0.750;1.234\nB;3,20;1.250;2.500\n");
    let out = f.ok(&["vorschlag", "@p", "@g.csv"]);
    assert!(out.contains("In der Spalte \"Gewicht kg\" ist das Dezimalzeichen anscheinend ein Punkt, in der übrigen Datei ein Komma"), "{out}");
    assert!(out.contains("Zahlen wie 1.234 in der Spalte \"Umsatz\" sind mehrdeutig. Ich nehme ein Komma als Dezimalzeichen an, 1.234 ist also 1234."), "{out}");
    // A table that expects numbers there sets the line aside instead of taking 750.
    f.change("p/tabellen/g_roh.yaml", "gewicht_kg: {typ: \"text\"", "gewicht_kg: {typ: \"dezimal(15,3)\"");
    f.write("p/daten/g.csv", "Artikel;Preis;Gewicht kg;Umsatz\nA;12,50;0.750;1.234\nB;3,20;1,250;2.500\n");
    f.write("p/umrechnungen/g.sql", "SELECT \"artikel\", \"preis\", \"umsatz\" FROM \"g_roh\"\n");
    let t = f.read("p/tabellen/g.yaml").lines().filter(|l| !l.contains("gewicht_kg")).collect::<Vec<_>>().join("\n");
    f.write("p/tabellen/g.yaml", t);
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("'0.750' ist kein Wert vom Typ dezimal(15,3)"), "{e}");
}

#[test]
fn what_stands_beside_months_counts_only_once() {
    let f = Folder::new("beside");
    f.write("kosten_2026.csv", "Stelle;Jan;Feb;Mrz;Budget;Gesamt\n0100;1,50;2,50;3,00;8,00;7,00\n0200;4,00;5,00;;20,00;9,00\n");
    let out = f.ok(&["vorschlag", "@p", "@kosten_2026.csv"]);
    assert!(out.contains("Die Spalte \"Gesamt\" ist die Summe der Monate. Ich lasse sie weg") && out.contains("Die Spalte \"Budget\" steht neben den Monaten"), "{out}");
    f.ok(&["ausfuehren", "@p"]);
    let report = f.ok(&["bericht", "@p", "kosten_bericht"]);
    assert!(report.contains("Gesamt: budget 28,00, wert 16,00") && !report.contains("gesamt"), "{report}");
}

#[test]
fn a_lost_table_does_not_come_back_smaller_in_silence() {
    let f = sales();
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/daten/absatz.csv", "Region;Produkt-Nr;Produktname;Buchungsdatum;Menge;Umsatz (€)\nOst;0010;Schraube;05.01.2027;7;2,00\n");
    f.ok(&["ausfuehren", "@p"]);
    let lose = || {
        let mut s = Store::open(f.0.join("p/datenbank")).unwrap();
        s.drop_table("absatz_roh").unwrap();
    };
    lose();
    let e = f.app(&["ausfuehren", "@p"]).unwrap_err();
    assert!(e.contains("absatz_roh: die Tabelle fehlt in der Datenbank. Sie hatte 7 Zeilen aus 2 Lieferungen. Aus dem, was noch da ist, kommen 1 aus 1,"), "{e}");
    let e = f.app(&["ausfuehren", "@p", "--neu"]).unwrap_err();
    assert!(e.contains("die Tabelle fehlt in der Datenbank"), "{e}");
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz"), ["7"]);
    f.ok(&["ausfuehren", "@p", "--tabelle", "absatz_roh"]);
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz"), ["1"]);
    // All of it is there, so nobody has to be asked.
    lose();
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT COUNT(*) FROM absatz"), ["1"]);
}

#[test]
fn untidy_files_are_understood_or_asked_about() {
    let propose = |name: &str, text: &str| {
        let f = Folder::new(name);
        f.write("p/daten/posten.csv", text);
        let out = f.ok(&["vorschlag", "@p", "@p/daten/posten.csv"]);
        (f, out)
    };
    let (f, _) = propose("untidy-sap", "Konto;Datum;Betrag\n0001;01.02.26;100,00-\n0002;15.02.98;1 250,50\n0003;16.02.26;+1,5\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT SUM(betrag), MIN(datum) FROM posten"), ["1152.00|1998-02-15"]);

    let (f, out) = propose("untidy-codes", "Kunde;Telefon;Artikel;Code\nA;+49 170 123 456;123 456;100-\nB;+49 171 222 333;123 457;200-\n");
    assert_eq!(out.matches("Ich nehme sie als Text").count(), 3, "{out}");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT telefon, artikel, code FROM posten_roh ORDER BY telefon LIMIT 1"), ["+49 170 123 456|123 456|100-"]);

    let (f, out) = propose("untidy-sum", "Artikel;Menge;Betrag\nA;1;1,50\nB;2;2,50\nSumme;3;4,00\n");
    assert!(out.contains("Zeile 4 ist wohl die Summe der anderen"), "{out}");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT COUNT(*), SUM(betrag) FROM posten"), ["2|4.00"]);

    for (name, column) in [("euro", "1.250,50 €\n2,00 €"), ("percent", "12,5 %\n7 %"), ("none", "1,50\nn/a\n2,50"), ("days", "01.02.2026\n2026-02-15")] {
        let lines: String = column.lines().enumerate().map(|(i, v)| format!("K{i};{v};{i}\n")).collect();
        let (_, out) = propose(name, &format!("Kunde;Wert;Menge\n{lines}"));
        assert!(out.contains("In \"Wert\" stehen vor allem Zahlen oder Daten"), "{name}: {out}");
    }
    let (_, out) = propose("codes", "Kunde;Ort;Menge\n00012;01067;1\n00013;80331;2\n");
    assert!(!out.contains("vor allem Zahlen"), "{out}");
}
