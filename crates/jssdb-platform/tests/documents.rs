//! Lights, the single rows behind numbers, and views that people keep: over the web, as the page asks for them.

use jssdb_persist::Store;
use jssdb_platform::{Options, Project};
use serde_json::Value;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-documents-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn write(&self, file: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join("p").join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut out = Vec::new();
        let args: Vec<String> = args.iter().map(|a| if *a == "@p" { self.0.join("p").display().to_string() } else { a.to_string() }).collect();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
    fn ok(&self, args: &[&str]) -> String {
        self.app(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
    /// Start the platform. With users, the cookie of each.
    fn serve(&self, users: &[(&str, &str)]) -> (SocketAddr, Vec<String>) {
        let passwords: Vec<_> = users.iter().map(|(name, roles)| {
            let out = self.ok(&["nutzer", "@p", name, "--rollen", roles]);
            out.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string()
        }).collect();
        let root = self.0.join("p");
        let (store, project) = (Store::open(root.join("datenbank")).unwrap(), Project::read(&root).unwrap().0);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()));
        let sessions = users.iter().zip(passwords).map(|((name, _), password)| {
            let answer = request(addr, "POST", "/api/anmelden", "", &format!("name={name}&passwort={password}")).1;
            answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).unwrap().split(';').next().unwrap().to_string()
        }).collect();
        (addr, sessions)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn request(addr: SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> (String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut answer = Vec::new();
    s.read_to_end(&mut answer).unwrap();
    let answer = String::from_utf8_lossy(&answer).into_owned();
    (answer[9..12].to_string(), answer)
}

/// The answer as JSON, or the status and the message.
fn ask(addr: SocketAddr, cookie: &str, path: &str) -> Result<Value, String> {
    let (status, text) = request(addr, "GET", path, cookie, "");
    let body = text.split_once("\r\n\r\n").unwrap().1;
    if status == "200" { Ok(serde_json::from_str(body).unwrap_or_else(|e| panic!("{path}: {e}\n{body}"))) } else { Err(format!("{status} {body}")) }
}

fn number(text: &str) -> Option<f64> {
    text.split(' ').next()?.replace('.', "").replace(',', ".").parse().ok()
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap()
}

/// Numbers that look random and are the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % sides
    }
    fn one<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.roll(of.len() as u64) as usize]
    }
}

fn bookings(name: &str, rows: &str) -> Folder {
    let f = Folder::new(name);
    f.write("daten/b.csv", format!("beleg,konto,region,produkt,monat,waehrung,betrag,menge\n{rows}"));
    f.write("tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\ndatei: daten/b.csv\nfelder: {beleg: ganzzahl, konto: ganzzahl, region: text, produkt: text, monat: ganzzahl, waehrung: text, betrag: \"dezimal(15,2)\", menge: ganzzahl}\n");
    f.write("tabellen/b.yaml", "tabelle: b\nart: bewegungen\nmerkmale: [beleg, konto, region, produkt, monat, waehrung]\nkennzahlen:\n  betrag: {typ: \"dezimal(15,2)\", bezeichnung: Betrag}\n  menge: {typ: ganzzahl}\n  wert: {typ: \"dezimal(15,2)\", einheit: {merkmal: waehrung}}\naus: umrechnungen/b.sql\n");
    f.write("umrechnungen/b.sql", "SELECT beleg, konto, region, produkt, monat, waehrung, betrag, menge, betrag AS wert FROM b_roh");
    for (n, ty) in [("beleg", "ganzzahl"), ("konto", "ganzzahl"), ("monat", "ganzzahl"), ("region", "text"), ("produkt", "text"), ("waehrung", "text")] {
        f.write(&format!("merkmale/{n}.yaml"), format!("merkmal: {n}\ntyp: {ty}\n"));
    }
    f.write("sichten/s.yaml", "sicht: s\nvereint: [b]\n");
    f
}

