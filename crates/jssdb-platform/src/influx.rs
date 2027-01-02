//! InfluxDB as a source. Versions 1 and 2, and everything else that speaks their language, are asked in
//! InfluxQL, version 3 in SQL. Both only ever read.

use crate::connect::{Access, Connection, Described, Texts};
use crate::exact::Meter;
use crate::model::Type;
use crate::web_client::{self, Address, Way, basic, harmless, patiently, unreachable, way};
use jssdb_types::Meaning;
use jssdb_types::time::{format_timestamp, parse_timestamp};
use serde_json::{Map, Value as Json};
use std::cell::Cell;
use std::collections::BTreeSet;
use std::io::BufReader;
use std::rc::Rc;
use std::time::Duration;
use ureq::Agent;

pub const PREFIX: &str = "influxdb:";
pub const EXAMPLE: &str = "influxdb:https://SERVER:8086/DATENBANK";

/// The column that every row has.
const TIME: &str = "time";

/// One device whose clock is years ahead would otherwise hide everything that comes after it from `neu_ab`.
const UNTIL_NOW: &str = "WHERE time <= now()\n";

/// Minutes that proposals go back for values that arrive late.
const LATE: u32 = 60;

/// As long as a query of the other databases may take.
const PATIENCE: Duration = Duration::from_secs(3600);

/// So many rows come at once. The server holds them in its memory, and so do we.
const CHUNK: &str = "10000";

/// An address, taken apart.
struct Place {
    /// Without a slash at the end.
    url: String,
    user: Option<String>,
    database: String,
    /// What version 1 calls a retention policy.
    policy: Option<String>,
}

/// An address, taken apart by the rules that hold for all services.
fn place(a: Address) -> Result<Place, String> {
    let wrong = |what: &str| format!("die Adresse muss so aussehen: {EXAMPLE} oder influxdb:https://NUTZER@SERVER:8086/DATENBANK?rp=AUFBEWAHRUNG. {what}");
    // Behind another server it can have a path of its own before the database.
    let server = a.url.find("://").map_or(0, |i| i + 3);
    let (before, database) = a.url[server..].rsplit_once('/').unwrap_or_default();
    let database = decoded(database).filter(|d| !d.is_empty()).ok_or_else(|| wrong("Die Datenbank fehlt, in Version 2 heißt sie Bucket"))?;
    let policy = match &a.options[..] {
        [] => None,
        [(k, p)] if k == "rp" => Some(decoded(p).filter(|p| !p.is_empty()).ok_or_else(|| wrong(""))?),
        _ => return Err(wrong("Hinter dem Fragezeichen geht nur rp=, der Name der Aufbewahrung (retention policy). Ein Token gehört nicht in die Adresse, der Befehl fragt danach")),
    };
    let user = a.user.as_deref().map(|u| decoded(u).ok_or_else(|| wrong(""))).transpose()?;
    Ok(Place { url: format!("{}{before}", &a.url[..server]), user, database, policy })
}

pub fn check_address(address: &str) -> Result<(), String> {
    place(Address::check(address, PREFIX, EXAMPLE)?).map(|_| ())
}

/// A part of an address with its `%20`. `None` if they make no text.
fn decoded(text: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        out.push(match first {
            b'%' => {
                let digits = after.get(..2).filter(|d| d.iter().all(u8::is_ascii_hexdigit))?;
                rest = &after[2..];
                u8::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?
            }
            b => *b,
        });
    }
    String::from_utf8(out).ok().filter(|t| !t.chars().any(char::is_control))
}

pub struct Influx {
    agent: Agent,
    way: Way,
    place: Place,
    sign: Option<String>,
    /// What no message may show.
    secrets: Vec<String>,
    /// Version 3, which is asked in SQL.
    sql: bool,
}

/// What comes back, one after the other.
struct Answers {
    all: serde_json::StreamDeserializer<'static, serde_json::de::IoRead<BufReader<Meter<ureq::BodyReader<'static>>>>, Json>,
    sum: Rc<Cell<u64>>,
}

impl Iterator for Answers {
    type Item = serde_json::Result<Json>;

    fn next(&mut self) -> Option<Self::Item> {
        self.sum.set(0);
        self.all.next()
    }
}

/// Takes a piece of a series: its columns, its tags and its rows.
type Piece<'a> = &'a mut dyn FnMut(&[String], &Map<String, Json>, Vec<Vec<Json>>) -> Result<(), String>;

/// What the server says is wrong: JSON in several forms, or only a text.
fn complaint(body: &str) -> String {
    let json = serde_json::from_str::<Json>(body).ok();
    let said = json.as_ref().and_then(|v| ["error", "message"].iter().find_map(|k| v.get(k)?.as_str()));
    let text: String = said.unwrap_or(body).trim().chars().take(600).collect();
    if text.contains("file limit") || text.contains("query-file-limit") {
        return "InfluxDB 3 Core liest in einer Abfrage nur etwa die letzten drei Tage. Grenze die Abfrage ein, etwa mit WHERE time >= now() - INTERVAL '2 days', \
                oder erhöhe auf dem Server --query-file-limit, bis alles einmal geladen ist. Mit 'neu_ab' liest danach jeder Lauf nur Neues".into();
    }
    format!("die Datenbank meldet: {text}")
}

