//! The files of a project that name somebody: deliveries, which are written anew, and others, which people have to correct.

use super::*;
use crate::build::{checksums, file_checksum, holds, is_usable, sum_lines};
use crate::model::SumLines;
use crate::csv::{Record, decode, decode_part, encode, is_latin, is_wide, trims, value, windows};
use crate::source::{Found, Kind as Written, each_line, kind};
use crate::users::{create_private, create_private_dir, patiently};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::PathBuf;

/// What becomes of a file.
#[derive(Clone, Debug, PartialEq)]
pub enum Fate {
    /// Written anew, without the person.
    Rewritten,
    /// Deleted. All its rows are in the database.
    Deleted,
    /// Deleted, because no line would be left that can be loaded, and every later run would stop there.
    Useless,
    /// Nothing, with the reason.
    Stays(&'static str),
}

impl Fate {
    pub fn shown(&self) -> &'static str {
        match self {
            Fate::Rewritten => "Lieferung, wird ohne die Person neu geschrieben",
            Fate::Deleted => "Lieferung, wird ganz gelöscht, ihre Zeilen stehen in der Datenbank",
            Fate::Useless => "Lieferung, wird ganz gelöscht: Übrig wären nur Zeilen, die sich nicht laden lassen",
            Fate::Stays(why) => why,
        }
    }
}

#[derive(Clone, Debug)]
pub struct File {
    /// Relative to the project.
    pub name: String,
    pub fate: Fate,
    edit: Option<Edit>,
}

/// A file that changes, or goes if it has no new content.
#[derive(Clone, Debug)]
pub struct Edit {
    name: String,
    new: Option<Vec<u8>>,
    /// The checksum of what is there now. A file that somebody replaces in between is left alone.
    old: String,
    /// Table, and the checksum of the delivery before and after.
    pub sums: Vec<(String, String, String)>,
}

impl Edit {
    pub fn print(&self) -> String {
        format!("{} {}", self.name, self.new.as_ref().map_or(String::new(), |n| crate::build::checksum(n)))
    }
}

/// Files that are larger are not looked through, unless they are deliveries.
const LARGE: u64 = 64 << 20;

/// All files that name somebody.
pub fn look(p: &Project, db: &Database, g: &Gone) -> Result<Vec<File>, String> {
    let mut used: BTreeMap<String, Vec<(&String, Found)>> = BTreeMap::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw && t.origin.is_none() && !t.file.is_empty()) {
        for f in p.deliveries(&t.file)? {
            used.entry(f.name.clone()).or_default().push((name, f));
        }
    }
    let mut out = Vec::new();
    for (file, tables) in &used {
        out.extend(delivery(p, db, g, file, tables).map_err(|e| format!("{file}: {e}"))?);
    }
    for name in others(p, &used.into_keys().collect())? {
        if has_words(&p.root.join(&name), g) {
            out.push(File { name, fate: Fate::Stays("bleibt, bitte von Hand ändern"), edit: None });
        }
    }
    Ok(out)
}

pub fn edits(files: &[File]) -> Vec<Edit> {
    files.iter().filter_map(|f| f.edit.clone()).collect()
}

