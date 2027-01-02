//! Services that answer in JSON, such as those of shops and customer relations in the cloud. Each has
//! its own way to give out pages and what is new, so the model says how: `abruf`, `seiten`, `neu_ab`.
//! Where the service is and how to sign in stays on this computer.

use crate::connect::{Access, Trust};
use crate::exact;
use crate::model::{Field, Origin, Type};
use crate::stream::{About, Message, Positions, Read, Stream, find, sample, text, typed};
pub use crate::web_client::is_method;
use crate::web_client::{self, Address, Way, basic, encoded, harmless, is_plain, is_secret, passes, patiently, unreachable, way};
use jssdb_types::{Meaning, Value};
use serde_json::{Map, Value as Json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};
use ureq::http::{HeaderMap, Request as Question};
use ureq::{Agent, Body};

pub const PREFIX: &str = "rest:";
pub const EXAMPLE: &str = "rest:https://SERVER/PFAD";

const PATIENCE: Duration = Duration::from_secs(5 * 60);
/// No page can be larger, so that a service gone wild does not fill the memory.
const LARGEST: u64 = 1 << 28;

/// What a table asks for, without where that is.
#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// `abruf`: the path behind the address of the source, with parameters.
    pub path: String,
    /// `sende` or `graphql`: what to send. Without it nothing is sent.
    pub body: Option<Json>,
    /// Services for GraphQL report errors as if all were well.
    pub graphql: bool,
    /// `kopfzeilen`.
    pub heads: Vec<(String, String)>,
    /// `eintraege`: the list in the answer. Otherwise the answer is the list or the only entry.
    pub entries: Option<String>,
    /// The entries have names instead of places, and a field has the name.
    pub keyed: bool,
    pub pages: Option<Pages>,
    pub since: Option<Ask>,
}

/// `seiten`: how to get the next page.
#[derive(Clone, Debug, PartialEq)]
pub enum Pages {
    /// The header `Link` has its address.
    Header,
    /// The answer has its address here.
    Address(String),
    /// The answer has something here that goes into a parameter.
    Mark { at: String, parameter: String, more: Option<String> },
    /// This value of the last entry goes into a parameter.
    Last { field: String, parameter: String, more: Option<String> },
    /// The pages have numbers, from this one on.
    Number { parameter: String, first: u32 },
    /// A parameter says how many entries to leave out.
    Offset(String),
}

/// `neu_ab`: how to ask only for what is new.
#[derive(Clone, Debug, PartialEq)]
pub struct Ask {
    /// The path of the value in an entry, and its type.
    pub heading: String,
    pub ty: Type,
    pub parameter: String,
    /// What the parameter gets, with `{wert}` in it.
    pub value: String,
    pub form: Option<Form>,
    /// What the first run asks for. Without it, for everything.
    pub start: Option<String>,
}

pub const PLACE: &str = "{wert}";

/// How a service wants to read a point in time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Form {
    Day,
    /// With a `Z` for UTC.
    Time,
    /// Without saying in which zone it is, as the service writes it itself.
    Naive,
    Seconds,
    Millis,
    Micros,
    /// Such as 20261231120000.
    Digits,
    /// No time at all.
    Number,
}

impl Form {
    pub const NAMES: [(&str, Form); 5] = [("datum", Form::Day), ("zeitpunkt", Form::Time), ("ortszeit", Form::Naive), ("sekunden", Form::Seconds), ("millisekunden", Form::Millis)];

    /// As the service writes it.
    fn of(raw: &str) -> Form {
        let raw = raw.trim();
        let time = raw.split_once(['T', ' ']).map(|t| t.1);
        let digits = raw.bytes().filter(u8::is_ascii_digit).count();
        match time {
            // Such as 20261231.
            None if digits == 8 => Form::Day,
            None if raw.len() == digits && matches!(digits, 14 | 17) => Form::Digits,
            _ if raw.split('.').next().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) => match raw.split('.').next().map_or(0, str::len) {
                ..=10 => Form::Seconds,
                11..=13 => Form::Millis,
                _ => Form::Micros,
            },
            None => Form::Day,
            Some(t) if t.contains(['Z', 'z', '+', '-']) => Form::Time,
            _ => Form::Naive,
        }
    }

    /// A value that can be written and is a little before `at`, because many services give out only
    /// what came after the time that they are asked for.
    fn before(self, at: i64) -> i64 {
        let step = match self {
            Form::Day => DAY,
            Form::Time | Form::Naive | Form::Digits | Form::Seconds => 1_000_000,
            Form::Millis => 1000,
            Form::Micros | Form::Number => 1,
        };
        (at.div_euclid(step) - 1).saturating_mul(step)
    }

    fn write(self, at: i64) -> Option<Json> {
        let time = |format: &str| Some(Json::String(jiff::Timestamp::from_microsecond(at).ok()?.strftime(format).to_string()));
        match self {
            Form::Day => time("%Y-%m-%d"),
            Form::Time => time("%Y-%m-%dT%H:%M:%SZ"),
            Form::Naive => time("%Y-%m-%dT%H:%M:%S"),
            Form::Digits => time("%Y%m%d%H%M%S"),
            Form::Seconds => Some((at / 1_000_000).into()),
            Form::Millis => Some((at / 1000).into()),
            Form::Micros | Form::Number => Some(at.into()),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Form::Micros => "mikrosekunden",
            Form::Digits => "ziffern",
            Form::Number => "nummer",
            f => Form::NAMES.iter().find(|n| n.1 == f).map_or("", |n| n.0),
        }
    }

    fn named(name: &str) -> Option<Form> {
        [Form::Micros, Form::Digits, Form::Number].into_iter().chain(Form::NAMES.map(|n| n.1)).find(|f| f.name() == name)
    }
}

const DAY: i64 = 86_400_000_000;
const TIME: Type = Type { ty: jssdb_types::DataType::Int64, meaning: Meaning::Timestamp };

pub const METHOD: &str = "Parameter und Kopfzeilen wie '_method' gehen nicht, denn damit könnte das Modell im Dienst etwas ändern oder löschen";

/// Why `abruf` cannot be one.
pub fn check_path(path: &str) -> Option<&'static str> {
    let way = path.split('?').next().unwrap_or("");
    let steps = || way.split('/').map(|s| s.to_ascii_lowercase().replace("%2e", "."));
    if path.contains("://") || path.starts_with("//") {
        return Some("'abruf' ist nur der Pfad hinter der Adresse der Quelle, etwa orders?limit=100. Die Adresse selbst steht nicht im Modell");
    }
    if steps().any(|s| s == ".." || s == ".") {
        return Some("'abruf' darf nicht aus dem Pfad der Quelle herausführen");
    }
    if path.split_once('?').is_some_and(|q| q.1.split('&').any(is_secret)) {
        return Some("in 'abruf' steht etwas wie ein Geheimnis. Das gehört zur Quelle, siehe --anmeldung");
    }
    if path.split_once('?').is_some_and(|q| q.1.split('&').any(is_method)) {
        return Some(METHOD);
    }
    (!is_plain(path)).then_some("in 'abruf' gehen Leerzeichen und Umlaute nur als %20 und so weiter")
}

