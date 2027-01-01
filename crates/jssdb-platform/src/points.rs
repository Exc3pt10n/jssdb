//! Backups of a project every few minutes that save only what has changed. Each is a complete state of
//! the project at one moment, a point, and any of them can become a project again.
//!
//! A target is a folder with these files:
//!
//! | File | Content |
//! |---|---|
//! | `sicherung.txt` | whose backup it is |
//! | `staende/TIME.stand` | one point: every file with its size and its pieces. It ends with a checksum |
//! | `teile/ab/REST` | a piece of some files, named after its SHA-256, or a list of pieces of one large file |
//! | `sperre` | locked while somebody writes here |
//!
//! Files are cut where their content says so, not at fixed places. So a table that was written anew with some more rows
//! has nearly the same pieces as before. A piece is stored once and never changed. A point is written when all its
//! pieces are durable, so whatever is interrupted leaves only pieces that nobody needs.

use crate::backup::{DATABASE, MARK, failed, failed_store, is_time, left_out, name, origin, outside};
use crate::runs::{now, show_time};
use crate::users::{create_private, create_private_dir, patiently};
use aws_lc_rs::digest::{SHA256, digest};
use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use jssdb_persist::{Snapshot, Store};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

const POINTS: &str = "staende";
const PIECES: &str = "teile";
const LOCK: &str = "sperre";
const END: &str = ".stand";
/// A file that is being written.
const NEW: &str = ".neu";
/// A point that could not be read any more.
const BROKEN: &str = ".kaputt";
/// The first line of a point, with the version of the format.
const HEAD: &str = "JSSDB-Stand 1";

/// All points stay for so long, in microseconds.
const ALL: i64 = 48 * HOUR;
/// After that the last one of each day, for so long.
const DAILY: i64 = 14 * 24 * HOUR;
const HOUR: i64 = 60 * 60 * 1_000_000;
const DAY: i64 = 24 * HOUR;
/// So many points are deleted in a round at most. One becomes too old in each, and a clock that is wrong for a while must not
/// cost all of them.
const FORGET: usize = 2;

/// The smallest and the largest piece, except at the end of a file.
const MIN: usize = 256 << 10;
const MAX: usize = 4 << 20;
/// A file with more pieces has a list of its own.
const FEW: usize = 8;
/// Pieces that are made durable together.
const TOGETHER: usize = 64;
/// In so many rounds, which take about a day, every piece is read again.
const ROUNDS: i64 = 128;
/// How long a round is, in microseconds. Points are made about as often.
pub const ROUND: i64 = 10 * 60 * 1_000_000;

type Sum = [u8; 32];
/// Size and content of files that are stored already, by what tells their content.
type Known = HashMap<String, (u64, Content)>;
/// Gets the files of the database as they are now. It is told which of them are stored already.
type Look<'a> = dyn FnMut(&dyn Fn(&str) -> bool) -> Result<Snapshot, String> + 'a;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Piece {
    sum: Sum,
    size: u32,
}

/// The pieces of a file, or the one that lists them.
#[derive(Clone, Debug, PartialEq)]
enum Content {
    Pieces(Vec<Piece>),
    List(Piece),
}

#[derive(Clone, Debug, PartialEq)]
struct Item {
    /// Relative to the project, with `/`.
    path: String,
    size: u64,
    /// As long as this is the same, so is the content. Empty if that is not certain.
    key: String,
    content: Content,
}

/// The state of a project at one moment.
#[derive(Clone, Debug)]
struct Point {
    time: i64,
    folders: Vec<String>,
    items: Vec<Item>,
}

fn hex(sum: &[u8]) -> String {
    sum.iter().map(|b| format!("{b:02x}")).collect()
}

fn sum_of(bytes: &[u8]) -> Sum {
    digest(&SHA256, bytes).as_ref().try_into().expect("32 bytes")
}

fn from_hex(text: &str) -> Option<Sum> {
    let digit = |i: usize| text.as_bytes().get(i).and_then(|b| char::from(*b).to_digit(16));
    let mut out = [0; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = (digit(2 * i)? * 16 + digit(2 * i + 1)?) as u8;
    }
    (text.len() == 64).then_some(out)
}

/// Cuts a stream of bytes. Where it cuts depends on the 64 bytes before, so after a change the same places are found again.
struct Cutter {
    table: [u64; 256],
    held: Vec<u8>,
    at: usize,
    hash: u64,
}

