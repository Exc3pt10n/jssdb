//! Relations that hold from one day to another, with made-up tables as SAP delivers them: units (O),
//! positions (S), jobs (C), persons (P) and qualifications (Q). All names are invented. The numbers
//! were worked out by hand from the files in `hrp/daten`.

use jssdb_persist::Store;
use jssdb_platform::{Choice, Limit, Project, Reach, Rights, chosen, run_report, values};
use jssdb_types::time::parse_date;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Hr(PathBuf);

impl Hr {
    fn new() -> Hr {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let to = std::env::temp_dir().join(format!("jssdb-hrp-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        let _ = fs::remove_dir_all(&to);
        copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/hrp"), &to);
        Hr(to)
    }
    fn write(&self, file: &str, text: &str) {
        fs::write(self.0.join(file), text).unwrap();
    }
    fn change(&self, file: &str, from: &str, to: &str) {
        let text = fs::read_to_string(self.0.join(file)).unwrap();
        assert!(text.contains(from), "{file} lacks {from}:\n{text}");
        self.write(file, &text.replacen(from, to, 1));
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut out = Vec::new();
        let args = [args[0].to_string(), self.0.display().to_string()].into_iter().chain(args[1..].iter().map(|a| a.to_string()));
        jssdb_platform::run(&args.collect::<Vec<_>>(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn loaded() -> Hr {
        let f = Hr::new();
        f.app(&["ausfuehren"]).unwrap();
        f
    }
    fn open(&self) -> (Project, Store) {
        (Project::read(&self.0).unwrap().0, Store::open(self.0.join("datenbank")).unwrap())
    }
}

impl Drop for Hr {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy(&e.path(), &to) } else { let _ = fs::copy(e.path(), to).unwrap(); }
    }
}

/// Unit, required and met, in short: `11 4/3` is unit 50000011.
fn by_unit(p: &Project, on: &str, reach: &Reach, more: Choice, store: &Store) -> String {
    let choice = Choice { rows: Some(vec!["orgeinheit".into()]), day: parse_date(on), ..more };
    let mut r = chosen(p, "luecken", &choice).unwrap();
    r.measures.truncate(2);
    let text = run_report(p, &r, reach, store.database()).unwrap().to_text();
    let line = |l: &str| {
        let words: Vec<_> = l.split_whitespace().collect();
        format!("{} {}/{}", &words[0][6..], words[words.len() - 2], words[words.len() - 1])
    };
    text.lines().skip(1).map(line).collect::<Vec<_>>().join(", ")
}

#[test]
fn a_chain_counts_only_while_all_its_links_do() {
    let f = Hr::loaded();
    let (p, store) = f.open();
    let on = |day: &str| by_unit(&p, day, &Reach::All, Choice::default(), &store);
    // Nobody is there before the first relation begins.
    assert_eq!(on("2019-12-31"), "");
    assert_eq!(on("2026-03-31"), "10 1/1, 11 4/3, 12 2/1");
    // Safety training of 1002 has ended.
    assert_eq!(on("2026-04-01"), "10 1/1, 11 4/2, 12 2/1");
    // 1003 held the position until 30 April, 1004 holds it and another one from 1 June.
    assert_eq!(on("2026-04-30"), "10 1/1, 11 4/2, 12 2/1");
    assert_eq!(on("2026-05-01"), "10 1/1, 11 2/1, 12 2/1");
    assert_eq!(on("2026-05-31"), "10 1/1, 11 2/1, 12 2/1");
    assert_eq!(on("2026-06-01"), "10 1/1, 11 4/3, 12 2/1, 20 1/1");
    // The level of 1005 is high enough from 15 August.
    assert_eq!(on("2026-08-14"), "10 1/1, 11 4/3, 12 2/1, 20 1/1");
    assert_eq!(on("2026-08-15"), "10 1/1, 11 4/3, 12 2/2, 20 1/1");
    // A position requires something more, and a licence ends.
    assert_eq!(on("2026-09-01"), "10 1/1, 11 4/3, 12 2/2, 20 2/2");
    assert_eq!(on("2026-11-01"), "10 1/1, 11 4/3, 12 2/2, 20 2/1");
}

#[test]
fn a_course_shows_the_same_as_each_of_its_days() {
    let f = Hr::loaded();
    f.change("berichte/verlauf.yaml", "berechnet:\n  luecken: {formel: verlangt - erfuellt, nachkommastellen: 0, bezeichnung: Lücken}\n  grad", "berechnet:\n  grad");
    f.change("berichte/verlauf.yaml", "schritt: monat, anzahl: 12", "schritt: quartal, anzahl: 4");
    let out = f.app(&["bericht", "verlauf", "--stichtag", "2026-11-15"]).unwrap();
    let lines: Vec<Vec<&str>> = out.lines().map(|l| l.split_whitespace().collect()).collect();
    let days: Vec<_> = lines[0].iter().filter(|w| w.starts_with("2026")).step_by(3).copied().collect();
    assert_eq!(days, ["2026-03-31", "2026-06-30", "2026-09-30", "2026-11-15"]);
    let sum = lines.last().unwrap().join(" ");
    assert_eq!(sum, "Summe 7 5 71,4 8 6 75,0 9 8 88,9 9 7 77,8");
    // Nothing is added up over days, so the total is that of the day itself.
    let (p, store) = f.open();
    let r = chosen(&p, "verlauf", &Choice { day: parse_date("2026-11-15"), ..Choice::default() }).unwrap().total();
    let total = run_report(&p, &r, &Reach::All, store.database()).unwrap().to_text();
    assert_eq!(total.lines().last().unwrap().split_whitespace().collect::<Vec<_>>(), ["Summe", "9", "7", "77,8"]);
    // The days cannot be rows, and without them it is an ordinary report.
    let rows = Choice { rows: Some(vec!["stichtag".into()]), ..Choice::default() };
    assert!(chosen(&p, "verlauf", &rows).unwrap_err().contains("nur in den Spalten"));
    let other = Choice { column: Some(Some("stelle".into())), ..Choice::default() };
    assert_eq!(chosen(&p, "verlauf", &other).unwrap().course, None);
}

#[test]
fn units_move_and_change_their_names() {
    let f = Hr::loaded();
    let show = |day: &str| f.app(&["bericht", "qualifikationen", "--stichtag", day]).unwrap();
    let has = |text: &str, line: &str| assert!(text.lines().any(|l| l.split_whitespace().collect::<Vec<_>>().join(" ").starts_with(line)), "{line} in\n{text}");
    let before = show("2026-06-30");
    // Persons, required, met. One person works in both units and is still one.
    has(&before, "50000001 Muster Werke 4 8 6");
    has(&before, "50000010 Produktion 4 7 5");
    has(&before, "50000020 Lager 1 1 1");
    has(&before, "Summe 4 8 6");
    let after = show("2026-07-01");
    has(&after, "50000010 Produktion 3 5 4");
    has(&after, "50000020 Logistik 2 3 2");
    has(&after, "Summe 4 8 6");
    // A vacant position stays in the report, and a person with two of them has both shares.
    let positions = f.app(&["bericht", "besetzungen", "--stichtag", "2026-05-31"]).unwrap();
    assert!(positions.contains("50001003 Montageplatz 2      (leer)                   0,00"), "{positions}");
    let positions = f.app(&["bericht", "besetzungen", "--stichtag", "2026-06-01"]).unwrap();
    assert!(positions.contains("00001004 Winter          60,00") && positions.contains("00001004 Winter          40,00"), "{positions}");
}

#[test]
fn managers_see_their_units_of_today_on_every_day() {
    let f = Hr::loaded();
    let (p, store) = f.open();
    let on = |user: &str, day: &str| {
        let reach = Rights::of(&p, &["leitung".into()], user, store.database()).report(&p, "luecken");
        by_unit(&p, day, &reach, Choice::default(), &store)
    };
    // The paint shop belongs to logistics since July. Who leads it today sees its past, too.
    assert_eq!(on("berg", "2026-12-01"), "10 1/1, 11 4/3");
    assert_eq!(on("berg", "2026-05-15"), "10 1/1, 11 2/1");
    assert_eq!(on("Winter", "2026-12-01"), "12 2/2, 20 2/1");
    assert_eq!(on("winter", "2026-05-15"), "12 2/1");
    // Neither whoever leads nothing, nor somebody unknown, nor somebody without a name.
    for user in ["sommer", "niemand", ""] {
        assert_eq!(on(user, "2026-03-31"), "", "{user}");
    }

    // An attribute that changes over time counts as it is today, whatever day is shown.
    let named = |unit: &str| {
        let text = format!("rolle: x\nberichte: alle\nwerte: {{orgeinheit_name: [{unit}]}}\n");
        f.write("rollen/x.yaml", &text);
        let p = Project::read(&f.0).unwrap().0;
        let reach = Rights::of(&p, &["x".into()], "", store.database()).report(&p, "luecken");
        by_unit(&p, "2026-06-15", &reach, Choice::default(), &store)
    };
    assert_eq!((named("Logistik"), named("Lager")), ("20 1/1".into(), String::new()));

    // A node in the role itself, a single unit, and one that does not exist.
    let node = |unit: &str| {
        f.write("rollen/x.yaml", &format!("rolle: x\nberichte: alle\nwerte: {{organisation: [\"{unit}\"]}}\n"));
        let p = Project::read(&f.0).unwrap().0;
        by_unit(&p, "2026-12-01", &Rights::of(&p, &["x".into()], "", store.database()).report(&p, "luecken"), Choice::default(), &store)
    };
    assert_eq!([node("50000001"), node("50000012"), node("50000099")], ["10 1/1, 11 4/3, 12 2/2, 20 2/1", "12 2/2", ""]);
}

#[test]
fn long_lists_of_units_do_not_double_anything() {
    let f = Hr::new();
    // 300 more units below production, some also without a parent of their own in the list.
    let mut text = fs::read_to_string(f.0.join("daten/HRP1001.csv")).unwrap();
    for i in 0..300 {
        text.push_str(&format!("O;50000010;01;B;002;1;;20200101;99991231;O;{};0.00;\n", 51_000_000 + i));
    }
    f.write("daten/HRP1001.csv", &text);
    // The lists are tables of their own, which must not get in the way of any name in the project.
    f.change("sichten/abgleich.yaml", "kennzahlen:", "kennzahlen:\n  wert: {typ: ganzzahl}");
    f.change("sichten/abgleich.sql", "1 AS personen", "1 AS personen, 1 AS wert");
    f.app(&["ausfuehren"]).unwrap();
    let (p, store) = f.open();
    let reach = |roles: &[&str]| {
        let roles: Vec<String> = roles.iter().map(|r| r.to_string()).collect();
        Rights::of(&p, &roles, "berg", store.database()).report(&p, "luecken")
    };
    let Reach::Some(roles) = reach(&["leitung"]) else { panic!("limited") };
    assert_eq!(roles[0][0].1.len(), 302);
    assert_eq!(by_unit(&p, "2026-12-01", &reach(&["leitung"]), Choice::default(), &store), "10 1/1, 11 4/3");
    let filter = Choice { filters: vec![("organisation".into(), Limit::Values(vec![("50000010".into(), 0)]))], ..Choice::default() };
    assert_eq!(by_unit(&p, "2026-12-01", &Reach::All, filter, &store), "10 1/1, 11 4/3");
}

#[test]
fn readers_filter_by_units_with_all_that_is_below() {
    let f = Hr::loaded();
    let (p, store) = f.open();
    let filter = |nodes: &[&str]| Choice {
        filters: vec![("organisation".into(), Limit::Values(nodes.iter().map(|n| (n.to_string(), 0)).collect()))],
        ..Choice::default()
    };
    let on = |day: &str, nodes: &[&str]| by_unit(&p, day, &Reach::All, filter(nodes), &store);
    // The tree is that of the day that is shown.
    assert_eq!(on("2026-06-30", &["50000010"]), "10 1/1, 11 4/3, 12 2/1");
    assert_eq!(on("2026-07-01", &["50000010"]), "10 1/1, 11 4/3");
    assert_eq!(on("2026-07-01", &["50000011", "50000020"]), "11 4/3, 12 2/1, 20 1/1");
    assert_eq!(on("2026-07-01", &["gibt es nicht"]), "");

    let day = parse_date("2026-07-01");
    let (nodes, more) = values(&p, "luecken", "organisation", day, &Reach::All, store.database()).unwrap();
    let shown: Vec<_> = nodes.iter().map(|(n, t)| format!("{n}={}", t.replace('\u{a0}', "."))).collect();
    assert_eq!(shown, [
        "50000001=50000001 Muster Werke", "50000010=...50000010 Produktion", "50000011=......50000011 Montage",
        "50000020=...50000020 Logistik", "50000012=......50000012 Lackiererei",
    ]);
    assert!(!more);
    // Whoever leads one unit does not learn of the others.
    let reach = Rights::of(&p, &["leitung".into()], "winter", store.database()).report(&p, "luecken");
    let (nodes, _) = values(&p, "luecken", "organisation", day, &reach, store.database()).unwrap();
    assert_eq!(nodes.iter().map(|n| n.0.as_str()).collect::<Vec<_>>(), ["50000001", "50000020", "50000012"]);

    let range = Choice { filters: vec![("organisation".into(), Limit::Range(Some(("5".into(), 0)), None))], ..Choice::default() };
    let r = chosen(&p, "luecken", &range).unwrap();
    assert!(run_report(&p, &r, &Reach::All, store.database()).unwrap_err().contains("filtert man mit Knoten"));
}

#[test]
fn a_fixed_day_stays_and_mistakes_are_named() {
    let f = Hr::loaded();
    f.change("berichte/luecken.yaml", "stichtag: waehlbar", "stichtag: 2026-05-15");
    let (p, store) = f.open();
    let e = chosen(&p, "luecken", &Choice { day: Some(0), ..Choice::default() }).unwrap_err();
    assert_eq!(e, "der Stichtag dieses Berichts steht fest");
    drop(store);
    // The overview lets readers choose, but one of its reports does not.
    f.change("tabellen/beziehungen.yaml", "bis: gueltig_bis}", "bis: ziel}");
    f.change("sichten/abgleich.sql", "1 AS verlangt,", "1.5 AS verlangt, 1 AS zuviel,");
    f.change("sichten/besetzung.sql", "WHERE os", "WHERE :tag = os.gueltig_ab AND os");
    f.change("berichte/verlauf.yaml", "schritt: monat, anzahl: 12", "schritt: monat, anzahl: 1");
    f.change("rollen/leitung.yaml", "aus: zustaendig", "aus: personen");
    f.write("sichten/roh.sql", "SELECT person FROM pa0002_roh");
    f.write("sichten/roh.yaml", "sicht: roh\naus: sichten/roh.sql\nmerkmale: [person]\n");
    f.write("sichten/jetzt.sql", "SELECT person FROM personen WHERE gueltig_ab <= CURRENT_DATE");
    f.write("sichten/jetzt.yaml", "sicht: jetzt\naus: sichten/jetzt.sql\nmerkmale: [person]\n");
    let e = f.app(&["pruefen"]).unwrap_err();
    for want in [
        "sichten/jetzt.sql:1: die Sicht fragt nach der aktuellen Zeit. Nimm ':stichtag'",
        "uebersichten/qualifikation.yaml:9: der Bericht 'luecken' braucht auch 'stichtag: waehlbar'",
        "tabellen/beziehungen.yaml:8: 'gilt' braucht Merkmale vom Typ datum, 'ziel' ist es nicht",
        "sichten/abgleich.sql:1: 'verlangt' muss vom Typ ganzzahl sein, nicht gleitkomma",
        "sichten/abgleich.sql:1: die Abfrage liefert 'zuviel', das in der Sicht weder in 'merkmale' noch in 'kennzahlen' steht",
        "sichten/besetzung.sql:6: ':tag' gibt es hier nicht, nur ':stichtag'",
        "berichte/verlauf.yaml:5: 'anzahl' muss eine Zahl von 2 bis 120 sein",
        "rollen/leitung.yaml:3: 'personen' braucht die Merkmale 'nutzer' (Typ text) und 'orgeinheit'",
        "sichten/roh.sql:1: die Sicht liest die Rohdaten 'pa0002_roh'",
    ] {
        assert!(e.contains(want), "{want}\n{e}");
    }
}

#[test]
fn a_complete_extract_replaces_the_one_before() {
    let f = Hr::loaded();
    let count = |text: &str| fs::read_to_string(f.0.join(text)).unwrap().lines().count() - 1;
    let first = fs::read_to_string(f.0.join("daten/HRP1001.csv")).unwrap();
    // SAP ends a relation by changing its last day, and here another one was deleted.
    let ended = first.replace("S;50001004;01;A;008;1;;20200101;99991231", "S;50001004;01;A;008;1;;20200101;20260630");
    let shorter: String = ended.split_inclusive('\n').filter(|l| !l.starts_with("S;50001002;01;A;008;1")).collect();
    assert_eq!(first.lines().count(), shorter.lines().count() + 1);
    let show = |day: &str| {
        let (p, store) = f.open();
        by_unit(&p, day, &Reach::All, Choice::default(), &store)
    };
    f.write("daten/HRP1001.csv", &shorter);
    let out = f.app(&["ausfuehren"]).unwrap();
    assert!(out.contains("Lieferung 2 ersetzt die vorherige: daten/HRP1001.csv"), "{out}");
    assert_eq!(count("daten/HRP1001.csv"), f.open().1.database().table("hrp1001_roh").unwrap().rows());
    assert_eq!((show("2026-06-30"), show("2026-12-01")), ("10 1/1, 11 2/2, 12 2/1, 20 1/1".into(), "10 1/1, 11 2/2, 20 2/1".into()));
    assert!(f.app(&["ausfuehren"]).unwrap().contains("die Datei ist unverändert"));
    // An older extract that comes back counts again.
    f.write("daten/HRP1001.csv", &first);
    assert!(f.app(&["ausfuehren"]).unwrap().contains("Lieferung 3 ersetzt"));
    assert_eq!(show("2026-12-01"), "10 1/1, 11 4/3, 12 2/2, 20 2/1");
    // An empty one is more likely a mistake.
    f.write("daten/HRP1001.csv", first.lines().next().unwrap());
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("würde alles in hrp1001_roh löschen"));
    assert_eq!(show("2026-12-01"), "10 1/1, 11 4/3, 12 2/2, 20 2/1");
    // Without a file everything stays, as long as nothing has to be read again.
    fs::remove_file(f.0.join("daten/HRP1001.csv")).unwrap();
    f.app(&["ausfuehren"]).unwrap();
    f.change("tabellen/hrp1001_roh.yaml", "status:", "status2: {typ: text, spalte: ISTAT}\n  status:");
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("deshalb wird die Datei noch einmal gebraucht"));

    // Of several files the last one by name counts.
    let f = Hr::new();
    f.change("tabellen/hrp1001_roh.yaml", "HRP1001.csv", "HRP1001_*.csv");
    fs::remove_file(f.0.join("daten/HRP1001.csv")).unwrap();
    f.write("daten/HRP1001_2026-11.csv", &first);
    f.write("daten/HRP1001_2026-12.csv", &shorter);
    f.app(&["ausfuehren"]).unwrap();
    let (p, store) = f.open();
    assert_eq!(by_unit(&p, "2026-12-01", &Reach::All, Choice::default(), &store), "10 1/1, 11 2/2, 20 2/1");
}

#[test]
fn a_course_counts_persons_for_each_day_alone() {
    let f = Hr::loaded();
    f.change("berichte/verlauf.yaml", "kennzahlen: [verlangt, erfuellt]", "kennzahlen: [personen, verlangt, soll_stufe]");
    f.change("berichte/verlauf.yaml", "berechnet:", "berechnet_alt:");
    let text = fs::read_to_string(f.0.join("berichte/verlauf.yaml")).unwrap();
    let keep = |l: &&str| !l.starts_with("berechnet") && !l.starts_with("  ") && !l.starts_with("diagramm");
    f.write("berichte/verlauf.yaml", &text.lines().filter(keep).collect::<Vec<_>>().join("\n"));
    let (p, store) = f.open();
    let day = parse_date("2026-11-15");
    // Once computed by the database for each line, once from what stands behind the nodes.
    for rows in [vec!["orgeinheit"], vec!["orgeinheit", "stelle"], vec!["organisation"], vec!["person", "qualifikation"]] {
        let choice = Choice { rows: Some(rows.iter().map(|r| r.to_string()).collect()), day, ..Choice::default() };
        let course = run_report(&p, &chosen(&p, "verlauf", &choice).unwrap(), &Reach::All, store.database()).unwrap();
        assert_eq!(course.across.len(), 12);
        let mut seen = 0;
        for (at, on) in course.across.iter().enumerate() {
            let jssdb_types::Value::Int64(on) = on else { panic!("{on:?}") };
            // Names and the tree are those of the last day in the course.
            if rows == ["organisation"] && *on < parse_date("2026-07-01").unwrap() {
                continue;
            }
            let mut one = chosen(&p, "verlauf", &Choice { day: Some(*on), ..choice.clone() }).unwrap();
            (one.course, one.column) = (None, None);
            let one = run_report(&p, &one, &Reach::All, store.database()).unwrap();
            for (i, (key, cells)) in one.lines.iter().enumerate() {
                // A unit can be a node and, below it, a value of its own.
                let same = one.lines[..i].iter().filter(|l| l.0 == *key).count();
                let Some((_, all)) = course.lines.iter().filter(|l| l.0 == *key).nth(same) else { panic!("{key:?} on {on}") };
                assert_eq!(&all[at * 3..][..3], &cells[..], "{rows:?} {key:?} on {on}");
                seen += 1;
            }
        }
        assert!(seen > 30, "{seen}");
    }
}

#[test]
fn a_view_can_follow_relations_over_any_number_of_steps() {
    let f = Hr::loaded();
    f.write("merkmale/oben.yaml", "merkmal: oben\ntyp: text\n");
    f.write("sichten/unterstellt.yaml", "sicht: unterstellt\naus: sichten/unterstellt.sql\nmerkmale: [oben, orgeinheit]\nkennzahlen:\n  stufen: {typ: ganzzahl}\n");
    f.write("sichten/unterstellt.sql", "WITH RECURSIVE unter(oben, orgeinheit, stufen) AS (
      SELECT objekt, ziel, 1 FROM beziehungen WHERE objekt_typ = 'O' AND richtung = 'B' AND art = '002'
      UNION SELECT u.oben, b.ziel, u.stufen + 1 FROM unter AS u JOIN beziehungen AS b
        ON b.objekt = u.orgeinheit AND b.objekt_typ = 'O' AND b.richtung = 'B' AND b.art = '002')
      SELECT * FROM unter");
    f.write("berichte/unter.yaml", "bericht: unter\nsicht: unterstellt\nstichtag: waehlbar\nzeilen: [oben, orgeinheit]\nkennzahlen: [stufen]\n");
    let show = |day: &str| {
        let text = f.app(&["bericht", "unter", "--stichtag", day]).unwrap();
        let line = |l: &str| { let w: Vec<_> = l.split_whitespace().collect(); format!("{}>{}:{}", &w[0][6..], &w[1][6..], w[w.len() - 1]) };
        text.lines().skip(1).filter(|l| !l.starts_with("Gesamt: ")).map(line).collect::<Vec<_>>().join(" ")
    };
    // Unit 12 moves from 10 to 20 on the first of July.
    assert_eq!(show("2026-06-30"), "01>10:1 01>11:2 01>12:2 01>20:1 10>11:1 10>12:1");
    assert_eq!(show("2026-07-01"), "01>10:1 01>11:2 01>12:2 01>20:1 10>11:1 20>12:1");
}

#[test]
fn what_has_ended_is_gone_even_if_the_key_has_no_day() {
    let f = Hr::new();
    // Only one state of each unit and node: 50000020 lost its name, and 50000012 its place, at the end of June.
    f.change("tabellen/orgeinheiten.yaml", "[orgeinheit, gueltig_ab]", "[orgeinheit]");
    f.change("tabellen/orgeinheiten.yaml", "felder: [", "felder: [gueltig_ab, ");
    f.change("umrechnungen/orgeinheiten.sql", "WHERE ", "WHERE name <> 'Logistik' AND ");
    f.change("tabellen/organisation_baum.yaml", "[knoten, gueltig_ab]", "[knoten]");
    f.change("tabellen/organisation_baum.yaml", "felder: [", "felder: [gueltig_ab, ");
    f.change("umrechnungen/organisation_baum.sql", "WHERE ", "WHERE gueltig_ab < DATE '2026-07-01' AND ");
    f.app(&["ausfuehren"]).unwrap();
    f.write("rollen/lager.yaml", "rolle: lager\nberichte: alle\nwerte: {orgeinheit_name: [Lager, Montage]}\n");
    let (p, store) = f.open();
    let below = |day: &str| {
        let filter = Choice { filters: vec![("organisation".into(), Limit::Values(vec![("50000010".into(), 0)]))], ..Choice::default() };
        by_unit(&p, day, &Reach::All, filter, &store)
    };
    assert_eq!((below("2026-06-30"), below("2026-07-01")), ("10 1/1, 11 4/3, 12 2/1".into(), "10 1/1, 11 4/3".into()));
    let reach = Rights::of(&p, &["lager".into()], "", store.database()).report(&p, "luecken");
    assert_eq!(by_unit(&p, "2026-12-01", &reach, Choice::default(), &store), "11 4/3");
}

#[test]
fn the_last_row_says_which_unit_somebody_leads() {
    let f = Hr::new();
    f.write("tabellen/leitet.yaml", "tabelle: leitet\nart: bestand\nschluessel: [nutzer, gueltig_ab]\nfelder: [orgeinheit]\naus: umrechnungen/leitet.sql\n");
    f.write("umrechnungen/leitet.sql", "SELECT 'berg' AS nutzer, gueltig_ab, CASE WHEN name = 'Lager' THEN '50000010' ELSE '50000011' END AS orgeinheit
      FROM hrp1000_roh WHERE objekt = '50000020'
      UNION ALL SELECT 'berg', DATE '2199-01-01', '50000012' FROM hrp1000_roh WHERE objekt = '50000001'");
    f.write("rollen/leitung.yaml", "rolle: leitung\nberichte: alle\nwerte: {orgeinheit: {aus: leitet}}\n");
    f.app(&["ausfuehren"]).unwrap();
    let (p, store) = f.open();
    let reach = Rights::of(&p, &["leitung".into()], "Berg", store.database()).report(&p, "luecken");
    assert_eq!(by_unit(&p, "2026-12-01", &reach, Choice::default(), &store), "11 4/3");
}

/// Another department loads its shifts into the same project. Its system writes persons without zeros.
#[test]
fn events_belong_to_the_unit_of_their_day() {
    let f = Hr::new();
    f.change("daten/HRP1001.csv", "S;50001004;01;A;008;1;;20200101;99991231;P;00001005", "S;50001005;01;A;008;1;;20260701;99991231;P;00001005;100.00;\nS;50001004;01;A;008;1;;20200101;20260630;P;00001005");
    f.write("daten/schichten.csv", "datum,personalnr,stunden\n2026-06-30,1005,8\n2026-07-01,1005,4\n2026-07-01,1002,2\n2026-07-01,9999,1\n");
    f.write("tabellen/schichten_roh.yaml", "tabelle: schichten_roh\nart: rohdaten\ndatei: daten/schichten.csv\nfelder: {datum: datum, personalnr: text, stunden: ganzzahl}\n");
    f.write("tabellen/schichten.yaml", "tabelle: schichten\nart: bewegungen\nmerkmale: [datum, person, orgeinheit]\nkennzahlen: {stunden: ganzzahl}\naus: umrechnungen/schichten.sql\n");
    f.write("merkmale/datum.yaml", "merkmal: datum\ntyp: datum\n");
    f.write("tabellen/zuordnung.yaml", "tabelle: zuordnung\nart: bestand\nschluessel: [person, orgeinheit, gueltig_ab]\nfelder: [gueltig_bis]\ngilt: {von: gueltig_ab, bis: gueltig_bis}\naus: umrechnungen/zuordnung.sql\n");
    f.write("umrechnungen/zuordnung.sql", "SELECT p.ziel AS person, o.objekt AS orgeinheit, p.gueltig_ab, p.gueltig_bis FROM beziehungen AS p
      JOIN beziehungen AS o ON o.ziel = p.objekt AND o.objekt_typ = 'O' AND o.richtung = 'B' AND o.art = '003'
      WHERE p.objekt_typ = 'S' AND p.richtung = 'A' AND p.art = '008' AND p.ziel_typ = 'P'");
    let sql = |person: &str| format!("SELECT s.datum, {person} AS person, z.orgeinheit, s.stunden FROM schichten_roh AS s
      LEFT JOIN zuordnung AS z ON z.person = {person} AND s.datum BETWEEN z.gueltig_ab AND z.gueltig_bis");
    f.write("umrechnungen/schichten.sql", &sql("s.personalnr"));
    f.write("sichten/arbeit.yaml", "sicht: arbeit\nvereint: [schichten]\n");
    f.write("berichte/arbeit.yaml", "bericht: arbeit\nsicht: arbeit\nzeilen: [orgeinheit, person]\nkennzahlen: [stunden]\n");
    let out = f.app(&["ausfuehren"]).unwrap();
    assert!(out.contains("Achtung: Person: 3 von 3 Werten in 'schichten' stehen nicht in den Stammdaten 'personen', etwa '1002'. Berichte zeigen dazu \
                          keine Namen und Gruppen. Sie unterscheiden sich nur durch Nullen am Anfang. In der Umrechnung hilft LPAD(person, 8, '0')."), "{out}");
    // One unknown person among several is no matter of how they are written.
    f.write("umrechnungen/schichten.sql", &sql("LPAD(s.personalnr, 8, '0')"));
    let out = f.app(&["ausfuehren"]).unwrap();
    assert!(!out.contains("Stammdaten"), "{out}");
    let shown = f.app(&["bericht", "arbeit"]).unwrap();
    let lines: Vec<_> = shown.lines().skip(1).map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect();
    assert_eq!(lines, ["50000011 Montage 00001002 Lang 2", "50000012 Lackiererei 00001005 Stein 8", "50000020 Logistik 00001005 Stein 4", "(leer) 00009999 1", "Gesamt: stunden 15"]);

    // A report without units does not stop the role that is limited to them. Nobody with it sees the report.
    f.write("tabellen/bestand.yaml", "tabelle: bestand\nart: bewegungen\nmerkmale: [datum]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/bestand.sql\n");
    f.write("umrechnungen/bestand.sql", "SELECT datum, stunden AS menge FROM schichten_roh");
    f.write("sichten/lager.yaml", "sicht: lager\nvereint: [bestand]\n");
    f.write("berichte/bestand.yaml", "bericht: bestand\nsicht: lager\nzeilen: [datum]\nkennzahlen: [menge]\n");
    let out = f.app(&["pruefen"]).unwrap();
    assert!(out.contains("Hinweis: In rollen/leitung.yaml, Zeile 2: 'alle' zeigt hier diese Berichte nicht: 'bestand'. Dort fehlt 'orgeinheit' aus 'werte'"), "{out}");
    let (p, store) = f.open();
    let rights = Rights::of(&p, &["leitung".into()], "berg", store.database());
    assert_eq!(rights.report(&p, "bestand"), Reach::Nothing);
    assert!(matches!(rights.report(&p, "arbeit"), Reach::Some(_)));
    // Who names it wants to know.
    f.change("rollen/leitung.yaml", "berichte: alle", "berichte: [arbeit, bestand]");
    assert!(f.app(&["pruefen"]).unwrap_err().contains("den Bericht 'bestand' kennt dieses Merkmal nicht"));
}

/// Position 50001004 asks for less than its job from 1 July on: level 1 of 50003004 instead of 2.
fn with_a_lower_level(name: &str, text: String) -> String {
    text + match name {
        "HRP1001.csv" => "S;50001004;01;A;031;1;;20260701;99991231;Q;50003004;0.00;AD0020\nQ;50003004;01;B;031;1;;20260701;99991231;S;50001004;0.00;AD0020\n",
        "HRPAD31.csv" => "AD0020;1\n",
        _ => "",
    }
}

#[test]
fn a_position_can_ask_for_less_than_its_job() {
    let f = Hr::new();
    for name in ["HRP1001.csv", "HRPAD31.csv"] {
        let text = fs::read_to_string(f.0.join("daten").join(name)).unwrap();
        f.write(&format!("daten/{name}"), &with_a_lower_level(name, text));
    }
    f.app(&["ausfuehren"]).unwrap();
    let (p, store) = f.open();
    let on = |day: &str| by_unit(&p, day, &Reach::All, Choice::default(), &store);
    assert_eq!(on("2026-06-30"), "10 1/1, 11 4/3, 12 2/1, 20 1/1");
    // 1005 has level 1 until 14 August.
    assert_eq!(on("2026-07-01"), "10 1/1, 11 4/3, 12 2/2, 20 1/1");
    // The proposed model follows the same rule: one requirement more is met than without the lower level.
    let (f, _) = proposed("HRP1000.csv", with_a_lower_level);
    let (g, _) = proposed("HRP1000.csv", |_, text| text);
    let _ = [&f, &g].map(|f| on_proposed(f, &["ausfuehren"]));
    assert_eq!([totals(&f, "2026-06-30"), totals(&f, "2026-07-01"), totals(&g, "2026-07-01")], ["4 8 6", "4 8 7", "4 8 6"]);
}

/// A folder with only the files, and what `vorschlag` makes of them.
fn proposed(csv: &str, change: impl Fn(&str, String) -> String) -> (Hr, String) {
    let f = Hr::new();
    let files = f.0.join("neu");
    fs::create_dir_all(&files).unwrap();
    for e in fs::read_dir(f.0.join("daten")).unwrap() {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        fs::write(files.join(&name), change(&name, fs::read_to_string(e.path()).unwrap())).unwrap();
    }
    let args = ["vorschlag".to_string(), f.0.join("p").display().to_string(), files.join(csv).display().to_string()];
    let mut out = Vec::new();
    jssdb_platform::run(&args, &mut out).unwrap();
    (f, String::from_utf8(out).unwrap())
}

fn on_proposed(f: &Hr, args: &[&str]) -> String {
    let mut out = Vec::new();
    let args = [args[0].to_string(), f.0.join("p").display().to_string()].into_iter().chain(args[1..].iter().map(|a| a.to_string()));
    jssdb_platform::run(&args.collect::<Vec<_>>(), &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// Persons, required, met.
fn totals(f: &Hr, day: &str) -> String {
    let text = on_proposed(f, &["bericht", "qualifikationen", "--stichtag", day]);
    text.lines().last().unwrap().split_whitespace().skip(1).take(3).collect::<Vec<_>>().join(" ")
}

#[test]
fn one_command_proposes_the_whole_model_for_files_from_sap() {
    let (f, said) = proposed("HRP1000.csv", |_, text| text);
    assert!(said.contains("gemeinsam ein Modell: HRPAD31.csv, HRP1000.csv, PA0002.csv, HRP1001.csv") && said.contains("ohne Modell: PA0105.csv"), "{said}");
    assert!(said.contains("Planvarianten: '01', '02'. Ich nehme nur '01'") && !said.contains("dasselbe wie das Merkmal"), "{said}");
    assert_eq!(said.matches("wieder alles enthält").count(), 1);
    on_proposed(&f, &["ausfuehren"]);
    // The same as the model that was written by hand says.
    assert_eq!(["2026-03-31", "2026-05-01", "2026-06-01", "2026-08-15", "2026-09-01", "2026-11-01"].map(|d| totals(&f, d)), ["4 7 5", "3 5 3", "4 8 6", "4 8 7", "4 9 8", "4 9 7"]);
    let gaps = on_proposed(&f, &["bericht", "luecken", "--stichtag", "2026-06-01"]);
    assert!(gaps.contains("00001002 Lang") && gaps.contains("50003002 Arbeitsschutz"), "{gaps}");
    assert!(on_proposed(&f, &["bericht", "besetzungen", "--stichtag", "2026-06-01"]).contains("50001003 Montageplatz 2      00001004 Winter"));
    // A model that asks for the next file does no harm.
    let again = [f.0.join("p"), f.0.join("neu/HRP1001.csv")].map(|p| p.display().to_string());
    let mut out = Vec::new();
    jssdb_platform::run(&["vorschlag".into(), again[0].clone(), again[1].clone()], &mut out).unwrap();
    assert!(String::from_utf8(out).unwrap().contains("Es ist nichts zu tun"));
}

#[test]
fn a_proposal_needs_neither_both_directions_nor_zeros_in_front() {
    // Only what belongs to the upper object, as many extracts have it, and only the lower one for the tree.
    let (f, _) = proposed("HRP1001.csv", |name, text| match name {
        "HRP1001.csv" => text.lines().filter(|l| {
            let v: Vec<_> = l.split(';').collect();
            let (from, sign, art) = (v[0], v[3], v[4]);
            !(art == "003" && from == "O" || art == "008" && from == "S" || art == "002" && sign == "B" || art == "007" && from == "S")
        }).map(|l| l.replacen(";002;", ";2;", 1).replacen(";003;", ";3;", 1).replacen(";008;", ";8;", 1).replacen(";01;", ";1;", 1) + "\n").collect(),
        _ => text,
    });
    on_proposed(&f, &["ausfuehren"]);
    assert_eq!(["2026-03-31", "2026-06-01", "2026-11-01"].map(|d| totals(&f, d)), ["4 7 5", "4 8 6", "4 9 7"]);
    let tree = on_proposed(&f, &["bericht", "qualifikationen", "--stichtag", "2026-06-01"]);
    assert!(tree.contains("\n    50000011 Montage"), "{tree}");
}

#[test]
fn a_column_without_values_does_not_filter() {
    let (f, _) = proposed("HRP1001.csv", |name, text| if name.starts_with("HRP1") { text.lines().filter(|l| !l.contains(";02;") && !l.starts_with("02;")).map(|l| l.replacen(if name == "HRP1000.csv" { "01;" } else { ";01;" }, if name == "HRP1000.csv" { ";" } else { ";;" }, 1) + "\n").collect() } else { text });
    on_proposed(&f, &["ausfuehren"]);
    assert_eq!(["2026-03-31", "2026-06-01"].map(|d| totals(&f, d)), ["4 7 5", "4 8 6"]);
}

#[test]
fn a_proposal_without_levels_or_qualifications_says_so() {
    let (f, said) = proposed("HRP1001.csv", |name, text| if name == "HRPAD31.csv" { "a;b\n1;2\n".into() } else { text });
    assert!(said.contains("Die Stufen stehen in HRPAD31"), "{said}");
    on_proposed(&f, &["ausfuehren"]);
    // The levels of 1005 no longer matter.
    assert_eq!(totals(&f, "2026-06-01"), "4 8 7");
    let (f, said) = proposed("HRP1001.csv", |name, text| if name == "HRP1001.csv" { text.lines().filter(|l| !l.contains(";032;")).map(|l| l.to_string() + "\n").collect() } else { text });
    assert!(said.contains("zeigt der Bericht nur die Besetzung"), "{said}");
    on_proposed(&f, &["ausfuehren"]);
    assert!(on_proposed(&f, &["bericht", "besetzungen", "--stichtag", "2026-06-01"]).contains("Lagerplatz"));
}

#[test]
fn rows_that_hold_for_a_time_are_recognized() {
    let f = Hr::new();
    let propose = |name: &str, text: &str| {
        fs::create_dir_all(f.0.join(name)).unwrap();
        fs::write(f.0.join(name).join("neu.csv"), text).unwrap();
        let args = [f.0.join(name).join("p"), f.0.join(name).join("neu.csv")].map(|p| p.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&["vorschlag".into(), args[0].clone(), args[1].clone()], &mut out).unwrap();
        let table = fs::read_to_string(f.0.join(name).join("p/tabellen/neu.yaml")).unwrap();
        (table, String::from_utf8(out).unwrap())
    };
    let (table, said) = propose("preise", "Produkt;Preisliste;gültig von;gültig bis;Preis\nA;Nord;01.01.2026;30.06.2026;1,50\nA;Nord;01.07.2026;;1,60\nA;Süd;01.01.2026;;1,70\nB;Nord;01.01.2026;;2,50\n");
    assert!(table.contains("schluessel: [produkt, preisliste, gueltig_von]\nfelder: [gueltig_bis]\ngilt: {von: gueltig_von, bis: gueltig_bis}"), "{table}");
    assert!(said.contains("Enthält jede neue Datei wieder alles?") && said.contains("eindeutig durch: produkt, preisliste, gueltig_von"), "{said}");
    // A project has a beginning and an end, and still counts afterwards.
    let (table, said) = propose("projekte", "Projekt;Beginn;Ende;Kosten\nA;2026-01-01;2026-03-31;100,5\nB;2026-02-01;2026-05-31;200,5\n");
    assert!(!table.contains("gilt") && said.contains("Gilt eine Zeile nur von 'beginn' bis 'ende'"), "{table}{said}");
    // The end comes before the beginning, and dates with other names are only dates.
    let (table, said) = propose("falsch", "Projekt;Beginn;Ende;Kosten\nA;2026-04-01;2026-03-31;100,5\nB;2026-02-01;;200,5\n");
    assert!(!table.contains("gilt") && !said.contains("Gilt eine Zeile"), "{table}{said}");
    let (_, said) = propose("auftrag", "Auftrag;Bestelldatum;Lieferdatum;Wert\nA;2026-04-01;2026-04-05;100,5\nB;2026-02-01;;200,5\n");
    assert!(!said.contains("Gilt eine Zeile"), "{said}");
}

#[test]
fn a_dashboard_without_a_day_or_charts_is_pointed_out() {
    let f = Hr::new();
    // The format that people look for is the default.
    f.change("tabellen/hrp1001_roh.yaml", "trennzeichen", "datumsformat: JJJJMMTT\ntrennzeichen");
    assert!(!f.app(&["pruefen"]).unwrap().contains("Hinweis"));
    f.change("uebersichten/qualifikation.yaml", "stichtag: waehlbar\n", "");
    f.change("berichte/verlauf.yaml", "diagramm: {art: linien, kennzahlen: [grad]}\n", "");
    let out = f.app(&["pruefen"]).unwrap();
    assert!(out.contains("die Übersicht nicht") && out.contains("diagramm: {art: linien, kennzahlen: [grad]}"), "{out}");
}
