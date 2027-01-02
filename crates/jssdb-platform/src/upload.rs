//! Files with data that people send to a server. They wait in a folder of their own until whoever sent them has seen
//! what they change. Only then they go to where the model looks for them, and not if the run fails.

use crate::build::holds;
use crate::disk::Reason;
use crate::model::{Kind, Project, Table};
use crate::runs::now;
use crate::source::{Found, Kind as FileKind, fits, kind};
use crate::users::{create_private, create_private_dir, random_text};
use jssdb_storage::Database;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Where files wait, in the project.
pub const FOLDER: &str = ".hochgeladen";
/// So much is sent at once. Whoever sends for longer than the patience of `http` is cut off.
pub const PIECE: usize = 1 << 20;
const MAX_FILE: u64 = 2 << 30;
/// A workbook is read into memory as a whole.
const MAX_WORKBOOK: u64 = 50 << 20;
/// All that wait together.
const MAX_ALL: u64 = 8 << 30;
const MAX_FILES: usize = 100;
/// Of one person, so that nobody keeps others out.
const MAX_OWN: usize = 10;
/// So much stays free on the disk, for the database and everything else.
const RESERVE: u64 = 512 << 20;
/// After so many microseconds without a word, whoever sent a file will not come back.
const FORGOTTEN: i64 = 60 * 60 * 1_000_000;
/// The same for one that has not come completely, because its pieces follow at once.
const BROKEN_OFF: i64 = 5 * 60 * 1_000_000;

/// A file that is there completely.
#[derive(Clone, Debug)]
pub struct Sent {
    /// Where it belongs, relative to the project.
    pub target: String,
    pub path: PathBuf,
    pub size: u64,
}

struct Waiting {
    user: String,
    sent: Sent,
    /// Bytes that have come.
    has: u64,
    touched: i64,
    /// A piece is being written.
    busy: bool,
}

pub struct Uploads {
    folder: PathBuf,
    files: Mutex<BTreeMap<String, Waiting>>,
}

fn failed(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {}", path.display(), e.reason())
}

fn megabytes(bytes: u64) -> String {
    format!("{} MB", bytes.div_ceil(1 << 20))
}

/// The size as people read it.
pub fn show_size(bytes: u64) -> String {
    if bytes < 1 << 20 { format!("{} KB", bytes.div_ceil(1 << 10)) } else { megabytes(bytes) }
}

impl Uploads {
    /// What waited when the program ended is gone.
    pub fn of(root: &Path) -> Uploads {
        let folder = root.join(FOLDER);
        let _ = fs::remove_dir_all(&folder);
        Uploads { folder, files: Mutex::default() }
    }

    fn files(&self) -> MutexGuard<'_, BTreeMap<String, Waiting>> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take away what nobody has asked for in a long time.
    pub fn forget_old(&self) {
        let gone: Vec<String> = self.files().iter().filter(|(_, w)| w.touched + if w.has < w.sent.size { BROKEN_OFF } else { FORGOTTEN } < now()).map(|(id, _)| id.clone()).collect();
        gone.iter().for_each(|id| self.remove(id));
    }

    /// Take away everything that waits.
    pub fn clear(&self) {
        let all: Vec<String> = self.files().keys().cloned().collect();
        all.iter().for_each(|id| self.remove(id));
    }

    fn remove(&self, id: &str) {
        let mut files = self.files();
        if let Some(w) = files.remove(id) {
            let _ = fs::remove_file(&w.sent.path);
        }
        if files.is_empty() {
            let _ = fs::remove_dir(&self.folder);
        }
    }