const OTHER: &str = "unter der Adresse antwortet etwas anderes als InfluxDB";

fn lost(e: &serde_json::Error) -> String {
    if e.is_io() || e.is_eof() { format!("die Antwort brach ab, deshalb wird nichts davon gespeichert: {e}") } else { format!("{OTHER}: {e}") }
}

impl Influx {
    pub fn connect(a: &Access) -> Result<Influx, String> {
        let place = place(Address::read(&a.address, PREFIX, EXAMPLE, &a.trust)?)?;
        let secret = a.password.as_deref().unwrap_or("");
        let sign = match &place.user {
            Some(u) => Some(basic(u, a.password.as_deref())),
            None if secret.is_empty() => None,
            None if secret.chars().all(|c| c.is_ascii_graphic()) => Some(format!("Token {secret}")),
            None => return Err("das ist kein Token: darin stehen Leerzeichen oder Umlaute. Für die Anmeldung mit Passwort gehört der Nutzer in die Adresse: influxdb:https://NUTZER@SERVER:8086/DATENBANK".into()),
        };
        let secrets = [Some(secret.to_string()), sign.as_ref().and_then(|s| Some(s.split_once(' ')?.1.to_string()))].into_iter().flatten().collect();
        let way = way(&place.url);
        let mut out = Influx { agent: web_client::agent(&a.trust, way, PATIENCE)?, way, place, sign, secrets, sql: false };
        let answer = out.call("/ping", &[], true)?;
        let version = answer.headers().get("x-influxdb-version").and_then(|v| v.to_str().ok()).unwrap_or_default();
        out.sql = version.trim_start_matches('v').starts_with("3.");
        Ok(out)
    }

    fn call(&self, path: &str, query: &[(&str, &str)], packed: bool) -> Result<ureq::http::Response<ureq::Body>, String> {
        let ask = || {
            let request = self.agent.get(format!("{}{path}", self.place.url)).header("Accept", "application/json");
            let request = query.iter().fold(request, |r, (k, v)| r.query(k, v));
            let request = self.sign.iter().fold(request, |r, s| r.header("Authorization", s));
            let request = if packed { request } else { request.header("Accept-Encoding", "identity") };
            request.call()
        };
        let mut answer = patiently(ask).map_err(|e| unreachable(&self.place.url, self.way, &e))?;
        let status = answer.status().as_u16();
        if status < 300 {
            // Rows that end with a line are whole wherever the answer breaks off. The length of what came compressed
            // is not known here any more, which is why it is not asked for.
            if !packed && answer.body().content_length().is_none() && !answer.headers().contains_key("transfer-encoding") {
                return Err("der Server oder ein Proxy davor sagt nicht, wo die Antwort endet. Ob sie vollständig ist, lässt sich so nicht erkennen, deshalb wird nichts davon gespeichert".into());
            }
            return Ok(answer);
        }
        let body = answer.body_mut().with_config().limit(1 << 20).read_to_string().unwrap_or_default();
        Err(match status {
            301..=308 => "der Server verweist auf eine andere Adresse. Trag diese als Quelle ein".into(),
            401 if self.place.user.is_some() => "Nutzer oder Passwort stimmen nicht".into(),
            401 if self.sign.is_some() => "das Token stimmt nicht. Mit Version 1 gehört der Nutzer in die Adresse: influxdb:https://NUTZER@SERVER:8086/DATENBANK".into(),
            401 => "der Server verlangt eine Anmeldung: ein Token, oder in Version 1 einen Nutzer in der Adresse".into(),
            _ if body.trim().is_empty() => format!("der Server meldet Fehler {status}. Antwortet unter der Adresse InfluxDB?"),
            _ => self.complaint(&body),
        })
    }

    fn complaint(&self, body: &str) -> String {
        // Hidden first, because a secret that is cut in two would not be found.
        complaint(&harmless(body, &self.secrets.iter().map(String::as_str).collect::<Vec<_>>()))
    }

    /// `packed` if the answer itself says where it ends, so that it may come compressed.
    fn answers(&self, path: &str, query: &[(&str, &str)], packed: bool) -> Result<Answers, String> {
        let body = self.call(path, query, packed)?.into_body();
        // What was asked for can be large, and only a piece of it is in memory at any time.
        let body = body.into_with_config().limit(u64::MAX).reader();
        let sum = Rc::new(Cell::new(0));
        let body = BufReader::with_capacity(1 << 16, Meter { inner: body, sum: sum.clone() });
        Ok(Answers { all: serde_json::Deserializer::from_reader(body).into_iter(), sum })
    }

