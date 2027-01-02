//! Telling people that data do not come as they should, and once when they do again.
//!
//! What is wrong is not an event but a state: it follows from the log, the schedule and the age of
//! the data at any time. Whoever is to be told gets the difference to what they were told last.

use crate::connect::Trust;
use crate::model::{Kind, Project};
use crate::post::{Letter, Mail, Way, computer};
use crate::protocol::note;
use crate::area::SHARED;
use crate::start::{Arrivals, Moment};
use crate::runs::{FAILED, Past, last_of, last_quick, last_whole, next_due, now, past, show_time, whole};
use crate::steps::{origin, steps};
use crate::users::{guarded, write_private};
use crate::watch::DATABASE;
use crate::yaml::{self, quote};
use jiff::tz::TimeZone;
use jssdb_storage::Database;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// In the folder `zugang`. Left out of backups, because it contains passwords as they are.
pub const FILE: &str = "nachrichten.yaml";
/// What everybody was told, in the same folder.
pub const TOLD: &str = "gemeldet.json";

const MINUTE: i64 = 60_000_000;
/// A run may begin so much later than planned.
const LATE: i64 = 15 * MINUTE;
/// The same while another one is under way.
const LATE_BEHIND: i64 = 120 * MINUTE;
/// Databases that are asked every few seconds may be away for so long.
const AWAY: i64 = 5 * MINUTE;
/// What comes back soon after it was over is told again only after this time, which doubles each time.
const FIRST_GAP: i64 = 15 * MINUTE;
/// What a message about data is called.
const LOADING: &str = "Daten laden nicht wie geplant";
const DAY: i64 = 24 * 60 * MINUTE;

/// Whom to tell, and how.
pub struct Ways {
    dir: PathBuf,
}

impl Ways {
    pub fn of(project: &Path) -> Ways {
        Ways { dir: project.join("zugang") }
    }

    pub fn read(&self) -> Result<BTreeMap<String, Way>, String> {
        let file = self.dir.join(FILE);
        let failed = |m: String| format!("{}: {m}", file.display());
        let text = match fs::read_to_string(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            text => text.map_err(|e| failed(e.to_string()))?,
        };
        let node = yaml::parse(&text).map_err(|(line, m)| failed(format!("Zeile {line}: {m}")))?;
        let yaml::Value::Map(entries) = node.value else { return Err(failed("keine Liste von Empfängern".into())) };
        let read = |(name, node): (String, yaml::Node)| {
            let way = way(node.value).ok_or_else(|| failed(format!("die Angaben zu '{name}' sind unvollständig")))?;
            Ok((name, way))
        };
        entries.into_iter().map(read).collect()
    }

    /// `who` changes them, which goes into the protocol first.
    pub fn change(&self, who: &str, f: impl FnOnce(&mut BTreeMap<String, Way>) -> Result<(), String>) -> Result<(), String> {
        guarded(&self.dir, || {
            let mut all = self.read()?;
            let before = all.clone();
            f(&mut all)?;
            for (name, w) in all.iter().filter(|(n, w)| before.get(*n) != Some(w)) {
                let what = if before.contains_key(name) { "geändert" } else { "eingerichtet" };
                note(&self.dir, who, "daten", &format!("Nachrichten '{name}' {what}: {}", w.show()))?;
            }
            for name in before.keys().filter(|n| !all.contains_key(*n)) {
                note(&self.dir, who, "daten", &format!("Nachrichten '{name}' gelöscht"))?;
            }
            let mut text = String::from("# Geschrieben von 'jssdb app nachricht'. Enthält Passwörter und gehört nicht in Git.\n{\n");
            for (name, w) in &all {
                text += &match w {
                    Way::Teams(url) => format!("  \"{name}\": {{teams: {}}},\n", quote(url)),
                    Way::Mail(m) => {
                        let mut line = format!("  \"{name}\": {{adresse: {}, von: {}, an: {}", quote(&m.address), quote(&m.from), quote(&m.to.join(",")));
                        line += &m.password.as_ref().map_or(String::new(), |p| format!(", passwort: {}", quote(p)));
                        line += &match &m.trust {
                            Trust::System => String::new(),
                            Trust::Authority(pem) => format!(", zertifikat: {}", quote(pem)),
                            Trust::Unencrypted => ", verschluesselt: nein".into(),
                        };
                        line + "},\n"
                    }
                };
            }
            text.push_str("}\n");
            write_private(&self.dir, FILE, &text)
        })
    }