    /// Make room for a file of `size` bytes. Returns the name to send it under.
    pub fn begin(&self, user: &str, target: &str, size: u64) -> Result<String, String> {
        self.forget_old();
        let most = if kind(target) == FileKind::Excel { MAX_WORKBOOK } else { MAX_FILE };
        if size == 0 {
            return Err("die Datei ist leer".into());
        }
        if size > most {
            return Err(format!("die Datei hat {}, hochladen lassen sich hier höchstens {}", megabytes(size), megabytes(most)));
        }
        // Whoever begins again has given up the first try.
        let again: Vec<String> = self.files().iter().filter(|(_, w)| w.user == user && w.sent.target == target).map(|(id, _)| id.clone()).collect();
        again.iter().for_each(|id| self.remove(id));
        let mut files = self.files();
        let own = files.values().filter(|w| w.user == user);
        if own.clone().count() >= MAX_OWN || own.map(|w| w.sent.size).sum::<u64>() + size > MAX_FILE {
            return Err(format!("von dir warten schon andere hochgeladene Dateien. Zugleich gehen höchstens {MAX_OWN} mit zusammen {}", megabytes(MAX_FILE)));
        }
        let all: u64 = files.values().map(|w| w.sent.size).sum();
        if files.len() >= MAX_FILES || all + size > MAX_ALL {
            return Err("gerade warten schon zu viele hochgeladene Dateien. Versuch es später noch einmal".into());
        }
        if !self.folder.is_dir() {
            create_private_dir(&self.folder).map_err(|e| failed(&self.folder, &e))?;
        }
        // Others that are not complete yet will need their room, too. Its rows are stored as well.
        let open: u64 = files.values().map(|w| w.sent.size - w.has).sum();
        let free = fs4::available_space(&self.folder).map_err(|e| failed(&self.folder, &e))?;
        if free < RESERVE + open + 2 * size {
            return Err("auf dem Server ist zu wenig Platz für die Datei".into());
        }
        let id = random_text()?;
        // How a file is read depends on how its name ends.
        let path = self.folder.join(format!("{}.{}", &id[..16], ending(target)));
        create_private(&path).map_err(|e| failed(&path, &e))?;
        files.insert(id.clone(), Waiting { user: user.into(), sent: Sent { target: target.into(), path, size }, has: 0, touched: now(), busy: false });
        Ok(id)
    }

    /// Add what comes at `at`. Sending a piece once more changes nothing, because what was looked at must stay as it is. Returns how much there is.
    pub fn add(&self, user: &str, id: &str, at: u64, bytes: &[u8]) -> Result<u64, String> {
        let mut files = self.files();
        let w = files.get_mut(id).filter(|w| w.user == user).ok_or(UNKNOWN)?;
        let end = at.saturating_add(bytes.len() as u64);
        if end <= w.has {
            return Ok(w.has);
        }
        if at != w.has || end > w.sent.size || w.busy {
            return Err("die Teile der Datei passen nicht zusammen. Lade sie noch einmal hoch".into());
        }
        w.busy = true;
        let (path, size) = (w.sent.path.clone(), w.sent.size);
        // Writing can take long, and others need not wait for it.
        drop(files);
        let done = OpenOptions::new().write(true).open(&path).and_then(|mut f| {
            f.seek(SeekFrom::Start(at))?;
            f.write_all(bytes)?;
            if end == size { f.sync_all() } else { Ok(()) }
        });
        if let Err(e) = done {
            // On a full disk it must not take the room of others.
            self.remove(id);
            return Err(failed(&path, &e));
        }
        let mut files = self.files();
        let Some(w) = files.get_mut(id) else {
            // Somebody took it away meanwhile, which fails on Windows while it is open.
            let _ = fs::remove_file(&path);
            return Err(UNKNOWN.into());
        };
        w.busy = false;
        (w.has, w.touched) = (end, now());
        Ok(w.has)
    }

    /// A file that has come completely.
    pub fn get(&self, user: &str, id: &str) -> Result<Sent, String> {
        let mut files = self.files();
        let w = files.get_mut(id).filter(|w| w.user == user).ok_or(UNKNOWN)?;
        if w.has < w.sent.size || w.busy {
            return Err("die Datei ist noch nicht ganz hochgeladen".into());
        }
        w.touched = now();
        Ok(w.sent.clone())
    }

    /// Take a file away, unless it has gone to its place.
    pub fn discard(&self, user: &str, id: &str) {
        if self.files().get(id).is_some_and(|w| w.user == user) {
            self.remove(id);
        }
    }
}

const UNKNOWN: &str = "diese hochgeladene Datei gibt es nicht mehr. Lade sie noch einmal hoch";

/// The tables that take in files.
pub fn takes(t: &Table) -> bool {
    t.kind == Kind::Raw && t.origin.is_none() && !t.file.is_empty()
}

/// Whether this can be the last part of a path, on any system.
fn is_plain(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let device = ["con", "prn", "aux", "nul"].contains(&stem.as_str()) || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt")));
    !name.is_empty() && name.len() <= 200 && !device && !name.starts_with(['.', '~', ' ']) && !name.ends_with(['.', ' '])
        && !name.chars().any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
}