    /// Ask in InfluxQL.
    fn series(&self, q: &str, each: Piece) -> Result<(), String> {
        let mut query = vec![("db", self.place.database.as_str()), ("q", q), ("epoch", "u"), ("chunked", "true"), ("chunk_size", CHUNK)];
        query.extend(self.place.policy.as_deref().map(|p| ("rp", p)));
        let odd = || OTHER.to_string();
        // Each piece says whether another one follows.
        let mut more = true;
        for answer in self.answers("/query", &query, true)? {
            let mut answer = answer.map_err(|e| lost(&e))?;
            if let Some(e) = answer.get("error").and_then(Json::as_str) {
                return Err(self.complaint(e));
            }
            let Some(Json::Array(results)) = answer.get_mut("results").map(Json::take) else { return Err(odd()) };
            for mut result in results {
                if let Some(e) = result.get("error").and_then(Json::as_str) {
                    return Err(self.complaint(e));
                }
                more = result.get("partial").and_then(Json::as_bool) == Some(true);
                let Some(Json::Array(series)) = result.get_mut("series").map(Json::take) else { continue };
                for s in series {
                    let Json::Object(mut s) = s else { return Err(odd()) };
                    let Some(Json::Array(columns)) = s.remove("columns") else { return Err(odd()) };
                    let columns: Vec<String> = columns.iter().filter_map(Json::as_str).map(str::to_string).collect();
                    let tags = match s.remove("tags") {
                        Some(Json::Object(t)) => t,
                        _ => Map::new(),
                    };
                    let Json::Array(rows) = s.remove("values").unwrap_or(Json::Array(Vec::new())) else { return Err(odd()) };
                    let rows = rows.into_iter().map(|r| match r {
                        Json::Array(r) if r.len() == columns.len() => Ok(r),
                        _ => Err(odd()),
                    });
                    each(&columns, &tags, rows.collect::<Result<_, _>>()?)?;
                }
            }
        }
        if more { Err("die Antwort brach ab, deshalb wird nichts davon gespeichert: es sollte noch mehr kommen".into()) } else { Ok(()) }
    }

    /// The first columns of what InfluxQL answers about the database.
    fn show(&self, q: &str) -> Result<Vec<Vec<String>>, String> {
        let mut out = Vec::new();
        self.series(q, &mut |_, _, rows| {
            out.extend(rows.into_iter().map(|r| r.into_iter().filter_map(plain).collect()));
            Ok(())
        })?;
        Ok(out)
    }

    /// Ask in SQL, one row after the other. Empty values are left out.
    fn ask(&self, q: &str, each: &mut dyn FnMut(Map<String, Json>)) -> Result<(), String> {
        for answer in self.answers("/api/v3/query_sql", &[("db", &self.place.database), ("q", q), ("format", "jsonl")], false)? {
            match answer.map_err(|e| lost(&e))? {
                Json::Object(row) => each(row),
                _ => return Err(OTHER.into()),
            }
        }
        Ok(())
    }

    /// The types of some columns of a query, which reads no data.
    fn types(&self, sql: &str, columns: &[&str]) -> Result<Vec<String>, String> {
        let list: Vec<_> = columns.iter().enumerate().map(|(i, c)| format!("arrow_typeof(max(q.{})) AS c{i}", ident(c))).collect();
        let mut out = Vec::new();
        self.ask(&format!("SELECT {} FROM (\n{}\n) AS q WHERE 1 = 0", list.join(", "), inner(sql)?), &mut |mut row| {
            out = (0..columns.len()).map(|i| row.remove(&format!("c{i}")).and_then(plain).unwrap_or_default()).collect();
        })?;
        if out.len() == columns.len() { Ok(out) } else { Err("die Datenbank nennt die Typen der Spalten nicht".into()) }
    }

    /// Nothing came. InfluxQL says so as well if a name is wrong.
    fn exists(&self, names: &BTreeSet<String>) -> Result<(), String> {
        let there = self.tables()?;
        match names.iter().find(|n| !there.iter().any(|t| t.0 == **n)) {
            None => Ok(()),
            Some(n) => {
                let hint = crate::model::hint(n, there.iter().map(|t| t.0.as_str()));
                Err(format!("die Messung '{n}' gibt es dort nicht{hint}"))
            }
        }
    }

    fn tables(&self) -> Result<Vec<(String, Option<u64>)>, String> {
        let mut names = Vec::new();
        if self.sql {
            let q = "SELECT table_name FROM information_schema.tables WHERE table_schema = 'iox' ORDER BY table_name";
            self.ask(q, &mut |mut row| names.extend(row.remove("table_name").and_then(plain)))?;
        } else {
            names = self.show("SHOW MEASUREMENTS")?.into_iter().filter_map(|r| r.into_iter().next()).collect();
            let database = &self.place.database;
            // A database that does not exist has no measurements either, and nobody says so.
            if names.is_empty() && !self.show("SHOW DATABASES")?.iter().any(|r| r.first() == Some(database)) {
                return Err(format!("die Datenbank '{database}' gibt es dort nicht, oder der Zugang darf sie nicht lesen"));
            }
        }
        Ok(names.into_iter().map(|n| (n, None)).collect())
    }

