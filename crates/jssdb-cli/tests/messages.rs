//! Messages about failed runs, to stand-ins for a mail server and for a webhook.
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

const SALES: &str = "\u{feff}Buchungsdatum;Produkt-Nr;Produktname;Region;Menge;Umsatz (€)
05.01.2027;0010;Schraube;Nord;100;1.250,50
05.01.2027;0020;Mutter;Nord;50;80,00
05.01.2027;0010;Schraube;Süd;10;125,05
07.02.2027;0010;Schraube;Nord;-5;-62,53
07.02.2027;0020;Mutter;Süd;200;320,00
08.02.2027;0020;Mutter;Nord;1;1,60
";

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Project {
    fn new(name: &str) -> Project {
        // Not below the build directory: as administrator the platform refuses folders in those of others.
        let dir = std::env::temp_dir().join(format!("jssdb-messages-{}", std::process::id())).join(name);
        let _ = fs::remove_dir_all(&dir);
        Project(dir)
    }
    fn run(&self, secret: &str, args: &[&str]) -> Result<String, String> {
        let project = self.0.display().to_string();
        let args = args.iter().map(|a| a.replace("PROJEKT", &project));
        let out = Command::new(env!("CARGO_BIN_EXE_jssdb")).arg("app").args(args).env("JSSDB_PASSWORT", secret).stdin(Stdio::null()).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace('\r', "");
        if out.status.success() { Ok(text(out.stdout)) } else { Err(text(out.stderr)) }
    }
    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        self.run("", args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    fn write(&self, file: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(file);
        fs::create_dir_all(&self.0).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A stand-in for a webhook that keeps what it gets.
fn webhook() -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/workflows/geheim", listener.local_addr().unwrap());
    let (to, from) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = std::io::BufReader::new(s.unwrap());
            let (mut line, mut size) = (String::new(), 0);
            while s.read_line(&mut line).unwrap() > 2 {
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = n.trim().parse().unwrap();
                }
                line.clear();
            }
            let mut body = vec![0; size];
            s.read_exact(&mut body).unwrap();
            s.get_mut().write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            to.send(String::from_utf8(body).unwrap()).unwrap();
        }
    });
    (url, from)
}

/// A stand-in for a mail server that takes nothing without encryption and a password.
fn mail_server() -> (String, String, std::sync::mpsc::Receiver<String>) {
    let made = rcgen::generate_simple_self_signed(["localhost".to_string()]).unwrap();
    let key = rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let provider = std::sync::Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider).with_safe_default_protocol_versions().unwrap()
        .with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap();
    let config = std::sync::Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let at = listener.local_addr().unwrap().port();
    let (to, from) = std::sync::mpsc::channel();
    /// Answers until the client asks for encryption (`true`) or is done.
    fn talk(s: impl Read + Write, safe: bool, to: &std::sync::mpsc::Sender<String>) -> bool {
        let mut s = std::io::BufReader::new(s);
        let mut signed_in = false;
        loop {
            let mut line = String::new();
            if s.read_line(&mut line).unwrap_or(0) == 0 {
                return false;
            }
            let word = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
            let answer = match word.as_str() {
                "EHLO" if safe => "250-hier\r\n250 AUTH PLAIN LOGIN",
                "EHLO" => "250-hier\r\n250 STARTTLS",
                "STARTTLS" => {
                    s.get_mut().write_all(b"220 los\r\n").unwrap();
                    return true;
                }
                // \0lader\0streng geheim
                "AUTH" if safe && line.contains("AGxhZGVyAHN0cmVuZyBnZWhlaW0=") => {
                    signed_in = true;
                    "235 gut"
                }
                "MAIL" | "RCPT" if signed_in => "250 gut",
                "DATA" if signed_in => {
                    s.get_mut().write_all(b"354 los\r\n").unwrap();
                    let mut all = String::new();
                    while !all.ends_with("\r\n.\r\n") {
                        s.read_line(&mut all).unwrap();
                    }
                    to.send(all).unwrap();
                    "250 gut"
                }
                "QUIT" => "221 ade",
                _ => "535 so nicht",
            };
            s.get_mut().write_all(format!("{answer}\r\n").as_bytes()).unwrap();
        }
    }
    std::thread::spawn(move || {
        for s in listener.incoming() {
            let mut s = s.unwrap();
            s.write_all(b"220 hier\r\n").unwrap();
            if talk(&mut s, false, &to) {
                let tls = rustls::ServerConnection::new(config.clone()).unwrap();
                talk(rustls::StreamOwned::new(tls, s), true, &to);
            }
        }
    });
    (format!("smtp://lader@localhost:{at}"), made.cert.pem(), from)
}

