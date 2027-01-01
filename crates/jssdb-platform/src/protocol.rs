//! Who changed what and when. Changes of users, sources and the model are lines in a file beside
//! the users, because they also happen while another program has the database. What happens to the
//! data has tables of its own already, and `lines` shows both together.

use crate::access::literal;
use crate::database::{ident, query};
use crate::locks::LOCKS;
use crate::model::{Journal, Type};
use crate::review::STEPS;
use crate::runs::{RUNS, now};
use crate::sealed::{self, Said};
use crate::ship::{Files, files};
use crate::users::{guarded, write_private};
use jssdb_storage::Database;
use jssdb_types::{DataType, Field, Meaning, Value};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

pub const FILE: &str = "protokoll.jsonl";
/// Who came in and who took data along. In a file of its own, because these lines do not stay for ever.
pub const VISITS: &str = "zugriffe.jsonl";
/// How long they stay, if it is not the usual time.
const STAY: &str = "zugriffe.tage";
/// In days.
const USUAL_STAY: u32 = 365;
const DAY: i64 = 24 * 60 * 60 * 1_000_000;
/// The files of the model as they were when they were last compared.
const MODEL: &str = "modell.json";
/// Comparing longer files line by line takes too long.
const MAX_COMPARED: usize = 2000;

/// What a line is about, in the order of the page.
pub const KINDS: [&str; 5] = ["rechte", "modell", "daten", "planung", ACCESS];
/// Signing in and out, and data that somebody took along. There are so many that they show only if somebody asks for them.
pub const ACCESS: &str = "zugriff";

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Microseconds since 1970, in UTC.
    pub time: i64,
    pub user: String,
    /// One of `KINDS`.
    pub kind: String,
    /// The first line says it, more of them tell the details.
    pub text: String,
}

/// Write down a change. The caller holds the lock of `guarded` on `dir`.
pub fn note(dir: &Path, user: &str, kind: &str, text: &str) -> Result<(), String> {
    sealed::add(dir, FILE, &Said { time: now(), user: user.into(), kind: kind.into(), text: text.into() })
}

/// How many refusals are written down in an hour. Strangers must not fill the disk.
const REFUSALS: u32 = 500;
const HOUR: i64 = 60 * 60 * 1_000_000;

/// Writes down who comes and goes.
pub struct Visits {
    dir: PathBuf,
    /// The hour and how many refusals there were in it.
    refused: Mutex<(i64, u32)>,
    /// The day on which old lines were deleted last.
    tidied: Mutex<i64>,
}

impl Visits {
    pub fn of(project: &Path) -> Visits {
        Visits { dir: project.join("zugang"), refused: Mutex::default(), tidied: Mutex::default() }
    }

    pub fn note(&self, user: &str, text: &str) -> Result<(), String> {
        guarded(&self.dir, || {
            let mut day = self.tidied.lock().unwrap_or_else(PoisonError::into_inner);
            if *day != now() / DAY {
                sealed::forget(&self.dir, VISITS, now() - i64::from(stay(&self.dir)?) * DAY)?;
                *day = now() / DAY;
            }
            sealed::add(&self.dir, VISITS, &Said { time: now(), user: user.into(), kind: ACCESS.into(), text: text.into() })
        })
    }

    /// Something that somebody was not allowed to do. Nobody waits for this line, and of very many most are only counted.
    pub fn refused(&self, user: &str, text: &str) {
        let (hour, mut said) = (now() / HOUR, Vec::new());
        {
            let mut r = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
            if r.0 != hour {
                if r.1 > REFUSALS {
                    said.push(("", format!("In einer Stunde wurde {} Mal etwas abgelehnt. Nur die ersten {REFUSALS} stehen hier einzeln", r.1)));
                }
                *r = (hour, 0);
            }
            r.1 = r.1.saturating_add(1);
            if r.1 <= REFUSALS {
                said.push((user, text.into()));
            }
        }
        for (user, text) in said {
            self.try_note(user, &text);
        }
    }

