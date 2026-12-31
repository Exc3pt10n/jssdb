//! Many people at once: they read overviews and reports, drill down and plan, with pauses as people
//! make them, while their pages ask for changes and somebody loads. Says how long answers take, and
//! checks at the end that every entry counts exactly once.
//!
//!     cargo build --release --bin jssdb
//!     cargo run --release -p jssdb-platform --example measure_users -- target/release/jssdb 10,50,200 [seconds] [customers] [different] [tls] [loading]
//!
//! While somebody loads, a new delivery comes every 30 seconds, so that a long run shows whether
//! memory goes on growing. With `different` hardly anybody asks for what somebody else has asked for. With `tls`
//! connections are encrypted, as they must be for other computers. With `loading` the part in which
//! nobody loads is left out. There are 600 rows for each
//! customer. The people run on the same machine and take a little of its time.

use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned, pki_types::ServerName};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Fail = Box<dyn std::error::Error + Send + Sync>;

const PRODUCTS: usize = 200;
/// One of so many people plans, the others read.
const EACH: usize = 5;
/// Everybody comes at once in the beginning. How long that takes is not counted, but errors are.
const RUSH: Duration = Duration::from_secs(10);
/// The mean time between two clicks, and between two entries.
const PAUSE: f64 = 8.0;
/// How often a page asks for changes, as `LOOK` in app.js.
const LOOK: Duration = Duration::from_secs(3);
/// How often a new delivery is loaded, and how often a long run says how much memory is used.
const DELIVERY: Duration = Duration::from_secs(30);

fn main() -> Result<(), Fail> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let binary = args.first().ok_or("which program?")?;
    let people: Vec<usize> = args.get(1).map_or("10,50,200", String::as_str).split(',').map(str::parse).collect::<Result<_, _>>()?;
    let seconds: u64 = args.get(2).map_or(Ok(30), |s| s.parse())?;
    let customers: usize = args.get(3).map_or(Ok(5000), |s| s.parse())?;
    let has = |name: &str| args.iter().skip(4).any(|a| a == name);
    let (different, tls, only) = (has("different"), has("tls"), has("loading"));
    let root = std::env::temp_dir().join(format!("jssdb-users-{}", std::process::id()));
    let done = make(&root, customers).and_then(|()| measure(binary, &root, &people, seconds, (different, only), tls));
    std::fs::remove_dir_all(&root)?;
    done
}

fn file(root: &Path, name: &str, text: &str) -> Result<(), Fail> {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().ok_or("no folder")?)?;
    Ok(std::fs::write(path, text)?)
}

/// `kunde` buys an eighth of all products in each of 24 months.
fn sales(customers: std::ops::Range<usize>, months: &[i64], factor: usize) -> String {
    let mut out = String::from("kunde,produkt,monat,umsatz,menge\n");
    for k in customers {
        for (i, m) in months.iter().enumerate() {
            for p in (k % 8..PRODUCTS).step_by(8) {
                let _ = writeln!(out, "K{k:05},P{p:03},{m},{}.{:02},{}", (k * 7 + p * 13 + i * 31) % 900 * factor + 10, k % 100, (k + p) % 9 + 1);
            }
        }
    }
    out
}

fn months() -> Vec<i64> {
    [2026, 2027].iter().flat_map(|y| (1..=12).map(move |m| y * 100 + m)).collect()
}

