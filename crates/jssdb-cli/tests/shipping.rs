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
    fn new() -> Setup {
        let dir = std::env::temp_dir().join(format!("jssdb-shipping-{}", std::process::id()));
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
    let s = Setup::new();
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