const STATEMENT: &str = "struktur: guv\nbezeichnung: Ergebnis\neinzeln: konto\nzeilen:
  umsatz: {auswahl: {konto: {von: 40, bis: 49}}, vorzeichen: umgekehrt, ampel: {gruen_ab: 1000}}
  davon: {auswahl: [{konto: 41, region: Nord}, {konto: 42}]}
  kosten: {auswahl: [{konto: 50}, {konto: 51}], ampel: {gruen_bis: 100, gelb_bis: 2000}}
  ergebnis: {formel: umsatz - kosten}\n";

#[test]
fn the_rows_behind_every_number_add_up_to_it() {
    let mut dice = Dice(0x9e37_79b9_7f4a_7c15);
    let mut rows = String::new();
    for n in 0..240 {
        let (account, region, product) = (dice.one(&["40", "41", "42", "50", "51", "60", ""]), dice.one(&["Nord", "Süd", "West", ""]), dice.one(&["A", "B", "C", "D", "E", ""]));
        let (month, currency) = (dice.one(&["202701", "202702", "202703"]), dice.one(&["EUR", "USD", ""]));
        let amount = if dice.roll(12) == 0 { String::new() } else { format!("{}.{:02}", dice.roll(4000) as i64 - 1500, dice.roll(100)) };
        rows += &format!("{n},{account},{region},{product},{month},{currency},{amount},{}\n", if dice.roll(6) == 0 { String::new() } else { dice.roll(90).to_string() });
    }
    let f = bookings("random", &rows);
    f.write("strukturen/guv.yaml", STATEMENT);
    f.write("hierarchien/baum.yaml", "hierarchie: baum\nmerkmal: produkt\nbaum:\n  Alles:\n    - Oben: [A, B]\n    - C\n  Nichts: [Z]\n");
    const REPORTS: usize = 30;
    for n in 0..REPORTS {
        let mut left = vec!["konto", "region", "monat", "baum", "guv", "produkt", "waehrung"];
        let mut take = |dice: &mut Dice| {
            let got = left.remove(dice.roll(left.len() as u64) as usize);
            // One after the other would be the same Merkmal twice.
            left.retain(|l| !matches!((got, *l), ("baum", "produkt") | ("produkt", "baum") | ("guv", "konto") | ("konto", "guv") | ("baum", "guv") | ("guv", "baum")));
            got
        };
        let lines: Vec<&str> = (0..=dice.roll(2)).map(|_| take(&mut dice)).collect();
        let mut yaml = format!("bericht: r{n}\nsicht: s\nzeilen: [{}]\nkennzahlen: [betrag, menge, wert]\nbelege: [beleg, konto, region, produkt, monat]\n", lines.join(", "));
        let column = match dice.roll(2) {
            // Both orders of their own at once, one in the lines and one in the columns.
            0 if lines.contains(&"baum") && dice.roll(2) == 0 => Some("guv"),
            // A hierarchy cannot stand there.
            0 => Some(take(&mut dice)).filter(|c| *c != "baum"),
            _ => None,
        };
        yaml += &column.map_or(String::new(), |c| format!("spalten: {c}\n"));
        if dice.roll(2) == 0 {
            yaml += "zwischensummen: ja\n";
        }
        if !yaml.contains("guv") && !yaml.contains("baum") && dice.roll(2) == 0 {
            yaml += "sortierung: {nach: betrag, richtung: absteigend, hoechstens: 2}\n";
        }
        if dice.roll(3) == 0 {
            yaml += "filter: {region: [Nord, West]}\n";
        }
        let own = |t: &&str| ["baum", "guv"].contains(t);
        let running = if column.as_ref().or(lines.last()).is_some_and(own) { "" } else { ", bisher: {kumuliert: betrag}" };
        yaml += &format!("berechnet: {{preis: {{formel: betrag / menge}}{running}}}\n");
        if !yaml.contains("guv") {
            yaml += "ampeln: {betrag: {gruen_ab: 1000, gelb_ab: 0, summen: ja}}\n";
        }
        f.write(&format!("berichte/r{n}.yaml"), yaml);
    }
    f.ok(&["ausfuehren", "@p"]);
    let (addr, _) = f.serve(&[]);
    let (mut opened, mut closed, mut lit) = (0, 0, 0);
    for n in 0..REPORTS {
        let yaml = fs::read_to_string(f.0.join(format!("p/berichte/r{n}.yaml"))).unwrap();
        let name = format!("r{n}");
        let r = ask(addr, "", &format!("/api/bericht?name={name}")).unwrap_or_else(|e| panic!("{e}\n{yaml}"));
        let open = r["belege"]["zellen"].as_array().unwrap();
        let without: Vec<u64> = r["belege"]["ohne"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap()).collect();
        let figures: Vec<&str> = r["kennzahlen"].as_array().unwrap().iter().map(text).collect();
        let lines = r["daten"].as_array().unwrap();
        for (i, line) in lines.iter().enumerate() {
            let light = r["lichter"][i.to_string()].as_str();
            for (c, cell) in line[1].as_array().unwrap().iter().enumerate() {
                let (shown, figure) = (text(cell), figures[c % figures.len()]);
                if figure == "Betrag" && !yaml.contains("guv") {
                    let want = number(shown).map_or('-', |v| if v >= 1000.0 { 'g' } else if v >= 0.0 { 'y' } else { 'r' });
                    assert_eq!(light.and_then(|l| l.chars().nth(c)).unwrap_or('-'), want, "{shown} in\n{yaml}");
                    lit += 1;
                }
                // Each costs two queries, so not all of them.
                if shown.is_empty() || dice.roll(5) != 0 {
                    continue;
                }
                let found = ask(addr, "", &format!("/api/belege?name={name}&beleg_zeile={i}&beleg_spalte={c}&beleg_stand={}", text(&r["zustand"])));
                if !open[c].as_bool().unwrap() || without.contains(&(i as u64)) {
                    assert!(found.as_ref().is_err_and(|e| e.starts_with("400")), "{found:?}\n{yaml}");
                    closed += 1;
                    continue;
                }
                let d = found.unwrap_or_else(|e| panic!("{e}: line {i}, cell {c} of\n{yaml}"));
                let data = d["daten"].as_array().unwrap();
                assert!(!data.is_empty() && d["anzahl"] == data.len() as u64, "{d}\n{yaml}");
                if figure == "preis" {
                    continue;
                }
                let at = d["kennzahlen"].as_array().unwrap().iter().position(|k| k == figure).unwrap();
                let sum: f64 = data.iter().filter_map(|l| number(text(&l[1][at]))).sum();
                let sign = if d["hinweise"].to_string().contains("Vorzeichen") { -1.0 } else { 1.0 };
                // A sum over several currencies is none.
                if shown != "*" {
                    assert!((sum * sign - number(shown).unwrap()).abs() < 0.005, "{shown} is not {sum}: line {i}, cell {c} ({figure}) of\n{yaml}{d}");
                    assert!((number(text(&d["summen"][at])).unwrap() - sum).abs() < 0.005, "{d}");
                } else {
                    assert_eq!(text(&d["summen"][at]), "*", "{d}\n{yaml}");
                }
                opened += 1;
            }
        }
    }
    assert!(opened > 200 && closed > 20 && lit > 100, "{opened} {closed} {lit}");
}