fn make(root: &Path, customers: usize) -> Result<(), Fail> {
    for (name, ty, more) in [("kunde", "text", "stammdaten: kunden\n"), ("region", "text", ""), ("produkt", "text", "stammdaten: produkte\n"), ("gruppe", "text", ""), ("monat", "ganzzahl", "erlaubt: monate\n")] {
        file(root, &format!("merkmale/{name}.yaml"), &format!("merkmal: {name}\ntyp: {ty}\n{more}"))?;
    }
    let mut kunden = String::from("kunde,region\n");
    (0..customers).for_each(|k| { let _ = writeln!(kunden, "K{k:05},R{:02}", k % 16); });
    let mut produkte = String::from("produkt,gruppe\n");
    (0..PRODUCTS).for_each(|p| { let _ = writeln!(produkte, "P{p:03},G{:02}", p % 12); });
    file(root, "daten/kunden.csv", &kunden)?;
    file(root, "daten/produkte.csv", &produkte)?;
    file(root, "daten/verkauf_0.csv", &sales(0..customers, &months(), 1))?;
    for (one, all, field) in [("kunde", "kunden", "region"), ("produkt", "produkte", "gruppe")] {
        file(root, &format!("tabellen/{all}_roh.yaml"), &format!("tabelle: {all}_roh\nart: rohdaten\ndatei: daten/{all}.csv\nfelder:\n  {one}: text\n  {field}: text\n"))?;
        file(root, &format!("tabellen/{all}.yaml"), &format!("tabelle: {all}\nart: bestand\nschluessel: [{one}]\nfelder: [{field}]\naus: umrechnungen/{all}.sql\n"))?;
        file(root, &format!("umrechnungen/{all}.sql"), &format!("SELECT {one}, {field} FROM {all}_roh"))?;
    }
    file(root, "tabellen/verkauf_roh.yaml", "tabelle: verkauf_roh\nart: rohdaten\ndatei: daten/verkauf_*.csv\nfelder:\n  kunde: text\n  produkt: text\n  monat: ganzzahl\n  umsatz: dezimal(15,2)\n  menge: ganzzahl\n")?;
    file(root, "tabellen/verkauf.yaml", "tabelle: verkauf\nart: bestand\nschluessel: [kunde, produkt, monat]\nfelder: []\nkennzahlen:\n  umsatz: {typ: \"dezimal(15,2)\", aktualisieren: ueberschreiben, einheit: EUR}\n  menge: {typ: ganzzahl, aktualisieren: ueberschreiben}\naus: umrechnungen/verkauf.sql\n")?;
    file(root, "umrechnungen/verkauf.sql", "SELECT kunde, produkt, monat, umsatz, menge FROM verkauf_roh")?;
    file(root, "sichten/sicht.yaml", "sicht: sicht\nvereint: [verkauf]\n")?;
    let more = "aufriss: [region, gruppe, produkt, monat]\n";
    for (name, rows, end) in [("verlauf", "monat", "diagramm: linien\n"), ("regionen", "region", "diagramm: balken\n"), ("gruppen", "gruppe", "diagramm: balken\n"), ("produkte_bericht", "produkt", "")] {
        let more = more.replace(&format!("{rows}, "), "").replace(&format!(", {rows}"), "");
        file(root, &format!("berichte/{name}.yaml"), &format!("bericht: {name}\nsicht: sicht\nzeilen: [{rows}]\nkennzahlen: [umsatz, menge]\n{more}{end}"))?;
    }
    file(root, "uebersichten/start.yaml", "uebersicht: start\nfilter: [region]\nkacheln:\n  - {bericht: gruppen, als: zahl}\n  - verlauf\n  - regionen\n  - gruppen\n")?;
    file(root, "planungen/absatz.yaml", "planung: absatz\nbasis: sicht\nmerkmale: [produkt, monat]\nkennzahl: umsatz\nversionen: [plan]\nzeigen: {von: 202701, bis: 202712}\n")
}

fn call(binary: &str, args: &[&str]) -> Result<String, Fail> {
    let out = Command::new(binary).arg("app").args(args).output()?;
    if out.status.success() { Ok(String::from_utf8(out.stdout)?) } else { Err(String::from_utf8_lossy(&out.stderr).into_owned().into()) }
}

/// Ends the platform whatever happens.
struct Platform(Child);
impl Drop for Platform {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn measure(binary: &str, root: &Path, people: &[usize], seconds: u64, (different, only): (bool, bool), tls: bool) -> Result<(), Fail> {
    let project = root.to_str().ok_or("path")?;
    let began = Instant::now();
    call(binary, &["ausfuehren", project])?;
    println!("loaded in {:.1} s", began.elapsed().as_secs_f64());
    let shown = call(binary, &["nutzer", project, "u0", "--rollen", "alles"])?;
    let password = shown.split("Passwort: ").nth(1).and_then(|p| p.split_whitespace().next()).ok_or("no password")?.to_string();
    // The same password for all, because making one takes time on purpose.
    let users = root.join("zugang/nutzer.yaml");
    let text = std::fs::read_to_string(&users)?;
    let line = text.lines().find(|l| l.contains("\"u0\"")).ok_or("no user")?;
    let all: String = (0..=people.iter().copied().max().unwrap_or(0)).map(|i| line.replace("\"u0\"", &format!("\"u{i}\"")) + "\n").collect();
    std::fs::write(&users, text.replace(&format!("{line}\n"), &all))?;

