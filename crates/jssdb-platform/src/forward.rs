//! Passes the protocol on to another system, such as the one in which a company collects the logs of all its servers.
//! Whoever changes the files here cannot change what is there. Each line goes out once as a message of syslog (RFC 5424,
//! over TLS as in RFC 5425) with a JSON object, which has all that `sealed` needs to check it.

use crate::connect::Trust;
use crate::disk::Reason;
use crate::post::computer;
use crate::protocol::{self, FILE as PROTOCOL, Line, VISITS, note};
use crate::runs::now;
use crate::sealed::{self, Checked};
use crate::tls::client;
use crate::users::{guarded, write_private};
use jiff::Timestamp;
use jssdb_storage::Database;
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// In `zugang`: where to. Left out of backups, like the rest of what belongs to one computer: a copy that
/// somebody tries out must not send its lines as if it were the server.
pub const FILE: &str = "weitergabe.json";
/// How far it is.
pub const STATE: &str = "weitergabe-stand.json";

/// What the protocol says when it stays here from then on.
pub const OFF: &str = "Weitergabe des Protokolls abgeschaltet";

/// So many lines go out at once.
const AT_ONCE: usize = 1000;
const PATIENCE: Duration = Duration::from_secs(20);
/// Runs are known only at their end, by the time of their beginning. Nothing takes longer.
const WINDOW: i64 = 48 * 60 * 60 * 1_000_000;
/// Security, as information.
const PRIORITY: u8 = 13 * 8 + 6;
/// What the lines from tables are called, which have no seal.
const TABLES: &str = "tabellen";

/// Where the lines go.
#[derive(Clone, Debug, PartialEq)]
pub struct Goal {
    pub address: String,
    pub trust: Trust,
}

/// Whether it is encrypted, host and port.
fn server(address: &str) -> Result<(bool, String, u16), String> {
    let wrong = || format!("'{address}' ist keine Adresse wie syslog+tls://SERVER:6514");
    let (encrypted, rest) = match address.split_once("://").ok_or_else(wrong)? {
        ("syslog+tls", r) => (true, r),
        ("syslog+tcp", r) => (false, r),
        _ => return Err(wrong()),
    };
    let (host, port) = match rest.split_once(':') {
        Some((h, p)) => (h, p.parse().map_err(|_| wrong())?),
        None => (rest, if encrypted { 6514 } else { 601 }),
    };
    if host.is_empty() || !host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-')) {
        return Err(wrong());
    }
    Ok((encrypted, host.into(), port))
}

impl Goal {
    pub fn new(address: &str, trust: Trust) -> Result<Goal, String> {
        let (encrypted, ..) = server(address)?;
        if encrypted && trust == Trust::Unencrypted {
            return Err("syslog+tls:// ist immer verschlüsselt, --unverschluesselt passt nur zu syslog+tcp://".into());
        }
        if !encrypted && trust != Trust::Unencrypted {
            return Err("über syslog+tcp:// kann im Netz jeder mitlesen, wer wann was getan hat. Nimm syslog+tls://, oder sag mit --unverschluesselt, dass es so sein soll".into());
        }
        Ok(Goal { address: address.into(), trust })
    }

    pub fn read(root: &Path) -> Result<Option<Goal>, String> {
        let path = root.join("zugang").join(FILE);
        let wrong = || format!("{}: nicht zu verstehen", path.display());
        let text = match std::fs::read_to_string(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            t => t.map_err(|e| format!("{}: {}", path.display(), e.reason()))?,
        };
        let v: Value = serde_json::from_str(&text).map_err(|_| wrong())?;
        let trust = match (v["zertifikat"].as_str(), v["verschluesselt"].as_bool()) {
            (Some(pem), _) => Trust::Authority(pem.into()),
            (None, Some(false)) => Trust::Unencrypted,
            _ => Trust::System,
        };
        Goal::new(v["adresse"].as_str().ok_or_else(wrong)?, trust).map(Some)
    }