fn delivery(p: &Project, db: &Database, g: &Gone, file: &str, tables: &[(&String, Found)]) -> Result<Option<File>, String> {
    let path = p.place_of(&tables[0].1);
    let whole = |fate, edit| Ok(Some(File { name: file.into(), fate, edit }));
    // Something else could hold what the tables do not read.
    let all = |fate: Fate| -> Result<Option<File>, String> {
        for (name, f) in tables {
            if !holds(p, name, f.clone(), db)? {
                return whole(Fate::Stays("Lieferung, bleibt: Sie ist noch nicht geladen und lässt sich nicht ändern. Bitte von Hand"), None);
            }
        }
        whole(fate, Some(Edit { name: file.into(), new: None, old: file_checksum(&path).map_err(|e| e.reason())?, sums: Vec::new() }))
    };
    let as_a_whole = || all(Fate::Deleted);
    if kind(file) != Written::Csv || tables.iter().any(|(n, _)| !p.tables[*n].format.separator.is_ascii()) {
        for (name, _) in tables {
            if has_rows(p, g, name, &path)? {
                return as_a_whole();
            }
        }
        return Ok(None);
    }
    let old = std::fs::read(&path).map_err(|e| e.reason())?;
    // Places of values can be replaced in files with one byte for a separator only.
    let plain = if is_wide(&old) { decode(&old, false).map_or_else(|_| old.clone(), |t| format!("\u{feff}{t}").into_bytes()) } else { old.clone() };
    let (mut new, mut rows) = (plain.clone(), 0);
    for (name, f) in tables {
        let t = &p.tables[*name];
        // Without the lines about somebody the sums of a file are wrong, and would count as data or stop a run.
        let without = rewrite(p, g, name, &new, &HashSet::new()).and_then(|(bytes, n, gone)| {
            let sums = if gone && t.sums == SumLines::LeaveOut { sum_lines(t, f, &new)? } else { HashSet::new() };
            if sums.is_empty() { Ok((bytes, n)) } else { rewrite(p, g, name, &new, &sums).map(|r| (r.0, r.1)) }
        });
        match without {
            Ok((bytes, n)) => (new, rows) = (bytes, n),
            Err(_) if p.tables[*name].format.latin && !is_wide(&old) && g.without(&windows(&old)).is_none() => return Ok(None),
            Err(_) if decode(&old, false).is_ok_and(|t| g.without(&t).is_none()) => return Ok(None),
            Err(_) => return as_a_whole(),
        }
    }
    if new == plain {
        return Ok(None);
    }
    if rows == 0 {
        // A file with nothing but headings is no delivery.
        return as_a_whole();
    }
    for (name, f) in tables {
        if !is_usable(&p.tables[*name], f, &new)? {
            return all(Fate::Useless);
        }
    }
    let mut sums = Vec::new();
    for (name, f) in tables {
        let t = &p.tables[*name];
        let [before, after] = checksums(p, t, f.clone(), &new)?;
        let known = match db.table(name).and_then(|t| Some((t, t.schema().index_of(CHECKSUM)?))) {
            Some((stored, c)) => has_value(stored, c, &before)?,
            None => false,
        };
        if known {
            sums.push((name.to_string(), before, after));
        } else if holds(p, name, f.clone(), db)? {
            // It has the checksum of an earlier model. With another one it would come in twice.
            return as_a_whole();
        }
    }
    whole(Fate::Rewritten, Some(Edit { name: file.into(), new: Some(new), old: crate::build::checksum(&old), sums }))
}

