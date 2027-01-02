//! REST services as sources, against a small server on this computer that gives out pages in all the
//! ways that the model can describe.

use serde_json::{Value as Json, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
struct State {
    /// Number, name, amount, time of the change.
    orders: Vec<(i64, String, f64, String)>,
    asked: Vec<String>,
    /// So many questions are answered with "too many" first.
    busy: usize,
    /// The question with this text in it breaks off or fails.
    breaks: Option<String>,
    tokens: usize,
    /// Whether the service knows `since`.
    deaf: bool,
    /// Whether later pages begin with an entry of the one before.
    shaky: bool,
    /// Whether the first entry changes after the first page, and the last one 2 seconds later.
    alive: bool,
}

#[derive(Clone)]
struct Service(Arc<Mutex<State>>, u16);

const PAGE: usize = 2;

fn order(n: i64, hour: &str) -> (i64, String, f64, String) {
    (n, format!("Kunde {n}"), n as f64 + 0.5, format!("2026-12-{hour}:00:00Z"))
}

impl Service {
    fn start() -> Service {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let g = Service(Arc::default(), listener.local_addr().unwrap().port());
        let own = g.clone();
        std::thread::spawn(move || listener.incoming().for_each(|s| own.answer(s.unwrap())));
        g.state().orders = (1..=5).map(|n| order(n, &format!("0{n}T10"))).collect();
        g
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    fn answer(&self, mut s: TcpStream) {
        let mut input = BufReader::new(s.try_clone().unwrap());
        let head: Vec<String> = input.by_ref().lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
        let Some(first) = head.first() else { return };
        let length = head.iter().find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
        let mut body = vec![0; length];
        input.read_exact(&mut body).unwrap();
        let body = String::from_utf8(body).unwrap();
        let (method, target) = (first.split(' ').next().unwrap(), first.split(' ').nth(1).unwrap());
        let (status, more, text) = self.find(method, target, &head[1..], &body);
        let _ = write!(s, "HTTP/1.1 {status} X\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
    }

    fn find(&self, method: &str, target: &str, head: &[String], body: &str) -> (u16, String, String) {
        let mut s = self.state();
        s.asked.push(format!("{method} {target} {body}"));
        let none = String::new;
        if s.busy > 0 {
            s.busy -= 1;
            return (429, "Retry-After: 0\r\n".into(), none());
        }
        if s.breaks.as_ref().is_some_and(|b| target.contains(b)) {
            s.breaks = None;
            return (500, none(), r#"{"error": {"message": "Datenbank weg, geheim"}}"#.into());
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let has = |h: &str| head.iter().any(|l| l.eq_ignore_ascii_case(h));
        if path == "/token" {
            s.tokens += 1;
            return (200, none(), format!(r#"{{"access_token": "t{}", "expires_in": 3600}}"#, s.tokens));
        }
        let option = |name: &str| query.split('&').find_map(|o| o.strip_prefix(&format!("{name}=")).map(str::to_string));
        let token = format!("authorization: bearer t{}", s.tokens);
        if !(has("authorization: bearer geheim") || has("x-key: geheim") || has("authorization: basic bgvzzxi6z2vozwlt") || option("api_key").as_deref() == Some("geheim") || has(&token)) {
            return (401, none(), r#"{"message": "falsch"}"#.into());
        }
        if s.alive && option("from").is_some() {
            let last = option("from").as_deref() == Some("4");
            if last {
                std::thread::sleep(std::time::Duration::from_millis(2200));
                s.alive = false;
            }
            // The clock of the service is an hour behind.
            let now = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1);
            let n = if last { 5 } else { 1 };
            s.orders[n - 1] = (n as i64, "Neu".into(), 1.0, now.strftime("%Y-%m-%dT%H:%M:%SZ").to_string());
        }
        if path.ends_with("/long") {
            return (400, none(), json!({"message": format!("{}geheim", "x".repeat(297))}).to_string());
        }
        let Some(path) = path.strip_prefix("/api/v1/") else { return (404, none(), none()) };
        let sent: Json = serde_json::from_str(body).unwrap_or_default();
        let since = option("since").or(sent["variables"]["since"].as_str().map(str::to_string)).filter(|_| !s.deaf);
        let since = since.map(|t| t.replace("%3A", ":"));
        let all: Vec<Json> = s.orders.iter().filter(|o| since.as_ref().is_none_or(|t| o.3 >= *t))
            .map(|(n, name, amount, at)| json!({"id": n, "customer": {"name": name}, "total": amount, "updated_at": at, "lines": [{"sku": format!("A{n}"), "qty": 1}, {"sku": "B", "qty": n}]})).collect();
        let number = |name: &str| option(name).and_then(|n| n.parse::<usize>().ok());
        let part = |from: usize| -> Vec<Json> { all.iter().skip(from).take(PAGE).cloned().collect() };
        let ok = |v: Json| (200, none(), v.to_string());
        match path {
            "link" => {
                let from = number("from").unwrap_or(0);
                let next = from + PAGE;
                // The server is known by another name inside the company.
                let link = if next < all.len() {
                    format!("Link: <https://intern.example/api/v1/link?from=0>; rel=\"first\", <https://intern.example/api/v1/link?from={next}{}>; rel=\"next\"\r\n", option("since").map_or(none(), |s| format!("&since={s}")))
                } else { none() };
                (200, link, Json::from(part(from)).to_string())
            }
            "body" => {
                let next = number("from").unwrap_or(0) + PAGE;
                ok(json!({"orders": part(next - PAGE), "errors": [], "_links": {"next": if next < all.len() { json!({"href": format!("?from={next}")}) } else { Json::Null }}}))
            }
            "mark" => {
                let from = option("after").map_or(0, |a| a.strip_prefix("m%2F").unwrap().parse().unwrap());
                let next = from + PAGE;
                let mut v = json!({"results": part(from)});
                if next < all.len() {
                    v["paging"] = json!({"next": {"after": format!("m/{next}")}});
                }
                ok(v)
            }
            "last" => {
                let from = number("starting_after").map_or(0, |id| all.iter().position(|o| o["id"] == id).unwrap() + 1);
                ok(json!({"data": part(from), "has_more": from + PAGE < all.len()}))
            }
            "numbers" => ok(json!({"items": part((number("page[number]").unwrap() - 1) * PAGE), "total": all.len()})),
            "offset" => ok(json!(part(number("offset").unwrap_or(0)))),
            // Answers with the last page when there is no other.
            "clamped" => ok(json!(part(number("page").unwrap_or(1).min(3).saturating_sub(1) * PAGE))),
            // Entries with the same time change places between two questions.
            "shaky" => {
                let page = number("page").unwrap_or(1);
                let at = if page > 1 && s.shaky { (page - 1) * PAGE - 1 } else { (page - 1) * PAGE };
                ok(json!(part(at)))
            }
            "same" => ok(json!(part(0))),
            // Measurements without a name: 1, 2, then twelve times 0, then 3. Behind the end is nothing, an error, or
            // the last page again.
            "still" | "strict" | "stuck" => {
                let all: Vec<Json> = [1, 2].into_iter().chain([0; 12]).chain([3]).map(|v| json!({"sensor": "a", "wert": v})).collect();
                let from = number("offset").unwrap_or_else(|| (number("page").unwrap_or(1) - 1) * PAGE);
                match path {
                    "strict" if from >= all.len() => (404, none(), none()),
                    "stuck" => ok(Json::from(all[from.min(all.len() - 1)..].iter().take(PAGE).cloned().collect::<Vec<_>>())),
                    _ => ok(Json::from(all.into_iter().skip(from).take(PAGE).collect::<Vec<_>>())),
                }
            }
            // The last page looks like some before it. With an offset the service goes back to fill it.
            "full" => {
                let all: Vec<Json> = [1, 2, 0, 0, 0, 0, 3, 0, 0, 0].into_iter().map(|v| json!({"sensor": "a", "wert": v})).collect();
                let from = number("offset").unwrap_or_else(|| (number("page").unwrap_or(1) - 1) * PAGE);
                ok(Json::from(all.into_iter().skip(from.min(8)).take(PAGE).collect::<Vec<_>>()))
            }
            "refilled" => {
                let all: Vec<Json> = [1, 2, 0, 0, 3].into_iter().map(|v| json!({"sensor": "a", "wert": v})).collect();
                let from = number("offset").unwrap_or(0);
                ok(Json::from(all.into_iter().skip(if from < 5 { from } else { 3 }).take(PAGE).collect::<Vec<_>>()))
            }
            "blank" => {
                let from = (number("page").unwrap_or(1) - 1) * PAGE;
                if from < all.len() { ok(json!(part(from))) } else { (200, none(), none()) }
            }
            "all" => ok(Json::from(all.clone())),
            "nothing" => (s.orders.len() as u16 * 100, none(), none()),
            "null" if s.orders.is_empty() => ok(Json::Null),
            "null" => ok(Json::from(all.clone())),
            // It knows in which hour something was, but writes only what the clocks show.
            "clocks" => ok(json!(all.iter().map(|o| json!({"id": o["id"], "stand": o["updated_at"].as_str().unwrap().trim_end_matches('Z')})).collect::<Vec<_>>())),
            "graphql" if method == "POST" => {
                let from = sent["variables"]["after"].as_str().map_or(0, |a| a.parse().unwrap());
                if !sent["query"].as_str().unwrap().contains("orders") {
                    return ok(json!({"errors": [{"message": "Syntaxfehler"}], "data": null}));
                }
                let next = from + PAGE;
                ok(json!({"data": {"orders": {"nodes": part(from), "pageInfo": {"hasNextPage": next < all.len(), "endCursor": next.to_string()}}}}))
            }
            "rates" => ok(json!({"base": "EUR", "rates": {"2026-12-01": {"USD": 1.1}, "2026-12-02": {"USD": 1.2, "CHF": 0.95}}})),
            _ => (404, none(), none()),
        }
    }
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const FIELDS: &str = "felder:\n  id: ganzzahl\n  kunde: {typ: text, spalte: customer.name}\n  betrag: {typ: \"dezimal(12,2)\", spalte: total}\n  stand: {typ: zeitpunkt, spalte: updated_at}\n";

impl Folder {
    fn new(name: &str, g: &Service) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-rest-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("zugang")).unwrap();
        let f = Folder(dir);
        f.source(g, "", "");
        f
    }

    fn source(&self, g: &Service, user: &str, more: &str) {
        fs::write(self.0.join("zugang/quellen.yaml"), format!("{{\"shop\": {{adresse: \"rest:http://{user}127.0.0.1:{}/api/v1\", passwort: geheim{more}}}}}", g.1)).unwrap();
    }

    /// One table of raw data.
    fn table(&self, text: &str) {
        fs::create_dir_all(self.0.join("tabellen")).unwrap();
        fs::write(self.0.join("tabellen/bestellung_roh.yaml"), format!("tabelle: bestellung_roh\nart: rohdaten\nquelle: shop\n{text}")).unwrap();
    }

    fn app(&self, args: &[&str]) -> Result<String, String> {
        let mut args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        args.insert(1, self.0.display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args, &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[track_caller]
    fn loads(&self, what: &str) -> String {
        let out = self.app(&["ausfuehren"]).unwrap();
        assert!(out.contains(what), "{what} is not in:\n{out}");
        out
    }

    #[track_caller]
    fn fails(&self, what: &str) {
        let e = self.app(&["ausfuehren"]).unwrap_err();
        assert!(e.contains(what) && !e.contains("geheim"), "{what} is not in, or the secret is:\n{e}");
    }

    #[track_caller]
    fn holds(&self, sql: &str, rows: &[&str]) {
        let store = jssdb_persist::Store::open(self.0.join("datenbank")).unwrap();
        let r = jssdb_platform::query(sql, store.database()).unwrap();
        let show = |row: &Vec<_>| r.schema.fields.iter().zip(row).map(|(f, v)| f.show(v)).collect::<Vec<_>>().join("|");
        assert_eq!(r.rows.iter().map(show).collect::<Vec<_>>(), rows, "{sql}");
    }

    #[track_caller]
    fn holds_all(&self, n: i64) {
        self.holds("SELECT COUNT(*) AS n, COUNT(DISTINCT id) AS m, SUM(betrag) AS s FROM bestellung_roh", &[&format!("{n}|{n}|{:.2}", n as f64 * (n as f64 + 2.0) / 2.0)]);
    }
}

#[test]
fn every_way_to_the_next_page_brings_all() {
    let g = Service::start();
    for (path, more) in [
        ("link", "seiten: {verweis: kopfzeile}"),
        ("body", "eintraege: orders\nseiten: {verweis: _links.next.href}"),
        ("mark", "eintraege: results\nseiten: {merker: paging.next.after, parameter: after}"),
        ("last", "eintraege: data\nseiten: {letzte: id, parameter: starting_after, solange: has_more}"),
        ("last", "eintraege: data\nseiten: {letzte: id, parameter: starting_after}"),
        ("numbers", "eintraege: items\nseiten: {nummer: \"page[number]\"}"),
        ("offset", "seiten: {versatz: offset}"),
        ("clamped", "seiten: {nummer: page}"), ("blank", "seiten: {nummer: page}"),
        ("all", ""),
    ] {
        // Those that count begin with the first page by themselves.
        let path = if path == "numbers" { "numbers?page[number]=1" } else { path };
        let f = Folder::new("pages", &g);
        g.state().busy = 1;
        f.table(&format!("abruf: \"{path}\"\n{more}\n{FIELDS}"));
        let out = f.loads("vollständig gelesen, 5 Zeilen");
        assert!(!out.contains("weitere Seiten"), "{out}");
        f.holds_all(5);
        f.loads("die Quelle ist unverändert");
        // What is gone there is gone here.
        let gone = g.state().orders.pop().unwrap();
        f.loads("vollständig gelesen, 4 Zeilen");
        g.state().orders.push(gone);
    }
}

#[test]
fn an_empty_answer_is_no_empty_table() {
    let g = Service::start();
    let f = Folder::new("nothing", &g);
    f.table(&format!("abruf: \"null\"\n{FIELDS}"));
    f.loads("vollständig gelesen, 5 Zeilen");
    g.state().orders.truncate(2);
    f.table(&format!("abruf: nothing\n{FIELDS}"));
    f.fails("die Antwort ist leer (Status 200)");
    f.holds("SELECT COUNT(*) AS n FROM bestellung_roh", &["5"]);
    // Some write an empty list so.
    g.state().orders.clear();
    f.table(&format!("abruf: \"null\"\n{FIELDS}"));
    f.loads("liefert keine Zeilen mehr, deshalb ist bestellung_roh jetzt leer");
}

#[test]
fn the_hour_that_comes_twice_is_read_twice() {
    let g = Service::start();
    let f = Folder::new("clocks", &g);
    let at = |n: i64, time: &str| (n, String::new(), 1.0, format!("2026-10-25T{time}:00Z"));
    g.state().orders = vec![at(1, "01:50"), at(2, "02:55")];
    f.table("abruf: clocks\nneu_ab: {feld: stand, parameter: since}\nfelder:\n  id: ganzzahl\n  stand: zeitpunkt\n");
    f.loads("2 Zeilen");
    g.state().orders.extend([at(3, "02:05"), at(4, "02:40"), at(5, "03:10")]);
    f.loads("3 Änderungen");
    f.loads("keine neuen Änderungen");
    f.holds("SELECT COUNT(*) AS n FROM bestellung_roh", &["5"]);
}

#[test]
fn pages_that_look_the_same_do_not_end_the_reading() {
    let g = Service::start();
    let f = Folder::new("alike", &g);
    for (path, pages) in [("still", "nummer: page"), ("still", "versatz: offset"), ("stuck", "nummer: page")] {
        f.table(&format!("abruf: {path}\nseiten: {{{pages}}}\nfelder:\n  sensor: text\n  wert: ganzzahl\n"));
        f.app(&["ausfuehren"]).unwrap();
        f.holds("SELECT COUNT(*) AS n, SUM(wert) AS s FROM bestellung_roh", &["15|6"]);
    }
    for (path, pages, rows) in [("full", "nummer: page", "10|6"), ("full", "versatz: offset", "10|6"), ("refilled", "versatz: offset", "5|6")] {
        f.table(&format!("abruf: {path}\nseiten: {{{pages}}}\nfelder:\n  sensor: text\n  wert: ganzzahl\n"));
        f.loads("wie alle dahinter, die ich angesehen habe. Ich nehme das als Ende");
        f.holds("SELECT COUNT(*) AS n, SUM(wert) AS s FROM bestellung_roh", &[rows]);
    }
    // An error behind the end stays one, and nothing is stored that is not complete.
    f.table("abruf: strict\nseiten: {nummer: page}\nfelder:\n  sensor: text\n  wert: ganzzahl\n");
    f.fails("das gibt es dort nicht");
}

#[test]
fn pages_that_are_missing_are_noticed() {
    let g = Service::start();
    let f = Folder::new("missing", &g);
    for (path, more) in [("link", ""), ("body", "eintraege: orders"), ("mark", "eintraege: results"), ("last", "eintraege: data"), ("numbers?page[number]=1", "eintraege: items")] {
        f.table(&format!("abruf: \"{path}\"\n{more}\n{FIELDS}"));
        f.loads("hat wohl weitere Seiten");
    }
    f.table(&format!("abruf: same\nseiten: {{nummer: page}}\n{FIELDS}"));
    f.fails("die zweite Seite von 'same' ist dieselbe");
    f.table(&format!("abruf: body\neintraege: bestellungen\n{FIELDS}"));
    f.fails("gibt es 'bestellungen' aus 'eintraege' nicht. Darin steht: _links, errors, orders");
    f.table(&format!("abruf: last\nseiten: {{letzte: nr, parameter: a}}\neintraege: data\n{FIELDS}"));
    f.fails("dem letzten Eintrag fehlt 'nr'");
}

#[test]
fn a_wrong_path_to_the_next_page_is_noticed() {
    let g = Service::start();
    let f = Folder::new("paths", &g);
    let news = "neu_ab: {feld: stand, parameter: since}";
    let table = |path: &str, pages: &str| f.table(&format!("abruf: {path}\nseiten: {pages}\n{news}\n{FIELDS}"));
    for (path, pages) in [
        ("mark", "{merker: paging.nxt, parameter: after}\neintraege: results"),
        ("last", "{letzte: id, parameter: starting_after, solange: hasmore}\neintraege: data"),
        ("body", "{verweis: links.next}\neintraege: orders"),
    ] {
        table(path, pages);
        f.loads("Stimmen die Pfade in 'seiten'?");
        // The next run does not take the first page for all there was.
        f.app(&["ausfuehren"]).unwrap();
        assert!(!g.state().asked.last().unwrap().contains("since="), "{:?}", g.state().asked.last());
    }
    table("mark", "{merker: paging.next.after, parameter: after}\neintraege: results");
    f.loads("vollständig gelesen, 5 Zeilen");
    f.holds_all(5);
}

#[test]
fn changes_during_a_run_come_later() {
    let g = Service::start();
    let f = Folder::new("alive", &g);
    g.state().alive = true;
    f.table(&format!("abruf: link\nseiten: {{verweis: kopfzeile}}\nneu_ab: {{feld: stand, parameter: since}}\n{FIELDS}"));
    f.loads("vollständig gelesen, 5 Zeilen");
    f.holds("SELECT id FROM bestellung_roh WHERE kunde = 'Neu' ORDER BY id", &["5"]);
    f.loads("1 Änderungen");
    f.holds("SELECT id FROM bestellung_roh WHERE kunde = 'Neu' ORDER BY id", &["1", "5"]);
    f.loads("keine neuen Änderungen");
}

#[test]
fn equal_entries_of_a_day_are_told_apart() {
    let g = Service::start();
    let day = |f: &Folder, id: &str| f.table(&format!("abruf: all\nneu_ab: {{feld: tag, parameter: since}}\nfelder:\n{id}  kunde: {{typ: text, spalte: customer.name}}\n  tag: {{typ: datum, spalte: updated_at}}\n"));
    // Without the number among the fields two entries look the same.
    let f = Folder::new("equal", &g);
    day(&f, "");
    f.loads("vollständig gelesen, 5 Zeilen");
    let mut twin = order(6, "05T10");
    twin.1 = "Kunde 5".into();
    g.state().orders.push(twin);
    f.loads("1 Änderungen");
    f.loads("keine neuen Änderungen");
    // There and back within a day: the last one counts.
    let f = Folder::new("back", &g);
    day(&f, "  id: ganzzahl\n");
    f.loads("vollständig gelesen, 6 Zeilen");
    for name in ["zu", "Kunde 5"] {
        g.state().orders[4].1 = name.into();
        f.loads("1 Änderungen");
    }
    f.loads("keine neuen Änderungen");
    f.holds("SELECT kunde FROM bestellung_roh WHERE id = 5 ORDER BY ladung", &["Kunde 5", "zu", "Kunde 5"]);
}

#[test]
fn entries_may_share_a_number() {
    let g = Service::start();
    for pages in ["", "seiten: {versatz: offset}\n"] {
        let f = Folder::new("shared", &g);
        let line = |n: i64, name: &str| (n, name.to_string(), 1.0, "2026-12-01T10:00:00Z".to_string());
        g.state().orders = vec![line(1, "x"), line(1, "y")];
        f.table(&format!("abruf: {}\n{pages}neu_ab: {{feld: stand, parameter: since}}\n{FIELDS}", if pages.is_empty() { "all" } else { "offset" }));
        let out = f.loads("vollständig gelesen, 2 Zeilen");
        assert!(!out.contains("auf zwei Seiten"), "{out}");
        f.loads("keine neuen Änderungen");
        f.loads("keine neuen Änderungen");
        g.state().orders[0].1 = "z".into();
        f.loads("1 Änderungen");
        f.loads("keine neuen Änderungen");
        f.holds("SELECT kunde FROM bestellung_roh ORDER BY kunde", &["x", "y", "z"]);
    }
}

#[test]
fn what_went_back_is_loaded_even_if_a_number_is_on_two_pages() {
    let g = Service::start();
    let f = Folder::new("split", &g);
    let line = |n: i64, name: &str| (n, name.to_string(), 1.0, "2026-12-01T10:00:00Z".to_string());
    f.table(&format!("abruf: offset\nseiten: {{versatz: offset}}\nneu_ab: {{feld: stand, parameter: since}}\n{FIELDS}"));
    g.state().orders = vec![line(1, "a"), line(2, "x")];
    f.loads("vollständig gelesen, 2 Zeilen");
    // From now on the lines of 1 are split over two pages.
    g.state().orders.push(line(1, "c"));
    f.loads("1 Änderungen");
    for name in ["b", "a"] {
        g.state().orders[0].1 = name.into();
        let out = f.loads("1 Änderungen");
        assert!(out.contains("auf zwei Seiten"), "{out}");
    }
    f.holds("SELECT kunde FROM bestellung_roh WHERE id = 1 ORDER BY ladung", &["a", "c", "b", "a"]);
}

#[test]
fn a_secret_at_the_cut_of_a_message_stays_hidden() {
    let g = Service::start();
    let f = Folder::new("cut", &g);
    f.table(&format!("abruf: long\n{FIELDS}"));
    let e = f.app(&["ausfuehren"]).unwrap_err();
    assert!(e.contains("xxx") && !e.contains("xg"), "{e}");
}

#[test]
fn later_runs_ask_only_for_news() {
    let g = Service::start();
    let f = Folder::new("news", &g);
    let table = |more: &str| format!("abruf: link?limit=2\nseiten: {{verweis: kopfzeile}}\nneu_ab: {{feld: stand, parameter: since{more}}}\n{FIELDS}");
    f.table(&table(""));
    f.loads("vollständig gelesen, 5 Zeilen");
    f.loads("keine neuen Änderungen");
    assert!(g.state().asked.last().unwrap().contains("since=2026-12-05T09%3A5"), "{:?}", g.state().asked);
    // One at the very same time, a changed one and a new one. The first page has one that is known.
    g.state().orders[0] = (1, "Neu".into(), 9.0, "2026-12-06T10:00:00Z".into());
    g.state().orders.extend([order(6, "05T10"), order(7, "07T10")]);
    f.loads("3 Änderungen");
    f.loads("keine neuen Änderungen");
    f.holds("SELECT COUNT(*) AS n FROM bestellung_roh", &["8"]);
    f.holds("SELECT kunde FROM bestellung_roh WHERE id = 1 ORDER BY ladung", &["Kunde 1", "Neu"]);
    // A failure between two pages leaves everything as it was.
    g.state().orders.extend([order(8, "08T10"), order(9, "09T10"), order(10, "10T10")]);
    g.state().breaks = Some("from=2".into());
    f.fails("meldet Fehler 500: Datenbank weg, ...");
    f.holds("SELECT COUNT(*) AS n FROM bestellung_roh", &["8"]);
    f.loads("3 Änderungen");
    // An entry from the future does not hide what comes until then.
    g.state().orders.push((99, "Falsche Uhr".into(), 1.0, "2099-01-01T00:00:00Z".into()));
    f.loads("1 Änderungen");
    let now = jiff::Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string();
    g.state().orders.push((100, "Gerade".into(), 1.0, now));
    f.loads("1 Änderungen");
    f.loads("keine neuen Änderungen");
    // Another question reads everything anew.
    f.table(&table(", form: datum"));
    f.loads("vollständig gelesen, 12 Zeilen");
    f.loads("keine neuen Änderungen");
    assert!(g.state().asked.iter().any(|a| a.split_once("since=").is_some_and(|s| s.1.len() == "2026-12-31 ".len())), "{:?}", g.state().asked.last());
}

#[test]
fn a_service_that_ignores_the_question_loses_nothing() {
    let g = Service::start();
    let f = Folder::new("deaf", &g);
    f.table(&format!("abruf: offset\nseiten: {{versatz: offset}}\nueberlappung: 60\nneu_ab: {{feld: stand, parameter: since, beginn: \"2026-12-03T00:00:00Z\"}}\n{FIELDS}"));
    f.loads("vollständig gelesen, 3 Zeilen");
    g.state().deaf = true;
    g.state().orders.push(order(6, "06T10"));
    let out = f.loads("1 Änderungen");
    assert!(out.contains("auch 4 ältere Einträge als gefragt (ab 2026-12-05T08:5"), "{out}");
    f.holds("SELECT COUNT(*) AS n FROM bestellung_roh", &["4"]);
}

#[test]
fn entries_that_move_between_pages_come_later() {
    let g = Service::start();
    let f = Folder::new("shaky", &g);
    let table = |more: &str| f.table(&format!("abruf: shaky\nseiten: {{nummer: page}}\n{more}\n{FIELDS}"));
    table("neu_ab: {feld: stand, parameter: since}");
    f.loads("vollständig gelesen, 5 Zeilen");
    g.state().orders.extend([order(6, "06T10"), order(7, "07T10"), order(8, "08T10")]);
    g.state().shaky = true;
    let out = f.loads("1 Einträge kamen auf zwei Seiten");
    assert!(out.contains("3 Änderungen"), "{out}");
    g.state().shaky = false;
    f.loads("keine neuen Änderungen");
    f.holds_all(8);
    // The last page came short this time.
    g.state().shaky = true;
    g.state().orders.extend([order(9, "08T10"), order(10, "08T10"), order(11, "08T10")]);
    f.loads("kamen auf zwei Seiten");
    g.state().shaky = false;
    f.app(&["ausfuehren"]).unwrap();
    f.holds_all(11);
    table("");
    g.state().shaky = true;
    f.loads("kamen auf zwei Seiten");
}

#[test]
fn what_is_sent_needs_permission() {
    let g = Service::start();
    let f = Folder::new("sent", &g);
    let table = |query: &str| format!("abruf: graphql\ngraphql: |\n  query($after: String, $since: String) {{ {query}(first: 2, after: $after) {{ nodes {{ id }} }} }}\neintraege: data.orders.nodes\n\
        seiten: {{merker: data.orders.pageInfo.endCursor, parameter: variables.after, solange: data.orders.pageInfo.hasNextPage}}\nneu_ab: {{feld: stand, parameter: variables.since}}\n{FIELDS}");
    f.table(&table("orders"));
    f.fails("--darf-senden");
    assert!(g.state().asked.is_empty());
    f.source(&g, "", ", senden: ja");
    f.loads("vollständig gelesen, 5 Zeilen");
    g.state().orders.push(order(6, "06T10"));
    f.loads("1 Änderungen");
    f.holds_all(6);
    f.table(&table("falsch"));
    f.fails("der Dienst meldet Fehler: Syntaxfehler");
}

#[test]
fn there_are_many_ways_to_sign_in() {
    let g = Service::start();
    let f = Folder::new("sign", &g);
    f.table(&format!("abruf: all\n{FIELDS}"));
    let oauth = format!(", anmeldung: \"oauth http://127.0.0.1:{}/token lesen\"", g.1);
    for (user, more) in [("", ""), ("leser@", ""), ("", ", anmeldung: bearer"), ("", ", anmeldung: kopfzeile X-Key"), ("", ", anmeldung: parameter api_key"), ("app@", &oauth)] {
        f.source(&g, user, more);
        f.app(&["ausfuehren", "--neu"]).unwrap();
        f.holds_all(5);
    }
    assert!(g.state().asked.iter().any(|a| a.contains("grant_type=client_credentials&scope=lesen&client_id=app&client_secret=geheim")));
    // The service forgets its tokens.
    f.source(&g, "falsch@", "");
    f.fails("Nutzer, Passwort oder Schlüssel stimmen nicht: falsch");
    f.source(&g, "", ", anmeldung: kopfzeile X-Key");
    f.table(&format!("abruf: all\nkopfzeilen: {{x-key: a}}\n{FIELDS}"));
    f.fails("ist die für die Anmeldung");
    for (user, more) in [("a@", ", anmeldung: bearer"), ("", ", anmeldung: \"oauth http://127.0.0.1/x\""), ("", ", anmeldung: ausweis"), ("a@", ", anmeldung: \"oauth http://firma.example/x\"")] {
        f.source(&g, user, more);
        assert!(f.app(&["ausfuehren"]).is_err(), "{user} {more}");
    }
}

#[test]
fn entries_can_have_names_and_lists() {
    let g = Service::start();
    let f = Folder::new("names", &g);
    f.table("abruf: rates\neintraege: rates\nfelder:\n  tag: {typ: datum, aus_nachricht: schluessel}\n  usd: {typ: \"dezimal(9,4)\", spalte: USD}\n  chf: {typ: \"dezimal(9,4)\", spalte: CHF}\n");
    f.loads("vollständig gelesen, 2 Zeilen");
    f.holds("SELECT tag, usd, chf FROM bestellung_roh ORDER BY tag", &["2026-12-01|1.1000|NULL", "2026-12-02|1.2000|0.9500"]);
    f.table("abruf: rates\neintraege: rates\nfelder:\n  usd: {typ: \"dezimal(9,4)\", spalte: USD}\n");
    f.fails("Haben die Einträge dort Namen");
    f.table("abruf: all\nzeilen_aus: lines\nfelder:\n  id: ganzzahl\n  sku: text\n  qty: ganzzahl\n");
    f.loads("vollständig gelesen, 5 Zeilen");
    f.holds("SELECT COUNT(*) AS n, SUM(qty) AS q FROM bestellung_roh", &["10|20"]);
}

#[test]
fn a_model_is_proposed_from_an_answer() {
    let g = Service::start();
    for (path, lines) in [
        ("link", "seiten: {verweis: kopfzeile}\nzeilen_aus: \"lines\"\n"), ("body", "eintraege: \"orders\"\nseiten: {verweis: \"_links.next.href\"}"), ("mark", "eintraege: \"results\"\nseiten: {merker: \"paging.next.after\", parameter: after}"),
    ] {
        let f = Folder::new("proposal", &g);
        let out = f.app(&["vorschlag", path, "--quelle", "shop", "--name", "bestellung"]).unwrap();
        let raw = fs::read_to_string(f.0.join("tabellen/bestellung_roh.yaml")).unwrap();
        assert!(raw.contains(&format!("abruf: \"{path}\"\n")) && raw.contains(lines), "{raw}");
        assert!(out.contains("'neu_ab'"), "{out}");
        f.loads("vollständig gelesen, 5 Zeilen");
        f.holds("SELECT COUNT(*) AS n FROM bestellung", &["10"]);
    }
    let f = Folder::new("proposal", &g);
    let e = f.app(&["quelle", "shop"]).unwrap_err();
    assert!(e.contains("sagt nicht selbst, was es dort gibt"), "{e}");
}

#[test]
fn mistakes_in_the_model_are_explained() {
    let g = Service::start();
    let f = Folder::new("wrong", &g);
    for (text, what) in [
        ("abruf: https://firma.de/x", "nur der Pfad"),
        ("abruf: a/%2E%2e/b", "nicht aus dem Pfad"),
        ("abruf: a?api_key=x", "wie ein Geheimnis"),
        ("abruf: a?_method=DELETE", "'_method'"),
        ("abruf: a?x=1&%5Fmethod=DELETE", "'_method'"),
        ("abruf: a\nkopfzeilen: {X-HTTP-Method-Override: DELETE}", "'_method'"),
        ("abruf: a\nseiten: {nummer: _method}", "'_method'"),
        ("abruf: a\nneu_ab: {feld: stand, parameter: _method, wert: \"DELETE{wert}\"}", "'_method'"),
        ("abruf: a\nkopfzeilen: {Authorization: x}", "gehört nicht in das Modell"),
        ("abruf: a\nsende: '{x'", "kein JSON"),
        ("abruf: a\nsende: '{}'\ngraphql: x", "gehen nicht zusammen"),
        ("abruf: a\nseiten: {nummer: page, versatz: x}", "genau eines"),
        ("abruf: a\nseiten: {verweis: next, ab: 1}", "gehört nicht zu 'verweis'"),
        ("abruf: a\nseiten: {merker: next}", "parameter"),
        ("abruf: a\nneu_ab: {feld: kunde, parameter: x}", "vom Typ ganzzahl, datum oder zeitpunkt"),
        ("abruf: a\nneu_ab: {feld: id, parameter: x, form: datum}", "nur für Zeiten"),
        ("abruf: a\nneu_ab: {feld: stand, parameter: q, wert: x}", "{wert}"),
        ("abruf: a\nneu_ab: stand", "muss so aussehen"),
        ("abruf: a\nueberlappung: 5", "braucht 'neu_ab'"),
        ("abruf: a\nthema: b", "thema"),
        ("thema: b", "braucht 'abruf' statt 'thema'"),
    ] {
        f.table(&format!("{text}\n{FIELDS}"));
        let e = f.app(&["ausfuehren"]).unwrap_err();
        assert!(e.contains(what), "{text}: {what} is not in:\n{e}");
    }
    assert!(g.state().asked.is_empty());
}
