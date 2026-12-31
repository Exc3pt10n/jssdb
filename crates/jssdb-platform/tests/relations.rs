//! What `vorschlag` finds in files about how things belong together and when that holds, with data
//! from several lines of business and headings that nobody agreed on.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// A folder with one project, proposed from one file.
struct Case {
    root: PathBuf,
    said: String,
}

impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn app(root: &Path, args: &[&str]) -> String {
    let mut all: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    all.insert(1, root.join("p").display().to_string());
    let mut out = Vec::new();
    jssdb_platform::run(&all, &mut out).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    String::from_utf8(out).unwrap()
}

impl Case {
    /// The proposal must be a model that runs as it is.
    fn new(name: &str, text: &str) -> Case {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!("jssdb-relations-{}-{}", std::process::id(), NEXT.fetch_add(1, Relaxed)));
        fs::create_dir_all(&root).unwrap();
        let file = root.join(format!("{name}.csv"));
        fs::write(&file, text).unwrap();
        let said = app(&root, &["vorschlag", &file.display().to_string()]);
        app(&root, &["pruefen"]);
        app(&root, &["ausfuehren"]);
        Case { root, said }
    }
    fn file(&self, name: &str) -> String {
        fs::read_to_string(self.root.join("p").join(name)).unwrap_or_default()
    }
    /// The lines of a report without spaces that are only there for alignment.
    fn report(&self, args: &[&str]) -> Vec<String> {
        let out = app(&self.root, &[&["bericht"], args].concat());
        out.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).collect()
    }
}

#[test]
fn a_column_that_names_what_is_above_becomes_a_hierarchy() {
    let c = Case::new("warengruppen", "Gruppe;Titel;liegt unter;Budget\nalles;Alles;;0,50\nobst;Obst;alles;10,00\nkern;Kernobst;obst;4,00\nstein;Steinobst;obst;5,00\nbrot;Brot;alles;7,00\n");
    assert!(c.said.contains("\"liegt unter\" nennt vermutlich, was über \"Gruppe\" steht"), "{}", c.said);
    let out = c.report(&["warengruppen_bericht"]);
    for line in ["alles 26,50", "obst 19,00", "kern 4,00", "brot 7,00"] {
        assert!(out.iter().any(|l| l.ends_with(line)), "{line} in {out:#?}");
    }
}

#[test]
fn a_tree_of_numbers_that_changes_over_time() {
    // A top node that names itself, and a node that moves.
    let c = Case::new("kst", "Kostenstelle;Knoten darüber;ab;bis\n1000;1000;2026-01-01;9999-12-31\n1100;1000;2026-01-01;9999-12-31\n1200;1000;2026-01-01;9999-12-31\n1110;1100;2026-01-01;2026-06-30\n1110;1200;2026-07-01;9999-12-31\n");
    assert!(c.file("tabellen/kst_baum.yaml").contains("gilt: {von: ab, bis: bis}"), "{}", c.said);
    assert!(c.file("hierarchien/kst_struktur.yaml").contains("merkmal: kostenstelle"));
}

#[test]
fn parts_in_several_others_are_no_hierarchy() {
    let c = Case::new("stueckliste", "Baugruppe;Bauteil;Menge\nRad;Felge;1\nRad;Speiche;32\nFahrrad;Rad;2\nAnhänger;Rad;2\nFahrrad;Rahmen;1\nAnhänger;Schraube;8\nRahmen;Schraube;4\n");
    assert!(c.said.contains("Manches gehört zu mehreren") && c.said.contains("WITH RECURSIVE"), "{}", c.said);
    assert!(c.file("hierarchien/stueckliste_struktur.yaml").is_empty());
}

const MACHINES: &str = "Typ A;Objekt A;Verknüpfung;Typ B;Objekt B;seit;endet am\n\
    Werk;W1;umfasst;Halle;H1;2026-01-01;9999-12-31\nWerk;W1;umfasst;Halle;H2;2026-01-01;9999-12-31\nWerk;W2;umfasst;Halle;H3;2026-01-01;9999-12-31\n\
    Halle;H1;beherbergt;Maschine;M1;2026-01-01;2026-06-30\nHalle;H3;beherbergt;Maschine;M1;2026-07-01;9999-12-31\n\
    Halle;H1;beherbergt;Maschine;M2;2026-01-01;9999-12-31\nHalle;H2;beherbergt;Maschine;M3;2026-03-01;9999-12-31\n\
    Maschine;M1;gewartet von;Team;T1;2026-01-01;9999-12-31\nMaschine;M2;gewartet von;Team;T1;2026-01-01;9999-12-31\nMaschine;M3;gewartet von;Team;T2;2026-01-01;9999-12-31\n";