/// Headers about the connection and who is asking are not for the model.
pub fn check_head(name: &str, value: &str) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    if ["authorization", "cookie", "host", "connection", "upgrade", "te", "trailer", "expect"].contains(&lower.as_str()) || ["proxy-", "content-", "transfer-"].iter().any(|p| lower.starts_with(p)) {
        return Some(format!("die Kopfzeile '{name}' gehört nicht in das Modell. Wie man sich anmeldet, steht bei der Quelle, siehe --anmeldung"));
    }
    if is_method(name) {
        return Some(METHOD.into());
    }
    let fits = is_head(name) && value.chars().all(|c| c == ' ' || c.is_ascii_graphic());
    (!fits).then(|| format!("'{name}' mit diesem Wert geht nicht als Kopfzeile"))
}

fn is_head(name: &str) -> bool {
    !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b))
}

/// How the secret is shown to the service.
#[derive(Clone, Debug, PartialEq)]
enum Sign {
    Nothing,
    Basic(String),
    /// A header with this name and this before the secret.
    Head(String, &'static str),
    Parameter(String),
    /// Where a program gets a token, with its id and for what.
    Token { url: String, id: String, scope: Option<String> },
}

const SIGNS: &str = "'bearer', 'kopfzeile NAME', 'parameter NAME' oder 'oauth https://ADRESSE [BEREICH ...]'";

impl Sign {
    fn read(text: Option<&str>, user: Option<&str>, password: bool, trust: &Trust) -> Result<Sign, String> {
        let words: Vec<&str> = text.unwrap_or("").split_whitespace().collect();
        let no_user = |s: Sign| match user {
            Some(_) => Err("zu dieser Art der Anmeldung gehört kein Nutzer in der Adresse, nur das Geheimnis als Passwort".to_string()),
            None => Ok(s),
        };
        if text.is_some() && !password {
            return Err("zu --anmeldung gehört ein Geheimnis. Gib es als Passwort ein".into());
        }
        match words[..] {
            [] => Ok(match user {
                Some(u) => Sign::Basic(u.into()),
                None if password => Sign::Head("Authorization".into(), "Bearer "),
                None => Sign::Nothing,
            }),
            ["bearer"] => no_user(Sign::Head("Authorization".into(), "Bearer ")),
            ["kopfzeile", name] if is_head(name) => no_user(Sign::Head(name.into(), "")),
            ["parameter", name] if is_plain(name) && !name.contains(['&', '=', '?']) => no_user(Sign::Parameter(name.into())),
            ["oauth", url, ref scope @ ..] => {
                let a = match trust {
                    Trust::Unencrypted => Address::check(url, "", "https://SERVER/PFAD")?,
                    t => Address::read(url, "", "https://SERVER/PFAD", t)?,
                };
                if a.user.is_some() || !a.options.is_empty() {
                    return Err("die Adresse für 'oauth' hat weder Nutzer noch Parameter".into());
                }
                let id = user.ok_or("zu 'oauth' gehört die ID der Anwendung als Nutzer in der Adresse, etwa rest:https://ID@SERVER/PFAD")?.into();
                Ok(Sign::Token { url: url.into(), id, scope: Some(scope.join(" ")).filter(|s| !s.is_empty()) })
            }
            _ => Err(format!("--anmeldung muss {SIGNS} sein")),
        }
    }
}

pub fn check_address(address: &str) -> Result<(), String> {
    Address::check(address, PREFIX, EXAMPLE).map(|_| ())
}

/// A table and what is known about where it is.
struct Plan {
    request: Request,
    /// The fields that decide whether an entry is the same as before. `None` if all of it does.
    fields: Option<Vec<String>>,
    overlap: u32,
    going: Option<Going>,
}

/// A table that is being read.
struct Going {
    request: Request,
    /// Where the next page is.
    target: String,
    /// Number of pages and entries so far, and the last page.
    pages: usize,
    entries: usize,
    last: String,
    /// How many pages in a row looked like the one before, although the service did not say that it was over.
    alike: usize,
    /// How many entries the first page had, and a page that is known to have something else than the last ones.
    full: usize,
    /// Whether the page before had fewer.
    part: bool,
    other: usize,
    marks: HashSet<String>,
    /// The checksum of everything, without `neu_ab`.
    sum: String,
    from: Option<Known>,
    began: i64,
    /// Every entry with its time or number, which one it is and what is in it, to know it again.
    seen: Vec<(Option<i64>, String, String)>,
    /// The latest of them as the service writes it.
    top: Option<(i64, String)>,
    /// How many were older than asked for, and the oldest.
    older: (usize, i64),
    /// By what names an entry, if there are pages: all of it. And how many names came twice.
    named: HashMap<String, (String, usize)>,
    twice: usize,
    /// Why more pages are there than were read.
    short: Option<String>,
    start: Instant,
}

/// So many pages behind the last one there is nothing any more.
const FAR: usize = 100_000;
/// So many equal pages are enough if a service does not say what is behind its end.
const ALIKE: usize = 100;
/// So many pages behind what may be the last one are all looked at, and then ever fewer.
const NEAR: usize = 32;

/// Since when a table has asked and what came then.
#[derive(Clone)]
struct Known {
    at: i64,
    form: Form,
    /// What was last in each entry. Those without a name of their own are named by what is in them.
    /// More than one if they came in the same run, such as lines with the `id` of their order.
    entries: Entries,
}

type Entries = HashMap<String, HashSet<String>>;

/// How a table knows where it is.
const WHOLE: &str = "alles";
const AT: &str = "neu_ab";
const FORM: &str = "form";
const SEEN: &str = "gesehen";
/// There are more pages. Never stored, because a run reads all of them.
const GOING: &str = "weiter";

impl Known {
    fn read(from: &Positions) -> Option<Known> {
        let mut entries = Entries::new();
        for (name, print) in from.get(SEEN)?.split(' ').filter(|s| !s.is_empty()).map(|s| s.split_once(':').unwrap_or((s, s))) {
            entries.entry(name.into()).or_default().insert(print.into());
        }
        Some(Known { at: from.get(AT)?.parse().ok()?, form: Form::named(from.get(FORM)?)?, entries })
    }

    fn positions(&self) -> Positions {
        let mut all: Vec<_> = self.entries.iter().flat_map(|(n, all)| all.iter().map(move |p| (n, p))).map(|(n, p)| if n == p { n.clone() } else { format!("{n}:{p}") }).collect();
        all.sort_unstable();
        [(AT, self.at.to_string()), (FORM, self.form.name().into()), (SEEN, all.join(" "))].map(|(k, v)| (k.to_string(), v)).into()
    }
}

pub struct Rest {
    address: Address,
    sign: Sign,
    secret: String,
    sends: bool,
    agent: Agent,
    way: Way,
    token: Option<(String, Instant)>,
    plans: BTreeMap<String, Plan>,
    /// What a proposal has found out.
    found: Found,
}

/// What a proposal says about a service besides the entries.
#[derive(Default)]
pub struct Found {
    /// Lines for the table.
    pub lines: String,
    pub questions: Vec<String>,
    key: Vec<String>,
}

struct Answer {
    head: HeaderMap,
    body: Json,
}

impl Rest {
    pub fn connect(a: &Access) -> Result<Rest, String> {
        let address = Address::read(&a.address, PREFIX, EXAMPLE, &a.trust)?;
        let secret = a.password.clone().unwrap_or_default();
        let sign = Sign::read(a.sign.as_deref(), address.user.as_deref(), !secret.is_empty(), &a.trust)?;
        if matches!(sign, Sign::Head(..)) && !secret.chars().all(|c| c == ' ' || c.is_ascii_graphic()) {
            return Err("in diesem Geheimnis sind Zeichen, die nicht in eine Kopfzeile passen".into());
        }
        let way = way(&address.url);
        let agent = web_client::agent(&a.trust, way, PATIENCE)?;
        Ok(Rest { address, sign, secret, sends: a.sends, agent, way, token: None, plans: BTreeMap::new(), found: Found::default() })
    }

