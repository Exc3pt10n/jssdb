//! Changes from SAP through OData, against a stand-in for the gateway. It was built from public
//! descriptions of the operational data provisioning (ODP); a real system never answered here.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Number, name, credit limit, and what became of the customer: mode and counter.
type Row = (&'static str, &'static str, &'static str, &'static str, i64);

#[derive(Default)]
struct State {
    all: Vec<Row>,
    /// What changed, in the order in which it did.
    log: Vec<Row>,
    /// Tokens before this place in the log are forgotten.
    forgotten: usize,
    /// How often all rows were asked for with changes to follow.
    subscribed: usize,
    /// Fail on the second page.
    breaks: bool,
    asked: Vec<String>,
}

#[derive(Clone)]
struct Gateway(Arc<Mutex<State>>, u16);

const PATH: &str = "/sap/opu/odata/SAP/ZKUNDEN_SRV/";
const PAGE: usize = 2;

const METADATA: &str = r#"<?xml version="1.0"?><edmx:Edmx xmlns:edmx="x"><edmx:DataServices><Schema Namespace="ZKUNDEN_SRV" xmlns="y">
<EntityType Name="Andere"><Key><PropertyRef Name="X"/></Key></EntityType>
<EntityType Name="AttrOf0CUSTOMER" sap:content-version="1"><Key><PropertyRef Name="KUNNR"/><PropertyRef Name="ODQ_CHANGEMODE"/></Key><Property Name="KUNNR" Type="Edm.String"/></EntityType>
<EntityContainer Name="C"><EntitySet Name="Andere" EntityType="ZKUNDEN_SRV.Andere"/><EntitySet Name="AttrOf0CUSTOMER" EntityType="ZKUNDEN_SRV.AttrOf0CUSTOMER"/></EntityContainer>
</Schema></edmx:DataServices></edmx:Edmx>"#;

