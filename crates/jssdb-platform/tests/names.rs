//! Files that call things by their names where the model has numbers for them. Boats for hire, all made up.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Hire(PathBuf);

impl Hire {
    /// Landing stages with their names, and hires that say the number of the stage.
    fn new(ty: &str, numbers: [&str; 5]) -> Hire {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let h = Hire(std::env::temp_dir().join(format!("jssdb-names-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))));
        let _ = fs::remove_dir_all(&h.0);
        h.write("merkmale/steg.yaml", &format!("merkmal: steg\ntyp: {ty}\nbezeichnung: Steg\nstammdaten: stege\ntext: stegname\n"));
        h.write("merkmale/stegname.yaml", "merkmal: stegname\ntyp: text\n");
        h.write("tabellen/stege_roh.yaml", &format!("tabelle: stege_roh\nart: rohdaten\ndatei: daten/stege.csv\nlieferung: vollstaendig\nfelder: {{steg: {ty}, stegname: text}}\n"));
        h.write("tabellen/stege.yaml", "tabelle: stege\nart: bestand\nschluessel: [steg]\nfelder: [stegname]\naus: umrechnungen/stege.sql\n");
        h.write("umrechnungen/stege.sql", "SELECT steg, stegname FROM stege_roh");
        h.stages(&numbers, &["Nordufer", "Schilfbucht", "Alte Werft", "Mole", "Mole"]);
        h.ok(&["ausfuehren"]);
        h
    }
    fn stages(&self, numbers: &[&str], names: &[&str]) {
        self.write("daten/stege.csv", &std::iter::once("steg,stegname\n".to_string()).chain(numbers.iter().zip(names).map(|(a, b)| format!("{a},{b}\n"))).collect::<String>());
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn ok(&self, args: &[&str]) -> String {
        let mut args: Vec<String> = args.iter().map(ToString::to_string).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out).unwrap_or_else(|e| panic!("{args:?}: {e}"));
        String::from_utf8(out).unwrap()
    }
    fn suggest(&self, file: &str, text: &str) -> String {
        self.write(file, text);
        let said = self.ok(&["vorschlag", &self.0.join(file).display().to_string()]);
        self.ok(&["pruefen"]);
        said
    }
}

impl Drop for Hire {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p}\nis missing in\n{text}");
    }
}

/// The heading is no name of the model. One stage is unknown, one name belongs to two.
const HIRES: &str = "Anleger,Datum,Boote,Einnahme\nNordufer,2027-05-01,4,80.00\nSchilfbucht,2027-05-01,2,35.50\nAlte Werft,2027-05-01,1,20.00\n\
    Nordufer,2027-05-02,3,60.00\nMole,2027-05-02,5,90.00\nInselsteg,2027-05-02,2,30.00\n";

#[test]
fn names_become_the_keys_of_the_master_data() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    let said = h.suggest("daten/fahrten.csv", HIRES);
    has(&said, &["Die Spalte \"Anleger\" nennt 'steg' beim Namen, wie 'stegname' in 'stege' (4 von 5 verschiedenen Werten kommen dort vor)", "bekommen 'unbekannt:' davor"]);
    assert!(!h.0.join("merkmale/anleger.yaml").exists());
    let out = h.ok(&["ausfuehren"]);
    // Every row once, whatever its name leads to.
    has(&out, &["fahrten: 6 Zeilen (neu)", "Regel 'steg_bekannt': 2 Zeilen verstoßen dagegen, zum Beispiel: steg unbekannt: Mole"]);
    let report = h.ok(&["bericht", "fahrten_bericht"]);
    has(&report, &["Nordufer", "Inselsteg", "17"]);
    // Once the master data know a stage and a name is unique, the same rows find them.
    h.stages(&["S1", "S2", "S3", "S4", "S5", "S6"], &["Nordufer", "Schilfbucht", "Alte Werft", "Mole", "Kleine Mole", "Inselsteg"]);
    let out = h.ok(&["ausfuehren"]);
    assert!(!out.contains("steg_bekannt"), "{out}");
}