    /// Nobody may read the secret in a message, whoever wrote it.
    fn hidden(&self, text: String) -> String {
        let token = self.token.as_ref().map(|t| t.0.as_str());
        // A service may also repeat the whole header.
        let whole = if let Sign::Basic(user) = &self.sign { basic(user, Some(&self.secret)) } else { String::new() };
        harmless(&text, &[whole.trim_start_matches("Basic "), &self.secret, token.unwrap_or("")])
    }

    /// What the service says is wrong, without the secret, and cut only afterwards.
    fn complaint(&self, body: &str) -> String {
        complaint(body).map_or(String::new(), |t| format!(": {}", self.hidden(t).chars().take(300).collect::<String>()))
    }

    /// `later` says that this is not the first page.
    fn ask(&mut self, r: &Request, target: &str, later: bool) -> Result<Answer, String> {
        if r.body.is_some() && !self.sends {
            return Err("die Tabelle will etwas senden ('sende' oder 'graphql'), und ein Dienst könnte darauf auch etwas ändern. Erlaubt ist das erst, wenn die Quelle \
                        mit --darf-senden eingerichtet ist, am besten mit einem Zugang, der nur lesen darf".into());
        }
        let mut renewed = false;
        loop {
            let (status, head, body) = self.once(r, target)?;
            let place = target.split('?').next().unwrap_or("");
            let why = |body: &str| self.complaint(body);
            let told = match status {
                // To a question for news that says there are none. But it is no list of everything there is.
                200..=299 if body.trim().is_empty() && (status == 204 || r.since.is_some() || later) => return Ok(Answer { head, body: Json::Null }),
                200..=299 if body.trim().is_empty() => format!("{place}: die Antwort ist leer (Status {status}), ohne eine Liste"),
                200..=299 => {
                    exact::fits(&body).map_err(|e| format!("{place}: {e}. Hol mit 'seiten' und einem Parameter für die Größe kleinere Teile"))?;
                    let v = exact::json(body.trim_start_matches('\u{feff}')).map_err(|e| format!("{place}: die Antwort ist kein JSON: {e}"))?;
                    if r.graphql && v.get("errors").is_some_and(|e| !e.is_null() && e.as_array().is_none_or(|a| !a.is_empty())) {
                        return Err(self.hidden(format!("der Dienst meldet Fehler{}", why(&body))));
                    }
                    return Ok(Answer { head, body: v });
                }
                301..=308 => {
                    let to = head.get("location").and_then(|l| l.to_str().ok()).and_then(|l| l.split('?').next()).unwrap_or("eine andere Adresse");
                    format!("{place}: der Dienst verweist auf {to}. Trag das als Quelle oder 'abruf' ein")
                }
                401 if matches!(self.sign, Sign::Token { .. }) && !renewed => {
                    // It may have ended early.
                    renewed = true;
                    self.token = None;
                    continue;
                }
                401 => format!("Nutzer, Passwort oder Schlüssel stimmen nicht{}", why(&body)),
                403 => format!("{place}: das darf dieser Zugang nicht lesen{}", why(&body)),
                404 => format!("{place}: das gibt es dort nicht{}", why(&body)),
                429 => format!("der Dienst lässt so viele Fragen nicht zu{}. Der nächste Lauf versucht es wieder. Lade seltener oder mit größeren Seiten", why(&body)),
                s => format!("{place}: der Dienst meldet Fehler {s}{}", why(&body)),
            };
            return Err(self.hidden(told));
        }
    }

    fn once(&mut self, r: &Request, target: &str) -> Result<(u16, HeaderMap, String), String> {
        let secret = match &self.sign {
            Sign::Token { url, id, scope } => {
                if self.token.as_ref().is_none_or(|t| t.1 <= Instant::now()) {
                    self.token = Some(web_client::token(&self.agent, url, (id, &self.secret), scope.as_deref())?);
                }
                self.token.as_ref().map_or("", |t| &t.0)
            }
            _ => &self.secret,
        };
        let mut url = format!("{}{target}", origin(&self.address.url));
        for (name, value) in &self.address.options {
            url = with(&url, name, value, false);
        }
        if let Sign::Parameter(name) = &self.sign {
            url = with(&url, name, &encoded(secret), true);
        }
        let mut q = Question::builder().uri(&url);
        if !r.heads.iter().any(|h| h.0.eq_ignore_ascii_case("accept")) {
            q = q.header("Accept", "application/json");
        }
        for (name, value) in &r.heads {
            if matches!(&self.sign, Sign::Head(own, _) if own.eq_ignore_ascii_case(name)) {
                return Err(format!("die Kopfzeile '{name}' ist die für die Anmeldung und gehört nicht in das Modell"));
            }
            q = q.header(name, value);
        }
        q = match &self.sign {
            Sign::Nothing | Sign::Parameter(_) => q,
            Sign::Basic(user) => q.header("Authorization", basic(user, Some(secret))),
            Sign::Head(name, before) => q.header(name, format!("{before}{secret}")),
            Sign::Token { .. } => q.header("Authorization", format!("Bearer {secret}")),
        };
        let wrong = |e: ureq::http::Error| self.hidden(format!("die Frage an den Dienst geht so nicht: {e}"));
        let failed = |e: ureq::Error| self.hidden(unreachable(&self.address.url, self.way, &e));
        let (method, body) = r.body.as_ref().map_or(("GET", String::new()), |b| ("POST", b.to_string()));
        if r.body.is_some() {
            q = q.header("Content-Type", "application/json");
        }
        let q = q.method(method).body(body).map_err(wrong)?;
        let mut tries = 0;
        loop {
            let mut answer = patiently(|| match method {
                "GET" => self.agent.run(q.clone().map(drop)),
                _ => self.agent.run(q.clone()),
            }).map_err(failed)?;
            tries += 1;
            match read_all(answer.body_mut()) {
                Ok(text) => return Ok((answer.status().as_u16(), answer.headers().clone(), text)),
                // The connection broke off.
                Err(e) if tries < 3 && passes(&e) => std::thread::sleep(Duration::from_secs(tries)),
                Err(e) => return Err(failed(e)),
            }
        }
    }

    /// The path of a question on this server, with what comes before it in the address of the source.
    fn target(&self, path: &str) -> String {
        let base = self.address.url.strip_prefix(origin(&self.address.url)).unwrap_or("");
        let path = path.trim_start_matches('/');
        match path {
            p if p.is_empty() || p.starts_with('?') => format!("{}{p}", if base.is_empty() { "/" } else { base }),
            p => format!("{base}/{p}"),
        }
    }

