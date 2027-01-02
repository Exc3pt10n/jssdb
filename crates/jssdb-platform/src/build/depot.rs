//! The files of a table: in the project, or in a source in the cloud, from where they are fetched when they are needed.

use super::*;
use crate::cloud::{Cloud, Object};
use crate::stream::Positions;
use crate::users::{create_private, create_private_dir};
use std::collections::VecDeque;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// So many files are fetched at once, as long as they are not larger than this together.
const AT_ONCE: usize = 16;
const BYTES_AT_ONCE: u64 = 256 << 20;

/// What the folders for fetched files are called. Each loading has its own.
const FOLDER: &str = "jssdb-geholt-";

/// A file with its checksums: the one that its rows get, and the one of its content alone.
pub(super) struct Delivered {
    pub file: Found,
    /// Nothing for a file in the cloud that need not be fetched, because it is known.
    at: Option<Local>,
    pub sums: [String; 2],
    /// The checksum that its rows got when it was loaded from the cloud. The model may have been another one then.
    pub before: Option<String>,
    /// It is known to have no rows.
    pub is_empty: bool,
}

/// Where a file is, its size and when it was changed.
struct Local {
    path: PathBuf,
    state: (u64, Option<SystemTime>),
    /// Removes the file in the end if it was fetched.
    _fetched: Option<Fetched>,
}

fn state(path: &Path) -> std::io::Result<(u64, Option<SystemTime>)> {
    std::fs::metadata(path).map(|m| (m.len(), m.modified().ok()))
}

impl Delivered {
    /// A file that was fetched goes now, and is fetched again if somebody reads it. Otherwise all would be on the disk at once.
    pub fn leave(&mut self) {
        self.at.take_if(|a| a._fetched.is_some());
    }

    pub fn path(&self) -> Option<&Path> {
        self.at.as_ref().map(|a| a.path.as_path())
    }

    /// Pass the rows on, and say how many there were and which lines do not fit.
    fn read(&self, t: &Table, room: Room, each: &mut dyn FnMut(Vec<Value>) -> Result<(), String>) -> Result<(usize, csv::Outcome), String> {
        let from = &self.file.name;
        let at = self.at.as_ref().ok_or_else(|| format!("{from}: nicht geholt"))?;
        let mut reading: Option<csv::Reading> = None;
        let mut rows = 0;
        let mut one = |row| {
            rows += 1;
            each(row)
        };
        // A Parquet file is taken as a whole before its rows become ours.
        let room = Room { bytes: room.bytes / 4, ..room };
        source::each_line(&at.path, &t.part, &t.format, room, &mut |line, format| match &mut reading {
            Some(r) => r.line(line, &mut one),
            None => {
                reading = Some(csv::Reading::new(&line, format, t, &self.file.star)?);
                Ok(())
            }
        })
        .map_err(|e| format!("{from}: {e}"))?;
        // The checksum would belong to another content.
        if state(&at.path).ok() != Some(at.state) {
            return Err(format!("{from}: die Datei wurde geändert, während sie gelesen wurde"));
        }
        let reading = reading.ok_or_else(|| format!("{from}: die Datei ist leer"))?;
        Ok((rows, reading.finish().map_err(|e| format!("{from}: {e}"))?))
    }
}

/// A file in the project.
pub(super) fn deliver(p: &Project, t: &Table, file: Found) -> Result<Delivered, String> {
    let path = p.place_of(&file);
    let wrong = |e: std::io::Error| format!("{}: nicht lesbar: {e}", file.name);
    let state = state(&path).map_err(wrong)?;
    let content = match source::kind(&file.name) {
        // Excel writes other bytes each time it saves. What counts is the content of the sheet.
        source::Kind::Excel => known_checksum(&path, way(t), || sheets_checksum(&path, &file.name, &t.part, &t.format)),
        _ => known_checksum(&path, String::new(), || file_checksum(&path).map_err(wrong)),
    }?;
    Ok(Delivered { sums: sums(t, content, &file.star), file, at: Some(Local { path, state, _fetched: None }), before: None, is_empty: false })
}