impl Cutter {
    fn new() -> Cutter {
        // Any numbers do, but they must stay the same for ever, or nothing that is stored fits any more.
        let mut seed = 0x6A53_5344_4221_2027_u64;
        let table = std::array::from_fn(|_| {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let z = (seed ^ (seed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        });
        Cutter { table, held: Vec::new(), at: 0, hash: 0 }
    }

    fn add(&mut self, bytes: &[u8], out: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        self.held.extend_from_slice(bytes);
        let mut begin = 0;
        while let Some(len) = self.cut(begin) {
            out(&self.held[begin..begin + len])?;
            begin += len;
            (self.at, self.hash) = (0, 0);
        }
        self.held.drain(..begin);
        Ok(())
    }

    /// The length of the piece that starts at `begin`, if its end is there.
    fn cut(&mut self, begin: usize) -> Option<usize> {
        let held = &self.held[begin..];
        let (mut hash, from) = (self.hash, self.at.max(MIN - 64));
        for (i, b) in held.iter().enumerate().take(MAX).skip(from) {
            hash = (hash << 1).wrapping_add(self.table[usize::from(*b)]);
            // About every 2^20 bytes.
            if i + 1 >= MIN && hash >> 44 == 0 || i + 1 == MAX {
                return Some(i + 1);
            }
        }
        (self.at, self.hash) = (held.len().max(from), hash);
        None
    }

    fn end(&mut self, out: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        let rest = std::mem::take(&mut self.held);
        (self.at, self.hash) = (0, 0);
        if rest.is_empty() { Ok(()) } else { out(&rest) }
    }
}

/// Network drives often refuse this, and then nothing better can be done.
fn sync_folder(dir: &Path) {
    #[cfg(unix)]
    let _ = File::open(dir).and_then(|f| f.sync_all());
    #[cfg(not(unix))]
    let _ = dir;
}

/// Why a piece cannot be used.
enum Lost {
    /// It is gone or has other bytes.
    Surely(String),
    /// It may be fine.
    Perhaps(String),
}

impl From<Lost> for String {
    fn from(l: Lost) -> String {
        match l {
            Lost::Surely(e) | Lost::Perhaps(e) => e,
        }
    }
}

/// What the points need.
struct Needs {
    pieces: HashSet<Sum>,
    /// The points that cannot be restored.
    broken: Vec<PathBuf>,
    /// A list or all points could not be read, so `pieces` is not all.
    is_partial: bool,
}

/// The folder in which the pieces are.
struct Pieces {
    dir: PathBuf,
    /// Written, but not durable.
    fresh: Vec<(PathBuf, PathBuf)>,
    /// Known to be there.
    seen: HashSet<Sum>,
    /// Those that are there but could not be read. A drive may be better soon or never, so they stay, but nothing
    /// new relies on them.
    bad: HashSet<Sum>,
    written: u64,
}

impl Pieces {
    fn of(series: &Path) -> Pieces {
        Pieces { dir: series.join(PIECES), fresh: Vec::new(), seen: HashSet::new(), bad: HashSet::new(), written: 0 }
    }

    fn path(&self, sum: &Sum) -> PathBuf {
        let name = hex(sum);
        self.dir.join(&name[..2]).join(&name[2..])
    }

    fn is_there(&self, p: &Piece) -> bool {
        fs::metadata(self.path(&p.sum)).is_ok_and(|m| m.len() == u64::from(p.size))
    }

    fn put(&mut self, bytes: &[u8]) -> Result<Piece, String> {
        let p = Piece { sum: sum_of(bytes), size: bytes.len() as u32 };
        if !self.seen.contains(&p.sum) && (self.bad.contains(&p.sum) || !self.is_there(&p)) {
            let path = self.path(&p.sum);
            let folder = path.parent().expect("has one");
            match create_private_dir(folder) {
                Ok(()) => sync_folder(&self.dir),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(folder, &e)),
            }
            let new = PathBuf::from(format!("{}{NEW}", path.display()));
            create_private(&new).and_then(|mut f| f.write_all(bytes)).map_err(|e| failed(&new, &e))?;
            self.written += bytes.len() as u64;
            self.fresh.push((new, path));
            if self.fresh.len() >= TOGETHER {
                self.settle()?;
            }
        }
        self.seen.insert(p.sum);
        Ok(p)
    }

    /// Make durable what was written. Syncing many files at once is much faster, since the disk can do it together.
    fn settle(&mut self) -> Result<(), String> {
        let fresh = std::mem::take(&mut self.fresh);
        let sync = |(new, path): &(PathBuf, PathBuf)| {
            let done = File::options().append(true).open(new).and_then(|f| f.sync_all()).and_then(|()| patiently(|| fs::rename(new, path)));
            done.map_err(|e| failed(new, &e))
        };
        std::thread::scope(|s| {
            let parts: Vec<_> = fresh.chunks(TOGETHER.div_ceil(8)).map(|part| s.spawn(move || part.iter().try_for_each(sync))).collect();
            parts.into_iter().try_for_each(|t| t.join().unwrap_or_else(|_| Err("Absturz beim Schreiben der Sicherung".into())))
        })?;
        fresh.iter().filter_map(|(_, p)| p.parent()).collect::<HashSet<_>>().into_iter().for_each(sync_folder);
        Ok(())
    }

    /// The bytes of a piece, if they are the right ones.
    fn get(&self, sum: &Sum) -> Result<Vec<u8>, Lost> {
        let path = self.path(sum);
        let bytes = fs::read(&path).map_err(|e| {
            let text = failed(&path, &e);
            if e.kind() == ErrorKind::NotFound { Lost::Surely(text) } else { Lost::Perhaps(text) }
        })?;
        if sum_of(&bytes) == *sum { Ok(bytes) } else { Err(Lost::Surely(failed(&path, &"ist beschädigt"))) }
    }

    fn list(&self, c: &Content) -> Result<Vec<Piece>, Lost> {
        let list = match c {
            Content::Pieces(all) => return Ok(all.clone()),
            Content::List(list) => self.get(&list.sum)?,
        };
        let one = |b: &[u8; 36]| Piece { sum: b[..32].try_into().expect("32 bytes"), size: u32::from_le_bytes(b[32..].try_into().expect("4 bytes")) };
        Ok(list.as_chunks::<36>().0.iter().map(one).collect())
    }

    /// Whether a new point may refer to this content instead of storing it.
    fn is_whole(&mut self, c: &Content) -> bool {
        let list = if let Content::List(p) = c { Some(*p) } else { None };
        match self.list(c) {
            Ok(all) => all.iter().chain(&list).all(|p| self.is_there(p) && !self.bad.contains(&p.sum)),
            Err(e) => {
                if let (Lost::Perhaps(_), Some(p)) = (e, list) {
                    self.bad.insert(p.sum);
                }
                false
            }
        }
    }

    /// The pieces that are there, with their sizes as far as they can be told.
    fn all(&self) -> Result<HashMap<Sum, Option<u64>>, String> {
        let mut out = HashMap::new();
        for first in 0..=255_u8 {
            for path in entries(&self.dir.join(hex(&[first])))?.unwrap_or_default() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let Some(sum) = from_hex(&format!("{first:02x}{name}")) else { continue };
                match fs::metadata(&path) {
                    Err(e) if e.kind() == ErrorKind::NotFound => {}
                    m => drop(out.insert(sum, m.ok().map(|m| m.len()))),
                }
            }
        }
        Ok(out)
    }

