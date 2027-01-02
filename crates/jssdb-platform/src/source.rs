//! Reads deliveries of all kinds as lines of texts, which `csv` then turns into values.

use crate::model::Project;
use crate::csv::{CELLS, Decoder, EITHER, Format, Note, Record, Splitter, decode, is_latin, is_wide, plain_number, records};
use calamine::{Data, Reader, Sheets};
use jssdb_types::Value;
use jssdb_storage::{Room, Table};
use std::cell::OnceCell;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Cursor, ErrorKind, Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Csv,
    Excel,
    Parquet,
}

/// Told by the name of the file. Everything unknown is taken for CSV.
pub fn kind(file: &str) -> Kind {
    match file.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase()).as_str() {
        "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => Kind::Excel,
        "parquet" => Kind::Parquet,
        _ => Kind::Csv,
    }
}

/// A file that `datei` names.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    /// Relative to the project.
    pub name: String,
    /// What the `*` stands for.
    pub star: String,
}

/// What the `*` in the last part of a pattern stands for, if the path fits it. It stands for any text, and
/// capitals make no difference, because a file that is overlooked would only be missed later.
pub fn fits<'a>(pattern: &str, path: &'a str) -> Option<&'a str> {
    fn split(p: &str) -> (&str, &str) {
        p.rsplit_once('/').unwrap_or(("", p))
    }
    let ((folder, last), (there, name)) = (split(pattern), split(path));
    let (start, end) = last.split_once('*')?;
    // Excel puts a file with ~$ beside each one that somebody has open.
    if folder != there || name.starts_with("~$") || name.starts_with('.') {
        return None;
    }
    let rest = name.get(..start.len()).filter(|n| n.eq_ignore_ascii_case(start)).map(|_| &name[start.len()..])?;
    let at = rest.len().checked_sub(end.len())?;
    rest.get(at..).filter(|n| n.eq_ignore_ascii_case(end)).map(|_| &rest[..at])
}

/// The files that a path stands for, by name, see [`fits`]. Empty if there are none.
pub fn find(root: &Path, file: &str) -> Result<Vec<Found>, String> {
    if !file.contains('*') {
        let there = root.join(file).exists();
        return Ok(there.then(|| Found { name: file.into(), star: String::new() }).into_iter().collect());
    }
    let folder = file.rsplit_once('/').map_or("", |f| f.0);
    let dir = root.join(folder);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let wrong = |e: std::io::Error| format!("{folder}: nicht lesbar: {e}");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).map_err(wrong)? {
        let entry = entry.map_err(wrong)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let name = if folder.is_empty() { name } else { format!("{folder}/{name}") };
        if let Some(star) = fits(file, &name).filter(|_| entry.path().is_file()) {
            out.push(Found { star: star.into(), name });
        }
    }
    out.sort_by_cached_key(|f| (f.name.to_ascii_lowercase(), f.name.clone()));
    Ok(out)
}

impl Project {
    /// The files that a path stands for, also those that are only on their way there.
    pub fn deliveries(&self, file: &str) -> Result<Vec<Found>, String> {
        let mut all = find(&self.root, file)?;
        for name in self.brought.keys() {
            let star = if name == file { Some("") } else { fits(file, name) };
            if let Some(star) = star.filter(|_| !all.iter().any(|f| f.name == *name)) {
                all.push(Found { name: name.clone(), star: star.into() });
            }
        }
        all.sort_by_cached_key(|f| (f.name.to_ascii_lowercase(), f.name.clone()));
        Ok(all)
    }

    /// Where a file is that `deliveries` has found.
    pub fn place_of(&self, f: &Found) -> PathBuf {
        self.brought.get(&f.name).cloned().unwrap_or_else(|| self.root.join(&f.name))
    }
}

/// Which part of a file to read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Part {
    /// The sheet of a workbook, or the first one.
    pub sheet: Option<String>,
    /// The line with the headings. 0: the first one that is not empty.
    pub header: usize,
    /// More sheets with the same columns. Their rows come behind those of the first one.
    pub more: Vec<String>,
    /// Whether a last column called [`SHEET`] says from which sheet a row is.
    pub told: bool,
}