    /// Read a page, say whether there is another one, and notice if the model overlooks it.
    fn page(&mut self, g: &mut Going, fields: Option<&[String]>, out: &mut Read) -> Result<bool, String> {
        let (a, count, more) = self.one_page(g, fields, out)?;
        let Some(pages) = g.request.pages.as_ref().filter(|_| !more && count > 0) else { return Ok(more) };
        // Who says with 'solange' that it is over is right.
        let over = match pages {
            Pages::Mark { more: Some(m), .. } | Pages::Last { more: Some(m), .. } => find(&a.body, m) == Some(&Json::Bool(false)),
            _ => false,
        };
        // A later run asks for a part, and some services count all the same.
        let all = total(&a.body).filter(|t| t.1 > g.entries as u64 && !(over && g.from.is_some())).map(|(at, n)| format!("{at}: {n}"));
        g.short = all.or_else(|| more_pages(&a, count).filter(|_| g.pages == 1 && !over));
        if let Some(what) = &g.short {
            out.warnings.push(format!("'{}' hat wohl weitere Seiten ({what}), gelesen sind {} Einträge auf {} Seiten. Stimmen die Pfade in 'seiten'?", g.request.path, g.entries, g.pages));
        }
        Ok(false)
    }

    /// The answer, how many entries it has, and whether there is a next page.
    fn one_page(&mut self, g: &mut Going, fields: Option<&[String]>, out: &mut Read) -> Result<(Answer, usize, bool), String> {
        let request = g.request.clone();
        let a = self.ask(&request, &g.target, g.pages > 0)?;
        g.pages += 1;
        let entries = entries(&request, &a.body)?;
        let (count, before) = (entries.len(), out.messages.len());
        let (mut page, mut last, mut nameless) = (String::new(), None, false);
        for (key, entry) in entries {
            last = Some(entry);
            let print = print(key, entry, fields);
            let name = key.map(str::to_string).or_else(|| name_of(entry));
            nameless |= name.is_none();
            if request.pages.is_some() {
                page = looks(&page, entry);
            }
            g.entries += 1;
            if request.pages.is_some() && let Some(name) = name.clone() {
                let all = print_all(entry);
                // On one page it is no entry that moved, but a name that several share.
                if let Some((before, _)) = g.named.insert(name, (all.clone(), g.pages)).filter(|b| b.1 != g.pages) {
                    g.twice += 1;
                    if before == all {
                        continue;
                    }
                }
            }
            if let Some(ask) = &request.since {
                // Without a name all of the entry counts: two that look the same in some fields may be two.
                let (who, print) = match &name {
                    Some(n) => (crate::build::checksum(n.as_bytes())[..16].to_string(), print),
                    None => (print_all(entry), print_all(entry)),
                };
                let raw = find(entry, &ask.heading).and_then(text).filter(|t| !t.trim().is_empty());
                let at = raw.as_ref().and_then(|r| moment(r, ask.ty));
                if let (Some(raw), Some(at)) = (raw, at) && g.top.as_ref().is_none_or(|t| at > t.0) {
                    g.top = Some((at, raw));
                }
                let old = g.from.as_ref().is_some_and(|k| {
                    if at.is_some_and(|at| at < k.at) {
                        g.older = (g.older.0 + 1, g.older.1.min(at.unwrap_or(i64::MAX)));
                        return true;
                    }
                    k.entries.get(&who).is_some_and(|all| all.contains(&print))
                });
                if at.is_none_or(|at| g.from.as_ref().is_none_or(|k| at >= k.at)) {
                    g.seen.push((at, who, print));
                }
                if old {
                    continue;
                }
            } else {
                g.sum = crate::build::checksum(format!("{}{print}", g.sum).as_bytes());
            }
            out.messages.push(Message {
                topic: request.path.clone(),
                place: format!("Eintrag {} der Antwort", g.entries),
                time: Some(g.began),
                key: key.map(|k| k.as_bytes().to_vec()),
                content: Some(entry.to_string().into_bytes()),
            });
        }
        let Some(pages) = &request.pages else {
            if let Some(what) = more_pages(&a, count) {
                out.warnings.push(format!("'{}' hat wohl weitere Seiten ({what}), geladen ist nur die erste. Sag mit 'seiten', wie es weitergeht", request.path));
                g.short = Some(what);
            }
            return Ok((a, count, false));
        };
        if g.pages == 1 {
            g.full = count;
        }
        let mut same = count > 0 && page == g.last;
        if !same {
            g.alike = 0;
        }
        // Behind a page that was not full should be nothing. Some services go back then to fill their last page.
        let beyond = std::mem::replace(&mut g.part, count < g.full) && count > 0;
        if (same || beyond) && nameless && matches!(pages, Pages::Number { .. } | Pages::Offset(_)) {
            // Measurements without a name can look the same for pages. Far behind the end, only a service that always
            // answers with its last page, or that does not know the parameter, says the same once more.
            if g.pages < g.other {
                same = false;
            } else {
                let far = self.far(g, pages, count, FAR);
                g.alike += 1;
                same = match &far {
                    Ok(far) => *far == page,
                    Err(_) => g.pages == 2,
                };
                if same && count == g.full && far.is_ok() {
                    // The last page may look like these two by chance, and others between them not.
                    let steps = (1..=NEAR).chain(std::iter::successors(Some(2 * NEAR), |n| Some(n * 2)).take_while(|n| *n < FAR));
                    for step in steps {
                        if self.far(g, pages, count, step)? != page {
                            (same, g.other) = (false, g.pages + step);
                            break;
                        }
                    }
                    if same && g.pages > 2 {
                        out.warnings.push(format!("'{}': Seite {} sieht aus wie eine davor und wie alle dahinter, die ich angesehen habe. Ich nehme das als Ende. Es können trotzdem Einträge fehlen. \
                            Sicher ist es, wenn der Dienst ihnen eine 'id' gibt oder hinter dem Ende nichts mehr liefert", request.path, g.pages));
                    }
                }
                if !same && g.other <= g.pages && g.alike >= ALIKE && !far.is_ok_and(|f| f.is_empty()) {
                    return Err(format!("'{}' liefert immer wieder dieselbe Seite. Stimmt 'seiten'?", request.path));
                }
            }
        }
        let at = |path: &str| find(&a.body, path).filter(|v| truthy(v));
        let ended = |more: &Option<String>| more.as_ref().is_some_and(|m| at(m).is_none());
        let stuck = || format!("'{}' liefert immer wieder dieselbe Seite. Stimmt 'seiten'?", request.path);
        let (parameter, value) = match pages {
            Pages::Header | Pages::Address(_) => {
                let link = if let Pages::Address(path) = pages { at(path).and_then(|v| v.as_str().map(str::to_string)) } else { next_link(&a.head) };
                let Some(link) = link else { return Ok((a, count, false)) };
                g.target = behind(&link, &g.target)?;
                if !g.marks.insert(g.target.clone()) {
                    return Err(stuck());
                }
                return Ok((a, count, true));
            }
            Pages::Mark { at: path, parameter, more } => match at(path) {
                Some(v) if !ended(more) => (parameter, v.clone()),
                _ => return Ok((a, count, false)),
            },
            Pages::Last { field, parameter, more } => {
                let Some(entry) = last.filter(|_| !ended(more)) else { return Ok((a, count, false)) };
                (parameter, find(entry, field).filter(|v| truthy(v)).ok_or_else(|| format!("dem letzten Eintrag fehlt '{field}', und danach fragt 'seiten'"))?.clone())
            }
            Pages::Number { .. } | Pages::Offset(_) if count == 0 => return Ok((a, count, false)),
            Pages::Number { .. } | Pages::Offset(_) if same => {
                // Some answer with the last page again when there is none behind it.
                return if g.pages > 2 {
                    out.messages.truncate(before);
                    g.twice = g.twice.saturating_sub(count);
                    Ok((a, count, false))
                } else {
                    Err(format!("die zweite Seite von '{}' ist dieselbe wie die erste. Kennt der Dienst den Parameter aus 'seiten'? Gibt es nur eine Seite, lass 'seiten' weg", request.path))
                };
            }
            Pages::Number { parameter, first } => (parameter, Json::from(u64::from(*first) + g.pages as u64)),
            Pages::Offset(parameter) => (parameter, Json::from(g.entries)),
        };
        if matches!(pages, Pages::Mark { .. } | Pages::Last { .. }) && !g.marks.insert(value.to_string()) {
            return Err(stuck());
        }
        g.last = page;
        put(&mut g.request, &mut g.target, parameter, value)?;
        Ok((a, count, true))
    }