    /// Compare all points with the pieces that are there.
    fn examine(&mut self, series: &Path) -> Result<Needs, String> {
        let all = self.all()?;
        let is_there = |p: &Piece| all.get(&p.sum).is_some_and(|size| size.is_none_or(|s| s == u64::from(p.size)));
        let points = points(series)?;
        // Without any point, either there are no pieces yet, or the folder of the points is away for a moment.
        let mut needs = Needs { pieces: HashSet::new(), broken: Vec::new(), is_partial: points.is_empty() };
        // Most points share most lists.
        let mut lists: HashMap<Sum, bool> = HashMap::new();
        for (_, path) in points {
            let point = match Point::read(&path) {
                Ok(p) => p,
                Err(Unreadable::Damaged) => {
                    needs.broken.push(path);
                    continue;
                }
                Err(Unreadable::Other(e)) => return Err(e),
            };
            let mut is_whole = true;
            for i in &point.items {
                if let Content::List(p) = &i.content {
                    if let Some(known) = lists.get(&p.sum) {
                        is_whole &= known;
                        continue;
                    }
                    needs.pieces.insert(p.sum);
                }
                let whole = match self.list(&i.content) {
                    Ok(pieces) => {
                        needs.pieces.extend(pieces.iter().map(|p| p.sum));
                        pieces.iter().all(is_there)
                    }
                    Err(Lost::Surely(_)) => false,
                    Err(Lost::Perhaps(_)) => {
                        needs.is_partial = true;
                        if let Content::List(p) = &i.content {
                            self.bad.insert(p.sum);
                        }
                        true
                    }
                };
                if let Content::List(p) = &i.content {
                    lists.insert(p.sum, whole);
                }
                is_whole &= whole;
            }
            if !is_whole {
                needs.broken.push(path);
            }
        }
        Ok(needs)
    }

    /// Store what `read` hands over, and say how much it was.
    fn store(&mut self, read: impl FnOnce(&mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String>) -> Result<(u64, Content), String> {
        let (mut cutter, mut all, mut size) = (Cutter::new(), Vec::new(), 0);
        let put = &mut |piece: &[u8]| {
            all.push(self.put(piece)?);
            Ok(())
        };
        read(&mut |bytes| {
            size += bytes.len() as u64;
            cutter.add(bytes, put)
        })?;
        cutter.end(put)?;
        if all.len() <= FEW {
            return Ok((size, Content::Pieces(all)));
        }
        let list: Vec<u8> = all.iter().flat_map(|p| p.sum.into_iter().chain(p.size.to_le_bytes())).collect();
        Ok((size, Content::List(self.put(&list)?)))
    }

    /// Delete all pieces but those that are `needed`.
    fn sweep(&self, needed: &HashSet<Sum>) -> Result<(), String> {
        for first in 0..=255_u8 {
            let folder = self.dir.join(hex(&[first]));
            let Some(entries) = entries(&folder)? else { continue };
            for path in entries {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let sum = from_hex(&format!("{first:02x}{name}"));
                // Of others nobody knows whose they are, except what was not finished.
                if sum.is_some_and(|s| !needed.contains(&s)) || name.ends_with(NEW) {
                    fs::remove_file(&path).map_err(|e| failed(&path, &e))?;
                }
            }
        }
        Ok(())
    }

    /// Read some of the pieces again, others in each round, and delete damaged ones, so that the next
    /// point stores them anew if the project still has them. Says how many there were.
    fn look_after(&mut self, round: i64) -> Result<usize, String> {
        let (mut damaged, step) = (0, 256 / ROUNDS);
        for first in (0..step).map(|i| (round.rem_euclid(ROUNDS) * step + i) as u8) {
            for path in entries(&self.dir.join(hex(&[first])))?.unwrap_or_default() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let Some(sum) = from_hex(&format!("{first:02x}{name}")) else { continue };
                match self.get(&sum) {
                    Ok(_) => {}
                    Err(Lost::Perhaps(_)) => drop(self.bad.insert(sum)),
                    // Perhaps only the way here was disturbed.
                    Err(Lost::Surely(_)) if !matches!(self.get(&sum), Err(Lost::Surely(_))) => {}
                    Err(Lost::Surely(_)) => {
                        fs::remove_file(&path).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(failed(&path, &e)) })?;
                        damaged += 1;
                    }
                }
            }
        }
        Ok(damaged)
    }
}

/// Tells the disks of this computer apart, and those of others from them.
#[cfg(unix)]
fn disk(p: &Path) -> Result<u64, String> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(p).map(|m| m.dev()).map_err(|e| failed(p, &e))
}

/// The letter of the drive, or the other computer and its share, also behind a letter that stands for it.
#[cfg(not(unix))]
fn disk(p: &Path) -> Result<std::ffi::OsString, String> {
    let path = p.canonicalize().map_err(|e| failed(p, &e))?;
    Ok(path.components().next().map(|c| c.as_os_str().to_ascii_uppercase()).unwrap_or_default())
}