/// The heading of the column that is not in the file.
pub const SHEET: &str = "(Name des Blatts)";

impl Part {
    /// For checksums. Without more sheets it is as it always was, or all workbooks would be loaded again.
    pub fn print(&self) -> String {
        let old = format!("Part {{ sheet: {:?}, header: {:?} }}", self.sheet, self.header);
        if self.more.is_empty() && !self.told { old } else { format!("{old} {:?} {}", self.more, self.told) }
    }

    /// How it may have been before sheets were added to it, without itself.
    pub fn before(&self) -> Vec<Part> {
        let some = |n: usize, told: bool| Part { more: self.more[..n].to_vec(), told, ..self.clone() };
        let named = (0..self.more.len()).rev().map(|n| some(n, true));
        let mut out: Vec<Part> = named.chain((self.told).then(|| some(0, false))).collect();
        // Without a name it was the first one.
        out.extend(out.clone().into_iter().filter(|p| !p.told).map(|p| Part { sheet: None, ..p }));
        out
    }

    /// The sheets that are read, where `None` is the first one.
    pub fn sheets(&self) -> impl Iterator<Item = Option<&str>> {
        std::iter::once(self.sheet.as_deref()).chain(self.more.iter().map(|s| Some(s.as_str())))
    }
}

/// All lines from the headings on. Only a CSV file is written in `format`; for others the
/// second result says how their values are written here.
pub fn lines(file: &str, bytes: &[u8], part: &Part, format: &Format) -> Result<(Vec<Record>, Format), String> {
    let (lines, format) = match kind(file) {
        Kind::Csv => (records(&decode(bytes, format.latin)?, format.separator)?, *format),
        Kind::Excel => return Ok((together(part, &mut Book::open(bytes)?)?, CELLS)),
        Kind::Parquet => (parquet(bytes)?, Format::default()),
    };
    Ok((from_head(lines, part)?, format))
}

fn from_head(mut lines: Vec<Record>, part: &Part) -> Result<Vec<Record>, String> {
    lines.retain(|r| r.line >= part.header);
    if part.header > 0 && lines.first().is_none_or(|r| r.line != part.header) {
        return Err(format!("die Zeile {} mit den Überschriften ist leer oder fehlt", part.header));
    }
    Ok(lines)
}

/// The rows of all sheets of `part` in the order of the columns of the first one, which alone keeps its headings.
fn together(part: &Part, book: &mut Book) -> Result<Vec<Record>, String> {
    let names = book.names();
    let mut out: Vec<Record> = Vec::new();
    for (n, sheet) in part.sheets().enumerate() {
        let name = match sheet {
            None => names.first().ok_or("die Excel-Datei hat kein Blatt")?,
            Some(s) => names.iter().find(|n| *n == s).ok_or_else(|| format!("das Blatt '{s}' gibt es nicht. Vorhanden sind: {}", names.join(", ")))?,
        };
        let mut lines = from_head(book.sheet(name)?, part).map_err(|e| if n > 0 { format!("Blatt '{name}': {e}") } else { e })?;
        if n > 0 && let Some(head) = out.first() {
            let Some(own) = lines.first() else { continue };
            let place = |h: &String| match own.values.iter().position(|o| o.trim() == h.trim()) {
                _ if h.trim().is_empty() => Ok(None),
                None => Err(format!("dem Blatt '{name}' fehlt die Spalte \"{}\", die das Blatt '{}' hat. Zusammen gelesen werden nur Blätter mit denselben Überschriften", h.trim(), part.sheet.as_ref().unwrap_or(&names[0]))),
                at => Ok(at),
            };
            let places = head.values[..head.values.len() - usize::from(part.told)].iter().map(place).collect::<Result<Vec<_>, _>>()?;
            lines.remove(0);
            if !places.iter().enumerate().all(|(i, p)| *p == Some(i)) || lines.first().is_some_and(|r| r.values.len() != places.len()) {
                for r in &mut lines {
                    let notes = std::mem::take(&mut r.notes).into_iter();
                    r.notes = notes.flat_map(|(from, n)| places.iter().enumerate().filter(move |(_, p)| **p == Some(from)).map(move |(to, _)| (to, n))).collect();
                    r.values = places.iter().map(|p| p.and_then(|i| r.values.get(i).cloned()).unwrap_or_default()).collect();
                }
            }
        }
        if part.told {
            lines.iter_mut().for_each(|r| r.values.push(name.clone()));
            if n == 0 && let Some(v) = lines.first_mut().and_then(|r| r.values.last_mut()) {
                *v = SHEET.into();
            }
        }
        if out.is_empty() { out = lines } else { out.append(&mut lines) }
    }
    Ok(out)
}

