//! Files in the cloud as sources, against a stand-in that speaks as much of S3 and of Azure Blob Storage
//! as is needed. By hand it was tried with SeaweedFS and Azurite, which also check the signatures.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
struct State {
    files: BTreeMap<String, (Vec<u8>, usize)>,
    /// How many files were ever written, for their tags.
    written: usize,
    /// Names of files that were asked for.
    fetched: Vec<String>,
    /// How many of the next answers with a file break off, and how many are an error inside the service.
    breaks: usize,
    fails: usize,
    /// Replace a file as soon as the list was read.
    changes: Option<String>,
    tokens: usize,
    /// The next list ends in the middle, and nobody says how long it is.
    cut: bool,
    /// Lists go on, but do not say how, as with the old protocol.
    old: bool,
    /// Another region than the one in the signature.
    region: bool,
}

#[derive(Clone)]
struct Cloud(Arc<Mutex<State>>, u16);

/// So many files are on a page of the list.
const PAGE: usize = 2;

fn plain(s: &str) -> String {
    let mut out = Vec::new();
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' { u8::from_str_radix(&[bytes.next().unwrap(), bytes.next().unwrap()].map(char::from).iter().collect::<String>(), 16).unwrap() } else { b });
    }
    String::from_utf8(out).unwrap()
}

