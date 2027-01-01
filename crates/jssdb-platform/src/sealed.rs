//! Files of lines that are only ever added to. Each line has a number and a seal over all lines before it, so a line that
//! was changed, left out or put in between no longer fits to those that follow. Whoever can write the file can also compute
//! all seals anew. That is only noticed by comparing with a copy that they cannot reach, see `forward`.
//!
//! A line is JSON: what it says (`zeit`, `nutzer`, `art`, `text`), its number `nr`, and
//!
//! - `siegel`: SHA-256 of a random `salz` and what the line says,
//! - `kette`: SHA-256 of the `kette` before it, the number, the time and the `siegel`.
//!
//! What a line says can be blacked out when somebody's data have to go. Then `salz` goes as well, without which nobody can
//! try out what was there, and `geschwaerzt` says when. Number, `siegel` and `kette` stay, so the lines around it still fit.

use crate::disk::Reason;
use crate::runs::now;
use crate::users::{append_private, random, write_private};
use aws_lc_rs::digest::{SHA256, digest};
use serde_json::{Map, Value, json};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Before the first line.
const BEGIN: &str = "JSSDB-Protokoll-1";
/// The first line of a file whose older lines are gone. It has the number and the `kette` of the last of them.
const START: &str = "anfang";
/// So much is read from the end to find the last line.
const TAIL: u64 = 64 << 10;

/// What a line says.
#[derive(Clone, Debug, PartialEq)]
pub struct Said {
    pub time: i64,
    pub user: String,
    pub kind: String,
    pub text: String,
}

/// The place of a line in its file.
#[derive(Clone, Debug, Default, PartialEq)]
struct At {
    number: u64,
    chain: String,
}

fn hash(parts: &[&str]) -> String {
    let mut all = Vec::new();
    for p in parts {
        all.extend((p.len() as u64).to_le_bytes());
        all.extend(p.as_bytes());
    }
    digest(&SHA256, &all).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    v[name].as_str().unwrap_or("")
}

fn said(v: &Value) -> Said {
    let get = |n| text(v, n).to_string();
    Said { time: v["zeit"].as_i64().unwrap_or(0), user: get("nutzer"), kind: get("art"), text: get("text") }
}

fn seal(salt: &str, s: &Said) -> String {
    hash(&[salt, &s.time.to_string(), &s.user, &s.kind, &s.text])
}

fn chain(before: &At, number: u64, time: i64, seal: &str) -> String {
    hash(&[if before.number == 0 { BEGIN } else { &before.chain }, &number.to_string(), &time.to_string(), seal])
}

/// The line that comes after `before`, and its place.
fn line(before: &At, s: &Said) -> Result<(String, At), String> {
    let salt: String = random::<16>()?.iter().map(|b| format!("{b:02x}")).collect();
    let (number, seal) = (before.number + 1, seal(&salt, s));
    let chain = chain(before, number, s.time, &seal);
    let line = json!({"nr": number, "zeit": s.time, "nutzer": s.user, "art": s.kind, "text": s.text, "salz": salt, "siegel": seal, "kette": chain});
    Ok((format!("{line}\n"), At { number, chain }))
}

fn place(v: &Value) -> Option<At> {
    Some(At { number: v["nr"].as_u64()?, chain: v["kette"].as_str()?.into() })
}

/// The place of the last line that has one, and whether others without a seal follow it. Those are from a version before
/// there were seals.
fn last(path: &Path) -> io::Result<(At, bool)> {
    let mut file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((At::default(), false)),
        f => f?,
    };
    let size = file.metadata()?.len();
    let mut from = size;
    loop {
        from = from.saturating_sub(TAIL.max(size - from));
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        // The first one may be cut.
        let whole = if from == 0 { 0 } else { bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |i| i + 1) };
        let mut open = false;
        for l in bytes[whole..].split(|b| *b == b'\n').rev() {
            let Ok(v) = serde_json::from_slice::<Value>(l) else { continue };
            match place(&v) {
                Some(at) => return Ok((at, open)),
                None => open = true,
            }
        }
        if from == 0 {
            return Ok((At::default(), open));
        }
    }
}

/// All lines of a file as JSON. Those that a crash cut off say nothing.
pub fn read(path: &Path) -> Result<Vec<Value>, String> {
    let failed = |e: io::Error| format!("{}: {}", path.display(), e.reason());
    let file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        f => f.map_err(failed)?,
    };
    let mut out = Vec::new();
    for l in BufReader::new(file).split(b'\n') {
        out.extend(serde_json::from_slice::<Value>(&l.map_err(failed)?).ok().filter(Value::is_object));
    }
    Ok(out)
}