#[test]
fn unknown_names_do_not_take_each_others_place() {
    let h = Hire::new("ganzzahl", ["101", "102", "103", "104", "105"]);
    has(&h.suggest("daten/fahrten.csv", HIRES), &["bekommen 'steg' -1, heißen in Berichten 'unbekannt', und 'steg_laut_datei' behält den Namen"]);
    // Two on one day with equal figures, and later another one on the day of the first.
    h.write("daten/fahrten.csv", "Anleger,Datum,Boote,Einnahme\nInselsteg,2027-05-01,5,10.00\nLeuchtturm,2027-05-01,5,10.00\nNordufer,2027-05-01,1,2.00\n");
    has(&h.ok(&["ausfuehren"]), &["fahrten: 3 Zeilen (neu)", "Regel 'steg_bekannt': 2 Zeilen", "steg_laut_datei Inselsteg"]);
    h.write("daten/fahrten.csv", "Anleger,Datum,Boote,Einnahme\nMole,2027-05-01,7,10.00\n");
    h.ok(&["ausfuehren"]);
    has(&h.ok(&["bericht", "fahrten_bericht"]), &["boote 18"]);
}

#[test]
fn an_unknown_name_is_never_the_key_of_something_else() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    h.suggest("daten/fahrten.csv", &HIRES.replace("Inselsteg", "S2"));
    has(&h.ok(&["ausfuehren"]), &["Regel 'steg_bekannt': 2 Zeilen"]);
    has(&h.ok(&["bericht", "fahrten_bericht"]), &["unbekannt: S2"]);
}

#[test]
fn the_name_of_the_text_itself_is_translated_too() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    has(&h.suggest("daten/fahrten.csv", &HIRES.replace("Anleger", "Stegname")), &["Die Spalte \"Stegname\" nennt 'steg' beim Namen"]);
    has(&h.read("umrechnungen/fahrten.sql"), &["AS \"steg\""]);
    // With the number beside it, nothing has to be looked up.
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    let said = h.suggest("daten/fahrten.csv", "Steg,Stegname,Datum,Boote\nS1,Nordufer,2027-05-01,4\nS2,Schilfbucht,2027-05-01,2\nS1,Nordufer,2027-05-02,3\n");
    assert!(!said.contains("beim Namen"), "{said}");
}

#[test]
fn a_list_that_describes_things_by_name_joins_their_master_data() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    let said = h.suggest("daten/pacht.csv", "Anleger,Gewässer\nNordufer,Haffsee\nSchilfbucht,Haffsee\nAlte Werft,Mühlteich\n");
    has(&said, &["halte ich für 'stegname', den Namen zu 'steg'"]);
    // A report on something else that knows the number knows the water, too.
    h.suggest("daten/fahrten.csv", HIRES);
    h.write("berichte/gewaesser.yaml", "bericht: gewaesser\nsicht: fahrten_sicht\nzeilen: [gewaesser]\nkennzahlen: [boote]\n");
    h.ok(&["ausfuehren"]);
    let report = h.ok(&["bericht", "gewaesser"]);
    has(&report, &["Haffsee", "Mühlteich"]);
}

#[test]
fn a_figure_is_found_by_the_words_of_the_company() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    h.suggest("daten/fahrten.csv", HIRES);
    has(&h.ok(&["suche", "Flottille"]), &["Fehlt:", "schreib das Wort dort in die 'beschreibung'"]);
    let table = h.read("tabellen/fahrten.yaml");
    h.write("tabellen/fahrten.yaml", &table.replace("bezeichnung: \"Boote\"", "bezeichnung: \"Boote\", beschreibung: Auch Flottille genannt"));
    has(&h.ok(&["suche", "Flottille"]), &["Flottille: Kennzahl 'boote' in fahrten"]);
}

#[test]
fn a_new_column_of_a_known_file_gets_the_steps() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    h.suggest("daten/boote.csv", "Boot,Datum,Stunden\nB1,2027-05-01,4\nB2,2027-05-01,2\nB1,2027-05-02,3\n");
    let said = h.suggest("daten/boote.csv", "Boot,Datum,Stunden,Anleger\nB1,2027-05-01,4,Nordufer\nB2,2027-05-01,2,Schilfbucht\nB1,2027-05-02,3,Alte Werft\n");
    has(&said, &["Soll die Spalte dazu dienen, dann nimm in der Umrechnung zusätzlich zum Namen COALESCE(\"steg_zum_namen\", 'unbekannt: ' || \"anleger\") AS \"steg\""]);
}

