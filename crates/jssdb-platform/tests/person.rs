//! Finding, handing out and deleting everything about a person. All people here are made up.

use jssdb_persist::Store;
use jssdb_platform::{Options, Project};
use jssdb_types::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

struct Folder(PathBuf);

impl Folder {
    fn write(&self, file: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let path = |a: &&str| a.strip_prefix('@').map_or(a.to_string(), |p| self.0.join(p).display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args.iter().map(path).collect::<Vec<_>>(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    fn query(&self, sql: &str) -> Vec<String> {
        let store = Store::open(self.0.join("p/datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        r.rows.iter().map(|row| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|")).collect()
    }
    /// Delete as a person does: look first, then agree.
    fn delete(&self, who: &[&str]) -> (String, String) {
        let args = [&["person", "@p"], who, &["--loeschen"]].concat();
        let shown = self.ok(&args);
        let code = shown.rsplit("--ja ").next().unwrap().trim().to_string();
        (shown, self.ok(&[&args[..], &["--ja", &code]].concat()))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// What tells that it is Erika Muster, customer 4711.
const HER: [&str; 6] = ["erika", "muster", "4711", "musterweg", "0170 5550199", "mu-77"];

/// Customers, orders in several files, notes, plans by customer. Customer numbers are numbers in one file and the amounts
/// contain the same number, so that only the right ones may go.
fn project(name: &str) -> Folder {
    let dir = std::env::temp_dir().join(format!("jssdb-person-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let f = Folder(dir);
    for (n, ty, more) in [("kunde", "ganzzahl", "stammdaten: kunden\n"), ("name", "text", ""), ("ort", "text", ""), ("monat", "ganzzahl", ""), ("auftrag", "text", "")] {
        f.write(&format!("p/merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n{more}"));
    }
    f.write("p/daten/kunden.csv", "\u{feff}Kunde;Name;Ort;Straße;Telefon;Intern\r\n4711;Erika Muster;Köln;Musterweg 3;0170 5550199;VIP Erika\r\n4712;\"Otto; Beispiel\";Köln;Hauptstr. 1;0170 5550111;\r\n4713;Ida Probe;Bonn;Hauptstr. 2;0170 5550122;x\r\n");
    f.write("p/tabellen/kunden_roh.yaml", "tabelle: kunden_roh\nart: rohdaten\ndatei: daten/kunden.csv\ntrennzeichen: ';'\nfelder: {kunde: {typ: ganzzahl, spalte: Kunde}, name: {typ: text, spalte: Name}, ort: {typ: text, spalte: Ort}, strasse: {typ: text, spalte: Straße}, telefon: {typ: text, spalte: Telefon}}\n");
    f.write("p/daten/a_1.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A1,1,10,erste Bestellung\n4712,A2,1,4711,\"Gruß an Muster, Erika\"\n4713,A3,2,300,\n");
    f.write("p/daten/a_2.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A4,2,20,\n4712,A5,3,5,ruhig\n");
    f.write("p/tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a_*.csv\nfalsche_zeilen: aussortieren\nfelder: {kdnr: ganzzahl, auftrag: text, monat: ganzzahl, menge: ganzzahl, notiz: text}\n");
    f.write("p/tabellen/kunden.yaml", "tabelle: kunden\nart: bestand\nschluessel: [kunde]\nfelder: [name, ort]\naus: umrechnungen/kunden.sql\n");
    f.write("p/umrechnungen/kunden.sql", "SELECT kunde, name, ort FROM kunden_roh");
    f.write("p/tabellen/a.yaml", "tabelle: a\nart: bestand\nschluessel: [kunde, auftrag, monat]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/a.sql\n");
    f.write("p/umrechnungen/a.sql", "SELECT kdnr AS kunde, auftrag, monat, menge FROM a_roh");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [a]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [monat]\nkennzahlen: [menge]\naufriss: [kunde]\n");
    f.write("p/berichte/orte.yaml", "bericht: orte\nsicht: s\nzeilen: [ort]\nkennzahlen: [menge]\n");
    f.write("p/planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [kunde, monat]\nkennzahl: menge\nversionen: [plan]\n");
    f.ok(&["ausfuehren", "@p"]);
    f
}

fn request(addr: SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> (String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut answer = Vec::new();
    s.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    (answer[9..12].to_string(), answer)
}

fn password(f: &Folder, name: &str, role: &str) -> String {
    f.ok(&["nutzer", "@p", name, "--rollen", role]).lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().into()
}

fn sign_in(addr: SocketAddr, name: &str, password: &str) -> String {
    let answer = request(addr, "POST", "/api/anmelden", "", &format!("name={name}&passwort={password}")).1;
    answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: jssdb")).map(|c| format!("jssdb{}", c.split(';').next().unwrap())).unwrap_or_else(|| panic!("{answer}"))
}

fn serve(f: &Folder, backups: Option<PathBuf>) -> SocketAddr {
    let root = f.0.join("p");
    let (store, project) = (Store::open(root.join("datenbank")).unwrap(), Project::read(&root).unwrap().0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options { backups, ..Options::default() }));
    addr
}

fn files(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).unwrap().flatten().flat_map(|e| if e.path().is_dir() { files(&e.path()) } else { vec![e.path()] }).collect()
}

/// Everywhere in a project where one of these words stands: in the bytes of every file, whatever it is, and in every
/// value of the database, whose files are compressed. Numbers count as a whole value only.
fn traces(root: &Path, words: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for file in files(root) {
        let bytes = fs::read(&file).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        for w in words {
            let has = if w.bytes().all(|b| b.is_ascii_digit()) {
                // As a value of its own, and not in a checksum or an amount.
                text.lines().any(|l| l.starts_with(&format!("{w},")) || l.starts_with(&format!("{w};")) || l.contains(&format!("kunde {w}")) || l.contains(&format!("\"{w}\"")))
            } else {
                text.contains(w)
            };
            if has {
                out.push(format!("{}: {w}", file.display()));
            }
        }
    }
    let db = Store::read(root.join("datenbank")).unwrap();
    for (name, t) in db.tables() {
        for (f, c) in t.schema().fields.iter().zip(t.columns()) {
            if name.ends_with("_stand") || ["menge", "differenz", "pruefsumme", "version"].contains(&f.name.as_str()) {
                continue;
            }
            for r in 0..t.rows() {
                let v = c.get(r);
                let shown = f.show(&v).to_lowercase();
                if v != Value::Null && words.iter().any(|w| if matches!(v, Value::Int64(_)) { shown == *w } else { shown.contains(w) }) {
                    out.push(format!("{name}.{}: {shown}", f.name));
                }
            }
        }
    }
    out
}

/// Plans, comments, a lock and a log that name her.
fn use_it(addr: SocketAddr, cookie: &str) {
    let post = |path: &str, more: &str| {
        let (status, answer) = request(addr, "POST", path, cookie, &format!("name=plan&version=plan&{more}"));
        assert_eq!(status, "200", "{path} {more}: {answer}");
    };
    post("/api/uebernehmen", "");
    post("/api/planung", "merkmal=4711&merkmal=1&gesehen=10&neu=15");
    post("/api/planung", "merkmal=4712&merkmal=1&gesehen=4.711&neu=4.800");
    post("/api/kommentar", "merkmal=4711&merkmal=1&text=Mehr");
    post("/api/kommentar", "merkmal=4712&merkmal=1&text=Abgesprochen mit Erika Muster");
    let (status, answer) = request(addr, "GET", "/api/export?name=summe&format=csv&filter=kunde&wert=4711", cookie, "");
    assert_eq!(status, "200", "{answer}");
}

#[test]
fn nothing_is_left_of_a_person_and_the_other_sums_are_right() {
    let f = project("gone");
    let chief = password(&f, "chef", "alles");
    let backups = f.0.join("sicherungen");
    fs::create_dir_all(&backups).unwrap();
    {
        // Entries of somebody who has the platform open, and a backup with everything.
        let addr = serve(&f, Some(backups.clone()));
        let cookie = sign_in(addr, "chef", &chief);
        use_it(addr, &cookie);
        let series = backups.join("p-laufend");
        let begin = Instant::now();
        while !fs::read_dir(&backups).unwrap().flatten().any(|e| e.path().join("SICHERUNG.txt").exists() || e.path().join("datenbank").is_dir()) {
            assert!(begin.elapsed() < Duration::from_secs(60), "no backup");
            std::thread::sleep(Duration::from_millis(50));
        }
        while !fs::read_dir(series.join("staende")).is_ok_and(|d| d.flatten().next().is_some()) {
            assert!(begin.elapsed() < Duration::from_secs(60), "no point: {:?}", files(&backups));
            std::thread::sleep(Duration::from_millis(50));
        }
        let post = |more: &str| request(addr, "POST", "/api/person", &cookie, more);
        // Nobody but those who may do everything.
        let low = password(&f, "max", "alles");
        assert_eq!(request(addr, "POST", "/api/person", "", "wer=kunde%3D4711").0, "401");
        let _ = low;
        let root = f.0.join("p");
        // The running platform holds the database, so only its files are looked at here.
        let shown = post("wer=kunde%3D4711&wer=Erika+Muster").1;
        for part in ["kunden_roh: 1 Zeile (Rohdaten)", "a_roh: 3 Zeilen (Rohdaten)", "plan_journal: ", "plattform_kommentare: 2 Zeilen (Kommentare)", "Protokoll: 1 Zeilen", "Datei daten/kunden.csv: Lieferung, wird", "Datei daten/a_1.csv"] {
            assert!(shown.contains(part), "{part} is missing in {shown}");
        }
        let all = post("tun=auskunft&wer=kunde%3D4711&wer=Erika+Muster").1;
        assert!(all.contains("Musterweg 3") && all.contains("0170 5550199") && !all.contains("Beispiel"), "{all}");
        let shown = post("tun=loeschen&wer=kunde%3D4711&wer=Erika+Muster").1;
        assert!(shown.contains("Noch ist nichts geändert") && shown.contains("Summen, in denen die Person steckt, werden kleiner"), "{shown}");
        let code = shown.rsplit("--ja ").next().unwrap().trim().to_string();
        assert_eq!(post(&format!("tun=loeschen&wer=kunde%3D4711&wer=Erika+Muster&passwort={chief}&zustimmung=falsch")).0, "400");
        for without in ["", "&passwort=geraten"] {
            let (status, answer) = post(&format!("tun=loeschen&wer=kunde%3D4711&wer=Erika+Muster&zustimmung={code}{without}"));
            assert!(status == "400" && answer.contains("dein Passwort stimmt nicht"), "{answer}");
        }
        let done = post(&format!("tun=loeschen&wer=kunde%3D4711&wer=Erika+Muster&passwort={chief}&zustimmung={code}")).1;
        assert!(done.contains("Gelöscht, Nummer 1") && done.contains("Sicherungen, die JSSDB selbst macht, enthalten sie bis"), "{done}");
        // People go on working, and see it at once.
        let report = request(addr, "GET", "/api/bericht?name=summe", &cookie, "").1;
        assert!(report.contains("4.711") && !report.contains("4.721"), "{report}");
        let mask = request(addr, "GET", "/api/planung?name=plan&version=plan", &cookie, "").1;
        assert!(mask.contains("4.800") && !mask.contains("\"4711\""), "{mask}");
        // What is on the disk now, without the log of the database, which was folded.
        let copy = f.0.join("kopie");
        copy_all(&root, &copy);
        assert_eq!(traces(&copy, &HER), Vec::<String>::new());
    }
    let copy = Folder(f.0.join("kopie2"));
    copy_all(&f.0.join("kopie"), &copy.0.join("p"));
    // The sums are those of the files without her.
    assert_eq!(copy.query("SELECT monat, SUM(menge) AS m FROM a GROUP BY monat ORDER BY monat"), ["1|4711", "2|300", "3|5"]);
    assert_eq!(copy.query("SELECT kunde, SUM(differenz) AS m FROM plan_journal GROUP BY kunde ORDER BY kunde"), ["4712|4805", "4713|300"]);
    assert_eq!(copy.query("SELECT kommentar FROM plattform_kommentare"), ["Abgesprochen mit gelöscht 1"]);
    // The others keep every byte of their lines.
    assert_eq!(copy.read("p/daten/kunden.csv"), "\u{feff}Kunde;Name;Ort;Straße;Telefon;Intern\r\n4712;\"Otto; Beispiel\";Köln;Hauptstr. 1;0170 5550111;\r\n4713;Ida Probe;Bonn;Hauptstr. 2;0170 5550122;x\r\n");
    assert_eq!(copy.read("p/daten/a_1.csv"), "kdnr,auftrag,monat,menge,notiz\n4712,A2,1,4711,Gruß an gelöscht 1\n4713,A3,2,300,\n");
    // The files are still the deliveries that they were.
    copy.ok(&["ausfuehren", "@p"]);
    assert_eq!(copy.query("SELECT COUNT(*) AS n FROM a_roh"), ["3"]);
    assert!(copy.ok(&["protokoll", "@p", "--pruefen"]).contains("davon geschwärzt"));
    assert!(copy.ok(&["person", "@p"]).contains("1: am "));

    // She does not come back with a later delivery, which is taken in otherwise.
    copy.write("p/daten/a_3.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A9,3,1000,\n4713,A8,3,7,ERIKA  MUSTER fragt\n4711,A10,drei,1,\n4713,A11,Erika Muster,1,\n");
    let out = copy.ok(&["ausfuehren", "@p"]);
    assert!(out.contains("dessen Daten gelöscht sind"), "{out}");
    assert_eq!(copy.query("SELECT kdnr, menge, notiz FROM a_roh WHERE monat = 3 ORDER BY menge"), ["4712|5|ruhig", "4713|7|gelöscht 1 fragt"]);
    assert!(copy.query("SELECT wert FROM plattform_fehler").iter().all(|v| !v.to_lowercase().contains("erika")));
    // The delivery itself has her, and asking again corrects that, too.
    copy.delete(&["kunde=4711", "Erika Muster"]);
    assert_eq!(traces(&copy.0.join("p"), &HER), Vec::<String>::new());

    // An old backup of hers brings her back to nobody.
    let old = fs::read_dir(&backups).unwrap().flatten().map(|e| e.path()).find(|p| p.join("datenbank").is_dir()).unwrap();
    let series = backups.join("p-laufend");
    for name in ["geloescht.json", "geloescht.schluessel"] {
        fs::copy(copy.0.join("p/zugang").join(name), series.join(name)).unwrap();
        fs::copy(copy.0.join("p/zugang").join(name), old.join("zugang").join(name)).unwrap();
    }
    let out = f.ok(&["wiederherstellen", &old.display().to_string(), "@neu"]);
    assert!(out.contains("Darin standen noch gelöschte Personen"), "{out}");
    assert_eq!(traces(&f.0.join("neu"), &HER), Vec::<String>::new());
    let out = f.ok(&["wiederherstellen", &series.display().to_string(), "@neu2"]);
    assert!(out.contains("Darin standen noch gelöschte Personen"), "{out}");
    assert_eq!(traces(&f.0.join("neu2"), &HER), Vec::<String>::new());
}

fn copy_all(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().flatten() {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy_all(&e.path(), &to) } else { fs::copy(e.path(), to).map(|_| ()).unwrap() }
    }
}

#[test]
fn sums_stay_if_somebody_wants_them() {
    let f = project("sums");
    assert!(HER.iter().all(|w| *w == "mu-77" || traces(&f.0.join("p"), &[*w]).len() > 1), "{:?}", traces(&f.0.join("p"), &HER));
    let before = files(&f.0.join("p/datenbank")).into_iter().map(|p| (fs::read(&p).unwrap(), p)).collect::<Vec<_>>();
    let (sum, towns) = (f.ok(&["bericht", "@p", "summe"]), f.ok(&["bericht", "@p", "orte"]));
    let (shown, done) = f.delete(&["kunde=4711", "Erika Muster", "--summen-behalten"]);
    assert!(shown.contains("kunden_roh: dabei geleert: name, strasse, telefon") && shown.contains("kunden_roh.ort") && shown.contains("a_roh.auftrag"), "{shown}");
    assert!(done.contains("JSSDB löscht sie erst, wenn die Plattform mit --sicherungen läuft"));
    assert_eq!([f.ok(&["bericht", "@p", "summe"]), f.ok(&["bericht", "@p", "orte"])], [sum, towns.clone()]);
    assert_eq!(traces(&f.0.join("p"), &HER), Vec::<String>::new());
    // The tables are written anew, and neither a file from before nor the log is still there.
    let stays = before.iter().filter(|(b, p)| b.len() > 200 && fs::read(p).is_ok_and(|now| now == *b)).map(|b| &b.1).collect::<Vec<_>>();
    // Of those with any rows only the list of loaded tables, which did not name her.
    assert!(stays.len() <= 1, "{stays:?}");
    assert!(f.read("p/daten/kunden.csv").contains("\r\n-1000001;;Köln;;;\r\n"), "{}", f.read("p/daten/kunden.csv"));
    f.ok(&["ausfuehren", "@p", "--neu"]);
    assert_eq!(f.ok(&["bericht", "@p", "orte"]), towns);
    f.write("p/daten/kunden.csv", "Kunde;Name;Ort;Straße;Telefon\n4711;Erika Muster;Köln;Musterweg 3;0170 5550199\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(f.query("SELECT COUNT(*) AS alle, COUNT(name) AS namen, COUNT(strasse) AS strassen FROM kunden_roh WHERE kunde = -1000001"), ["2|0|0"]);
}

#[test]
fn what_cannot_be_found_is_said() {
    let f = project("wrong");
    for who in [&["kundee=4711"][..], &["Eva"], &["kunde="], &[]] {
        f.app(&[&["person", "@p", "--loeschen"], who].concat()).unwrap_err();
    }
    // Names from the master data are proposed, and a value that nobody has is pointed out.
    let shown = f.ok(&["person", "@p", "kunde=4711"]);
    assert!(shown.contains("name \"Erika Muster\""), "{shown}");
    assert!(f.ok(&["person", "@p", "kunde=99"]).contains("nichts"));
    f.write("p/README.md", "Fragen an Erika Muster\n");
    f.ok(&["person", "@p", "kunde=4711", "Erika Muster", "--datei", "@auskunft.xlsx"]);
    assert!(fs::read(f.0.join("auskunft.xlsx")).unwrap().starts_with(b"PK"));
    let (_, done) = f.delete(&["kunde=4711", "Erika Muster"]);
    assert!(done.contains("Bitte von Hand ändern") && done.contains("README.md"), "{done}");
    assert!(traces(&f.0.join("p"), &HER).iter().all(|t| t.contains("README.md")));
}

#[test]
fn a_deletion_that_was_cut_off_is_finished_later() {
    let f = project("crash");
    let chief = password(&f, "chef", "alles");
    let others = || f.query("SELECT kdnr, auftrag FROM a_roh ORDER BY auftrag");
    // One file cannot be replaced, as if somebody had it open.
    f.write("p/daten/.a_1.csv.neu/x", "");
    let args = ["person", "@p", "kunde=4711", "Erika Muster", "--loeschen"];
    let code = f.ok(&args).rsplit("--ja ").next().unwrap().trim().to_string();
    let wrong = f.app(&[&args[..], &["--ja", &code]].concat()).unwrap_err();
    assert!(wrong.contains("aber noch nicht überall") && wrong.contains("a_1.csv"), "{wrong}");
    assert_eq!(others(), ["4712|A2", "4713|A3", "4712|A5"]);
    // Files and tables do not fit now, so nothing is loaded, and nobody else is deleted.
    f.write("p/daten/a_3.csv", "kdnr,auftrag,monat,menge,notiz\n4713,A6,3,1,\n");
    for again in [&["ausfuehren", "@p"][..], &["ausfuehren", "@p", "--neu"], &["pruefen", "@p"], &["person", "@p", "kunde=4712", "--loeschen"]] {
        if let Ok(out) = f.app(again) {
            assert!(again[0] == "pruefen", "{again:?}: {out}");
        }
    }
    assert_eq!(others(), ["4712|A2", "4713|A3", "4712|A5"]);
    assert!(f.ok(&["person", "@p"]).contains("noch nicht zu Ende"));
    assert!(f.ok(&["person", "@p", "kunde=4712"]).contains("Achtung: in den Tabellen ist die Person gelöscht"));
    // The platform starts all the same, and goes on with it once it can.
    {
        let copy = Folder(f.0.join("kopie"));
        copy_all(&f.0.join("p"), &copy.0.join("p"));
        let addr = serve(&copy, None);
        let cookie = sign_in(addr, "chef", &chief);
        assert_eq!(request(addr, "GET", "/api/bericht?name=summe", &cookie, "").0, "200");
        let load = || request(addr, "POST", "/api/ausfuehren", &cookie, "").1;
        let health = || request(addr, "GET", "/health", "", "").1;
        assert!(health().contains("warnung"), "{}", health());
        assert!(load().contains("aber noch nicht überall"));
        // Also where somebody sees it who was not there, as with a schedule.
        assert!(request(addr, "GET", "/api/laeufe", &cookie, "").1.contains("aber noch nicht überall"));
        let state = || request(addr, "GET", "/api/verwaltung/zustand", &cookie, "").1;
        assert!(state().contains("Löschen nicht zu Ende"), "{}", state());
        let code = request(addr, "POST", "/api/person", &cookie, "tun=loeschen&wer=kunde%3D4712").1;
        assert!(code.contains("aber noch nicht überall"), "{code}");
        fs::remove_dir_all(copy.0.join("p/daten/.a_1.csv.neu")).unwrap();
        // Somebody has sent another file of this name meanwhile.
        copy.write("p/daten/a_2.csv", "kdnr,auftrag,monat,menge,notiz\n4712,A7,3,1,\n");
        let out = load();
        assert!(!out.contains("aber noch nicht"), "{out}");
        assert!(!state().contains("Löschen nicht zu Ende"), "{}", state());
        let done = Folder(copy.0.join("danach"));
        copy_all(&copy.0.join("p"), &done.0.join("p"));
        assert_eq!(done.query("SELECT kdnr, auftrag FROM a_roh ORDER BY auftrag"), ["4712|A2", "4713|A3", "4712|A5", "4713|A6", "4712|A7"]);
        assert_eq!(traces(&done.0.join("p"), &HER), Vec::<String>::new());
    }
    fs::remove_dir_all(f.0.join("p/daten/.a_1.csv.neu")).unwrap();
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(traces(&f.0.join("p"), &HER), Vec::<String>::new());
    assert_eq!(others(), ["4712|A2", "4713|A3", "4712|A5", "4713|A6"]);
    // Cut off before the database was changed, nothing is deleted, and nobody stays on the list.
    let list: serde_json::Value = serde_json::from_str(&f.read("p/zugang/geloescht.json")).unwrap();
    let mut more = list[0].clone();
    (more["zeit"], more["nummer"]) = (1.into(), 2.into());
    f.write("p/zugang/geloescht.json", serde_json::json!([list[0], more]).to_string());
    f.write("p/zugang/loeschung/plan.json", "{\"zeit\":1,\"dateien\":[[\"daten/a_1.csv\",false,\"\"]]}");
    f.ok(&["ausfuehren", "@p"]);
    assert!(f.0.join("p/daten/a_1.csv").exists() && !f.0.join("p/zugang/loeschung").exists());
    assert_eq!(f.ok(&["person", "@p"]).matches(": am ").count(), 1);
}

/// What is left of a file must not stop later runs, and somebody must be left who can create users.
#[test]
fn nothing_is_left_that_stops_later_runs() {
    let f = project("rest");
    f.write("p/daten/a_3.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A6,3,1,\n4712,A7,drei,1,\n");
    f.write("p/tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\ndatei: daten/b_*.csv\nfalsche_zeilen: aussortieren\nfelder: {kunde: ganzzahl, menge: ganzzahl}\n");
    f.write("p/daten/b_1.csv", "kunde,menge\n4711,1\n4712,viel\n");
    f.write("p/tabellen/c_roh.yaml", "tabelle: c_roh\nart: rohdaten\ndatei: daten/c.csv\nfalsche_zeilen: aussortieren\nlieferung: vollstaendig\nfelder: {kunde: ganzzahl, menge: ganzzahl}\n");
    f.write("p/daten/c.csv", "kunde,menge\n4711,1\n4712,viel\n");
    f.ok(&["ausfuehren", "@p"]);
    let (shown, _) = f.delete(&["kunde=4711", "Erika Muster"]);
    for name in ["a_3", "b_1", "c"] {
        assert!(shown.contains(&format!("Datei daten/{name}.csv: Lieferung, wird ganz gelöscht: Übrig wären nur")), "{shown}");
    }
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/daten/b_2.csv", "kunde,menge\n4712,5\n");
    f.write("p/daten/c.csv", "kunde,menge\n4712,5\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!([f.query("SELECT SUM(menge) AS m FROM b_roh"), f.query("SELECT SUM(menge) AS m FROM c_roh")].concat(), ["5", "5"]);

    password(&f, "chef", "alles");
    let refused = f.app(&["person", "@p", "nutzer=chef", "--loeschen"]).unwrap_err();
    assert!(refused.contains("niemanden mehr mit der Rolle 'alles'"), "{refused}");
    password(&f, "eva", "alles");
    f.delete(&["nutzer=chef"]);
    f.app(&["person", "@p", "nutzer=eva", "--loeschen"]).unwrap_err();
}

/// A workbook cannot be changed, so it goes if all its rows are in the database. Other characters and keys that are texts.
#[test]
fn files_of_other_kinds() {
    let f = project("kinds");
    let mut book = rust_xlsxwriter::Workbook::new();
    let sheet = book.add_worksheet();
    for (r, row) in [["mitglied", "beitrag"], ["MU-77", "50"], ["BE-1", "60"]].iter().enumerate() {
        for (c, v) in row.iter().enumerate() {
            sheet.write(r as u32, c as u16, *v).unwrap();
        }
    }
    f.write("p/daten/mitglieder.xlsx", book.save_to_buffer().unwrap());
    f.write("p/merkmale/mitglied.yaml", "merkmal: mitglied\ntyp: text\n");
    f.write("p/tabellen/m_roh.yaml", "tabelle: m_roh\nart: rohdaten\ndatei: daten/mitglieder.xlsx\nfelder: {mitglied: text, beitrag: text}\n");
    f.write("p/daten/alt.csv", b"mitglied;gr\xf6\xdfe\nMU-77;M\nBE-1;\"sehr gro\xdf\"\nBE-2;an M\xfcller, Mu 77\n");
    f.write("p/tabellen/alt_roh.yaml", "tabelle: alt_roh\nart: rohdaten\ndatei: daten/alt.csv\ntrennzeichen: ';'\nzeichensatz: windows-1252\nlieferung: vollstaendig\nfelder: {mitglied: text, groesse: {typ: text, spalte: größe}}\n");
    f.ok(&["ausfuehren", "@p"]);
    let (shown, _) = f.delete(&["mitglied=MU-77"]);
    assert!(shown.contains("Datei daten/mitglieder.xlsx: Lieferung, wird ganz gelöscht") && shown.contains("Datei daten/alt.csv: Lieferung, wird ohne die Person neu geschrieben"), "{shown}");
    assert!(!f.0.join("p/daten/mitglieder.xlsx").exists());
    assert_eq!(fs::read(f.0.join("p/daten/alt.csv")).unwrap(), b"mitglied;gr\xf6\xdfe\nBE-1;\"sehr gro\xdf\"\nBE-2;an M\xfcller, gel\xf6scht 1\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!([f.query("SELECT mitglied FROM m_roh"), f.query("SELECT mitglied FROM alt_roh ORDER BY mitglied")].concat(), ["BE-1", "BE-1", "BE-2"]);
    assert_eq!(traces(&f.0.join("p"), &["mu-77", "mu 77"]), Vec::<String>::new());
}

/// Somebody who worked with the platform: what they planned stays, without their name.
#[test]
fn a_user_is_deleted() {
    let f = project("user");
    let chief = password(&f, "chef", "alles");
    let addr = serve(&f, None);
    let cookie = sign_in(addr, "chef", &chief);
    let eva = password(&f, "eva", "alles");
    let hers = sign_in(addr, "eva", &eva);
    use_it(addr, &hers);
    assert_eq!(request(addr, "POST", "/api/planung", &hers, "name=plan&version=plan&entwurf=ja&merkmal=4712&merkmal=1&gesehen=4.800&neu=1").0, "200");
    let code = request(addr, "POST", "/api/person", &cookie, "tun=loeschen&wer=nutzer%3Deva").1.rsplit("--ja ").next().unwrap().trim().to_string();
    let (status, done) = request(addr, "POST", "/api/person", &cookie, &format!("tun=loeschen&wer=nutzer%3Deva&passwort={chief}&zustimmung={code}"));
    assert_eq!(status, "200", "{done}");
    assert_eq!(request(addr, "GET", "/api/app", &hers, "").0, "401");
    let copy = Folder(f.0.join("kopie"));
    copy_all(&f.0.join("p"), &copy.0.join("p"));
    assert_eq!(copy.query("SELECT DISTINCT nutzer FROM plan_journal"), ["gelöscht 1"]);
    assert_eq!(copy.query("SELECT SUM(differenz) AS m FROM plan_journal WHERE kunde = 4712 AND monat = 1"), ["4800"]);
    assert_eq!(traces(&copy.0.join("p"), &["'eva'", "\"eva\"", "eva:"]), Vec::<String>::new());
    assert!(copy.ok(&["nutzer", "@p"]).contains("chef") && copy.ok(&["protokoll", "@p", "--pruefen"]).contains("In sich passt alles zusammen"));
}

/// Deliveries get numbers in their order. Those of nothing but her rows leave no number, and the next one must count all the same.
#[test]
fn deliveries_after_hers_count() {
    let f = project("numbers");
    f.write("p/daten/a_3.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A6,4,1,\n");
    f.ok(&["ausfuehren", "@p"]);
    f.delete(&["kunde=4711", "Erika Muster"]);
    let sum = || f.query("SELECT SUM(menge) AS m FROM a").concat();
    assert_eq!(sum(), "5016");
    f.write("p/daten/a_4.csv", "kdnr,auftrag,monat,menge,notiz\n4712,A7,4,1,\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(sum(), "5017");
    f.write("p/daten/a_5.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A8,4,1,\n");
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/daten/a_6.csv", "kdnr,auftrag,monat,menge,notiz\n4712,A9,4,1,\n");
    f.ok(&["ausfuehren", "@p"]);
    assert_eq!(sum(), "5018");
    f.ok(&["ausfuehren", "@p"]);
    f.ok(&["ausfuehren", "@p", "--neu"]);
    assert_eq!(sum(), "5018");
}

/// Getting a backup back that still has her, and one of its files cannot be changed.
#[test]
fn a_restored_project_waits_for_its_files() {
    let f = project("restored");
    f.write("p/daten/.a_1.csv.neu/x", "");
    f.ok(&["sichern", "@p", "@s"]);
    fs::remove_dir_all(f.0.join("p/daten/.a_1.csv.neu")).unwrap();
    f.delete(&["kunde=4711", "Erika Muster"]);
    let backup = fs::read_dir(f.0.join("s")).unwrap().flatten().next().unwrap().path();
    fs::create_dir_all(backup.join("zugang")).unwrap();
    for name in ["geloescht.json", "geloescht.schluessel"] {
        fs::copy(f.0.join("p/zugang").join(name), backup.join("zugang").join(name)).unwrap();
    }
    let g = Folder(f.0.join("neu"));
    let out = f.ok(&["wiederherstellen", &backup.display().to_string(), "@neu/p"]);
    assert!(out.contains("ACHTUNG") && out.contains("a_1.csv"), "{out}");
    let rows = || g.query("SELECT kdnr, auftrag FROM a_roh ORDER BY auftrag");
    assert!(g.app(&["ausfuehren", "@p"]).unwrap_err().contains("aber noch nicht überall"));
    assert_eq!(rows(), ["4712|A2", "4713|A3", "4712|A5"]);
    fs::remove_dir_all(g.0.join("p/daten/.a_1.csv.neu")).unwrap();
    g.ok(&["ausfuehren", "@p"]);
    assert_eq!(rows(), ["4712|A2", "4713|A3", "4712|A5"]);
    assert_eq!(traces(&g.0.join("p"), &HER), Vec::<String>::new());
}

/// The list of runs says which file is in the way, but not whom it is called after.
#[test]
fn a_file_with_her_name_is_not_named_in_the_runs() {
    let f = project("named");
    let chief = password(&f, "chef", "alles");
    f.write("p/daten/a_Erika Muster.csv", "kdnr,auftrag,monat,menge,notiz\n4711,A9,2,20,\n4712,A8,3,5,\n");
    f.ok(&["ausfuehren", "@p"]);
    f.write("p/daten/.a_Erika Muster.csv.neu/x", "");
    let args = ["person", "@p", "kunde=4711", "Erika Muster", "--loeschen"];
    let code = f.ok(&args).rsplit("--ja ").next().unwrap().trim().to_string();
    f.app(&[&args[..], &["--ja", &code]].concat()).unwrap_err();
    let addr = serve(&f, None);
    let cookie = sign_in(addr, "chef", &chief);
    request(addr, "POST", "/api/ausfuehren", &cookie, "");
    let runs = request(addr, "GET", "/api/laeufe", &cookie, "").1;
    assert!(runs.contains("aber noch nicht überall") && runs.contains("gelöscht 1.csv"), "{runs}");
    assert!(!runs.contains("Erika"), "{runs}");
}

#[test]
fn files_of_sap_lose_a_person_too() {
    let list = "Liste                 1\n\n|   Kdnr|Name         |Monat|Betrag |\n-----------------\n|   4711|Erika Muster |    1|  10,00|\n|   4712|Otto Beispiel|    1|  20,00|\n|   4713|Ida Probe    |    1|  30,00|\n|*      |             |     |  60,00|\n";
    let wide: Vec<u8> = "\u{feff}".encode_utf16().chain(list.encode_utf16()).flat_map(u16::to_le_bytes).collect();
    for (i, bytes) in [list.as_bytes().to_vec(), list.replace('\n', "\r").into_bytes(), wide].into_iter().enumerate() {
        let f = project(&format!("sap{i}"));
        f.write("p/daten/liste.txt", bytes);
        let fields = "{kdnr: {typ: ganzzahl, spalte: Kdnr}, name: {typ: text, spalte: Name}, monat: {typ: ganzzahl, spalte: Monat}, betrag: {typ: 'dezimal(15,2)', spalte: Betrag}}";
        let raw = format!("tabelle: l_roh\nart: rohdaten\ndatei: daten/liste.txt\ntrennzeichen: '|'\ndezimalzeichen: ','\nkopfzeile: {}\nsummenzeilen: weglassen\nfelder: {fields}\n", if i == 1 { 2 } else { 3 });
        // Without line feeds, lines without anything do not count.
        f.write("p/tabellen/l_roh.yaml", &raw);
        f.write("p/tabellen/l.yaml", "tabelle: l\nart: bestand\nschluessel: [kunde, monat]\nkennzahlen: {betrag: 'dezimal(15,2)'}\naus: umrechnungen/l.sql\n");
        f.write("p/umrechnungen/l.sql", "SELECT kdnr AS kunde, monat, betrag FROM l_roh");
        let out = f.ok(&["ausfuehren", "@p"]);
        assert!(out.contains("1 Summenzeile weggelassen"), "{out}");
        assert_eq!(f.query("SELECT COUNT(*), SUM(betrag) FROM l"), ["3|60.00"]);
        f.delete(&["kunde=4711"]);
        let left = f.read("p/daten/liste.txt");
        assert!(!left.contains("Erika") && !left.contains("4711") && left.contains("Otto Beispiel") && !left.contains("|*"), "{left}");
        // Read anew, the sum is not missed.
        f.write("p/tabellen/l_roh.yaml", format!("{raw}leerzeichen: weglassen\n"));
        f.ok(&["ausfuehren", "@p"]);
        assert_eq!(f.query("SELECT COUNT(*), SUM(betrag) FROM l_roh"), ["2|50.00"]);
    }
}
