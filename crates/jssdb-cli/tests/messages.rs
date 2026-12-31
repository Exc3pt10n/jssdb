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