/// What the checksum of a workbook depends on besides its content.
fn way(t: &Table) -> String {
    format!("{:?}", (&t.part, &t.format))
}

fn sums(t: &Table, content: String, star: &str) -> [String; 2] {
    // Under another name the same content means something else.
    let named = t.fields.iter().any(|f| f.from_name);
    // Only what a column takes from it. Otherwise a copy beside it in the same folder would count again.
    let used: Vec<&str> = star.split('/').enumerate().filter(|(i, _)| t.fields.iter().any(|f| f.from_name && f.star == *i)).map(|s| s.1).collect();
    [if named { named_sum(&content, &used.join("/")) } else { content.clone() }, content]
}

/// A file that was fetched. It is gone with this.
struct Fetched {
    path: PathBuf,
    content: String,
}

impl Drop for Fetched {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A folder for fetched files. It is gone with this.
struct Folder(PathBuf);

impl Folder {
    /// In the folder of the database, or that of the system for such files if that does not work.
    fn new(dir: Option<&Path>) -> Result<Folder, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // In a container the program has the same process number each time.
        static OWN: OnceLock<String> = OnceLock::new();
        let random = crate::users::random::<8>()?;
        let own = OWN.get_or_init(|| format!("{FOLDER}{:016x}-", u64::from_le_bytes(random)));
        if let Some(dir) = dir {
            // Nobody else has the database, so these are from a program that was killed.
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(FOLDER) && !name.starts_with(own.as_str()) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        let name = format!("{own}{}", NEXT.fetch_add(1, Ordering::Relaxed));
        let create = |dir: &Path| create_private_dir(&dir.join(&name)).map(|()| Folder(dir.join(&name)));
        match dir.map(create) {
            Some(Ok(f)) => Ok(f),
            _ => create(&std::env::temp_dir()).map_err(|e| format!("kein Platz für geholte Dateien: {e}")),
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What is remembered of a file in the cloud, so that it is fetched only once.
#[derive(Clone)]
struct Seen {
    tag: String,
    size: u64,
    /// See the function `way`; empty for others than workbooks.
    way: String,
    content: String,
    /// The checksum that its rows have.
    named: String,
    is_empty: bool,
}

impl Seen {
    fn read(text: &str) -> Option<Seen> {
        let (tag, size, way, content, named, is_empty) = serde_json::from_str(text).ok()?;
        Some(Seen { tag, size, way, content, named, is_empty })
    }
    fn write(&self) -> String {
        serde_json::json!([self.tag, self.size, self.way, self.content, self.named, self.is_empty]).to_string()
    }
}

/// What to remember of the files of a table: where they are, and about each of them.
pub(super) type Memory = (String, Positions);

pub(super) struct Away<'a> {
    cloud: &'a Cloud,
    source: &'a str,
    objects: HashMap<String, Object>,
    before: Positions,
    now: BTreeMap<String, Seen>,
    dir: Option<PathBuf>,
    folder: Option<Folder>,
    /// Files that will be needed, in this order.
    soon: VecDeque<String>,
    ready: HashMap<String, Result<Fetched, String>>,
    files: usize,
}

pub(super) enum Depot<'a> {
    Project(&'a Project),
    Cloud(Box<Away<'a>>),
}

impl<'a> Depot<'a> {
    pub fn of(p: &'a Project, name: &str, t: &'a Table, links: &'a mut Links, memory: Option<&Memory>, room: Room) -> Result<Depot<'a>, String> {
        let Some(o) = &t.origin else { return Ok(Depot::Project(p)) };
        Ok(Depot::Cloud(Box::new(Away {
            cloud: links.cloud(&o.source).map_err(|e| format!("tabellen/{name}.yaml: {e}"))?,
            source: &o.source,
            objects: HashMap::new(),
            // Of another pattern too: what a file was loaded as stays true.
            before: memory.map(|m| m.1.clone()).unwrap_or_default(),
            now: BTreeMap::new(),
            dir: room.dir.map(Path::to_path_buf),
            folder: None,
            soon: VecDeque::new(),
            ready: HashMap::new(),
            files: 0,
        })))
    }

    /// The files of a table, by name, and what somebody should know about others.
    pub fn files(&mut self, t: &Table) -> Result<(Vec<Found>, Vec<String>), String> {
        let a = match self {
            Depot::Project(p) => return Ok((p.deliveries(&t.file)?, Vec::new())),
            Depot::Cloud(a) => a,
        };
        let (mut all, strange) = a.cloud.find(&t.file).map_err(|e| format!("Quelle '{}', {}: {e}", a.source, t.file))?;
        let mut warnings = Vec::new();
        if strange > 0 {
            warnings.push(format!("{}: {strange} Dateien fehlen, weil in ihren Namen Steuerzeichen stehen. Benenne sie um", t.file));
        }
        if !t.whole && all.len() > 1 {
            let empty: Vec<_> = all.iter().filter(|o| o.size == 0).map(|o| o.name.clone()).collect();
            if !empty.is_empty() {
                warnings.push(format!("ohne Inhalt und ausgelassen: {}", listed(&empty)));
                all.retain(|o| o.size > 0);
            }
        }
        a.soon = all.iter().filter(|o| a.seen(t, o).is_none()).map(|o| o.name.clone()).collect();
        let found = all.iter().map(|o| Found { name: o.name.clone(), star: o.star.clone() }).collect();
        a.objects = all.into_iter().map(|o| (o.name.clone(), o)).collect();
        Ok((found, warnings))
    }

    /// The checksums of a file. One in the cloud is fetched for them unless it is known.
    pub fn deliver(&mut self, t: &Table, file: Found) -> Result<Delivered, String> {
        let a = match self {
            Depot::Project(p) => return deliver(p, t, file),
            Depot::Cloud(a) => a,
        };
        let o = a.objects.get(&file.name).ok_or_else(|| format!("{}: die Datei gibt es nicht", file.name))?;
        let mut d = match a.seen(t, o) {
            Some(s) => Delivered { sums: sums(t, s.content, &file.star), file, at: None, before: Some(s.named), is_empty: s.is_empty },
            None => Delivered { sums: Default::default(), file, at: None, before: None, is_empty: false },
        };
        if d.before.is_none() {
            a.fetch(t, &mut d)?;
        }
        // If the model has changed, what is there is read anew and gets this checksum.
        a.remember(t, &d);
        Ok(d)
    }

    /// The files that `read` will be asked for.
    pub fn will_read(&mut self, names: impl Iterator<Item = String>) {
        if let Depot::Cloud(a) = self {
            a.soon = names.collect();
        }
    }

    /// See `Delivered::read`. Afterwards a file that was fetched is gone.
    pub fn read(&mut self, t: &Table, d: &mut Delivered, room: Room, each: &mut dyn FnMut(Vec<Value>) -> Result<(), String>) -> Result<(usize, csv::Outcome), String> {
        if let (Depot::Cloud(a), None) = (&mut *self, &d.at) {
            a.fetch(t, d)?;
        }
        let (rows, said) = d.read(t, room, each)?;
        if let Depot::Cloud(a) = self {
            d.is_empty = rows == 0 && said.bad.is_empty();
            a.remember(t, d);
            d.at = None;
        }
        Ok((rows, said))
    }

    /// What to remember until the next run.
    pub fn memory(self, t: &Table) -> Option<Memory> {
        let Depot::Cloud(a) = self else { return None };
        Some((format!("{}/{}", a.source, t.file), a.now.iter().map(|(n, s)| (n.clone(), s.write())).collect()))
    }
}

impl Away<'_> {
    /// What is known about a file that has not changed since.
    fn seen(&self, t: &Table, o: &Object) -> Option<Seen> {
        let way = if source::kind(&o.name) == source::Kind::Excel { way(t) } else { String::new() };
        // Without a tag nobody can tell.
        Seen::read(self.before.get(&o.name)?).filter(|s| !o.tag.is_empty() && s.tag == o.tag && s.size == o.size && s.way == way)
    }

    fn remember(&mut self, t: &Table, d: &Delivered) {
        let Some(o) = self.objects.get(&d.file.name) else { return };
        let way = if source::kind(&o.name) == source::Kind::Excel { way(t) } else { String::new() };
        self.now.insert(o.name.clone(), Seen { tag: o.tag.clone(), size: o.size, way, content: d.sums[1].clone(), named: d.sums[0].clone(), is_empty: d.is_empty });
    }

    /// Bring a file here, and with it some of those that are needed next.
    fn fetch(&mut self, t: &Table, d: &mut Delivered) -> Result<(), String> {
        let name = d.file.name.clone();
        if !self.ready.contains_key(&name) {
            self.fetch_some(&name)?;
        }
        let f = self.ready.remove(&name).unwrap_or_else(|| Err("nicht geholt".into())).map_err(|e| format!("{name}: {e}"))?;
        let content = match source::kind(&name) {
            source::Kind::Excel => sheets_checksum(&f.path, &name, &t.part, &t.format)?,
            _ => f.content.clone(),
        };
        d.sums = sums(t, content, &d.file.star);
        d.at = Some(Local { path: f.path.clone(), state: state(&f.path).map_err(|e| format!("{name}: nicht lesbar: {e}"))?, _fetched: Some(f) });
        Ok(())
    }

    fn fetch_some(&mut self, name: &str) -> Result<(), String> {
        if let Some(at) = self.soon.iter().position(|n| n == name) {
            self.soon.drain(..=at);
        }
        let mut names = vec![name.to_string()];
        let mut bytes = self.objects.get(name).map_or(0, |o| o.size);
        while let Some(o) = self.soon.front().and_then(|n| self.objects.get(n)).filter(|o| names.len() < AT_ONCE && bytes + o.size <= BYTES_AT_ONCE) {
            (names, bytes) = (names.into_iter().chain(self.soon.pop_front()).collect(), bytes + o.size);
        }
        if self.folder.is_none() {
            self.folder = Some(Folder::new(self.dir.as_deref())?);
        }
        let Some(Folder(folder)) = &self.folder else { return Ok(()) };
        let wanted: Vec<(&Object, PathBuf)> = names.iter().filter_map(|n| self.objects.get(n)).enumerate().map(|(i, o)| {
            // Only the ending of a name from outside, and only a known one, becomes part of a path.
            let end = match source::kind(&o.name) {
                source::Kind::Csv => "csv".into(),
                _ => o.name.rsplit('.').next().unwrap_or("").to_ascii_lowercase(),
            };
            (o, folder.join(format!("{}.{end}", self.files + i)))
        }).collect();
        self.files += wanted.len();
        let cloud = self.cloud;
        let one = |(o, path): &(&Object, PathBuf)| {
            let mut f = Fetched { path: path.clone(), content: String::new() };
            f.content = cloud.fetch(o, || create_private(path))?;
            Ok(f)
        };
        let done: Vec<Result<Fetched, String>> = std::thread::scope(|s| {
            let all: Vec<_> = wanted.iter().map(|w| s.spawn(|| one(w))).collect();
            all.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("das Holen ist abgestürzt".into()))).collect()
        });
        self.ready.extend(names.into_iter().zip(done));
        Ok(())
    }
}

/// Some names, and how many more there are.
pub(super) fn listed(names: &[String]) -> String {
    const SHOWN: usize = 20;
    let more = names.len().saturating_sub(SHOWN);
    names[..names.len() - more].join(", ") + &if more > 0 { format!(" und {more} weitere") } else { String::new() }
}