    fn read_influxql(&self, text: &str, columns: &[&str], from: Option<&str>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String> {
        let q = Query::parse(text)?;
        let from = from.map(|f| parse_timestamp(f).ok_or_else(|| format!("'{f}' ist keine Zeit"))).transpose()?;
        let mut came = false;
        self.series(&q.with(from, limit), &mut |heads, tags, rows| {
            came |= !rows.is_empty();
            // The time is always the first one, whatever it is called.
            let found = |c: &&str| match heads.iter().position(|h| h == c) {
                Some(i) => Ok(Ok(i)),
                None if tags.contains_key(*c) => Ok(Err(tags.get(*c).cloned().and_then(plain).filter(|t| !t.is_empty()))),
                None => {
                    let all = || heads.iter().chain(tags.keys()).map(String::as_str);
                    let hint = crate::model::hint(c, all());
                    Err(format!("die Spalte \"{c}\" fehlt im Ergebnis{hint} Vorhanden sind: {}", all().collect::<Vec<_>>().join(", ")))
                }
            };
            let places: Vec<Result<usize, Option<String>>> = columns.iter().map(found).collect::<Result<_, _>>()?;
            for r in rows {
                let time = r.first().and_then(Json::as_i64).ok_or("InfluxDB nennt zu einer Zeile keine Zeit")?;
                // A group that began before has only some of its values here. Its time is that of its beginning.
                if from.is_some_and(|f| time < f) {
                    continue;
                }
                let value = |p: &Result<usize, Option<String>>| match p {
                    Ok(0) => Some(format_timestamp(time)),
                    Ok(i) => plain(r[*i].clone()),
                    Err(tag) => tag.clone(),
                };
                row(places.iter().map(value).collect());
            }
            Ok(())
        })?;
        if came || from.is_some() { Ok(()) } else { self.exists(&q.measurements) }
    }

    fn read_sql(&self, sql: &str, columns: &[&str], from: Option<(&str, &str)>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String> {
        let times: Vec<bool> = self.types(sql, columns)?.iter().map(|t| t.starts_with("Timestamp")).collect();
        // By number, so that no name can stand for two columns.
        let list: Vec<_> = columns.iter().enumerate().map(|(i, c)| format!("q.{} AS c{i}", ident(c))).collect();
        let mut q = format!("SELECT {} FROM (\n{}\n) AS q", list.join(", "), inner(sql)?);
        if let Some((column, value)) = from {
            let value = if value.get(1..).is_some_and(|v| v.contains('-')) { format!("TIMESTAMP '{value}'") } else { value.into() };
            q += &format!(" WHERE q.{0} >= {value} OR q.{0} IS NULL", ident(column));
        }
        let mut pass = |mut r: Map<String, Json>| {
            let value = |(i, time): (usize, &bool)| r.remove(&format!("c{i}")).and_then(plain).map(|t| if *time { micros(&t) } else { t });
            row(times.iter().enumerate().map(value).collect());
        };
        let Some(n) = limit else { return self.ask(&q, &mut pass) };
        if !columns.contains(&TIME) {
            return self.ask(&format!("{q} LIMIT {n}"), &mut pass);
        }
        // The newest rows are like those that will come. Version 3 Core may refuse to look at all of them.
        let newest = format!("ORDER BY q.\"{TIME}\" DESC LIMIT {n}");
        self.ask(&format!("{q} {newest}"), &mut pass).or_else(|_| self.ask(&format!("{q} WHERE q.\"{TIME}\" >= now() - INTERVAL '1 day' {newest}"), &mut pass))
    }
}

/// A value as `csv::value` reads it.
fn plain(v: Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s),
        // Never with an exponent, which decimals do not have.
        Json::Number(n) if n.is_f64() => n.as_f64().map(|f| f.to_string()),
        v => Some(v.to_string()),
    }
}

/// A time with no more than the millionths of a second that exist here.
fn micros(t: &str) -> String {
    t.split_once('.').map_or(t.into(), |(t, f)| format!("{t}.{}", &f[..f.len().min(6)]))
}

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// A name in InfluxQL, where a backslash keeps it open.
fn influx_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n"))
}

/// A query in SQL, ready to stand within another one.
fn inner(sql: &str) -> Result<&str, String> {
    // The server takes one query and refuses to change anything. This is for the message.
    let sql = sql.trim_end().trim_end_matches(';').trim_end();
    if sql.is_empty() { Err("die Abfrage ist leer".into()) } else { Ok(sql) }
}

/// What a query in InfluxQL is made of.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// A word or a number, as it is written.
    Word(String),
    /// A name in quotes, without them.
    Name(String),
    /// A text or a pattern between slashes.
    Text,
    Sign(char),
}