    /// What a page looks like that is so many pages behind this one. It is empty if nothing is there.
    fn far(&mut self, g: &Going, pages: &Pages, count: usize, step: usize) -> Result<String, String> {
        let (parameter, value) = match pages {
            Pages::Number { parameter, first } => (parameter, *first as usize + g.pages - 1 + step),
            Pages::Offset(parameter) => (parameter, g.entries + count * (step - 1)),
            _ => return Ok(String::new()),
        };
        let (mut request, mut target) = (g.request.clone(), g.target.clone());
        put(&mut request, &mut target, parameter, Json::from(value))?;
        let a = self.ask(&request, &target, true)?;
        Ok(entries(&request, &a.body)?.iter().fold(String::new(), |page, (_, entry)| looks(&page, entry)))
    }
}

fn read_all(body: &mut Body) -> Result<String, ureq::Error> {
    body.with_config().limit(LARGEST).lossy_utf8(true).read_to_string()
}

/// Scheme and server of an address.
fn origin(url: &str) -> &str {
    let from = url.find("://").map_or(0, |i| i + 3);
    &url[..url[from..].find('/').map_or(url.len(), |i| from + i)]
}

/// An address with this parameter. One that is there already stays unless `replace`.
fn with(url: &str, name: &str, value: &str, replace: bool) -> String {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let is = |o: &str| o.split('=').next() == Some(name);
    let mut all: Vec<&str> = query.split('&').filter(|o| !o.is_empty()).collect();
    let new = format!("{name}={value}");
    if !replace && all.iter().any(|o| is(o)) {
        return url.into();
    }
    all.retain(|o| !is(o));
    all.push(&new);
    format!("{path}?{}", all.join("&"))
}

/// Set a parameter: in what is sent, or in the address if nothing is sent or it is there already.
fn put(r: &mut Request, target: &mut String, name: &str, value: Json) -> Result<(), String> {
    let in_address = target.split_once('?').is_some_and(|q| q.1.split('&').any(|o| o.split('=').next() == Some(name)));
    match &mut r.body {
        Some(body) if !in_address => place(body, name, value).ok_or_else(|| format!("in dem, was gesendet wird, ist für '{name}' kein Platz")),
        _ => {
            *target = with(target, name, &encoded(&text(&value).unwrap_or_default()), true);
            Ok(())
        }
    }
}

/// Put a value where a path such as `variables.after` leads, and make the objects on the way.
fn place(at: &mut Json, path: &str, value: Json) -> Option<()> {
    let (name, rest) = path.split_once('.').map_or((path, None), |(n, r)| (n, Some(r)));
    if at.is_null() {
        *at = Json::Object(Map::new());
    }
    let inner = match at {
        Json::Object(o) => o.entry(name).or_insert(Json::Null),
        Json::Array(a) => a.get_mut(name.parse::<usize>().ok()?)?,
        _ => return None,
    };
    match rest {
        Some(rest) => place(inner, rest, value),
        None => {
            *inner = value;
            Some(())
        }
    }
}

/// Whether there is something. Services say in many ways that there is not.
fn truthy(v: &Json) -> bool {
    !(v.is_null() || *v == Json::Bool(false) || v.as_str().is_some_and(|s| s.is_empty() || s == "false"))
}

/// The path of a link on our server. The server in it may be known only inside the company, and nobody
/// but the one in the address of the source may get the secret.
fn behind(link: &str, now: &str) -> Result<String, String> {
    let link = link.trim().replace(' ', "%20");
    let link = link.split('#').next().unwrap_or("");
    let rest = link.strip_prefix(origin(link)).filter(|_| link.contains("://") && link.find("://") < link.find(['/', '?'])).unwrap_or(link);
    let path = now.split('?').next().unwrap_or("/");
    let target = match rest {
        r if r.starts_with("//") => r[2..].find('/').map_or("/".into(), |i| r[2 + i..].to_string()),
        r if r.starts_with('/') => r.to_string(),
        r if r.starts_with('?') => format!("{path}{r}"),
        "" => "/".into(),
        r => format!("{}/{r}", path.rsplit_once('/').map_or("", |p| p.0)),
    };
    let all: String = target.chars().map(|c| if c.is_ascii() { c.to_string() } else { encoded(&c.to_string()) }).collect();
    if is_plain(&all) { Ok(all) } else { Err("der Dienst nennt für die nächste Seite eine Adresse, die keine ist".into()) }
}

/// The address of the next page in headers such as `Link: <https://...>; rel="next"`.
fn next_link(head: &HeaderMap) -> Option<String> {
    for line in head.get_all("link").iter().filter_map(|v| v.to_str().ok()) {
        let mut rest = line;
        while let Some((link, after)) = rest.split_once('<').and_then(|r| r.1.split_once('>')) {
            // Commas separate links, but can also be in one.
            let about = after.split('<').next().unwrap_or("");
            let is_next = about.split(';').any(|p| {
                let Some((name, value)) = p.split_once('=') else { return false };
                name.trim().eq_ignore_ascii_case("rel") && value.trim().trim_end_matches(',').trim().trim_matches('"').split(' ').any(|w| w.eq_ignore_ascii_case("next"))
            });
            if is_next {
                return Some(link.into());
            }
            rest = after;
        }
    }
    None
}

/// The entries of an answer, with their names if they have any.
fn entries<'a>(r: &Request, body: &'a Json) -> Result<Vec<(Option<&'a str>, &'a Json)>, String> {
    let list = match &r.entries {
        None => body,
        Some(path) => match find(body, path) {
            Some(v) => v,
            None if body.is_null() => body,
            None => {
                let names = body.as_object().map_or("eine Liste".into(), |o| o.keys().take(20).cloned().collect::<Vec<_>>().join(", "));
                return Err(format!("'{}': in der Antwort gibt es '{path}' aus 'eintraege' nicht. Darin steht: {names}", r.path));
            }
        },
    };
    Ok(match list {
        Json::Null => Vec::new(),
        Json::Array(a) => a.iter().map(|e| (None, e)).collect(),
        Json::Object(o) if r.keyed => o.iter().map(|(k, e)| (Some(k.as_str()), e)).collect(),
        v if r.entries.is_none() => vec![(None, v)],
        _ => return Err(format!("'{}': '{}' ist in der Antwort keine Liste. Haben die Einträge dort Namen statt Plätze, dann nimm den Namen in ein Feld mit 'aus_nachricht: schluessel'",
            r.path, r.entries.as_deref().unwrap_or(""))),
    })
}

/// What services call an entry by, if it says so.
fn name_of(entry: &Json) -> Option<String> {
    let o = entry.as_object()?;
    ["id", "_id", "Id", "ID", "uuid", "guid"].iter().find_map(|n| o.get(*n)).filter(|v| v.is_string() || v.is_number()).map(Json::to_string)
}

