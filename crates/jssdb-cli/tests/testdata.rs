//! Test data on their way from a server to the computer of somebody who develops the model there.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

const MODEL: &str = "
== merkmale/kunde.yaml
merkmal: kunde
typ: ganzzahl
stammdaten: kunden
text: name
== merkmale/name.yaml
merkmal: name
typ: text
== merkmale/ort.yaml
merkmal: ort
typ: text
== merkmale/geboren.yaml
merkmal: geboren
typ: datum
== merkmale/monat.yaml
merkmal: monat
typ: ganzzahl
erlaubt: monate
== merkmale/status.yaml
merkmal: status
typ: text
== tabellen/kunden_roh.yaml
tabelle: kunden_roh
art: rohdaten
datei: daten/kunden.csv
trennzeichen: ';'
felder: {nummer: text, name: text, ort: text, geboren: datum, notiz: text}
== tabellen/kunden.yaml
tabelle: kunden
art: bestand
schluessel: [kunde]
felder: [name, ort, geboren]
aus: umrechnungen/kunden.sql
== umrechnungen/kunden.sql
SELECT CAST(nummer AS BIGINT) AS kunde, name, ort, geboren FROM kunden_roh
== tabellen/auftrag_roh.yaml
tabelle: auftrag_roh
art: rohdaten
datei: daten/auftrag_*.csv
trennzeichen: ';'
felder: {auftrag: text, kunde: ganzzahl, tag: datum, status: text, betrag: 'dezimal(15,2)'}
== tabellen/auftrag.yaml
tabelle: auftrag
art: bewegungen
merkmale: [kunde, monat, status]
kennzahlen: {betrag: 'dezimal(15,2)', offen: ganzzahl}
regeln: {betrag_positiv: betrag > 0}
aus: umrechnungen/auftrag.sql
== umrechnungen/auftrag.sql
SELECT kunde, EXTRACT(YEAR FROM tag) * 100 + EXTRACT(MONTH FROM tag) AS monat, status, betrag, CASE WHEN status = 'OFFEN1' THEN 1 ELSE 0 END AS offen FROM auftrag_roh
== sichten/s.yaml
sicht: s
vereint: [auftrag]
== berichte/umsatz.yaml
bericht: umsatz
sicht: s
zeilen: [kunde]
kennzahlen: [betrag, offen]
== berichte/monate.yaml
bericht: monate
sicht: s
zeilen: [monat]
kennzahlen: [betrag]
== rollen/entwicklung.yaml
rolle: entwicklung
testdaten: ja
== rollen/leser.yaml
rolle: leser
berichte: alle
";

struct Setup {
    dir: PathBuf,
    server: Option<(Child, String)>,
    passwords: Vec<(String, String)>,
}