/// The tokens with the places where they begin and end.
fn tokens(text: &str) -> Result<Vec<(Token, usize, usize)>, String> {
    let open = || "in der Abfrage fehlt ein Ende: von einem Text, einem Namen, einem Muster oder einem Kommentar".to_string();
    let mut out: Vec<(Token, usize, usize)> = Vec::new();
    let mut at = 0;
    while let Some(c) = text[at..].chars().next() {
        let (begin, rest) = (at, &text[at..]);
        // From behind the first character to behind the one that ends it.
        let closed = |end: char| {
            let mut kept = false;
            let found = rest.char_indices().skip(1).find(|(_, c)| {
                let ends = !kept && *c == end;
                kept = !kept && *c == '\\';
                ends
            });
            found.map(|(i, c)| begin + i + c.len_utf8()).ok_or_else(open)
        };
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let token = match c {
            c if c.is_whitespace() => {
                at += c.len_utf8();
                continue;
            }
            '-' if rest.starts_with("--") => {
                at += rest.find('\n').unwrap_or(rest.len());
                continue;
            }
            '/' if rest.starts_with("/*") => {
                at += rest.find("*/").ok_or_else(open)? + 2;
                continue;
            }
            '"' => {
                at = closed('"')?;
                Token::Name(text[begin + 1..at - 1].replace("\\\"", "\"").replace("\\\\", "\\"))
            }
            '\'' => {
                at = closed('\'')?;
                Token::Text
            }
            // Behind a value it divides.
            // It could be both: a product or all columns, and what follows a pattern or a divisor.
            '/' if out.last().is_some_and(|t| t.0 == Token::Sign('*')) => return Err("hinter * geht kein /".into()),
            '/' if !out.last().is_some_and(|(t, ..)| match t {
                Token::Word(w) => !["from", "select", "by", "where", "and", "or"].contains(&w.to_lowercase().as_str()),
                Token::Name(_) | Token::Text => true,
                Token::Sign(c) => *c == ')',
            }) => {
                at = closed('/')?;
                // There only `\/` keeps a pattern open, and a second backslash before it changes nothing.
                if text[begin..at].contains("\\\\") || text[begin..at].contains('\n') {
                    return Err("zwei \\ hintereinander oder ein Zeilenumbruch gehen in einem Muster zwischen / nicht, weil sie nicht überall gleich verstanden werden".into());
                }
                Token::Text
            }
            c if word(c) => {
                at += rest.find(|c| !word(c)).unwrap_or(rest.len());
                Token::Word(text[begin..at].into())
            }
            c => {
                at += c.len_utf8();
                Token::Sign(c)
            }
        };
        out.push((token, begin, at));
    }
    Ok(out)
}

/// A query in InfluxQL, and where a condition can be put into it.
struct Query<'a> {
    text: &'a str,
    /// Behind the word WHERE, if there is one.
    condition: Option<usize>,
    /// Where the part with the measurements and the condition ends.
    end: usize,
    /// Behind the whole query, without a `;`.
    last: usize,
    /// Whether it says itself in which order or how many rows come.
    limited: bool,
    /// Why new rows cannot be asked for alone.
    whole: Option<String>,
    /// The measurements that it names outright.
    measurements: BTreeSet<String>,
}

/// Functions whose value for a group of time follows from the points in it alone, and which get the time of the
/// group. Not INTEGRAL, which also takes the point before, nor TOP, which keeps the times of its points.
const OF_GROUP: [&str; 13] =
    ["count", "sum", "mean", "median", "mode", "spread", "stddev", "min", "max", "first", "last", "percentile", "distinct"];
/// Functions of a single value.
const OF_VALUE: [&str; 18] = [
    "abs", "acos", "asin", "atan", "atan2", "ceil", "cos", "exp", "floor", "ln", "log", "log2", "log10", "pow", "round", "sin", "sqrt", "tan",
];
/// Words before a bracket that are no functions.
const WORDS: [&str; 13] = ["select", "from", "where", "and", "or", "by", "in", "as", "not", "time", "now", "fill", "tz"];

/// A SELECT, or a bracket that is none.
#[derive(Default)]
struct Level {
    select: bool,
    /// A function that makes one row of several.
    folds: Option<String>,
    timed: bool,
}

impl Level {
    /// Why the rows of this SELECT cannot be had for a part of the time.
    fn whole(&self) -> Option<String> {
        self.folds.as_ref().filter(|_| !self.timed).map(|f| format!("{f} ohne GROUP BY time(...)"))
    }
}

/// Whether a word stands anywhere, even in a text or a comment. So no other reading of the query can find it.
fn has_word(text: &str, word: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let part = |c: char| c.is_ascii_alphabetic() || c == '_';
    text.match_indices(word).any(|(i, _)| {
        // Digits belong to a name only if it begins with something else.
        let before = text[..i].trim_end_matches(|c: char| c.is_ascii_digit());
        !before.ends_with(part) && !text[i + word.len()..].starts_with(|c: char| part(c) || c.is_ascii_digit())
    })
}