/// What is in a folder, or `None` if there is no such folder.
fn entries(folder: &Path) -> Result<Option<Vec<PathBuf>>, String> {
    let all = match fs::read_dir(folder) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        all => all.map_err(|e| failed(folder, &e))?,
    };
    all.map(|e| e.map(|e| e.path())).collect::<io::Result<_>>().map(Some).map_err(|e| failed(folder, &e))
}

/// Why a point cannot be used.
enum Unreadable {
    Damaged,
    /// It may be fine.
    Other(String),
}

impl Point {
    fn write(&self) -> String {
        let piece = |p: &Piece| json!([hex(&p.sum), p.size]);
        let mut out = format!("{HEAD}\n{}\n", json!({"zeit": self.time, "ordner": self.folders}));
        for i in &self.items {
            let (what, pieces) = match &i.content {
                Content::Pieces(all) => ("teile", all.iter().map(piece).collect()),
                Content::List(p) => ("liste", piece(p)),
            };
            out.push_str(&format!("{}\n", json!({"datei": i.path, "groesse": i.size, "kennung": i.key, what: pieces})));
        }
        let sum = hex(&sum_of(out.as_bytes()));
        out + &sum + "\n"
    }

    fn read(path: &Path) -> Result<Point, Unreadable> {
        let bytes = fs::read(path).map_err(|e| Unreadable::Other(failed(path, &e)))?;
        let text = String::from_utf8(bytes).map_err(|_| Unreadable::Damaged)?;
        let (body, sum) = text.len().checked_sub(65).and_then(|n| text.split_at_checked(n)).ok_or(Unreadable::Damaged)?;
        if sum != format!("{}\n", hex(&sum_of(body.as_bytes()))) {
            return Err(Unreadable::Damaged);
        }
        let Some(rest) = body.strip_prefix(HEAD).and_then(|b| b.strip_prefix('\n')) else {
            return Err(Unreadable::Other(failed(path, &"stammt von einer neueren Version von JSSDB")));
        };
        Point::parse(rest).ok_or(Unreadable::Damaged)
    }

    fn parse(text: &str) -> Option<Point> {
        let piece = |v: &Value| Some(Piece { sum: from_hex(v[0].as_str()?)?, size: v[1].as_u64()?.try_into().ok()? });
        let path = |v: &Value| v.as_str().filter(|p| stays_inside(p)).map(String::from);
        let mut lines = text.lines().map(|l| serde_json::from_str::<Value>(l).ok());
        let head = lines.next()??;
        let item = |v: Option<Value>| {
            let v = v?;
            let content = match v.get("liste") {
                Some(p) => Content::List(piece(p)?),
                None => Content::Pieces(v["teile"].as_array()?.iter().map(piece).collect::<Option<_>>()?),
            };
            Some(Item { path: path(&v["datei"])?, size: v["groesse"].as_u64()?, key: v["kennung"].as_str()?.into(), content })
        };
        Some(Point {
            time: head["zeit"].as_i64()?,
            folders: head["ordner"].as_array()?.iter().map(path).collect::<Option<_>>()?,
            items: lines.map(item).collect::<Option<_>>()?,
        })
    }
}

/// Whoever can write to the folder of the backups must not be able to write elsewhere through it.
fn stays_inside(path: &str) -> bool {
    !path.is_empty() && Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
}

/// The time in the name of a point, in microseconds.
fn time_of(path: &Path) -> Option<i64> {
    let name = path.file_name()?.to_str()?.strip_suffix(END).filter(|n| is_time(n))?;
    let time = DateTime::strptime("%Y-%m-%d-%H%M%S", name).ok()?;
    Some(time.to_zoned_datetime(TimeZone::UTC).ok()?.timestamp().as_microsecond())
}

/// The points in a target, the oldest first.
fn points(series: &Path) -> Result<Vec<(i64, PathBuf)>, String> {
    let all = entries(&series.join(POINTS))?.unwrap_or_default();
    let mut all: Vec<_> = all.into_iter().filter_map(|p| Some((time_of(&p)?, p))).collect();
    all.sort();
    Ok(all)
}

/// Those points that are no longer needed: after two days only the last of each day stays, and after two weeks none.
fn superfluous(all: &[(i64, PathBuf)], now: i64) -> Vec<&PathBuf> {
    let day = |t: i64| Timestamp::from_microsecond(t).map(|t| t.to_zoned_datetime(TimeZone::system()).date()).ok();
    let mut out = Vec::new();
    for (i, (time, path)) in all.iter().enumerate() {
        // The last one always stays. It is the present state, however long nothing has changed.
        let Some((next, _)) = all.get(i + 1) else { break };
        // What counts is until when it was the present state.
        let age = now - next;
        if age > DAILY || age > ALL && day(*time) == day(*next) {
            out.push(path);
        }
    }
    out
}

/// What one round has done.
#[derive(Debug)]
pub struct Saved {
    #[cfg_attr(not(test), expect(dead_code))]
    /// The new point, unless nothing has changed since the last one.
    pub point: Option<PathBuf>,
    /// Bytes that were written for it.
    #[cfg_attr(not(test), expect(dead_code))]
    pub bytes: u64,
    /// Damage that was found in older points.
    pub problem: Option<String>,
}

/// Where the points of a project go.
pub struct Target {
    project: PathBuf,
    /// The folder of all backups.
    into: PathBuf,
    /// It is meant to be on another computer.
    is_far: bool,
    /// The folder of the first backup, which is on this computer.
    first: Option<PathBuf>,
    /// The last point, as far as it is known to be complete.
    last: Option<(PathBuf, Point)>,
    /// The time of the newest point that this target has seen or made. Nobody else may add one.
    newest: Option<i64>,
    /// The day on which the points were last compared with the pieces, and pieces that nobody needs swept away.
    swept: i64,
    /// See `Pieces::bad`.
    bad: HashSet<Sum>,
}