/// What the lines of a file say, without the one that only marks its beginning.
pub fn lines(path: &Path) -> Result<Vec<Said>, String> {
    Ok(read(path)?.iter().filter(|v| v.get(START).is_none()).map(said).collect())
}

/// Add a line to a file in `dir`. The caller holds the lock of `guarded`.
pub fn add(dir: &Path, name: &str, s: &Said) -> Result<(), String> {
    let path = dir.join(name);
    let (mut at, open) = last(&path).map_err(|e| format!("{}: {}", path.display(), e.reason()))?;
    if open {
        at = close(dir, name)?;
    }
    append_private(dir, name, &line(&at, s)?.0)
}

/// Seal the lines that have none yet.
fn close(dir: &Path, name: &str) -> Result<At, String> {
    let (mut at, mut out) = (At::default(), String::new());
    for v in read(&dir.join(name))? {
        match place(&v) {
            Some(p) => {
                at = p;
                out += &format!("{v}\n");
            }
            None => {
                let (new, next) = line(&at, &said(&v))?;
                out += &new;
                at = next;
            }
        }
    }
    write_private(dir, name, &out)?;
    Ok(at)
}

/// Delete the lines before `time` if there are any. Those after them still fit together.
pub fn forget(dir: &Path, name: &str, time: i64) -> Result<usize, String> {
    let path = dir.join(name);
    let all = read(&path)?;
    let is_start = |v: &Value| v.get(START).is_some();
    // One that is newer keeps those after it, whatever the clock said then.
    let gone = all.iter().take_while(|v| is_start(v) || place(v).is_some() && v["zeit"].as_i64().is_some_and(|t| t < time)).count();
    let Some(at) = all[..gone].last().filter(|v| !is_start(v)).and_then(place) else { return Ok(0) };
    let mut out = format!("{}\n", json!({START: now(), "nr": at.number, "kette": at.chain}));
    all[gone..].iter().for_each(|v| out += &format!("{v}\n"));
    write_private(dir, name, &out)?;
    Ok(all[..gone].iter().filter(|v| !is_start(v)).count())
}

/// Let `change` black out parts of who and what a line tells about. Returns how many lines are different now.
/// Lines that a crash cut off go as well, because nobody can tell whom they name.
pub fn black_out(dir: &Path, name: &str, change: &mut dyn FnMut(&Said) -> Option<Said>) -> Result<usize, String> {
    let mut count = 0;
    let (mut all, time) = (read(&dir.join(name))?, now());
    for v in all.iter_mut().filter(|v| v.get(START).is_none()) {
        let Some(new) = change(&said(v)) else { continue };
        let Value::Object(fields) = v else { continue };
        count += 1;
        fields.remove("salz");
        let more: Map<String, Value> = [("nutzer", new.user.into()), ("text", new.text.into()), ("geschwaerzt", time.into())].map(|(n, v): (&str, Value)| (n.into(), v)).into_iter().collect();
        fields.extend(more);
    }
    let (path, text) = (dir.join(name), all.iter().map(|v| format!("{v}\n")).collect::<String>());
    if count > 0 || path.exists() && std::fs::read(&path).map_err(|e| format!("{}: {}", path.display(), e.reason()))? != text.as_bytes() {
        write_private(dir, name, &text)?;
    }
    Ok(count)
}

/// What is known about a file after checking it.
#[derive(Debug, Default, PartialEq)]
pub struct Checked {
    pub lines: usize,
    /// Lines that were blacked out. Nobody can tell any more what they said.
    pub blacked: usize,
    /// Lines from a version before there were seals.
    pub open: usize,
    /// Older lines were deleted up to this number.
    pub begins_after: u64,
    /// What does not fit.
    pub wrong: Vec<String>,
    /// The last number with its `kette`.
    pub end: (u64, String),
}