    let mut start = Command::new(binary);
    start.args(["app", "starten", project, "--port", "0"]);
    let mut client = None;
    if tls {
        let made = rcgen::generate_simple_self_signed(["127.0.0.1".to_string()])?;
        file(root, "server.pem", &made.cert.pem())?;
        file(root, "server.key", &made.signing_key.serialize_pem())?;
        start.arg("--zertifikat").arg(root.join("server.pem")).arg("--schluessel").arg(root.join("server.key"));
        let mut trusted = RootCertStore::empty();
        trusted.add(made.cert.der().clone())?;
        client = Some(ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_root_certificates(trusted).with_no_client_auth());
    }
    let mut child = start.stdout(Stdio::piped()).spawn()?;
    let mut first = String::new();
    BufReader::new(child.stdout.take().ok_or("no output")?).read_line(&mut first)?;
    let platform = Platform(child);
    let at = first.split("://").nth(1).and_then(|a| a.split_whitespace().next()).ok_or("no address")?.to_string();
    for (round, n) in people.iter().enumerate() {
        for loads in [false, true].into_iter().filter(|l| *l || !only) {
            phase((&at, &client), &password, *n, seconds, (loads.then_some((root, round * 1000)), different), platform.0.id())?;
        }
    }
    Ok(())
}

/// What somebody waited for, how long, and whether it went wrong.
#[derive(Default)]
struct Log {
    times: Mutex<BTreeMap<&'static str, Vec<f64>>>,
    errors: Mutex<BTreeMap<String, usize>>,
}

struct Browser<'a> {
    at: &'a str,
    /// Remembers the server, as a browser does, so that later connections are faster.
    tls: Option<Arc<ClientConfig>>,
    /// From when on times count.
    from: Instant,
    cookie: String,
    log: &'a Log,
}

impl Browser<'_> {
    fn send(&self, method: &str, path: &str, values: &[(&str, &str)]) -> Result<(u16, String, Vec<u8>), Fail> {
        let encoded = |s: &str| s.bytes().map(|b| if b.is_ascii_alphanumeric() { char::from(b).to_string() } else { format!("%{b:02X}") }).collect::<String>();
        let sent = values.iter().map(|(n, v)| format!("{}={}", encoded(n), encoded(v))).collect::<Vec<_>>().join("&");
        let (query, body) = if method == "GET" { (format!("?{sent}"), "") } else { (String::new(), sent.as_str()) };
        let mut stream = TcpStream::connect(self.at)?;
        // As browsers do.
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        let request = format!("{method} {path}{query} HTTP/1.1\r\nHost: {}\r\nX-JSSDB: 1\r\nCookie: {}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", self.at, self.cookie, body.len());
        let mut answer = Vec::new();
        if let Some(tls) = &self.tls {
            let connection = ClientConnection::new(tls.clone(), ServerName::try_from("127.0.0.1")?)?;
            let mut stream = StreamOwned::new(connection, stream);
            stream.write_all(request.as_bytes())?;
            stream.read_to_end(&mut answer)?;
        } else {
            stream.write_all(request.as_bytes())?;
            stream.read_to_end(&mut answer)?;
        }
        let end = answer.windows(4).position(|w| w == b"\r\n\r\n").ok_or("no answer")?;
        let head = String::from_utf8_lossy(&answer[..end]).into_owned();
        let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
        Ok((status, head, answer.split_off(end + 4)))
    }

    /// Ask for something and write down how long it took. Nothing if it went wrong.
    fn ask(&self, what: &'static str, method: &str, path: &str, values: &[(&str, &str)]) -> Option<(u16, Value)> {
        let began = Instant::now();
        let answer = self.send(method, path, values);
        let took = began.elapsed().as_secs_f64() * 1000.0;
        let failed = |e: String| *self.log.errors.lock().unwrap().entry(format!("{what}: {e}")).or_default() += 1;
        let (status, _, body) = answer.map_err(|e| failed(e.to_string())).ok()?;
        self.note(what, took);
        if status != 200 && status != 409 {
            failed(format!("{status} {}", String::from_utf8_lossy(&body)));
        }
        Some((status, serde_json::from_slice(&body).unwrap_or_default()))
    }

    fn note(&self, what: &'static str, took: f64) {
        if Instant::now() >= self.from {
            self.log.times.lock().unwrap().entry(what).or_default().push(took);
        }
    }

    fn sign_in(at: &str, tls: &Option<Arc<ClientConfig>>, name: &str, password: &str) -> Result<String, Fail> {
        let one = Browser { at, tls: tls.clone(), from: Instant::now(), cookie: String::new(), log: &Log::default() };
        let (status, head, body) = one.send("POST", "/api/anmelden", &[("name", name), ("passwort", password)])?;
        if status != 200 {
            return Err(String::from_utf8_lossy(&body).into_owned().into());
        }
        Ok(head.split("Set-Cookie: ").nth(1).and_then(|c| c.split(';').next()).ok_or("no cookie")?.to_string())
    }
}