fn has_value(t: &Stored, column: usize, v: &str) -> Result<bool, String> {
    for from in (0..t.rows()).step_by(PIECE) {
        let c = t.read_rows(&[column], std::slice::from_ref(&(from..t.rows().min(from + PIECE)))).map_err(|e| e.to_string())?.remove(0);
        if (0..c.len()).any(|r| matches!(c.get(r), Value::Utf8(s) if s == v)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Which columns of a file hold values that say who it is, by their places.
struct Head {
    keys: Vec<(usize, String, crate::model::Field)>,
    /// Columns that a row about somebody loses if it stays.
    empty: Vec<usize>,
}

fn head(p: &Project, g: &Gone, name: &str, headings: &[String]) -> Option<Head> {
    let t = &p.tables[name];
    let at = |heading: &str| headings.iter().position(|h| h.trim() == heading.trim());
    let wanted: BTreeSet<&String> = g.groups.iter().flatten().collect();
    let mut out = Head { keys: Vec::new(), empty: Vec::new() };
    for f in t.fields.iter().filter(|f| !f.from_name && !t.turn.as_ref().is_some_and(|turn| turn.field == f.name || turn.value == f.name)) {
        let group = g.same.column(name, &f.name);
        if wanted.contains(&group) {
            out.keys.push((at(&f.heading)?, group, f.clone()));
        }
    }
    let empty: BTreeSet<&String> = g.entries.iter().filter_map(|e| e.empty.get(name)).flatten().collect();
    for (i, h) in headings.iter().enumerate() {
        let turned = t.turn.as_ref().is_some_and(|turn| turn.columns.iter().any(|(c, _)| c.trim() == h.trim()));
        match t.fields.iter().find(|f| !f.from_name && f.heading.trim() == h.trim()) {
            Some(f) if empty.contains(&f.name) => out.empty.push(i),
            // Nobody knows what it is, so it goes.
            None if !turned => out.empty.push(i),
            _ => {}
        }
    }
    Some(out)
}

fn has_rows(p: &Project, g: &Gone, name: &str, path: &Path) -> Result<bool, String> {
    let t = &p.tables[name];
    let (mut found, mut columns) = (false, None);
    each_line(path, &t.part, &t.format, Database::default().loading_room(), &mut |line, format| {
        let Some((h, trims)) = &columns else {
            columns = Some((head(p, g, name, &line.values), trims(t, &line, format)));
            return Ok(());
        };
        found |= line.values.iter().any(|v| g.without(v).is_some());
        for (i, group, f) in h.iter().flat_map(|h| &h.keys) {
            let v = line.values.get(*i).and_then(|v| value(if *trims { v.trim() } else { v }, f.ty, format)).unwrap_or(Value::Null);
            found |= v != Value::Null && g.find(group, &f.ty.field("", true).show(&v)).is_some();
        }
        Ok(())
    })?;
    Ok(found)
}

/// A line of a file: where it is, and where its values are, with their quotes.
struct Line {
    all: Range<usize>,
    cells: Vec<Range<usize>>,
}

/// Split as `csv::Splitter` does, but keep the places.
fn split(bytes: &[u8], separator: u8) -> Vec<Line> {
    let (mut out, mut cells, mut start, mut cell, mut quoted, mut i) = (Vec::new(), Vec::new(), 0, 0, false, 0);
    if bytes.starts_with("\u{feff}".as_bytes()) {
        (cell, i) = (3, 3);
    }
    while i < bytes.len() {
        match bytes[i] {
            b'"' if quoted && bytes.get(i + 1) == Some(&b'"') => i += 1,
            b'"' if quoted => quoted = false,
            _ if quoted => {}
            b'"' if i == cell => quoted = true,
            b'\r' if matches!(bytes.get(i + 1), Some(b'\n' | b'\r')) => {}
            b'\n' | b'\r' => {
                let end = bytes[cell..i].iter().rposition(|b| *b != b'\r').map_or(cell, |n| cell + n + 1);
                cells.push(cell..end);
                out.push(Line { all: start..i + 1, cells: std::mem::take(&mut cells) });
                (start, cell) = (i + 1, i + 1);
            }
            b if b == separator => {
                cells.push(cell..i);
                cell = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < bytes.len() {
        cells.push(cell..bytes.len());
        out.push(Line { all: start..bytes.len(), cells });
    }
    out
}

/// A file without the lines about somebody and without `sums`, or with others in their place. Also how many lines with
/// data it has, and whether some are gone.
fn rewrite(p: &Project, g: &Gone, name: &str, bytes: &[u8], sums: &HashSet<usize>) -> Result<(Vec<u8>, usize, bool), String> {
    let t = &p.tables[name];
    let (latin, separator) = (is_latin(bytes, t.format.latin), t.format.separator as u8);
    decode(bytes, latin)?;
    let text = |r: &Range<usize>| -> Result<String, String> {
        let raw = decode_part(&bytes[r.clone()], latin)?;
        Ok(match raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
            Some(s) => s.replace("\"\"", "\""),
            None => raw,
        })
    };
    let written = |s: &str| {
        let quote = s.contains(['"', '\n', '\r', t.format.separator]);
        encode(&if quote { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.into() }, latin)
    };
    let (mut out, mut done, mut rows, mut line, mut columns) = (Vec::new(), 0, 0, 1, None);
    let (mut trim, mut gone) = (false, false);
    for l in split(bytes, separator) {
        let number = line;
        // As `csv::Splitter` counts them.
        let all = &bytes[l.all.clone()];
        line += all.iter().filter(|b| **b == b'\n').count() + usize::from(all.ends_with(b"\r"));
        let cells = l.cells.iter().map(text).collect::<Result<Vec<_>, _>>()?;
        if cells.iter().all(String::is_empty) {
            continue;
        }
        let mut new = cells.clone();
        if number >= t.part.header && columns.is_none() {
            trim = trims(t, &Record::new(number, cells.clone()), &t.format);
            columns = Some(head(p, g, name, &cells).ok_or("die Überschriften fehlen")?);
            continue;
        }
        let Some(h) = &columns else { continue };
        let mut fate = if sums.contains(&number) { super::Fate::Gone } else { super::Fate::Same };
        for (i, group, f) in &h.keys {
            let field = f.ty.field("", true);
            let v = cells.get(*i).and_then(|v| value(if trim { v.trim() } else { v }, f.ty, &t.format)).unwrap_or(Value::Null);
            let Some(e) = Some(&v).filter(|v| **v != Value::Null).and_then(|v| g.find(group, &field.show(v))) else { continue };
            if !e.sums {
                fate = super::Fate::Gone;
                break;
            }
            new[*i] = match pseudonym(e.number, &field) {
                Value::Null => String::new(),
                v => v.to_string(),
            };
            h.empty.iter().for_each(|c| new.get_mut(*c).into_iter().for_each(String::clear));
            fate = super::Fate::Changed;
        }
        if fate == super::Fate::Gone {
            gone = true;
            out.extend(&bytes[done..l.all.start]);
            done = l.all.end;
            continue;
        }
        rows += 1;
        for s in &mut new {
            if let Some(w) = g.without(s) {
                *s = w;
            }
        }
        for ((old, new), place) in cells.iter().zip(&new).zip(&l.cells).filter(|((a, b), _)| a != b) {
            out.extend(&bytes[done..place.start]);
            out.extend(written(new));
            done = place.end;
            debug_assert_ne!(old, new);
        }
    }
    out.extend(&bytes[done..]);
    Ok((out, rows, gone))
}

/// All files of the project that are no deliveries, and not those that are looked after otherwise.
fn others(p: &Project, deliveries: &BTreeSet<String>) -> Result<Vec<String>, String> {
    let apart = ["datenbank", ".git", crate::upload::FOLDER, "zugang/protokoll.jsonl", "zugang/zugriffe.jsonl", "zugang/geloescht.json", "zugang/geloescht.schluessel", "zugang/loeschung"];
    let (mut out, mut next) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(dir) = next.pop() {
        let here = p.root.join(&dir);
        for e in std::fs::read_dir(&here).map_err(|e| format!("{}: {}", here.display(), e.reason()))?.flatten() {
            let path = dir.join(e.file_name());
            let name = path.to_string_lossy().replace('\\', "/");
            let Ok(kind) = e.file_type() else { continue };
            if apart.contains(&name.as_str()) || deliveries.contains(&name) {
                continue;
            }
            if kind.is_dir() {
                next.push(path);
            } else if kind.is_file() {
                out.push(name);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Whether a file names somebody, in its text or its own name. Also within workbooks and other packed files.
fn has_words(path: &Path, g: &Gone) -> bool {
    let says = |bytes: &[u8]| {
        let utf8 = String::from_utf8_lossy(bytes);
        utf8.lines().any(|l| g.without(l).is_some()) || bytes.iter().any(|b| *b > 127) && std::str::from_utf8(bytes).is_err() && windows(bytes).lines().any(|l| g.without(l).is_some())
    };
    if path.file_name().is_some_and(|n| g.without(&n.to_string_lossy()).is_some()) {
        return true;
    }
    if std::fs::metadata(path).map_or(true, |m| m.len() > LARGE) {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else { return false };
    if bytes.starts_with(b"PK")
        && let Ok(mut z) = zip::ZipArchive::new(std::io::Cursor::new(&bytes))
    {
        return (0..z.len()).any(|i| {
            let mut inner = Vec::new();
            z.by_index(i).is_ok_and(|f| f.take(LARGE).read_to_end(&mut inner).is_ok()) && says(String::from_utf8_lossy(&inner).replace(['<', '>'], "\n").as_bytes())
        });
    }
    says(&bytes)
}

pub fn named(p: &Project, g: &Gone) -> Result<Vec<String>, String> {
    Ok(others(p, &BTreeSet::new())?.into_iter().filter(|n| has_words(&p.root.join(n), g)).collect())
}

/// Write down what happens to files once the database has changed. There must not be another plan.
pub fn write_plan(access: &Path, time: i64, edits: &[Edit]) -> Result<(), String> {
    drop_plan(access)?;
    let dir = access.join(PLAN);
    let failed = |e: std::io::Error| format!("{}: {}", dir.display(), e.reason());
    create_private_dir(&dir).map_err(failed)?;
    for (i, e) in edits.iter().enumerate() {
        if let Some(new) = &e.new {
            create_private(&dir.join(i.to_string())).and_then(|mut f| f.write_all(new).and_then(|()| f.sync_all())).map_err(failed)?;
        }
    }
    let list: Vec<_> = edits.iter().map(|e| json!([e.name, e.new.is_some(), e.old])).collect();
    write_private(&dir, "plan.json", &json!({"zeit": time, "dateien": list}).to_string())
}

fn plan(access: &Path) -> Result<Option<Json>, String> {
    let path = access.join(PLAN).join("plan.json");
    match std::fs::read_to_string(&path) {
        // Interrupted before anything was stored.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {}", path.display(), e.reason())),
        Ok(t) => serde_json::from_str(&t).map(Some).map_err(|e| format!("{}: {e}", path.display())),
    }
}

/// The time of a deletion that is not finished.
pub fn planned(access: &Path) -> Result<Option<i64>, String> {
    Ok(plan(access)?.and_then(|v| v["zeit"].as_i64()))
}

/// Put the new files where they belong. Doing it again changes nothing. Returns those that somebody has changed in between,
/// which stay as they are. One that fails does not keep the others from being changed.
pub fn place(root: &Path, access: &Path) -> Result<Vec<String>, String> {
    let plan = plan(access)?.unwrap_or_default();
    let (mut other, mut wrong) = (Vec::new(), Vec::new());
    for (i, e) in plan["dateien"].as_array().into_iter().flatten().enumerate() {
        let name = e[0].as_str().unwrap_or("");
        let (to, new) = (root.join(name), access.join(PLAN).join(i.to_string()));
        let now = match file_checksum(&to) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                wrong.push(format!("{}: {}", to.display(), e.reason()));
                continue;
            }
            Ok(sum) => sum,
        };
        let done = if e[2].as_str() != Some(&now) {
            // Either it has been done before, or this is another file.
            if e[1] == false || file_checksum(&new).is_ok_and(|n| n != now) {
                other.push(name.to_string());
            }
            Ok(())
        } else if e[1] == false {
            patiently(|| std::fs::remove_file(&to))
        } else {
            put(&new, &to)
        };
        wrong.extend(done.err().map(|e| format!("{}: {}", to.display(), e.reason())));
    }
    if wrong.is_empty() { Ok(other) } else { Err(wrong.join(", ")) }
}

/// Move a file over another one, which keeps its rights.
fn put(new: &Path, to: &Path) -> std::io::Result<()> {
    let rights = std::fs::metadata(to).map(|m| m.permissions()).ok();
    // Beside it, because the folder can be on another disk.
    let near = to.with_file_name(format!(".{}.neu", to.file_name().unwrap_or_default().to_string_lossy()));
    std::fs::copy(new, &near)?;
    // Windows syncs only what is open for writing.
    std::fs::OpenOptions::new().write(true).open(&near)?.sync_all()?;
    if let Some(r) = rights {
        std::fs::set_permissions(&near, r)?;
    }
    patiently(|| std::fs::rename(&near, to))?;
    std::fs::remove_file(new)
}

pub fn drop_plan(access: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(access.join(PLAN)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("zugang/{PLAN}: {}", e.reason())),
        _ => Ok(()),
    }
}