    fn told(&self) -> Told {
        let text = fs::read_to_string(self.dir.join(TOLD)).unwrap_or_default();
        let all: Json = serde_json::from_str(&text).unwrap_or_default();
        let said = |v: &Json| Some(Said { open: v["offen"].as_bool()?, at: v["zeit"].as_i64()?, gap: v["abstand"].as_i64()?, text: v["text"].as_str()?.into() });
        let of = |v: &Json| v.as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), said(v)?))).collect();
        all.as_object().into_iter().flatten().map(|(name, v)| (name.clone(), of(v))).collect()
    }

    fn remember(&self, told: &Told) -> Result<(), String> {
        let said = |s: &Said| json!({"offen": s.open, "zeit": s.at, "abstand": s.gap, "text": s.text});
        let all: serde_json::Map<_, _> = told.iter()
            .map(|(name, of)| (name.clone(), Json::Object(of.iter().map(|(k, s)| (k.clone(), said(s))).collect())))
            .collect();
        guarded(&self.dir, || write_private(&self.dir, TOLD, &Json::Object(all).to_string()))
    }
}

fn way(v: yaml::Value) -> Option<Way> {
    let yaml::Value::Map(entries) = v else { return None };
    let mut all = BTreeMap::new();
    for (key, node) in entries {
        let yaml::Value::Text(text) = node.value else { return None };
        all.insert(key, text);
    }
    if let Some(url) = all.remove("teams") {
        return all.is_empty().then_some(Way::Teams(url));
    }
    let trust = match (all.remove("zertifikat"), all.remove("verschluesselt").as_deref()) {
        (None, None) => Trust::System,
        (Some(pem), None) => Trust::Authority(pem),
        (None, Some("nein")) => Trust::Unencrypted,
        _ => return None,
    };
    let to = all.remove("an")?.split(',').map(|a| a.trim().to_string()).collect();
    let mail = Mail { address: all.remove("adresse")?, password: all.remove("passwort"), from: all.remove("von")?, to, trust };
    all.is_empty().then_some(Way::Mail(mail))
}

/// Something that is not as it should be. Its text has no values from the data.
#[derive(Clone, Debug, PartialEq)]
pub struct Trouble {
    /// The same as long as it is the same trouble.
    pub key: String,
    /// What a message about it is called.
    pub title: &'static str,
    pub text: String,
    /// Something that happened, and that cannot be put right any more.
    pub past: bool,
}

/// What the platform knows beside its log.
pub struct Situation {
    pub now: i64,
    /// Since when the platform has been running.
    pub start: i64,
    /// The beginning of the run that is under way.
    pub running: Option<i64>,
    /// The same for a run of any kind, such as one of an area.
    pub busy: Option<i64>,
    /// When a run was due before the platform was started.
    pub missed: Option<i64>,
    /// The last run, if it failed and that could not be written down.
    pub unwritten: Option<Past>,
}

/// A run that should have started while the platform was not running.
pub fn missed(p: &Project, db: &Database, start: i64, zone: &TimeZone) -> Option<i64> {
    let due = next_due(p.schedule.as_ref()?, last_whole(db)?.begin, zone)?;
    (due + LATE < start).then_some(due)
}