/// Go on with the checksum of a page.
fn looks(page: &str, entry: &Json) -> String {
    crate::build::checksum(format!("{page}{entry}").as_bytes())
}

fn print_all(entry: &Json) -> String {
    crate::build::checksum(entry.to_string().as_bytes())[..16].into()
}

/// What tells an entry from another, as far as the table takes notice of it.
fn print(key: Option<&str>, entry: &Json, fields: Option<&[String]>) -> String {
    let all = match fields {
        None => entry.to_string(),
        Some(f) => Json::from_iter(f.iter().map(|f| find(entry, f).cloned().unwrap_or_default())).to_string(),
    };
    crate::build::checksum(format!("{}\n{all}", key.unwrap_or("")).as_bytes())[..16].into()
}

/// A time in microseconds, or a number.
fn moment(raw: &str, ty: Type) -> Option<i64> {
    match typed(raw, ty)? {
        Value::Int64(d) if ty.meaning == Meaning::Date => d.checked_mul(DAY),
        Value::Int64(n) => Some(n),
        _ => None,
    }
}

/// What services say when something is wrong.
fn complaint(body: &str) -> Option<String> {
    let v: Json = serde_json::from_str(body).unwrap_or_default();
    let paths = ["error.message", "error_description", "errors.0.detail", "errors.0.message", "errors.0.title", "errors", "message", "detail", "title", "error"];
    paths.iter().find_map(|p| find(&v, p)).filter(|v| truthy(v)).and_then(text)
}

/// What says in an answer that there are more entries than these.
fn more_pages(a: &Answer, count: usize) -> Option<String> {
    if next_link(&a.head).is_some() {
        return Some("Kopfzeile Link".into());
    }
    if let Some(at) = next_address(&a.body).or_else(|| next_mark(&a.body).map(|m| m.0)) {
        return Some(at);
    }
    if let Some(at) = flag(&a.body) {
        return Some(at);
    }
    total(&a.body).filter(|t| t.1 > count as u64 && count > 0).map(|(at, n)| format!("{at}: {n}"))
}

/// Where services tell about pages: the answer itself and the objects in it, but not the entries.
fn outside(v: &Json) -> Vec<(String, &Json)> {
    fn walk<'a>(v: &'a Json, path: &str, deep: usize, out: &mut Vec<(String, &'a Json)>) {
        let Json::Object(o) = v else { return };
        for (name, v) in o {
            let path = if path.is_empty() { name.clone() } else { format!("{path}.{name}") };
            if deep < 5 {
                walk(v, &path, deep + 1, out);
            }
            if !v.is_object() && !v.is_array() {
                out.push((path, v));
            }
        }
    }
    let mut out = Vec::new();
    walk(v, "", 0, &mut out);
    out
}

/// A name without the differences between `next_page` and `nextPage`.
fn simple(path: &str) -> String {
    path.chars().filter(|c| !"_-@".contains(*c)).flat_map(char::to_lowercase).collect()
}

fn next_address(v: &Json) -> Option<String> {
    let is = |p: &str| {
        let p = simple(p);
        ["next", "nextlink", "nextpage", "nexturl", "nextpageurl", "nextpageuri", "next.href", "next.link", "next.url", "nexthref"].iter().any(|n| p == *n || p.ends_with(&format!(".{n}")))
    };
    let link = |v: &Json| v.as_str().is_some_and(|s| s.starts_with("http://") || s.starts_with("https://") || s.starts_with('/') || s.starts_with('?'));
    outside(v).into_iter().find(|(p, v)| is(p) && link(v)).map(|f| f.0)
}

/// Where a mark for the next page is, and the parameter if it is well known.
fn next_mark(v: &Json) -> Option<(String, Option<&'static str>)> {
    const KNOWN: [(&str, Option<&str>); 7] = [
        ("next.after", Some("after")), ("nextpagetoken", Some("pageToken")), ("nextcursor", Some("cursor")), ("endcursor", None),
        ("nexttoken", None), ("continuationtoken", None), ("nextpage", Some("page")),
    ];
    let all = outside(v);
    KNOWN.iter().find_map(|(n, parameter)| {
        let (path, _) = all.iter().find(|(p, v)| (simple(p) == *n || simple(p).ends_with(&format!(".{n}"))) && truthy(v) && !v.is_boolean())?;
        // GraphQL has one on the last page too.
        let ends = all.iter().any(|(p, v)| simple(p).ends_with("hasnextpage") && !truthy(v));
        (!ends).then(|| (path.clone(), *parameter))
    })
}

/// Where the answer says that there is more.
fn flag(v: &Json) -> Option<String> {
    let is = |p: &str| ["hasmore", "hasnext", "hasnextpage", "moreitemsincollection", "more"].contains(&simple(p).rsplit('.').next().unwrap_or(""));
    outside(v).into_iter().find(|(p, v)| is(p) && **v == Json::Bool(true)).map(|f| f.0)
}

fn total(v: &Json) -> Option<(String, u64)> {
    let is = |p: &str| ["total", "totalcount", "totalresults", "totalitems", "totalelements", "hydra:totalitems", "count"].contains(&simple(p).rsplit('.').next().unwrap_or(""));
    outside(v).into_iter().find_map(|(p, v)| Some((p.clone(), v.as_u64().filter(|_| is(&p))?)))
}

/// The list in an answer that holds the entries: that with the most objects, the outermost first.
fn find_list(v: &Json) -> Option<String> {
    fn walk(v: &Json, path: &str, deep: usize, out: &mut Vec<(usize, usize, String)>) {
        let Json::Object(o) = v else { return };
        for (name, v) in o {
            let path = if path.is_empty() { name.clone() } else { format!("{path}.{name}") };
            match v {
                Json::Array(a) if a.iter().all(Json::is_object) => out.push((a.len(), deep, path)),
                v if deep < 5 => walk(v, &path, deep + 1, out),
                _ => {}
            }
        }
    }
    let mut all = Vec::new();
    walk(v, "", 0, &mut all);
    all.into_iter().max_by_key(|(n, deep, _)| (*n, usize::MAX - deep)).map(|l| l.2)
}

/// What a plain question for a path looks like.
fn plain(path: &str) -> Request {
    Request { path: path.into(), body: None, graphql: false, heads: Vec::new(), entries: None, keyed: false, pages: None, since: None }
}

