//! Reads deliveries of all kinds as lines of texts, which `csv` then turns into values.

use crate::model::Project;
use crate::csv::{Decoder, Format, Record, Splitter, decode, records};
use calamine::{Data, Reader, Sheets};
use jssdb_types::Value;
use jssdb_storage::{Room, Table};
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
}

/// All lines from the headings on. Only a CSV file is written in `format`; for others the
/// second result says how their values are written here.
pub fn lines(file: &str, bytes: &[u8], part: &Part, format: &Format) -> Result<(Vec<Record>, Format), String> {
    let (mut lines, format) = match kind(file) {
        Kind::Csv => (records(&decode(bytes, format.latin)?, format.separator)?, *format),
        Kind::Excel => (sheet(bytes, part.sheet.as_deref())?, Format::default()),
        Kind::Parquet => (parquet(bytes)?, Format::default()),
    };
    lines.retain(|r| r.line >= part.header);
    if part.header > 0 && lines.first().is_none_or(|r| r.line != part.header) {
        return Err(format!("die Zeile {} mit den Überschriften ist leer oder fehlt", part.header));
    }
    Ok((lines, format))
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
}

impl Look {
    pub fn at(path: &Path) -> Result<Look, String> {
        Look::within(path, WHOLE)
    }

    fn within(path: &Path, whole: u64) -> Result<Look, String> {
        let wrong = |e: std::io::Error| e.to_string();
        let mut file = File::open(path).map_err(wrong)?;
        let size = file.metadata().map_err(wrong)?.len();
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let mut look = Look { stem, bytes: Vec::new(), first: None, records: None, size };
        match kind(&path.to_string_lossy()) {
            Kind::Csv if size > whole => {
                let step = (size - PLACE_BYTES.min(size)) / (PLACES - 1);
                for place in 0..PLACES {
                    file.seek(SeekFrom::Start(place * step)).map_err(wrong)?;
                    let mut some = Vec::new();
                    file.by_ref().take(PLACE_BYTES).read_to_end(&mut some).map_err(wrong)?;
                    look.bytes.extend_from_slice(whole_lines(&some, place == 0));
                    look.first.get_or_insert(look.bytes.len());
                }
                if look.first != Some(0) {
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
            None => lines(file, &self.bytes, part, format),
        }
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
    let written = if kind(&path.to_string_lossy()) == Kind::Csv { *format } else { Format::default() };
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
            let mut file = File::open(path).map_err(wrong)?;
            let (mut decoder, mut splitter) = (Decoder::new(format.latin), Splitter::new(format.separator));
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
        Kind::Excel => sheet(&std::fs::read(path).map_err(wrong)?, part.sheet.as_deref())?.into_iter().try_for_each(from_head)?,
        Kind::Parquet => {
            let file = File::open(path).map_err(wrong)?;
            let t = jssdb_parquet::read_parquet_in(file, &Default::default(), room).map_err(|e| e.to_string())?;
            each_record(&t, &mut from_head)?;
        }
    }
    if begun || part.header == 0 { Ok(()) } else { Err(missing()) }
}

fn sheet(bytes: &[u8], name: Option<&str>) -> Result<Vec<Record>, String> {
    let wrong = |e: calamine::Error| format!("die Excel-Datei ist nicht lesbar: {e}");
    let mut book: Sheets<_> = calamine::open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(wrong)?;
    let names = book.sheet_names();
    let name = match name {
        None => names.first().ok_or("die Excel-Datei hat kein Blatt")?.clone(),
        Some(n) if names.iter().any(|s| s == n) => n.into(),
        Some(n) => return Err(format!("das Blatt '{n}' gibt es nicht. Vorhanden sind: {}", names.join(", "))),
    };
    let range = book.worksheet_range(&name).map_err(wrong)?;
    let first = range.start().map_or(0, |(row, _)| row as usize) + 1;
    let rows = range.rows().enumerate().map(|(i, row)| Record { line: first + i, values: row.iter().map(cell).collect() });
    Ok(rows.filter(|r| r.values.iter().any(|v| !v.is_empty())).collect())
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
    each(Record { line: 1, values: fields.iter().map(|f| f.name.clone()).collect() })?;
    let text = |(f, v): (&jssdb_types::Field, Value)| if v == Value::Null { String::new() } else { f.show(&v) };
    let all: Vec<usize> = (0..fields.len()).collect();
    let pieces = places.iter().flat_map(|p| p.clone().step_by(PIECE).map(|from| from..p.end.min(from + PIECE)));
    for rows in pieces {
        let from = rows.start;
        let columns = t.read_rows(&all, std::slice::from_ref(&rows)).map_err(|e| e.to_string())?;
        for r in 0..rows.len() {
            each(Record { line: from + r + 2, values: fields.iter().zip(columns.iter().map(|c| c.get(r))).map(text).collect() })?;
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