/// Larger files are only looked at in some places.
const WHOLE: u64 = 32 << 20;
/// So many places, and so much in each.
const PLACES: u64 = 8;
const PLACE_BYTES: u64 = 1 << 20;
const PLACE_ROWS: usize = 5000;

/// What somebody sees who wants to know what a file is like.
pub struct Look {
    /// The name of the file as somebody wrote it, without its ending.
    stem: String,
    bytes: Vec<u8>,
    /// If the file is large, how many of the bytes come from its beginning. The others are lines from later places.
    first: Option<usize>,
    /// Of a large Parquet file the lines themselves.
    records: Option<Vec<Record>>,
    /// The size of the file.
    size: u64,
    /// The sheets of a workbook. Reading them takes long, and a proposal looks at them several times.
    sheets: OnceCell<Result<Vec<Sheet>, String>>,
}

/// The name of a sheet and its rows, as [`lines`] delivers them for the whole sheet.
pub type Sheet = (String, Result<Vec<Record>, String>);

impl Look {
    pub fn at(path: &Path) -> Result<Look, String> {
        Look::within(path, WHOLE)
    }

    fn within(path: &Path, whole: u64) -> Result<Look, String> {
        let wrong = |e: std::io::Error| e.to_string();
        let mut file = File::open(path).map_err(wrong)?;
        let size = file.metadata().map_err(wrong)?.len();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut look = Look { stem, bytes: Vec::new(), first: None, records: None, size, sheets: OnceCell::new() };
        match kind(&path.to_string_lossy()) {
            Kind::Csv if size > whole => {
                let step = (size - PLACE_BYTES.min(size)) / (PLACES - 1);
                let mut start = [0; 2];
                file.read_exact(&mut start).map_err(wrong)?;
                // Lines cannot be found in UTF-16 from the middle on.
                for place in (0..PLACES).filter(|_| !is_wide(&start)) {
                    file.seek(SeekFrom::Start(place * step)).map_err(wrong)?;
                    let mut some = Vec::new();
                    file.by_ref().take(PLACE_BYTES).read_to_end(&mut some).map_err(wrong)?;
                    look.bytes.extend_from_slice(whole_lines(&some, place == 0));
                    look.first.get_or_insert(look.bytes.len());
                }
                if look.first.is_some_and(|n| n > 0) {
                    return Ok(look);
                }
                // Not even one line ended.
                (look.bytes, look.first) = (Vec::new(), None);
                file.rewind().map_err(wrong)?;
            }
            Kind::Parquet if size > whole => {
                let room = Room { bytes: whole as usize, dir: None };
                let t = jssdb_parquet::read_parquet_in(file, &Default::default(), room).map_err(|e| e.to_string())?;
                let mut records = Vec::new();
                let step = t.rows() / PLACES as usize;
                let places = (0..PLACES as usize).map(|p| p * step..(p * step + PLACE_ROWS.min(step)).min(t.rows()));
                let places: Vec<_> = if step > PLACE_ROWS { places.collect() } else { std::iter::once(0..t.rows()).collect() };
                look.first = (places.len() > 1).then_some(0);
                each_record_of(&t, &places, &mut |r| {
                    records.push(r);
                    Ok(())
                })?;
                look.records = Some(records);
                return Ok(look);
            }
            _ => {}
        }
        file.read_to_end(&mut look.bytes).map_err(wrong)?;
        Ok(look)
    }

