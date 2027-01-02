//! Databases as sources of the platform, against a real PostgreSQL that each test starts for
//! itself. `JSSDB_POSTGRES` names the folder with its programs; without it the tests are skipped.
use postgres::{Client, Config, NoTls};
use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// With everything that could end a text somewhere.
const PASSWORD: &str = "ge\"he\\im 'ä: #{";

#[path = "sources/log.rs"]
mod log;
#[path = "sources/sql_server.rs"]
mod sql_server;

struct Server {
    bin: PathBuf,
    dir: PathBuf,
    port: u16,
}

/// PostgreSQL refuses to run as root, which is what containers often are.
fn postgres_command(program: &Path) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(unix)]
    {
        use std::os::unix::{fs::MetadataExt, process::CommandExt};
        if fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0) {
            c.uid(65534).gid(65534);
        }
    }
    c.stdin(Stdio::null()).stdout(Stdio::null()).env("LC_ALL", "C").current_dir(std::env::temp_dir());
    c
}

impl Server {
    /// `None` without PostgreSQL.
    fn start(name: &str) -> Option<Server> {
        let Some(bin) = std::env::var_os("JSSDB_POSTGRES").map(PathBuf::from) else {
            eprintln!("SKIPPED: JSSDB_POSTGRES does not name the folder with initdb and pg_ctl");
            return None;
        };
        let dir = std::env::temp_dir().join(format!("jssdb-pg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        if fs::metadata("/proc/self").is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0) {
            std::os::unix::fs::chown(&dir, Some(65534), Some(65534)).unwrap();
        }
        fs::write(dir.join("pw"), "admin").unwrap();
        let data = dir.join("data");
        let done = postgres_command(&bin.join("initdb"))
            .args(["-U", "admin", "-A", "scram-sha-256", "-E", "UTF8", "--locale=C", "--no-sync", "--pwfile"])
            .arg(dir.join("pw")).arg("-D").arg(&data).status().unwrap();
        assert!(done.success());
        let mut s = Server { bin, dir, port: 0 };
        s.append("postgresql.conf", "\nlisten_addresses = '127.0.0.1,127.0.0.2'\nunix_socket_directories = ''\nfsync = off\n");
        s.append("pg_hba.conf", "\nhost all all 127.0.0.2/32 scram-sha-256\nhost all all 127.0.0.1/32 scram-sha-256\n");
        // Another program can take a free port before PostgreSQL does.
        for attempt in 1.. {
            s.port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            s.append("postgresql.conf", &format!("port = {}\n", s.port));
            if s.try_control(&["start", "-w"]) {
                break;
            }
            assert!(attempt < 5, "{}", s.log());
        }
        s.sql(&format!("CREATE ROLE leser LOGIN PASSWORD '{}'", PASSWORD.replace('\'', "''")));
        Some(s)
    }

    fn append(&self, file: &str, text: &str) {
        let path = self.dir.join("data").join(file);
        let old = fs::read_to_string(&path).unwrap();
        fs::write(path, old + text).unwrap();
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    fn control(&self, args: &[&str]) {
        assert!(self.try_control(args), "{}", self.log());
    }

    fn try_control(&self, args: &[&str]) -> bool {
        let mut c = postgres_command(&self.bin.join("pg_ctl"));
        c.args(args).arg("-D").arg(self.dir.join("data")).arg("-l").arg(self.dir.join("log")).stderr(Stdio::null());
        c.status().unwrap().success()
    }

    fn client(&self) -> Client {
        Config::new().host("127.0.0.1").port(self.port).user("admin").password("admin").dbname("postgres").connect(NoTls).unwrap()
    }

    fn sql(&self, sql: &str) {
        self.client().batch_execute(sql).unwrap();
    }

    fn address(&self, host: &str) -> String {
        format!("postgresql://leser@{host}:{}/postgres", self.port)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = postgres_command(&self.bin.join("pg_ctl")).args(["stop", "-m", "immediate", "-w", "-D"]).arg(self.dir.join("data")).status();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

struct Project(PathBuf);

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Project {
    fn new(name: &str) -> Project {
        let dir = std::env::temp_dir().join(format!("jssdb-sources-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Project(dir)
    }

    fn run(&self, password: &str, args: &[&str]) -> Result<String, String> {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jssdb"));
        let project = self.0.display().to_string();
        let args = args.iter().map(|a| a.replace("PROJEKT", &project));
        let out = c.args(args).env("JSSDB_PASSWORT", password).stdin(Stdio::null()).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap().replace('\r', "");
        let (good, bad) = (text(out.stdout), text(out.stderr));
        assert!(!good.contains(PASSWORD) && !bad.contains(PASSWORD));
        if out.status.success() { Ok(good) } else { Err(bad) }
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        self.run(PASSWORD, &[&["app"], args].concat())
    }

    #[track_caller]
    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    /// The end of what went wrong.
    #[track_caller]
    fn fails(&self, args: &[&str], with: &str) {
        let e = self.app(args).unwrap_err();
        assert!(e.contains(with), "{e}");
    }

    fn load(&self) -> String {
        self.ok(&["ausfuehren", "PROJEKT"])
    }

    fn query(&self, sql: &str) -> Vec<String> {
        let out = self.run("", &["sql", sql, "--data", "PROJEKT/datenbank"]).unwrap();
        out.lines().skip(1).map(|l| l.replace('\t', "|")).collect()
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
}

const SHOP: &str = "
CREATE SCHEMA laden;
CREATE TABLE laden.\"Auftrag\" (id bigint PRIMARY KEY, kunde char(6) NOT NULL, tag date NOT NULL, \"Betrag €\" numeric(12,2), offen boolean);
INSERT INTO laden.\"Auftrag\" VALUES (1, '0010', '2027-01-05', 10.50, true), (2, '0020', '2027-01-06', 1234.00, false), (3, '0010', '2027-02-01', NULL, NULL);
CREATE TABLE laden.geheim (x int);
GRANT USAGE ON SCHEMA laden TO leser; GRANT SELECT ON laden.\"Auftrag\" TO leser;";

#[test]
fn a_table_becomes_a_model_and_stays_a_copy() {
    let Some(s) = Server::start("copy") else { return };
    s.sql(SHOP);
    let (p, at) = (Project::new("copy"), s.address("127.0.0.1"));
    let e = p.run("falsch", &["app", "quelle", "PROJEKT", "shop", &at]).unwrap_err();
    assert!(e.contains("password authentication failed"), "{e}");
    assert!(!p.0.exists(), "only what works is remembered");
    p.fails(&["quelle", "PROJEKT", "shop", &at.replace("leser", "leser:x")], "gehört nicht in die Adresse");
    p.ok(&["quelle", "PROJEKT", "shop", &at]);
    assert_eq!(p.ok(&["quelle", "PROJEKT"]), format!("shop: {at}\n"));
    let tables = p.ok(&["quelle", "PROJEKT", "shop"]);
    assert!(tables.starts_with("laden.\"Auftrag\"") && tables.lines().count() == 1 && !tables.contains("etwa 0"), "{tables}");
    // Before that nobody has counted.
    s.sql("ANALYZE laden.\"Auftrag\"");
    assert_eq!(p.ok(&["quelle", "PROJEKT", "shop"]), "laden.\"Auftrag\": etwa 3 Zeilen\n");

    p.fails(&["vorschlag", "PROJEKT", "laden.auftrag", "--quelle", "shop"], "gibt es dort nicht");
    p.fails(&["vorschlag", "PROJEKT", "laden.\"Auftrag\"", "--quelle", "schop"], "meinst du 'shop'?");
    p.ok(&["vorschlag", "PROJEKT", "laden.\"Auftrag\"", "--quelle", "shop"]);
    let raw = p.read("tabellen/auftrag_roh.yaml");
    assert!(raw.contains("quelle: shop\nabfrage: abfragen/auftrag_roh.sql\n") && raw.contains("betrag: {typ: \"dezimal(15,2)\", spalte: \"Betrag €\"}"), "{raw}");
    assert!(p.read("tabellen/auftrag.yaml").contains("schluessel: [id]\n"));
    assert!(p.read("merkmale/kunde.yaml").contains("typ: text"));

    let sum = "SELECT kunde, COUNT(*), SUM(betrag) FROM auftrag GROUP BY kunde ORDER BY kunde";
    p.load();
    assert_eq!(p.query(sum), ["0010|2|10.50", "0020|1|1234.00"]);
    // The same rows in another order are nothing new.
    s.sql("CREATE TABLE x AS TABLE laden.\"Auftrag\"; TRUNCATE laden.\"Auftrag\"; INSERT INTO laden.\"Auftrag\" SELECT * FROM x ORDER BY id DESC");
    let out = p.load();
    assert!(out.contains("die Quelle ist unverändert") && out.contains("auftrag: 3 Zeilen (vorher 3), unverändert"), "{out}");
    // Exchanged values are, although each of them is still there.
    s.sql("UPDATE laden.\"Auftrag\" SET kunde = CASE id WHEN 1 THEN '0020' ELSE '0010' END WHERE id < 3");
    p.load();
    assert_eq!(p.query(sum), ["0010|2|1234.00", "0020|1|10.50"]);
    // What is deleted there disappears here.
    s.sql("DELETE FROM laden.\"Auftrag\" WHERE id = 1");
    p.load();
    assert_eq!(p.query(sum), ["0010|2|1234.00"]);
    s.sql("DELETE FROM laden.\"Auftrag\"");
    assert!(p.load().contains("liefert keine Zeilen mehr"));
    assert!(p.query(sum).is_empty());
    assert!(p.load().contains("die Quelle ist unverändert"));

    // The password is in one file, which others cannot read, Git does not see and backups lack.
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(p.0.join("zugang/quellen.yaml")).unwrap().permissions()) & 0o777, 0o600);
    assert_eq!(p.read("zugang/.gitignore"), "*\n");
    let copies = Project::new("copy-backup");
    p.ok(&["sichern", "PROJEKT", copies.0.to_str().unwrap()]);
    let copy = fs::read_dir(&copies.0).unwrap().next().unwrap().unwrap().path();
    assert!(copy.join("abfragen/auftrag_roh.sql").exists() && !copy.join("zugang/quellen.yaml").exists());
    let copy = Project(copy);
    copy.fails(&["ausfuehren", "PROJEKT"], "ist auf diesem Rechner nicht eingerichtet");

    p.ok(&["quelle", "PROJEKT", "shop", "--loeschen"]);
    p.fails(&["ausfuehren", "PROJEKT"], "tabellen/auftrag_roh.yaml");
}

/// A model with one table that keeps all rows, and one that adds them up.
fn postings(p: &Project, more: &str) {
    p.write("merkmale/konto.yaml", "merkmal: konto\ntyp: text\n");
    p.write("tabellen/buchung_roh.yaml", &format!("tabelle: buchung_roh\nart: rohdaten\nquelle: fibu\nabfrage: abfragen/b.sql\n{more}"));
    p.write("abfragen/b.sql", "-- alles\nSELECT * FROM buchung;\n");
    p.write("tabellen/saldo.yaml", "tabelle: saldo\nart: bestand\nschluessel: [konto]\nkennzahlen:\n  betrag: {typ: \"dezimal(15,2)\", aktualisieren: addieren}\naus: umrechnungen/saldo.sql\n");
    p.write("umrechnungen/saldo.sql", "SELECT konto, SUM(betrag) AS betrag FROM buchung_roh GROUP BY konto");
}

const FIELDS: &str = "felder:\n  konto: text\n  betrag: dezimal(15,2)\n  zeit: zeitpunkt\n";

/// The platform while it serves the page.
struct Running(std::process::Child, u16);

impl Running {
    fn start(p: &Project) -> Running {
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let child = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(["app", "starten"]).arg(&p.0).args(["--port", &port.to_string()])
            .stdin(Stdio::null()).stdout(Stdio::null()).spawn().unwrap();
        Running(child, port)
    }

    fn get(&self, path: &str) -> String {
        use std::io::{Read, Write};
        let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", self.1)) else { return String::new() };
        write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", self.1).unwrap();
        let mut answer = String::new();
        if let Err(e) = s.read_to_string(&mut answer) {
            // Happened once on GitHub right after the start, and never in 1500 runs elsewhere.
            std::thread::sleep(std::time::Duration::from_millis(300));
            let state = Command::new("ps").args(["-o", "stat=,args=", "-p", &self.0.id().to_string()]).output();
            panic!("{path}: {e} after {answer:?}, and the platform is {state:?}");
        }
        answer
    }

    /// Wait until the answer contains something.
    fn until(&self, path: &str, what: &str) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(40);
        while !self.get(path).contains(what) {
            assert!(std::time::Instant::now() < end, "{what} is not in {}", self.get(path));
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn new_rows_come_every_few_seconds() {
    let Some(s) = Server::start("quick") else { return };
    s.sql("CREATE TABLE buchung (konto text, betrag numeric(15,2), zeit timestamptz); GRANT SELECT ON buchung TO leser;
        INSERT INTO buchung VALUES ('a', 1, '2027-01-05 12:00+01')");
    let p = Project::new("quick");
    p.ok(&["quelle", "PROJEKT", "fibu", &s.address("localhost")]);
    postings(&p, &format!("neu_ab: zeit\n{FIELDS}"));
    p.write("tabellen/klein_roh.yaml", "tabelle: klein_roh\nart: rohdaten\ndatei: klein.csv\nfelder: {konto: text}\n");
    p.write("klein.csv", "konto\na\n");
    p.write("tabellen/gesamt.yaml", "tabelle: gesamt\nart: bewegungen\nmerkmale: [konto]\nkennzahlen: {betrag: \"dezimal(15,2)\"}\naus: umrechnungen/gesamt.sql\n");
    p.write("umrechnungen/gesamt.sql", "SELECT konto, betrag FROM saldo");
    p.write("sichten/konten.yaml", "sicht: konten\nvereint: [gesamt]\n");
    p.write("berichte/konten.yaml", "bericht: konten\nsicht: konten\nzeilen: [konto]\nkennzahlen: [betrag]\n");
    // The daily run loads files too, so it must not come during the test.
    let hour = (std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() / 3600 + 12) % 24;
    p.write("zeitplan.yaml", &format!("taeglich: [\"{hour:02}:00\"]\nalle_sekunden: 5\n"));
    p.load();
    let runs = || p.query("SELECT anlass, ergebnis, COUNT(*) FROM plattform_laeufe GROUP BY anlass, ergebnis ORDER BY anlass, ergebnis");
    {
        let web = Running::start(&p);
        web.until("/api/bericht?name=konten", "\"1,00\"");
        for (row, want) in [("('b', 5, '2027-01-05 13:00+01')", "5,00"), ("('a', 6, '2027-01-05 14:00+01')", "7,00")] {
            // Not a delivery now.
            p.write("klein.csv", "konto\nb\n");
            s.sql(&format!("INSERT INTO buchung VALUES {row}"));
            web.until("/api/bericht?name=konten", &format!("\"{want}\""));
        }
        assert!(web.get("/api/app").contains("\"neue_zeilen\":[5,["));
        s.control(&["stop", "-m", "immediate", "-w"]);
        web.until("/api/app", "\"Fehler\"");
        // Another failure that says the same.
        std::thread::sleep(std::time::Duration::from_secs(7));
        s.control(&["start", "-w"]);
        web.until("/api/app", "\"in Ordnung\",\"\"]],");
    }
    assert_eq!(p.query("SELECT konto FROM klein_roh"), ["a"]);
    // One line for everything before the failure, and one for everything after it.
    let runs = runs();
    assert_eq!(runs.iter().filter(|r| r.starts_with("Neue Zeilen|in Ordnung|2")).count(), 1, "{runs:?}");
    // The same goes for what they did, added up.
    let steps = p.query("SELECT neu, ergebnis, meldung FROM plattform_schritte WHERE tabelle = 'buchung_roh' ORDER BY beginn");
    assert!(steps.len() > 2 && steps[0].starts_with("1|in Ordnung|") && steps[1].starts_with("2|in Ordnung|"), "{steps:?}");
    // A server that stops or starts refuses in other words than one that is gone, which makes a line of its own.
    assert!(steps[2..].iter().all(|s| s.starts_with("0|Fehler|")) && steps.windows(2).all(|s| s[0] != s[1]), "{steps:?}");
    let all = p.ok(&["laeufe", "PROJEKT", "buchung_roh"]);
    assert!(all.contains("buchung_roh aus Quelle 'fibu': 3 Zeilen, zuletzt geändert") && all.contains("zeit bis 2027-01-05 13:00:00") && !all.contains("Fehler seit"), "{all}");
    assert!(p.load().contains("klein_roh: 2 Zeilen"));
}

#[test]
fn only_new_rows_are_loaded_and_each_once() {
    let Some(s) = Server::start("new") else { return };
    s.sql("CREATE TABLE buchung (konto text, betrag numeric(15,2), zeit timestamptz); GRANT SELECT ON buchung TO leser;
        INSERT INTO buchung VALUES ('a', 1, '2027-01-05 12:00+01'), ('a', 1, '2027-01-05 12:00+01'), ('b', 5, '2027-01-05 10:00+00')");
    let p = Project::new("new");
    p.ok(&["quelle", "PROJEKT", "fibu", &s.address("localhost")]);
    postings(&p, &format!("neu_ab: zeit\nueberlappung: 10\n{FIELDS}"));
    let sums = || p.query("SELECT konto, betrag FROM saldo ORDER BY konto");
    p.load();
    assert_eq!(sums(), ["a|2.00", "b|5.00"]);
    assert!(p.load().contains("nichts Neues in der Quelle"));
    // One more of the same, a later one, and one that was committed late, within the ten minutes.
    s.sql("INSERT INTO buchung VALUES ('a', 1, '2027-01-05 11:00+00'), ('b', 7, '2027-01-05 11:05+00'), ('c', 9, '2027-01-05 10:51+00')");
    let out = p.load();
    assert!(out.contains("Lieferung 2 aus der Quelle, neu ab 2027-01-05 10:50:00, 10 Minuten zurück"), "{out}");
    assert_eq!(sums(), ["a|3.00", "b|12.00", "c|9.00"]);
    assert!(p.load().contains("saldo: 3 Zeilen (vorher 3), unverändert"));

    // An empty value would never be new.
    s.sql("INSERT INTO buchung VALUES ('d', 1, NULL)");
    p.fails(&["ausfuehren", "PROJEKT"], "ist aber in manchen Zeilen leer");
    s.sql("DELETE FROM buchung WHERE zeit IS NULL");

    // Another description reads the source anew, as long as it still has everything.
    s.sql("ALTER TABLE buchung ADD beleg int; UPDATE buchung SET beleg = 7");
    let with_more = format!("neu_ab: zeit\n{FIELDS}  beleg: ganzzahl\n");
    postings(&p, &with_more);
    assert!(p.load().contains("neu aus der Quelle gelesen"));
    assert_eq!(p.query("SELECT COUNT(*), SUM(beleg), MIN(ladung) FROM buchung_roh"), ["6|42|3"]);
    assert_eq!(sums(), ["a|3.00", "b|12.00", "c|9.00"]);
    s.sql("DELETE FROM buchung WHERE konto = 'b'");
    p.load();
    assert_eq!(sums(), ["a|3.00", "b|12.00", "c|9.00"], "what is deleted stays");
    p.fails(&["ausfuehren", "PROJEKT", "--neu"], "reicht nur noch bis 2027-01-05 10:51:00 zurück");
    assert_eq!(p.query("SELECT COUNT(*) FROM buchung_roh"), ["6"]);
    p.fails(&["ausfuehren", "PROJEKT", "--neu", "--verwerfen"], "gehört nur zu --tabelle");
    p.fails(&["ausfuehren", "PROJEKT", "--tabelle", "buchung", "--verwerfen"], "nur bei Tabellen mit 'neu_ab'");
    p.ok(&["vorschau", "PROJEKT", "--tabelle", "buchung_roh", "--verwerfen"]);
    assert_eq!(p.query("SELECT COUNT(*) FROM buchung_roh"), ["6"]);
    assert!(p.ok(&["ausfuehren", "PROJEKT", "--tabelle", "buchung_roh", "--verwerfen"]).contains("(vorher 6)"));
    assert_eq!(sums(), ["a|3.00", "c|9.00"]);
    s.sql("INSERT INTO buchung VALUES ('e', 2, '2027-01-05 10:00+00', 7)");
    p.ok(&["ausfuehren", "PROJEKT", "--neu"]);
    assert_eq!(sums(), ["a|3.00", "c|9.00", "e|2.00"]);
}

#[test]
fn values_arrive_as_they_are_and_nothing_is_changed_there() {
    let Some(s) = Server::start("values") else { return };
    s.sql("CREATE DOMAIN geld AS numeric(18,4);
        CREATE TABLE buchung (konto text, betrag geld, zeit timestamp, tag date, ja boolean, zahl bigint, x double precision);
        INSERT INTO buchung VALUES (E'a\\tb\\\\N\\n\"c\"', 1.2500, '2027-01-05 01:02:03.000004', '2020-02-29', true, 9223372036854775807, 1e-7),
          ('', -0.0100, NULL, NULL, false, -1, 0.1), (NULL, NULL, NULL, NULL, NULL, NULL, NULL);
        CREATE FUNCTION public.schreibt() RETURNS int LANGUAGE sql SECURITY DEFINER AS 'INSERT INTO buchung VALUES (''z''); SELECT 1';
        GRANT SELECT ON buchung TO leser");
    let p = Project::new("values");
    p.ok(&["quelle", "PROJEKT", "fibu", &s.address("127.0.0.1")]);
    let all = format!("{FIELDS}  tag: datum\n  ja: ja_nein\n  zahl: ganzzahl\n  x: gleitkomma\n");
    postings(&p, &all);
    p.write("umrechnungen/saldo.sql", "SELECT konto, SUM(betrag) AS betrag FROM buchung_roh WHERE konto IS NOT NULL GROUP BY konto");
    p.load();
    assert_eq!(p.query("SELECT konto, betrag, zeit, tag, ja, zahl, x FROM buchung_roh WHERE zahl < 0 OR zahl IS NULL OR konto = 'a\tb\\N\n\"c\"' ORDER BY zahl DESC"), [
        "a|b\\N", "\"c\"|1.25|2027-01-05 01:02:03.000004|2020-02-29|true|9223372036854775807|1e-7",
        "|-0.01|NULL|NULL|false|-1|0.1",
        "NULL|NULL|NULL|NULL|NULL|NULL|NULL",
    ]);

    // Whoever writes an address into the model does not find it in messages.
    let raw = p.read("tabellen/buchung_roh.yaml");
    p.write("tabellen/buchung_roh.yaml", &raw.replace("quelle: fibu", "quelle: \"postgresql://a:streng@b/c\""));
    let e = p.app(&["pruefen", "PROJEKT"]).unwrap_err();
    assert!(e.contains("jssdb app quelle") && !e.contains("streng"), "{e}");
    p.write("tabellen/buchung_roh.yaml", &raw);
    p.write("abfragen/b.sql", "SELECT *\nFROM buchungen");
    p.fails(&["ausfuehren", "PROJEKT"], "abfragen/b.sql:2: die Datenbank meldet: relation \"buchungen\" does not exist");
    p.write("abfragen/b.sql", "SELECT konto, betrag FROM buchung");
    p.fails(&["ausfuehren", "PROJEKT"], "die Spalte \"zeit\" fehlt im Ergebnis");
    p.write("abfragen/b.sql", "SELECT b.*, schreibt() AS y FROM buchung b");
    p.fails(&["ausfuehren", "PROJEKT"], "read-only transaction");
    p.write("abfragen/b.sql", "SELECT 1; COMMIT; DROP TABLE buchung");
    p.fails(&["ausfuehren", "PROJEKT"], "multiple commands");
    p.write("abfragen/b.sql", "SELECT 1) AS q) TO STDOUT; --");
    p.fails(&["ausfuehren", "PROJEKT"], "syntax error");

    p.write("abfragen/b.sql", "SELECT * FROM buchung");
    s.sql("UPDATE buchung SET betrag = 0.001 WHERE konto = ''");
    p.fails(&["ausfuehren", "PROJEKT"], "Quelle 'fibu', abfragen/b.sql: Zeile ");
    postings(&p, &format!("falsche_zeilen: aussortieren\n{all}"));
    p.write("umrechnungen/saldo.sql", "SELECT konto, SUM(betrag) AS betrag FROM buchung_roh WHERE konto IS NOT NULL GROUP BY konto");
    assert!(p.load().contains("1 von 3 Zeilen aussortiert"));
    assert_eq!(p.query("SELECT spalte, wert FROM plattform_fehler"), ["betrag|0.001"]);
    s.sql("UPDATE buchung SET betrag = 3 WHERE konto = ''");
    p.load();
    assert!(p.query("SELECT spalte, wert FROM plattform_fehler").is_empty());
    assert_eq!(s.client().query_one("SELECT count(*) FROM buchung", &[]).unwrap().get::<_, i64>(0), 3);

    // Rows of a file are not replaced by those of a source.
    let file = Project::new("values-file");
    postings(&file, "");
    file.write("daten/b.csv", "konto,betrag\na,1\n");
    file.write("tabellen/buchung_roh.yaml", "tabelle: buchung_roh\nart: rohdaten\ndatei: daten/b.csv\nfelder:\n  konto: text\n  betrag: dezimal(15,2)\n");
    file.load();
    file.ok(&["quelle", "PROJEKT", "fibu", &s.address("127.0.0.1")]);
    postings(&file, FIELDS);
    file.fails(&["ausfuehren", "PROJEKT"], "Lieferungen aus einer Datei");
}

/// Tables as the replication server of SAP can write them: a row that was deleted stays and says so.
/// The names of its columns are up to whoever sets it up.
#[test]
fn replicated_tables_say_what_was_deleted() {
    let Some(s) = Server::start("replicated") else { return };
    s.sql("CREATE TABLE vbap (vbeln varchar(10), posnr varchar(6), netwr numeric(15,2), \"ZZSLTFLAG\" varchar(1), \"ZZSLTTIMESTAMP\" numeric(15,0), PRIMARY KEY (vbeln, posnr));
        INSERT INTO vbap VALUES ('0000000001', '000010', 10.5, 'I', 20261231080000), ('0000000001', '000020', 20, 'I', 20261231080000), ('0000000002', '000010', 5, NULL, 20261231080000);
        CREATE TABLE likp (vbeln varchar(10) PRIMARY KEY, btgew numeric(15,3), \"IUUC_OPERATION\" varchar(1), \"ZZSLT_TSTMP\" numeric(21,7));
        INSERT INTO likp VALUES ('0000000001', 1.5, 'I', 20261231080000.1234567), ('0000000002', 2.5, 'D', 20261231080000.1234567);
        CREATE TABLE konto (nr varchar(10) PRIMARY KEY, \"OPERATOR\" varchar(1), betrag numeric(15,2));
        INSERT INTO konto VALUES ('1', 'I', 1), ('2', 'X', 2);
        GRANT SELECT ON vbap, likp, konto TO leser;");
    let p = Project::new("replicated");
    p.ok(&["quelle", "PROJEKT", "slt", &s.address("127.0.0.1")]);
    let said = p.ok(&["vorschlag", "PROJEKT", "vbap", "--quelle", "slt"]);
    assert!(said.contains("Sagt die Spalte ZZSLTFLAG, ob") && said.contains("Setzt die Replikation ZZSLTTIMESTAMP bei jeder Änderung neu"), "{said}");
    assert!(!p.0.join("merkmale/zzsltflag.yaml").exists());
    p.load();
    let now = "SELECT vbeln, posnr, netwr FROM vbap ORDER BY vbeln, posnr";
    assert_eq!(p.query(now), ["0000000001|000010|10.50", "0000000001|000020|20.00", "0000000002|000010|5.00"]);
    s.sql("UPDATE vbap SET netwr = 11, \"ZZSLTFLAG\" = 'U', \"ZZSLTTIMESTAMP\" = 20261231090000 WHERE posnr = '000010' AND vbeln = '0000000001';
        UPDATE vbap SET \"ZZSLTFLAG\" = 'D', \"ZZSLTTIMESTAMP\" = 20261231090001 WHERE posnr = '000020';");
    let out = p.load();
    assert!(out.contains("neu ab"), "{out}");
    assert_eq!(p.query(now), ["0000000001|000010|11.00", "0000000002|000010|5.00"]);
    // The same key can come back.
    s.sql("UPDATE vbap SET netwr = 7, \"ZZSLTFLAG\" = 'I', \"ZZSLTTIMESTAMP\" = 20261231100000 WHERE posnr = '000020'");
    p.load();
    assert_eq!(p.query(now), ["0000000001|000010|11.00", "0000000001|000020|7.00", "0000000002|000010|5.00"]);

    // A time that is too long for a number here, so each run reads all.
    let said = p.ok(&["vorschlag", "PROJEKT", "likp", "--quelle", "slt"]);
    assert!(said.contains("Wandle ZZSLT_TSTMP in der Abfrage"), "{said}");
    p.load();
    assert_eq!(p.query("SELECT vbeln FROM likp"), ["0000000001"]);
    // Other columns with letters are no such thing.
    p.ok(&["vorschlag", "PROJEKT", "konto", "--quelle", "slt"]);
    assert!(!p.read("tabellen/konto.yaml").contains("geloescht"));
}

#[test]
fn other_computers_must_prove_who_they_are() {
    let Some(s) = Server::start("tls") else { return };
    let issue = |names: Vec<String>| {
        let mut ca = rcgen::CertificateParams::new(Vec::new()).unwrap();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let ca_pem = ca.self_signed(&ca_key).unwrap().pem();
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(names).unwrap().signed_by(&key, &rcgen::Issuer::new(ca, ca_key)).unwrap();
        (ca_pem, cert.pem(), key.serialize_pem())
    };
    let p = Project::new("tls");
    // Counts as another computer.
    let at = s.address("127.0.0.2");
    p.fails(&["quelle", "PROJEKT", "fibu", &at], "server does not support TLS");

    let (ca, cert, key) = issue(vec!["127.0.0.2".into()]);
    fs::write(s.dir.join("data/server.crt"), cert).unwrap();
    let key_file = s.dir.join("data/server.key");
    fs::write(&key_file, key).unwrap();
    #[cfg(unix)]
    {
        fs::set_permissions(&key_file, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let owner = fs::metadata(s.dir.join("data")).unwrap();
        std::os::unix::fs::chown(&key_file, Some(std::os::unix::fs::MetadataExt::uid(&owner)), None).unwrap();
    }
    s.append("postgresql.conf", "ssl = on\n");
    s.control(&["restart", "-w", "-m", "fast"]);

    p.fails(&["quelle", "PROJEKT", "fibu", &at], "certificate");
    let file = |name: &str, pem: &str| {
        let path = s.dir.join(name);
        fs::write(&path, pem).unwrap();
        path.display().to_string()
    };
    p.fails(&["quelle", "PROJEKT", "fibu", &at, "--ca", &file("other.pem", &issue(Vec::new()).0)], "certificate");
    p.fails(&["quelle", "PROJEKT", "fibu", &at, "--ca", &file("none.pem", "x")], "kein Zertifikat");
    let ca = file("ca.pem", &ca);
    p.ok(&["quelle", "PROJEKT", "fibu", &at, "--ca", &ca]);
    // It was copied.
    fs::remove_file(ca).unwrap();
    postings(&p, "felder:\n  konto: text\n  betrag: dezimal(15,2)\n");
    p.write("abfragen/b.sql", "SELECT ssl::text AS konto, 1 AS betrag FROM pg_stat_ssl WHERE pid = pg_backend_pid()");
    p.load();
    assert_eq!(p.query("SELECT konto FROM saldo"), ["true"]);
    p.ok(&["quelle", "PROJEKT", "fibu", &at, "--unverschluesselt"]);
    assert!(p.ok(&["quelle", "PROJEKT"]).ends_with("(unverschlüsselt)\n"));
    p.load();
    assert_eq!(p.query("SELECT konto FROM saldo"), ["false"]);
}

#[test]
fn numbers_in_a_text_column_do_not_hide_new_rows() {
    let Some(s) = Server::start("text") else { return };
    s.sql("CREATE TABLE buchung (nr varchar(10), konto text, betrag numeric(15,2)); GRANT SELECT ON buchung TO leser;
        INSERT INTO buchung VALUES ('8', 'a', 1), ('9', 'a', 1)");
    let p = Project::new("text");
    p.ok(&["quelle", "PROJEKT", "fibu", &s.address("localhost")]);
    postings(&p, "neu_ab: nr\nfelder:\n  nr: ganzzahl\n  konto: text\n  betrag: dezimal(15,2)\n");
    // As texts, '10' comes before '9'.
    let first = p.app(&["ausfuehren", "PROJEKT"]);
    s.sql("INSERT INTO buchung VALUES ('10', 'a', 5)");
    let second = p.app(&["ausfuehren", "PROJEKT"]);
    for run in [first, second] {
        assert!(run.as_ref().is_err_and(|e| e.contains("'neu_ab' geht nicht mit der Spalte \"nr\"")), "{run:?}");
    }
    p.write("abfragen/b.sql", "SELECT nr::bigint AS nr, konto, betrag FROM buchung");
    p.load();
    s.sql("INSERT INTO buchung VALUES ('11', 'a', 7)");
    p.load();
    assert_eq!(p.query("SELECT betrag FROM saldo"), ["14.00"]);
}

/// PostgreSQL once more, but through its ODBC driver, whose name is in `JSSDB_ODBC_POSTGRES`.
/// It stands for all databases that have only such a driver.
#[test]
fn odbc_drivers_are_sources_too() {
    let Ok(driver) = std::env::var("JSSDB_ODBC_POSTGRES") else {
        eprintln!("SKIPPED: JSSDB_ODBC_POSTGRES does not name an ODBC driver for PostgreSQL");
        return;
    };
    let Some(s) = Server::start("odbc") else { return };
    s.sql(SHOP);
    s.sql("CREATE TABLE buchung (nr bigint, konto text, betrag numeric(15,2), zeit timestamp, kurs float8, r real);
        INSERT INTO buchung SELECT n, 'Größe 😀 ' || n, n / 4.0, timestamp '2027-01-01 10:00:00.123456' + n * interval '1 minute', n / 8.0, 0.1 FROM generate_series(1, 2500) n;
        INSERT INTO buchung VALUES (2501, repeat('ä', 50000), NULL, '2027-03-01', NULL, NULL); GRANT ALL ON buchung TO leser");
    let p = Project::new("odbc");
    let address = format!("odbc:Driver={{{driver}}};Server=127.0.0.1;Port={};Database=postgres;UID=leser", s.port);
    p.fails(&["quelle", "PROJEKT", "erp", &format!("{address};PWD=x")], "Passwort gehört nicht in die Adresse");
    p.fails(&["quelle", "PROJEKT", "erp", "odbc:Driver={gibt es nicht}"], &driver);
    p.fails(&["quelle", "PROJEKT", "erp", &address, "--unverschluesselt"], "gelten nicht für ODBC");
    assert!(p.ok(&["quelle", "PROJEKT", "erp", &address]).contains("entscheidet hier der ODBC-Treiber"));
    let tables = p.ok(&["quelle", "PROJEKT", "erp"]);
    assert!(tables.contains("laden.Auftrag\n") && !tables.contains("pg_catalog"), "{tables}");

    p.ok(&["vorschlag", "PROJEKT", "laden.Auftrag", "--quelle", "erp"]);
    let raw = p.read("tabellen/auftrag_roh.yaml");
    assert!(raw.contains("betrag: {typ: \"dezimal(15,2)\", spalte: \"Betrag €\"}") && raw.contains("tag: {typ: \"datum\""), "{raw}");
    assert!(p.read("tabellen/auftrag.yaml").contains("schluessel: [id]"));
    p.load();
    assert_eq!(p.query("SELECT id, kunde, tag, betrag FROM auftrag ORDER BY id"),
        ["1|0010|2027-01-05|10.50", "2|0020|2027-01-06|1234.00", "3|0010|2027-02-01|NULL"]);
    assert!(p.load().contains("auftrag_roh: 3 Zeilen (vorher 3), die Quelle ist unverändert"));

    // As SAP systems name them.
    s.sql("CREATE TABLE \"/BIC/AZSALES2\" (\"/BIC/ZKUNDE\" varchar(10) PRIMARY KEY, \"AMOUNT\" numeric(17,2)); GRANT SELECT ON \"/BIC/AZSALES2\" TO leser;
        INSERT INTO \"/BIC/AZSALES2\" VALUES ('0000000010', 5.5)");
    p.ok(&["vorschlag", "PROJEKT", "/BIC/AZSALES2", "--quelle", "erp"]);
    p.load();
    assert_eq!(p.query("SELECT bic_zkunde, amount FROM azsales2"), ["0000000010|5.50"]);

    // Fetched in blocks without the long texts, and one by one with them.
    let fields = "  nr: ganzzahl\n  betrag: dezimal(15,2)\n  zeit: zeitpunkt\n  kurs: gleitkomma\n  r: gleitkomma\n";
    p.write("tabellen/b_roh.yaml", &format!("tabelle: b_roh\nart: rohdaten\nquelle: erp\nabfrage: abfragen/b.sql\nneu_ab: zeit\nfelder:\n{fields}"));
    p.write("tabellen/t_roh.yaml", "tabelle: t_roh\nart: rohdaten\nquelle: erp\nabfrage: abfragen/b.sql\nfelder:\n  nr: ganzzahl\n  konto: text\n");
    let good = "SELECT * FROM buchung -- );\n".replace(';', "");
    p.write("abfragen/b.sql", &good);
    p.load();
    assert_eq!(p.query("SELECT COUNT(*), SUM(betrag), SUM(kurs), MIN(r), MIN(zeit) FROM b_roh"), ["2501|781562.50|390781.25|0.1|2027-01-01 10:01:00.123456"]);
    assert_eq!(p.query("SELECT konto FROM t_roh WHERE nr = 7"), ["Größe 😀 7"]);
    assert_eq!(p.query("SELECT konto FROM t_roh WHERE nr = 2501"), ["ä".repeat(50000)]);
    // Only thousandths are asked for, but nothing comes twice.
    s.sql("DELETE FROM buchung WHERE nr = 2501; INSERT INTO buchung (nr, zeit) VALUES (2600, '2027-03-01 00:00:00.000900')");
    assert!(p.load().contains("b_roh: 2502 Zeilen (vorher 2501)"));
    s.sql("INSERT INTO buchung (nr, zeit) VALUES (2601, '2027-03-01 00:00:00.000100'), (2602, '2027-03-01 00:00:00.000900')");
    assert!(p.load().contains("b_roh: 2503 Zeilen (vorher 2502)"));
    assert!(p.load().contains("nichts Neues in der Quelle"));

    // Whoever writes a model can only read.
    for bad in ["SELECT 1 AS nr; DELETE FROM buchung", "SELECT 1 AS nr) q; DELETE FROM buchung; SELECT * FROM (SELECT 1 AS nr", "DELETE FROM buchung",
        "SELECT 1 AS nr) q WHERE 1 = 0 UNION SELECT * FROM (SELECT 1 AS nr"] {
        p.write("abfragen/b.sql", bad);
        p.fails(&["ausfuehren", "PROJEKT"], "abfragen/b.sql");
    }
    assert_eq!(s.client().query_one("SELECT COUNT(*) FROM buchung", &[]).unwrap().get::<_, i64>(0), 2503);
}

/// A MySQL or MariaDB that runs already, such as
/// `Driver={MariaDB Unicode};Server=127.0.0.1;Port=3306;UID=root;PWD=root`. Uses a database `jssdb_test` of its own.
#[test]
fn mysql_is_a_source() {
    let Ok(all) = std::env::var("JSSDB_ODBC_MYSQL") else {
        eprintln!("SKIPPED: JSSDB_ODBC_MYSQL does not name a MySQL");
        return;
    };
    let (address, password) = all.split_once(";PWD=").unwrap();
    let admin = jssdb_odbc::Connection::new(&all, 15).unwrap();
    let sql = |text: &str| admin.execute(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    sql("DROP DATABASE IF EXISTS jssdb_test");
    sql("CREATE DATABASE jssdb_test CHARACTER SET utf8mb4");
    sql("CREATE TABLE jssdb_test.`Auf trag` (`Auftrags-Nr` INT, pos SMALLINT UNSIGNED, kunde VARCHAR(20), betrag DECIMAL(15,2), \
         geaendert DATETIME(6), bild VARBINARY(10), zeichen BIT(8), PRIMARY KEY (`Auftrags-Nr`, pos))");
    sql("INSERT INTO jssdb_test.`Auf trag` VALUES (1, 1, 'Größe 😀', 10.5, '2027-01-01 10:00:00.0001', x'00FF1020', b'10100101'), \
         (1, 2, 'K2', -3, '2027-01-01 10:00:00.0009', NULL, NULL)");
    let p = Project::new("mysql");
    let app = |args: &[&str]| p.run(password, &[&["app"], args].concat()).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    app(&["quelle", "PROJEKT", "erp", &format!("odbc:{address}")]);
    let tables = app(&["quelle", "PROJEKT", "erp"]);
    assert!(tables.contains("jssdb_test.\"Auf trag\"\n") && !tables.contains("performance_schema"), "{tables}");

    // The driver of MariaDB does not find the key itself if the server is a MySQL.
    let said = app(&["vorschlag", "PROJEKT", "jssdb_test.Auf trag", "--quelle", "erp"]);
    assert!(!said.contains("keinen eindeutigen Schlüssel"), "{said}");
    assert!(p.read("tabellen/auf_trag.yaml").contains("schluessel: [auftrags_nr, pos]"));
    let raw = p.read("tabellen/auf_trag_roh.yaml");
    assert!(raw.contains("betrag: {typ: \"dezimal(15,2)\"") && raw.contains("geaendert: {typ: \"zeitpunkt\""), "{raw}");
    p.write("tabellen/auf_trag_roh.yaml", &raw.replace("felder:", "neu_ab: geaendert\nfelder:"));
    app(&["ausfuehren", "PROJEKT"]);
    assert_eq!(p.query("SELECT pos, kunde, betrag, geaendert, bild, zeichen FROM auf_trag_roh ORDER BY pos"),
        ["1|Größe 😀|10.50|2027-01-01 10:00:00.0001|00FF1020|A5", "2|K2|-3.00|2027-01-01 10:00:00.0009|NULL|NULL"]);
    sql("INSERT INTO jssdb_test.`Auf trag` (`Auftrags-Nr`, pos, geaendert) VALUES (2, 1, '2027-01-01 10:00:00.0002'), (2, 2, '2027-01-02')");
    assert!(app(&["ausfuehren", "PROJEKT"]).contains("auf_trag_roh: 3 Zeilen (vorher 2)"));
    assert!(app(&["ausfuehren", "PROJEKT"]).contains("nichts Neues in der Quelle"));

    // Names that differ only in capitals.
    sql("CREATE TABLE jssdb_test.Kunde (gross INT PRIMARY KEY)");
    sql("CREATE TABLE jssdb_test.kunde (klein INT PRIMARY KEY)");
    app(&["vorschlag", "PROJEKT", "jssdb_test.Kunde", "--quelle", "erp", "--name", "kunde_a"]);
    app(&["vorschlag", "PROJEKT", "jssdb_test.kunde", "--quelle", "erp", "--name", "kunde_b"]);
    assert!(p.read("abfragen/kunde_a_roh.sql").contains("`gross`") && p.read("abfragen/kunde_b_roh.sql").contains("`klein`"));

    // Several blocks of rows, where a value follows at the place of a NULL in the block before.
    let p = Project::new("mysql-blocks");
    let app = |args: &[&str]| p.run(password, &[&["app"], args].concat()).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    sql("CREATE TABLE jssdb_test.viele (nr INT PRIMARY KEY, b BIT(1), t TINYINT, f DOUBLE, d DATE, z DATETIME, v VARBINARY(4))");
    for block in 0..3 {
        let rows = (0..1000).map(|i| {
            let nr = block * 1000 + i;
            if (i + block) % 3 == 0 { format!("({nr}, NULL, NULL, NULL, NULL, NULL, NULL)") } else { format!("({nr}, b'1', 1, 1, '2027-01-01', '2027-01-01', x'01')") }
        });
        sql(&format!("INSERT INTO jssdb_test.viele VALUES {}", rows.collect::<Vec<_>>().join(", ")));
    }
    app(&["quelle", "PROJEKT", "erp", &format!("odbc:{address}")]);
    app(&["vorschlag", "PROJEKT", "jssdb_test.viele", "--quelle", "erp"]);
    app(&["ausfuehren", "PROJEKT"]);
    assert_eq!(p.query("SELECT COUNT(*), COUNT(b), COUNT(t), COUNT(f), COUNT(d), COUNT(z), COUNT(v) FROM viele_roh"), ["3000|2000|2000|2000|2000|2000|2000"]);
    sql("DROP DATABASE jssdb_test");
}

/// An Oracle that runs already, as `Driver=/PATH/libsqora.so.23.1;DBQ=127.0.0.1:1521/FREEPDB1;UID=erp;PWD=erp`.
/// Not in the GitHub checks, because whoever uses it has to accept Oracle's license. The user may create
/// tables and has none of these names.
#[test]
fn oracle_is_a_source() {
    let Ok(all) = std::env::var("JSSDB_ODBC_ORACLE") else {
        eprintln!("SKIPPED: JSSDB_ODBC_ORACLE does not name an Oracle");
        return;
    };
    let (address, password) = all.split_once(";PWD=").unwrap();
    let owner = address.split_once("UID=").unwrap().1.to_uppercase();
    let admin = jssdb_odbc::Connection::new(&all, 15).unwrap();
    let sql = |text: &str| admin.execute(text).unwrap_or_else(|e| panic!("{text}: {e:?}"));
    let _ = admin.execute("DROP TABLE \"Jssdb test\"");
    sql("CREATE TABLE \"Jssdb test\" (\"Nr.\" NUMBER(6) PRIMARY KEY, ja BOOLEAN, betrag NUMBER, name VARCHAR2(20), zeit TIMESTAMP(6) WITH TIME ZONE, \
         dauer INTERVAL DAY TO SECOND, lang CLOB)");
    sql("INSERT INTO \"Jssdb test\" VALUES (1, TRUE, 9999999999999999.99, UNISTR('Gr\\00FC\\00DFe \\20AC'), TIMESTAMP '2027-01-01 01:30:00.5 +02:00', \
         INTERVAL '1 02:03:04' DAY TO SECOND, TO_CLOB('x'))");
    sql("INSERT INTO \"Jssdb test\" SELECT 1 + LEVEL, MOD(LEVEL, 2) = 0, -0.25, NULL, NULL, NULL, NULL FROM DUAL CONNECT BY LEVEL < 3000");
    let p = Project::new("oracle");
    let app = |args: &[&str]| p.run(password, &[&["app"], args].concat()).unwrap_or_else(|e| panic!("{args:?}: {e}"));
    app(&["quelle", "PROJEKT", "erp", &format!("odbc:{address}")]);
    assert!(app(&["quelle", "PROJEKT", "erp"]).contains(&format!("{owner}.\"Jssdb test\"\n")));
    // Oracle takes some seconds until it reads a table as of one moment that has just been created.
    let readable = |p: &Project| (0..20).find_map(|_| match p.run(password, &["app", "vorschlag", "PROJEKT", &format!("{owner}.Jssdb test"), "--quelle", "erp"]) {
        Err(e) if e.contains("ORA-01466") => {
            std::thread::sleep(std::time::Duration::from_secs(1));
            None
        }
        done => Some(done.unwrap()),
    }).expect("the table stays unreadable");
    let said = readable(&p);
    assert!(!said.contains("keinen eindeutigen Schlüssel"), "{said}");
    let raw = p.read("tabellen/jssdb_test_roh.yaml");
    p.write("tabellen/jssdb_test_roh.yaml", &raw.replace("betrag: {typ: \"gleitkomma\"", "betrag: {typ: \"dezimal(18,2)\""));
    app(&["ausfuehren", "PROJEKT"]);
    assert_eq!(p.query("SELECT ja, betrag, name, zeit, dauer, lang FROM jssdb_test_roh WHERE nr = 1"),
        ["true|9999999999999999.99|Grüße €|2026-12-31 23:30:00.5|+01 02:03:04.000000|x"]);
    assert_eq!(p.query("SELECT COUNT(*), COUNT(ja), SUM(CASE WHEN ja THEN 1 ELSE 0 END) FROM jssdb_test_roh"), ["3000|3000|1500"]);
    // A key that Oracle does not check is none.
    sql("ALTER TABLE \"Jssdb test\" MODIFY PRIMARY KEY DISABLE");
    sql("INSERT INTO \"Jssdb test\" (\"Nr.\") VALUES (1)");
    let p = Project::new("oracle-key");
    p.run(password, &["app", "quelle", "PROJEKT", "erp", &format!("odbc:{address}")]).unwrap();
    let said = readable(&p);
    assert!(said.contains("keinen eindeutigen Schlüssel"), "{said}");
    sql("DROP TABLE \"Jssdb test\"");
}
