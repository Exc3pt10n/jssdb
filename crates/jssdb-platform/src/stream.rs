//! Streams of messages as sources: what a kind of broker must be able to do, and how a message
//! becomes rows.

use crate::connect::{Access, Trust};
use crate::csv::{Bad, Format, value};
use crate::exact;
use crate::kafka::{self, Kafka};
use crate::mqtt::{self, Mqtt};
use crate::odata::{self, OData};
use crate::model::{Field, Origin, Topic, Type};
use crate::rest::{self, Rest};
use jssdb_types::{Meaning, Value};
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::path::Path;

/// What a stream brought.
#[derive(Clone, Debug, Default)]
pub struct Message {
    pub topic: String,
    /// Where it is in the stream, for people.
    pub place: String,
    /// Microseconds since 1970, in UTC.
    pub time: Option<i64>,
    pub key: Option<Vec<u8>>,
    /// Kafka has messages without any, which mean that what the key names is gone.
    pub content: Option<Vec<u8>>,
}

/// How far a table has read: for each part of a stream what the next message there is. Stored
/// together with the rows, so that a crash neither loses a message nor counts it twice.
pub type Positions = BTreeMap<String, String>;

/// The part of the positions with the number of the last row.
pub const NUMBER: &str = "nummer";

/// What came of asking for news.
#[derive(Debug, Default)]
pub struct Read {
    pub messages: Vec<Message>,
    pub positions: Positions,
    /// There are more.
    pub more: bool,
    pub warnings: Vec<String>,
    /// It is the beginning of all that the source has, not what came after something.
    pub whole: bool,
}

pub trait Stream {
    /// Try the address and the password, and say what is there.
    fn check(&mut self) -> Result<String, String>;
    /// With the number of messages, if it is known.
    fn topics(&mut self) -> Result<Vec<(String, Option<u64>)>, String>;
    /// Some messages to propose a model from. What can be had only once is kept for `table`.
    fn sample(&mut self, table: &str, topic: &str, most: usize) -> Result<Vec<Message>, String>;
    /// There is no such table after all. Whether messages are kept for another try, since nobody can send them again.
    fn forget(&mut self, _table: &str, _topic: &str) -> bool {
        false
    }
    /// The names of the values that tell one thing from another, if the source knows them.
    fn key(&mut self, _: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Whether the source still has everything, so that a table can be read anew.
    fn read_again(&self) -> bool {
        false
    }
    /// What the model calls a part of such a source.
    fn word(&self) -> &'static str {
        "thema"
    }
    /// What the model says about a table, before it is read.
    fn prepare(&mut self, _table: &str, _: &Origin, _: &[Field]) {}
    /// What came out with a sample: lines for the table, and questions.
    fn told(&mut self) -> (String, Vec<String>) {
        Default::default()
    }
    /// What came after `from`, but not many more than `most` messages, for one table. Does not wait
    /// for new ones. `from` is stored, so nobody will ask for what was before it again.
    fn read(&mut self, table: &str, topic: &str, from: &Positions, most: usize) -> Result<Read, String>;
}

pub fn is_stream(address: &str) -> bool {
    [kafka::PREFIX, mqtt::PREFIX, odata::PREFIX, rest::PREFIX].iter().any(|p| address.starts_with(p))
}

pub fn check_address(address: &str) -> Result<(), String> {
    match address {
        a if a.starts_with(mqtt::PREFIX) => mqtt::check_address(a),
        a if a.starts_with(odata::PREFIX) => odata::check_address(a),
        a if a.starts_with(rest::PREFIX) => rest::check_address(a),
        a => kafka::check_address(a),
    }
}

/// `source` is its name in the project.
pub fn connect(a: &Access, project: &Path, source: &str) -> Result<Box<dyn Stream>, String> {
    if a.address.starts_with(mqtt::PREFIX) {
        return Ok(Box::new(Mqtt::new(a, project, source)));
    }
    if a.address.starts_with(odata::PREFIX) {
        return Ok(Box::new(OData::connect(a)?));
    }
    if a.address.starts_with(rest::PREFIX) {
        return Ok(Box::new(Rest::connect(a)?));
    }
    Ok(Box::new(Kafka::connect(a)?))
}