/// Numbers that look random and are the same in each run.
struct Dice(u64);
impl Dice {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() * n as f64) as usize
    }
    fn pause(&mut self) -> Duration {
        Duration::from_secs_f64((-(1.0 - self.next()).ln() * PAUSE).clamp(0.5, 4.0 * PAUSE))
    }
}

/// Wait until the next click, while the page goes on asking for changes.
fn rest(b: &Browser, page: &[(&str, &str)], pause: Duration, look: &mut Instant, end: Instant) {
    let until = (Instant::now() + pause).min(end);
    while *look < until {
        std::thread::sleep(look.saturating_duration_since(Instant::now()));
        b.ask("ask for changes", "GET", "/api/zustand", page);
        *look = Instant::now() + LOOK;
    }
    std::thread::sleep(until.saturating_duration_since(Instant::now()));
}

fn reads(b: &Browser, dice: &mut Dice, end: Instant, different: bool) {
    let mut look = Instant::now() + LOOK.mul_f64(dice.next());
    std::thread::sleep(dice.pause().min(Duration::from_secs(5)));
    while Instant::now() < end {
        let region = format!("R{:02}", dice.below(16));
        let filter = [("filter", "region"), ("wert", region.as_str())];
        // Five of 200 products, chosen anew each time.
        let five: Vec<String> = (0..5).map(|_| format!("P{:03}", dice.below(PRODUCTS))).collect();
        let own: Vec<_> = std::iter::once(("filter", "produkt")).chain(five.iter().map(|p| ("wert", p.as_str()))).collect();
        let own = if different { &own[..] } else { &[] };
        let some = if different { own } else if dice.below(2) == 0 { &filter[..] } else { &[] };
        // The overview: all tiles at once.
        let began = Instant::now();
        std::thread::scope(|s| {
            for (path, name) in [("/api/gesamt", "gruppen"), ("/api/bericht", "verlauf"), ("/api/bericht", "regionen"), ("/api/bericht", "gruppen")] {
                s.spawn(move || b.ask("one tile", "GET", path, &[&[("name", name)], some].concat()));
            }
        });
        b.note("whole overview", began.elapsed().as_secs_f64() * 1000.0);
        let page = [("bericht", "gruppen"), ("bericht", "verlauf"), ("bericht", "regionen"), ("bericht", "gruppen")];
        rest(b, &page, dice.pause(), &mut look, end);
        // Into a report, then deeper.
        let group = format!("G{:02}", dice.below(12));
        for (name, more) in [("produkte_bericht", vec![("filter", "gruppe"), ("wert", group.as_str())]), ("verlauf", vec![("zeile", "monat"), ("spalte", "gruppe"), filter[0], filter[1]])] {
            if Instant::now() >= end {
                return;
            }
            b.ask("report", "GET", "/api/bericht", &[&[("name", name)], &more[..], own].concat());
            rest(b, &[("bericht", name)], dice.pause(), &mut look, end);
        }
    }
}