impl Gateway {
    fn start() -> Gateway {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let g = Gateway(Arc::default(), listener.local_addr().unwrap().port());
        let own = g.clone();
        std::thread::spawn(move || listener.incoming().for_each(|s| own.answer(s.unwrap())));
        g.state().all = vec![("0001", "Kim", "10.50", "", 1), ("0002", "Lee", "20.00", "", 1), ("0003", "Mia", "30.00", "", 1), ("0004", "Noa", "40.00", "", 1), ("0005", "Ole", "50.00", "", 1)];
        g
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn answer(&self, mut s: TcpStream) {
        let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map(Result::unwrap).take_while(|l| !l.is_empty());
        let request = lines.next().unwrap_or_default();
        let head: Vec<String> = lines.map(|l| l.to_lowercase()).collect();
        let (status, body) = if head.iter().any(|h| h == "authorization: basic bgvzzxi6z2vozwlt") {
            self.find(request.split(' ').nth(1).unwrap_or(""), head.iter().any(|h| h.starts_with("prefer:") && h.contains("odata.track-changes")))
        } else {
            (401, String::new())
        };
        // Some services repeat what they were sent.
        let body = body.replace("Kurzdump", "Kurzdump für geheim und bGVzZXI6Z2VoZWlt");
        let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    }

    fn find(&self, target: &str, track: bool) -> (u16, String) {
        let mut s = self.state();
        s.asked.push(target.into());
        let wrong = |code: u16, why: &str| (code, format!(r#"{{"error":{{"code":"X/1","message":{{"lang":"de","value":"{why}"}}}}}}"#));
        let (path, query) = target.split_once('?').unwrap();
        assert!(query.contains("sap-client=100"), "{target}");
        let json = query.contains("$format=json");
        match path.strip_prefix(PATH).unwrap() {
            "$metadata" => return (200, METADATA.into()),
            "" if json => return (200, r#"{"d":{"EntitySets":["AttrOf0CUSTOMER","DeltaLinksOfAttrOf0CUSTOMER"]}}"#.into()),
            "AttrOf0CUSTOMER" if json => {}
            _ => return wrong(404, "Ressource nicht gefunden"),
        }
        let part = |name: &str| query.split_once(&format!("{name}='")).map(|q| q.1.split_once('\'').unwrap().0.to_string());
        let number = |t: &str| t.strip_prefix('D').unwrap().parse::<usize>().unwrap();
        // Where the rows begin, where the log ended when they were asked for, and from which place on the page is.
        let (from, end, at) = match (part("$skiptoken"), part("!deltatoken")) {
            (Some(t), _) => {
                let all: Vec<_> = t.split(',').collect();
                (all[0].strip_prefix('D').map(|n| n.parse::<usize>().unwrap()), number(all[1]), all[2].parse().unwrap())
            }
            (_, Some(t)) => (Some(number(&t)), s.log.len(), 0),
            _ => (None, s.log.len(), 0),
        };
        if from.is_some_and(|f| f < s.forgotten) {
            return wrong(400, "Delta-Token ist nicht bekannt");
        }
        if at > 0 && s.breaks {
            s.breaks = false;
            return wrong(500, "Kurzdump");
        }
        s.subscribed += usize::from(track);
        let rows = if let Some(f) = from { &s.log[f..end] } else { &s.all[..] };
        let show = |(nr, name, limit, mode, count): &Row| format!(
            r#"{{"__metadata":{{"id":"x"}},"KUNNR":"{nr}","NAME1":"{name}","KLIMK":"{limit}","ERDAT":"/Date(1767225600000)/","ODQ_CHANGEMODE":"{mode}","ODQ_ENTITYCNTR":"{count}","TEXTE":{{"__deferred":{{"uri":"y"}}}}}}"#);
        let page: Vec<_> = rows.iter().skip(at).take(PAGE).map(show).collect();
        // The server is known by another name inside the company.
        let link = |q: String| format!("http://intern.firma.example:8000{PATH}AttrOf0CUSTOMER?{q}");
        let more = match () {
            _ if at + PAGE < rows.len() => format!(r#","__next":"{}""#, link(format!("$skiptoken='{},D{end},{}'", from.map_or("A".into(), |f| format!("D{f}")), at + PAGE))),
            _ if track || from.is_some() || at > 0 => format!(r#","__delta":"{}""#, link(format!("!deltatoken='D{end}'"))),
            _ => String::new(),
        };
        (200, format!(r#"{{"d":{{"results":[{}]{more}}}}}"#, page.join(",")))
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str, g: &Gateway) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-odata-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zugang")).unwrap();
        let source = format!("{{\"sap\": {{adresse: \"odata:http://leser@127.0.0.1:{}{PATH}?sap-client=100\", passwort: geheim}}}}", g.1);
        fs::write(dir.join("zugang/quellen.yaml"), source).unwrap();
        Folder(dir)
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    fn loads(&self, what: &str) {
        let out = self.app(&["ausfuehren"]).unwrap();
        assert!(out.contains(what), "{what} is not in:\n{out}");
    }

    #[track_caller]
    fn holds(&self, sql: &str, rows: &[&str]) {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        assert_eq!(r.rows.iter().map(show).collect::<Vec<_>>(), rows, "{sql}");
    }
}

const NOW: &str = "SELECT kunnr, name1, klimk FROM kunden ORDER BY kunnr";

/// The model as it is proposed.
fn customers(name: &str, g: &Gateway) -> Folder {
    let f = Folder::new(name, g);
    f.app(&["vorschlag", "AttrOf0CUSTOMER", "--quelle", "sap", "--name", "kunden"]).unwrap();
    f
}

#[test]
fn a_proposed_model_follows_the_changes() {
    let g = Gateway::start();
    let f = customers("follow", &g);
    assert_eq!(f.app(&["quelle", "sap"]).unwrap().trim(), "AttrOf0CUSTOMER");
    assert_eq!(g.state().subscribed, 0, "looking must not make the system collect changes");
    f.loads("kunden_roh: 5 Zeilen (neu), Lieferung 1: vollständig gelesen, 5 Zeilen");
    f.holds(NOW, &["0001|Kim|10.50", "0002|Lee|20.00", "0003|Mia|30.00", "0004|Noa|40.00", "0005|Ole|50.00"]);
    f.holds("SELECT erdat FROM kunden_roh LIMIT 1", &["2026-01-01"]);
    f.loads("keine neuen Änderungen");
    g.state().log.extend([
        // The old row before the new one.
        ("0001", "Kim", "10.50", "U", -1), ("0001", "Kim B.", "11.00", "U", 1),
        ("0002", "", "0.00", "D", 0),
        ("0006", "Pia", "60.00", "C", 1),
        ("0003", "Mia", "30.00", "D", -1), ("0003", "Mia neu", "33.00", "C", 1),
    ]);
    f.loads("6 Änderungen");
    f.holds(NOW, &["0001|Kim B.|11.00", "0003|Mia neu|33.00", "0004|Noa|40.00", "0005|Ole|50.00", "0006|Pia|60.00"]);
    f.loads("keine neuen Änderungen");
    assert_eq!(g.state().subscribed, 1);
    assert!(!g.state().asked.iter().any(|a| a.contains("DeltaLinksOf")));
}

#[test]
fn a_page_that_fails_leaves_everything_as_it_was() {
    let g = Gateway::start();
    let f = customers("page", &g);
    g.state().breaks = true;
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("Fehler 500: Kurzdump für ... und ..."));
    f.loads("5 Zeilen");
    g.state().log.extend([("0001", "A", "1.00", "U", 1), ("0002", "B", "2.00", "U", 1), ("0003", "C", "3.00", "U", 1)]);
    g.state().breaks = true;
    assert!(f.app(&["ausfuehren"]).is_err());
    f.holds("SELECT COUNT(*) AS n FROM kunden_roh", &["5"]);
    f.loads("3 Änderungen");
    f.holds("SELECT name1 FROM kunden ORDER BY kunnr LIMIT 3", &["A", "B", "C"]);
}

#[test]
fn a_forgotten_token_needs_all_rows_again() {
    let g = Gateway::start();
    let f = customers("forgotten", &g);
    f.loads("5 Zeilen");
    let mut s = g.state();
    s.log.push(("0001", "", "0.00", "D", 0));
    s.all.remove(0);
    s.forgotten = 1;
    drop(s);
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("Delta-Token ist nicht bekannt") && e.contains("--tabelle NAME"), "{e}");
    let out = f.app(&["ausfuehren", "--tabelle", "kunden_roh"]).unwrap();
    assert!(out.contains("vollständig gelesen, 4 Zeilen"), "{out}");
    f.holds("SELECT kunnr FROM kunden ORDER BY kunnr", &["0002", "0003", "0004", "0005"]);
    f.loads("keine neuen Änderungen");
}

#[test]
fn wrong_passwords_names_and_keys_are_explained() {
    let g = Gateway::start();
    let f = customers("wrong", &g);
    let table = f.0.join("tabellen/kunden_roh.yaml");
    let text = fs::read_to_string(&table).unwrap();
    fs::write(&table, text.replace("AttrOf0CUSTOMER", "AttrOf0VENDOR")).unwrap();
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("das gibt es dort nicht: AttrOf0VENDOR: Ressource nicht gefunden"));
    fs::write(&table, text.replace("entitaet:", "thema:")).unwrap();
    assert!(f.app(&["ausfuehren"]).unwrap_err().contains("braucht 'entitaet' statt 'thema'"));
    fs::write(&table, text).unwrap();
    let access = f.0.join("zugang/quellen.yaml");
    fs::write(&access, fs::read_to_string(&access).unwrap().replace("geheim", "falsch")).unwrap();
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("Nutzer oder Passwort stimmen nicht") && !e.contains("falsch"), "{e}");
}

#[test]
fn documented_tables_fit_the_format() {
    let g = Gateway::start();
    let f = Folder::new("documented", &g);
    let texts = [include_str!("../../../docs/sap.md"), include_str!("../../../docs/streams.md"), include_str!("../../../docs/database-log.md"), include_str!("../../../docs/rest.md"), include_str!("../src/quellen.md")];
    let mut found = 0;
    for text in texts {
        let text = text.replace("\r\n", "\n");
        for block in text.split("```yaml\n").skip(1).map(|b| b.split("```").next().unwrap()).filter(|b| !b.contains("abfrage:")) {
            let name = block.split_once("tabelle: ").unwrap().1.lines().next().unwrap();
            let file = f.0.join(format!("tabellen/{name}.yaml"));
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(&file, block).unwrap();
            f.app(&["pruefen"]).unwrap();
            fs::remove_file(file).unwrap();
            found += 1;
        }
    }
    assert_eq!(found, 9);
}