impl Target {
    pub fn new(project: &Path, into: &Path) -> Target {
        Target { project: project.into(), into: into.into(), is_far: false, first: None, last: None, newest: None, swept: 0, bad: HashSet::new() }
    }

    /// One on another computer, besides the `first` one.
    pub fn far(project: &Path, into: &Path, first: Option<&Path>) -> Target {
        Target { is_far: true, first: first.map(Path::to_path_buf), ..Target::new(project, into) }
    }

    /// A folder on another computer that is not mounted looks like an empty one on this disk.
    fn reach(&self) -> Result<(), String> {
        if !self.is_far {
            return fs::create_dir_all(&self.into).map_err(|e| failed(&self.into, &e));
        }
        if !self.into.is_dir() {
            return Err(failed(&self.into, &"ist nicht erreichbar. Ist der andere Rechner an und der Ordner eingehängt?"));
        }
        let far = disk(&self.into)?;
        // Where a folder that waits for its mount can lie.
        let here = ["/", "/var", "/home", "/tmp"].iter().map(Path::new).chain(self.first.as_deref());
        if far == disk(&self.project)? || here.into_iter().any(|p| disk(p).is_ok_and(|d| d == far)) {
            return Err(failed(&self.into, &"liegt auf einer Platte dieses Rechners. Ist der Ordner des anderen Rechners eingehängt?"));
        }
        Ok(())
    }