    /// Of a file that has another name somewhere else, without the folder.
    pub fn called(self, name: &str) -> Look {
        let stem = name.rsplit_once('.').map_or(name, |n| n.0).into();
        Look { stem, ..self }
    }

    pub fn stem(&self) -> &str {
        &self.stem
    }

    /// Whether this is everything.
    pub fn is_complete(&self) -> bool {
        self.first.is_none()
    }

    pub fn megabytes(&self) -> u64 {
        self.size >> 20
    }

    /// All that was read of a CSV file, and then only what stands at its beginning, which is surely cut at the right places.
    pub fn texts(&self) -> impl Iterator<Item = &[u8]> {
        [Some(&self.bytes[..]), self.first.map(|n| &self.bytes[..n])].into_iter().flatten()
    }

    /// See the function `lines`.
    pub fn lines(&self, file: &str, part: &Part, format: &Format) -> Result<(Vec<Record>, Format), String> {
        match &self.records {
            Some(r) => Ok((r.clone(), Format::default())),
            None if kind(file) == Kind::Excel => Ok((together(part, &mut Book::Known(self.sheets()?))?, CELLS)),
            None => lines(file, &self.bytes, part, format),
        }
    }

    /// All sheets of a workbook.
    pub fn sheets(&self) -> Result<&[Sheet], String> {
        let read = || {
            let mut book = Book::open(&self.bytes)?;
            Ok(book.names().into_iter().map(|n| (n.clone(), book.sheet(&n))).collect())
        };
        self.sheets.get_or_init(read).as_deref().map_err(Clone::clone)
    }
}

/// The lines that are there from their beginning to their end, unless a quoted value began before. `start` says that
/// the first one is.
fn whole_lines(bytes: &[u8], start: bool) -> &[u8] {
    let from = if start { 0 } else { bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |n| n + 1) };
    let (mut quoted, mut end) = (false, from);
    for (i, b) in bytes.iter().enumerate().skip(from) {
        match b {
            b'"' => quoted = !quoted,
            b'\n' if !quoted => end = i + 1,
            _ => {}
        }
    }
    &bytes[from..end]
}

/// Like `lines` for a file on disk, one line after the other, and without having all in memory unless it is a
/// workbook. The first one has the headings.
pub fn each_line(
    path: &Path, part: &Part, format: &Format, room: Room, each: &mut dyn FnMut(Record, &Format) -> Result<(), String>,
) -> Result<(), String> {
    let wrong = |e: std::io::Error| format!("nicht lesbar: {e}");
    let written = match kind(&path.to_string_lossy()) {
        Kind::Csv => *format,
        Kind::Excel => CELLS,
        Kind::Parquet => Format::default(),
    };
    let mut begun = false;
    let missing = || format!("die Zeile {} mit den Überschriften ist leer oder fehlt", part.header);
    let mut from_head = |r: Record| {
        if r.line < part.header {
            return Ok(());
        }
        if !begun && part.header > 0 && r.line != part.header {
            return Err(missing());
        }
        begun = true;
        each(r, &written)
    };
    match kind(&path.to_string_lossy()) {
        Kind::Csv => {
            let latin = format.latin && is_latin_file(path).map_err(wrong)?;
            let mut file = File::open(path).map_err(wrong)?;
            let (mut decoder, mut splitter) = (Decoder::new(latin), Splitter::new(format.separator));
            let mut bytes = vec![0; 1 << 18];
            loop {
                let n = match file.read(&mut bytes) {
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    n => n.map_err(wrong)?,
                };
                splitter.feed(&decoder.decode(&bytes[..n], n == 0)?, &mut from_head)?;
                if n == 0 {
                    break;
                }
            }
            splitter.finish(&mut from_head)?;
        }
        // Each sheet has headings of its own in this line.
        Kind::Excel => return together(part, &mut Book::open(&std::fs::read(path).map_err(wrong)?)?)?.into_iter().try_for_each(|r| each(r, &written)),
        Kind::Parquet => {
            let file = File::open(path).map_err(wrong)?;
            let t = jssdb_parquet::read_parquet_in(file, &Default::default(), room).map_err(|e| e.to_string())?;
            each_record(&t, &mut from_head)?;
        }
    }
    if begun || part.header == 0 { Ok(()) } else { Err(missing()) }
}