/// Everything that is wrong now.
pub fn troubles(p: &Project, db: &Database, s: &Situation, zone: &TimeZone) -> Vec<Trouble> {
    let mut out = Vec::new();
    let mut add = |key: String, past: bool, text: String| out.push(Trouble { key, title: LOADING, text, past });
    let done = steps(db);
    let log: Vec<Past> = past(db).collect();
    let (tried, files) = (HashMap::new(), Arrivals::default());
    let moment = Moment { p, log: &log, now: s.now, start: s.start, tried: &tried, files: &files, zone };
    // Messages of runs can quote rows, so only the table is named.
    let place = |l: &Past| done.iter().rev().find(|t| t.run == l.begin && t.result == FAILED).map_or(String::new(), |t| {
        let from = if t.work.from.is_empty() { String::new() } else { format!(" aus {}", t.work.from) };
        format!(", an der Tabelle {}{from}", t.table)
    });
    if let Some(last) = last_whole(db).filter(|l| l.result == FAILED && !moment.is_quiet(None)) {
        let first = past(db).filter(whole).take_while(|l| l.result == FAILED).last().map_or(last.begin, |l| l.begin);
        let since = if first == last.begin { String::new() } else { format!(" Der erste Fehler war am {}.", show_time(first)) };
        add("lauf".into(), false, format!(
            "Der Lauf vom {} ({}) ist fehlgeschlagen{}. Alle Tabellen sind wie vor dem Lauf.{since}", show_time(last.begin), last.reason, place(&last)));
    }
    let shared = p.shared_schedule.as_ref().map(|_| SHARED);
    for name in p.areas.keys().map(String::as_str).chain(shared) {
        // Failures of whole runs are told above.
        let Some(last) = last_of(db, name).filter(|l| l.result == FAILED && !whole(l) && !moment.is_quiet(Some(name))) else { continue };
        add(format!("lauf {name}"), false, format!(
            "Der Lauf vom {} für den Bereich {} ist fehlgeschlagen{}. Alle Tabellen sind wie vor dem Lauf.", show_time(last.begin), p.label(name), place(&last)));
    }
    if let Some(quick) = last_quick(db).filter(|l| l.result == FAILED && l.begin + AWAY <= s.now) {
        add("neue_zeilen".into(), false, format!("Seit {} lassen sich keine neuen Zeilen laden{}.", show_time(quick.begin), place(&quick)));
    }
    if let Some(l) = &s.unwritten {
        add("aufschreiben".into(), false, format!(
            "Der Lauf vom {} ({}) ist fehlgeschlagen, und nicht einmal das ließ sich speichern. Vermutlich ist die Festplatte voll. Alle Tabellen sind wie vor dem Lauf.",
            show_time(l.begin), l.reason));
    }
    if let Some(due) = s.missed {
        add(format!("ausgefallen {due}"), true, format!(
            "Der Lauf vom {} ist ausgefallen, weil die Plattform nicht lief. Er wird nach dem Start um {} nachgeholt.", show_time(due), show_time(s.start)));
    }
    let last = last_whole(db).map_or(s.start, |l| l.begin).max(s.missed.map_or(0, |_| s.start)).max(s.running.unwrap_or(0)).max(s.unwritten.as_ref().filter(|l| whole(l)).map_or(0, |l| l.begin));
    let late = if s.running.is_some() { LATE_BEHIND } else { LATE };
    if let Some(due) = p.schedule.as_ref().and_then(|c| next_due(c, last, zone)).filter(|due| due + late < s.now) {
        let why = s.running.map_or(String::new(), |r| format!(", weil der vom {} noch läuft", show_time(r)));
        add("ausgefallen".into(), false, format!("Der Lauf vom {} hat nicht begonnen{why}.", show_time(due)));
    }
    for (name, due, waits) in moment.late(if s.busy.is_some() { LATE_BEHIND } else { LATE }, LATE_BEHIND) {
        let names: Vec<&str> = waits.iter().map(|n| p.label(n)).collect();
        let why = if names.is_empty() { String::new() } else { format!(", weil er auf einen gelungenen Lauf von {} wartet", names.join(" und ")) };
        add(format!("ausgefallen {name}"), false, format!("Der Lauf vom {} für den Bereich {} hat nicht begonnen{why}.", show_time(due), p.label(name)));
    }
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        let Some(limit) = &t.max_age else { continue };
        let changed = done.iter().rev().find(|d| d.table == *name && d.result != FAILED);
        let empty = db.table(name).is_none_or(|t| t.rows() == 0);
        // Of data from before this was written down nobody knows the age.
        let text = match changed {
            Some(d) if limit.is_over(d, s.now) => format!("zuletzt kamen welche am {}", show_time(d.end())),
            None if empty && s.start + LATE < s.now => "sie ist noch leer".into(),
            _ => continue,
        };
        add(format!("alt {name}"), false, format!("Für die Tabelle {name} ({}) fehlen neue Daten: {text}, erlaubt sind {}.", origin(t), limit.text));
    }
    out
}

/// What somebody was told last about one trouble.
#[derive(Clone, Debug, PartialEq)]
struct Said {
    open: bool,
    at: i64,
    gap: i64,
    text: String,
}

type About = BTreeMap<String, Said>;
type Told = BTreeMap<String, About>;

