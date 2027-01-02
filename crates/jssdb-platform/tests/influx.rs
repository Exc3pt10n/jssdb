//! InfluxDB as a source, against a stand-in that answers as the real versions 2.7 and 3.12 did.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

/// Seconds after the beginning of 2026, hall (none if empty) and temperature.
type Point = (i64, &'static str, &'static str);

const BEGIN: i64 = 1_767_225_600;

#[derive(Default)]
struct State {
    points: Vec<Point>,
    asked: Vec<String>,
    /// End in the middle of an answer.
    breaks: bool,
    /// Do not say how long an answer is.
    endless: bool,
    /// What a query is answered with instead.
    says: Option<&'static str>,
}

#[derive(Clone)]
struct Influx {
    state: Arc<Mutex<State>>,
    port: u16,
    version: &'static str,
}

fn decoded(text: &str) -> String {
    let (mut out, mut bytes) = (Vec::new(), text.bytes());
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'%' => u8::from_str_radix(&[bytes.next(), bytes.next()].map(|b| char::from(b.unwrap())).iter().collect::<String>(), 16).unwrap(),
            b'+' => b' ',
            b => b,
        });
    }
    String::from_utf8(out).unwrap()
}

/// As servers compress, but without making it smaller.
fn gzip(body: &[u8]) -> Vec<u8> {
    let sum = !body.iter().fold(!0u32, |c, b| (0..8).fold(c ^ u32::from(*b), |c, _| if c & 1 == 1 { c >> 1 ^ 0xEDB8_8320 } else { c >> 1 }));
    let n = u16::try_from(body.len()).unwrap();
    let head = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 255, 1];
    [&head[..], &n.to_le_bytes(), &(!n).to_le_bytes(), body, &sum.to_le_bytes(), &u32::from(n).to_le_bytes()].concat()
}

