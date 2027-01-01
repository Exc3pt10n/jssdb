//! Two people who develop the same model on computers of their own, and a server that runs it.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

struct Setup {
    dir: PathBuf,
    server: Option<Child>,
    url: String,
    password: String,
}

impl Drop for Setup {
    fn drop(&mut self) {
        if let Some(mut s) = self.server.take() {
            let _ = s.kill();
            let _ = s.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn run(c: &mut Command) -> Result<String, String> {
    let done = c.stdin(Stdio::null()).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    if done.status.success() { Ok(text(&done.stdout)) } else { Err(text(&done.stderr)) }
}

impl Setup {
    fn new(name: &str) -> Setup {
        let dir = std::env::temp_dir().join(format!("jssdb-shipping-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut s = Setup { dir, server: None, url: String::new(), password: String::new() };
        s.write("server/daten/a.csv", "ort,betrag\nBonn,5\n");
        let out = s.app(&["nutzer", "server", "chef", "--rollen", "alles"]).unwrap();
        s.password = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().into();
        let mut child = s.command(&["starten", "server", "--port", "0", "--sicherungen", "sicherungen"]).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        s.url = lines.find_map(|l| l.unwrap().split_whitespace().find(|w| w.starts_with("http://")).map(|w| w.trim_end_matches(['/', '.', ',']).to_string())).unwrap();
        // Nobody reads on, and a closed pipe would be an error there.
        std::thread::spawn(move || lines.for_each(drop));
        s.server = Some(child);
        s
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jssdb"));
        c.current_dir(&self.dir).env("JSSDB_PASSWORT", &self.password).arg("app").args(args);
        c
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        run(&mut self.command(args))
    }

    fn git(&self, project: &str, args: &[&str]) -> String {
        let settings = ["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"];
        let at: &Path = &self.dir.join(project);
        run(Command::new("git").current_dir(at).args(settings).args(args)).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn commit(&self, project: &str, file: &str, text: &str) {
        self.write(&format!("{project}/{file}"), text);
        self.git(project, &["add", "."]);
        self.git(project, &["commit", "-qm", file]);
    }

    fn preview(&self, project: &str) -> String {
        self.app(&["ausliefern", project, &self.url, "--nutzer", "chef"]).unwrap()
    }

    fn ship(&self, project: &str) {
        let preview = self.preview(project);
        let code = preview.rsplit("--ja ").next().unwrap().trim();
        assert!(self.app(&["ausliefern", project, &self.url, "--nutzer", "chef", "--ja", code]).unwrap().starts_with("Ausgeliefert."));
    }
}

const WARNING: &str = "Achtung: Auf dem Server steht etwas, das dein Stand in Git nicht enthält. Mit dem Ausliefern geht es dort verloren: ";

#[test]
fn nobody_undoes_the_work_of_others_without_being_told() {
    let s = Setup::new("zwei");
    for (file, text) in [
        ("merkmale/ort.yaml", "merkmal: ort\ntyp: text\n"),
        ("tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {ort: text, betrag: ganzzahl}\n"),
        ("tabellen/a.yaml", "tabelle: a\nart: bewegungen\nmerkmale: [ort]\nkennzahlen: {betrag: ganzzahl}\naus: a.sql\n"),
        ("a.sql", "SELECT ort, betrag FROM a_roh\n"),
        ("sichten/s.yaml", "sicht: s\nvereint: [a]\n"),
        ("berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag]\n"),
    ] {
        s.write(&format!("dora/{file}"), text);
    }
    // Without Git the message says how to go on.
    let refused = s.app(&["ausliefern", "dora", &s.url, "--nutzer", "chef"]).unwrap_err();
    assert!(refused.contains("git init") && refused.contains(".gitignore"), "{refused}");
    s.git("dora", &["init", "-q"]);
    s.commit("dora", ".gitignore", "daten/\n");
    assert!(!s.preview("dora").contains("Auf dem Server läuft"));
    s.ship("dora");
    s.git(".", &["clone", "-q", "dora", "emil"]);

    // Dora changes one file and adds another one, Emil changes a third.
    s.commit("dora", "berichte/b.yaml", "bericht: b\ntitel: Neu\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag]\n");
    s.commit("dora", "berichte/c.yaml", "bericht: c\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag]\n");
    assert!(!s.preview("dora").contains("Achtung"));
    s.ship("dora");
    s.commit("emil", "sichten/s.yaml", "# von Emil\nsicht: s\nvereint: [a]\n");
    let commit = s.git("dora", &["rev-parse", "--short", "HEAD"]);
    let preview = s.preview("emil");
    assert!(preview.contains(&format!("Auf dem Server läuft Stand {}, ausgeliefert von chef am ", commit.trim())), "{preview}");
    assert!(preview.contains(&format!("{WARNING}berichte/b.yaml, berichte/c.yaml.")) && preview.contains("git pull"), "{preview}");
    assert!(preview.trim_end().lines().last().unwrap().starts_with("Zum Ausliefern denselben Befehl mit: --ja ") && !preview.contains('\0'), "{preview}");

    // With her work there is nothing to warn about.
    s.git("emil", &["pull", "-q", "--no-rebase", "--no-edit"]);
    assert!(!s.preview("emil").contains("Achtung"));
    s.ship("emil");
    // The way back also loses something, and that is what it is for.
    s.git("emil", &["checkout", "-q", "HEAD~1"]);
    assert!(s.preview("emil").contains(&format!("{WARNING}berichte/b.yaml, berichte/c.yaml.")));
    // On Windows Git may write other line ends than it stores.
    s.git("emil", &["checkout", "-q", "-"]);
    s.git("dora", &["pull", "-q", "--ff-only", "../emil"]);
    for file in ["berichte/b.yaml", "sichten/s.yaml"] {
        let text = fs::read_to_string(s.dir.join("dora").join(file)).unwrap().replace('\n', "\r\n");
        s.write(&format!("server/{file}"), &text);
    }
    let preview = s.preview("dora");
    assert!(preview.contains("sichten/s.yaml: geändert") && !preview.contains("Achtung"), "{preview}");
}

#[test]
fn files_come_to_the_server_without_being_copied_there() {
    let s = Setup::new("dateien");
    for (file, text) in [
        ("merkmale/ort.yaml", "merkmal: ort\ntyp: text\n"),
        ("tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {ort: text, betrag: ganzzahl}\n"),
        ("tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\ndatei: daten/neu/b_*.csv\nfelder: {ort: text, betrag: ganzzahl}\n"),
        ("tabellen/b.yaml", "tabelle: b\nart: bewegungen\nmerkmale: [ort]\nkennzahlen: {betrag: ganzzahl}\naus: b.sql\nregeln: {klein: betrag < 1000}\n"),
        ("b.sql", "SELECT ort, betrag FROM b_roh\n"),
        ("sichten/s.yaml", "sicht: s\nvereint: [b]\n"),
        ("berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag]\n"),
        ("rollen/bringt.yaml", "rolle: bringt\nhochladen: [b_roh]\n"),
        ("rollen/liest.yaml", "rolle: liest\nberichte: alle\n"),
        ("daten/neu/b_1.csv", "ort,betrag\nBonn,1\nKöln,2\nTrier,3\n"),
    ] {
        s.write(&format!("dora/{file}"), text);
    }
    s.git("dora", &["init", "-q"]);
    s.commit("dora", ".gitignore", "daten/\n");
    let there = |file: &str| fs::read_to_string(s.dir.join("server").join(file)).ok();
    // Nothing waits anywhere, whatever happened.
    let clean = || {
        assert!(!s.dir.join("server/.hochgeladen").exists());
        let names: Vec<_> = fs::read_dir(s.dir.join("server/daten/neu")).map_or(Vec::new(), |d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect());
        assert!(names.iter().all(|n| n.starts_with("b_")), "{names:?}");
    };

    // A new table and its first file come together.
    let ship = |more: &[&str]| s.app(&[&["ausliefern", "dora", &s.url, "--nutzer", "chef"], more].concat());
    let missing = ship(&[]).unwrap_err();
    assert!(missing.contains("daten/neu/b_*.csv") && missing.contains("--lieferung"), "{missing}");
    assert!(ship(&["--lieferung", "b.sql"]).unwrap_err().contains("lässt sich nichts hochladen"));
    s.write("dora/daten/x.csv", "x\n");
    assert!(ship(&["--lieferung", "daten/x.csv"]).unwrap_err().contains("keine Tabelle im Modell liest 'daten/x.csv'"));
    let file = ["--lieferung", "dora/daten/neu/b_1.csv"];
    let preview = ship(&file).unwrap();
    assert!(preview.contains("Lieferungen:\n  daten/neu/b_1.csv: 1 KB\n") && preview.contains("b: 3 Zeilen (neu)"), "{preview}");
    assert!(there("daten/neu/b_1.csv").is_none());
    clean();
    let code = |text: &str| text.rsplit("--ja ").next().unwrap().trim().to_string();
    assert!(ship(&[&file[..], &["--ja", &code(&preview)]].concat()).unwrap().starts_with("Ausgeliefert."));
    assert!(there("daten/neu/b_1.csv").unwrap().ends_with("Trier,3\n"));
    clean();

    // Somebody with a right for one table only.
    let user = |name: &str, role: &str| s.app(&["nutzer", "server", name, "--rollen", role]).unwrap().lines().find_map(|l| l.strip_prefix("Passwort: ").map(String::from)).unwrap();
    let (bea, lea) = (user("bea", "bringt"), user("lea", "liest"));
    let bring = |who: (&str, &str), table: &str, name: &str, text: &str, more: &[&str]| {
        s.write(name, text);
        let done = run(s.command(&[&["hochladen", &s.url, table, name, "--nutzer", who.0], more].concat()).env("JSSDB_PASSWORT", who.1));
        clean();
        done
    };
    let bea = ("bea", bea.as_str());
    for (who, table) in [(bea, "a_roh"), (("lea", lea.as_str()), "b_roh"), (bea, "b"), (bea, "nichts")] {
        assert!(bring(who, table, "b_2.csv", "ort,betrag\nBonn,4\n", &[]).unwrap_err().contains("keine Rechte"));
    }
    for (name, text, why) in [
        ("c.csv", "ort,betrag\nBonn,4\n", "passt nicht zu 'b_roh'"),
        ("b_1.csv", "ort,betrag\nBonn,4\n", "gibt es dort schon"),
        ("B_1.CSV", "ort,betrag\nBonn,4\n", "gibt es dort schon"),
        ("b_2.csv", "ort,betrag\nBonn,1\nKöln,2\nTrier,3\n", "würde nichts ändern"),
        ("b_2.csv", "ort,anzahl\nBonn,4\n", "betrag"),
        ("b_2.csv", "ort,betrag\nBonn,viel\n", "viel"),
        ("b_2.csv", "ort,betrag\nBonn,1000\n", "Regel 'klein'"),
        ("b_2.csv", "", "leer"),
    ] {
        let e = bring(bea, "b_roh", name, text, &[]).unwrap_err();
        assert!(e.contains(why), "{name}: {e}");
    }
    // The same rows again, and one more.
    let again = bring(bea, "b_roh", "b_2.csv", "ort,betrag\nBonn,1\nKöln,2\nTrier,3\nUlm,4\n", &[]).unwrap();
    assert!(again.contains("b: 7 Zeilen (vorher 3)") && again.contains("zählt sie doppelt"), "{again}");
    // More than one piece.
    let long = format!("ort,betrag\n{}", (0..200_000).map(|i| format!("Ort {i},{}\n", i % 1000)).collect::<String>());
    let preview = bring(bea, "b_roh", "b_2.csv", &long, &[]).unwrap();
    assert!(preview.contains("Datei auf dem Server: daten/neu/b_2.csv, 3 MB") && preview.contains("b_roh: 200003 Zeilen (vorher 3)"), "{preview}");
    assert!(bring(bea, "b_roh", "b_2.csv", "ort,betrag\nBonn,5\n", &["--ja", &code(&preview)]).unwrap_err().contains("seit der Vorschau"));
    assert!(there("daten/neu/b_2.csv").is_none());
    // A run that fails takes the file away again.
    s.write("server/daten/neu/b_9.csv", "ort,betrag\nBonn,viel\n");
    assert!(bring(bea, "b_roh", "b_2.csv", &long, &["--ja", &code(&preview)]).unwrap_err().contains("b_9.csv"));
    assert!(there("daten/neu/b_2.csv").is_none() && there("zugang/protokoll.jsonl").unwrap().contains("nicht übernommen"));
    fs::remove_file(s.dir.join("server/daten/neu/b_9.csv")).unwrap();
    let done = bring(bea, "b_roh", "b_2.csv", &long, &["--ja", &code(&preview)]).unwrap();
    assert!(done.starts_with("Übernommen und geladen: daten/neu/b_2.csv"), "{done}");
    assert_eq!(there("daten/neu/b_2.csv").as_deref(), Some(&*long));
    let log = there("zugang/protokoll.jsonl").unwrap();
    assert!(log.lines().any(|l| l.contains("Dateien hochgeladen") && l.contains("b_2.csv") && l.contains("bea")), "{log}");

    // A table with one file gets the new one in its place, once the old one is in the database.
    let chef = ("chef", s.password.as_str());
    let preview = bring(chef, "a_roh", "Export.csv", "ort,betrag\nBonn,6\n", &[]).unwrap();
    assert!(preview.contains("Sie ersetzt die Datei dort") && preview.contains("a_roh: 2 Zeilen (vorher 1)"), "{preview}");
    s.write("server/daten/a.csv", "ort,betrag\nBonn,7\n");
    assert!(bring(chef, "a_roh", "Export.csv", "ort,betrag\nBonn,6\n", &["--ja", &code(&preview)]).unwrap_err().contains("noch nicht in 'a_roh' geladen"));
    assert_eq!(there("daten/a.csv").as_deref(), Some("ort,betrag\nBonn,7\n"));
    s.write("server/daten/a.csv", "ort,betrag\nBonn,5\n");
    bring(chef, "a_roh", "Export.csv", "ort,betrag\nBonn,6\n", &["--ja", &code(&preview)]).unwrap();
    assert_eq!(there("daten/a.csv").as_deref(), Some("ort,betrag\nBonn,6\n"));
}

#[test]
fn workbooks_come_to_the_server_too() {
    let s = Setup::new("mappen");
    for (file, text) in [
        ("tabellen/x_roh.yaml", "tabelle: x_roh\nart: rohdaten\ndatei: daten/x_*.xlsx\nblatt: Zahlen\nfelder: {ort: text, betrag: ganzzahl}\n"),
        ("tabellen/alt_roh.yaml", "tabelle: alt_roh\nart: rohdaten\ndatei: daten/alt_*\nfelder: {ort: text, betrag: ganzzahl}\n"),
        ("daten/alt_1.csv", "ort,betrag\nBonn,1\n"),
    ] {
        s.write(&format!("dora/{file}"), text);
    }
    // One with the sheet, and the same with a cell far away.
    let book = |name: &str, far: Option<u32>| {
        let mut book = rust_xlsxwriter::Workbook::new();
        book.add_worksheet().write(0, 0, "Nur ein Deckblatt").unwrap();
        let sheet = book.add_worksheet().set_name("Zahlen").unwrap();
        for (row, (ort, betrag)) in [("Bonn", 1), ("Köln", 2)].into_iter().enumerate() {
            let betrag = betrag + name.len() as i32;
            sheet.write(row as u32 + 1, 0, ort).unwrap().write(row as u32 + 1, 1, betrag).unwrap();
        }
        sheet.write(0, 0, "ort").unwrap().write(0, 1, "betrag").unwrap();
        if let Some(row) = far {
            sheet.write(row, 16_000, 1).unwrap();
        }
        book.save(s.dir.join(name)).unwrap();
    };
    fs::create_dir_all(s.dir.join("dora/daten")).unwrap();
    book("dora/daten/x_1.xlsx", None);
    s.git("dora", &["init", "-q"]);
    s.commit("dora", ".gitignore", "daten/\n");
    let app = |args: &[&str]| s.app(&[args, &["--nutzer", "chef"]].concat());
    let code = |text: &str| text.rsplit("--ja ").next().unwrap().trim().to_string();
    let ship = ["ausliefern", "dora", &s.url, "--lieferung", "dora/daten/x_1.xlsx", "--lieferung", "dora/daten/alt_1.csv"];
    let preview = app(&ship).unwrap();
    assert!(app(&[&ship[..], &["--ja", &code(&preview)]].concat()).unwrap().starts_with("Ausgeliefert."));

    book("x_2.xlsx", None);
    let bring = ["hochladen", &s.url, "x_roh", "x_2.xlsx"];
    let preview = app(&bring).unwrap();
    assert!(preview.contains("x_roh: 4 Zeilen (vorher 2)"), "{preview}");
    app(&[&bring[..], &["--ja", &code(&preview)]].concat()).unwrap();
    assert!(s.dir.join("server/daten/x_2.xlsx").exists());

    book("x_3.xlsx", Some(1_000_000));
    s.write("x_4.xlsx", "ort,betrag\nBonn,1\n");
    s.write("alt_2.xls", "x");
    s.write("alt_2.parquet", "x");
    for (table, file, why) in [("x_roh", "x_3.xlsx", "zu viel Speicher"), ("x_roh", "x_4.xlsx", "keine .xlsx-Datei"), ("alt_roh", "alt_2.xls", "Endung .xls "), ("alt_roh", "alt_2.parquet", "Endung .parquet ")] {
        let e = app(&["hochladen", &s.url, table, file]).unwrap_err();
        assert!(e.contains(why), "{file}: {e}");
    }
}