/// Whether all lines are as they were written, as far as the file itself can tell.
pub fn check(all: &[Value]) -> Checked {
    let (mut out, mut at) = (Checked::default(), At::default());
    for (i, v) in all.iter().enumerate() {
        let Some(own) = place(v) else {
            out.open += 1;
            continue;
        };
        if v.get(START).is_some() {
            if i > 0 {
                out.wrong.push(format!("vor Nummer {} beginnt die Datei noch einmal", own.number + 1));
            }
            (out.begins_after, at) = (own.number, own);
            continue;
        }
        out.lines += 1;
        let (s, is_black) = (said(v), v.get("geschwaerzt").is_some());
        out.blacked += usize::from(is_black);
        if own.number != at.number + 1 {
            out.wrong.push(format!("auf Nummer {} folgt Nummer {}", at.number, own.number));
        } else if chain(&at, own.number, s.time, text(v, "siegel")) != own.chain {
            out.wrong.push(format!("Nummer {} passt nicht zu den Zeilen davor", own.number));
        }
        if !is_black && seal(text(v, "salz"), &s) != text(v, "siegel") {
            out.wrong.push(format!("Nummer {} wurde geändert", own.number));
        }
        at = own;
    }
    out.end = (at.number, at.chain);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const NAME: &str = "p.jsonl";

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jssdb-sealed-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn one(time: i64, text: &str) -> Said {
        Said { time, user: "anna".into(), kind: "daten".into(), text: text.into() }
    }

    #[test]
    fn what_is_changed_no_longer_fits() {
        let dir = folder("change");
        let path = dir.join(NAME);
        // Two lines from a version without seals, and one that a crash cut off.
        fs::write(&path, "{\"zeit\":1,\"nutzer\":\"ben\",\"art\":\"daten\",\"text\":\"alt\"}\n{\"zeit\":2,\"nutzer\":\"ben\",\"art\":\"daten\",\"text\":\"alt 2\"}\n{\"ze").unwrap();
        for i in 3..40 {
            add(&dir, NAME, &one(i, &format!("Zeile {i}\n{}", "x".repeat(5000)))).unwrap();
        }
        let all = read(&path).unwrap();
        let good = check(&all);
        assert_eq!((good.lines, good.open, good.end.0, &good.wrong), (39, 0, 39, &vec![]));
        let wrong = |f: &dyn Fn(&mut Vec<Value>)| {
            let mut all = all.clone();
            f(&mut all);
            check(&all).wrong
        };
        assert_eq!(wrong(&|a| a[9]["text"] = "anders".into()), ["Nummer 10 wurde geändert"]);
        assert_eq!(wrong(&|a| a[9]["zeit"] = 7.into()).len(), 2);
        assert_eq!(wrong(&|a| drop(a.remove(9))), ["auf Nummer 9 folgt Nummer 11"]);
        assert_eq!(wrong(&|a| a.swap(3, 4)).len(), 3);
        assert_eq!(wrong(&|a| {
            a.remove(9);
            a[9]["nr"] = 10.into();
        }).len(), 2);
        // Nobody can hide a change behind a mark.
        assert_eq!(wrong(&|a| {
            a[9]["geschwaerzt"] = 1.into();
            a[9]["siegel"] = "x".into();
        }), ["Nummer 10 passt nicht zu den Zeilen davor"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn lines_can_be_blacked_out_and_forgotten() {
        let dir = folder("black");
        let path = dir.join(NAME);
        (1..=6).for_each(|i| add(&dir, NAME, &one(i, if i == 2 { "Erika" } else { "sonst" })).unwrap());
        let change = &mut |s: &Said| (s.text == "Erika").then(|| Said { text: "fort".into(), ..s.clone() });
        assert_eq!(black_out(&dir, NAME, change), Ok(1));
        assert!(!fs::read_to_string(&path).unwrap().contains("Erika"));
        let c = check(&read(&path).unwrap());
        assert_eq!((c.lines, c.blacked, c.wrong), (6, 1, vec![]));
        assert_eq!((forget(&dir, NAME, 4), forget(&dir, NAME, 4)), (Ok(3), Ok(0)));
        add(&dir, NAME, &one(7, "neu")).unwrap();
        let c = check(&read(&path).unwrap());
        assert_eq!((c.lines, c.begins_after, c.end.0, c.wrong), (4, 3, 7, vec![]));
        assert_eq!(lines(&path).unwrap().iter().map(|s| s.time).collect::<Vec<_>>(), [4, 5, 6, 7]);
        assert_eq!(forget(&dir, NAME, 100), Ok(4));
        add(&dir, NAME, &one(8, "neu")).unwrap();
        assert_eq!(check(&read(&path).unwrap()).end.0, 8);
        fs::remove_dir_all(dir).unwrap();
    }
}