/// Whether a file for data may have this path. Nothing of the model or the platform has such a one.
fn is_for_data(path: &str) -> bool {
    let lower = path.to_lowercase();
    let first = lower.split('/').next().unwrap_or("");
    path.split('/').all(is_plain) && !["zugang", "datenbank"].contains(&first) && ![".yaml", ".yml", ".sql"].iter().any(|e| lower.ends_with(e))
}

/// Where a file called `name` belongs if it is for this table.
pub fn target(table: &str, file: &str, name: &str) -> Result<String, String> {
    if !is_plain(name) {
        return Err(format!("'{name}' geht nicht als Name einer Datei"));
    }
    let to = match file.contains('*') {
        // It gets the only name that the model knows.
        false if ending(name) == ending(file) => file.into(),
        false => return Err(format!("'{table}' erwartet eine Datei wie {}, nicht '{name}'", last(file))),
        true => file.rsplit_once('/').map_or(name.into(), |(folder, _)| format!("{folder}/{name}")),
    };
    if file.contains('*') && fits(file, &to).is_none() {
        return Err(format!("'{name}' passt nicht zu '{table}'. Dort heißen die Dateien {}, und * steht für beliebigen Text", last(file)));
    }
    checked(&to).map(|()| to)
}

fn ending(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase())
}

fn last(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// How many lines of a file fit into a run on a computer with so many bytes of memory. Measured with 16 GB and two
/// fields, a table and a `bestand` that adds it up: 230 million lines took 8 GB, 480 million more than 12.
fn most_lines(t: &Table, memory: u64) -> u64 {
    let rows = t.turn.as_ref().map_or(1, |turn| turn.columns.len().max(1));
    // Each row also says from which delivery it is.
    memory / 16 / ((t.fields.len() + 2) * rows) as u64
}

fn lines(path: &Path) -> std::io::Result<u64> {
    let (mut from, mut some, mut count) = (fs::File::open(path)?, vec![0; 1 << 18], 0);
    loop {
        let n = from.read(&mut some)?;
        if n == 0 {
            return Ok(count);
        }
        count += some[..n].iter().filter(|b| **b == b'\n').count() as u64;
    }
}

/// Refuse a path that no upload may have.
pub fn checked(target: &str) -> Result<(), String> {
    // Of the others nobody knows beforehand how much memory they take.
    if kind(target) != FileKind::Csv && !["xlsx", "xlsm"].contains(&&*ending(target)) {
        return Err(format!("Dateien mit der Endung .{} lassen sich nicht hochladen, nur CSV, .xlsx und .xlsm", ending(target)));
    }
    if is_for_data(target) { Ok(()) } else { Err(format!("nach '{target}' lässt sich nichts hochladen")) }
}

/// The tables that read this file. Two of them can read different sheets of one workbook.
pub fn readers(p: &Project, target: &str) -> Vec<String> {
    let reads = |t: &Table| takes(t) && (t.file == target || fits(&t.file, target).is_some());
    p.tables.iter().filter(|(_, t)| reads(t)).map(|(n, _)| n.clone()).collect()
}

/// Let the model find this file as if it were in its place. Returns the size of a file that it would replace.
/// Nobody finds out later what a file said that was replaced unnoticed.
pub fn bring(p: &mut Project, db: &Database, sent: &Sent) -> Result<Option<u64>, String> {
    checked(&sent.target)?;
    let target = &sent.target;
    let readers = readers(p, target);
    if readers.is_empty() {
        return Err(format!("keine Tabelle im Modell liest '{target}'"));
    }
    if kind(target) == FileKind::Excel {
        let bytes = fs::read(&sent.path).map_err(|e| failed(&sent.path, &e))?;
        let sheets: Vec<_> = readers.iter().flat_map(|n| p.tables[n].part.sheets()).collect();
        crate::unpack::check(&bytes, &sheets, crate::unpack::budget())?;
    }
    if kind(target) == FileKind::Csv {
        let most = readers.iter().map(|n| most_lines(&p.tables[n], jssdb_hardware::memory().unwrap_or(4 << 30))).min().unwrap_or(0);
        let lines = lines(&sent.path).map_err(|e| failed(&sent.path, &e))?;
        if lines > most {
            return Err(format!("die Datei hat etwa {} Millionen Zeilen, und der Speicher dieses Servers reicht auf einmal für höchstens {}. \
                                Verteile sie auf mehrere Dateien", lines.div_ceil(1_000_000), most / 1_000_000));
        }
    }
    let path = p.root.join(target);
    // The same name where capitals make no difference.
    let same = |n: &str| n.to_lowercase() == last(target).to_lowercase();
    let there = match fs::read_dir(path.parent().unwrap_or(&p.root)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("auf dem Server darf JSSDB den Ordner von '{target}' nicht lesen: {}", e.reason())),
        Ok(all) => all.filter_map(Result::ok).map(|e| e.file_name().to_string_lossy().into_owned()).find(|n| same(n)),
    };
    // Windows has short names besides, such as UMSATZ~1.CSV.
    if there.is_none() && path.symlink_metadata().is_ok() {
        return Err(format!("'{}' meint dort eine andere Datei. Nimm einen anderen Namen", last(target)));
    }
    if let Some(there) = &there {
        if there != last(target) || !path.is_file() || readers.iter().any(|n| p.tables[n].file.contains('*')) {
            return Err(format!("'{there}' gibt es dort schon, und nichts wird überschrieben. Nimm einen anderen Namen. Auch eine berichtigte Datei ist eine neue Lieferung"));
        }
        for n in &readers {
            if !holds(p, n, Found { name: target.clone(), star: String::new() }, db)? {
                return Err(format!("'{target}' liegt dort schon und ist noch nicht in '{n}' geladen. Ersetzt ginge sie verloren. Lade zuerst die Daten"));
            }
        }
    }
    p.brought.insert(target.clone(), sent.path.clone());
    for n in &readers {
        let t = &p.tables[n];
        if t.whole && let Some(l) = p.deliveries(&t.file)?.pop().filter(|l| l.name != *target) {
            return Err(format!("die Datei würde nichts ändern: '{n}' nimmt von allen Dateien die letzte nach dem Namen, und das bleibt {}", last(&l.name)));
        }
    }
    Ok(there.map(|_| fs::metadata(&path).map_or(0, |m| m.len())))
}