/// The user and the servers of an address like `kafka://USER@SERVER:9092,SERVER2:9092?key=value`.
pub struct Parts<'a> {
    pub user: Option<&'a str>,
    pub servers: Vec<&'a str>,
    pub options: Vec<(&'a str, &'a str)>,
}

impl Parts<'_> {
    pub fn read<'a>(address: &'a str, prefix: &str, example: &str) -> Result<Parts<'a>, String> {
        let wrong = |what: &str| format!("die Adresse muss so aussehen: {example}. {what}");
        let rest = address.strip_prefix(prefix).ok_or_else(|| wrong(""))?;
        let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
        let (user, servers) = rest.rsplit_once('@').map_or((None, rest), |(u, s)| (Some(u), s));
        if user.is_some_and(|u| u.contains(':')) {
            return Err("das Passwort gehört nicht in die Adresse, sonst steht es im Verlauf der Befehle. Der Befehl fragt danach".into());
        }
        let port = |s: &str| s.rsplit_once(':').is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0));
        let servers: Vec<_> = servers.split(',').collect();
        if let Some(s) = servers.iter().find(|s| !port(s) || s.contains(['/', ' '])) {
            return Err(wrong(&format!("'{s}' ist kein Server mit Port")));
        }
        let options = options.split('&').filter(|o| !o.is_empty());
        let options = options.map(|o| o.split_once('=').ok_or_else(|| wrong(&format!("'{o}' ist keine Angabe")))).collect::<Result<_, _>>()?;
        Ok(Parts { user: user.filter(|u| !u.is_empty()), servers, options })
    }

    /// Whether all servers are this computer, where nobody can listen.
    pub fn is_local(&self) -> bool {
        let host = |s: &&str| s.rsplit_once(':').map_or(*s, |s| s.0).to_string();
        self.servers.iter().map(host).all(|h| ["localhost", "127.0.0.1", "[::1]"].contains(&h.as_str()))
    }

    pub fn encrypted(&self, trust: &Trust) -> bool {
        *trust != Trust::Unencrypted && !self.is_local()
    }
}

/// What a field of a table takes from a message, besides its content.
#[derive(Clone, Debug, PartialEq)]
pub enum About {
    /// A running number of the rows of the table, in the order in which they came.
    Number,
    Time,
    /// The topic, or one of its levels, counted from 1.
    Topic(Option<usize>),
    Key,
    /// All of it as text.
    Content,
    /// Whether the row is gone; only from the log of a database.
    Gone,
}

impl About {
    pub const NAMES: &str = "nummer, zeit, thema, thema/1 (seine erste Ebene), schluessel oder inhalt, bei 'aenderungen_von' nummer, zeit oder geloescht";

    /// Whether a change in the log of a database has it.
    pub fn is_logged(&self) -> bool {
        matches!(self, About::Number | About::Time | About::Gone)
    }

    pub fn parse(s: &str) -> Option<About> {
        Some(match s {
            "nummer" => About::Number,
            "zeit" => About::Time,
            "thema" => About::Topic(None),
            "schluessel" => About::Key,
            "inhalt" => About::Content,
            "geloescht" => About::Gone,
            s => About::Topic(Some(s.strip_prefix("thema/")?.parse().ok().filter(|n| *n > 0)?)),
        })
    }

    pub fn fits(&self, ty: Type) -> bool {
        match self {
            About::Number => ty == Type::INTEGER,
            About::Time => ty.meaning == Meaning::Timestamp,
            About::Topic(None) => ty == Type::TEXT,
            About::Gone => ty == Type::BOOL,
            About::Topic(_) | About::Key | About::Content => true,
        }
    }
}

/// A step into JSON: the name of an entry or a place in a list, counted from 0.
fn step<'a>(at: &'a Json, name: &str) -> Option<&'a Json> {
    match at {
        Json::Object(o) => o.get(name),
        Json::Array(a) => a.get(name.parse::<usize>().ok()?),
        _ => None,
    }
}