    /// The folder of this project among others that may have the same name.
    fn series(&self) -> Result<PathBuf, String> {
        let (name, origin) = (name(&self.project)?, origin(&self.project)?);
        let mut number = 1;
        loop {
            let dir = self.into.join(if number == 1 { format!("{name}-laufend") } else { format!("{name}-laufend-{number}") });
            match fs::read_to_string(dir.join(MARK)) {
                Ok(t) if t.lines().any(|l| l == origin) => return Ok(dir),
                Ok(_) => number += 1,
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    for d in [dir.clone(), dir.join(PIECES), dir.join(POINTS)] {
                        create_private_dir(&d).or_else(|e| if d.is_dir() { Ok(()) } else { Err(e) }).map_err(|e| failed(&d, &e))?;
                    }
                    let text = format!("Laufende Sicherung von {name}\n{origin}\nStände zeigen: jssdb app staende DIESER_ORDNER\n\
                                        Zurückholen: jssdb app wiederherstellen DIESER_ORDNER NEUER_ORDNER --zeitpunkt \"2027-01-31 10:15\"\n");
                    crate::users::write_private(&dir, MARK, &text)?;
                    return Ok(dir);
                }
                Err(e) => return Err(failed(&dir, &e)),
            }
        }
    }

    /// Save the project as it is now. `snapshot` gets the files of the database; it is told which are saved already.
    pub fn save(&mut self, snapshot: &mut Look) -> Result<Saved, String> {
        self.reach()?;
        let project = self.project.canonicalize().map_err(|e| failed(&self.project, &e))?;
        outside(&project, &self.into)?;
        let series = self.series()?;
        let _lock = lock(&series)?;
        // A project of the same name and path on another computer. Their points would take turns, and whoever restores the
        // last one could get the wrong project. The one that came later goes on: after moving, it is the one in use.
        if self.newest.is_some() && points(&series)?.last().map(|(time, _)| *time) > self.newest {
            return Err(failed(&series, &"wird auch von einem anderen Rechner benutzt. Läuft dort noch eine Kopie des Projekts? Sonst nimm \
                                         für jeden Server einen eigenen Ordner und starte neu"));
        }
        crate::person::copy_list(&project, &series)?;
        let mut pieces = Pieces::of(&series);
        pieces.bad = std::mem::take(&mut self.bad);
        let saved = self.round(&project, &series, &mut pieces, snapshot);
        self.bad = pieces.bad;
        saved
    }

    fn round(&mut self, project: &Path, series: &Path, pieces: &mut Pieces, snapshot: &mut Look) -> Result<Saved, String> {
        for sum in std::mem::take(&mut pieces.bad) {
            match pieces.get(&sum) {
                Ok(_) => {}
                Err(Lost::Perhaps(_)) => drop(pieces.bad.insert(sum)),
                Err(Lost::Surely(_)) => (self.last, self.swept) = (None, 0),
            }
        }
        let mut problems = Vec::new();
        // None of this may keep the present state from being saved.
        let checked = self.tidy(series, pieces);
        let broken = *checked.as_ref().unwrap_or(&0);
        if !pieces.bad.is_empty() {
            self.last = None;
        }
        self.find_last(series, pieces, &mut problems)?;
        let done = self.make(project, series, pieces, snapshot);
        if done.is_err() {
            pieces.fresh.iter().for_each(|(new, _)| drop(fs::remove_file(new)));
        }
        let point = done?;
        checked?;
        if broken > 0 {
            self.give_up(series, pieces)?;
            problems.push(format!("bei {broken} Ständen fehlten Teile"));
        }
        let damaged = pieces.look_after(now() / ROUND)?;
        if damaged > 0 {
            // What of it the project still has is stored anew next time, and the points are compared with that.
            (self.last, self.swept) = (None, 0);
            problems.push(format!("{damaged} Teile waren beschädigt"));
        }
        if !pieces.bad.is_empty() {
            problems.push(format!("{} Teile lassen sich nicht lesen", pieces.bad.len()));
        }
        let problem = (!problems.is_empty()).then(|| failed(series, &&*format!(
            "{}. Was das Projekt noch hat, wird neu gesichert, aber einzelne ältere Stände lassen sich vielleicht nicht mehr zurückholen. Prüfe die Platte dort",
            problems.join(" und "))));
        Ok(Saved { point, bytes: pieces.written, problem })
    }

    /// Find the last point, of which the next one takes what has not changed.
    fn find_last(&mut self, series: &Path, pieces: &mut Pieces, problems: &mut Vec<String>) -> Result<(), String> {
        let mut all = points(series)?;
        if self.last.as_ref().is_some_and(|(path, _)| all.last().is_some_and(|(_, p)| p == path)) {
            return Ok(());
        }
        self.last = None;
        while let Some((_, path)) = all.pop() {
            match Point::read(&path) {
                Ok(mut point) => {
                    for i in &mut point.items {
                        if !pieces.is_whole(&i.content) {
                            // Differs from every other, so that the file is read and a new point is made.
                            (i.key, i.content) = (String::new(), Content::Pieces(vec![]));
                            i.size = u64::MAX;
                        }
                    }
                    self.last = Some((path, point));
                    return Ok(());
                }
                Err(Unreadable::Other(e)) => return Err(e),
                Err(Unreadable::Damaged) => {
                    set_aside(&path)?;
                    problems.push(format!("der Stand vom {} ist beschädigt", show_time(time_of(&path).unwrap_or(0))));
                }
            }
        }
        Ok(())
    }

    fn make(&mut self, project: &Path, series: &Path, pieces: &mut Pieces, snapshot: &mut Look) -> Result<Option<PathBuf>, String> {
        let old = self.last.as_ref().map(|(_, p)| &p.items[..]).unwrap_or_default();
        let mut known: Known = old.iter().filter(|i| !i.key.is_empty()).map(|i| (i.key.clone(), (i.size, i.content.clone()))).collect();
        let (time, mut items) = database(&mut known, pieces, snapshot).map_err(|e| failed(project, &&*e))?;
        // A model whose files are being exchanged must not be saved half old and half new.
        let (folders, more) = (0..5).find_map(|_| project_files(project, &known, pieces).transpose()).unwrap_or_else(|| Err(failed(
            project, &"die Dateien des Modells ändern sich gerade ständig")))?;
        items.extend(more);
        items.sort_by(|a, b| a.path.cmp(&b.path));
        let content = |p: &Point| (p.folders.clone(), p.items.iter().map(|i| (i.path.clone(), i.size, i.content.clone())).collect::<Vec<_>>());
        let point = Point { time, folders, items };
        if let Some((_, last)) = self.last.as_mut().filter(|(_, p)| content(p) == content(&point)) {
            // A file with a new time and the old content need not be read again next time.
            *last = point;
            self.newest = self.last.as_ref().and_then(|(p, _)| time_of(p));
            return Ok(None);
        }
        pieces.settle()?;
        let (mut time, folder) = (time, series.join(POINTS));
        let path = loop {
            let stamp = Timestamp::from_microsecond(time).map_err(|e| e.to_string())?.to_zoned_datetime(TimeZone::UTC);
            let path = folder.join(format!("{}{END}", stamp.strftime("%Y-%m-%d-%H%M%S")));
            // The clock may have been set back. The newest must be the last one by name, too.
            let last = self.last.as_ref().and_then(|(p, _)| time_of(p));
            if !path.exists() && last.is_none_or(|l| time_of(&path) > Some(l)) {
                break path;
            }
            time = last.unwrap_or(time).max(time) + 1_000_000;
        };
        let new = PathBuf::from(format!("{}{NEW}", path.display()));
        let write = |mut f: File| f.write_all(point.write().as_bytes()).and_then(|()| f.sync_all());
        // Before it has its name: a network drive can report a failure although it was given.
        self.newest = time_of(&path);
        create_private(&new).and_then(write).and_then(|()| patiently(|| fs::rename(&new, &path))).map_err(|e| failed(&new, &e))?;
        sync_folder(&folder);
        self.last = Some((path.clone(), point));
        Ok(Some(path))
    }

    /// Forget old points, and once a day compare the others with the pieces and delete those that only old ones had.
    /// Says how many points cannot be restored. Then nothing is deleted before `give_up`.
    fn tidy(&mut self, series: &Path, pieces: &mut Pieces) -> Result<usize, String> {
        for path in superfluous(&points(series)?, now()).into_iter().take(FORGET) {
            fs::remove_file(path).map_err(|e| failed(path, &e))?;
        }
        if let Some(time) = crate::person::over(&self.project) {
            // Points that cannot be restored still hold what somebody had, whose time in backups is over.
            for e in fs::read_dir(series.join(POINTS)).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().ends_with(BROKEN)) {
                if e.to_str().and_then(|n| time_of(Path::new(n.strip_suffix(BROKEN)?))).is_some_and(|made| made <= time) {
                    fs::remove_file(&e).map_err(|f| failed(&e, &f))?;
                }
            }
        }
        if self.swept == now() / DAY {
            return Ok(0);
        }
        let needs = pieces.examine(series)?;
        if needs.broken.is_empty() {
            self.sweep(pieces, &needs)?;
        } else {
            // So that the next point looks for what is missing.
            self.last = None;
        }
        Ok(needs.broken.len())
    }

    /// Set the points aside that cannot be restored, although the present state was saved again since.
    fn give_up(&mut self, series: &Path, pieces: &mut Pieces) -> Result<(), String> {
        let needs = pieces.examine(series)?;
        needs.broken.iter().try_for_each(|path| set_aside(path))?;
        self.sweep(pieces, &needs)
    }

    fn sweep(&mut self, pieces: &Pieces, needs: &Needs) -> Result<(), String> {
        if !needs.is_partial {
            pieces.sweep(&needs.pieces)?;
            self.swept = now() / DAY;
        }
        Ok(())
    }
}