/// Files that went to their places, until the run has taken them in.
pub struct Placed {
    /// The place, and a copy of what was there.
    files: Vec<(PathBuf, Option<PathBuf>)>,
}

/// Put files where the model looks for them. Each comes there as a whole or not at all.
pub fn place(root: &Path, all: &[Sent]) -> Result<Placed, String> {
    let mut placed = Placed { files: Vec::new() };
    for sent in all {
        if let Err(e) = place_one(root, sent, &mut placed) {
            return Err(placed.undo().err().map_or(e.clone(), |u| format!("{e}\n{u}")));
        }
    }
    Ok(placed)
}

fn place_one(root: &Path, sent: &Sent, placed: &mut Placed) -> Result<(), String> {
    let to = root.join(&sent.target);
    let folder = to.parent().unwrap_or(root);
    let missing: Vec<&Path> = folder.ancestors().take_while(|f| !f.exists()).collect();
    missing.into_iter().rev().try_for_each(|f| create_private_dir(f).map_err(|e| failed(f, &e)))?;
    // The old one stays in its place until the new one takes it.
    let old = if to.exists() {
        let old = sent.path.with_extension("alt");
        fs::copy(&to, &old).map_err(|e| failed(&old, &e))?;
        Some(old)
    } else {
        None
    };
    let moved = fs::rename(&sent.path, &to).or_else(|_| {
        // The folder may be on another disk. A name that begins with a dot fits no model.
        let near = folder.join(format!(".{}.neu", last(&sent.target)));
        let done = fs::copy(&sent.path, &near).and_then(|_| OpenOptions::new().append(true).open(&near)?.sync_all()).and_then(|()| fs::rename(&near, &to));
        let _ = fs::remove_file(&sent.path);
        done.inspect_err(|_| drop(fs::remove_file(&near)))
    });
    if let Err(e) = moved {
        old.iter().for_each(|o| drop(fs::remove_file(o)));
        return Err(failed(&to, &e));
    }
    placed.files.push((to, old));
    Ok(())
}

impl Placed {
    /// The files stay.
    pub fn keep(self) {
        self.files.iter().filter_map(|f| f.1.as_ref()).for_each(|old| drop(fs::remove_file(old)));
    }

