//! The administration in the browser: what it shows, and that it cannot be used to get more than it should give.

use jssdb_persist::Store;
use jssdb_platform::{Options, Project};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;

struct Platform {
    dir: PathBuf,
    addr: SocketAddr,
}

impl Drop for Platform {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn app(args: &[&str]) -> String {
    let mut out = Vec::new();
    jssdb_platform::run(&args.iter().map(ToString::to_string).collect::<Vec<_>>(), &mut out).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    String::from_utf8(out).unwrap()
}

fn encoded(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

impl Platform {
    /// `users` have roles. Returns their passwords, too. `before` runs when there are users, but no server yet.
    fn start(name: &str, users: &[(&str, &str)], before: impl FnOnce(&str)) -> (Platform, Vec<String>) {
        let dir = std::env::temp_dir().join(format!("jssdb-admin-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let root = dir.join("laden");
        for (file, text) in [
            ("merkmale/ort.yaml", "merkmal: ort\ntyp: text\n"),
            ("tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {ort: text, betrag: ganzzahl}\n"),
            ("tabellen/a.yaml", "tabelle: a\nart: bewegungen\nmerkmale: [ort]\nkennzahlen: {betrag: ganzzahl}\naus: a.sql\n"),
            ("sichten/s.yaml", "sicht: s\nvereint: [a]\n"),
            ("berichte/b.yaml", "bericht: b\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag]\n"),
            ("rollen/leser.yaml", "rolle: leser\nberichte: [b]\nwerte: {ort: [Bonn]}\n"),
            ("rollen/lader.yaml", "rolle: lader\nberichte: alle\nladen: ja\n"),
            ("a.sql", "SELECT ort, betrag FROM a_roh\n"),
            ("daten/a.csv", "ort,betrag\nBonn,5\n"),
        ] {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        let project = root.to_str().unwrap();
        app(&["ausfuehren", project]);
        let password = |out: String| out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string();
        let passwords = users.iter().map(|(n, r)| password(app(&["nutzer", project, n, "--rollen", r]))).collect();
        before(project);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let store = Store::open(root.join("datenbank")).unwrap();
        let options = Options { backups: Some(dir.join("sicherungen")), ..Options::default() };
        // The thread ends with the test.
        std::thread::spawn(move || jssdb_platform::serve(&listener, Project::read(&root).unwrap().0, store, options));
        (Platform { dir, addr }, passwords)
    }

    fn ask(&self, method: &str, path: &str, cookie: &str, values: &[(&str, &str)]) -> (u16, String) {
        let body = values.iter().map(|(n, v)| format!("{n}={}", encoded(v))).collect::<Vec<_>>().join("&");
        let mut s = TcpStream::connect(self.addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", self.addr, body.len()).unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        (answer[9..12].parse().unwrap(), answer)
    }

    fn enter(&self, name: &str, password: &str) -> Result<String, String> {
        let (status, answer) = self.ask("POST", "/api/anmelden", "", &[("name", name), ("passwort", password)]);
        let cookies: Vec<_> = answer.lines().filter_map(|l| l.strip_prefix("Set-Cookie: ")?.split(';').next()).collect();
        if status == 200 { Ok(cookies.join("; ")) } else { Err(answer) }
    }

    fn list(&self, cookie: &str, what: &str) -> String {
        let (status, answer) = self.ask("GET", &format!("/api/verwaltung/{what}"), cookie, &[]);
        assert_eq!(status, 200, "{answer}");
        answer
    }

    /// Change a user. Returns the new password, which can be empty, or the message.
    fn change(&self, (cookie, own): (&str, &str), action: &str, name: &str, more: &[(&str, &str)]) -> Result<String, String> {
        let (status, answer) = self.ask("POST", "/api/verwaltung/nutzer", cookie, &[&[("aktion", action), ("name", name), ("passwort", own)], more].concat());
        let after = |mark: &str| answer.split_once(mark).map_or(String::new(), |a| a.1.split('"').next().unwrap().to_string());
        if status == 200 { Ok(after(r#""passwort":""#)) } else { Err(format!("{status} {}", after(r#""fehler":""#))) }
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("laden/zugang/protokoll.jsonl")).unwrap()
    }
}

fn refused<T: std::fmt::Debug>(r: Result<T, String>, why: &str) {
    let e = r.unwrap_err();
    assert!(e.contains(why), "{e}");
}

#[test]
fn an_administrator_manages_users_with_their_password() {
    let (p, pw) = Platform::start("users", &[("chef", "alles"), ("anna", "leser")], |_| ());
    let chef = p.enter("chef", &pw[0]).unwrap();
    let me = (chef.as_str(), pw[0].as_str());
    let eva = p.change(me, "anlegen", " Eva ", &[("rolle", "leser")]).unwrap();
    let session = p.enter("eva", &eva).unwrap();
    assert!(p.ask("GET", "/api/bericht?name=b", &session, &[]).1.contains("Bonn"));
    // Roles count at once, and only for who has seen the present ones.
    refused(p.change(me, "rollen", "eva", &[("rolle", "lader"), ("vorher", "alles")]), "inzwischen");
    assert_eq!(p.ask("GET", "/api/laeufe", &session, &[]).0, 403);
    p.change(me, "rollen", "eva", &[("rolle", "lader"), ("rolle", "leser"), ("vorher", "leser")]).unwrap();
    assert_eq!(p.ask("GET", "/api/laeufe", &session, &[]).0, 200);
    // A new password ends the sessions with the old one.
    let new = p.change(me, "passwort", "eva", &[]).unwrap();
    assert_eq!(p.ask("GET", "/api/app", &session, &[]).0, 401);
    p.enter("eva", &eva).unwrap_err();
    let session = p.enter("eva", &new).unwrap();
    assert!(!p.log().contains(&new) && !p.list(&chef, "nutzer").contains("argon2"));
    p.change(me, "loeschen", "eva", &[]).unwrap();
    assert_eq!(p.ask("GET", "/api/app", &session, &[]).0, 401);

    refused(p.change(me, "anlegen", "anna", &[("rolle", "leser")]), "gibt es schon");
    refused(p.change(me, "anlegen", "a b", &[("rolle", "leser")]), "ein Name besteht");
    refused(p.change(me, "anlegen", "udo", &[("rolle", "chefs")]), "gibt es nicht");
    refused(p.change(me, "anlegen", "udo", &[]), "mindestens eine Rolle");
    refused(p.change(me, "loeschen", "udo", &[]), "nicht mehr");
    refused(p.change(me, "zaubern", "anna", &[]), "Aktion");
    let log = p.log();
    for line in ["Nutzer 'eva' angelegt, Rollen: leser", "'eva': Rollen jetzt lader, leser, vorher leser", "'eva': neues Passwort", "Nutzer 'eva' gelöscht"] {
        assert!(log.lines().any(|l| l.contains(line) && l.contains(r#""nutzer":"chef""#)), "{line} is missing in\n{log}");
    }
}

#[test]
fn a_session_alone_changes_nothing() {
    let (p, pw) = Platform::start("session", &[("chef", "alles"), ("anna", "lader")], |_| ());
    let (chef, anna) = (p.enter("chef", &pw[0]).unwrap(), p.enter("anna", &pw[1]).unwrap());
    for what in ["zustand", "nutzer", "sicherungen", "staende"] {
        let path = format!("/api/verwaltung/{what}");
        assert_eq!([p.ask("GET", &path, "", &[]).0, p.ask("GET", &path, &anna, &[]).0, p.ask("GET", &path, &chef, &[]).0], [401, 403, 200], "{what}");
    }
    refused(p.change((&anna, &pw[1]), "anlegen", "eva", &[("rolle", "alles")]), "403");
    for _ in 0..5 {
        refused(p.change((&chef, &pw[1]), "anlegen", "eva", &[("rolle", "alles")]), "dein Passwort stimmt nicht");
    }
    // Then even the right one has to wait, so that nobody guesses it here.
    refused(p.change((&chef, &pw[0]), "anlegen", "eva", &[("rolle", "alles")]), "zu viele falsche Versuche");
    assert!(p.log().contains("Falsches Passwort in der Verwaltung, Nutzer 'eva' ist nicht geändert"));
    assert!(!p.list(&chef, "nutzer").contains("eva"));
}

#[test]
fn an_administrator_always_remains() {
    let (p, pw) = Platform::start("last", &[("chef", "alles"), ("anna", "alles")], |_| ());
    let (chef, anna) = (p.enter("chef", &pw[0]).unwrap(), p.enter("anna", &pw[1]).unwrap());
    let (chef, anna) = ((chef.as_str(), pw[0].as_str()), (anna.as_str(), pw[1].as_str()));
    for (action, more) in [("loeschen", &[][..]), ("rollen", &[("rolle", "leser"), ("vorher", "alles")]), ("passwort", &[])] {
        refused(p.change(chef, action, "CHEF", more), "dich selbst");
    }
    // Of two who remove each other at the same time, one stays.
    let both = std::thread::scope(|s| {
        let a = s.spawn(|| p.change(chef, "loeschen", "anna", &[]));
        let b = s.spawn(|| p.change(anna, "loeschen", "chef", &[]));
        [a.join().unwrap().is_ok(), b.join().unwrap().is_ok()]
    });
    assert_ne!(both[0], both[1], "{both:?}");
    let users = app(&["nutzer", p.dir.join("laden").to_str().unwrap()]);
    assert_eq!(users.matches(": alles").count(), 1, "{users}");
}

#[test]
fn nobody_becomes_two_people_to_release_their_own_work() {
    let (p, pw) = Platform::start("release", &[("chef", "alles"), ("tina", "alles"), ("anna", "leser")], |project| {
        app(&["transport", project, "--freigeber", "tina,neu"]);
    });
    let (chef, tina) = (p.enter("chef", &pw[0]).unwrap(), p.enter("tina", &pw[1]).unwrap());
    let (chef, tina) = ((chef.as_str(), pw[0].as_str()), (tina.as_str(), pw[1].as_str()));
    // Not by taking over somebody who may release, nor a name that may and is free.
    refused(p.change(chef, "passwort", "tina", &[]), "Stände freigeben");
    refused(p.change(chef, "anlegen", "Neu", &[("rolle", "leser")]), "Stände freigeben");
    // Nor can who may release get a second name to ship with.
    refused(p.change(tina, "anlegen", "tina2", &[("rolle", "alles")]), "403");
    refused(p.change(tina, "passwort", "anna", &[]), "403");
    refused(p.change(tina, "rollen", "anna", &[("rolle", "alles"), ("vorher", "leser")]), "403");
    assert!(p.list(tina.0, "nutzer").contains(r#""gesperrt":"Du darfst"#));
    assert!(p.list(chef.0, "nutzer").contains(r#""name":"tina","rollen":["alles"],"ich":false,"gibt_frei":true"#));
    // Deleting takes something away and gives nothing. The name stays reserved.
    p.change(chef, "loeschen", "tina", &[]).unwrap();
    refused(p.change(chef, "anlegen", "tina", &[("rolle", "leser")]), "Stände freigeben");
    assert!(p.list(chef.0, "staende").contains("Freigeben dürfen hier: tina, neu"));
    // Settings that cannot be read give nothing free.
    fs::write(p.dir.join("laden/zugang/transport.json"), "{").unwrap();
    refused(p.change(chef, "passwort", "anna", &[]), "beschädigt");
}

#[test]
fn groups_of_the_company_are_shown_and_their_people_change_nobody() {
    let (p, pw) = Platform::start("company", &[("chef", "alles")], |project| {
        let access = PathBuf::from(project).join("zugang");
        fs::write(access.join("anmeldung.yaml"), "art: active-directory\nserver: dc1.firma.test\nbasis: DC=firma,DC=test\nkonto: jssdb@firma.test\ngruppen:\n  Vertrieb: [leser]\n").unwrap();
        fs::write(access.join("personen.yaml"), "{\n  \"bert\": {kennung: \"1\", rollen: [leser]},\n}\n").unwrap();
    });
    let chef = p.enter("chef", &pw[0]).unwrap();
    let users = p.list(&chef, "nutzer");
    assert!(users.contains(r#""firma":{"art":"Active Directory","gruppen":[["Vertrieb",["leser"]]],"personen":[["bert",["leser"]]]}"#), "{users}");
    // The name is taken by somebody of the company.
    refused(p.change((&chef, &pw[0]), "anlegen", "bert", &[("rolle", "leser")]), "Firmenkonto");
}

#[test]
fn backups_and_the_state_are_shown() {
    let (p, pw) = Platform::start("state", &[("chef", "alles")], |_| ());
    let chef = p.enter("chef", &pw[0]).unwrap();
    let mut backups = String::new();
    // Made right after the start.
    for _ in 0..200 {
        backups = p.list(&chef, "sicherungen");
        if !backups.contains(r#""kopien":[]"#) && !backups.contains(r#""zeitpunkte":0"#) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(backups.contains(r#""kopien":[["laden-"#) && backups.contains(r#""reihe":"laden-laufend","zeitpunkte":1"#), "{backups}");
    // Pages of several people ask at the same moment, and everybody gets an answer.
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| for _ in 0..10 {
                let same = p.list(&chef, "sicherungen");
                assert!(same.contains(r#""kopien":[["laden-"#), "{same}");
            });
        }
    });
    let state = p.list(&chef, "zustand");
    assert!(state.contains(r#"["Dateien der Datenbank","#) && state.contains(&format!(r#""version":"{}""#, env!("CARGO_PKG_VERSION"))), "{state}");
    assert!(p.list(&chef, "staende").contains("Kein Transportweg eingerichtet"));
    assert!(state.contains(r#""angemeldet":1"#), "{state}");
}