impl Query<'_> {
    fn parse(text: &str) -> Result<Query<'_>, String> {
        let text = text.trim_end_matches(|c: char| c.is_whitespace() || c == ';');
        // Both would do harm, so they are looked for without regard to what is a text or a comment.
        if text.contains(';') {
            return Err("es geht nur eine Abfrage, und ein ';' darf nur an ihrem Ende stehen, auch in Texten und Kommentaren".into());
        }
        if has_word(text, "into") {
            return Err("INTO geht nicht, weil es in die Quelle schreibt. Das Wort darf auch in Namen, Texten und Kommentaren nicht allein stehen".into());
        }
        let all = tokens(text)?;
        let word = |i: usize| match all.get(i) {
            Some((Token::Word(w), ..)) => w.to_lowercase(),
            _ => String::new(),
        };
        let sign = |i: usize, c: char| all.get(i).is_some_and(|t| t.0 == Token::Sign(c));
        if word(0) != "select" {
            return Err("die Abfrage muss mit SELECT beginnen. Gefragt wird in InfluxQL, nicht in Flux".into());
        }
        let last = all.last().map_or(0, |t| t.2);
        let mut q = Query { text, condition: None, end: last, last, limited: false, whole: None, measurements: BTreeSet::new() };
        let (mut levels, mut from, mut ended) = (vec![Level { select: true, ..Level::default() }], false, false);
        for (i, (token, begin, behind)) in all.iter().enumerate() {
            let w = word(i);
            match token {
                Token::Sign('(') => levels.push(Level { select: word(i + 1) == "select", ..Level::default() }),
                Token::Sign(')') => {
                    let done = levels.pop().filter(|_| !levels.is_empty()).ok_or("in der Abfrage gibt es eine ')' zu viel")?;
                    q.whole = q.whole.or(done.whole());
                }
                _ => {}
            }
            // A name in quotes can be that of a function as well.
            let function = match token {
                _ if w == "distinct" => w.clone(),
                Token::Word(_) if sign(i + 1, '(') && !WORDS.contains(&w.as_str()) => w.clone(),
                Token::Name(n) if sign(i + 1, '(') => n.to_lowercase(),
                _ => String::new(),
            };
            let select = levels.iter_mut().rev().find(|l| l.select);
            if OF_GROUP.contains(&function.as_str()) {
                select.into_iter().for_each(|l| _ = l.folds.get_or_insert(function.to_uppercase()));
            } else if !function.is_empty() && !OF_VALUE.contains(&function.as_str()) {
                q.whole = Some(function.to_uppercase());
            } else if w == "time" && sign(i + 1, '(') {
                select.into_iter().for_each(|l| l.timed = true);
            }
            let values = word(i + 2);
            if w == "fill" && sign(i + 1, '(') && ["previous", "linear"].contains(&values.as_str()) {
                q.whole = Some(format!("fill({values})"));
            }
            // Only names that stand alone, without a policy before or behind.
            let before = word(i.saturating_sub(1));
            if before == "from" && !sign(i + 1, '.') {
                match token {
                    Token::Name(n) => _ = q.measurements.insert(n.clone()),
                    Token::Word(n) => _ = q.measurements.insert(n.clone()),
                    _ => {}
                }
            }
            if ["limit", "offset", "slimit", "soffset"].contains(&w.as_str()) {
                q.whole = Some(w.to_uppercase());
            }
            if levels.len() > 1 {
                continue;
            }
            from |= w == "from";
            match w.as_str() {
                "where" if from && q.condition.is_none() => q.condition = Some(*behind),
                "group" | "order" | "limit" | "offset" | "slimit" | "soffset" | "fill" | "tz" if from && !ended => {
                    (q.end, ended) = (*begin, true);
                }
                _ => {}
            }
            q.limited |= from && ["order", "limit", "offset", "slimit", "soffset", "tz"].contains(&w.as_str());
        }
        q.whole = q.whole.or(levels[0].whole());
        if levels.len() > 1 {
            return Err("in der Abfrage fehlt eine ')'".into());
        }
        if !from {
            return Err("in der Abfrage fehlt FROM mit der Messung".into());
        }
        Ok(q)
    }

    /// The query for what is not before `from`, in millionths of a second, because `tz` would move a written time,
    /// and for not more than `limit` rows, the newest.
    fn with(&self, from: Option<i64>, limit: Option<u32>) -> String {
        let (text, end) = (self.text, self.end);
        let mut out = match (from, self.condition) {
            (None, _) => text[..end].to_string(),
            // Lines, because a comment may come before.
            (Some(f), None) => format!("{}\nWHERE time >= {f}u\n", &text[..end]),
            (Some(f), Some(at)) => format!("{} time >= {f}u AND (\n{}\n)\n", &text[..at], &text[at..end]),
        };
        out += &text[end..self.last];
        if let Some(n) = limit.filter(|_| !self.limited) {
            out += &format!("\nORDER BY time DESC LIMIT {n}");
        }
        out
    }
}

impl Connection for Influx {
    fn tables(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        Influx::tables(self)
    }