/// What to write to somebody who knows `told`, and what they know afterwards. `None` if it is nothing new.
/// Of `unknown` nobody can say whether it is over.
fn news(now: i64, troubles: &[Trouble], unknown: &dyn Fn(&str) -> bool, told: &About, project: &str) -> (Option<Letter>, About) {
    let mut after = told.clone();
    // Whatever was calm for a day counts as new again.
    after.retain(|k, s| s.open || s.at + s.gap.max(DAY) > now || troubles.iter().any(|t| t.key == *k && t.past));
    let (mut new, mut over, mut open) = (Vec::new(), Vec::new(), Vec::new());
    let (mut first, mut still) = (None, None);
    for t in troubles {
        let before = after.get(&t.key).cloned();
        let gap = match &before {
            Some(s) if s.open || t.past => {
                if s.open && !t.past {
                    still = still.or(Some(t.title));
                    open.push(t.text.clone());
                }
                continue;
            }
            Some(s) if s.at + s.gap > now => continue,
            Some(s) => (s.gap * 2).min(DAY / 2),
            None => FIRST_GAP,
        };
        first = first.or(Some(t.title));
        new.push(t.text.clone());
        after.insert(t.key.clone(), Said { open: !t.past, at: now, gap, text: t.text.clone() });
    }
    for (_, s) in after.iter_mut().filter(|(k, s)| s.open && !troubles.iter().any(|t| t.key == **k) && !unknown(k)) {
        (s.open, s.at) = (false, now);
        over.push(s.text.clone());
    }
    if new.is_empty() && over.is_empty() {
        return (None, after);
    }
    // Right after a start, for example, before all tables were read again.
    let unsure: Vec<_> = after.iter().filter(|(k, s)| s.open && !troubles.iter().any(|t| t.key == **k)).map(|(_, s)| s.text.clone()).collect();
    let good = if unsure.is_empty() { "wieder in Ordnung" } else { "teilweise wieder in Ordnung" };
    let title = format!("JSSDB {project}: {}", first.or(still).unwrap_or(good));
    let mut lines = Vec::new();
    for (head, texts) in [("", new), ("Wieder in Ordnung, gemeldet war:", over), ("Weiterhin offen:", open), ("Noch nicht wieder geprüft:", unsure)] {
        if texts.is_empty() {
            continue;
        }
        if !head.is_empty() {
            lines.push(head.to_string());
        }
        lines.extend(texts);
        lines.push(String::new());
    }
    lines.push(footer(project));
    (Some(Letter { title, lines }), after)
}

fn footer(project: &str) -> String {
    format!("Projekt {project} auf dem Rechner {}. Einzelheiten zeigt die Seite unter Ladeläufe.", computer())
}

/// To try whether a message arrives.
pub fn trial(project: &str) -> Letter {
    Letter { title: format!("JSSDB {project}: Probe"), lines: vec!["Diese Nachricht ist eine Probe. Hier meldet sich JSSDB, wenn etwas nicht stimmt: Daten laden nicht wie geplant, eine Sicherung fehlt, die Datenbank ist beschädigt, die Platte wird voll oder das Zertifikat läuft ab.".into(), String::new(), footer(project)] }
}

pub fn title(root: &Path) -> String {
    let whole = fs::canonicalize(root).unwrap_or_else(|_| root.into());
    whole.file_name().map_or("Projekt".into(), |n| n.to_string_lossy().into_owned())
}

/// Tell everybody that the platform does not start, because its database cannot be opened. Whatever else they were
/// told stays open. Started again and again, it says so once.
pub fn cannot_start(root: &Path, why: &str) {
    let trouble = Trouble { key: DATABASE.key.into(), title: "startet nicht", text: format!("JSSDB startet nicht, niemand kann damit arbeiten. {why}"), past: false };
    let done = Ways::of(root).read().and_then(|all| Sender::default().tell(root, &all, &[trouble], &|_| true, now()));
    if let Err(e) = done {
        eprintln!("Nachrichten: {e}");
    }
}

/// Whom a message did not reach is tried again, less and less often.
#[derive(Default)]
pub struct Sender {
    waits: BTreeMap<String, (i64, i64)>,
    /// What people were told, if it could not be written down. Otherwise they would be told again every time.
    unsaved: Option<Told>,
    /// Why somebody was not reached, by name.
    pub failed: BTreeMap<String, String>,
}