    /// Send from now on to `goal`, or nowhere. Somewhere else everything goes out again from the beginning.
    pub fn set(root: &Path, user: &str, goal: Option<&Goal>) -> Result<(), String> {
        let dir = root.join("zugang");
        let old = Goal::read(root);
        guarded(&dir, || {
            let remove = |name: &str| match std::fs::remove_file(dir.join(name)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("zugang/{name}: {e}")),
                _ => Ok(()),
            };
            let Some(g) = goal else {
                note(&dir, user, "rechte", OFF)?;
                return remove(FILE).and_then(|()| remove(STATE));
            };
            note(&dir, user, "rechte", &format!("Weitergabe des Protokolls an {}{}", g.address, g.trust.shown()))?;
            if !old.is_ok_and(|o| o.is_some_and(|o| o.address == g.address)) {
                remove(STATE)?;
            }
            let mut v = json!({"adresse": g.address});
            match &g.trust {
                Trust::System => {}
                Trust::Authority(pem) => v["zertifikat"] = pem.as_str().into(),
                Trust::Unencrypted => v["verschluesselt"] = false.into(),
            }
            write_private(&dir, FILE, &v.to_string())
        })
    }

    /// Send messages and wait until the other side has read all of them. Syslog has no answers, but whoever closes the
    /// connection in order has taken everything out of it before; with something unread in it, it breaks off.
    fn send(&self, messages: &str) -> Result<(), String> {
        let (encrypted, host, port) = server(&self.address)?;
        let failed = |e: io::Error| format!("{host}:{port}: {}", e.reason());
        let mut last = io::Error::other("der Name des Servers ist unbekannt");
        let all = (host.as_str(), port).to_socket_addrs().map_err(failed)?;
        let stream = all.into_iter().find_map(|a| TcpStream::connect_timeout(&a, PATIENCE).map_err(|e| last = e).ok());
        let Some(stream) = stream else { return Err(failed(last)) };
        stream.set_read_timeout(Some(PATIENCE)).and_then(|()| stream.set_write_timeout(Some(PATIENCE))).map_err(failed)?;
        // Some never close first. Then it counts that nothing broke off.
        let end = |r: io::Result<u64>| match r {
            Err(e) if !matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::UnexpectedEof) => Err(e),
            _ => Ok(()),
        };
        if !encrypted {
            let mut s = stream;
            s.write_all(messages.as_bytes()).and_then(|()| s.shutdown(Shutdown::Write)).map_err(failed)?;
            s.set_read_timeout(Some(Duration::from_secs(5))).map_err(failed)?;
            return end(io::copy(&mut s.take(1 << 20), &mut io::sink())).map_err(failed);
        }
        let config = client(match &self.trust {
            Trust::Authority(pem) => Some(pem.as_bytes()),
            _ => None,
        })?;
        let name = ServerName::try_from(host.clone()).map_err(|e| e.to_string())?;
        let mut s = StreamOwned::new(ClientConnection::new(Arc::new(config), name).map_err(|e| e.to_string())?, stream);
        s.write_all(messages.as_bytes()).and_then(|()| s.flush()).map_err(failed)?;
        s.conn.send_close_notify();
        s.flush().and_then(|()| s.sock.shutdown(Shutdown::Write)).map_err(failed)?;
        s.sock.set_read_timeout(Some(Duration::from_secs(5))).map_err(failed)?;
        end(io::copy(&mut s.take(1 << 20), &mut io::sink())).map_err(failed)
    }

    /// See whether somebody takes messages there.
    pub fn trial(&self, root: &Path) -> Result<(), String> {
        let line = json!({"quelle": "probe", "zeit": now(), "text": "Probe: So kommt das Protokoll hier an"});
        self.send(&message(&title(root), &line))
    }
}

fn title(root: &Path) -> String {
    root.canonicalize().ok().and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned())).unwrap_or("projekt".into())
}

/// A line as a message, with its length in front.
fn message(project: &str, line: &Value) -> String {
    let mut line = line.clone();
    line["projekt"] = project.into();
    let time = Timestamp::from_microsecond(line["zeit"].as_i64().unwrap_or(0)).unwrap_or_default().strftime("%Y-%m-%dT%H:%M:%S%.6fZ").to_string();
    let kind = line["art"].as_str().filter(|a| !a.is_empty() && a.bytes().all(|b| b.is_ascii_graphic())).unwrap_or("-");
    let text = format!("<{PRIORITY}>1 {time} {} jssdb - {kind} - \u{feff}{line}", computer());
    format!("{} {text}", text.len())
}

/// How far it is, as it is written down.
#[derive(Clone, Debug, Default, PartialEq)]
struct Sent {
    /// The last numbers in both files, and when the tables were looked at.
    numbers: BTreeMap<String, u64>,
    /// Lines from tables of the last days, by checksum, with their times.
    lines: BTreeMap<String, i64>,
}