    /// Write down what has to go on if that fails.
    pub fn try_note(&self, user: &str, text: &str) {
        if let Err(e) = self.note(user, text) {
            eprintln!("Protokoll der Zugriffe: {e}");
        }
    }
}

/// For how many days it is known who came.
pub fn stay(dir: &Path) -> Result<u32, String> {
    match std::fs::read_to_string(dir.join(STAY)) {
        Ok(t) => t.trim().parse().map_err(|_| format!("zugang/{STAY}: das ist keine Zahl von Tagen")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(USUAL_STAY),
        Err(e) => Err(format!("zugang/{STAY}: {e}")),
    }
}

/// Change that, and delete at once what is older.
pub fn set_stay(root: &Path, user: &str, days: u32) -> Result<usize, String> {
    if days == 0 || days > 3650 {
        return Err("so lange geht nicht: 1 bis 3650 Tage".into());
    }
    let dir = root.join("zugang");
    guarded(&dir, || {
        note(&dir, user, "rechte", &format!("Zugriffe bleiben jetzt {days} Tage im Protokoll, vorher {}", stay(&dir)?))?;
        write_private(&dir, STAY, &format!("{days}\n"))?;
        sealed::forget(&dir, VISITS, now() - i64::from(days) * DAY)
    })
}

/// The files of the model as they are now. Unreadable ones are worth a line, but no error.
pub fn model_files(root: &Path) -> Files {
    files(root).unwrap_or_else(|e| Files::from([("(nicht lesbar)".to_string(), e)]))
}

/// The files of the model of the last run, if one was written down.
pub fn last_model(root: &Path) -> Option<Files> {
    serde_json::from_str(&std::fs::read_to_string(root.join("zugang").join(MODEL)).ok()?).ok()
}

/// Write down how the model that is in force from now on differs from the one before, if it does.
pub fn model(root: &Path, new: &Files, user: &str, reason: &str) -> Result<(), String> {
    let dir = root.join("zugang");
    guarded(&dir, || {
        let old = std::fs::read_to_string(dir.join(MODEL)).ok().and_then(|t| serde_json::from_str::<Files>(&t).ok());
        if old.as_ref() == Some(new) {
            return Ok(());
        }
        // First the lines, or a crash in between would hide the change.
        match &old {
            None => note(&dir, user, "modell", &format!("{reason}: Das Protokoll beginnt mit diesem Modell, Dateien: {}", new.len()))?,
            // Who may see what stands in the roles, so changes there are found among the rights.
            Some(old) => {
                for (kind, what, roles) in [("modell", "Modell", false), ("rechte", "Rollen", true)] {
                    let part = |files: &Files| files.iter().filter(|(n, _)| n.starts_with("rollen/") == roles).map(|(n, t)| (n.clone(), t.clone())).collect::<Files>();
                    let (before, after) = (part(old), part(new));
                    if before != after {
                        note(&dir, user, kind, &format!("{reason}: {what} geändert\n{}", compared(&before, &after)))?;
                    }
                }
            }
        }
        write_private(&dir, MODEL, &serde_json::to_string(new).map_err(|e| e.to_string())?)
    })
}

/// Write down how a file in `zugang` that people edit differs from when it was last looked at.
pub fn settings(root: &Path, name: &str, user: &str) -> Result<(), String> {
    let dir = root.join("zugang");
    let seen = Path::new(name).with_extension("stand").to_string_lossy().into_owned();
    let read = |n: &str| std::fs::read_to_string(dir.join(n)).ok();
    if read(name) == read(&seen) {
        return Ok(());
    }
    guarded(&dir, || {
        let (old, new) = (read(&seen), read(name));
        if old == new {
            return Ok(());
        }
        let part = |t: &Option<String>| t.iter().map(|t| (name.to_string(), t.clone())).collect::<Files>();
        note(&dir, user, "rechte", &format!("Firmenanmeldung geändert\n{}", compared(&part(&old), &part(&new))))?;
        match new {
            Some(text) => write_private(&dir, &seen, &text),
            None => std::fs::remove_file(dir.join(&seen)).map_err(|e| format!("{seen}: {e}")),
        }
    })
}

/// The files that differ, and in them the lines.
pub fn compared(old: &Files, new: &Files) -> String {
    let mut out = String::new();
    for name in old.keys().chain(new.keys().filter(|n| !old.contains_key(*n))) {
        let (a, b) = (old.get(name), new.get(name));
        if a == b {
            continue;
        }
        let what = if a.is_none() { "neu" } else if b.is_none() { "gelöscht" } else { "geändert" };
        let _ = writeln!(out, "{name}: {what}");
        let lines = |t: Option<&String>| t.map_or(Vec::new(), |t| t.lines().map(String::from).collect::<Vec<_>>());
        let (a, b) = (lines(a), lines(b));
        match differences(&a, &b) {
            Some(all) => all.iter().for_each(|(sign, l)| out.push_str(&format!("  {sign} {l}\n"))),
            None => out.push_str(&format!("  {} Zeilen, vorher {}, zu viele zum Vergleichen\n", b.len(), a.len())),
        }
    }
    out
}

/// The lines that are gone or new, in the order of the file. `None` if there are too many to compare.
pub fn differences<'a>(a: &'a [String], b: &'a [String]) -> Option<Vec<(char, &'a str)>> {
    let start = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let end = a[start..].iter().rev().zip(b[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (a, b) = (&a[start..a.len() - end], &b[start..b.len() - end]);
    if a.len().max(b.len()) > MAX_COMPARED {
        return None;
    }
    // How many lines the rests from `i` and `j` on have in common.
    let width = b.len() + 1;
    let mut common = vec![0u16; (a.len() + 1) * width];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            common[i * width + j] = if a[i] == b[j] { common[(i + 1) * width + j + 1] + 1 } else { common[(i + 1) * width + j].max(common[i * width + j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            (i, j) = (i + 1, j + 1);
        } else if i < a.len() && (j == b.len() || common[(i + 1) * width + j] >= common[i * width + j + 1]) {
            out.push(('-', a[i].as_str()));
            i += 1;
        } else {
            out.push(('+', b[j].as_str()));
            j += 1;
        }
    }
    Some(out)
}

/// The latest lines before `before`, the newest first, and whether there are more. Without a
/// database only what stands in the files. An empty `kind` stands for all but who came.
pub fn lines(root: &Path, db: Option<&Database>, before: i64, kind: &str, most: usize) -> Result<(Vec<Line>, bool), String> {
    // Far beyond, a point in time has no name in SQL.
    let before = before.min(now() + DAY);
    let file = root.join("zugang").join(if kind == ACCESS { VISITS } else { FILE });
    let line = |s: Said| Line { time: s.time, user: s.user, kind: s.kind, text: s.text };
    let mut out: Vec<Line> = sealed::lines(&file)?.into_iter().map(line).collect();
    out.retain(|l| l.time < before && (kind.is_empty() || kind == l.kind));
    if let Some(db) = db {
        from_tables(db, 0..before, kind, most, &mut out)?;
    }
    out.sort_by_key(|l| std::cmp::Reverse(l.time));
    let more = out.len() > most;
    // Whoever asks for the lines before the last one must not miss others of the same moment.
    let end = out.get(most.saturating_sub(1)).map(|l| l.time);
    let mut i = 0;
    out.retain(|l| {
        i += 1;
        i <= most || Some(l.time) == end
    });
    Ok((out, more))
}

/// What the tables say about some time: a little more than `most` of each kind, the latest.
pub fn from_tables(db: &Database, times: std::ops::Range<i64>, kind: &str, most: usize, out: &mut Vec<Line>) -> Result<(), String> {
    let wanted = |k: &str| kind.is_empty() || kind == k;
    let time = Type { ty: DataType::Int64, meaning: Meaning::Timestamp };
    let [since, before] = [times.start, times.end].map(|t| literal(&Value::Int64(t), time));
    let until = |column: &str| format!("{column} >= {since} AND {column} < {before} ORDER BY {column} DESC LIMIT {}", most.saturating_add(1));
    // Tables with other columns come from the user, whatever they are called.
    let has = |table: &str, columns: &[&str]| db.table(table).is_some_and(|t| columns.iter().all(|c| t.schema().index_of(c).is_some()));
    if wanted("daten") && has(RUNS, &["beginn", "nutzer", "anlass", "ergebnis", "meldung"]) {
        let sql = format!("SELECT beginn, nutzer, anlass, ergebnis, meldung FROM {RUNS} WHERE {}", until("beginn"));
        read(db, &sql, "daten", out, |v| format!("Lauf ({}): {}{}", v[0], v[1], if v[2].is_empty() { String::new() } else { format!("\n{}", v[2]) }))?;
    }
    if wanted("planung") {
        if has(LOCKS, &["zeit", "nutzer", "planung", "version", "wert", "gesperrt", "merkmal"]) {
            let sql = format!("SELECT zeit, nutzer, planung, version, merkmal, wert, gesperrt FROM {LOCKS} WHERE {}", until("zeit"));
            read(db, &sql, "planung", out, |v| {
                let part = if v[2].is_empty() { String::new() } else { format!(", {} {}", v[2], if v[3].is_empty() { "(leer)" } else { &v[3] }) };
                format!("{}, Version {}{part}: {}", v[0], v[1], if v[4] == "true" { "gesperrt" } else { "entsperrt" })
            })?;
        }
        if has(STEPS, &["zeit", "nutzer", "planung", "version", "schritt", "bemerkung"]) {
            let sql = format!("SELECT zeit, nutzer, planung, version, schritt, bemerkung FROM {STEPS} WHERE {}", until("zeit"));
            read(db, &sql, "planung", out, |v| format!("{}, Version {}: {}{}", v[0], v[1], v[2], if v[3].is_empty() { String::new() } else { format!("\n{}", v[3]) }))?;
        }
        for (table, _) in db.tables() {
            let Some(name) = table.strip_suffix("_journal").filter(|_| has(table, &[Journal::VERSION, Journal::DIFFERENCE, Journal::USER, Journal::TIME])) else { continue };
            // Nobody but its owner knows of a draft.
            let sql = format!(
                "SELECT zeit, nutzer, version, COUNT(*) AS anzahl FROM {} WHERE version NOT LIKE '%/%' AND zeit >= {since} AND zeit < {before} GROUP BY zeit, nutzer, version ORDER BY zeit DESC LIMIT {}",
                ident(table), most.saturating_add(1));
            read(db, &sql, "planung", out, |v| format!("{name}, Version {}: geänderte Werte: {}", v[0], v[1]))?;
        }
    }
    Ok(())
}

/// Lines from a table. The query yields the time, the user and what `text` makes a text of.
fn read(db: &Database, sql: &str, kind: &str, out: &mut Vec<Line>, text: impl Fn(&[String]) -> String) -> Result<(), String> {
    let r = query(sql, db)?;
    let show = |(f, v): (&Field, &Value)| if *v == Value::Null { String::new() } else { f.show(v) };
    for row in &r.rows {
        let Value::Int64(time) = row[0] else { continue };
        let all: Vec<String> = r.schema.fields.iter().zip(row).map(show).collect();
        out.push(Line { time, user: all[1].clone(), kind: kind.into(), text: text(&all[2..]) });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lines_that_differ_are_shown() {
        let lines = |s: &str| s.split(' ').filter(|l| !l.is_empty()).map(String::from).collect::<Vec<_>>();
        let of = |a: &str, b: &str| differences(&lines(a), &lines(b)).unwrap().iter().map(|(s, l)| format!("{s}{l}")).collect::<Vec<_>>().join(" ");
        assert_eq!(of("a b c d", "a x c d e"), "-b +x +e");
        assert_eq!([of("a b", "a b"), of("", "a b"), of("a a b", "a b")], ["", "+a +b", "-a"]);
        let long = vec!["x".to_string(); MAX_COMPARED + 1];
        assert_eq!(differences(&long, &[]), None);
    }
}
