//! A model on its way from a developer over a server for tests to the one that counts.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

struct Setup {
    dir: PathBuf,
    /// Name, address and process of each server.
    servers: Vec<(String, String, Child)>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        for (_, _, s) in &mut self.servers {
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

fn code(preview: &str) -> String {
    preview.rsplit("--ja ").next().unwrap().trim().to_string()
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "'{p}' is missing in\n{text}");
    }
}

impl Setup {
    /// Two areas that share a place and a query, in Git, and servers with two developers and a tester.
    fn new(name: &str) -> Setup {
        let dir = std::env::temp_dir().join(format!("jssdb-transport-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = Setup { dir, servers: Vec::new() };
        for area in ["lager", "verkauf"] {
            for (file, text) in [
                (format!("bereiche/{area}.yaml"), format!("bereich: {area}\nbezeichnung: {area}\nfreigabe: []\n")),
                (format!("tabellen/{area}.yaml"), format!("tabelle: {area}\nbereich: {area}\nart: bewegungen\nmerkmale: [ort]\nkennzahlen: {{betrag: ganzzahl}}\naus: gleich.sql\n")),
                (format!("sichten/{area}_s.yaml"), format!("sicht: {area}_s\nbereich: {area}\nvereint: [{area}]\n")),
                (format!("berichte/{area}_b.yaml"), format!("bericht: {area}_b\nbereich: {area}\nsicht: {area}_s\nzeilen: [ort]\nkennzahlen: [betrag]\n")),
            ] {
                s.write(&format!("e/{file}"), &text);
            }
        }
        s.write("e/merkmale/ort.yaml", "merkmal: ort\ntyp: text\n");
        s.write("e/tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {ort: text, betrag: ganzzahl}\n");
        s.write("e/gleich.sql", "SELECT ort, betrag FROM a_roh\n");
        s.write("e/.gitignore", "daten/\n");
        s.git(&["init", "-q"]);
        s.commit("eins");
        s
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let settings = ["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"];
        run(Command::new("git").current_dir(self.dir.join("e")).args(settings).args(args)).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn commit(&self, what: &str) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", what]);
    }

    fn change(&self, file: &str, text: &str) {
        self.write(&format!("e/{file}"), text);
        self.commit(file);
    }

    fn title(&self, area: &str, title: &str) {
        self.change(&format!("berichte/{area}_b.yaml"), &format!("bericht: {area}_b\ntitel: {title}\nbereich: {area}\nsicht: {area}_s\nzeilen: [ort]\nkennzahlen: [betrag]\n"));
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jssdb"));
        // The password of everybody is their name, long enough.
        let password = args.iter().position(|a| *a == "--nutzer").map(|i| fs::read_to_string(self.dir.join(self.at(args)).join(args[i + 1])).unwrap());
        run(c.current_dir(&self.dir).env("JSSDB_PASSWORT", password.unwrap_or_default()).arg("app").args(args))
    }

    /// The folder with the passwords of the server that a command goes to.
    fn at(&self, args: &[&str]) -> String {
        let server = self.servers.iter().find(|s| args.contains(&s.1.as_str())).unwrap();
        format!("passwort-{}", server.0)
    }

    fn start(&mut self, name: &str) -> String {
        self.write(&format!("{name}/daten/a.csv"), "ort,betrag\nBonn,5\n");
        for (user, role) in [("dora", "alles"), ("emil", "alles"), ("tina", "keine")] {
            if role == "keine" {
                self.write(&format!("{name}/rollen/keine.yaml"), "rolle: keine\nberichte: alle\n");
            }
            let out = self.app(&["nutzer", name, user, "--rollen", role]).unwrap();
            self.write(&format!("passwort-{name}/{user}"), out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap());
        }
        // The model brings its roles itself, and this one names reports that are not there yet.
        fs::remove_dir_all(self.dir.join(name).join("rollen")).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_jssdb"));
        let mut child = c.current_dir(&self.dir).args(["app", "starten", name, "--port", "0", "--sicherungen", &format!("sicherungen-{name}")]).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let url = lines.find_map(|l| l.unwrap().split_whitespace().find(|w| w.starts_with("http://")).map(|w| w.trim_end_matches(['/', '.', ',']).to_string())).unwrap();
        std::thread::spawn(move || lines.for_each(drop));
        self.servers.push((name.into(), url.clone(), child));
        url
    }

    fn ship(&self, url: &str, user: &str, more: &[&str]) -> Result<String, String> {
        let args = [&["ausliefern", "e", url, "--nutzer", user], more].concat();
        let preview = self.app(&args)?;
        if !preview.contains("--ja ") {
            return Err(preview);
        }
        self.app(&[&args[..], &["--ja", &code(&preview)]].concat()).map(|done| preview + &done)
    }

    /// Look, and release what is there.
    fn release(&self, url: &str, user: &str, file: &str, more: &[&str]) -> Result<String, String> {
        let args = [&["freigabe", url, "--nutzer", user], more].concat();
        let shown = self.app(&args)?;
        if !shown.contains("--ja ") {
            return Err(shown);
        }
        self.app(&[&args[..], &["--ja", &code(&shown), "--datei", file]].concat()).map(|done| shown + &done)
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.dir.join(file)).unwrap()
    }
}

fn key(out: &str) -> String {
    out.split("--nur-freigegeben ").nth(1).unwrap().split_whitespace().next().unwrap().to_string()
}

#[test]
fn only_what_was_released_reaches_the_last_server() {
    let mut s = Setup::new("weg");
    let (q, p) = (s.start("q"), s.start("p"));
    // Without any settings both take everything, and nothing is written down for this.
    has(&s.app(&["transport", "p"]).unwrap(), &["Kein Transportweg eingerichtet"]);
    s.ship(&p, "dora", &[]).unwrap();
    assert!(!s.dir.join("p/zugang/transport.jsonl").exists());
    assert!(s.app(&["freigabe", &q, "--nutzer", "dora"]).unwrap_err().contains("wird nichts freigegeben"));

    let public = key(&s.app(&["transport", "q", "--freigeber", "Tina,emil"]).unwrap());
    assert!(s.app(&["transport", "q", "--nur-freigegeben", &public]).unwrap_err().contains("dieses Servers selbst"));
    assert!(s.app(&["transport", "p", "--nur-freigegeben", "abc"]).unwrap_err().contains("kein Schlüssel"));
    s.app(&["transport", "p", "--nur-freigegeben", &public]).unwrap();

    // Nothing was shipped to it yet, and then the one who shipped cannot release.
    assert!(s.release(&q, "tina", "f.json", &[]).unwrap_err().contains("noch einmal hierher aus"));
    s.title("lager", "Neu");
    s.ship(&q, "emil", &[]).unwrap();
    assert!(s.release(&q, "emil", "f.json", &[]).unwrap_err().contains("Freigeben muss das jemand anderes"));
    assert!(s.release(&q, "dora", "f.json", &[]).unwrap_err().contains("Freigeben dürfen hier nur: tina, emil"));
    // Neither does it help if somebody else ships on top of it.
    s.title("lager", "Neuer");
    s.ship(&q, "dora", &[]).unwrap();
    let seen = s.app(&["freigabe", &q, "--nutzer", "tina"]).unwrap();
    assert!(s.release(&q, "emil", "f.json", &[]).unwrap_err().contains("jemand anderes"));

    // Past the release: nothing, a guess at the code, a file that is none, one of another key.
    let refused = s.ship(&p, "dora", &[]).unwrap_err();
    has(&refused, &["lager_b.yaml: geändert", "nimmt nur Stände an, die auf dem Server davor freigegeben sind", "nur eine Vorschau"]);
    assert!(s.app(&["ausliefern", "e", &p, "--nutzer", "dora", "--ja", "0123456789abcdef"]).unwrap_err().contains("nimmt nur Stände an"));
    s.write("keine.json", "{}");
    assert!(s.ship(&p, "dora", &["--freigabe", "keine.json"]).unwrap_err().contains("keine Freigabe"));

    // What was looked at is what is released.
    s.title("lager", "Heimlich");
    s.ship(&q, "dora", &[]).unwrap();
    let old = ["freigabe", &q, "--nutzer", "tina", "--ja", &code(&seen)];
    assert!(s.app(&old).unwrap_err().contains("jemand etwas anderes ausgeliefert"));
    let commit = s.git(&["rev-parse", "--short", "HEAD"]);
    has(&s.release(&q, "tina", "f.json", &[]).unwrap(), &[&format!("Stand {}", commit.trim()), "noch nichts davon freigegeben", "Freigegeben von tina", "Gespeichert: f.json"]);

    // A release that somebody changed, for another state, and the right one.
    s.write("falsch.json", &s.read("f.json").replace("tina", "dora"));
    assert!(s.ship(&p, "dora", &["--freigabe", "falsch.json"]).unwrap_err().contains("verändert"));
    s.title("verkauf", "Dazu");
    has(&s.ship(&p, "dora", &["--freigabe", "f.json"]).unwrap_err(), &["ein anderer", &format!("git checkout {}", commit.trim())]);
    s.git(&["checkout", "-q", "HEAD~1"]);
    has(&s.ship(&p, "dora", &["--freigabe", "f.json"]).unwrap(), &["von tina am", "Dorthin ausgeliefert von dora, emil am", "Ausgeliefert."]);
    has(&s.read("p/berichte/lager_b.yaml"), &["Heimlich"]);
    has(&s.read("p/zugang/protokoll.jsonl"), &["Freigegeben: Stand", "nimmt nur Stände mit Freigabe"]);
    has(&s.read("q/zugang/protokoll.jsonl"), &["freigegeben\\nKennung"]);
    s.git(&["checkout", "-q", "-"]);

    // Going back to an earlier release works, and is said.
    s.ship(&q, "dora", &[]).unwrap();
    has(&s.release(&q, "tina", "g.json", &[]).unwrap(), &["Seit der letzten Freigabe geändert:", "berichte/verkauf_b.yaml: geändert", "+ titel: Dazu"]);
    // Git on Windows writes other line ends.
    let file = s.read("e/berichte/verkauf_b.yaml").replace('\n', "\r\n");
    s.change("berichte/verkauf_b.yaml", &file);
    s.ship(&p, "emil", &["--freigabe", "g.json"]).unwrap();
    s.git(&["checkout", "-q", "HEAD~2"]);
    has(&s.ship(&p, "dora", &["--freigabe", "f.json"]).unwrap(), &["Das ist ein Weg zurück", "Ausgeliefert."]);
    s.git(&["checkout", "-q", "-"]);

    // Changed by hand on the server: nobody has shipped that, so nobody releases it.
    let there = s.read("q/gleich.sql");
    s.write("q/gleich.sql", "SELECT ort, betrag * 2 AS betrag FROM a_roh\n");
    has(&s.app(&["transport", "q"]).unwrap(), &["Jemand hat sie auf dem Server geändert", &public]);
    assert!(s.app(&["freigabe", &q, "--nutzer", "tina"]).unwrap_err().contains("danach auf dem Server geändert"));
    s.write("q/gleich.sql", &there);

    // Releases by an earlier key end with it, and broken settings let nothing in.
    let new = key(&s.app(&["transport", "q", "--neu"]).unwrap());
    s.app(&["transport", "p", "--nur-freigegeben", &new]).unwrap();
    assert!(s.ship(&p, "dora", &["--freigabe", "g.json"]).unwrap_err().contains("stammt nicht von dem Server"));
    let settings = s.read("p/zugang/transport.json");
    s.write("p/zugang/transport.json", &settings.replace("\"nur_freigegeben\"", "\"nur\""));
    assert!(s.ship(&p, "dora", &[]).unwrap_err().contains("transport.json ist beschädigt"));
    s.write("p/zugang/transport.json", &settings);
    s.app(&["transport", "p", "--loeschen"]).unwrap();
    s.ship(&p, "dora", &[]).unwrap();
}

#[test]
fn an_emergency_lets_one_state_through() {
    let mut s = Setup::new("notfall");
    let (q, p) = (s.start("q"), s.start("p"));
    assert!(s.app(&["transport", "p", "--notfall", "0123456789abcdef0123456789abcdef", "--grund", "x"]).unwrap_err().contains("keine Ausnahme") );
    let public = key(&s.app(&["transport", "q", "--freigeber", "dora", "--auch-eigene"]).unwrap());
    s.app(&["transport", "p", "--nur-freigegeben", &public]).unwrap();
    let refused = s.ship(&p, "dora", &[]).unwrap_err();
    let state = refused.split("mit der Kennung ").nth(1).unwrap().split_whitespace().next().unwrap().to_string();
    assert!(s.app(&["transport", "p", "--notfall", &state]).unwrap_err().contains("--grund"));
    s.app(&["transport", "p", "--notfall", &state, "--grund", "Server Q steht"]).unwrap();
    // Only this one, and only once.
    s.title("lager", "Anderes");
    assert!(s.ship(&p, "dora", &[]).unwrap_err().contains("Im Notfall"));
    s.git(&["checkout", "-q", "HEAD~1"]);
    has(&s.ship(&p, "dora", &[]).unwrap(), &["als Notfall erlaubt", "Server Q steht", "Ausgeliefert."]);
    has(&s.read("p/zugang/protokoll.jsonl"), &["Notfall, Stand", "Ohne Freigabe, als Notfall"]);
    assert!(s.ship(&p, "dora", &[]).unwrap_err().contains("nimmt nur Stände an"));
    // With this setting whoever ships may release, too.
    s.ship(&q, "dora", &[]).unwrap();
    s.release(&q, "dora", "f.json", &[]).unwrap();
    s.ship(&p, "dora", &["--freigabe", "f.json"]).unwrap();

    // A copy of the server cannot release in its name.
    s.app(&["transport", "p", "--loeschen"]).unwrap();
    let made = fs::read_dir(s.dir.join("sicherungen-q")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n != "q-laufend").max().unwrap();
    let out = s.app(&["wiederherstellen", &format!("sicherungen-q/{made}"), "kopie"]).unwrap();
    has(&out, &["Der Schlüssel zum Freigeben"]);
    assert!(s.dir.join("q/zugang/transport.schluessel").exists() && !s.dir.join("kopie/zugang/transport.schluessel").exists());
}

#[test]
fn areas_are_released_one_by_one() {
    let mut s = Setup::new("bereiche");
    let (q, p) = (s.start("q"), s.start("p"));
    let public = key(&s.app(&["transport", "q", "--freigeber", "tina,emil"]).unwrap());
    s.app(&["transport", "p", "--nur-freigegeben", &public]).unwrap();
    s.ship(&q, "dora", &[]).unwrap();
    s.release(&q, "tina", "alles.json", &[]).unwrap();
    // A release of everything also holds for each part.
    for area in ["gemeinsam", "lager"] {
        s.ship(&p, "dora", &["--bereich", area, "--freigabe", "alles.json"]).unwrap();
    }
    s.ship(&p, "dora", &["--freigabe", "alles.json"]).unwrap();

    s.title("lager", "Lager neu");
    s.title("verkauf", "Verkauf neu");
    s.ship(&q, "dora", &[]).unwrap();
    s.release(&q, "tina", "lager.json", &["--bereich", "lager"]).unwrap();
    assert!(s.ship(&p, "dora", &["--freigabe", "lager.json"]).unwrap_err().contains("mit --bereich lager"));
    assert!(s.ship(&p, "dora", &["--bereich", "verkauf", "--freigabe", "lager.json"]).unwrap_err().contains("nur der Bereich 'lager'"));
    assert!(s.ship(&p, "dora", &["--bereich", "verkauf"]).unwrap_err().contains("nur Stände an"));
    let done = s.ship(&p, "dora", &["--bereich", "lager", "--freigabe", "lager.json"]).unwrap();
    assert!(!done.contains("allen Bereichen gemeinsam"), "{done}");
    assert!(s.read("p/berichte/lager_b.yaml").contains("neu") && !s.read("p/berichte/verkauf_b.yaml").contains("neu"));

    // Emil ships one area, and the other changes with it, because they share a query.
    s.release(&q, "tina", "v.json", &["--bereich", "verkauf"]).unwrap();
    s.change("gleich.sql", "SELECT ort, betrag + 1 AS betrag FROM a_roh\n");
    s.ship(&q, "emil", &["--bereich", "lager"]).unwrap();
    for area in ["lager", "verkauf"] {
        assert!(s.release(&q, "emil", "x.json", &["--bereich", area]).unwrap_err().contains("jemand anderes"), "{area}");
    }
    // What is shared is newer there than here.
    s.change("merkmale/ort.yaml", "merkmal: ort\nbezeichnung: Stadt\ntyp: text\n");
    s.ship(&q, "dora", &["--bereich", "gemeinsam"]).unwrap();
    s.release(&q, "tina", "w.json", &["--bereich", "lager"]).unwrap();
    has(&s.ship(&p, "dora", &["--bereich", "lager", "--freigabe", "w.json"]).unwrap(), &["So zusammen hat das niemand geprüft", "Ausgeliefert."]);
    assert!(s.app(&["freigabe", &q, "--nutzer", "tina", "--bereich", "nichts"]).unwrap_err().contains("gibt es nicht"));
}

#[test]
fn nobody_releases_what_was_not_written_down() {
    let mut s = Setup::new("luecke");
    let (q, p) = (s.start("q"), s.start("p"));
    // Dora brings something before anybody writes it down, and then only another area.
    s.title("lager", "Von Dora");
    s.ship(&q, "dora", &[]).unwrap();
    let public = key(&s.app(&["transport", "q", "--freigeber", "tina,dora,emil"]).unwrap());
    s.app(&["transport", "p", "--nur-freigegeben", &public]).unwrap();
    s.title("verkauf", "Auch");
    s.ship(&q, "dora", &["--bereich", "verkauf"]).unwrap();
    for user in ["dora", "tina"] {
        assert!(s.release(&q, user, "x.json", &["--bereich", "lager"]).unwrap_err().contains("einmal das ganze Modell"));
    }
    // Who came before is still known if somebody else ships all of it.
    s.ship(&q, "emil", &[]).unwrap();
    for user in ["dora", "emil"] {
        assert!(s.release(&q, user, "x.json", &["--bereich", "lager"]).unwrap_err().contains("jemand anderes"), "{user}");
    }
    s.release(&q, "tina", "r1.json", &[]).unwrap();

    // The same after a crash that came before the line, or in the middle of a letter in it.
    s.title("lager", "Ohne Zeile \u{202e}");
    s.ship(&q, "dora", &[]).unwrap();
    let lines = s.read("q/zugang/transport.jsonl");
    let cut = lines.trim_end().rfind('\n').unwrap() + 1;
    fs::write(s.dir.join("q/zugang/transport.jsonl"), [&lines.as_bytes()[..cut], b"{\"nutzer\":\"J\xc3"].concat()).unwrap();
    s.title("verkauf", "Dann");
    s.ship(&q, "emil", &["--bereich", "verkauf"]).unwrap();
    assert!(s.release(&q, "dora", "x.json", &["--bereich", "lager"]).unwrap_err().contains("einmal das ganze Modell"));
    s.ship(&q, "emil", &[]).unwrap();
    assert!(s.release(&q, "dora", "x.json", &["--bereich", "lager"]).unwrap_err().contains("jemand anderes"));
    // No sign hides others from whoever looks.
    has(&s.release(&q, "tina", "r2.json", &[]).unwrap(), &["- titel: Von Dora", "+ titel: Ohne Zeile \\u{202e}"]);

    // One area goes back behind a release of everything.
    s.ship(&p, "dora", &["--freigabe", "r2.json"]).unwrap();
    s.git(&["checkout", "-q", "HEAD~2"]);
    has(&s.ship(&p, "dora", &["--bereich", "lager", "--freigabe", "r1.json"]).unwrap(), &["Das ist ein Weg zurück"]);
}