impl Drop for Setup {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Setup {
    fn new(name: &str, customers: usize) -> Setup {
        let dir = std::env::temp_dir().join(format!("jssdb-testdata-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let s = Setup { dir, server: None, passwords: Vec::new() };
        for part in MODEL.split("\n== ").skip(1) {
            let (file, text) = part.split_once('\n').unwrap();
            s.write(&format!("server/{file}"), text);
            s.write(&format!("pc/{file}"), text);
        }
        let mut people = String::from("nummer;name;ort;geboren;notiz\n");
        for n in 0..customers {
            people += &format!("{:08};Familie Meier{};{};19{}-05-17;Ruft oft an, Tel {n}\n", 4711 + n, "x".repeat(n % 40), ["Bonn", "Kiel-Mitte"][n % 2], 50 + n % 50);
        }
        s.write("server/daten/kunden.csv", &people);
        for year in [2026, 2027] {
            let mut orders = String::from("auftrag;kunde;tag;status;betrag\n");
            for n in 0..customers * 5 {
                orders += &format!("A-{};{};{year}-{:02}-11;{};{}.50\n", year * 100_000 + n, 4711 + n % customers, 1 + n % 12, ["OFFEN1", "ZU"][n % 2], 100 + n);
            }
            s.write(&format!("server/daten/auftrag_{year}.csv"), &orders);
        }
        s
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.dir.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jssdb"));
        c.current_dir(&self.dir).arg("app").args(args);
        c
    }

    fn run(&self, args: &[&str], password: &str) -> Result<String, String> {
        let done = self.command(args).env("JSSDB_PASSWORT", password).stdin(Stdio::null()).output().unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        if done.status.success() { Ok(text(&done.stdout)) } else { Err(text(&done.stderr)) }
    }

    fn ok(&self, args: &[&str]) -> String {
        self.run(args, "").unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn user(&mut self, name: &str, role: &str) {
        let out = self.ok(&["nutzer", "server", name, "--rollen", role]);
        let password = out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap();
        self.passwords.push((name.into(), password.into()));
    }

    fn start(&mut self) {
        let mut child = self.command(&["starten", "server", "--port", "0"]).stdout(Stdio::piped()).spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let url = lines.find_map(|l| l.unwrap().split_whitespace().find(|w| w.starts_with("http://")).map(|w| w.trim_end_matches(['/', '.', ',']).to_string())).unwrap();
        // Nobody reads on, and a closed pipe would be an error there.
        std::thread::spawn(move || lines.for_each(drop));
        self.server = Some((child, url));
    }

    fn stop(&mut self) {
        if let Some((mut child, _)) = self.server.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn fetch(&self, user: &str, more: &[&str]) -> Result<String, String> {
        let url = &self.server.as_ref().unwrap().1;
        let password = &self.passwords.iter().find(|p| p.0 == user).unwrap().1;
        self.run(&[&["testdaten", "pc", url, "--nutzer", user], more].concat(), password)
    }

    /// Preview, and then do it.
    fn agree(&self, user: &str) -> (String, String) {
        let preview = self.fetch(user, &[]).unwrap();
        let print = preview.rsplit("--ja ").next().unwrap().trim().to_string();
        (preview, self.fetch(user, &["--ja", &print]).unwrap())
    }

    /// Rows of the database on the PC, with a space between the values.
    fn query(&self, sql: &str) -> Vec<String> {
        let store = jssdb_persist::Store::open(self.dir.join("pc/datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        r.rows.iter().map(|row| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join(" ")).collect()
    }
}

fn has(text: &str, parts: &[&str]) {
    for p in parts {
        assert!(text.contains(p), "{p}\nis missing in\n{text}");
    }
}

#[test]
fn everything_fits_together_and_nothing_is_recognized() {
    let mut s = Setup::new("fits", 60);
    s.ok(&["ausfuehren", "server"]);
    for (name, role) in [("dora", "entwicklung"), ("leo", "leser"), ("chef", "alles")] {
        s.user(name, role);
    }
    let true_sum: f64 = s.ok(&["bericht", "server", "monate"]).lines().filter(|l| l.starts_with("202")).map(|l| {
        l.split_whitespace().nth(1).unwrap().replace('.', "").replace(',', ".").parse::<f64>().unwrap()
    }).sum();
    s.start();
    assert!(s.fetch("leo", &[]).unwrap_err().contains("testdaten: ja"));

    let preview = s.fetch("dora", &[]).unwrap();
    has(&preview, &["auftrag_roh: 600 von 600 Zeilen\n    ersetzt: auftrag, kunde, status\n    verfälscht: betrag\n    unverändert: tag\n",
        "kunden_roh: 60 von 60 Zeilen\n    ersetzt: nummer, name, ort, notiz\n    nur das Jahr: geboren\n", "--ja "]);
    assert!(!s.dir.join("pc/datenbank").exists() && !preview.contains("Meier"));
    assert!(s.fetch("dora", &["--ja", "0"]).unwrap_err().contains("noch einmal an"));

    let (_, done) = s.agree("dora");
    has(&done, &["Geholt: 660 Zeilen in 2 Tabellen", "auftrag: 600 Zeilen", "Gespeichert."]);
    assert_eq!(s.query("SELECT COUNT(*) FROM auftrag AS a JOIN kunden AS k ON k.kunde = a.kunde"), ["600"]);
    assert_eq!(s.query("SELECT COUNT(*) FROM kunden"), ["60"]);
    assert_eq!(s.query("SELECT COUNT(DISTINCT ort), COUNT(DISTINCT name) FROM kunden"), ["2 40"]);
    // The model asks for this value, so it is still called so. The other one is not.
    assert_eq!(s.query("SELECT SUM(offen) FROM auftrag"), ["300"]);
    assert_eq!(s.query("SELECT COUNT(*) FROM auftrag WHERE status = 'ZU'"), ["0"]);
    assert_eq!(s.query("SELECT COUNT(DISTINCT monat), MIN(monat), MAX(monat) FROM auftrag"), ["24 202601 202712"]);
    assert_eq!(s.query("SELECT MIN(geboren), MAX(geboren), COUNT(DISTINCT geboren) FROM kunden"), ["1950-01-01 1999-01-01 50"]);
    let sum: f64 = s.query("SELECT SUM(betrag) FROM auftrag")[0].parse().unwrap();
    assert!(true_sum > 1000.0 && sum > true_sum * 0.4 && sum < true_sum * 2.3 && (sum - true_sum).abs() > 1.0, "{sum} {true_sum}");
    let all = s.query("SELECT nummer, name, ort, notiz FROM kunden_roh").concat() + &s.query("SELECT auftrag, status, pruefsumme FROM auftrag_roh").concat();
    for secret in ["Meier", "Familie", "Bonn", "Kiel", "Ruft", "A-202600000"] {
        assert!(!all.contains(secret), "{secret}");
    }
    let mine = s.query("SELECT * FROM kunden ORDER BY kunde");
    has(&s.ok(&["testdaten", "pc"]), &["auftrag_roh: Testdaten von http://", "kunden_roh: Testdaten von"]);

    // Work goes on without the files, also with another model.
    has(&s.ok(&["ausfuehren", "pc"]), &["Testdaten vom Server"]);
    s.write("pc/tabellen/kunden_roh.yaml", "tabelle: kunden_roh\nart: rohdaten\ndatei: daten/kunden.csv\nfelder: {nummer: text, name: text, ort: text, geboren: datum, klasse: text}\n");
    has(&s.ok(&["ausfuehren", "pc"]), &["klasse ist in den Testdaten leer"]);
    assert_eq!(s.query("SELECT COUNT(*), COUNT(klasse) FROM kunden_roh"), ["60 0"]);
    s.ok(&["ausfuehren", "pc", "--neu"]);
    // The same values are replaced by the same ones, so that asking often tells nothing more.
    has(&s.agree("chef").1, &["klasse ist leer", "Gespeichert."]);
    assert_eq!(s.query("SELECT * FROM kunden ORDER BY kunde"), mine);

    s.stop();
    has(&s.ok(&["protokoll", "server"]), &["dora: Testdaten geholt, 660 Zeilen", "ersetzt: nummer"]);
    has(&s.ok(&["testdaten", "pc", "--loeschen"]), &["Gelöscht: auftrag_roh, kunden_roh"]);
    assert!(s.run(&["ausfuehren", "pc"], "").unwrap_err().contains("gibt es nicht") || s.run(&["ausfuehren", "pc"], "").unwrap_err().contains("keine Datei"));
    s.write("pc/daten/kunden.csv", "nummer,name,ort,geboren,klasse\n1,Eigen,Hier,2000-02-03,x\n");
    s.write("pc/daten/auftrag_1.csv", "auftrag;kunde;tag;status;betrag\n1;1;2027-01-01;ZU;5.00\n");
    s.ok(&["ausfuehren", "pc"]);
    assert_eq!(s.query("SELECT name, betrag FROM auftrag AS a JOIN kunden AS k ON k.kunde = a.kunde"), ["Eigen 5.00"]);
    // Then they are data of its own, and nobody should lose them by accident.
    s.start();
    has(&s.fetch("chef", &[]).unwrap(), &["Achtung: Das ersetzt hier geladene Daten", "kunden_roh (1 Zeilen)"]);
}

#[test]
fn the_model_says_what_comes_along() {
    let mut s = Setup::new("rules", 400);
    let rules = |s: &Setup, text: &str| s.write("server/testdaten.yaml", text);
    for (text, wrong) in [
        ("hoechstens: 0\n", "testdaten.yaml:1: 'hoechstens'"),
        ("auswahl: {kunde: 0}\n", "ganze Zahl von 1 bis 100"),
        ("auswahl: {kunden: 10}\n", "meinst du 'kunde'?"),
        ("felder: {ort: geheim}\n", "braucht eines davon: ersetzen, verfaelschen, jahr, leer, offen"),
        ("felder: {geboren: ersetzen}\n", "Möglich sind: jahr, leer, offen"),
        ("tabellen: {kunden_roh: {betrag: leer}}\n", "kunden_roh hat kein Feld 'betrag'"),
        ("tabellen: {kunden: leer}\n", "die Rohdaten 'kunden' gibt es nicht"),
        ("tabellen: {kunden_roh: weg}\n", "oder 'leer'"),
    ] {
        rules(&s, text);
        let e = s.run(&["pruefen", "server"], "").unwrap_err();
        assert!(e.contains(wrong), "{text}{e}");
    }
    // The number of a customer is called otherwise in one of the tables. That it is the same thing follows from the model.
    rules(&s, "hoechstens: 2000\nauswahl: {kunde: 20}\nfelder: {ort: offen, betrag: offen}\ntabellen:\n  kunden_roh: {notiz: leer, name: offen}\n");
    s.ok(&["ausfuehren", "server"]);
    s.user("chef", "alles");
    s.start();
    let (preview, _) = s.agree("chef");
    has(&preview, &["höchstens 2000 Zeilen", "    geleert: notiz\n", "    unverändert: name, ort\n", "    unverändert: tag, betrag\n"]);
    let customers: usize = s.query("SELECT COUNT(*) FROM kunden")[0].parse().unwrap();
    assert!((40..130).contains(&customers), "{customers}"); // Around 80, they are picked at random.
    assert_eq!(s.query("SELECT COUNT(*) FROM auftrag AS a JOIN kunden AS k ON k.kunde = a.kunde"), [(customers * 10).to_string()]);
    assert_eq!(s.query("SELECT COUNT(DISTINCT kunde) FROM auftrag"), [customers.to_string()]);
    assert_eq!(s.query("SELECT DISTINCT ort FROM kunden ORDER BY ort"), ["Bonn", "Kiel-Mitte"]);
    assert_eq!(s.query("SELECT COUNT(notiz) FROM kunden_roh"), ["0"]);

    // Too many rows, and some that are replaced in one place only.
    s.stop();
    rules(&s, "hoechstens: 100\ntabellen:\n  auftrag_roh: {kunde: offen}\n");
    s.ok(&["ausfuehren", "server"]);
    s.start();
    let (preview, done) = s.agree("chef");
    has(&preview, &["auftrag_roh: 100 von 4000 Zeilen", "nur jede 40. Zeile", "'kunde' kommt aus kunden_roh.nummer ersetzt, aus auftrag_roh.kunde unverändert"]);
    has(&done, &["Geholt: 200 Zeilen"]);
    assert_eq!(s.query("SELECT COUNT(DISTINCT ladung) FROM auftrag_roh"), ["2"]);
}

#[test]
fn nothing_can_be_turned_back() {
    let mut s = Setup::new("codebook", 300);
    for (file, text) in [
        // A running number beside the number of a customer, and lists in the order of that number.
        ("merkmale/lfd.yaml", "merkmal: lfd\ntyp: ganzzahl\n"),
        ("merkmale/stelle.yaml", "merkmal: stelle\ntyp: text\n"),
        ("tabellen/anruf_roh.yaml", "tabelle: anruf_roh\nart: rohdaten\ndatei: daten/anruf.csv\ntrennzeichen: ';'\nfelder: {lfd: ganzzahl, kunde: ganzzahl, firma: text, teil: text, mahnung: ja_nein, minuten: 'dezimal(8,2)'}\n"),
        ("tabellen/anruf.yaml", "tabelle: anruf\nart: bewegungen\nmerkmale: [lfd, kunde, stelle]\nkennzahlen: {minuten: 'dezimal(8,2)'}\naus: umrechnungen/anruf.sql\n"),
        ("umrechnungen/anruf.sql", "SELECT lfd, kunde, firma || '-' || teil AS stelle, minuten FROM anruf_roh\n"),
        ("tabellen/stelle_roh.yaml", "tabelle: stelle_roh\nart: rohdaten\ndatei: daten/stelle.csv\nfelder: {stelle: text, geboren: datum, miete: 'dezimal(8,2)'}\n"),
        ("tabellen/stellen.yaml", "tabelle: stellen\nart: bewegungen\nmerkmale: [stelle, geboren]\nkennzahlen: {miete: 'dezimal(8,2)'}\naus: umrechnungen/stellen.sql\n"),
        ("umrechnungen/stellen.sql", "SELECT stelle, geboren, miete FROM stelle_roh WHERE geboren > DATE '1900-01-01'\n"),
    ] {
        s.write(&format!("server/{file}"), text);
        s.write(&format!("pc/{file}"), text);
    }
    let calls: String = (1..=5000).map(|n| format!("{n};{};F{};{};ja;8.00\n", 4711 + n % 300, n % 3, n % 7)).collect();
    s.write("server/daten/anruf.csv", &format!("lfd;kunde;firma;teil;mahnung;minuten\n{calls}"));
    s.write("server/daten/stelle.csv", "stelle,geboren,miete\nF1-2,1980-04-05,8.00\nF2-3,1981-06-07,9.00\n");

    // Whoever is limited must not get everything this way.
    for (limit, text) in [("werte", "werte: {kunde: [4711]}"), ("verborgen", "verborgen: [betrag]")] {
        s.write("server/rollen/eng.yaml", &format!("rolle: eng\ntestdaten: ja\n{text}\n"));
        has(&s.run(&["pruefen", "server"], "").unwrap_err(), &[&format!("'testdaten: ja' passt nicht zu '{limit}'")]);
    }
    fs::remove_file(s.dir.join("server/rollen/eng.yaml")).unwrap();

    s.write("server/testdaten.yaml", "tabellen: {auftrag_roh: leer}\n");
    s.ok(&["ausfuehren", "server"]);
    s.user("chef", "alles");
    s.start();
    let preview = s.fetch("chef", &[]).unwrap();
    has(&preview, &["geleert: mahnung", "nur das Jahr: geboren", "'stelle' entsteht einmal aus firma, teil und einmal fertig aus den Rohdaten"]);
    let code = preview.rsplit("--ja ").next().unwrap().trim().to_string();
    // The code does not hold for a table that was empty in the preview.
    s.stop();
    fs::remove_file(s.dir.join("server/testdaten.yaml")).unwrap();
    s.start();
    assert!(s.fetch("chef", &["--ja", &code]).unwrap_err().contains("noch einmal an"));

    s.agree("chef");
    assert_eq!(s.query("SELECT COUNT(*) FROM anruf AS a JOIN kunden AS k ON k.kunde = a.kunde"), ["5000"]);
    // The n-th row neither has the number that stands for n, nor does that help with the customers.
    let calls: Vec<Vec<i64>> = s.query("SELECT lfd, kunde FROM anruf_roh").iter().map(|r| r.split(' ').map(|n| n.parse().unwrap()).collect()).collect();
    let customers: Vec<i64> = s.query("SELECT kunde FROM kunden_roh AS r JOIN kunden AS k ON k.kunde = CAST(r.nummer AS BIGINT)").iter().map(|n| n.parse().unwrap()).collect();
    let back = |c: i64| calls.iter().position(|r| r[0] == c).map(|i| i as i64 + 1);
    let found = customers.iter().enumerate().filter(|(i, c)| back(**c) == Some(4711 + *i as i64)).count();
    assert!(customers.len() == 300 && found < 5, "{found}");
    // Nor is the n-th call from the customer who made it.
    let second: std::collections::BTreeSet<i64> = (0..5000).step_by(300).map(|i| calls[i][1]).collect();
    assert!(second.len() > 5, "{second:?}");
    // Two figures with the same amount are not the same any more.
    assert_eq!(s.query("SELECT COUNT(*) FROM stelle_roh AS s JOIN anruf_roh AS a ON a.minuten = s.miete"), ["0"]);
}

#[test]
fn hidden_figures_stay_on_the_server() {
    let mut s = Setup::new("hidden", 30);
    for (file, text) in [
        ("tabellen/lohn_roh.yaml", "tabelle: lohn_roh\nart: rohdaten\ndatei: daten/lohn.csv\nfelder: {kunde: ganzzahl, verdienst: 'dezimal(8,2)', satz: 'dezimal(8,2)', stunden: 'dezimal(8,2)', zuschlag: 'dezimal(8,2)'}\n"),
        ("tabellen/lohn.yaml", "tabelle: lohn\nart: bewegungen\nmerkmale: [kunde]\nkennzahlen: {gehalt: 'dezimal(8,2)', zuschlag: 'dezimal(12,2)', stunden: 'dezimal(8,2)'}\naus: umrechnungen/lohn.sql\n"),
        ("umrechnungen/lohn.sql", "SELECT kunde, verdienst AS gehalt, ROUND(satz * stunden, 2) AS zuschlag, stunden FROM lohn_roh\n"),
        ("sichten/l.yaml", "sicht: l\nvereint: [lohn]\n"),
        ("rollen/team.yaml", "rolle: team\nverborgen: [gehalt, zuschlag]\n"),
    ] {
        s.write(&format!("server/{file}"), text);
        s.write(&format!("pc/{file}"), text);
    }
    s.write("server/daten/lohn.csv", "kunde,verdienst,satz,stunden,zuschlag\n4711,4321.00,12.50,8.00,1.00\n4712,5432.00,13.50,7.00,2.00\n");
    s.ok(&["ausfuehren", "server"]);
    s.user("chef", "alles");
    s.start();
    has(&s.agree("chef").0, &["    verfälscht: stunden\n    geleert: verdienst, satz, zuschlag\n", "lohn_roh.verdienst kommt leer mit, weil die Rolle 'team' die Kennzahl 'gehalt' verbirgt"]);
    assert_eq!(s.query("SELECT COUNT(*), COUNT(verdienst), COUNT(satz), COUNT(stunden) FROM lohn_roh"), ["2 0 0 2"]);
    // The model can say that they come along.
    s.stop();
    s.write("server/testdaten.yaml", "felder: {verdienst: verfaelschen}\n");
    s.start();
    s.agree("chef");
    assert_eq!(s.query("SELECT COUNT(verdienst), COUNT(satz) FROM lohn_roh"), ["2 0"]);
}