/// Whether a file is not UTF-8 or UTF-16 all over, see `is_latin`. Mostly the first umlaut tells.
fn is_latin_file(path: &Path) -> std::io::Result<bool> {
    let mut file = File::open(path)?;
    let (mut bytes, mut rest) = (vec![0; 1 << 18], Vec::new());
    loop {
        let n = match file.read(&mut bytes) {
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            n => n?,
        };
        let is_start = rest.is_empty();
        rest.extend_from_slice(&bytes[..n]);
        if n == 0 {
            return Ok(is_latin(&rest, true));
        }
        if is_start && is_wide(&rest) {
            return Ok(false);
        }
        match std::str::from_utf8(&rest) {
            Err(e) if e.error_len().is_some() => return Ok(true),
            Err(e) => drop(rest.drain(..e.valid_up_to())),
            Ok(_) => rest.clear(),
        }
    }
}

/// A workbook that is read, or one whose sheets are known.
enum Book<'a> {
    Open(Box<Sheets<Cursor<&'a [u8]>>>, &'a [u8]),
    Known(&'a [Sheet]),
}

fn unreadable(e: &calamine::Error) -> String {
    format!("die Excel-Datei ist nicht lesbar: {e}")
}

impl Book<'_> {
    fn open(bytes: &[u8]) -> Result<Book<'_>, String> {
        calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).map(|b| Book::Open(Box::new(b), bytes)).map_err(|e| {
            let start = String::from_utf8_lossy(&bytes[..bytes.len().min(1000)]).trim_start_matches('\u{feff}').trim_start().to_ascii_lowercase();
            if start.starts_with('<') || start.starts_with("mime-version") {
                return "die Datei heißt nur wie eine Excel-Datei und enthält eine Webseite, wie SAP sie manchmal so speichert. Öffne sie in Excel und speichere sie als .xlsx".into();
            }
            if !bytes.is_empty() && crate::csv::decode(bytes, true).is_ok() {
                return "die Datei heißt nur wie eine Excel-Datei und enthält Text, wie SAP ihn manchmal so speichert. Gib ihr die Endung .csv, dann liest JSSDB sie".into();
            }
            unreadable(&e)
        })
    }

    fn names(&self) -> Vec<String> {
        match self {
            Book::Open(b, _) => b.sheet_names(),
            Book::Known(all) => all.iter().map(|s| s.0.clone()).collect(),
        }
    }

    /// The lines of a sheet that are not empty.
    fn sheet(&mut self, name: &str) -> Result<Vec<Record>, String> {
        match self {
            Book::Open(b, bytes) => {
                let range = b.worksheet_range(name).map_err(|e| unreadable(&e))?;
                let first = range.start().map_or(0, |(row, _)| row as usize) + 1;
                let signs = signs(&range);
                let mut open = HashMap::<u32, Vec<usize>>::new();
                // Only other programs than Excel leave out a result, and then the cell has no value at all.
                if let Sheets::Xlsx(book) = &mut **b
                    && range.cells().any(|c| *c.2 == Data::Empty)
                    && has_formulas(bytes)
                {
                    let wrong = |e: calamine::XlsxError| unreadable(&e.into());
                    let mut cells = book.worksheet_cells_reader(name).map_err(wrong)?;
                    while let Some(c) = cells.next_formula().map_err(wrong)? {
                        let (at, left) = (c.get_position(), range.start().map_or(0, |s| s.1));
                        if !c.get_value().is_empty() && range.get_value(at) == Some(&Data::Empty) {
                            open.entry(at.0).or_default().push((at.1 - left) as usize);
                        }
                    }
                }
                let rows = range.rows().enumerate().map(|(i, row)| {
                    let mut r = Record::new(first + i, row.iter().map(cell).collect());
                    for (c, v) in row.iter().enumerate() {
                        if let Data::String(s) = v && is_unclear(s) {
                            r.notes.push((c, signs[c].map_or(Note::Unclear, Note::Decimal)));
                        }
                    }
                    if !open.is_empty() {
                        r.notes.extend(open.get(&((first + i - 1) as u32)).into_iter().flatten().map(|c| (*c, Note::Uncomputed)));
                    }
                    r
                });
                Ok(rows.filter(|r| r.values.iter().any(|v| !v.is_empty())).collect())
            }
            Book::Known(all) => all.iter().find(|s| s.0 == name).map_or_else(|| Ok(Vec::new()), |s| s.1.clone()),
        }
    }
}