#[test]
fn a_report_says_who_is_unknown() {
    let h = Hire::new("ganzzahl", ["101", "102", "103", "104", "105"]);
    // The heading is the name of the key itself, so it first looks like another meaning.
    let said = h.suggest("daten/fahrten.csv", &HIRES.replace("Anleger", "Steg"));
    has(&said, &["Die Spalte \"Steg\" nennt 'steg' beim Namen"]);
    assert!(!said.contains("fahrten_steg") && !said.contains("anderer Bedeutung") && !said.contains("Meint 'steg_laut_datei'"), "{said}");
    assert!(!h.ok(&["pruefen"]).contains("steg_laut_datei"));
    h.ok(&["ausfuehren"]);
    has(&h.ok(&["bericht", "fahrten_bericht"]), &["-1 unbekannt: Inselsteg, Mole "]);
    // Below something else, a row would not stand for all of these names.
    h.write("berichte/tage.yaml", "bericht: tage\nsicht: fahrten_sicht\nzeilen: [datum, steg]\nkennzahlen: [boote]\n");
    let report = h.ok(&["bericht", "tage"]);
    assert!(report.contains("-1 unbekannt ") && !report.contains("Inselsteg"), "{report}");
    // Only what the filter leaves.
    h.write("berichte/tage.yaml", "bericht: tage\nsicht: fahrten_sicht\nzeilen: [steg]\nkennzahlen: [boote]\nfilter: {steg_laut_datei: [Mole]}\n");
    has(&h.ok(&["bericht", "tage"]), &["-1 unbekannt: Mole "]);
    h.write("merkmale/steg_laut_datei.yaml", "merkmal: steg_laut_datei\ntyp: text\nnennt: stegname\n");
    let mut out = Vec::new();
    let failed = jssdb_platform::run(&["pruefen".into(), h.0.display().to_string()], &mut out).map_err(|e| e.to_string());
    let all = format!("{}{failed:?}", String::from_utf8(out).unwrap());
    has(&all, &["merkmale/steg_laut_datei.yaml:3: 'nennt' gehört zu"]);
}

#[test]
fn names_under_the_heading_of_a_text_key_are_translated() {
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    has(&h.suggest("daten/fahrten.csv", &HIRES.replace("Anleger", "Steg")), &["Die Spalte \"Steg\" nennt 'steg' beim Namen", "4 von 5"]);
    // Keys are keys, also some that the master data lack.
    let h = Hire::new("text", ["S1", "S2", "S3", "S4", "S5"]);
    let said = h.suggest("daten/fahrten.csv", "Steg,Datum,Boote\nS1,2027-05-01,4\nS2,2027-05-01,2\nS3,2027-05-02,3\nS9,2027-05-02,3\n");
    assert!(!said.contains("beim Namen"), "{said}");
}

#[test]
fn names_that_are_nearly_equal_are_only_asked_for() {
    let h = Hire::new("ganzzahl", ["101", "102", "103", "104", "105"]);
    let said = h.suggest("daten/fahrten.csv", "Anleger,Datum,Boote\nNORDUFER,2027-05-01,4\nSchilf-Bucht,2027-05-01,2\nalte  werft ,2027-05-02,1\nNordufer West,2027-05-02,3\nNordufer 2,2027-05-02,5\nMOLE,2027-05-03,6\n");
    has(&said, &["etwas anders geschrieben", "\"NORDUFER\" und \"Nordufer\"", "\"Nordufer West\" und \"Nordufer\"", "\"alte  werft \" und \"Alte Werft\"", "Ich habe sie nicht gleichgesetzt"]);
    assert!(!said.contains("\"Nordufer 2\""), "{said}");
    has(&h.ok(&["ausfuehren"]), &["fahrten: 6 Zeilen (neu)", "Regel 'steg_bekannt': 6 Zeilen"]);
    // What the question offers works as it stands there.
    let case = said.split("durch CASE").nth(1).and_then(|s| s.split(" END").next()).unwrap();
    let sql = h.read("umrechnungen/fahrten.sql");
    h.write("umrechnungen/fahrten.sql", &sql.replace("= \"anleger\"", &format!("= CASE{case} END")));
    // One name that two stages have stays unknown.
    has(&h.ok(&["ausfuehren"]), &["fahrten: 6 Zeilen", "Regel 'steg_bekannt': 2 Zeilen"]);
    has(&h.ok(&["bericht", "fahrten_bericht"]), &["unbekannt: MOLE, Nordufer 2 ", "boote 21"]);
}