/// What a path such as `geraet.werte.0.wert` leads to. Names may contain dots themselves.
pub fn find<'a>(at: &'a Json, path: &str) -> Option<&'a Json> {
    if let Some(v) = step(at, path) {
        return Some(v);
    }
    path.match_indices('.').find_map(|(i, _)| find(step(at, &path[..i])?, &path[i + 1..]))
}

/// As it would stand in a file, or nothing for an empty value. Lists and objects stay JSON.
pub fn text(v: &Json) -> Option<String> {
    match v {
        Json::Null => None,
        Json::String(s) => Some(s.clone()),
        v => Some(v.to_string()),
    }
}

/// A point in time as programs write it: ISO 8601, in UTC if it says how far it is from there, or
/// seconds, milli- or microseconds since 1970.
fn moment(s: &str) -> Option<Value> {
    if let Ok(t) = s.parse::<jiff::Timestamp>() {
        return Some(Value::Int64(t.as_microsecond()));
    }
    // A calendar and a clock without anything between: 20260102103000, also with milliseconds.
    if let 14 | 17 = s.len() && s.bytes().all(|b| b.is_ascii_digit()) {
        let part = if s.len() > 14 { format!(".{}", &s[14..]) } else { String::new() };
        let text = format!("{}-{}-{} {}:{}:{}{part}", &s[..4], &s[4..6], &s[6..8], &s[8..10], &s[10..12], &s[12..14]);
        return value(&text, Type { ty: jssdb_types::DataType::Int64, meaning: Meaning::Timestamp }, &Format::default());
    }
    // Seconds, milliseconds and microseconds up to the year 2286. Smaller ones are days or something else.
    let n: f64 = s.parse().ok()?;
    let factor = match n.abs() {
        1e8..1e10 => 1e6,
        1e10..1e13 => 1e3,
        1e14..1e16 => 1.0,
        _ => return None,
    };
    Some(Value::Int64((n * factor).round() as i64))
}

/// The value of a field, or why there is none.
pub fn typed(text: &str, ty: Type) -> Option<Value> {
    if ty == Type::TEXT {
        return Some(Value::Utf8(text.into()));
    }
    if let Some(v) = value(text, ty, &Format::default()) {
        // Eight digits are a day in SAP, but no point in time here.
        if ty.meaning != Meaning::Timestamp || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Some(v);
        }
    }
    match ty.meaning {
        Meaning::Timestamp | Meaning::Instant => moment(text.trim()),
        Meaning::Date => match moment(text.trim())? {
            Value::Int64(t) => Some(Value::Int64(t.div_euclid(86_400_000_000))),
            _ => None,
        },
        // No model has them.
        Meaning::Long(_) => None,
        // JSON knows numbers like 1e3 and 5.0.
        Meaning::Plain | Meaning::Decimal(_) => {
            let text = text.trim();
            let n: f64 = text.parse().ok().filter(|n: &f64| n.is_finite() && text.contains(['e', 'E', '.']))?;
            let all = exact::plain(text).and_then(|t| value(&t, ty, &Format::default()));
            // Programs that calculate with floats write 1.1 as 1.1000000000000001. Longer ones would lose digits.
            let short = format!("{n}");
            let digits = short.bytes().filter(u8::is_ascii_digit).count();
            all.or_else(|| (digits <= 15).then(|| value(&short, ty, &Format::default())).flatten())
        }
    }
}

/// How much of a message is kept when it is set aside.
const KEPT: usize = 2000;