/// Whether a text is a number with a point as decimal sign and another one with a comma.
fn is_unclear(s: &str) -> bool {
    let s = s.trim();
    s.len() < 40 && s.contains([',', '.']) && s.starts_with(|c: char| c.is_ascii_digit() || "+-\u{2212}".contains(c))
        && matches!((plain_number(s, ','), plain_number(s, '.')), (Some(a), Some(b)) if a != b)
}

/// The decimal sign of the texts in each column, if some of them can be read in one way only and all of these agree.
fn signs(range: &calamine::Range<Data>) -> Vec<Option<char>> {
    let mut found = vec![[false; 2]; range.width()];
    for (_, c, v) in range.used_cells() {
        let Data::String(s) = v else { continue };
        let s = s.trim();
        if s.len() < 40 && s.contains([',', '.']) && plain_number(s, EITHER).is_some() && !is_unclear(s) {
            for (i, d) in [',', '.'].into_iter().enumerate() {
                found[c][i] |= plain_number(s, d).is_some();
            }
        }
    }
    found.into_iter().map(|f| match f {
        [true, false] => Some(','),
        [false, true] => Some('.'),
        _ => None,
    }).collect()
}

/// Whether any sheet has formulas. Looking for those without a result takes as long as reading the sheets.
fn has_formulas(bytes: &[u8]) -> bool {
    let Ok(mut zip) = zip::ZipArchive::new(Cursor::new(bytes)) else { return true };
    (0..zip.len()).any(|i| {
        let Ok(mut file) = zip.by_index(i) else { return true };
        if !file.name().is_ok_and(|n| n.contains("worksheets/")) {
            return false;
        }
        let (mut piece, mut kept) = (vec![0; 1 << 16], 0);
        loop {
            match file.read(&mut piece[kept..]) {
                Ok(0) => return false,
                Ok(n) => {
                    let end = kept + n;
                    if piece[..end].windows(3).any(|w| matches!(w, b"<f>" | b"<f " | b"<f/") || w == b":f>" || w == b":f ") {
                        return true;
                    }
                    kept = end.min(2);
                    piece.copy_within(end - kept..end, 0);
                }
                Err(_) => return true,
            }
        }
    })
}

pub fn cell(c: &Data) -> String {
    match c {
        Data::Empty => String::new(),
        Data::String(s) | Data::DateTimeIso(s) | Data::DurationIso(s) => s.clone(),
        Data::Int(i) => i.to_string(),
        Data::Float(f) => number(*f),
        Data::Bool(b) => b.to_string(),
        Data::Error(e) => e.to_string(),
        Data::DateTime(d) if d.is_duration() => {
            let seconds = (d.as_f64() * 86400.0).round() as i64;
            format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
        }
        Data::DateTime(d) => match d.to_ymd_hms_milli() {
            (y, m, d, 0, 0, 0, 0) => format!("{y:04}-{m:02}-{d:02}"),
            (y, m, d, h, min, s, ms) => format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{ms:03}"),
        },
    }
}

/// With 15 digits, as many as Excel shows. More would only bring to light that 0.1 + 0.2 is not 0.3.
fn number(f: f64) -> String {
    format!("{f:.14e}").parse::<f64>().unwrap_or(f).to_string()
}

fn parquet(bytes: &[u8]) -> Result<Vec<Record>, String> {
    let t = jssdb_parquet::read_parquet(Cursor::new(bytes), &Default::default()).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(t.rows() + 1);
    each_record(&t, &mut |r| {
        out.push(r);
        Ok(())
    })?;
    Ok(out)
}