impl Sender {
    /// Tell everybody what is new to them.
    pub fn tell(&mut self, root: &Path, all: &BTreeMap<String, Way>, troubles: &[Trouble], unknown: &dyn Fn(&str) -> bool, now: i64) -> Result<(), String> {
        let ways = Ways::of(root);
        let saved = ways.told();
        let mut told = self.unsaved.take().unwrap_or_else(|| saved.clone());
        told.retain(|n, _| all.contains_key(n));
        self.failed.retain(|n, _| all.contains_key(n));
        for (name, way) in all {
            let (letter, after) = news(now, troubles, unknown, told.get(name).unwrap_or(&About::new()), &title(root));
            if let Some(letter) = letter {
                if self.waits.get(name).is_some_and(|(until, _)| now < *until) {
                    continue;
                }
                if let Err(e) = way.send(&letter) {
                    let wait = self.waits.get(name).map_or(MINUTE, |(_, w)| (w * 2).min(60 * MINUTE));
                    self.waits.insert(name.clone(), (now + wait, wait));
                    if self.failed.insert(name.clone(), e.clone()).as_ref() != Some(&e) {
                        eprintln!("Die Nachricht an '{name}' ging nicht: {e}");
                    }
                    continue;
                }
                self.waits.remove(name);
                self.failed.remove(name);
            }
            told.insert(name.clone(), after);
        }
        if told == saved {
            return Ok(());
        }
        ways.remember(&told).inspect_err(|_| self.unsaved = Some(told))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trouble(key: &str) -> Trouble {
        Trouble { key: key.into(), title: LOADING, text: format!("{key} geht nicht"), past: key.starts_with("ausgefallen ") }
    }

    #[test]
    fn everybody_is_told_once_and_when_it_is_over() {
        let mut told = About::new();
        let mut at = |minutes: i64, keys: &[&str]| {
            let all: Vec<_> = keys.iter().map(|k| trouble(k)).collect();
            let (letter, after) = news(minutes * MINUTE, &all, &|k| k == "neu", &told, "p");
            told = after;
            letter.map(|l| (l.title.contains("in Ordnung"), l.lines[..l.lines.len() - 2].join("|")))
        };
        let (bad, good) = (false, true);
        assert_eq!(at(0, &[]), None);
        assert_eq!(at(1, &["a"]), Some((bad, "a geht nicht".into())));
        assert_eq!(at(500, &["a"]), None);
        assert_eq!(at(501, &["a", "b"]), Some((bad, "b geht nicht||Weiterhin offen:|a geht nicht".into())));
        assert_eq!(at(502, &["b"]), Some((bad, "Wieder in Ordnung, gemeldet war:|a geht nicht||Weiterhin offen:|b geht nicht".into())));
        assert_eq!(at(503, &[]), Some((good, "Wieder in Ordnung, gemeldet war:|b geht nicht".into())));
        // It comes and goes: told again after 15 minutes, then after 30, and always when it is over.
        assert_eq!(at(504, &["b"]), None);
        assert_eq!(at(505, &[]), None);
        assert!(at(518, &["b"]).is_some() && at(519, &[]).is_some());
        assert!(at(534, &["b"]).is_none() && at(549, &["b"]).is_some() && at(550, &[]).is_some());
        let mut letters = 0;
        for minute in 551..551 + 1440 {
            letters += usize::from(at(minute, if minute % 2 == 0 { &["b"] } else { &[] }).is_some());
        }
        assert!(letters < 12, "{letters}");
        // Nobody says that something is over of which nothing is known yet, as right after a start.
        assert!(at(2500, &["neu"]).is_some() && at(2501, &[]).is_none() && at(2502, &["neu"]).is_none());
        assert_eq!(at(2503, &["neu", "c"]), Some((bad, "c geht nicht||Weiterhin offen:|neu geht nicht".into())));
        assert_eq!(at(2504, &[]), Some((good, "Wieder in Ordnung, gemeldet war:|c geht nicht||Noch nicht wieder geprüft:|neu geht nicht".into())));
        // After a calm day it is new again.
        at(4000, &[]);
        assert!(at(6000, &["b"]).is_some() && at(6001, &[]).is_some());
        // What is past is told once and never over.
        assert!(at(7000, &["ausgefallen 1"]).is_some());
        assert!(at(7001, &["ausgefallen 1"]).is_none() && at(9999, &["ausgefallen 1"]).is_none() && at(10000, &[]).is_none());
    }

    #[test]
    fn what_is_wrong_follows_from_the_log_and_the_clock() {
        let dir = std::env::temp_dir().join(format!("jssdb-troubles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let write = |file: &str, text: &str| {
            fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
            fs::write(dir.join(file), text).unwrap();
        };
        write("daten/a.csv", "x\n1\n");
        write("zeitplan.yaml", "alle_minuten: 60\n");
        let table = "tabelle: roh\nart: rohdaten\ndatei: daten/a.csv\nhoechstens_alt: 2 Tage\nfelder: {x: ganzzahl}\n";
        write("tabellen/roh.yaml", table);
        let load = || crate::command::run(&["ausfuehren".to_string(), dir.display().to_string()], &mut Vec::new());
        load().unwrap();
        let state = || {
            let (p, problems) = Project::read(&dir).unwrap();
            assert!(problems.is_empty(), "{problems:?}");
            (p, jssdb_persist::Store::open(dir.join("datenbank")).unwrap().database().clone())
        };
        let (p, db) = state();
        let begin = last_whole(&db).unwrap().begin;
        let zone = TimeZone::UTC;
        let found = |minutes: i64, running: Option<i64>, missed: Option<i64>| {
            let s = Situation { now: begin + minutes * MINUTE, start: begin, running: running.map(|m| begin + m * MINUTE), busy: None, missed, unwritten: None };
            troubles(&p, &db, &s, &zone).into_iter().map(|t| t.key).collect::<Vec<_>>()
        };
        assert!(found(74, None, None).is_empty());
        assert_eq!(found(76, None, None), ["ausgefallen"]);
        // One that runs longer than the time between two of them may do so for a while.
        assert!(found(170, Some(60), None).is_empty());
        assert_eq!(found(241, Some(60), None), ["ausgefallen"]);
        assert_eq!(found(2 * 1440 + 1, Some(2 * 1440), None), ["alt roh"]);
        assert_eq!(super::missed(&p, &db, begin + 74 * MINUTE, &zone), None);
        assert_eq!(super::missed(&p, &db, begin + 90 * MINUTE, &zone), Some(begin + 60 * MINUTE));
        assert_eq!(found(1, None, Some(7)), ["ausgefallen 7"]);

        write("daten/a.csv", "x\ngeheim\n");
        load().unwrap_err();
        // Loading one table does not make up for it.
        crate::command::run(&["ausfuehren", &dir.display().to_string(), "--tabelle", "roh"].map(String::from), &mut Vec::new()).unwrap_err();
        let (p, db) = state();
        let all = troubles(&p, &db, &Situation { now: crate::runs::now(), start: begin, running: None, busy: None, missed: None, unwritten: None }, &zone);
        // A run that could not be written down is not taken for one that did not begin.
        let lost = Past { begin: begin + 60 * MINUTE, end: 0, reason: "Zeitplan".into(), user: String::new(), result: FAILED.into(), message: "geheim".into() };
        let full = Situation { now: begin + 100 * MINUTE, start: begin, running: None, busy: None, missed: None, unwritten: Some(lost) };
        let full = troubles(&p, &db, &full, &zone);
        assert!(full.iter().any(|t| t.key == "aufschreiben" && !t.text.contains("geheim")) && full.iter().all(|t| t.key != "ausgefallen"));
        assert!(all.len() == 1 && all[0].text.contains("(Befehl) ist fehlgeschlagen, an der Tabelle roh aus daten/a.csv.") && !all[0].text.contains("geheim"), "{all:?}");

        // An area that fails by itself is named, and is over with its next run.
        write("daten/a.csv", "x\n1\n");
        write("daten/b.csv", "y\n1\n");
        write("bereiche/lager.yaml", "bereich: lager\nbezeichnung: Lager\n");
        write("tabellen/lager_roh.yaml", "tabelle: lager_roh\nart: rohdaten\ndatei: daten/b.csv\nbereich: lager\nfelder: {y: ganzzahl}\n");
        load().unwrap();
        let area = || crate::command::run(&["ausfuehren", &dir.display().to_string(), "--bereich", "lager"].map(String::from), &mut Vec::new());
        let texts = || {
            let (p, db) = state();
            troubles(&p, &db, &Situation { now: crate::runs::now(), start: begin, running: None, busy: None, missed: None, unwritten: None }, &zone).into_iter().map(|t| t.text).collect::<Vec<_>>()
        };
        write("daten/b.csv", "y\ngeheim\n");
        area().unwrap_err();
        let all = texts();
        assert!(all.len() == 1 && all[0].contains("für den Bereich Lager ist fehlgeschlagen, an der Tabelle lager_roh aus daten/b.csv."), "{all:?}");
        write("daten/b.csv", "y\n2\n");
        area().unwrap();
        assert!(texts().is_empty());

        for wrong in ["2", "2 Jahre", "0 Tage", "x Tage", "1 Minute"] {
            write("tabellen/roh.yaml", &table.replace("2 Tage", wrong));
            assert!(Project::read(&dir).unwrap().1.iter().any(|p| p.line == 4 && p.message.contains("26 Stunden")), "{wrong}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn whoever_was_not_reached_is_tried_again_later() {
        let dir = std::env::temp_dir().join(format!("jssdb-sender-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let all = BTreeMap::from([("t".to_string(), Way::Teams(format!("http://{closed}/geheim")))]);
        let mut sender = Sender::default();
        let mut waits = |minutes: i64| {
            sender.tell(&dir, &all, &[trouble("a")], &|_| false, minutes * MINUTE).unwrap();
            assert!(sender.failed["t"].contains("nicht zu erreichen") && !sender.failed["t"].contains("geheim"), "{:?}", sender.failed);
            sender.waits["t"].1 / MINUTE
        };
        // One minute, then two; in between nothing is tried.
        assert_eq!([0, 1, 2, 3, 6].map(&mut waits), [1, 2, 2, 4, 4]);
        assert!(Ways::of(&dir).told().is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// As on a full disk.
    #[test]
    fn nobody_is_told_twice_if_that_cannot_be_written_down() {
        use std::io::{BufRead, BufReader, Read, Write};
        let dir = std::env::temp_dir().join(format!("jssdb-unsaved-{}", std::process::id()));
        let blocked = dir.join("zugang/gemeldet.neu");
        fs::create_dir_all(&blocked).unwrap();
        let channel = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let all = BTreeMap::from([("t".to_string(), Way::Teams(format!("http://{}/x", channel.local_addr().unwrap())))]);
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for c in channel.incoming() {
                let (mut c, mut length) = (BufReader::new(c.unwrap()), 0);
                let head = (&mut c).lines().map(|l| l.unwrap().to_lowercase()).take_while(|l| !l.is_empty());
                head.for_each(|l| length = l.strip_prefix("content-length: ").map_or(length, |n| n.parse().unwrap()));
                c.by_ref().take(length).read_to_end(&mut Vec::new()).unwrap();
                // Before the answer, or the sender may be done before this counts.
                tell.send(()).unwrap();
                c.get_mut().write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
            }
        });
        let mut sender = Sender::default();
        let mut at = |minutes: i64| (sender.tell(&dir, &all, &[trouble("a")], &|_| false, minutes * MINUTE).is_ok(), told.try_iter().count());
        assert_eq!(at(0), (false, 1));
        assert_eq!(at(1), (false, 0));
        fs::remove_dir(&blocked).unwrap();
        assert_eq!(at(2), (true, 0));
        assert!(Ways::of(&dir).told()["t"]["a"].open);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_survive_the_file() {
        let dir = std::env::temp_dir().join(format!("jssdb-notify-{}", std::process::id()));
        let ways = Ways::of(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mail = |trust| Way::Mail(Mail { address: "smtp://u@h".into(), password: Some("a\"b: #".into()), from: "a@b.de".into(), to: vec!["c@d.de".into(), "e@f.de".into()], trust });
        let all = BTreeMap::from([("a".into(), mail(Trust::System)), ("b".into(), mail(Trust::Unencrypted)), ("c".into(), mail(Trust::Authority("x\ny".into()))), ("t".into(), Way::Teams("https://x/?a=b&c".into()))]);
        ways.change("ich", |w| { *w = all.clone(); Ok(()) }).unwrap();
        assert!(ways.read().unwrap() == all);
        let log = fs::read_to_string(dir.join("zugang/protokoll.jsonl")).unwrap_or_else(|_| fs::read_dir(dir.join("zugang")).unwrap().map(|f| f.unwrap().path()).filter(|f| !f.ends_with(FILE)).map(|f| fs::read_to_string(f).unwrap()).collect());
        assert!(log.contains("eingerichtet: Teams") && !log.contains("https://x") && !log.contains("a\\\"b"), "{log}");
        fs::remove_dir_all(&dir).unwrap();
    }
}