impl Found {
    fn look(a: &Answer, entries: &[Message], whole: Option<&str>) -> Found {
        let mut f = Found::default();
        let quote = crate::yaml::quote;
        if let Some(path) = whole {
            f.lines = format!("eintraege: {}\n", quote(path));
        }
        let count = entries.len();
        if next_link(&a.head).is_some() {
            f.lines.push_str("seiten: {verweis: kopfzeile}\n");
        } else if let Some(at) = next_address(&a.body) {
            f.lines.push_str(&format!("seiten: {{verweis: {}}}\n", quote(&at)));
        } else if let Some((at, Some(parameter))) = next_mark(&a.body) {
            f.lines.push_str(&format!("seiten: {{merker: {}, parameter: {parameter}}}\n", quote(&at)));
            f.questions.push(format!("Die Antwort nennt mit '{at}' einen Merker für die nächste Seite. Gehört er in den Parameter '{parameter}'? Sieh in der Beschreibung der Schnittstelle nach"));
        } else if let Some(at) = more_pages(a, count) {
            f.questions.push(format!("Es gibt weitere Seiten ({at}), aber nicht, wie man sie bekommt. Ohne 'seiten' lädt jeder Lauf nur die erste. Was sagt die Beschreibung der Schnittstelle?"));
        } else if count >= 10 && count.is_multiple_of(5) {
            f.questions.push(format!("Es kamen genau {count} Einträge. Ist das nur die erste Seite? Dann fehlt 'seiten'. Was sagt die Beschreibung der Schnittstelle?"));
        }
        if let Ok(s) = sample(entries) {
            let unique = |at: usize| {
                let all: HashSet<&str> = s.rows.iter().map(|r| r[at].as_str()).collect();
                all.len() == s.rows.len() && !all.contains("")
            };
            let key = s.columns.iter().enumerate().find(|(i, c)| ["id", "uuid", "guid"].contains(&c.0.to_lowercase().as_str()) && unique(*i));
            f.key = key.map(|(_, c)| c.0.clone()).into_iter().collect();
            let changed = |p: &str| ["updated", "modified", "changed"].iter().any(|w| simple(p).contains(w));
            let time = |at: usize| s.rows.iter().map(|r| r[at].as_str()).filter(|v| !v.is_empty()).all(|v| v.contains('-') && moment(v, TIME).is_some());
            if let Some((_, c)) = s.columns.iter().enumerate().find(|(i, c)| changed(&c.0) && time(*i)) {
                f.questions.push(format!("Jeder Lauf liest alles. In '{}' steht, wann ein Eintrag geändert wurde: Kennt die Schnittstelle einen Parameter, der nur Einträge ab einer Zeit liefert? \
                    Dann liest 'neu_ab' nur noch diese, sieht aber nicht, was dort gelöscht wurde", c.0));
            }
        }
        f
    }
}

impl Stream for Rest {
    fn word(&self) -> &'static str {
        "abruf"
    }

    fn check(&mut self) -> Result<String, String> {
        let target = self.target("");
        let (status, _, body) = self.once(&plain(""), &target)?;
        match status {
            401 => Err(format!("Nutzer, Passwort oder Schlüssel stimmen nicht{}", self.complaint(&body))),
            200..=299 => Ok("der Dienst antwortet".into()),
            // Most have nothing at the beginning of their paths.
            s => Ok(format!("der Server antwortet mit Status {s}. Ob der Zugang stimmt, zeigt der erste 'abruf'")),
        }
    }

    fn topics(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        Err("eine REST-Schnittstelle sagt nicht selbst, was es dort gibt. Sieh in ihrer Beschreibung nach und nenne den Pfad: jssdb app vorschlag PROJEKT \"orders?limit=50\" --quelle NAME --name bestellung".into())
    }

    fn prepare(&mut self, table: &str, o: &Origin, fields: &[Field]) {
        let Some(request) = o.request.clone() else { return };
        // A list in the entries, or the whole of them, has more than the fields name.
        let all = o.topic.as_ref().is_some_and(|t| t.list.is_some()) || fields.iter().any(|f| f.message == Some(About::Content));
        let names = fields.iter().filter(|f| f.message.is_none()).map(|f| f.heading.clone());
        let names = names.chain(request.since.as_ref().map(|s| s.heading.clone())).collect();
        self.plans.insert(table.into(), Plan { request, fields: (!all).then_some(names), overlap: o.since.as_ref().map_or(0, |s| s.overlap), going: None });
    }

    fn sample(&mut self, _: &str, path: &str, most: usize) -> Result<Vec<Message>, String> {
        if let Some(why) = check_path(path) {
            return Err(why.into());
        }
        let mut request = plain(path);
        let target = self.target(path);
        let a = self.ask(&request, &target, false)?;
        request.entries = find_list(&a.body);
        let all = entries(&request, &a.body)?;
        let messages: Vec<_> = all.into_iter().take(most).enumerate().map(|(i, (_, e))| Message {
            topic: path.into(), place: format!("Eintrag {}", i + 1), time: None, key: None, content: Some(e.to_string().into_bytes()),
        }).collect();
        self.found = Found::look(&a, &messages, request.entries.as_deref());
        Ok(messages)
    }

    fn key(&mut self, _: &str) -> Result<Vec<String>, String> {
        Ok(self.found.key.clone())
    }

    fn told(&mut self) -> (String, Vec<String>) {
        (std::mem::take(&mut self.found.lines), std::mem::take(&mut self.found.questions))
    }

    fn read_again(&self) -> bool {
        true
    }

    fn read(&mut self, table: &str, _: &str, from: &Positions, most: usize) -> Result<Read, String> {
        let mut plan = self.plans.remove(table).ok_or("die Tabelle sagt nicht, was sie abruft")?;
        let done = self.go_on(&mut plan, from, most);
        self.plans.insert(table.into(), plan);
        done
    }
}

impl Rest {
    fn go_on(&mut self, plan: &mut Plan, from: &Positions, most: usize) -> Result<Read, String> {
        let going = if from.contains_key(GOING) { plan.going.take() } else { None };
        let mut out = Read { whole: going.is_none(), ..Read::default() };
        let mut g = match going {
            Some(g) => g,
            None => {
                let mut request = plan.request.clone();
                let mut target = self.target(&request.path);
                let known = request.since.as_ref().and_then(|_| Known::read(from));
                out.whole = known.is_none();
                if let Some(ask) = request.since.clone() {
                    let value = match &known {
                        Some(k) => Some(k.form.write(k.at).ok_or("'neu_ab' führt zu einer Zeit, die es nicht gibt")?),
                        None => ask.start.clone().map(Json::String),
                    };
                    if let Some(v) = value {
                        let v = if ask.value == PLACE { v } else { Json::String(ask.value.replace(PLACE, &text(&v).unwrap_or_default())) };
                        put(&mut request, &mut target, &ask.parameter, v)?;
                    }
                }
                Going {
                    request, target, pages: 0, entries: 0, last: String::new(), alike: 0, full: 0, part: false, other: 0, marks: HashSet::new(), sum: String::new(), from: known,
                    began: crate::runs::now(), seen: Vec::new(), top: None, older: (0, i64::MAX),
                    named: HashMap::new(), twice: 0, short: None, start: Instant::now(),
                }
            }
        };
        while self.page(&mut g, plan.fields.as_deref(), &mut out)? {
            if out.messages.len() >= most {
                plan.going = Some(g);
                out.more = true;
                out.positions = [(GOING.to_string(), String::new())].into();
                return Ok(out);
            }
        }
        if g.twice > 0 {
            out.warnings.push(format!("'{}': {} Einträge kamen auf zwei Seiten. Dann fehlen vielleicht andere, weil sich beim Lesen etwas verschoben hat. \
                Kommt das öfter vor, dann verlange in 'abruf' eine feste Reihenfolge, am besten aufsteigend nach der Nummer, oder größere Seiten", plan.request.path, g.twice));
        }
        let Some(ask) = &plan.request.since else {
            out.positions = [(WHOLE.to_string(), g.sum)].into();
            return Ok(out);
        };
        if let Some(k) = g.from.as_ref().filter(|k| g.older.0 > 0 && (k.form == Form::Number || g.older.1 < k.at.saturating_sub(2 * DAY))) {
            let asked = k.form.write(k.at).and_then(|v| text(&v)).unwrap_or_default();
            out.warnings.push(format!("'{}' liefert trotz '{}' auch {} ältere Einträge als gefragt (ab {asked}). Sie sind übergangen, aber jeder Lauf liest unnötig viel. Stimmen Parameter und Form in 'neu_ab'?",
                plan.request.path, ask.parameter, g.older.0));
        }
        if g.top.is_none() && g.from.is_none() && !g.seen.is_empty() {
            return Err(format!("'{}': in keinem Eintrag steht unter '{}' ein Wert vom Typ {}. Danach fragt 'neu_ab'", plan.request.path, ask.heading, ask.ty.name()));
        }
        out.positions = if g.twice == 0 && g.short.is_none() {
            next_known(ask, plan.overlap, g).map_or_else(Positions::new, |k| k.positions())
        } else {
            // What is missing may come next time, so that asks from the same time on.
            let seen = last_of(g.seen.into_iter());
            g.from.map_or_else(Positions::new, |mut k| {
                // Of several with one name some may be among the missing. Rather load those again than miss one that went back.
                k.entries.extend(seen);
                k.positions()
            })
        };
        Ok(out)
    }
}

