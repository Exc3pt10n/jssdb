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
        let options = Options { backups: Some(dir.join("sicherungen")), updates: Some(dir.join("update")), ..Options::default() };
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

    /// Change something else. Returns what the page shows, or the message.
    fn set(&self, page: &str, (cookie, own): (&str, &str), values: &[(&str, &str)]) -> Result<String, String> {
        let (status, answer) = self.ask("POST", &format!("/api/verwaltung/{page}"), cookie, &[values, &[("passwort", own)]].concat());
        if status == 200 { Ok(answer) } else { Err(answer) }
    }

    /// What somebody has to send along to change what is there now.
    fn seen(&self, page: &str, cookie: &str) -> String {
        self.list(cookie, page).split_once(r#""gesehen":""#).unwrap().1.split('"').next().unwrap().into()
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
    assert!(p.list(chef.0, "rechte?name=tina").contains(r#""aber":"Nutzer verwalten geht hier aber nicht"#));
    assert!(p.list(chef.0, "rechte?name=chef").contains(r#""aber":null"#));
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
        fs::write(access.join("personen.yaml"), "{\n  \"bert\": {kennung: \"1\", rollen: [leser]},\n  \"cora\": {kennung: \"2\", rollen: [alles]},\n}\n").unwrap();
    });
    let chef = p.enter("chef", &pw[0]).unwrap();
    let users = p.list(&chef, "nutzer");
    assert!(users.contains(r#""firma":{"art":"Active Directory","gruppen":[["Vertrieb",["leser"]]],"personen":[["bert",["leser"]],["cora",["alles"]]]}"#), "{users}");
    let bert = p.list(&chef, "rechte?name=bert");
    assert!(bert.contains(r#""firma":true,"rollen":[{"name":"leser","fehlt":false,"gruppen":["Vertrieb"],"zeilen":["ort: Bonn"],"verborgen":null}]"#), "{bert}");
    assert!(p.list(&chef, "rechte?name=cora").contains(r#""aber":"Auch Modelle ausliefern erlaubt die Rolle. Mit dem Firmenkonto ändert"#));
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

/// Another computer that answers everybody who brings `secret`, and remembers what it was asked.
struct Other(String, std::sync::Arc<std::sync::Mutex<String>>);

impl Other {
    fn new(secret: &'static str) -> Other {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (address, heard) = (format!("http://{}", listener.local_addr().unwrap()), std::sync::Arc::<std::sync::Mutex<String>>::default());
        let all = heard.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let mut s = std::io::BufReader::new(s.unwrap());
                let (mut head, mut length) = (String::new(), 0);
                while std::io::BufRead::read_line(&mut s, &mut head).unwrap() > 2 {
                    length = head.lines().last().and_then(|l| l.to_lowercase().strip_prefix("content-length: ")?.trim().parse().ok()).unwrap_or(length);
                }
                let mut body = vec![0; length];
                s.read_exact(&mut body).unwrap();
                let status = if head.contains(secret) { "200 OK" } else { "401 Unauthorized" };
                all.lock().unwrap().push_str(&(head + &String::from_utf8(body).unwrap()));
                let _ = write!(s.get_mut(), "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]");
            }
        });
        Other(address, heard)
    }

    fn heard(&self) -> String {
        self.1.lock().unwrap().clone()
    }

    /// Some messages are sent after the answer.
    fn hears(&self, text: &str) {
        for _ in 0..200 {
            if self.heard().contains(text) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        panic!("{text} is missing in {}", self.heard());
    }
}

#[test]
fn a_source_is_set_up_without_showing_its_secret_to_anybody() {
    let (p, pw) = Platform::start("sources", &[("chef", "alles"), ("anna", "lader")], |_| ());
    let (chef, anna) = (p.enter("chef", &pw[0]).unwrap(), p.enter("anna", &pw[1]).unwrap());
    let me = (chef.as_str(), pw[0].as_str());
    let (shop, thief) = (Other::new("geheim-eins"), Other::new(""));
    let (address, elsewhere) = (format!("rest:{}/api", shop.0), format!("rest:{}/api", thief.0));
    let new = |secret: &'static str| [("aktion", "einrichten"), ("name", "shop"), ("adresse", address.as_str()), ("gesehen", ""), ("geheimnis", secret)];

    // Without the right password nobody is even asked.
    refused(p.set("quellen", (&chef, "falsch"), &new("geheim-eins")), "dein Passwort stimmt nicht");
    refused(p.set("quellen", (&anna, &pw[1]), &new("geheim-eins")), "403");
    assert_eq!(shop.heard(), "");
    let e = p.set("quellen", me, &new("geheim-null")).unwrap_err();
    assert!(e.contains("Gespeichert ist nichts") && !e.contains("geheim-null"), "{e}");
    assert!(p.list(&chef, "quellen").contains(r#""quellen":[]"#));
    p.set("quellen", me, &new("geheim-eins")).unwrap();
    refused(p.set("quellen", me, &new("geheim-eins")), "gibt es schon");

    let seen = p.seen("quellen", &chef);
    let other = [("aktion", "einrichten"), ("name", "shop"), ("adresse", elsewhere.as_str()), ("gesehen", seen.as_str())];
    p.set("quellen", me, &[("aktion", "testen"), ("name", "shop"), ("gesehen", &seen)]).unwrap();
    refused(p.set("quellen", me, &[("aktion", "passwort"), ("name", "shop"), ("gesehen", &seen), ("geheimnis", "geheim-zwei")]), "Gespeichert ist nichts");
    refused(p.set("quellen", me, &[("aktion", "passwort"), ("name", "shop"), ("gesehen", &seen)]), "fehlt");
    p.set("quellen", me, &[("aktion", "passwort"), ("name", "shop"), ("gesehen", &seen), ("geheimnis", "geheim-eins und mehr")]).unwrap();
    // To a new address only goes what was typed for it.
    p.set("quellen", me, &other).unwrap();
    assert!(thief.heard().contains("GET /api") && !thief.heard().contains("geheim"), "{}", thief.heard());
    assert!(!fs::read_to_string(p.dir.join("laden/zugang/quellen.yaml")).unwrap().contains("geheim"));
    for action in ["testen", "passwort", "einrichten", "loeschen"] {
        refused(p.set("quellen", me, &[("aktion", action), ("name", "shop"), ("adresse", &address), ("gesehen", &seen), ("geheimnis", "x")]), "inzwischen jemand");
    }
    p.set("quellen", me, &[("aktion", "loeschen"), ("name", "shop"), ("gesehen", &p.seen("quellen", &chef))]).unwrap();

    let (list, log) = (p.list(&chef, "quellen"), p.log());
    assert!(list.contains(r#""quellen":[]"#) && !log.contains("geheim"), "{log}");
    for line in ["Quelle 'shop' eingerichtet: rest:", "Neues Passwort für die Quelle 'shop'", "Quelle 'shop' geändert: ", "Quelle 'shop' gelöscht", "Quelle 'shop' ist nicht geändert"] {
        assert!(log.lines().any(|l| l.contains(line) && l.contains(r#""nutzer":"chef""#)), "{line} is missing in\n{log}");
    }
}

#[test]
fn some_sources_are_only_for_the_server() {
    let (p, pw) = Platform::start("only", &[("chef", "alles")], |project| {
        let access = PathBuf::from(project).join("zugang");
        fs::write(access.join("quellen.yaml"), "{\n  \"erp\": {adresse: \"odbc:Driver={gibtesnicht};UID=u\", passwort: \"geheim-odbc\"},\n}\n").unwrap();
    });
    let chef = p.enter("chef", &pw[0]).unwrap();
    let me = (chef.as_str(), pw[0].as_str());
    let new = |address: &str, more: &[(&str, &str)]| p.set("quellen", me, &[&[("aktion", "einrichten"), ("name", "neu"), ("adresse", address), ("gesehen", "")], more].concat());
    // A driver is a library, which would run as the platform.
    for address in ["odbc:Driver={/tmp/x.so}", " ODBC:Driver={/tmp/x.so}"] {
        refused(new(address, &[]), "nur auf dem Server");
    }
    refused(new("rest:http://169.254.169.254/latest/meta-data", &[("offen", "ja")]), "nur auf dem Server");
    refused(new("rest:http://firma.test/x", &[]), "Ohne Verschlüsselung");
    refused(new("postgresql://u:geheim@h/d", &[]), "in sein eigenes Feld");
    refused(new("rest:https://h/x", &[("offen", "ja"), ("zertifikat", "x")]), "widersprechen");
    let list = p.list(&chef, "quellen");
    assert!(list.contains(r#""nur_server":true"#) && !list.contains("geheim-odbc"), "{list}");
    let seen = p.seen("quellen", &chef);
    refused(p.set("quellen", me, &[("aktion", "einrichten"), ("name", "erp"), ("adresse", "odbc:Driver={/tmp/x.so}"), ("gesehen", &seen)]), "nur auf dem Server");
    // A password cannot bring another driver along; here it fails because there is none.
    let e = p.set("quellen", me, &[("aktion", "passwort"), ("name", "erp"), ("gesehen", &seen), ("geheimnis", "x};Driver={/tmp/x.so")]).unwrap_err();
    assert!(e.contains("Gespeichert ist nichts"), "{e}");
    assert!(fs::read_to_string(p.dir.join("laden/zugang/quellen.yaml")).unwrap().contains("geheim-odbc"));
}

#[test]
fn whoever_was_told_until_now_hears_that_it_ends() {
    let (p, pw) = Platform::start("messages", &[("chef", "alles")], |_| ());
    let chef = p.enter("chef", &pw[0]).unwrap();
    let me = (chef.as_str(), pw[0].as_str());
    let (first, second) = (Other::new("/kanal"), Other::new("/kanal"));
    let (one, two) = (format!("{}/kanal/geheim-a", first.0), format!("{}/kanal/geheim-b", second.0));
    let teams = |url: &str, seen: &str, own: &str| p.set("nachrichten", (&chef, own), &[("aktion", "einrichten"), ("art", "teams"), ("name", "it"), ("geheimnis", url), ("gesehen", seen)]);
    refused(teams(&one, "", "falsch"), "dein Passwort");
    let e = teams(&format!("{}/geheim-c", first.0), "", &pw[0]).unwrap_err();
    assert!(e.contains("Gespeichert ist nichts") && !e.contains("geheim-c"), "{e}");
    teams(&one, "", &pw[0]).unwrap();
    first.hears("Probe");
    teams(&two, &p.seen("nachrichten", &chef), &pw[0]).unwrap();
    first.hears("Nachrichten geändert");
    p.set("nachrichten", me, &[("aktion", "testen"), ("name", "it"), ("gesehen", "teams")]).unwrap();
    let list = p.list(&chef, "nachrichten");
    assert!(list.contains(r#""gezeigt":"Teams""#) && !list.contains("geheim"), "{list}");
    p.set("nachrichten", me, &[("aktion", "loeschen"), ("name", "it"), ("gesehen", "teams")]).unwrap();
    second.hears("Nachrichten abgestellt");
    assert!(p.list(&chef, "nachrichten").contains(r#""wege":[]"#) && !p.log().contains("geheim"));

    let mail = |more: &[(&str, &str)]| p.set("nachrichten", me, &[&[("aktion", "einrichten"), ("name", "post"), ("gesehen", ""), ("von", "a@b.de")], more].concat());
    refused(mail(&[("adresse", "smtp://h"), ("an", " , ")]), "an wen die Mail geht");
    refused(mail(&[("adresse", "smtp://u@h"), ("an", "c@d.de")]), "ein Passwort gehört dazu");
    refused(mail(&[("adresse", "smtp://u@h"), ("an", "c@d.de"), ("offen", "ja"), ("geheimnis", "x")]), "mitlesen");
}

#[test]
fn an_update_can_only_be_asked_for() {
    let (p, pw) = Platform::start("update", &[("chef", "alles"), ("anna", "lader")], |_| ());
    let (chef, anna) = (p.enter("chef", &pw[0]).unwrap(), p.enter("anna", &pw[1]).unwrap());
    let me = (chef.as_str(), pw[0].as_str());
    let folder = p.dir.join("update");
    let note = folder.join("anfrage/neu");
    fs::create_dir_all(folder.join("anfrage")).unwrap();
    refused(p.set("update", me, &[]), "update-im-browser an");
    fs::write(folder.join("erlaubt"), "").unwrap();
    refused(p.set("update", (&chef, "falsch"), &[]), "dein Passwort stimmt nicht");
    refused(p.set("update", (&anna, &pw[1]), &[]), "403");
    assert!(!note.exists() && p.list(&chef, "zustand").contains(r#""update":{"erlaubt":true,"zustand":null"#));
    p.set("update", me, &[]).unwrap();
    assert!(note.exists() && p.list(&chef, "zustand").contains(r#""zustand":"angefordert""#));
    refused(p.set("update", me, &[]), "läuft schon");
    assert!(p.log().contains("Update des Programms angefordert"));
}

/// More subjects, figures, plannings and roles for the one of `start`.
fn with_many_roles(project: &str) {
    for (file, text) in [
        ("daten/a.csv", "ort,betrag,kosten\nBonn,5,1\nKiel,7,2\n"),
        ("daten/z.csv", "nutzer,ort\nudo,Kiel\n"),
        ("daten/l.csv", "lager,menge\nL1,3\n"),
        ("merkmale/nutzer.yaml", "merkmal: nutzer\ntyp: text\n"),
        ("merkmale/lager.yaml", "merkmal: lager\ntyp: text\n"),
        ("hierarchien/gebiet.yaml", "hierarchie: gebiet\nmerkmal: ort\nbaum:\n  Rhein: [Bonn]\n  Meer: [Kiel]\n"),
        ("tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {ort: text, betrag: ganzzahl, kosten: ganzzahl}\n"),
        ("tabellen/a.yaml", "tabelle: a\nart: bewegungen\nmerkmale: [ort]\nkennzahlen: {betrag: ganzzahl, kosten: ganzzahl}\naus: a.sql\n"),
        ("tabellen/z_roh.yaml", "tabelle: z_roh\nart: rohdaten\ndatei: daten/z.csv\nfelder: {nutzer: text, ort: text}\n"),
        ("tabellen/zustaendig.yaml", "tabelle: zustaendig\nart: bewegungen\nmerkmale: [nutzer, ort]\nkennzahlen: {anzahl: ganzzahl}\naus: z.sql\n"),
        ("tabellen/l_roh.yaml", "tabelle: l_roh\nart: rohdaten\ndatei: daten/l.csv\nfelder: {lager: text, menge: ganzzahl}\n"),
        ("tabellen/l.yaml", "tabelle: l\nart: bewegungen\nmerkmale: [lager]\nkennzahlen: {menge: ganzzahl}\naus: l.sql\n"),
        ("a.sql", "SELECT ort, betrag, kosten FROM a_roh\n"),
        ("z.sql", "SELECT nutzer, ort, 1 AS anzahl FROM z_roh\n"),
        ("l.sql", "SELECT lager, menge FROM l_roh\n"),
        ("sichten/lagerbestand.yaml", "sicht: lagerbestand\nvereint: [l]\n"),
        ("berichte/gewinn.yaml", "bericht: gewinn\nsicht: s\nzeilen: [ort]\nkennzahlen: [betrag, kosten]\nberechnet:\n  rest: {formel: betrag - kosten, bezeichnung: Rest}\n"),
        ("berichte/nur_kosten.yaml", "bericht: nur_kosten\nsicht: s\nzeilen: [ort]\nkennzahlen: [kosten]\n"),
        ("berichte/lager_bericht.yaml", "bericht: lager_bericht\nsicht: lagerbestand\nzeilen: [lager]\nkennzahlen: [menge]\n"),
        ("uebersichten/start.yaml", "uebersicht: start\nkacheln: [b, nur_kosten]\n"),
        ("planungen/p.yaml", "planung: p\nbasis: s\nmerkmale: [ort]\nkennzahl: betrag\nversionen: [plan]\nfreigabe: vier_augen\n"),
        ("planungen/pk.yaml", "planung: pk\nbasis: s\nmerkmale: [ort]\nkennzahl: kosten\nversionen: [plan]\n"),
        ("planungen/alt.yaml", "planung: alt\nbasis: s\nmerkmale: [ort]\nkennzahl: betrag\nversionen: [plan]\naktiv: nein\n"),
        ("rollen/bonn.yaml", "rolle: bonn\nberichte: alle\nplanungen: alle\nverborgen: [kosten]\nwerte: {ort: [Bonn]}\nfreigeben: ja\n"),
        ("rollen/kiel.yaml", "rolle: kiel\nberichte: [nur_kosten]\nwerte: {ort: [Kiel]}\n"),
        ("rollen/sicht.yaml", "rolle: sicht\nberichte: [gewinn]\nansehen: [p]\nsperren: ja\n"),
        ("rollen/meer.yaml", "rolle: meer\nberichte: [gewinn]\nwerte: {gebiet: [Meer]}\n"),
        ("rollen/je_ort.yaml", "rolle: je_ort\nberichte: [b]\nhochladen: [a_roh]\nwerte: {ort: {aus: zustaendig}}\n"),
    ] {
        let path = PathBuf::from(project).join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    app(&["ausfuehren", project]);
}

/// The JSON behind the head of an answer.
fn json(answer: &str) -> serde_json::Value {
    serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap()
}

#[test]
fn what_somebody_may_is_explained_as_it_holds() {
    let people = [("chef", "alles"), ("anna", "bonn"), ("eva", "bonn,sicht"), ("mia", "bonn,meer"), ("udo", "je_ort"), ("uwe", "je_ort,lader"), ("ida", "bonn,kiel")];
    let (p, pw) = Platform::start("rights", &people.map(|(n, _)| (n, "alles")), |project| {
        with_many_roles(project);
        for (name, roles) in &people[1..] {
            app(&["nutzer", project, name, "--rollen", roles]);
        }
    });
    let chef = p.enter("chef", &pw[0]).unwrap();
    let rights = |name: &str| json(&p.list(&chef, &format!("rechte?name={name}")));
    let names = |v: &serde_json::Value| v.as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();

    // Whatever it says of reports, plannings and rows is what the people get themselves.
    for ((name, _), password) in people.iter().zip(&pw).skip(1) {
        let (said, own) = (rights(name), p.enter(name, password).unwrap());
        let sees = json(&p.ask("GET", "/api/app", &own, &[]).1);
        let reports: Vec<String> = sees["berichte"].as_array().unwrap().iter().map(|r| r[0].as_str().unwrap().into()).collect();
        assert_eq!(names(&said["berichte"]), reports, "{name}");
        assert_eq!(names(&said["planungen"]), names(&sees["planungen"]), "{name}");
        for (said, sees) in said["planungen"].as_array().unwrap().iter().zip(sees["planungen"].as_array().unwrap()) {
            let change = &said["aendern"]["zeilen"];
            assert_eq!((change != "keine", change == "alle"), (sees["aendern"] == true, sees["uebernehmen"] == true), "{name}: {said}");
        }
        for r in said["berichte"].as_array().unwrap().iter().filter(|r| r["name"] != "lager_bericht") {
            let answer = p.ask("GET", &format!("/api/bericht?name={}", r["name"].as_str().unwrap()), &own, &[]).1;
            let towns = [answer.contains("Bonn"), answer.contains("Kiel")];
            let want = match r["sehen"]["zeilen"].as_str().unwrap() { "alle" => 2, "teil" => 1, _ => 0 };
            // `mia` sees each town through another role.
            let want = if *name == "mia" && r["name"] == "gewinn" { 2 } else { want };
            assert_eq!(towns.iter().filter(|t| **t).count(), want, "{name}: {r}\n{answer}");
            assert_eq!(answer.contains(r#""kosten""#), r["name"] != "b" && r["verborgen"].as_array().unwrap().is_empty(), "{name}: {r}\n{answer}");
        }
        assert_eq!(p.ask("GET", "/api/laeufe", &own, &[]).0 == 200, said["sonst"][0][1] == true, "{name}");
        let uploads = json(&p.ask("GET", "/api/lieferungen", &own, &[]).1);
        assert_eq!(!uploads["tabellen"].as_array().unwrap().is_empty(), said["sonst"][1][1] == true, "{name}");
    }

    let has = |name: &str, all: &[&str]| {
        let said = rights(name).to_string();
        for text in all {
            assert!(said.contains(text), "{name}: {text} is missing in\n{said}");
        }
    };
    has("chef", &[r#""alles":true"#, r#""aber":null"#, r#""abgeschaltet":["alt"]"#]);
    has("anna", &[
        "ort: Bonn",
        "kosten: verborgen durch die Rolle bonn",
        "Rest: wird aus Verborgenem berechnet. Das verbirgt die Rolle bonn",
        r#"["Bericht","nur_kosten","nur_kosten","Alle Kennzahlen darin sind verborgen. kosten: verborgen durch die Rolle bonn"]"#,
        r#"["Bericht","lager_bericht","lager_bericht","Die Rolle bonn ist auf Werte von ort begrenzt. Die gibt es hier nicht, deshalb lässt sie das aus"]"#,
        r#"["Planung","pk","pk","Ihre Kennzahl kosten ist verborgen, durch die Rolle bonn"]"#,
        r#"["Planung","alt","alt","Sie ist im Modell abgeschaltet, für alle"]"#,
        "nicht freigeben: Das erlaubt zwar die Rolle bonn",
        r#"["start","start","1","2"]"#,
    ]);
    // With a role that sees all of it, the right of the other one begins to count.
    has("eva", &[r#""sehen":{"durch":["bonn","sicht"],"zeilen":"alle"}"#, r#""aendern":{"durch":["bonn"],"zeilen":"teil"}"#, r#""freigeben, durch die Rolle bonn""#, r#""sperren, durch die Rolle sicht""#]);
    has("mia", &["gebiet: Meer (1 Wert)", "kosten: verborgen durch die Rolle bonn. Woanders ist sie erlaubt (meer), aber nicht für alle diese Zeilen"]);
    has("udo", &["ort: Kiel, aus 'zustaendig'", "Für a_roh (durch die Rolle je_ort)"]);
    has("uwe", &["ort: nichts, weil in 'zustaendig' heute nichts für 'uwe' steht", r#""durch":["je_ort","lader"],"zeilen":"alle""#, "auch Werte stehen"]);

    // The other role hides nothing, and the page must not blame it.
    has("ida", &[r#""Alle Kennzahlen darin sind verborgen. kosten: verborgen durch die Rolle bonn. Woanders ist sie erlaubt (kiel), aber nicht für alle diese Zeilen""#]);

    // Nobody else learns it, and there is nothing about strangers.
    let anna = p.enter("anna", &pw[1]).unwrap();
    assert_eq!(p.ask("GET", "/api/verwaltung/rechte?name=anna", &anna, &[]).0, 403);
    assert!(p.ask("GET", "/api/verwaltung/rechte?name=niemand", &chef, &[]).1.contains("gibt es nicht"));
}