const SMALL: &str = "1,40,Nord,A,202701,EUR,100.00,1\n2,40,Nord,A,202701,EUR,50.00,1\n3,40,Süd,A,202701,EUR,900.00,3\n4,40,Süd,B,202702,USD,70.00,0\n";

#[test]
fn rows_behind_numbers_keep_to_the_rights_and_are_written_down() {
    let f = bookings("rights", SMALL);
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [produkt]\naufriss: [region]\nkennzahlen: [betrag, menge]\nberechnet: {preis: {formel: betrag / menge}}\nampeln: {menge: {gruen_ab: 3}, preis: {gruen_ab: 100}}\nbelege: [beleg, region]\n");
    f.write("berichte/ohne.yaml", "bericht: ohne\nsicht: s\nzeilen: [produkt]\nkennzahlen: [betrag]\n");
    f.write("rollen/nord.yaml", "rolle: nord\nberichte: [r]\nverborgen: [menge]\nwerte: {region: [Nord]}\n");
    f.ok(&["ausfuehren", "@p"]);
    let (addr, who) = f.serve(&[("ida", "nord"), ("chef", "alles")]);
    let state = |cookie: &str| text(&ask(addr, cookie, "/api/bericht?name=r").unwrap()["zustand"]).to_string();
    let rows = |cookie: &str, state: &str, more: &str| ask(addr, cookie, &format!("/api/belege?name=r&beleg_zeile=0&beleg_spalte=0&beleg_stand={state}{more}"));
    let (ida, chef) = (state(&who[0]), state(&who[1]));
    let seen = rows(&who[0], &ida, "").unwrap();
    assert_eq!(seen["daten"].to_string(), r#"[[["1","Nord"],["100,00"]],[["2","Nord"],["50,00"]]]"#);
    assert!(!seen.to_string().contains("enge"), "{seen}");
    let all = rows(&who[1], &chef, "").unwrap();
    assert_eq!((all["anzahl"].as_u64(), all["summen"].to_string()), (Some(3), r#"["1.050,00","5"]"#.into()));
    assert_eq!(all["zu"].to_string(), r#"["produkt: A","Betrag: 1.050,00"]"#);
    // The choice of the reader holds here too, and a hidden figure has no light that tells of it.
    assert_eq!(rows(&who[1], &chef, "&filter=region&wert=S%C3%BCd").unwrap()["anzahl"], 1);
    let shown = ask(addr, &who[0], "/api/bericht?name=r").unwrap();
    assert!(shown["ampeln"] == serde_json::json!([]) && shown["lichter"] == serde_json::json!({}), "{shown}");
    assert!(rows(&who[0], &ida, "&filter=menge&wert=1").is_err());
    // Places count only for the state that they were seen in.
    assert!(rows(&who[1], "anders", "").unwrap_err().starts_with("409"));
    assert!(ask(addr, &who[1], "/api/belege?name=ohne&beleg_zeile=0&beleg_spalte=0&beleg_stand=x").is_err());
    assert!(ask(addr, &who[0], "/api/belege?name=ohne&beleg_zeile=0&beleg_spalte=0&beleg_stand=x").unwrap_err().starts_with("403"));
    for place in ["beleg_zeile=99&beleg_spalte=0", "beleg_zeile=0&beleg_spalte=99", "beleg_zeile=-1&beleg_spalte=0"] {
        assert!(ask(addr, &who[1], &format!("/api/belege?name=r&{place}&beleg_stand={chef}")).unwrap_err().starts_with("400"), "{place}");
    }
    let file = |format: &str| request(addr, "GET", &format!("/api/belege_datei?name=r&format={format}&beleg_zeile=0&beleg_spalte=0&beleg_stand={ida}"), &who[0], "");
    let (status, csv) = file("csv");
    assert!(status == "200" && csv.contains("r-belege.csv") && csv.contains("Nord;100,00") && !csv.contains("900"), "{csv}");
    assert_eq!(file("xlsx").0, "200");
    assert_eq!(file("pdf").0, "400");
    let log = fs::read_to_string(f.0.join("p/zugang/zugriffe.jsonl")).unwrap();
    assert!(log.contains("Belege aus dem Bericht r gespeichert als csv"), "{log}");
}

#[test]
fn views_belong_to_one_person() {
    let f = bookings("views", SMALL);
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [produkt]\naufriss: [region]\nkennzahlen: [betrag]\n");
    f.write("berichte/geheim.yaml", "bericht: geheim\nsicht: s\nzeilen: [region]\nkennzahlen: [betrag]\n");
    f.write("uebersichten/u.yaml", "uebersicht: u\nkacheln: [r]\n");
    f.write("rollen/nur_r.yaml", "rolle: nur_r\nberichte: [r]\n");
    f.ok(&["ausfuehren", "@p"]);
    let (addr, who) = f.serve(&[("ida", "nur_r"), ("ole", "nur_r")]);
    let save = |cookie: &str, more: &str| request(addr, "POST", "/api/ansicht", cookie, more);
    let views = |cookie: &str| ask(addr, cookie, "/api/app").unwrap()["ansichten"].to_string();
    assert_eq!(save(&who[0], "art=bericht&seite=r&ansicht=Norden&filter=region&wert=Nord&fremd=1").0, "200");
    assert_eq!(save(&who[0], "art=uebersicht&seite=u&ansicht=Alle&filter=region&wert=Nord").0, "200");
    let first = r#"["bericht","r","Norden",[["filter","region"],["wert","Nord"]]]"#;
    assert!(views(&who[0]).starts_with(&format!("[{first},")), "{}", views(&who[0]));
    assert_eq!(views(&who[1]), "[]");
    assert_eq!(save(&who[0], "art=bericht&seite=r&ansicht=Norden&filter=region&wert=S%C3%BCd").0, "200");
    assert!(views(&who[0]).contains("Süd") && views(&who[0]).matches("Norden").count() == 1);
    for (wrong, status) in [
        ("art=bericht&seite=r&ansicht=X", "400"),
        ("art=bericht&seite=r&ansicht=+&filter=region&wert=Nord", "400"),
        ("art=bericht&seite=r&ansicht=X&filter=gibtsnicht&wert=Nord", "400"),
        ("art=bericht&seite=geheim&ansicht=X&filter=region&wert=Nord", "403"),
        ("art=planung&seite=r&ansicht=X&filter=region&wert=Nord", "403"),
    ] {
        let got = save(&who[0], wrong);
        assert_eq!(got.0, status, "{wrong}: {}", got.1);
    }
    let long = format!("art=bericht&seite=r&ansicht={}&filter=region&wert=Nord", "x".repeat(81));
    assert_eq!(save(&who[0], &long).0, "400");
    // Others can neither see nor delete them.
    let delete = |cookie: &str| request(addr, "POST", "/api/ansicht_loeschen", cookie, "art=bericht&seite=r&ansicht=Norden").0;
    assert_eq!(delete(&who[1]), "400");
    assert_eq!(delete(&who[0]), "200");
    assert!(!views(&who[0]).contains("Norden") && views(&who[0]).contains("Alle"));
    for n in 0..199 {
        assert_eq!(save(&who[1], &format!("art=bericht&seite=r&ansicht=A{n}&filter=region&wert=Nord")).0, "200");
    }
    assert_eq!(save(&who[1], "art=bericht&seite=r&ansicht=letzte&filter=region&wert=Nord").0, "200");
    assert_eq!(save(&who[1], "art=bericht&seite=r&ansicht=zuviel&filter=region&wert=Nord").0, "400");
}

#[test]
fn views_survive_a_run_and_a_restart() {
    let f = bookings("restart", SMALL);
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [produkt]\naufriss: [region]\nkennzahlen: [betrag]\n");
    f.ok(&["ausfuehren", "@p"]);
    {
        // As the server does it, without one that would keep the database open.
        let mut store = Store::open(f.0.join("p/datenbank")).unwrap();
        let choice = [("filter".to_string(), "region".to_string()), ("wert".into(), "Nord".into())];
        jssdb_platform::save_view("ida", "bericht", "r", "Norden", &choice, &mut store).unwrap();
    }
    f.ok(&["ausfuehren", "@p", "--neu"]);
    let store = Store::open(f.0.join("p/datenbank")).unwrap();
    assert_eq!(jssdb_platform::views_of("ida", store.database()).len(), 1);
    drop(store);
    // An assistant with every right reads tables, but not what people keep for themselves.
    let assistant = jssdb_platform::Assistant::new(&f.0.join("p"), None, vec!["alles".into()]).unwrap();
    let ask = |tool: &str, sql: &str| {
        let mut out = Vec::new();
        let question = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": {"sql": sql}}}).to_string();
        assistant.serve(question.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    };
    assert!(ask("abfrage", "SELECT COUNT(*) AS n FROM b").contains("Zeilen: 1"));
    assert!(!ask("abfrage", "SELECT * FROM plattform_ansichten").contains("Nord"));
    let tables = ask("tabellen", "");
    assert!(tables.contains("b_roh") && !tables.contains("plattform_ansichten"), "{tables}");
}

#[test]
fn lights_are_checked_and_shown_in_text() {
    let f = bookings("lights", SMALL);
    let write = |lights: &str| f.write("berichte/r.yaml", format!("bericht: r\nsicht: s\nzeilen: [produkt]\nkennzahlen: [betrag, wert]\nberechnet: {{preis: {{formel: betrag / menge, nachkommastellen: 0}}}}\n{lights}\n"));
    write("ampeln: {betrag: {gruen_ab: 1000, gelb_ab: 500}, preis: {gruen_bis: 210, gelb_bis: 300}}");
    f.ok(&["ausfuehren", "@p"]);
    let shown = f.ok(&["bericht", "@p", "r"]);
    let line = |from: &str| shown.lines().find(|l| l.starts_with(from)).unwrap_or_else(|| panic!("{shown}")).to_string();
    assert!(line("A ").contains("1.050,00 (grün)") && line("A ").contains("210 (grün)"), "{shown}");
    assert!(line("B ").contains("70,00 (rot)"), "{shown}");
    for (wrong, message) in [
        ("ampeln: {gibtsnicht: {gruen_ab: 1}}", "gibtsnicht"),
        ("ampeln: {betrag: {gelb_ab: 1}}", "gruen"),
        ("ampeln: {betrag: {gruen_ab: 1, gelb_ab: 2}}", "gelb"),
        ("ampeln: {betrag: {gruen_ab: 5, gruen_bis: 1}}", "gruen"),
        ("ampeln: {wert: {gruen_ab: 1}}", "verschiedene Einheiten"),
        ("belege: [gibtsnicht]", "gibtsnicht"),
        ("belege: [beleg, beleg]", "beleg"),
    ] {
        write(wrong);
        let e = f.app(&["pruefen", "@p"]).err().unwrap_or_else(|| panic!("{wrong} is taken"));
        assert!(e.contains("berichte/r.yaml") && e.contains(message), "{wrong}: {e}");
    }
}

#[test]
fn lines_of_a_structure_have_limits_of_their_own() {
    let f = bookings("line_lights", "1,40,Nord,A,202701,EUR,-1500.00,1\n2,50,Nord,A,202701,EUR,700.00,1\n3,51,Nord,B,202702,EUR,1500.00,1\n");
    f.write("strukturen/guv.yaml", STATEMENT);
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [guv]\nkennzahlen: [betrag]\n");
    f.ok(&["ausfuehren", "@p"]);
    let shown = f.ok(&["bericht", "@p", "r"]);
    let line = |of: &str| shown.lines().find(|l| l.trim_start().starts_with(of)).unwrap_or_else(|| panic!("{shown}"));
    assert!(line("umsatz").ends_with("1.500,00 (grün)") && line("kosten").ends_with("2.200,00 (rot)"), "{shown}");
    // Neither a line without limits nor the single accounts below one.
    assert!(!line("ergebnis").contains('(') && !line("40").contains('(') && !line("51").contains('('), "{shown}");
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [guv]\nkennzahlen: [betrag]\nampeln: {betrag: {gruen_ab: 1}}\n");
    assert!(f.app(&["pruefen", "@p"]).unwrap_err().contains("gehört dort zur Zeile"));
}

#[test]
fn long_lists_days_and_plans_have_the_right_rows() {
    let mut rows = String::new();
    for n in 0..600 {
        rows += &format!("{n},40,Nord,P{n},2027{:02},EUR,{}.00,1\n", n % 3 + 1, n + 1);
    }
    let f = bookings("long", &rows);
    f.write("merkmale/tag.yaml", "merkmal: tag\ntyp: datum\n");
    f.write("tabellen/b.yaml", "tabelle: b\nart: bewegungen\nmerkmale: [beleg, konto, region, produkt, monat, waehrung, tag]\nkennzahlen:\n  betrag: {typ: \"dezimal(15,2)\", bezeichnung: Betrag}\n  menge: {typ: ganzzahl}\naus: umrechnungen/b.sql\n");
    f.write("umrechnungen/b.sql", "SELECT beleg, konto, region, produkt, monat, waehrung, CAST('2027-01-01' AS DATE) + CAST(beleg / 5 AS BIGINT) AS tag, betrag, menge FROM b_roh");
    f.write("planungen/plan.yaml", "planung: plan\nbasis: s\nmerkmale: [region, monat]\nkennzahl: betrag\nversionen: [plan]\n");
    f.write("berichte/lang.yaml", "bericht: lang\nsicht: s\nzeilen: [produkt]\nkennzahlen: [betrag]\nbelege: [beleg, monat]\nsortierung: {nach: betrag, richtung: absteigend, hoechstens: 300}\n");
    f.write("berichte/verlauf.yaml", "bericht: verlauf\nsicht: s\nzeilen: [region]\nkennzahlen: [betrag]\nstichtag: 2027-03-20\nverlauf: {schritt: monat, anzahl: 3}\nfilter: {tag: {zeitraum: jahr, bis: stichtag}}\nbelege: [beleg, tag]\n");
    f.write("berichte/mit_plan.yaml", "bericht: mit_plan\nsicht: s\nzeilen: [region]\nkennzahlen: [betrag]\nplan: {plan: [plan]}\nabweichung: ja\nbelege: [beleg]\n");
    f.ok(&["ausfuehren", "@p"]);
    let (addr, _) = f.serve(&[]);
    let open = |name: &str| ask(addr, "", &format!("/api/bericht?name={name}")).unwrap();
    let rows = |name: &str, r: &Value, line: usize, cell: usize| ask(addr, "", &format!("/api/belege?name={name}&beleg_zeile={line}&beleg_spalte={cell}&beleg_stand={}", text(&r["zustand"])));
    // Everything that has no line of its own, so a condition with 300 values.
    let r = open("lang");
    let rest = rows("lang", &r, 300, 0).unwrap();
    assert_eq!((rest["anzahl"].as_u64(), text(&rest["summen"][0])), (Some(300), "45.150,00"), "{rest}");
    assert_eq!(text(&r["daten"][300][1][0]), "45.150,00");
    // The sum of everything has more rows than are shown, and says how many.
    let all = rows("lang", &r, 301, 0);
    if let Ok(all) = &all {
        assert_eq!((all["anzahl"].as_u64(), all["daten"].as_array().unwrap().len()), (Some(600), 500));
        assert_eq!(text(&all["summen"][0]), "180.300,00");
    }
    // Each day of a course has the rows up to then.
    let r = open("verlauf");
    for (cell, shown) in r["daten"][0][1].as_array().unwrap().iter().enumerate() {
        let d = rows("verlauf", &r, 0, cell).unwrap();
        assert_eq!(text(&d["summen"][0]), text(shown), "{d}");
    }
    let r = open("mit_plan");
    let cells = r["belege"]["zellen"].to_string();
    assert_eq!(cells.matches("true").count(), 1, "{cells} of {}", r["kennzahlen"]);
    assert!(rows("mit_plan", &r, 0, 0).is_ok() && rows("mit_plan", &r, 0, 1).is_err() && rows("mit_plan", &r, 0, 2).is_err());
}

#[test]
fn rights_from_a_table_hold_for_the_rows_and_their_excel_file() {
    use calamine::Reader;
    let f = bookings("from_table", SMALL);
    f.write("daten/z.csv", "nutzer,region\nida,Nord\nole,Süd\n");
    f.write("merkmale/nutzer.yaml", "merkmal: nutzer\ntyp: text\n");
    f.write("tabellen/z_roh.yaml", "tabelle: z_roh\nart: rohdaten\ndatei: daten/z.csv\nfelder: {nutzer: text, region: text}\n");
    f.write("tabellen/z.yaml", "tabelle: z\nart: bestand\nschluessel: [nutzer, region]\naus: umrechnungen/z.sql\n");
    f.write("umrechnungen/z.sql", "SELECT nutzer, region FROM z_roh");
    f.write("rollen/eigene.yaml", "rolle: eigene\nberichte: [r]\nwerte: {region: {aus: z}}\n");
    f.write("berichte/r.yaml", "bericht: r\nsicht: s\nzeilen: [produkt]\nkennzahlen: [betrag]\nampeln: {betrag: {gruen_ab: 500}}\nbelege: [beleg, region]\n");
    f.ok(&["ausfuehren", "@p"]);
    let (addr, who) = f.serve(&[("ida", "eigene"), ("ole", "eigene"), ("eva", "eigene")]);
    let bytes = |path: &str, cookie: &str| {
        let mut s = TcpStream::connect(addr).unwrap();
        write!(s, "GET {path} HTTP/1.1\r\nHost: {addr}\r\nCookie: {cookie}\r\n\r\n").unwrap();
        let mut answer = Vec::new();
        s.read_to_end(&mut answer).unwrap();
        answer.split_off(answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4)
    };
    let cells = |file: Vec<u8>| {
        let mut book: calamine::Xlsx<_> = calamine::open_workbook_from_rs(std::io::Cursor::new(file)).unwrap();
        let names = book.sheet_names();
        names.iter().map(|n| book.worksheet_range(n).unwrap().rows().map(|r| r.iter().map(|c| c.to_string()).collect::<Vec<_>>().join("|")).collect::<Vec<_>>().join("\n")).collect::<Vec<_>>()
    };
    for (cookie, own, other, sum) in [(&who[0], "1|Nord|100\n2|Nord|50", "Süd", "150,00"), (&who[1], "3|Süd|900", "Nord", "900,00")] {
        let r = ask(addr, cookie, "/api/bericht?name=r").unwrap();
        let place = format!("name=r&beleg_zeile=0&beleg_spalte=0&beleg_stand={}", text(&r["zustand"]));
        let rows = ask(addr, cookie, &format!("/api/belege?{place}")).unwrap();
        assert!(rows["summen"][0] == sum && r["daten"][0][1][0] == sum && !rows.to_string().contains(other), "{rows}");
        let sheets = cells(bytes(&format!("/api/belege_datei?{place}&format=xlsx"), cookie));
        assert!(sheets[0].ends_with(own) && !sheets.concat().contains(other) && sheets[1].contains(sum), "{sheets:?}");
        // The report's own file says what its colours mean.
        let sheets = cells(bytes("/api/export?name=r&format=xlsx", cookie));
        assert!(sheets[1].contains("grün ab 500, sonst rot"), "{sheets:?}");
    }
    // Who is not in the table has no rows at all.
    assert_eq!(ask(addr, &who[2], "/api/bericht?name=r").unwrap()["daten"], serde_json::json!([]));
}