impl Cloud {
    fn start() -> Cloud {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let c = Cloud(Arc::default(), listener.local_addr().unwrap().port());
        let own = c.clone();
        std::thread::spawn(move || {
            for s in listener.incoming() {
                let own = own.clone();
                std::thread::spawn(move || own.answer(s.unwrap()));
            }
        });
        c
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn put(&self, name: &str, content: impl AsRef<[u8]>) {
        let mut s = self.state();
        s.written += 1;
        let tag = s.written;
        s.files.insert(name.into(), (content.as_ref().to_vec(), tag));
    }

    /// The names that were asked for since the last call.
    fn fetched(&self) -> Vec<String> {
        let mut all = std::mem::take(&mut self.state().fetched);
        all.sort();
        all
    }

    fn answer(&self, mut s: TcpStream) {
        let mut input = BufReader::new(s.try_clone().unwrap());
        let head: Vec<String> = input.by_ref().lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
        let Some(first) = head.first() else { return };
        let header = |name: &str| head.iter().find_map(|l| l.split_once(": ").filter(|h| h.0.eq_ignore_ascii_case(name))).map_or("", |h| h.1);
        let mut body = vec![0; header("content-length").parse().unwrap_or(0)];
        input.read_exact(&mut body).unwrap();
        let target = first.split(' ').nth(1).unwrap();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let query: BTreeMap<String, String> = query.split('&').filter_map(|q| q.split_once('=')).map(|(k, v)| (k.to_string(), plain(v))).collect();
        let (status, answer) = self.find(&plain(path), &query, header("authorization"), header("if-match"), &body);
        let broken = status == 200 && !query.contains_key("prefix") && {
            let mut s = self.state();
            let b = s.breaks > 0 && !path.contains("token");
            s.breaks -= usize::from(b);
            b
        };
        if query.contains_key("prefix") && std::mem::take(&mut self.state().cut) {
            let _ = s.write_all(b"HTTP/1.1 200 X\r\nConnection: close\r\n\r\n");
            let _ = s.write_all(&answer[..answer.len() * 3 / 4]);
            return;
        }
        let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", answer.len());
        let _ = s.write_all(&answer[..if broken { answer.len() / 2 } else { answer.len() }]);
    }

    fn find(&self, path: &str, query: &BTreeMap<String, String>, who: &str, tag: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let mut s = self.state();
        let wrong = |status: u16, code: &str, more: &str| (status, format!("<?xml version=\"1.0\"?>\n<Error><Code>{code}</Code><Message>Weil &lt;es&gt; so ist: geheim</Message>{more}</Error>").into_bytes());
        if path == "/m-1/oauth2/v2.0/token" {
            s.tokens += 1;
            let body = String::from_utf8_lossy(body);
            assert!(body.contains("client_id=a-1") && body.contains("scope=https%3A%2F%2Fstorage.azure.com%2F.default"), "{body}");
            return if body.contains("client_secret=geheim") { (200, br#"{"access_token":"marke","expires_in":3600}"#.to_vec()) } else { (401, br#"{"error":"invalid_client"}"#.to_vec()) };
        }
        let azure = path.starts_with("/konto/");
        let known = if azure { who.starts_with("SharedKey konto:") || who == "Bearer marke" || query.get("sig").is_some_and(|s| s == "a+b") } else { who.contains("Credential=leser/") };
        if !known {
            return wrong(403, "AccessDenied", "");
        }
        if s.region {
            return wrong(301, "PermanentRedirect", "<Region>eu-west-3</Region>");
        }
        if s.fails > 0 {
            s.fails -= 1;
            return wrong(500, "InternalError", "");
        }
        let Some(rest) = path.strip_prefix(if azure { "/konto/firma" } else { "/firma" }) else { return wrong(404, if azure { "ContainerNotFound" } else { "NoSuchBucket" }, "") };
        let Some(prefix) = query.get("prefix").cloned().or((rest.len() < 2).then(String::new)) else {
            let name = rest.trim_start_matches('/');
            s.fetched.push(name.into());
            return match s.files.get(name) {
                Some((_, t)) if format!("\"{t}\"") != tag => wrong(412, "PreconditionFailed", ""),
                Some((content, _)) => (200, content.clone()),
                None => wrong(404, "NoSuchKey", ""),
            };
        };
        let flat = query.contains_key("delimiter");
        let from = query.get("continuation-token").or(query.get("marker")).map_or(0, |t| t.parse().unwrap());
        let all: Vec<_> = s.files.iter().filter(|(n, _)| n.strip_prefix(&prefix).is_some_and(|r| !flat || !r.contains('/'))).collect();
        let more = all.len() > from + PAGE;
        let xml = |t: &str| t.replace('&', "&amp;");
        let items: String = all.iter().skip(from).take(PAGE).map(|(n, (content, tag))| match azure {
            true => format!("<Blob><Name>{}</Name><Properties><Etag>\"{tag}\"</Etag><Content-Length>{}</Content-Length></Properties></Blob>", xml(n), content.len()),
            false => format!("<Contents><Key>{}</Key><ETag>&quot;{tag}&quot;</ETag><Size>{}</Size><Owner><ID>x</ID></Owner></Contents>", n.replace(' ', "+").replace('&', "%26"), content.len()),
        }).collect();
        let next = if more { (from + PAGE).to_string() } else { String::new() };
        let list = if azure {
            format!("\u{feff}<?xml version=\"1.0\"?><EnumerationResults><Blobs>{items}</Blobs><NextMarker>{next}</NextMarker></EnumerationResults>")
        } else {
            format!("<?xml version=\"1.0\"?><ListBucketResult xmlns=\"x\"><EncodingType>url</EncodingType><IsTruncated>{more}</IsTruncated>{}{items}</ListBucketResult>", if s.old { String::new() } else { format!("<NextContinuationToken>{next}</NextContinuationToken>") })
        };
        if !more && let Some(n) = s.changes.take() {
            s.files.get_mut(&n).unwrap().1 += 1000;
        }
        (200, list.into_bytes())
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-cloud-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zugang")).unwrap();
        Folder(dir)
    }

    fn source(&self, address: &str, secret: &str) {
        fs::write(self.0.join("zugang/quellen.yaml"), format!("{{\"ablage\": {{adresse: \"{address}\", passwort: \"{secret}\"}}}}")).unwrap();
    }

    /// With a source that speaks the protocol of S3.
    fn s3(name: &str, c: &Cloud) -> Folder {
        let f = Folder::new(name);
        f.source(&format!("s3://leser@127.0.0.1:{}/firma/erp", c.1), "geheim");
        f
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    fn says(&self, args: &[&str], what: &str) -> String {
        let out = self.app(args).unwrap();
        assert!(out.contains(what), "{what} is not in:\n{out}");
        out
    }

    #[track_caller]
    fn holds(&self, sql: &str, want: &[&str]) {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        assert_eq!(r.rows.iter().map(show).collect::<Vec<_>>(), want, "{sql}");
    }

    fn change(&self, file: &str, from: &str, to: &str) {
        let path = self.0.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from} is not in {text}");
        fs::write(path, text.replace(from, to)).unwrap();
    }
}

/// Three orders, whose numbers begin with that of the file.
fn orders(n: usize) -> String {
    format!("nr;kunde;betrag\n{n}01;K1;1,50\n{n}02;K2;2,50\n{n}03;K1;{n},00\n")
}

const COUNT: &str = "SELECT COUNT(*) AS n, SUM(betrag) AS b FROM auftraege";

#[test]
fn each_file_is_fetched_and_counted_once() {
    let c = Cloud::start();
    for n in 1..4 {
        c.put(&format!("erp/auftraege/Lauf {n} & Co.csv"), orders(n));
    }
    c.put("erp/auftraege/alt/Lauf 9.csv", orders(9));
    c.put("erp/auftraege/Lauf.txt", "x");
    c.put("anderes/Lauf 8.csv", "x");
    let f = Folder::s3("once", &c);
    let all = f.says(&["quelle", "ablage"], "auftraege/*.csv: 3 Dateien");
    assert!(all.contains("auftraege/alt/Lauf 9.csv: eine Datei") && !all.contains("anderes"), "{all}");
    f.says(&["vorschlag", "auftraege/lauf*.csv", "--quelle", "ablage", "--name", "auftraege"], "passen 3 Dateien");
    assert_eq!(c.fetched(), ["erp/auftraege/Lauf 3 & Co.csv"]);
    f.says(&["ausfuehren"], "auftraege_roh: 9 Zeilen (neu), Lieferungen 1 bis 3: auftraege/Lauf 1 & Co.csv, ");
    assert_eq!(c.fetched().len(), 3);
    f.holds(COUNT, &["9|18.00"]);
    f.says(&["ausfuehren"], "keine neue Datei");
    f.says(&["vorschau"], "keine neue Datei");
    assert!(c.fetched().is_empty(), "nothing has changed");

    // One more, one written again with the same content, one copied, one with another line, and two without rows.
    c.put("erp/auftraege/Lauf 0.csv", orders(4));
    c.put("erp/auftraege/Lauf 1 & Co.csv", orders(1));
    c.put("erp/auftraege/Lauf 7.csv", orders(2));
    c.put("erp/auftraege/Lauf 3 & Co.csv", orders(3) + "304;K3;10,00\n");
    c.put("erp/auftraege/Lauf 5.csv", "nr;kunde;betrag\n");
    c.put("erp/auftraege/Lauf 6.csv", "");
    let out = f.says(&["ausfuehren"], "Lieferungen 4 bis 5: auftraege/Lauf 0.csv, auftraege/Lauf 3 & Co.csv");
    assert!(out.contains("ausgelassen: auftraege/Lauf 6.csv"), "{out}");
    assert_eq!(c.fetched().len(), 5);
    f.holds(COUNT, &["13|36.00"]);
    f.says(&["ausfuehren"], "keine neue Datei");
    assert!(c.fetched().is_empty(), "also not those without rows");

    // With another model each is read once more, and what is gone there stays here.
    c.state().files.retain(|n, _| !n.contains("Lauf 2") && !n.contains("Lauf 7") && !n.contains("Lauf 6"));
    f.change("tabellen/auftraege_roh.yaml", "felder:\n", "felder:\n  datei: {typ: text, aus_dateiname: ja}\n");
    f.says(&["ausfuehren"], "Beschreibung geändert");
    assert_eq!(c.fetched().len(), 4);
    f.holds("SELECT ladung, datei, COUNT(*) AS n FROM auftraege_roh GROUP BY ladung, datei ORDER BY ladung", &["1| 1 & Co|3", "2|NULL|3", "3|NULL|3", "4| 0|3", "5| 3 & Co|4"]);
    f.says(&["ausfuehren"], "keine neue Datei");
    f.says(&["ausfuehren", "--neu"], "neu eingelesen");
    f.holds(COUNT, &["13|36.00"]);
    let left: Vec<_> = fs::read_dir(f.0.join("datenbank")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.contains("geholt")).collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn files_move_from_the_project_to_the_cloud() {
    let c = Cloud::start();
    let f = Folder::s3("move", &c);
    fs::create_dir_all(f.0.join("daten")).unwrap();
    for n in 1..3 {
        fs::write(f.0.join(format!("daten/auftraege_202{n}.csv")), orders(n)).unwrap();
        c.put(&format!("erp/auftraege_202{n}.csv"), orders(n));
    }
    let file = f.0.join("daten/auftraege_2022.csv");
    f.says(&["vorschlag", file.to_str().unwrap()], "Angelegt");
    f.says(&["ausfuehren"], "auftraege_roh: 6 Zeilen (neu)");
    f.change("tabellen/auftraege_roh.yaml", "datei: \"daten/", "quelle: ablage\ndatei: \"");
    c.put("erp/auftraege_2023.csv", orders(3));
    f.says(&["ausfuehren"], "auftraege_roh: 9 Zeilen (vorher 6)");
    f.holds(COUNT, &["9|18.00"]);
}

#[test]
fn folders_can_be_columns_and_the_last_file_everything() {
    let c = Cloud::start();
    for (folder, n) in [("jahr=2026/monat=12", 1), ("jahr=2027/monat=1", 2)] {
        c.put(&format!("erp/lager/{folder}/teil.csv"), format!("filiale;menge\nF1;{n}\nF2;{}\n", n * 10));
    }
    let f = Folder::s3("folders", &c);
    f.says(&["quelle", "ablage"], "lager/jahr=*/monat=*/*.csv: 2 Dateien");
    f.says(&["vorschlag", "lager/jahr=*/monat=*/*.csv", "--quelle", "ablage"], "gehört mit zum Schlüssel");
    f.says(&["ausfuehren"], "lager_roh: 4 Zeilen (neu)");
    f.holds("SELECT filiale, monat, menge FROM lager ORDER BY monat, filiale", &["F1|202612|1", "F2|202612|10", "F1|202701|2", "F2|202701|20"]);
    // Another `*` than before means something else, and the rows are still the same ones.
    f.change("tabellen/lager_roh.yaml", "aus_dateiname: 2", "aus_dateiname: 3");
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("'teil' aus dem Namen der Datei ist kein Wert vom Typ ganzzahl"));
    f.change("tabellen/lager_roh.yaml", "aus_dateiname: 3", "aus_dateiname: 4");
    assert!(f.app(&["pruefen"]).unwrap_err().contains("'monat_nr' kommt aus dem 4. * in 'datei', dort stehen aber nur 3"));
    f.change("tabellen/lager_roh.yaml", "aus_dateiname: 4", "aus_dateiname: 2");

    f.change("tabellen/lager_roh.yaml", "felder:", "lieferung: vollstaendig\nfelder:");
    c.fetched();
    f.says(&["ausfuehren"], "Lieferung 3 ersetzt die vorherige: lager/jahr=2027/monat=1/teil.csv");
    assert_eq!(c.fetched(), ["erp/lager/jahr=2027/monat=1/teil.csv"]);
    f.says(&["ausfuehren"], "die Datei ist unverändert");
    assert!(c.fetched().is_empty());
    for (from, to, why) in [
        ("lager/jahr", "/lager/jahr", "ein Pfad unterhalb ihrer Adresse"), ("monat=*", "**", "Jeder Teil darf ein * enthalten"),
        ("quelle: ablage", "quelle: ablage\nabfrage: x.sql", "unbekannte Angabe 'datei'"), ("quelle: ablage\n", "", "mehrere * gibt es nur in 'datei' einer Quelle in der Cloud"),
    ] {
        let path = f.0.join("tabellen/lager_roh.yaml");
        let text = fs::read_to_string(&path).unwrap();
        f.change("tabellen/lager_roh.yaml", from, to);
        let e = f.app(&["pruefen"]).unwrap_err();
        assert!(e.contains(why), "{why} is not in {e}");
        fs::write(path, text).unwrap();
    }
}

/// Whether a copy counts depends on what the columns take from its name, also after they have changed.
#[test]
fn copies_count_once_with_every_model() {
    let c = Cloud::start();
    let f = Folder::s3("copies", &c);
    let model = |more: &str| {
        fs::create_dir_all(f.0.join("tabellen")).unwrap();
        fs::write(f.0.join("tabellen/u_roh.yaml"), format!("tabelle: u_roh\nart: rohdaten\nquelle: ablage\ndatei: u/jahr=*/*.csv\ntrennzeichen: \";\"\nfelder:\n  nr: ganzzahl\n{more}")).unwrap();
    };
    let holds = |want: &[&str]| f.holds("SELECT ladung, COUNT(*) AS n FROM u_roh GROUP BY ladung ORDER BY ladung", want);
    let run = || f.app(&["ausfuehren"]).unwrap();
    const YEAR: &str = "  jahr: {typ: ganzzahl, aus_dateiname: 1}\n";
    model(YEAR);
    for name in ["jahr=2025/a", "jahr=2025/b", "jahr=2026/a"] {
        c.put(&format!("erp/u/{name}.csv"), orders(1));
    }
    run();
    holds(&["1|3", "2|3"]);
    c.put("erp/u/jahr=2025/c.csv", orders(1));
    let file = c.state().files.remove("erp/u/jahr=2026/a.csv").unwrap();
    c.state().files.insert("erp/u/jahr=2026/d.csv".into(), file);
    run();
    holds(&["1|3", "2|3"]);
    // Without the year all are the same, and with it there are two again.
    model("");
    run();
    holds(&["1|3"]);
    c.fetched();
    run();
    assert!(c.fetched().is_empty());
    model("  kunde: text\n");
    run();
    holds(&["1|3"]);
    model(YEAR);
    run();
    f.holds("SELECT jahr, COUNT(*) AS n FROM u_roh GROUP BY jahr ORDER BY jahr", &["2025|3", "2026|3"]);
    model(&format!("{YEAR}  kunde: text\n"));
    run();
    f.holds("SELECT jahr, COUNT(*) AS n FROM u_roh GROUP BY jahr ORDER BY jahr", &["2025|3", "2026|3"]);
}

#[test]
fn errors_leave_everything_as_it_was() {
    let c = Cloud::start();
    c.put("erp/a.csv", orders(1));
    let f = Folder::s3("errors", &c);
    f.says(&["vorschlag", "*.csv", "--quelle", "ablage", "--name", "auftraege"], "Angelegt");
    c.state().breaks = 1;
    c.state().fails = 1;
    f.says(&["ausfuehren"], "auftraege_roh: 3 Zeilen");
    c.put("erp/b.csv", orders(2));
    c.put("erp/c.csv", orders(3));
    c.state().changes = Some("erp/c.csv".into());
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("c.csv: die Datei wurde geändert, während sie gelesen wurde"), "{e}");
    f.holds(COUNT, &["3|5.00"]);
    c.state().breaks = 100;
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("b.csv: die Übertragung ist abgebrochen"), "{e}");
    c.state().breaks = 0;
    c.state().cut = true;
    f.says(&["ausfuehren"], "auftraege_roh: 9 Zeilen");
    f.holds(COUNT, &["9|18.00"]);

    c.state().old = true;
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("Er muss ListObjectsV2 aus dem Protokoll von S3 kennen"), "{e}");
    c.state().old = false;
    c.state().region = true;
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("der Bucket gehört zu einer anderen Region: eu-west-3"), "{e}");
    c.state().region = false;
    for (address, why) in [("s3://fremd@127.0.0.1:{}/firma", "der Zugang reicht nicht"), ("s3://leser@127.0.0.1:{}/nichts", "den Bucket gibt es dort nicht"), ("kafka://127.0.0.1:{}", "ist kein Speicher für Dateien. Die Tabelle braucht 'thema'")] {
        f.source(&address.replace("{}", &c.1.to_string()), "geheim");
        let e = f.app(&["ausfuehren"]).unwrap_err();
        assert!(e.contains(why) && !e.contains("geheim"), "{why} is not in {e}");
    }
    // Nothing that is asked of a database can be asked here.
    f.source(&format!("s3://leser@127.0.0.1:{}/firma/erp", c.1), "geheim");
    fs::create_dir_all(f.0.join("abfragen")).unwrap();
    fs::write(f.0.join("abfragen/x.sql"), "SELECT 1").unwrap();
    fs::write(f.0.join("tabellen/x_roh.yaml"), "tabelle: x_roh\nart: rohdaten\nquelle: ablage\nabfrage: abfragen/x.sql\nfelder:\n  a: text\n").unwrap();
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("ist ein Speicher für Dateien. Die Tabelle braucht 'datei'"));
}