/// Whoever is set up hears of a failed run once, and once when it works again. Nobody reads values
/// from the data in it, and no secret shows anywhere.
#[test]
fn people_are_told_when_a_run_fails() {
    let wait = std::time::Duration::from_secs(20);
    let f = Project::new("told");
    f.write("../Absatz.csv", SALES);
    f.ok(&["vorschlag", "PROJEKT", "PROJEKT/../Absatz.csv"]);
    let (url, channel) = webhook();
    let (mail, authority, letters) = mail_server();
    f.write("ca.pem", &authority);
    let with = |secret: &str, args: &[&str]| f.run(secret, args);
    with(&url, &["nachricht", "PROJEKT", "team", "teams"]).unwrap();
    let set = with("streng geheim", &["nachricht", "PROJEKT", "it", &mail, "--an", "it@firma.de, chef@firma.de", "--von", "jssdb@firma.de", "--ca", "PROJEKT/ca.pem"]).unwrap();
    assert!(set.contains("Mail an it@firma.de, chef@firma.de, über smtp://lader@localhost") && !set.contains("streng"), "{set}");
    let shown = f.ok(&["nachricht", "PROJEKT"]) + &f.ok(&["protokoll", "PROJEKT"]);
    assert!(shown.contains("team: Teams") && !shown.contains("geheim"), "{shown}");
    f.ok(&["nachricht", "PROJEKT", "it", "--testen"]);
    let trial = letters.recv_timeout(wait).unwrap();
    assert!(trial.contains("From: jssdb@firma.de") && trial.contains("To: it@firma.de, chef@firma.de") && trial.contains("Subject: JSSDB told: Probe") && trial.contains("Auto-Submitted: auto-generated") && trial.contains("charset=utf-8"), "{trial}");

    f.write("daten/absatz.csv", SALES.replace("1,60", "1,6O"));
    f.run("", &["ausfuehren", "PROJEKT"]).unwrap_err();
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let server = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(["app", "starten"]).arg(&f.0).args(["--port", &addr.port().to_string()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let _server = Running(server);
    let ask = |method: &str, path: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nContent-Length: 0\r\n\r\n").unwrap();
        let mut answer = String::new();
        s.read_to_string(&mut answer).unwrap();
        answer
    };
    let card = channel.recv_timeout(wait).unwrap();
    assert!(card.contains("AdaptiveCard") && card.contains("ist fehlgeschlagen, an der Tabelle absatz_roh aus daten/absatz.csv") && !card.contains("1,6O"), "{card}");
    assert!(letters.recv_timeout(wait).unwrap().contains("Subject: JSSDB told: Daten laden nicht wie geplant"));
    // The same again is no news.
    assert!(ask("POST", "/api/ausfuehren").starts_with("HTTP/1.1 400"));
    f.write("daten/absatz.csv", SALES);
    assert!(ask("POST", "/api/ausfuehren").starts_with("HTTP/1.1 200"));
    let card = channel.recv_timeout(wait).unwrap();
    assert!(card.contains("JSSDB told: wieder in Ordnung") && card.contains("gemeldet war"), "{card}");
    letters.recv_timeout(wait).unwrap();
    assert!(channel.try_recv().is_err() && letters.try_recv().is_err());
    let page = ask("GET", "/api/laeufe");
    assert!(page.contains("[\"team\",\"Teams\",\"\"]") && !page.contains("geheim"), "{page}");

    // What cannot work is refused before anything is kept.
    let no = |secret: &str, args: &[&str]| with(secret, args).unwrap_err();
    assert!(no("http://firma.de/geheim", &["nachricht", "PROJEKT", "x", "teams"]).contains("muss mit https:// beginnen"));
    assert!(no("", &["nachricht", "PROJEKT", "x", "smtp://u@firma.de", "--an", "a@b.de", "--von", "a@b.de", "--unverschluesselt"]).contains("mitlesen"));
    assert!(no("", &["nachricht", "PROJEKT", "x", "smtp://firma.de", "--an", "a@b.de"]).contains("--von"));
    assert!(no("", &["nachricht", "PROJEKT", "x", "smtp://firma.de", "--von", "a@b.de"]).contains("--an"));
    f.ok(&["nachricht", "PROJEKT", "it", "--loeschen"]);
    assert_eq!(f.ok(&["nachricht", "PROJEKT"]), "team: Teams\n");
}

/// Start the platform on a free port. Its errors go to `fehler.txt` in the project.
fn start(f: &Project, more: &[&str]) -> (Running, std::net::SocketAddr) {
    let addr = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let args = more.iter().map(|a| a.replace("PROJEKT", &f.0.display().to_string()));
    let server = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(["app", "starten"]).arg(&f.0).args(["--port", &addr.port().to_string()]).args(args)
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(fs::File::create(f.0.join("fehler.txt")).unwrap()).spawn().unwrap();
    (Running(server), addr)
}

/// Ask until the platform is there.
fn get(addr: std::net::SocketAddr, path: &str, header: &str) -> String {
    for _ in 0..400 {
        if let Ok(mut s) = TcpStream::connect(addr) {
            write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{header}\r\n").unwrap();
            let mut answer = String::new();
            s.read_to_string(&mut answer).unwrap();
            return answer;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("the platform did not start");
}

/// Load a table that is too large to be read completely at the start, or to stay in the log.
fn large(f: &Project) {
    let rows: String = (0..200_000u64).map(|i| format!("{i};{}\n", i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40)).collect();
    f.write("daten/werte.csv", format!("Nummer;Wert\n{rows}"));
    f.ok(&["vorschlag", "PROJEKT", "PROJEKT/daten/werte.csv"]);
    f.ok(&["ausfuehren", "PROJEKT"]);
}

/// Change one byte in the middle of the largest or smallest file with a table. Returns how it was.
fn damage(f: &Project, largest: bool) -> (PathBuf, Vec<u8>) {
    let all = fs::read_dir(f.0.join("datenbank")).unwrap().map(|e| e.unwrap().path());
    let mut all: Vec<_> = all.filter(|p| p.extension().is_some_and(|e| e == "dat") && fs::metadata(p).unwrap().len() > 0).collect();
    all.sort_by_key(|p| fs::metadata(p).unwrap().len());
    let path = if largest { all.pop().unwrap() } else { all.swap_remove(0) };
    let good = fs::read(&path).unwrap();
    let mut bad = good.clone();
    bad[good.len() / 2] ^= 1;
    fs::write(&path, bad).unwrap();
    (path, good)
}

/// A failed backup, a damaged table, a disk that is almost full and a certificate that ends soon: each of them is told
/// by mail and in Teams, and again when it is over.
#[test]
fn people_are_told_when_the_platform_itself_is_in_trouble() {
    let wait = std::time::Duration::from_secs(30);
    let f = Project::new("alarm");
    large(&f);
    let (url, channel) = webhook();
    let (mail, authority, letters) = mail_server();
    f.write("ca.pem", &authority);
    f.run(&url, &["nachricht", "PROJEKT", "team", "teams"]).unwrap();
    f.run("streng geheim", &["nachricht", "PROJEKT", "it", &mail, "--an", "it@firma.de", "--von", "jssdb@firma.de", "--ca", "PROJEKT/ca.pem"]).unwrap();

    let certificate = |days: u64| {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut made = rcgen::CertificateParams::new(["localhost".to_string()]).unwrap();
        let day = std::time::Duration::from_secs(24 * 60 * 60);
        made.not_before = (std::time::SystemTime::now() - 300 * day).into();
        made.not_after = (std::time::SystemTime::now() + u32::try_from(days).unwrap() * day).into();
        f.write("zertifikat.pem", made.self_signed(&key).unwrap().pem());
        f.write("schluessel.pem", key.serialize_pem());
    };
    certificate(5);
    // A file where a folder should be, so no backup can be made.
    f.write("../belegt", "");
    let (file, good) = damage(&f, true);
    let encrypted = ["--zertifikat", "PROJEKT/zertifikat.pem", "--schluessel", "PROJEKT/schluessel.pem"];
    let more = |last: &[&'static str]| [&encrypted[..], last].concat();
    let all = ["Die tägliche Sicherung ist fehlgeschlagen", "Die Datenbank ist beschädigt", "sind nur noch", "Das Zertifikat der Seite gilt nur bis"];
    // Until all four were told, perhaps in several messages.
    let until = |from: &std::sync::mpsc::Receiver<String>, what: &dyn Fn(&str) -> bool| {
        let mut told = String::new();
        while !what(&told) {
            told += &from.recv_timeout(wait).unwrap_or_else(|_| panic!("only this was told: {told}"));
        }
        told
    };
    let (server, _) = start(&f, &more(&["--sicherungen", "PROJEKT/../belegt/hier", "--frei-mindestens", "9000000TB"]));
    let told = until(&channel, &|t| all.iter().all(|a| t.contains(a)));
    assert!(told.contains("table 'werte") && !told.contains("wieder in Ordnung"), "{told}");
    // As they travel in a mail, without the parts that are written in another way there.
    until(&letters, &|t| ["gliche Sicherung ist", "Die Datenbank ist besch", "sind nur noch", "Das Zertifikat der Seite gilt"].iter().all(|a| t.replace("=\r\n", "").contains(a)));
    // Whoever was told is written down right after that.
    let kept = || fs::read_to_string(f.0.join("zugang/gemeldet.json")).unwrap_or_default();
    for _ in 0..100 {
        if ["sicherung", "datenbank", "platte", "zertifikat"].iter().all(|k| kept().matches(&format!("\"{k}\":")).count() == 2) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    drop(server);

    // Right after the next start nobody knows yet whether the table is still damaged, and nobody is told that it is not.
    certificate(200);
    let (server, _) = start(&f, &more(&["--sicherungen", "PROJEKT/../belegt/hier", "--frei-mindestens", "1MB"]));
    // What is over, out of any number of messages.
    let over = |told: &str| -> String {
        let of = |card: &str| {
            let rest = card.split_once("Wieder in Ordnung, gemeldet war:")?.1;
            Some(rest.split("Weiterhin offen:").next()?.split("Noch nicht wieder geprüft:").next()?.to_string())
        };
        told.split("\"$schema\"").filter_map(of).collect()
    };
    let told = until(&channel, &|t| ["gilt nur bis", "sind nur noch"].iter().all(|a| over(t).contains(a)));
    std::thread::sleep(std::time::Duration::from_secs(6));
    let told = told + &channel.try_iter().collect::<String>();
    assert!(!over(&told).contains("beschädigt") && !told.contains("JSSDB alarm: wieder in Ordnung"), "{told}");
    drop(server);

    fs::write(file, good).unwrap();
    let (_server, _) = start(&f, &more(&["--sicherungen", "PROJEKT/../gut", "--frei-mindestens", "1MB"]));
    let told = until(&channel, &|t| ["Die Datenbank ist beschädigt", "Die tägliche Sicherung ist"].iter().all(|a| over(t).contains(a)));
    assert!(told.contains("JSSDB alarm: wieder in Ordnung"), "{told}");
}

/// A small table is read at the start, and the platform does not start without it. Somebody is told all the same, once.
#[test]
fn people_are_told_when_the_platform_does_not_start() {
    let f = Project::new("aus");
    large(&f);
    let (url, channel) = webhook();
    f.run(&url, &["nachricht", "PROJEKT", "team", "teams"]).unwrap();
    let (file, good) = damage(&f, false);
    for _ in 0..2 {
        assert!(f.run("", &["starten", "PROJEKT", "--port", "0"]).unwrap_err().contains("damaged database"));
    }
    let told = channel.try_iter().collect::<Vec<_>>();
    assert!(told.len() == 1 && told[0].contains("JSSDB aus: startet nicht"), "{told:?}");
    fs::write(file, good).unwrap();
    let (_server, _) = start(&f, &[]);
    assert!(channel.recv_timeout(std::time::Duration::from_secs(20)).unwrap().contains("JSSDB aus: wieder in Ordnung"));
}

/// Anybody can ask whether the platform is well, but only the company's own programs and people get to know more.
#[test]
fn a_monitor_sees_state_and_numbers() {
    let f = Project::new("messen");
    f.write("../Absatz3.csv", SALES);
    f.ok(&["vorschlag", "PROJEKT", "PROJEKT/../Absatz3.csv"]);
    f.ok(&["ausfuehren", "PROJEKT"]);
    f.ok(&["nutzer", "PROJEKT", "chef", "--rollen", "alles"]);
    assert!(f.ok(&["ueberwachung", "PROJEKT"]).contains("gibt kein Geheimnis"));
    let made = f.ok(&["ueberwachung", "PROJEKT", "--neu"]);
    let secret = made.lines().next().unwrap().strip_prefix("Geheimnis: ").unwrap().to_string();
    let kept = fs::read_to_string(f.0.join("zugang/ueberwachung.txt")).unwrap() + &f.ok(&["protokoll", "PROJEKT"]);
    assert!(secret.len() == 64 && !kept.contains(&secret) && kept.contains("Neues Geheimnis"), "{kept}");

    let (server, addr) = start(&f, &["--frei-mindestens", "9000000TB"]);
    let bearer = |s: &str| format!("Authorization: Bearer {s}\r\n");
    for _ in 0..100 {
        if get(addr, "/health", "").contains("warnung") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let body = |a: String| a.split_once("\r\n\r\n").unwrap().1.to_string();
    let open = get(addr, "/health", "");
    assert!(open.starts_with("HTTP/1.1 200") && body(open.clone()) == "{\"status\":\"warnung\"}\n", "{open}");
    assert_eq!(body(get(addr, "/health/live", "")), "{\"status\":\"ok\"}\n");
    let known = body(get(addr, "/health", &bearer(&secret)));
    assert!(known.contains("\"probleme\":[\"Auf der Platte mit dem Projekt sind nur noch"), "{known}");
    for no in ["", &bearer("falsch"), &bearer(""), "Authorization: Basic eDp5\r\n"] {
        assert!(get(addr, "/metrics", no).starts_with("HTTP/1.1 401"), "{no}");
    }
    let page = get(addr, "/metrics", &bearer(&secret));
    assert!(page.contains("Content-Type: text/plain; version=0.0.4; charset=utf-8\r\n"), "{page}");
    for line in ["jssdb_healthy 0.5", "jssdb_check_ok{check=\"platte\"} 0", "jssdb_trouble{check=\"platte\"} 1", "jssdb_last_run_ok 1", "jssdb_table_rows{table=\"absatz3_roh\"} 6",
        "jssdb_requests_total{status=\"4xx\"} 4", "jssdb_request_duration_seconds_bucket{le=\"+Inf\"} "] {
        assert!(page.contains(line), "{line} is not in {page}");
    }
    // Each line is a comment or a name, perhaps with labels, and a number.
    for line in body(page).lines().filter(|l| !l.starts_with('#')) {
        let (name, number) = line.rsplit_once(' ').unwrap();
        assert!(name.starts_with("jssdb_") && number.parse::<f64>().is_ok(), "{line}");
    }
    // Who looks into the log of the service finds it there, once.
    let log = fs::read_to_string(f.0.join("fehler.txt")).unwrap();
    assert_eq!(log.matches("Platte fast voll: Auf der Platte mit dem Projekt sind nur noch").count(), 1, "{log}");
    // A new secret counts at once, and the old one does not.
    f.ok(&["ueberwachung", "PROJEKT", "--loeschen"]);
    assert!(get(addr, "/metrics", &bearer(&secret)).starts_with("HTTP/1.1 401"));
    drop(server);
    assert!(TcpStream::connect(addr).is_err());
}