#[test]
fn relations_between_types_become_a_chain() {
    let c = Case::new("anlagen", MACHINES);
    assert!(c.said.contains("Die Datei verbindet Objekte verschiedener Typen") && c.said.contains("Werk und Halle über umfasst (3)"), "{}", c.said);
    assert!(c.file("tabellen/anlagen.yaml").contains("gilt: {von: seit, bis: endet_am}"), "{}", c.file("tabellen/anlagen.yaml"));
    assert!(c.file("sichten/anlagen_kette.yaml").contains("merkmale: [werk, halle, maschine, team]"), "{}{}", c.said, c.file("sichten/anlagen_kette.yaml"));
    // M3 came in March, and M1 moved to W2 in July.
    for (day, want) in [("2026-02-01", ["W1 2 2", "W2 1 0"]), ("2026-04-01", ["W1 2 3", "W2 1 0"]), ("2026-08-01", ["W1 2 2", "W2 1 1"])] {
        let out = c.report(&["anlagen_kette_bericht", "--stichtag", day]);
        for line in want {
            assert!(out.iter().any(|l| l.starts_with(line)), "{day} {line}: {out:#?}");
        }
    }
}

#[test]
fn what_a_chain_leaves_out_is_said() {
    let text = "Typ A;Objekt A;Verknüpfung;Typ B;Objekt B\nWerk;W1;umfasst;Halle;H1\nWerk;W1;umfasst;Halle;H2\nHalle;H1;beherbergt;Maschine;M1\n\
        Halle;H1;beherbergt;Maschine;M2\nHalle;H4;beherbergt;Maschine;M4\nMaschine;M1;gewartet von;Team;T1\nMaschine;M2;gewartet von;Team;T1\n\
        Maschine;M4;gewartet von;Team;T2\nMaschine;M1;geprüft von;Team;T3\n";
    let c = Case::new("anlagen", text);
    assert!(c.said.contains("folgt 'gewartet von', nicht: geprüft von"), "{}", c.said);
    assert!(c.said.contains("beginnt bei Werk.") && c.said.contains("1 von 3 Halle (H4), 1 von 3 Maschine (M4), 2 von 3 Team (T2, T3)"), "{}", c.said);
    // If everything is reached by the only way, there is nothing to say.
    let c = Case::new("anlagen", MACHINES);
    assert!(!c.said.contains("beginnt bei") && !c.said.contains("mehrere Beziehungen"), "{}", c.said);
}

#[test]
fn trees_get_along_with_all_names_and_with_things_above_themselves() {
    // A figure has the name that the tree needs.
    let c = Case::new("teile", "Teil;gehört zu;Knoten\na;;0,5\nb;a;1,5\nc;a;2,5\nd;b;1,5\ne;b;4,5\n");
    assert!(c.said.contains("Eine Hierarchie schlage ich nicht vor") && c.file("hierarchien/teile_struktur.yaml").is_empty(), "{}", c.said);
    // Z1 names itself.
    let c = Case::new("lager", "Art 1;Nr 1;Art 2;Nr 2\nZone;Z1;Zone;Z1\nZone;Z1;Zone;Z2\nZone;Z1;Zone;Z3\nZone;Z2;Regal;R1\nZone;Z2;Regal;R2\nZone;Z3;Regal;R3\nRegal;R1;Fach;F1\nRegal;R1;Fach;F2\nRegal;R2;Fach;F3\nRegal;R3;Fach;F4\n");
    let out = c.report(&["lager_kette_bericht"]);
    assert!(out.iter().any(|l| l.starts_with("Z1 3 4")) && out.iter().any(|l| l.starts_with("Z2 2 3")), "{out:#?}{}", c.said);
}

#[test]
fn relations_in_both_directions_count_once() {
    let head = MACHINES.lines().next().unwrap();
    let mut text = format!("{head}\n");
    for l in MACHINES.lines().skip(1) {
        let v: Vec<_> = l.split(';').collect();
        let back = match v[2] { "umfasst" => "liegt in", "beherbergt" => "steht in", _ => "wartet" };
        text += &format!("{l}\n{};{};{back};{};{};{};{}\n", v[3], v[4], v[0], v[1], v[5], v[6]);
    }
    let c = Case::new("anlagen", &text);
    let out = c.report(&["anlagen_kette_bericht", "--stichtag", "2026-04-01"]);
    assert!(out.iter().any(|l| l.starts_with("W1 2 3")) && out.iter().any(|l| l.starts_with("W2 1 0")), "{out:#?}{}", c.said);
    assert!(!c.said.contains("Halle und Werk"), "{}", c.said);
}

#[test]
fn things_within_things_of_the_same_type_are_a_tree_too() {
    let c = Case::new("lager", "Art 1;Nr 1;Art 2;Nr 2\nZone;Z1;Zone;Z2\nZone;Z1;Zone;Z3\nZone;Z2;Zone;Z4\nZone;Z2;Regal;R1\nZone;Z4;Regal;R2\nZone;Z3;Regal;R3\nRegal;R1;Fach;F1\nRegal;R1;Fach;F2\nRegal;R2;Fach;F3\nRegal;R3;Fach;F4\n");
    let out = c.report(&["lager_kette_bericht"]);
    // Z1 has no shelf of its own, but all of them below it.
    assert!(out.iter().any(|l| l.starts_with("Z1 3 4")) && out.iter().any(|l| l.starts_with("Z2 2 3")), "{out:#?}{}", c.said);
}