#[test]
fn azure_has_three_ways_to_sign_in() {
    let c = Cloud::start();
    for n in 1..4 {
        c.put(&format!("erp/Lauf {n} & Co.csv"), orders(n));
    }
    let address = format!("azure://konto@127.0.0.1:{}/firma/erp", c.1);
    let entra = format!("{address}?mandant=m-1&anwendung=a-1&anmeldung=127.0.0.1:{}", c.1);
    for (name, address, secret) in [("key", &address, "Z2VoZWlt"), ("sas", &address, "?sv=2021-12-02&sig=a%2Bb"), ("entra", &entra, "geheim")] {
        let f = Folder::new(name);
        f.source(address, secret);
        f.says(&["vorschlag", "*.csv", "--quelle", "ablage", "--name", "auftraege"], "Angelegt");
        f.says(&["ausfuehren"], "auftraege_roh: 9 Zeilen");
        f.holds(COUNT, &["9|18.00"]);
    }
    // One for each command, not for each question.
    assert_eq!(c.state().tokens, 2);
    let f = Folder::new("wrong");
    for (address, secret, why) in [(&address, "kein Schlüssel", "weder ein Zugriffsschlüssel"), (&address, "?sig=falsch", "der Zugang reicht nicht"), (&entra, "falsch", "Anmeldung")] {
        f.source(address, secret);
        let e = f.app(&["quelle", "ablage"]).unwrap_err();
        assert!(e.contains(why) && !e.contains(secret), "{why} is not in {e}");
    }
}
