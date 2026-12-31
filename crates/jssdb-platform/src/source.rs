//! Reads deliveries of all kinds as lines of texts, which `csv` then turns into values.

use crate::csv::{Decoder, Format, Record, Splitter, decode, records};
use calamine::{Data, Reader, Sheets};
use jssdb_types::Value;
use jssdb_storage::{Room, Table};
use std::fs::File;
use std::io::{Cursor, ErrorKind, Read};
use std::path::Path;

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
    const PIECE: usize = 1 << 13;
    let fields = &t.schema().fields;
    each(Record { line: 1, values: fields.iter().map(|f| f.name.clone()).collect() })?;
    let text = |(f, v): (&jssdb_types::Field, Value)| if v == Value::Null { String::new() } else { f.show(&v) };
    let all: Vec<usize> = (0..fields.len()).collect();
    for from in (0..t.rows()).step_by(PIECE) {
        let rows = from..t.rows().min(from + PIECE);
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
    fn kinds_are_told_by_the_name() {
        assert_eq!([kind("a/b.XLSX"), kind("x.parquet"), kind("a.b/c"), kind("x.txt")], [Kind::Excel, Kind::Parquet, Kind::Csv, Kind::Csv]);
    }
}