/// Raise values, each time from what is on the screen. Returns what the platform said it has saved, in cents.
fn plans(b: &Browser, dice: &mut Dice, end: Instant) -> i64 {
    let of = [("name", "absatz"), ("version", "plan")];
    let mut look = Instant::now() + LOOK.mul_f64(dice.next());
    std::thread::sleep(dice.pause().min(Duration::from_secs(5)));
    let mut mask = Value::Null;
    let mut saved = 0;
    while Instant::now() < end {
        if mask.is_null() {
            mask = b.ask("open planning", "GET", "/api/planung", &of).filter(|a| a.0 == 200).map(|a| a.1).unwrap_or_default();
        }
        // People like the same few values, so that they get in each other's way.
        let (row, column) = (dice.below(4), dice.below(2));
        rest(b, &[("planung", "absatz")], dice.pause(), &mut look, end);
        let line = &mask["daten"][row];
        let (Some(product), Some(month), Some(seen)) = (line[0][0][1].as_str(), mask["werte"][column][1].as_str(), line[1][column][1].as_str()) else { continue };
        let old: i64 = seen.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
        let more = dice.below(900) as i64 + 100;
        let new = format!("{},{:02}", (old + more) / 100, (old + more) % 100);
        let sent = [&of[..], &[("gesehen", seen), ("neu", &new), ("merkmal", product), ("merkmal", month)]].concat();
        match b.ask("entry", "POST", "/api/planung", &sent) {
            Some((200, mut answer)) => {
                saved += more;
                mask = answer["maske"].take();
            }
            // Somebody else was faster, or nobody knows.
            Some((409, _)) => {
                b.note("(refused, others were faster)", 0.0);
                mask = Value::Null;
            }
            _ => mask = Value::Null,
        }
    }
    saved
}

fn total(b: &Browser) -> Result<i64, Fail> {
    let (_, _, body) = b.send("GET", "/api/planung", &[("name", "absatz"), ("version", "plan")])?;
    let mask: Value = serde_json::from_slice(&body)?;
    Ok(mask["gesamt"][1].as_str().ok_or("no sum")?.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0))
}

/// Memory and processor time of a process: megabytes now and at most, seconds.
fn used(pid: u32) -> (f64, f64, f64) {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let of = |name: &str| status.lines().find_map(|l| l.strip_prefix(name)?.split_whitespace().next()?.parse::<f64>().ok()).unwrap_or(0.0) / 1024.0;
    let stat = std::fs::read_to_string(PathBuf::from(format!("/proc/{pid}/stat"))).unwrap_or_default();
    let ticks: f64 = stat.rsplit(')').next().map_or(0.0, |s| s.split_whitespace().skip(11).take(2).filter_map(|t| t.parse::<f64>().ok()).sum());
    (of("VmRSS:"), of("VmHWM:"), ticks / 100.0)
}