    /// Everything is as it was before.
    pub fn undo(self) -> Result<(), String> {
        for (to, old) in self.files.iter().rev() {
            let done = match old {
                Some(old) => fs::rename(old, to).or_else(|_| fs::copy(old, to).and_then(|_| fs::remove_file(old))),
                None => fs::remove_file(to),
            };
            done.map_err(|e| format!("die hochgeladene Datei ließ sich nicht zurücknehmen: {}", failed(to, &e)))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_but_data_can_be_reached() {
        for good in ["daten/a.csv", "x.csv", "daten/erp/Aufträge 2026 (neu).xlsx"] {
            assert!(is_for_data(good), "{good}");
        }
        for bad in ["", "daten/", "/x.csv", "../x.csv", "daten/../x.csv", "zugang/x.csv", "Zugang/x.csv", "datenbank/x.csv", "rollen/x.yaml", "a.SQL", "daten/.x.csv", "c:/x.csv",
            "daten\\x.csv", "daten/x.csv ", "daten/nul.csv", "daten/COM1.csv", ".alt/x.csv", "daten/a\nb.csv", "daten/a*.csv", "zugang./x.csv"] {
            assert!(!is_for_data(bad), "{bad}");
        }
        assert_eq!(target("a", "daten/a_*.csv", "A_1.csv").unwrap(), "daten/A_1.csv");
        assert_eq!(target("a", "daten/a.csv", "Export vom 3.1.CSV").unwrap(), "daten/a.csv");
        for (file, name) in [("daten/a_*.csv", "b_1.csv"), ("daten/a_*.csv", "../a_1.csv"), ("daten/a.csv", "a.xlsx"), ("daten/*", "x.yaml"), ("daten/a_*", "a_/../../x")] {
            assert!(target("a", file, name).is_err(), "{file} {name}");
        }
    }

    #[test]
    fn pieces_make_a_file_of_one_person() {
        let root = std::env::temp_dir().join(format!("jssdb-upload-{}", std::process::id()));
        fs::create_dir_all(root.join("daten")).unwrap();
        fs::write(root.join("daten/x.csv"), "alt").unwrap();
        let all = Uploads::of(&root);
        assert!(all.begin("a", "x.csv", 0).is_err() && all.begin("a", "x.csv", MAX_FILE + 1).is_err() && all.begin("a", "x.xlsx", MAX_WORKBOOK + 1).is_err());
        let id = all.begin("a", "daten/x.csv", 6).unwrap();
        assert!(all.add("b", &id, 0, b"abc").is_err());
        assert_eq!(all.add("a", &id, 0, b"abc"), Ok(3));
        assert!(all.get("a", &id).is_err() && all.add("a", &id, 4, b"f").is_err() && all.add("a", &id, 3, b"defg").is_err());
        // An answer was lost, so the piece comes again.
        assert_eq!(all.add("a", &id, 0, b"abc"), Ok(3));
        assert_eq!(all.add("a", &id, 3, b"def"), Ok(6));
        assert!(all.get("b", &id).is_err());
        let sent = all.get("a", &id).unwrap();
        fs::write(root.join("lang.csv"), "ort\nA\nB").unwrap();
        assert_eq!(lines(&root.join("lang.csv")).unwrap(), 2);
        fs::remove_file(root.join("lang.csv")).unwrap();
        // What somebody has seen in the preview stays as it is.
        assert_eq!(all.add("a", &id, 0, b"xyz"), Ok(6));
        assert_eq!(fs::read_to_string(&sent.path).unwrap(), "abcdef");
        let read = || fs::read_to_string(root.join("daten/x.csv")).unwrap();
        place(&root, std::slice::from_ref(&sent)).unwrap().undo().unwrap();
        assert_eq!(read(), "alt");
        all.discard("a", &id);
        assert!(!root.join(FOLDER).exists());

        // The second cannot be placed, so the first does not stay.
        let sent = |target: &str| {
            let id = all.begin("a", target, 3).unwrap();
            all.add("a", &id, 0, b"neu").unwrap();
            (all.get("a", &id).unwrap(), id)
        };
        let (one, two) = (sent("daten/x.csv"), sent("daten/x.csv/y.csv"));
        assert!(place(&root, &[one.0, two.0]).is_err());
        assert_eq!(read(), "alt");
        let three = sent("daten/x.csv");
        place(&root, &[three.0]).unwrap().keep();
        assert_eq!(read(), "neu");
        // Beginning again gives up the first try.
        let first = all.begin("a", "daten/z.csv", 1).unwrap();
        all.begin("a", "daten/z.csv", 1).unwrap();
        assert!(all.add("a", &first, 0, b"x").is_err());
        drop(Uploads::of(&root));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        fs::remove_dir_all(&root).unwrap();
    }
}