fn sent(dir: &Path) -> Sent {
    let v: Value = std::fs::read_to_string(dir.join(STATE)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let of = |n: &str| v[n].as_object().cloned().unwrap_or_default();
    Sent {
        numbers: of("nummern").into_iter().filter_map(|(n, v)| Some((n, v.as_u64()?))).collect(),
        lines: of("zeilen").into_iter().filter_map(|(n, v)| Some((n, v.as_i64()?))).collect(),
    }
}

fn print(l: &Line) -> String {
    crate::build::checksum(format!("{} {} {} {}", l.time, l.user, l.kind, l.text).as_bytes())
}

/// Sends what is new. Lives as long as the platform.
pub struct Sender {
    root: PathBuf,
    /// What the tables were like when nothing in them was new.
    seen: String,
}

impl Sender {
    pub fn new(root: &Path) -> Sender {
        Sender { root: root.into(), seen: String::new() }
    }

    /// Send all lines that `goal` does not have yet. Says how many there were. After a failure some can arrive
    /// twice, but none is missing: their numbers tell.
    pub fn send(&mut self, goal: &Goal, db: &Database) -> Result<usize, String> {
        let (dir, project) = (self.root.join("zugang"), title(&self.root));
        let before = sent(&dir);
        let mut state = before.clone();
        let mut out: Vec<(Value, Option<(String, u64)>)> = Vec::new();
        for name in [PROTOCOL, VISITS] {
            let done = state.numbers.get(name).copied().unwrap_or(0);
            let all = sealed::read(&dir.join(name))?;
            // After a restored backup numbers come again. What differs is found by comparing.
            let last = all.last().and_then(|v| v["nr"].as_u64()).unwrap_or(0);
            let done = if last < done { 0 } else { done };
            for mut v in all.into_iter().filter(|v| v.get("text").is_some() && v["nr"].as_u64().is_some_and(|n| n > done)) {
                let n = v["nr"].as_u64().unwrap_or(0);
                v["quelle"] = name.trim_end_matches(".jsonl").into();
                out.push((v, Some((name.into(), n))));
            }
        }
        let tables: Vec<_> = db.tables().filter(|(n, _)| n.starts_with("plattform_") || n.ends_with("_journal")).map(|(n, t)| (n, t.rows())).collect();
        let seen = format!("{} {tables:?}", goal.address);
        if seen != self.seen {
            let (mut lines, at) = (Vec::new(), now());
            let from = state.numbers.get(TABLES).map_or(0, |last| *last as i64 - WINDOW);
            protocol::from_tables(db, from..at + WINDOW, "", u32::MAX as usize, &mut lines)?;
            lines.sort_by_key(|l| l.time);
            for l in lines {
                let sum = print(&l);
                if state.lines.insert(sum, l.time).is_none() {
                    out.push((json!({"quelle": TABLES, "zeit": l.time, "nutzer": l.user, "art": l.kind, "text": l.text}), None));
                }
            }
            state.lines.retain(|_, t| *t >= at - WINDOW);
            state.numbers.insert(TABLES.into(), at as u64);
        }
        let count = out.len();
        for part in out.chunks(AT_ONCE) {
            goal.send(&part.iter().map(|(v, _)| message(&project, v)).collect::<String>())?;
        }
        state.numbers.extend(out.into_iter().filter_map(|(_, n)| n));
        if state != before {
            let v = json!({"nummern": state.numbers, "zeilen": state.lines});
            // Whoever switched it off meanwhile, or named another place, has removed the state on purpose.
            guarded(&dir, || if Goal::read(&self.root)?.as_ref() == Some(goal) { write_private(&dir, STATE, &v.to_string()) } else { Ok(()) })?;
        }
        self.seen = seen;
        Ok(count)
    }
}

/// All lines for a file that takes the place of another system.
pub fn all(root: &Path, db: Option<&Database>) -> Result<String, String> {
    let mut out = String::new();
    for name in [PROTOCOL, VISITS] {
        for mut v in sealed::read(&root.join("zugang").join(name))? {
            v["quelle"] = name.trim_end_matches(".jsonl").into();
            let _ = writeln!(out, "{v}");
        }
    }
    let mut lines = Vec::new();
    if let Some(db) = db {
        protocol::from_tables(db, 0..now() + WINDOW, "", u32::MAX as usize, &mut lines)?;
    }
    lines.sort_by_key(|l| l.time);
    for l in lines {
        let _ = writeln!(out, "{}", json!({"quelle": TABLES, "zeit": l.time, "nutzer": l.user, "art": l.kind, "text": l.text}));
    }
    Ok(out)
}

/// Whether `now` is what was there `before` with nothing but `gelöscht 1` and the like in the place of some of it.
fn is_blacked(before: &str, now: &str) -> bool {
    let mut parts = now.split("gelöscht ");
    let Some(mut rest) = parts.next().and_then(|first| before.strip_prefix(first)) else { return false };
    let mut parts = parts.peekable();
    if parts.peek().is_none() {
        return rest.is_empty();
    }
    while let Some(part) = parts.next() {
        let after = part.trim_start_matches(|c: char| c.is_ascii_digit());
        // The name of somebody, which is not empty.
        let Some(first) = rest.chars().next().map(char::len_utf8) else { return false };
        let at = if parts.peek().is_none() { rest.len().checked_sub(after.len()).filter(|at| *at >= first && rest.ends_with(after)) } else { rest[first..].find(after).map(|at| at + first) };
        let Some(at) = at else { return false };
        rest = &rest[at + after.len()..];
    }
    true
}

/// So many examples are shown.
const SHOWN: usize = 20;

/// Check the protocol by itself, and against the lines that another system has received, in a text with a JSON object in each
/// line. Returns what there is to say, and whether everything fits.
pub fn check(root: &Path, db: Option<&Database>, copy: Option<&str>) -> Result<(String, bool), String> {
    let (mut out, mut good, mut is_blackened) = (String::new(), true, false);
    let mut there: HashMap<String, Vec<Value>> = HashMap::new();
    for l in copy.iter().flat_map(|c| c.lines()) {
        // Collectors put something of their own in front.
        let found = l.char_indices().filter(|(_, c)| *c == '{').take(5).find_map(|(i, _)| {
            serde_json::Deserializer::from_str(&l[i..]).into_iter::<Value>().next()?.ok().filter(|v| v["quelle"].is_string())
        });
        if let Some(v) = found {
            there.entry(v["quelle"].as_str().unwrap_or("").into()).or_default().push(v);
        }
    }
    if copy.is_some() && there.is_empty() {
        return Err("in der Datei steht keine Zeile des Protokolls. Gebraucht wird, was das andere System empfangen hat, eine Nachricht je Zeile".into());
    }
    for (name, label) in [(PROTOCOL, "Protokoll"), (VISITS, "Zugriffe")] {
        let own = sealed::read(&root.join("zugang").join(name))?;
        let Checked { lines, blacked, open, begins_after, mut wrong, end } = sealed::check(&own);
        let _ = write!(out, "{label}: {lines} Zeilen");
        if begins_after > 0 {
            let _ = write!(out, ", ältere bis Nummer {begins_after} sind nach Ablauf ihrer Frist gelöscht");
        }
        if blacked > 0 {
            let _ = write!(out, ", {blacked} davon geschwärzt");
        }
        if open > 0 {
            let _ = write!(out, ", {open} noch ohne Siegel");
        }
        out.push('\n');
        if let Some(copy) = there.get(name.trim_end_matches(".jsonl")) {
            let here: HashMap<u64, &Value> = own.iter().filter(|v| v.get("text").is_some()).filter_map(|v| Some((v["nr"].as_u64()?, v))).collect();
            let (mut known, mut black) = (BTreeSet::new(), BTreeSet::new());
            for v in copy {
                let Some(n) = v["nr"].as_u64() else { continue };
                match here.get(&n) {
                    _ if !known.insert((n, v["kette"].as_str().unwrap_or("").to_string())) => {}
                    Some(h) if h["kette"] == v["kette"] && h["siegel"] == v["siegel"] => {
                        // The seal says nothing any more about what a blacked out line says now.
                        if h.get("geschwaerzt").is_some() && v.get("geschwaerzt").is_none() {
                            let same = ["nutzer", "text"].iter().all(|f| is_blacked(v[f].as_str().unwrap_or(""), h[f].as_str().unwrap_or("")));
                            if same && h["art"] == v["art"] && h["zeit"] == v["zeit"] {
                                black.insert(n);
                            } else {
                                wrong.push(format!("Nummer {n} ist hier geschwärzt, und dabei ist mehr anders als der Name einer gelöschten Person"));
                            }
                        }
                    }
                    Some(_) => wrong.push(format!("Nummer {n} ist dort eine andere Zeile als hier")),
                    None if n <= begins_after => {}
                    None => wrong.push(format!("Nummer {n} gibt es dort, aber hier nicht")),
                }
            }
            if !black.is_empty() {
                is_blackened = true;
                let some: Vec<String> = black.iter().take(SHOWN).map(u64::to_string).collect();
                let _ = writeln!(out, "  hier geschwärzt, dort nicht: {} Zeilen, Nummer {}{}", black.len(), some.join(", "), if black.len() > SHOWN { " und weitere" } else { "" });
            }
            let known: BTreeSet<u64> = known.into_iter().map(|k| k.0).collect();
            if let (Some(first), Some(last)) = (known.first(), known.last()) {
                let gaps = here.keys().filter(|n| *n > first && *n < last && !known.contains(n)).count();
                let _ = writeln!(out, "  verglichen mit {} Zeilen des anderen Systems, Nummer {first} bis {last}", known.len());
                if gaps > 0 {
                    wrong.push(format!("{gaps} Zeilen dazwischen fehlen im anderen System"));
                }
                if *last < end.0 {
                    let _ = writeln!(out, "  die {} Zeilen nach Nummer {last} hat es noch nicht", end.0 - last);
                }
            }
        }
        good &= wrong.is_empty();
        wrong.iter().take(SHOWN).for_each(|w| out += &format!("  FALSCH: {w}\n"));
        if wrong.len() > SHOWN {
            let _ = writeln!(out, "  und {} weitere", wrong.len() - SHOWN);
        }
        if end.0 > 0 {
            let _ = writeln!(out, "  Stand: Nummer {}, {}", end.0, end.1);
        }
    }
    if let Some(copy) = there.get(TABLES) {
        match db {
            None => out.push_str("Läufe und Planungen: nicht verglichen, denn die Datenbank ist gerade in Gebrauch\n"),
            Some(db) => {
                let mut lines = Vec::new();
                protocol::from_tables(db, 0..now() + WINDOW, "", u32::MAX as usize, &mut lines)?;
                let here: BTreeSet<String> = lines.iter().map(print).collect();
                let get = |v: &Value, n: &str| v[n].as_str().unwrap_or("").to_string();
                let of = |v: &Value| Line { time: v["zeit"].as_i64().unwrap_or(0), user: get(v, "nutzer"), kind: get(v, "art"), text: get(v, "text") };
                let gone: Vec<Line> = copy.iter().map(of).filter(|l| !here.contains(&print(l))).collect();
                let _ = writeln!(out, "Läufe und Planungen: {} Zeilen verglichen, {} gibt es hier nicht mehr so", copy.len(), gone.len());
                if !gone.is_empty() {
                    out.push_str("  Das ist richtig, wenn die Daten einer Person gelöscht wurden, ein Entwurf oder eine Planung entfallen ist oder es sehr alte Läufe sind. Zum Beispiel:\n");
                    gone.iter().take(5).for_each(|l| out += &format!("  {} {}: {}\n", crate::runs::show_time(l.time), l.user, l.text.lines().next().unwrap_or("")));
                }
            }
        }
    }
    let _ = write!(out, "{}", match (good, copy.is_some()) {
        (true, true) if is_blackened => "Alles andere passt zusammen. Ob die geschwärzten Zeilen wirklich eine gelöschte Person nannten, sieh im anderen System nach: Dort steht noch, was hier fehlt",
        (true, true) => "Alles passt zusammen",
        (true, false) => "In sich passt alles zusammen. Ob jemand alles neu geschrieben hat, zeigt erst der Vergleich mit dem anderen System: --pruefen DATEI",
        (false, _) => "Das Protokoll ist nicht mehr so, wie es geschrieben wurde",
    });
    Ok((out, good))
}


#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_names_may_be_blacked_out() {
        for (before, now, want) in [
            ("Nach Erika Muster gesucht", "Nach gelöscht 1 gesucht", true), ("eva", "gelöscht 12", true), ("Export summe", "Export summe", true),
            ("von Eva an Eva, bitte", "von gelöscht 1 an gelöscht 1, bitte", true), ("Export summe", "Export umsatz", false), ("Export summe", "", false),
            ("Nach Erika gesucht", "Nach gelöscht 1 gefragt", false), ("Export", "Export gelöscht 1", false), ("Eva lädt", "gelöscht 1", true),
        ] {
            assert_eq!(is_blacked(before, now), want, "{before} / {now}");
        }
    }
}