#[test]
fn validity_is_told_from_values() {
    let gilt = |text: &str| {
        let c = Case::new("neu", text);
        let table = c.file("tabellen/neu.yaml");
        (table.lines().find(|l| l.starts_with("gilt")).unwrap_or_default().to_string(), c.said.contains("Gilt eine Zeile nur von"))
    };
    // An end far away, whatever the heading.
    assert_eq!(gilt("Zähler;Gebäude;eingebaut;ausgebaut\nZ1;G1;2026-01-01;9999-12-31\nZ2;G1;2026-01-01;2026-03-01\n"), ("gilt: {von: eingebaut, bis: ausgebaut}".into(), false));
    // Periods without gaps, the last one open.
    let tariff = "Tarif;Stufe;erster Tag;letzter Tag\nA;x;2025-01-01;2025-12-31\nA;y;2026-01-01;\nB;x;2025-01-01;2025-06-30\nB;z;2025-07-01;\n";
    assert_eq!(gilt(tariff), ("gilt: {von: erster_tag, bis: letzter_tag}".into(), false));
    assert_eq!(gilt("Wagen;Fahrer;Beginn;Ende\nK1;Ada;2026-01-01;2026-02-28\nK1;Bob;2026-04-01;\nK2;Cem;2026-01-01;\n"), ("gilt: {von: beginn, bis: ende}".into(), false));
    // Amounts of a period still count after it, and what comes only once may just be over.
    assert_eq!(gilt("Raum;Beginn;Ende;Miete\nR1;2026-01-01;2026-01-03;100,5\nR1;2026-01-04;2026-01-05;50,5\nR2;2026-01-01;2026-01-02;70,5\n"), (String::new(), true));
    assert_eq!(gilt("Projekt;Beginn;Ende;Leitung\nP1;2026-01-01;2026-03-31;Ada\nP2;2026-02-01;;Bob\n"), (String::new(), true));
    // Only dates.
    assert_eq!(gilt("Auftrag;bestellt;geliefert\n1001;2026-01-01;2026-01-05\n1002;2026-01-02;2026-01-09\n1003;2026-01-08;\n"), (String::new(), false));
}

#[test]
fn what_only_looks_like_relations_is_left_alone() {
    let plain = |text: &str| {
        let c = Case::new("neu", text);
        let found = ["hierarchien", "sichten/neu_kette.yaml"].iter().any(|f| fs::read_dir(c.root.join("p").join(f)).is_ok_and(|mut d| d.next().is_some()) || !c.file(f).is_empty());
        assert!(!found, "{}", c.said);
        c
    };
    // There and back: a circle.
    plain("Von;Nach;Fracht\nUlm;Bonn;1,5\nBonn;Ulm;2,5\nUlm;Kiel;3,5\nKiel;Bonn;1,5\n");
    // Countries are no types, so this is only asked.
    plain("Land;Ort;Zielland;Zielort;Fracht\nDE;Ulm;FR;Nizza;1,5\nFR;Nizza;DE;Ulm;2,5\nDE;Bonn;FR;Paris;3,5\nFR;Paris;DE;Bonn;1,5\nDE;Ulm;DE;Bonn;1,5\n");
    // A class with small numbers, and a substitute.
    plain("Nr;Klasse Nr;Wert\n1;1;1,5\n2;1;2,5\n3;2;3,5\n4;2;4,5\n");
    plain("Artikel;Ersatz;Wert\na1;a2;1,5\na2;a3;2,5\na3;;3,5\na4;a5;3,5\na5;;3,5\n");
}

#[test]
fn files_that_look_a_little_like_sap_are_treated_like_all_others() {
    for text in [
        // The same fields under other names, in small letters, and without the days.
        "Objekttyp;Objekt;Text;Beginn;Ende\nO;10;Vertrieb;2026-01-01;9999-12-31\nS;20;Leitung;2026-01-01;9999-12-31\n",
        "otype;objid;stext;begda;endda\nO;10;Vertrieb;2026-01-01;9999-12-31\nS;20;Leitung;2026-01-01;9999-12-31\n",
        "OTYPE;OBJID;STEXT\nO;10;Vertrieb\nS;20;Leitung\n",
        "PERNR;BUKRS;BEGDA;ENDDA\n1;1000;2026-01-01;9999-12-31\n2;1000;2026-01-01;9999-12-31\n",
    ] {
        let c = Case::new("neu", text);
        assert!(!c.said.contains("HRP") && c.file("uebersichten/personal.yaml").is_empty() && c.file("tabellen/orgeinheiten.yaml").is_empty(), "{}", c.said);
        assert!(!c.file("tabellen/neu.yaml").is_empty());
    }
    // Objects of other modules have no tables of their own.
    let c = Case::new("neu", "OTYPE;OBJID;STEXT;BEGDA;ENDDA\nD;10;Kurs;2026-01-01;9999-12-31\nE;20;Termin;2026-01-01;9999-12-31\n");
    assert!(!c.file("tabellen/neu.yaml").is_empty() && c.file("tabellen/orgeinheiten.yaml").is_empty(), "{}", c.said);
}