/// The rows of a message, numbered from `number` on. What does not fit comes second.
pub fn rows(m: &Message, topic: &Topic, fields: &[Field], number: &mut i64) -> (Vec<Vec<Value>>, Vec<Bad>) {
    let whole = m.content.as_deref().map(String::from_utf8_lossy);
    let mut next = || {
        *number += 1;
        *number
    };
    let bad = |line: i64, column: &str, value: &str, reason: String| Bad {
        line: line as usize,
        column: column.into(),
        value: value.chars().take(KEPT).collect(),
        reason: format!("{reason} ({})", m.place),
    };
    let needs = fields.iter().any(|f| f.message.is_none());
    let json = match &m.content {
        Some(bytes) if needs => match exact::read(bytes) {
            Ok(v) => Some(v),
            Err(e) => return (Vec::new(), vec![bad(next(), "", whole.as_deref().unwrap_or(""), format!("die Nachricht ist kein JSON: {e}"))]),
        },
        None if needs && !fields.iter().any(|f| matches!(f.message, Some(About::Key | About::Content))) => {
            return (Vec::new(), vec![bad(next(), "", "", "die Nachricht hat keinen Inhalt, und die Tabelle hat kein Feld mit 'aus_nachricht: schluessel'".into())]);
        }
        _ => None,
    };
    // Each entry of a list is a row of its own.
    let list = match (&json, &topic.list) {
        (Some(v), Some(path)) => match find(v, path) {
            Some(Json::Array(a)) => Some(a),
            Some(Json::Null) => return (Vec::new(), Vec::new()),
            _ => return (Vec::new(), vec![bad(next(), "", whole.as_deref().unwrap_or(""), format!("die Nachricht hat keine Liste '{path}'"))]),
        },
        (Some(Json::Array(a)), None) => Some(a),
        _ => None,
    };
    let entries: Vec<Option<&Json>> = list.map_or(vec![None], |a| a.iter().map(Some).collect());
    let (mut out, mut wrong) = (Vec::new(), Vec::new());
    for entry in entries {
        let number = next();
        let inside = |path: &str| entry.and_then(|e| find(e, path)).or_else(|| json.as_ref().and_then(|v| find(v, path)));
        if json.is_some() && !fields.iter().any(|f| f.message.is_none() && inside(&f.heading).is_some()) {
            let names: Vec<_> = fields.iter().filter(|f| f.message.is_none()).map(|f| f.heading.as_str()).collect();
            wrong.push(bad(number, "", whole.as_deref().unwrap_or(""), format!("die Nachricht hat keines der Felder {}", names.join(", "))));
            continue;
        }
        let one = |f: &Field| {
            let text = match &f.message {
                Some(About::Number) => return Ok(Value::Int64(number)),
                Some(About::Time) => return Ok(m.time.map_or(Value::Null, Value::Int64)),
                Some(About::Topic(None)) => Some(m.topic.clone()),
                Some(About::Topic(Some(n))) => m.topic.split('/').nth(n - 1).map(str::to_string),
                Some(About::Key) => m.key.as_deref().map(|k| String::from_utf8_lossy(k).into_owned()),
                // The model is refused before.
                Some(About::Gone) => None,
                Some(About::Content) => whole.as_deref().map(str::to_string),
                None => inside(&f.heading).and_then(text),
            };
            let Some(text) = text.filter(|t| f.ty == Type::TEXT || !t.trim().is_empty()) else { return Ok(Value::Null) };
            typed(&text, f.ty).ok_or_else(|| bad(number, &f.heading, &text, format!("ist kein Wert vom Typ {}", f.ty.name())))
        };
        match fields.iter().map(one).collect() {
            Ok(row) => out.push(row),
            Err(b) => wrong.push(b),
        }
    }
    (out, wrong)
}

/// Some messages as the lines of a table, to propose a model from.
#[derive(Default)]
pub struct Sample {
    /// Path, type if it is sure, and what it says about the message if it is no part of it.
    pub columns: Vec<(String, Option<Type>, Option<&'static str>)>,
    pub rows: Vec<Vec<String>>,
    pub list: Option<String>,
    /// Messages that do not look like the others.
    pub others: usize,
}

/// The names of all values in it and what is there. Lists stay as they are.
fn leaves<'a>(at: &'a Json, path: &str, out: &mut Vec<(String, &'a Json)>) {
    match at {
        Json::Object(o) if !o.is_empty() => {
            for (name, v) in o {
                leaves(v, &if path.is_empty() { name.clone() } else { format!("{path}.{name}") }, out);
            }
        }
        v if !path.is_empty() => out.push((path.into(), v)),
        _ => {}
    }
}

/// A message with the values of one row and the columns where they belong.
type Line<'a> = (&'a Message, Vec<(usize, Option<String>)>);