/// Keep a point that cannot be restored under another name, so that nobody relies on it.
fn set_aside(path: &Path) -> Result<(), String> {
    fs::rename(path, format!("{}{BROKEN}", path.display())).map_err(|e| failed(path, &e))
}

/// Save the database: the time of the state, and its files.
fn database(known: &mut Known, pieces: &mut Pieces, snapshot: &mut Look) -> Result<(i64, Vec<Item>), String> {
    // A file may be gone before it was opened. What was saved until then is known the next time.
    'again: for _ in 0..20 {
        let time = now();
        let s = snapshot(&|print| known.contains_key(print))?;
        let mut items = Vec::new();
        for part in s.parts() {
            let key = part.print.clone().unwrap_or_default();
            let (size, content) = match known.get(&key) {
                Some(k) => k.clone(),
                None => {
                    let mut was_there = true;
                    let mut own = None;
                    let stored = pieces.store(|out| {
                        let done = s.read(part, &mut |bytes| {
                            out(bytes).map_err(|e| {
                                own = Some(e);
                                jssdb_persist::Error::Failed
                            })
                        });
                        done.map(|found| was_there = found).map_err(|e| own.take().unwrap_or_else(|| failed_store(e)))
                    })?;
                    if !was_there {
                        continue 'again;
                    }
                    if !key.is_empty() {
                        known.insert(key.clone(), stored.clone());
                    }
                    stored
                }
            };
            items.push(Item { path: format!("{DATABASE}/{}", part.name), size, key, content });
        }
        return Ok((time, items));
    }
    Err("die Tabellen ändern sich schneller, als sie sich sichern lassen".into())
}

/// Save everything but the database: the folders and the files. `None` if somebody changed the model meanwhile.
#[allow(clippy::type_complexity)]
fn project_files(project: &Path, known: &Known, pieces: &mut Pieces) -> Result<Option<(Vec<String>, Vec<Item>)>, String> {
    let (mut folders, mut items, mut model) = (Vec::new(), Vec::new(), Vec::new());
    files(project, "", &left_out(project), &mut |path, file| {
        let Some(file) = file else {
            folders.push(path);
            return Ok(());
        };
        let before = match fs::metadata(&file) {
            // Files come and go while the project is in use.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            m => m.map_err(|e| failed(&file, &e))?,
        };
        let key = format!("{path} {}", stamp(&before));
        let (size, content) = match known.get(&key) {
            Some(k) => k.clone(),
            None => match File::open(&file) {
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                f => {
                    let mut f = f.map_err(|e| failed(&file, &e))?;
                    pieces.store(|out| read_all(&mut f, out).map_err(|e| e.unwrap_or_else(|e| failed(&file, &e))))?
                }
            },
        };
        // Changed while it was read, or perhaps right afterwards without a new time? Then look again next time.
        let is_same = !is_recent(&before) && fs::metadata(&file).is_ok_and(|m| stamp(&m) == stamp(&before));
        if path.ends_with(".yaml") || path.ends_with(".sql") {
            model.push((file, stamp(&before)));
        }
        items.push(Item { path, size, key: if is_same { key } else { String::new() }, content });
        Ok(())
    })?;
    folders.sort();
    if model.iter().any(|(file, before)| fs::metadata(file).map_or(true, |m| stamp(&m) != *before)) {
        std::thread::sleep(std::time::Duration::from_millis(500));
        return Ok(None);
    }
    Ok(Some((folders, items)))
}

/// Whether a file was changed just now, so that another change might get the same time.
fn is_recent(m: &fs::Metadata) -> bool {
    !m.modified().is_ok_and(|t| t.elapsed().is_ok_and(|e| e.as_secs() >= 3))
}

/// Changes with the content of a file.
fn stamp(m: &fs::Metadata) -> String {
    let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |t| t.as_nanos());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Nobody can set this one, as tools that copy files do with the other.
        format!("{} {modified} {}.{}", m.len(), m.ctime(), m.ctime_nsec())
    }
    #[cfg(not(unix))]
    format!("{} {modified}", m.len())
}

/// The error is that of `out`, or else of the file.
fn read_all(from: &mut dyn Read, out: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), Result<String, io::Error>> {
    let mut buffer = vec![0; 1 << 20];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => out(&buffer[..n]).map_err(Ok)?,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(Err(e)),
        }
    }
}

/// Visit everything in a project: folders without a path, files with one. A file that is replaced while a big folder is
/// listed can be missing in the list, so list it again until there is nothing new. If new ones come all the time, the next
/// point has them.
#[allow(clippy::type_complexity)]
fn files(dir: &Path, prefix: &str, left_out: &[PathBuf], visit: &mut dyn FnMut(String, Option<PathBuf>) -> Result<(), String>) -> Result<(), String> {
    let mut seen = HashSet::new();
    for _ in 0..100 {
        let mut again = false;
        for path in entries(dir)?.unwrap_or_default() {
            if left_out.contains(&path) || seen.contains(&path) {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).map(|n| format!("{prefix}{n}")).filter(|n| stays_inside(n));
            let name = name.ok_or_else(|| failed(&path, &"lässt sich wegen seines Namens nicht sichern. Benenne die Datei um"))?;
            let kind = match fs::metadata(&path) {
                Err(e) if e.kind() == ErrorKind::NotFound && fs::symlink_metadata(&path).is_err() => {
                    again = true;
                    continue;
                }
                m => m.map_err(|e| failed(&path, &e))?,
            };
            if kind.is_dir() {
                if fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
                    return Err(failed(&path, &"Verknüpfungen auf Ordner werden nicht gesichert. Lege den Ordner selbst in das Projekt"));
                }
                visit(name.clone(), None)?;
                files(&path, &format!("{name}/"), left_out, visit)?;
            } else {
                visit(name, Some(path.clone()))?;
            }
            seen.insert(path);
            again = true;
        }
        if !again {
            break;
        }
    }
    Ok(())
}