fn phase((at, tls): (&str, &Option<ClientConfig>), password: &str, people: usize, seconds: u64, (loads, different): (Option<(&Path, usize)>, bool), pid: u32) -> Result<(), Fail> {
    let own = || tls.as_ref().map(|c| {
        let mut c = c.clone();
        c.resumption = rustls::client::Resumption::in_memory_sessions(8);
        Arc::new(c)
    });
    let began = Instant::now();
    // All at the same time, as a team in the morning. Somebody who has a session meanwhile looks at something.
    let first = Browser { at, tls: own(), from: began, cookie: Browser::sign_in(at, &own(), "u0", password)?, log: &Log::default() };
    let began = Instant::now();
    let (cookies, looks) = std::thread::scope(|s| {
        let all: Vec<_> = (1..=people).map(|i| s.spawn({ let c = own(); move || Ok((Browser::sign_in(at, &c, &format!("u{i}"), password)?, c, began.elapsed())) })).collect();
        let mut looks = Vec::new();
        loop {
            let one = Instant::now();
            first.send("GET", "/api/planung", &[("name", "absatz"), ("version", "plan")])?;
            looks.push(one.elapsed());
            if all.iter().all(std::thread::ScopedJoinHandle::is_finished) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let all: Vec<_> = all.into_iter().map(|t| t.join().map_err(|_| "a sign-in broke off")?).collect::<Result<_, Fail>>()?;
        Ok::<_, Fail>((all, looks))
    })?;
    let signed_in = began.elapsed().as_secs_f64();
    let (mut waits, mut looks): (Vec<Duration>, _) = (cookies.iter().map(|c| c.2).collect(), looks);
    waits.sort_unstable();
    looks.sort_unstable();
    println!("\n{people} sign-ins at once: median {:?}, last {signed_in:.1} s. Opening a planning meanwhile: median {:?}, longest {:?}", waits[people / 2], looks[looks.len() / 2], looks[looks.len() - 1]);
    let log = Log::default();
    let from = Instant::now() + RUSH;
    let c = own();
    let admin = Browser { at, tls: c.clone(), from, cookie: Browser::sign_in(at, &c, "u0", password)?, log: &log };
    let before = total(&admin)?;
    let cpu = used(pid).2;
    let end = from + Duration::from_secs(seconds);
    let (mut runs, mut memory) = (Vec::new(), Vec::new());
    let saved: i64 = std::thread::scope(|s| {
        let all: Vec<_> = cookies.into_iter().enumerate().map(|(i, (cookie, tls, _))| {
            let log = &log;
            s.spawn(move || {
                let b = Browser { at, tls, from, cookie, log };
                // Others than in the phase before, or its kept answers would do.
                let mut dice = Dice((((people * 2 + usize::from(loads.is_some())) * 1000 + i + 1) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
                if i % EACH == 0 { plans(&b, &mut dice, end) } else { reads(&b, &mut dice, end, different); 0 }
            })
        }).collect();
        let mut next = from + Duration::from_secs(3);
        while next < end {
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
            memory.push(format!("{:.0}", used(pid).0));
            if let Some((root, first)) = loads {
                // 5 % that change values that are there, in place of the delivery before.
                file(root, "daten/verkauf_neu.csv", &sales(0..250, &months(), first + runs.len() + 2)).unwrap();
                let began = Instant::now();
                let (status, _, body) = admin.send("POST", "/api/ausfuehren", &[]).unwrap_or_default();
                if status != 200 {
                    *log.errors.lock().unwrap().entry(format!("run: {status} {}", String::from_utf8_lossy(&body))).or_default() += 1;
                }
                runs.push(began.elapsed().as_secs_f64());
            }
            next = (next + DELIVERY).max(Instant::now());
        }
        all.into_iter().map(|t| t.join().unwrap()).sum()
    });
    let (now, most, after) = used(pid);
    println!("\n{people} people, for {seconds} s{}: processor {:.0} %, memory {now:.0} MB, at most {most:.0} MB so far", if runs.is_empty() { String::new() } else { format!(", {} runs of {:.1} s on average", runs.len(), runs.iter().sum::<f64>() / runs.len() as f64) }, (after - cpu) / (RUSH.as_secs() + seconds) as f64 * 100.0);
    if memory.len() > 2 {
        println!("MB every {} s: {}", DELIVERY.as_secs(), memory.join(" "));
    }
    println!("{:<32}{:>7}{:>9}{:>9}{:>9}  (ms)", "", "number", "median", "95 %", "longest");
    for (what, times) in log.times.lock().unwrap().iter_mut() {
        times.sort_by(f64::total_cmp);
        let at = |share: f64| times[((times.len() as f64 * share) as usize).min(times.len() - 1)];
        println!("{what:<32}{:>7}{:>9.1}{:>9.1}{:>9.1}", times.len(), at(0.5), at(0.95), at(1.0));
    }
    log.errors.lock().unwrap().iter().for_each(|(e, n)| println!("ERROR {n} times: {}", e.chars().take(200).collect::<String>()));
    let found = total(&admin)? - before;
    println!("{}", if found == saved { format!("every entry counts once: {}.{:02}", found / 100, found % 100) } else { format!("WRONG: saved {saved}, found {found} cents") });
    Ok(())
}