fn each_record(t: &Table, each: &mut dyn FnMut(Record) -> Result<(), String>) -> Result<(), String> {
    each_record_of(t, std::slice::from_ref(&(0..t.rows())), each)
}

/// The headings and these rows.
fn each_record_of(t: &Table, places: &[Range<usize>], each: &mut dyn FnMut(Record) -> Result<(), String>) -> Result<(), String> {
    const PIECE: usize = 1 << 13;
    let fields = &t.schema().fields;
    each(Record::new(1, fields.iter().map(|f| f.name.clone()).collect()))?;
    let text = |(f, v): (&jssdb_types::Field, Value)| match v {
        Value::Null => String::new(),
        // Models have no time zones, so such times arrive in UTC, like those of a database.
        Value::Int64(t) if f.meaning == jssdb_types::Meaning::Instant => jssdb_types::time::format_timestamp(t),
        v => f.show(&v),
    };
    let all: Vec<usize> = (0..fields.len()).collect();
    let pieces = places.iter().flat_map(|p| p.clone().step_by(PIECE).map(|from| from..p.end.min(from + PIECE)));
    for rows in pieces {
        let from = rows.start;
        let columns = t.read_rows(&all, std::slice::from_ref(&rows)).map_err(|e| e.to_string())?;
        for r in 0..rows.len() {
            each(Record::new(from + r + 2, fields.iter().zip(columns.iter().map(|c| c.get(r))).map(text).collect()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_of_cells_are_what_people_see() {
        for (f, s) in [(0.1 + 0.2, "0.3"), (1250.5, "1250.5"), (1e15, "1000000000000000"), (-7.0, "-7"), (4.35 * 100.0, "435")] {
            assert_eq!(number(f), s);
        }
    }

    #[test]
    fn a_part_without_more_sheets_is_told_as_before() {
        let part = Part { sheet: Some("A".into()), header: 3, ..Part::default() };
        assert_eq!(part.print(), "Part { sheet: Some(\"A\"), header: 3 }");
        assert_ne!(Part { more: vec!["B".into()], ..part.clone() }.print(), part.print());
    }

    #[test]
    fn large_files_are_looked_at_in_some_places() {
        let path = std::env::temp_dir().join(format!("jssdb-look-{}.csv", std::process::id()));
        // Values with line breaks, and more than eight places.
        let row = |i: usize| format!("{i};\"a;{}\nb\";{}\n", i % 7, i * 3);
        let text: String = std::iter::once("nr;text;wert\n".to_string()).chain((0..900_000).map(row)).collect();
        std::fs::write(&path, &text).unwrap();
        let look = Look::within(&path, 10 << 20).unwrap();
        assert!(!look.is_complete() && look.bytes.len() < 9 << 20);
        let first = look.texts().last().unwrap();
        let some = records(std::str::from_utf8(first).unwrap(), ';').unwrap();
        assert!(some.len() > 1000 && some.iter().all(|r| r.values.len() == 3));
        let whole = Look::within(&path, 1 << 30).unwrap();
        assert!(whole.is_complete() && whole.bytes == text.as_bytes() && whole.texts().count() == 1);
        // One value that is longer than a place.
        std::fs::write(&path, format!("a;b\n{}", "x".repeat(3 << 20))).unwrap();
        assert!(Look::within(&path, 1 << 20).unwrap().first == Some(4));
        std::fs::write(&path, "x".repeat(3 << 20)).unwrap();
        assert!(Look::within(&path, 1 << 20).unwrap().is_complete());
        std::fs::remove_file(&path).unwrap();
        assert_eq!(whole_lines(b"b\nc,d\n\"e\nf\"\ng", false), b"c,d\n\"e\nf\"\n");
    }

    #[test]
    fn kinds_are_told_by_the_name() {
        assert_eq!([kind("a/b.XLSX"), kind("x.parquet"), kind("a.b/c"), kind("x.txt")], [Kind::Excel, Kind::Parquet, Kind::Csv, Kind::Csv]);
    }
}