pub fn sample(messages: &[Message]) -> Result<Sample, String> {
    let all: Vec<(&Message, Json)> = messages.iter().filter_map(|m| Some((m, exact::read(m.content.as_deref()?).ok()?))).collect();
    let is_rows = |v: &Json| v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(Json::is_object));
    // A single list of objects in a message holds the rows, such as the positions of an order.
    let mut lists: Vec<String> = Vec::new();
    for (_, v) in &all {
        let mut found = Vec::new();
        leaves(v, "", &mut found);
        lists.extend(found.into_iter().filter(|(_, v)| is_rows(v)).map(|f| f.0));
    }
    lists.sort();
    lists.dedup();
    let mut out = Sample { list: if lists.len() == 1 { lists.pop() } else { None }, ..Sample::default() };
    let mut places: BTreeMap<String, usize> = BTreeMap::new();
    let mut lines: Vec<Line> = Vec::new();
    for (m, v) in &all {
        let empty = Vec::new();
        let entries: Vec<Option<&Json>> = match out.list.as_ref().map(|l| find(v, l)) {
            Some(Some(Json::Array(a))) => a.iter().map(Some).collect(),
            Some(_) => empty,
            None if v.is_array() => v.as_array().into_iter().flatten().map(Some).collect(),
            None => vec![None],
        };
        for entry in entries {
            let mut found = Vec::new();
            entry.into_iter().for_each(|e| leaves(e, "", &mut found));
            if !v.is_array() {
                let mut outer = Vec::new();
                leaves(v, "", &mut outer);
                outer.retain(|(p, _)| Some(p) != out.list.as_ref() && !found.iter().any(|f| f.0 == *p));
                found.extend(outer);
            }
            let line = found.into_iter().map(|(path, v)| {
                let next = places.len();
                (*places.entry(path).or_insert(next), text(v))
            });
            let line: Vec<_> = line.collect();
            if !line.is_empty() {
                lines.push((m, line));
            }
        }
    }
    let seen: std::collections::HashSet<*const Message> = lines.iter().map(|l| std::ptr::from_ref(l.0)).collect();
    out.others = messages.len() - seen.len();
    // Many devices send a value alone, and its topic says what it is.
    let plain = lines.len() < messages.len() - seen.len();
    if plain {
        places.clear();
        lines = messages.iter().filter(|m| m.content.is_some()).map(|m| (m, Vec::new())).collect();
        (out.list, out.others) = (None, messages.len() - lines.len());
    }
    let mut names: Vec<_> = places.into_iter().collect();
    names.sort_by_key(|n| n.1);
    out.rows = vec![vec![String::new(); names.len()]; lines.len()];
    for (row, (_, line)) in out.rows.iter_mut().zip(&lines) {
        for (at, v) in line {
            row[*at] = v.clone().unwrap_or_default();
        }
    }
    let time = Type { ty: jssdb_types::DataType::Int64, meaning: Meaning::Timestamp };
    let show = |v: Value| time.field("t", true).show(&v);
    let mut timed = false;
    for (at, (path, _)) in names.into_iter().enumerate() {
        let filled = || out.rows.iter().map(|r| r[at].as_str()).filter(|v| !v.is_empty());
        // Numbers count as times only in milliseconds, because those are too large to be much else.
        let is = |v: &str| v.contains('T') && moment(v).is_some() || v.len() == 13 && v.starts_with(['1', '2']) && moment(v).is_some();
        let is_time = filled().next().is_some() && filled().all(is);
        if is_time {
            for r in &mut out.rows {
                r[at] = moment(&r[at]).map_or(String::new(), show);
            }
            timed = true;
        }
        out.columns.push((path, is_time.then_some(time), None));
    }
    let mut about = |name: &str, ty: Option<Type>, how: &'static str, value: &dyn Fn(&Message) -> String| {
        if !out.columns.iter().any(|c| c.0 == name) {
            out.columns.push((name.into(), ty, Some(how)));
            out.rows.iter_mut().zip(&lines).for_each(|(r, l)| r.push(value(l.0)));
        }
    };
    if messages.iter().any(|m| m.topic != messages[0].topic) {
        about("thema", Some(Type::TEXT), "thema", &|m| m.topic.clone());
    }
    if plain {
        let content = |m: &Message| String::from_utf8_lossy(m.content.as_deref().unwrap_or(&[])).into_owned();
        about("wert", None, "inhalt", &content);
    }
    if !timed && messages.iter().all(|m| m.time.is_some()) {
        about("zeit", Some(time), "zeit", &|m| m.time.map_or(String::new(), |t| show(Value::Int64(t))));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_lead_into_lists_and_names_with_dots() {
        let v: Json = serde_json::from_str(r#"{"a": {"b.c": [1, {"d": 2}]}, "x.y": null}"#).unwrap();
        let at = |p: &str| find(&v, p).map(Json::to_string);
        assert_eq!(at("a.b.c.1.d").as_deref(), Some("2"));
        assert_eq!(at("a.b.c.0").as_deref(), Some("1"));
        assert_eq!(at("x.y").as_deref(), Some("null"));
        assert_eq!([at("a.b"), at("a.b.c.2"), at("")], [None, None, None]);
    }

    #[test]
    fn values_come_in_the_ways_of_json() {
        let time = Type::parse("zeitpunkt").unwrap();
        let noon = Some(Value::Int64(1_798_718_400_000_000));
        for s in ["2026-12-31T12:00:00Z", "2026-12-31T13:00:00+01:00", "2026-12-31T12:00:00", "2026-12-31 12:00", "1798718400", "1798718400000", "1798718400000000", "1798718400.0"] {
            assert_eq!(typed(s, time), noon, "{s}");
        }
        assert_eq!(typed("20261231", time), None);
        assert_eq!(typed("12", time), None);
        assert_eq!(typed("20261231120000", time), noon);
        assert_eq!(typed("20261231120000000", time), noon);
        assert_eq!(typed("20261231120000", Type::DATE), typed("2026-12-31", Type::DATE));
        // Milliseconds of 1970, and what is neither.
        assert_eq!(typed("15552000000", time), typed("1970-06-30T00:00:00Z", time));
        assert_eq!(["20261331120000", "99999999999999", "99999999999999999", "1e13"].map(|s| typed(s, time)), [None, None, None, None]);
        assert_eq!(typed("1798718400000", Type::DATE), typed("2026-12-31", Type::DATE));
        assert_eq!(typed("5.0", Type::INTEGER), Some(Value::Int64(5)));
        assert_eq!(typed("5.5", Type::INTEGER), None);
        assert_eq!(typed("1e3", Type::decimal(2)), Some(Value::Int64(100_000)));
        assert_eq!(typed("true", Type::BOOL), Some(Value::Bool(true)));
    }

    #[test]
    fn addresses_hold_no_password() {
        let read = |a| Parts::read(a, "kafka://", "kafka://SERVER:9092");
        let p = read("kafka://a@b.de@h1:9092,h2:9093?sasl=plain").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((p.user, p.servers, p.options), (Some("a@b.de"), vec!["h1:9092", "h2:9093"], vec![("sasl", "plain")]));
        for a in ["kafka://a:b@h:1", "kafka://h", "kafka://", "kafka://h:0", "kafka://h:1/x", "mqtt://h:1"] {
            assert!(read(a).is_err(), "{a}");
        }
        assert!(read("kafka://localhost:9092,[::1]:9093").unwrap_or_else(|e| panic!("{e}")).is_local());
    }

    #[test]
    fn long_numbers_keep_their_digits() {
        let show = |text: &str, ty: Type| typed(text, ty).map(|v| ty.field("x", true).show(&v));
        let money = Type::decimal(2);
        for (text, ty, is) in [("1234567890123456.780", money, Some("1234567890123456.78")), ("1e3", money, Some("1000.00")), ("1.1000000000000001", money, Some("1.10")),
            ("9007199254740993.0", Type::INTEGER, Some("9007199254740993")), ("5.0", Type::INTEGER, Some("5")), ("1.005", money, None), ("1234567890123456.789", money, None)] {
            assert_eq!(show(text, ty).as_deref(), is, "{text}");
        }
    }
}