    fn describe(&mut self, table: &str) -> Result<Described, String> {
        self.exists(&[table.to_string()].into())?;
        let time = Type { ty: Type::INTEGER.ty, meaning: Meaning::Timestamp };
        let mut columns = vec![(TIME.to_string(), Some(time))];
        let mut key = Vec::new();
        let sql = if self.sql {
            let q = format!("SELECT column_name, data_type FROM information_schema.columns WHERE table_schema = 'iox' AND table_name = '{}' ORDER BY ordinal_position", table.replace('\'', "''"));
            self.ask(&q, &mut |mut row| {
                let mut get = |k: &str| row.remove(k).and_then(plain).unwrap_or_default();
                let (name, ty) = (get("column_name"), get("data_type"));
                if name == TIME {
                    return;
                }
                let is_tag = ty.starts_with("Dictionary");
                if is_tag {
                    key.push(name.clone());
                }
                columns.push((name, Some(match ty.as_str() {
                    "Int64" | "UInt64" => Type::INTEGER,
                    "Float64" => Type::FLOAT,
                    "Boolean" => Type::BOOL,
                    _ => Type::TEXT,
                })));
            })?;
            let list: Vec<_> = columns.iter().map(|c| format!("  {}", ident(&c.0))).collect();
            format!("SELECT\n{}\nFROM {}\n{UNTIL_NOW}", list.join(",\n"), ident(table))
        } else {
            let of = influx_ident(table);
            key = self.show(&format!("SHOW TAG KEYS FROM {of}"))?.into_iter().filter_map(|r| r.into_iter().next()).collect();
            let mut fields: Vec<(String, Type)> = Vec::new();
            for r in self.show(&format!("SHOW FIELD KEYS FROM {of}"))? {
                let [name, ty] = &r[..] else { continue };
                let ty = match ty.as_str() {
                    "integer" | "unsigned" => Type::INTEGER,
                    "float" => Type::FLOAT,
                    "boolean" => Type::BOOL,
                    _ => Type::TEXT,
                };
                // Some shards can have another type. InfluxDB reads whole numbers as others then.
                match fields.iter_mut().find(|f| f.0 == *name) {
                    Some(f) if ty == Type::FLOAT => f.1 = ty,
                    Some(_) => {}
                    None => fields.push((name.clone(), ty)),
                }
            }
            let mut list = vec![format!("  {TIME}")];
            for k in &key {
                let both = fields.iter().any(|f| f.0 == *k);
                list.push(format!("  {}{}", influx_ident(k), if both { "::tag" } else { "" }));
                columns.push((k.clone(), Some(Type::TEXT)));
            }
            for (name, ty) in fields {
                let both = key.contains(&name);
                let heading = if both { format!("{name}_feld") } else { name.clone() };
                list.push(format!("  {}{}", influx_ident(&name), if both { format!("::field AS {}", influx_ident(&heading)) } else { String::new() }));
                columns.push((heading, Some(ty)));
            }
            format!("SELECT\n{}\nFROM {of}\n{UNTIL_NOW}", list.join(",\n"))
        };
        key.push(TIME.into());
        Ok(Described { sql, columns, key, since: Some((TIME.into(), LATE)) })
    }

    fn headings(&mut self, _: &str) -> Result<Vec<String>, (Option<usize>, String)> {
        Ok(Vec::new())
    }

    fn ordered(&mut self, sql: &str, column: &str) -> Result<(), String> {
        if self.sql {
            let ty = self.types(sql, &[column])?.remove(0);
            let good = ["Int", "UInt", "Float", "Decimal", "Date", "Timestamp", "Null"].iter().any(|g| ty.starts_with(g));
            return if good { Ok(()) } else { Err(format!(
                "'neu_ab' geht nicht mit der Spalte \"{column}\", weil sie in der Abfrage vom Typ {ty} ist und anders sortiert wird. Nimm die Spalte \"{TIME}\", wie sie in der Datenbank steht")) };
        }
        if column != TIME {
            return Err(format!("'neu_ab' geht bei InfluxDB nur mit der Spalte \"{TIME}\", nicht mit \"{column}\""));
        }
        match Query::parse(sql)?.whole {
            Some(what) => Err(format!("'neu_ab' geht nicht mit {what}, weil dafür auch ältere Werte nötig sind und das Ergebnis falsch würde. Gruppiere nach Zeit, \
                                       rechne es in der Umrechnung, oder lass 'neu_ab' weg")),
            None => Ok(()),
        }
    }