/// What was in each entry of a run.
fn last_of(seen: impl Iterator<Item = (Option<i64>, String, String)>) -> Entries {
    let mut all = Entries::new();
    seen.for_each(|(_, name, print)| _ = all.entry(name).or_default().insert(print));
    all
}

/// From when on the next run asks, and what it knows of that already.
fn next_known(ask: &Ask, overlap: u32, g: Going) -> Option<Known> {
    let back = i64::from(overlap);
    let (at, form) = match (&g.top, &g.from) {
        (None, None) => return None,
        (None, Some(k)) => (k.at, k.form),
        (Some((top, _)), _) if ask.ty == Type::INTEGER => (top.saturating_sub(back), Form::Number),
        (Some((top, raw)), _) => {
            let form = ask.form.unwrap_or_else(|| Form::of(raw));
            // An entry from the future must not hide all that come until then.
            let top = (*top).min(g.began);
            // What changed on a page that was read already is older than the last change by no more than the run took.
            let top = top.saturating_sub(i64::try_from(g.start.elapsed().as_micros()).unwrap_or(0));
            let back = back.saturating_mul(if ask.ty == Type::DATE { DAY } else { 60_000_000 });
            // The service may begin its days elsewhere.
            let zone = match form {
                Form::Day if ask.ty != Type::DATE => DAY,
                // When summer ends, its clocks show one hour twice.
                Form::Naive | Form::Digits => 3_600_000_000,
                _ => 0,
            };
            (form.before(top.saturating_sub(back).saturating_sub(zone)), form)
        }
    };
    // It never goes back behind what was asked for, because nothing is known about that.
    let (at, form) = match &g.from {
        Some(k) if k.at > at => (k.at, k.form),
        _ => (at, form),
    };
    // What came before may be left out this time, but can come again.
    let mut entries = g.from.filter(|k| k.at == at).map_or_else(Entries::new, |k| k.entries);
    entries.extend(last_of(g.seen.into_iter().filter(|(t, ..)| t.is_none_or(|t| t >= at))));
    Some(Known { at, form, entries })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_lead_to_the_own_server() {
        for (link, want) in [
            ("https://intern:8443/a/b?c=d&e=f#g", "/a/b?c=d&e=f"), ("http://h", "/"), ("//h/x?y", "/x?y"), ("/x", "/x"), ("?page=2", "/v1/orders?page=2"),
            ("orders?page=2", "/v1/orders?page=2"), ("/x?back=https://h/y", "/x?back=https://h/y"), ("?back=https://h/y", "/v1/orders?back=https://h/y"), ("https://h/ü x", "/%C3%BC%20x"),
        ] {
            assert_eq!(behind(link, "/v1/orders?page=1").as_deref(), Ok(want), "{link}");
        }
        assert!(behind("/a\nb", "/").is_err());
        let next = |v: &str| next_link(&HeaderMap::from_iter([("link".parse().unwrap(), v.parse().unwrap())]));
        assert_eq!(next("<https://h/a?x=1,2>; rel=\"prev\", <https://h/b>; title=\"a\"; rel=\"last next\"").as_deref(), Some("https://h/b"));
        assert_eq!(next("<https://h/b>;rel=next, <c>; rel=x").as_deref(), Some("https://h/b"));
        assert_eq!(next("<https://h/b>; rel=\"nextish\""), None);
    }

    #[test]
    fn parameters_go_where_they_belong() {
        let mut r = plain("x?a=1");
        let mut target = String::from("/x?a=1&page=1");
        put(&mut r, &mut target, "page", 2.into()).unwrap();
        put(&mut r, &mut target, "created[gte]", "a b&c".into()).unwrap();
        assert_eq!(target, "/x?a=1&page=2&created[gte]=a%20b%26c");
        r.body = Some(serde_json::json!({"filter": [{"gte": null}]}));
        put(&mut r, &mut target, "filter.0.gte", "x".into()).unwrap();
        put(&mut r, &mut target, "page", 3.into()).unwrap();
        put(&mut r, &mut target, "b.c", 4.into()).unwrap();
        assert_eq!(r.body.as_ref().unwrap().to_string(), r#"{"b":{"c":4},"filter":[{"gte":"x"}]}"#);
        assert!(target.contains("page=3") && put(&mut r, &mut target, "filter.7", 1.into()).is_err());
    }

    #[test]
    fn times_are_asked_for_as_they_are_written() {
        for (raw, form, want) in [
            ("2026-12-31T12:00:00.5Z", Form::Time, "2026-12-31T11:59:59Z"), ("2026-12-31T13:00:00+01:00", Form::Time, "2026-12-31T11:59:59Z"),
            ("2026-12-31 12:00:00", Form::Naive, "2026-12-31T11:59:59"), ("2026-12-31", Form::Day, "2026-12-30"), ("20261231", Form::Day, "2026-12-30"),
            ("1798718400", Form::Seconds, "1798718399"), ("1798718400000", Form::Millis, "1798718399999"),
        ] {
            assert_eq!(Form::of(raw), form, "{raw}");
            let ty = if form == Form::Day { Type::DATE } else { TIME };
            let at = moment(raw, ty).unwrap();
            assert_eq!(form.write(form.before(at)).and_then(|v| text(&v)).as_deref(), Some(want), "{raw}");
            assert_eq!(Form::named(form.name()), Some(form));
        }
    }

    #[test]
    fn answers_tell_of_more_pages() {
        let more = |v: Json, count: usize| more_pages(&Answer { head: HeaderMap::new(), body: v }, count);
        use serde_json::json;
        for (v, want) in [
            (json!({"@odata.nextLink": "https://h/x", "value": []}), Some("@odata.nextLink")), (json!({"links": {"next": "/x"}}), Some("links.next")),
            (json!({"links": {"next": null}}), None), (json!({"nextPageToken": "a"}), Some("nextPageToken")), (json!({"page_info": {"end_cursor": "a", "has_next_page": false}}), None),
            (json!({"has_more": true}), Some("has_more")), (json!({"total": 10}), None), (json!({"meta": {"totalCount": 11}}), Some("meta.totalCount: 11")), (json!([{"next": "/x"}]), None),
        ] {
            assert_eq!(more(v.clone(), 10).as_deref(), want, "{v}");
        }
        assert_eq!(find_list(&json!({"errors": [], "data": {"orders": [{"lines": [{}, {}, {}]}]}})).as_deref(), Some("data.orders"));
        assert_eq!(find_list(&json!({"rates": {"USD": 1}, "tags": ["a"]})), None);
    }
}
