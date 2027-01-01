//! Who came and took data along, whether somebody has changed the protocol, and passing it on to another system.

use jssdb_persist::Store;
use jssdb_platform::{Options, Project};
use rustls::pki_types::PrivateKeyDer;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Folder(PathBuf);

impl Folder {
    fn write(&self, file: &str, text: &str) {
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
    /// Let the platform run. It ends with the test.
    fn serve(&self) -> SocketAddr {
        let root = self.0.join("p");
        let (store, project) = (Store::open(root.join("datenbank")).unwrap(), Project::read(&root).unwrap().0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
        addr
    }
    fn password(&self, name: &str, role: &str) -> String {
        let out = self.ok(&["nutzer", "@p", name, "--rollen", role]);
        out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().into()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A project with one report, which the role `nord` sees in part, and not the other.
fn project(name: &str) -> Folder {
    let dir = std::env::temp_dir().join(format!("jssdb-log-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let f = Folder(dir);
    f.write("p/daten/a.csv", "region,menge\nNord,1\nWest,10\n");
    f.write("p/merkmale/region.yaml", "merkmal: region\ntyp: text\n");
    f.write("p/tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {region: text, menge: ganzzahl}\n");
    f.write("p/tabellen/a.yaml", "tabelle: a\nart: bestand\nschluessel: [region]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/a.sql\n");
    f.write("p/umrechnungen/a.sql", "SELECT region, menge FROM a_roh");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [a]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [region]\nkennzahlen: [menge]\n");
    f.write("p/berichte/geheim.yaml", "bericht: geheim\nsicht: s\nzeilen: [region]\nkennzahlen: [menge]\n");
    f.write("p/rollen/nord.yaml", "rolle: nord\nberichte: [summe]\nwerte: {region: [Nord]}\n");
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

fn sign_in(addr: SocketAddr, name: &str, password: &str) -> Option<String> {
    let answer = request(addr, "POST", "/api/anmelden", "", &format!("name={name}&passwort={password}")).1;
    answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: jssdb")).map(|c| format!("jssdb{}", c.split(';').next().unwrap()))
}

#[test]
fn who_comes_and_takes_data_along_is_written_down() {
    let f = project("visits");
    let (eva, chief) = (f.password("eva", "nord"), f.password("chef", "alles"));
    let addr = f.serve();
    let (cookie, all) = (sign_in(addr, "eva", &eva).unwrap(), sign_in(addr, "chef", &chief).unwrap());
    assert!(sign_in(addr, "eva", "falsch").is_none() && sign_in(addr, "geheimes-passwort", "x").is_none());
    assert_eq!(request(addr, "GET", "/api/export?name=summe&format=csv&filter=region&wert=Nord", &cookie, "").0, "200");
    for path in ["/api/export?name=geheim&format=csv", "/api/bericht?name=geheim", "/api/aussortiert.xlsx?tabelle=a", "/api/protokoll?art=zugriff"] {
        assert_eq!(request(addr, "GET", path, &cookie, "").0, "403", "{path}");
    }
    assert_eq!(request(addr, "GET", "/api/bericht?name=summe", &cookie, "").0, "200");
    assert_eq!(request(addr, "POST", "/api/abmelden", &cookie, "").0, "200");
    let text = f.ok(&["protokoll", "@p", "--zugriffe"]);
    for part in ["eva: angemeldet, von 127.0.0.1", "chef: angemeldet", "eva: Anmeldung abgelehnt, von 127.0.0.1", "-: Anmeldung mit einem unbekannten Namen abgelehnt", "eva: Bericht summe gespeichert als csv\n    filter: region\n    wert: Nord",
        "eva: abgelehnt: GET /api/export: ", "eva: abgelehnt: GET /api/bericht: ", "eva: abgelehnt: GET /api/aussortiert.xlsx: ", "eva: abgemeldet"] {
        assert!(text.contains(part), "{part} is missing in {text}");
    }
    // Who mistakes one field for the other must not find their password in a file.
    assert!(!text.contains("geheimes-passwort") && !text.contains("falsch"), "{text}");
    let shown = |kind: &str| request(addr, "GET", &format!("/api/protokoll?art={kind}"), &all, "").1;
    assert!(shown("zugriff").contains("summe gespeichert als csv") && !shown("alle").contains("summe gespeichert als csv"));
    // Nothing goes out without its line. Signing in does, or nobody could help.
    fs::remove_file(f.0.join("p/zugang/zugriffe.jsonl")).unwrap();
    fs::create_dir(f.0.join("p/zugang/zugriffe.jsonl")).unwrap();
    let cookie = sign_in(addr, "eva", &eva).unwrap();
    let (status, answer) = request(addr, "GET", "/api/export?name=summe&format=csv", &cookie, "");
    assert!(status == "500" && answer.contains("ohne das geht kein Export") && !answer.contains("Nord"), "{answer}");
}

#[test]
fn old_visits_go() {
    let f = project("stay");
    f.write("p/zugang/zugriffe.jsonl", "{\"zeit\":1000000,\"nutzer\":\"eva\",\"art\":\"zugriff\",\"text\":\"alt\"}\n");
    let eva = f.password("eva", "nord");
    let addr = f.serve();
    // Lines without a seal get one first.
    sign_in(addr, "eva", &eva).unwrap();
    sign_in(addr, "eva", &eva).unwrap();
    assert!(f.ok(&["protokoll", "@p", "--behalten", "30"]).contains("Gelöschte ältere Zeilen: "));
    let text = f.ok(&["protokoll", "@p", "--zugriffe"]);
    assert!(!text.contains("eva: alt") && text.matches("eva: angemeldet").count() == 2, "{text}");
    assert!(f.ok(&["protokoll", "@p", "--pruefen"]).contains("In sich passt alles zusammen"));
    f.app(&["protokoll", "@p", "--behalten", "0"]).unwrap_err();
}

/// Takes syslog over TLS and keeps the messages. While `open` is false it lets nobody in.
struct Collector {
    addr: SocketAddr,
    authority: String,
    got: Arc<Mutex<Vec<String>>>,
    open: Arc<Mutex<bool>>,
}

fn collector() -> Collector {
    let made = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let authority = made.cert.pem();
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = Arc::new(rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap()
        .with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let c = Collector { addr: listener.local_addr().unwrap(), authority, got: Arc::default(), open: Arc::new(Mutex::new(true)) };
    let (got, open) = (c.got.clone(), c.open.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if !*open.lock().unwrap() {
                continue;
            }
            let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), stream.unwrap());
            let mut all = Vec::new();
            // Whoever does not end in order has not delivered.
            if s.read_to_end(&mut all).is_err() {
                continue;
            }
            let (mut rest, mut got) = (&all[..], got.lock().unwrap());
            while let Some(i) = rest.iter().position(|b| *b == b' ') {
                let n: usize = std::str::from_utf8(&rest[..i]).unwrap().parse().unwrap();
                got.push(String::from_utf8(rest[i + 1..i + 1 + n].to_vec()).unwrap());
                rest = &rest[i + 1 + n..];
            }
        }
    });
    c
}

impl Collector {
    fn wait(&self, part: &str) {
        let begin = Instant::now();
        while !self.got.lock().unwrap().iter().any(|m| m.contains(part)) {
            assert!(begin.elapsed() < Duration::from_secs(90), "{part} did not arrive: {:#?}", self.got.lock().unwrap());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn another_system_gets_the_protocol_and_shows_what_was_changed_here() {
    let f = project("forward");
    let c = collector();
    f.write("ca.pem", &c.authority);
    let to = format!("syslog+tls://localhost:{}", c.addr.port());
    // Wrong addresses, one without encryption, and a certificate that nobody has confirmed.
    for wrong in [&["--weitergeben", "ftp://a"][..], &["--weitergeben", "syslog+tcp://localhost:1"], &["--weitergeben", &to], &["--testen"]] {
        f.app(&[&["protokoll", "@p"], wrong].concat()).unwrap_err();
    }
    f.ok(&["protokoll", "@p", "--weitergeben", &to, "--ca", "@ca.pem"]);
    f.ok(&["protokoll", "@p", "--testen"]);
    assert_eq!(c.got.lock().unwrap().iter().filter(|m| m.contains("Probe")).count(), 2);
    let eva = f.password("eva", "nord");
    let addr = f.serve();
    // What was there before, too, and the runs, which are in a table.
    for part in ["Weitergabe des Protokolls an syslog+tls", "Nutzer 'eva' angelegt", "Lauf (Befehl)"] {
        c.wait(part);
    }
    let first = c.got.lock().unwrap().iter().find(|m| m.contains("'eva' angelegt")).unwrap().clone();
    assert!(first.starts_with("<110>1 20") && first.contains(" jssdb - rechte - \u{feff}{"), "{first}");
    *c.open.lock().unwrap() = false;
    sign_in(addr, "eva", &eva).unwrap();
    sign_in(addr, "eva", "falsch");
    std::thread::sleep(Duration::from_secs(6));
    assert!(!c.got.lock().unwrap().iter().any(|m| m.contains("angemeldet")));
    *c.open.lock().unwrap() = true;
    c.wait("eva\",\"projekt\":\"p\",\"quelle\":\"zugriffe\"");
    c.wait("Anmeldung abgelehnt");
    let got = c.got.lock().unwrap().clone();
    assert_eq!(got.iter().filter(|m| m.contains("'eva' angelegt")).count(), 1);
    f.write("dort.log", &got.join("\n"));
    let good = f.ok(&["protokoll", "@p", "--pruefen", "@dort.log"]);
    assert!(good.contains("Alles passt zusammen") && good.contains("verglichen mit 2 Zeilen des anderen Systems"), "{good}");

    // Changing a line, leaving one out and cutting off the end.
    let (path, whole) = ("p/zugang/protokoll.jsonl", f.read("p/zugang/protokoll.jsonl"));
    let check = |text: &str| {
        f.write(path, text);
        (f.app(&["protokoll", "@p", "--pruefen"]), f.app(&["protokoll", "@p", "--pruefen", "@dort.log"]))
    };
    let (alone, with) = check(&whole.replace("'eva' angelegt", "'max' angelegt"));
    assert!(alone.unwrap_err().contains("FALSCH: Nummer") && with.is_err());
    let lines: Vec<&str> = whole.lines().collect();
    assert!(check(&format!("{}\n", [&lines[..1], &lines[2..]].concat().join("\n"))).0.is_err());
    let (alone, with) = check(&format!("{}\n", lines[..lines.len() - 1].join("\n")));
    assert!(alone.is_ok());
    assert!(with.unwrap_err().contains("gibt es dort, aber hier nicht"));
    // Blacked out by hand: the seal cannot tell, but the other system has what was there.
    let black = |to: &str| {
        let changed = lines.iter().map(|l| {
            let mut v: serde_json::Value = serde_json::from_str(l).unwrap();
            if v["text"].as_str().unwrap().contains("'eva' angelegt") {
                v["text"] = v["text"].as_str().unwrap().replace("'eva' angelegt", to).into();
                v["geschwaerzt"] = 1.into();
                v.as_object_mut().unwrap().remove("salz");
            }
            format!("{v}\n")
        });
        check(&changed.collect::<String>()).1
    };
    assert!(black("'max' angelegt").unwrap_err().contains("mehr anders als der Name"));
    let named = black("'gelöscht 1' angelegt").unwrap();
    assert!(named.contains("hier geschwärzt, dort nicht: 1 Zeilen, Nummer") && !named.contains("Alles passt zusammen"), "{named}");
    // Somebody who writes everything anew, with seals that fit.
    let bare: String = lines.iter().map(|l| {
        let mut v: serde_json::Value = serde_json::from_str(l).unwrap();
        ["nr", "salz", "siegel", "kette"].iter().for_each(|n| drop(v.as_object_mut().unwrap().remove(*n)));
        v["text"] = v["text"].as_str().unwrap().replace("'eva' angelegt", "'max' angelegt").into();
        format!("{v}\n")
    }).collect();
    f.write(path, &bare);
    f.password("neu", "nord");
    assert!(f.ok(&["protokoll", "@p", "--pruefen"]).contains("In sich passt alles zusammen"));
    assert!(f.app(&["protokoll", "@p", "--pruefen", "@dort.log"]).unwrap_err().contains("ist dort eine andere Zeile als hier"));
    f.write(path, &whole);

    f.ok(&["protokoll", "@p", "--loeschen"]);
    assert!(!f.0.join("p/zugang/weitergabe.json").exists());
    // No backup knows the other system. The same as a file, which checks just as well.
    f.write("nichts.log", "nur Text\n");
    f.app(&["protokoll", "@p", "--pruefen", "@nichts.log"]).unwrap_err();
}