impl Influx {
    fn start(version: &'static str) -> Influx {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let i = Influx { state: Arc::default(), port: listener.local_addr().unwrap().port(), version };
        let own = i.clone();
        std::thread::spawn(move || listener.incoming().for_each(|s| own.answer(s.unwrap())));
        i.state().points = vec![(0, "A", "20.5"), (60, "B", "1e-9"), (3600, "", "3")];
        i
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn answer(&self, mut s: TcpStream) {
        let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map(Result::unwrap).take_while(|l| !l.is_empty());
        let request = lines.next().unwrap_or_default();
        let signed = lines.filter(|l| l.to_lowercase().starts_with("authorization:")).any(|l| l.ends_with(" Token geheim"));
        let target = request.split(' ').nth(1).unwrap_or("").to_string();
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        let of = |name: &str| query.split('&').filter_map(|p| p.split_once('=')).find(|p| p.0 == name).map_or(String::new(), |p| decoded(p.1));
        let (mut status, mut body) = match path {
            _ if !signed => (401, r#"{"code":"unauthorized","message":"unauthorized access"}"#.to_string()),
            "/ping" => (204, String::new()),
            "/query" => {
                assert_eq!((of("epoch").as_str(), of("chunked").as_str()), ("u", "true"));
                (200, self.influxql(&of("db"), &of("q")))
            }
            "/api/v3/query_sql" => self.sql(&of("q")),
            _ => (404, "nicht da".into()),
        };
        if let Some(says) = self.state().says.filter(|_| path != "/ping") {
            (status, body) = (500, says.into());
        }
        // Version 2 compresses answers and says how long they are.
        let packed = path == "/query" && self.version.starts_with('v');
        let body = if packed { gzip(body.as_bytes()) } else { body.into_bytes() };
        let mut head = format!("HTTP/1.1 {status} X\r\nX-Influxdb-Version: {}\r\nConnection: close\r\n", self.version);
        if packed {
            head += "Content-Encoding: gzip\r\n";
        }
        if !self.state().endless {
            head += &format!("Content-Length: {}\r\n", body.len());
        }
        let cut = if self.state().breaks && path != "/ping" { body.len() - 1 } else { body.len() };
        let _ = s.write_all(&[head.as_bytes(), b"\r\n", &body[..cut]].concat());
    }

    fn influxql(&self, database: &str, q: &str) -> String {
        let mut state = self.state();
        let piece = |columns: &str, values: String, more: &str| format!(r#"{{"results":[{{"statement_id":0,"series":[{{"name":"x","columns":[{columns}],"values":[{values}]{more}}}]{more}}}]}}"#);
        let series = |columns: &str, values: String| piece(columns, values, "");
        let none = r#"{"results":[{"statement_id":0}]}"#.to_string();
        match q {
            "SHOW DATABASES" => return series(r#""name""#, r#"["werk"]"#.into()),
            _ if database != "werk" => return none,
            "SHOW MEASUREMENTS" => return series(r#""name""#, r#"["luft"]"#.into()),
            r#"SHOW TAG KEYS FROM "luft""# => return series(r#""tagKey""#, r#"["halle"]"#.into()),
            r#"SHOW FIELD KEYS FROM "luft""# => return series(r#""fieldKey","fieldType""#, r#"["temp","integer"],["temp","float"]"#.into()),
            _ => {}
        }
        state.asked.push(q.into());
        if !q.contains(r#"FROM "luft""#) {
            return none;
        }
        let from = q.split_once("time >= ").map_or(i64::MIN, |q| q.1.split_once('u').unwrap().0.parse().unwrap());
        let row = |(t, halle, temp): &Point| {
            let halle = if halle.is_empty() { "null".into() } else { format!("\"{halle}\"") };
            format!("[{},{halle},{temp}]", (BEGIN + t) * 1_000_000)
        };
        let rows: Vec<_> = state.points.iter().filter(|p| (BEGIN + p.0) * 1_000_000 >= from).map(row).collect();
        // In pieces, the first of which says that more will come. Version 3 puts no line between them.
        let pieces = rows.chunks(2).enumerate().map(|(i, c)| {
            let more = if (i + 1) * 2 < rows.len() { r#","partial":true"# } else { "" };
            piece(r#""time","halle","temp""#, c.join(","), more)
        });
        if rows.is_empty() { none } else { pieces.collect::<Vec<_>>().join("\n") }
    }

    fn sql(&self, q: &str) -> (u16, String) {
        let mut state = self.state();
        if q.contains("information_schema.tables") {
            return (200, r#"{"table_name":"luft"}"#.into());
        }
        if q.contains("information_schema.columns") {
            let all = [("halle", "Dictionary(Int32, Utf8)"), ("temp", "Float64"), ("time", "Timestamp(ns)")];
            return (200, all.map(|(n, t)| format!(r#"{{"column_name":"{n}","data_type":"{t}"}}"#)).join("\n"));
        }
        let type_of = |c: &str| if c.contains("time") { "Timestamp(ns)" } else if c.contains("temp") { "Float64" } else { "Utf8" };
        let list = q.strip_prefix("SELECT ").unwrap().split_once(" FROM (").unwrap().0;
        let columns: Vec<_> = list.split(", ").map(|c| c.split_once(" AS ").unwrap()).collect();
        if q.ends_with("WHERE 1 = 0") {
            let types: Vec<_> = columns.iter().map(|(c, name)| format!(r#""{name}":"{}""#, type_of(c))).collect();
            return (200, format!("{{{}}}", types.join(",")));
        }
        state.asked.push(q.into());
        let from = q.split_once(">= TIMESTAMP '").map_or(String::new(), |q| q.1.split_once('\'').unwrap().0.replace(' ', "T"));
        let mut out = String::new();
        for (t, halle, temp) in &state.points {
            let time = format!("2026-01-01T{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60);
            if time < from {
                continue;
            }
            // Empty values are left out.
            let value = |(c, name): &(&str, &str)| match type_of(c) {
                "Utf8" if halle.is_empty() => None,
                "Utf8" => Some(format!(r#""{name}":"{halle}""#)),
                "Float64" => Some(format!(r#""{name}":{temp}"#)),
                _ => Some(format!(r#""{name}":"{time}.000000789""#)),
            };
            out += &format!("{{{}}}\n", columns.iter().filter_map(value).collect::<Vec<_>>().join(","));
        }
        (200, out)
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Folder {
    fn new(name: &str, i: &Influx, database: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-influx-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zugang")).unwrap();
        fs::write(dir.join("zugang/quellen.yaml"), format!("{{\"halle\": {{adresse: \"influxdb:http://127.0.0.1:{}/{database}\", passwort: geheim}}}}", i.port)).unwrap();
        Folder(dir)
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out).inspect_err(|e| assert!(!e.contains("geheim"), "{e}"))?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    fn loads(&self, what: &str) {
        let out = self.app(&["ausfuehren"]).unwrap();
        assert!(out.contains(what), "{what} is not in:\n{out}");
    }

    #[track_caller]
    fn fails(&self, what: &str) {
        let e = self.app(&["ausfuehren"]).unwrap_err();
        assert!(e.contains(what), "{what} is not in:\n{e}");
    }

    #[track_caller]
    fn holds(&self, rows: &[&str]) {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query("SELECT \"time\", halle, temp FROM luft ORDER BY \"time\", halle", store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        assert_eq!(r.rows.iter().map(show).collect::<Vec<_>>(), rows);
    }

    fn query(&self, text: &str) {
        fs::write(self.0.join("abfragen/luft_roh.sql"), text).unwrap();
    }
}

fn follows(name: &str, version: &'static str) {
    let i = Influx::start(version);
    let f = Folder::new(name, &i, "werk");
    assert_eq!(f.app(&["quelle", "halle"]).unwrap().trim(), "luft");
    assert!(f.app(&["vorschlag", "nix", "--quelle", "halle"]).unwrap_err().contains("die Messung 'nix' gibt es dort nicht"));
    f.app(&["vorschlag", "luft", "--quelle", "halle"]).unwrap();
    let raw = fs::read_to_string(f.0.join("tabellen/luft_roh.yaml")).unwrap();
    assert!(raw.contains("neu_ab: time\nueberlappung: 60\n") && raw.contains("temp: {typ: \"gleitkomma\""), "{raw}");
    f.loads("luft_roh: 3 Zeilen (neu)");
    f.holds(&["2026-01-01 00:00:00|A|20.5", "2026-01-01 00:01:00|B|1e-9", "2026-01-01 01:00:00||3.0"]);
    f.loads("nichts Neues in der Quelle");
    // One comes late, one is written again, one is new, and one is gone.
    i.state().points = vec![(60, "B", "1e-9"), (120, "C", "7"), (3600, "", "4"), (7200, "A", "9")];
    i.state().asked.clear();
    f.loads("luft_roh: 6 Zeilen (vorher 3)");
    f.holds(&["2026-01-01 00:00:00|A|20.5", "2026-01-01 00:01:00|B|1e-9", "2026-01-01 00:02:00|C|7.0", "2026-01-01 01:00:00||4.0", "2026-01-01 02:00:00|A|9.0"]);
    let asked = i.state().asked.clone();
    assert!(asked.len() == 1 && (asked[0].contains(&format!("time >= {}u", BEGIN * 1_000_000)) || asked[0].contains(">= TIMESTAMP '2026-01-01 00:00:00'")), "{asked:?}");
    // Nothing of an answer that ends too early.
    i.state().points.push((7300, "A", "1"));
    i.state().breaks = true;
    f.fails("brach ab");
    i.state().breaks = false;
    i.state().endless = true;
    if version.starts_with('3') {
        f.fails("wo die Antwort endet");
        i.state().says = Some("");
        f.fails("Fehler 500");
        i.state().says = None;
    }
    i.state().endless = false;
    f.loads("luft_roh: 7 Zeilen (vorher 6)");
}

#[test]
fn new_values_follow_in_influxql() {
    follows("ql", "v2.7.12");
}

#[test]
fn new_values_follow_in_sql() {
    follows("sql", "3.12.4");
}

#[test]
fn what_influxql_keeps_quiet_about_is_told() {
    let i = Influx::start("1.8.10");
    let f = Folder::new("quiet", &i, "werkk");
    assert!(f.app(&["quelle", "halle"]).unwrap_err().contains("die Datenbank 'werkk' gibt es dort nicht"));
    drop(f);
    let f = Folder::new("quiet", &i, "werk");
    f.app(&["vorschlag", "luft", "--quelle", "halle"]).unwrap();
    f.query("SELECT halle, temp FROM \"lufd\"");
    f.fails("die Messung 'lufd' gibt es dort nicht");
    i.state().asked.clear();
    f.query("SELECT halle, temp INTO kopie FROM \"luft\"");
    f.fails("INTO geht nicht");
    f.query("SELECT halle, difference(temp) AS temp FROM \"luft\"");
    f.fails("'neu_ab' geht nicht mit DIFFERENCE");
    assert!(i.state().asked.is_empty());
    i.state().says = Some(r#"{"error":"timeout for geheim"}"#);
    f.query("SELECT halle, temp FROM \"luft\"");
    f.fails("die Datenbank meldet: timeout for ...");
}

#[test]
fn limits_of_version_3_are_explained() {
    let i = Influx::start("3.12.4");
    let f = Folder::new("limit", &i, "werk");
    f.app(&["vorschlag", "luft", "--quelle", "halle"]).unwrap();
    i.state().says = Some("External error: Query would scan 900 Parquet files, exceeding the file limit.");
    f.fails("Grenze die Abfrage ein");
}