fn lock(series: &Path) -> Result<File, String> {
    let path = series.join(LOCK);
    // Windows refuses locks on a file that is open only for appending.
    let file = File::options().create(true).read(true).write(true).truncate(false).open(&path).map_err(|e| failed(&path, &e))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Err(failed(series, &"ein anderes Programm sichert gerade hierher")),
        // Not every network drive knows locks. Saving nothing there would be worse, and `Target::newest` finds others too.
        Err(fs::TryLockError::Error(e)) => {
            static TOLD: std::sync::Once = std::sync::Once::new();
            TOLD.call_once(|| eprintln!("{}. Gesichert wird trotzdem", failed(&path, &&*format!("lässt sich nicht sperren: {e}"))));
        }
    }
    Ok(file)
}

/// Whether a folder has points.
pub fn is_series(dir: &Path) -> bool {
    dir.join(POINTS).is_dir()
}

/// The folder with the points of a project, and when they were made, the oldest first. Reads none of them.
pub fn times(project: &Path, into: &Path) -> Result<(PathBuf, Vec<i64>), String> {
    let series = Target::new(project, into).series()?;
    let all = points(&series)?.into_iter().map(|p| p.0).collect();
    Ok((series, all))
}

/// When the points of a target were made, the oldest first, and how large the project was. Damaged ones have no size.
pub fn list(series: &Path) -> Result<Vec<(i64, Option<u64>)>, String> {
    Ok(points(series)?.into_iter().map(|(time, path)| (time, Point::read(&path).ok().map(|p| p.items.iter().map(|i| i.size).sum()))).collect())
}

/// A time as somebody types it, in the time zone of this computer. Without seconds the whole minute counts.
pub fn moment(text: &str) -> Result<i64, String> {
    let whole = [("%Y-%m-%d %H:%M:%S", 0), ("%d.%m.%Y %H:%M:%S", 0), ("%Y-%m-%d %H:%M", 59), ("%d.%m.%Y %H:%M", 59)];
    let found = whole.iter().find_map(|(form, more)| Some((DateTime::strptime(form, text.trim()).ok()?, more)));
    let (time, more) = found.ok_or(format!("'{text}' ist kein Zeitpunkt wie \"2027-01-31 10:15\""))?;
    let time = time.to_zoned_datetime(TimeZone::system()).map_err(|e| e.to_string())?;
    Ok(time.timestamp().as_microsecond() + (more + 1) * 1_000_000 - 1)
}

/// Write the state that was the present one at `moment`, or the last, to the empty folder `to`. Returns its time.
/// Every piece is compared with its checksum.
pub fn restore(series: &Path, moment: Option<i64>, to: &Path) -> Result<i64, String> {
    let all = points(series)?;
    let Some(first) = all.first() else { return Err(failed(series, &"enthält noch keinen Stand")) };
    let Some((time, path)) = all.iter().rfind(|(t, _)| moment.is_none_or(|m| *t <= m)) else {
        return Err(failed(series, &&*format!("der erste Stand ist vom {}", show_time(first.0))));
    };
    let advice = |e: String| format!("{e}\nDer Stand vom {} lässt sich nicht zurückholen. Nimm mit --zeitpunkt einen anderen, jssdb app staende zeigt alle", show_time(*time));
    let point = Point::read(path).map_err(|e| match e {
        Unreadable::Damaged => advice(failed(path, &"ist beschädigt")),
        Unreadable::Other(e) => e,
    })?;
    let pieces = Pieces::of(series);
    for f in point.folders.iter().map(String::as_str).chain([DATABASE]) {
        fs::create_dir_all(to.join(f)).map_err(|e| failed(to, &e))?;
    }
    for i in &point.items {
        if cfg!(windows) && i.path.contains(['\\', ':']) {
            return Err(failed(Path::new(&i.path), &"kann es unter Windows mit diesem Namen nicht geben. Hole die Sicherung unter Linux zurück"));
        }
        let path = to.join(&i.path);
        let mut file = create_private(&path).map_err(|e| failed(&path, &e))?;
        let mut size = 0;
        for p in pieces.list(&i.content).map_err(|e| advice(e.into()))? {
            let bytes = pieces.get(&p.sum).map_err(|e| advice(e.into()))?;
            file.write_all(&bytes).map_err(|e| failed(&path, &e))?;
            size += bytes.len() as u64;
        }
        if size != i.size {
            return Err(advice(failed(&path, &"ist unvollständig")));
        }
        file.sync_all().map_err(|e| failed(&path, &e))?;
    }
    let dir = to.join(DATABASE);
    let check = Store::check(&dir).map_err(|e| advice(failed(&dir, &e)))?;
    if !check.is_intact() {
        return Err(advice(failed(&dir, &"die Datenbank lässt sich nicht fehlerfrei lesen")));
    }
    Ok(point.time)
}

#[cfg(test)]
mod tests;