    fn read(&mut self, sql: &str, columns: &[&str], from: Option<(&str, &str)>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String> {
        match self.sql {
            true => self.read_sql(sql, columns, from, limit, row),
            false => self.read_influxql(sql, columns, from.map(|f| f.1), limit, row),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_complete_and_without_secrets() {
        let of = |a: &str| place(Address::check(a, PREFIX, EXAMPLE).unwrap()).unwrap();
        let p = of("influxdb:https://leser@db.firma.de/influx/Werk%20S%C3%BCd?rp=ein%20jahr");
        assert_eq!((p.url.as_str(), p.user.as_deref(), p.database.as_str(), p.policy.as_deref()), ("https://db.firma.de/influx", Some("leser"), "Werk Süd", Some("ein jahr")));
        let p = of("influxdb:http://localhost:8086/werk/");
        assert_eq!((p.url.as_str(), p.user, p.database.as_str(), p.policy), ("http://localhost:8086", None, "werk", None));
        for bad in ["influxdb:db:8086/werk", "influxdb:https://db:8086", "influxdb:https://db:8086/", "influxdb:https://a:b@db:8086/werk", "influxdb:https://db:8086/werk?token=x",
            "influxdb:https://db:8086/werk?rp=a&token=x", "influxdb:https://a,b/werk", "influxdb:https://db:8086/%zz", "influxdb:https://db:8086/a%0Ab"] {
            assert!(check_address(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn conditions_come_to_the_right_place() {
        let with = |q: &str| Query::parse(q).unwrap().with(Some(7), None).replace('\n', " ");
        assert_eq!(with("SELECT a FROM m"), "SELECT a FROM m WHERE time >= 7u ");
        assert_eq!(with("SELECT a FROM m -- where\n;"), "SELECT a FROM m WHERE time >= 7u ");
        assert_eq!(with("select a from m where x = 1 OR y = 'group by' -- ?\nGROUP BY h;"), "select a from m where time >= 7u AND (  x = 1 OR y = 'group by' -- ?  ) GROUP BY h");
        // Only the outer one, which also holds within.
        assert_eq!(with("SELECT s FROM (SELECT SUM(a) AS s FROM m WHERE b > 1 GROUP BY time(1h)) tz('UTC')"),
            "SELECT s FROM (SELECT SUM(a) AS s FROM m WHERE b > 1 GROUP BY time(1h))  WHERE time >= 7u tz('UTC')");
        assert_eq!(with(r#"SELECT "a" / "b", c FROM /where (/ WHERE h =~ /limit/ LIMIT 5"#), r#"SELECT "a" / "b", c FROM /where (/ WHERE time >= 7u AND (  h =~ /limit/  ) LIMIT 5"#);
        assert_eq!(with(r#"SELECT "where" FROM "a \" limit" "#), r#"SELECT "where" FROM "a \" limit" WHERE time >= 7u "#);
        let newest = |q: &str| Query::parse(q).unwrap().with(None, Some(9));
        assert_eq!(newest("SELECT a FROM m"), "SELECT a FROM m\nORDER BY time DESC LIMIT 9");
        assert_eq!(newest("SELECT a FROM m LIMIT 3"), "SELECT a FROM m LIMIT 3");
    }

    #[test]
    fn queries_that_write_or_need_old_values_are_told() {
        for bad in ["DROP MEASUREMENT m", "SELECT a FROM m; DROP MEASUREMENT m", "SELECT a INTO b FROM m", "SELECT a/**/INTO/**/b FROM m", "SELECT a", "SELECT a FROM (m", "SELECT a FROM m)", "SELECT 'a FROM m", "",
            "SELECT \"a\" / 2 INTO b FROM m WHERE c = 1 / 3",
            r"SELECT /a|\\/, '/ INTO b FROM m -- ' FROM m", r"SELECT /a|\\/, 1 FROM m", "SELECT a * /'/ FROM m", "SELECT \"a\"into\"b\"FROM m", "SELECT 1into b FROM m", "SELECT a FROM m -- ; x"] {
            assert!(Query::parse(bad).is_err(), "{bad}");
        }
        assert!(Query::parse(r"SELECT a_into, into2, a1into, pinto FROM m WHERE h =~ /a\/b/").is_ok());
        let whole = |q: &str| Query::parse(q).unwrap().whole;
        for good in ["SELECT round(mean(a)) / 2 FROM m WHERE (b > 1 AND (c = 2)) GROUP BY time(1h), h", "SELECT a, abs(b) FROM m", "SELECT max(s) FROM (SELECT sum(a) AS s FROM m GROUP BY time(1h)) GROUP BY time(1d)",
            "SELECT s FROM (SELECT count(distinct(a)) AS s FROM m GROUP BY time(1h))"] {
            assert_eq!(whole(good), None, "{good}");
        }
        for bad in ["SELECT sum(a) FROM m", "SELECT last(a) FROM m GROUP BY h", "SELECT DISTINCT a FROM m", "SELECT integral(a) FROM m GROUP BY time(1h)", "SELECT top(a, 2) FROM m GROUP BY time(1h)", "SELECT \"TOP\"(a, 2) FROM m GROUP BY time(1h)",
            "SELECT bottom(a, 2) FROM m", "SELECT sample(a, 2) FROM m", "SELECT neu(a) FROM m GROUP BY time(1h)", "SELECT mean(s) FROM (SELECT sum(a) AS s FROM m GROUP BY h) GROUP BY time(1h)", "SELECT sum(s) FROM (SELECT sum(a) AS s FROM m GROUP BY time(1h))"] {
            assert!(whole(bad).is_some(), "{bad}");
        }
        assert_eq!(whole("SELECT CUMULATIVE_SUM(a) FROM m").as_deref(), Some("CUMULATIVE_SUM"));
        assert_eq!(whole("SELECT mean(a) FROM m GROUP BY time(1h) fill( previous )").as_deref(), Some("fill(previous)"));
        assert_eq!(whole("SELECT a FROM (SELECT a FROM m LIMIT 5)").as_deref(), Some("LIMIT"));
        assert_eq!(whole("SELECT \"limit\", mean(a) FROM m GROUP BY time(1h) fill(0)"), None);
        assert_eq!(Query::parse("SELECT a FROM (SELECT b FROM \"x y\"), z").unwrap().measurements, ["x y".to_string()].into());
        assert!(Query::parse("SELECT a FROM woche.\"x y\"").unwrap().measurements.is_empty());
    }

    #[test]
    fn values_arrive_as_they_can_be_read() {
        let show = |t: &str| plain(serde_json::from_str(t).unwrap());
        for (from, to) in [("21.0", "21"), ("1e-9", "0.000000001"), ("12345678901234567", "12345678901234567"), ("0.1", "0.1"), ("true", "true"), ("\"\"", "")] {
            assert_eq!(show(from).as_deref(), Some(to));
        }
        assert_eq!(show("null"), None);
        assert_eq!([micros("2026-01-01T00:00:00.123456789"), micros("2026-01-01T00:00:00")], ["2026-01-01T00:00:00.123456", "2026-01-01T00:00:00"]);
    }
}
