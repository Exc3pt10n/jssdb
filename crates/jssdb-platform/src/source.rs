//! Reads deliveries of all kinds as lines of texts, which `csv` then turns into values.

use crate::csv::{Format, Record, decode, records};
use calamine::{Data, Reader, Sheets};
use jssdb_types::Value;
use std::io::Cursor;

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
    let fields = &t.schema().fields;
    let head = Record { line: 1, values: fields.iter().map(|f| f.name.clone()).collect() };
    let text = |(f, v): (&jssdb_types::Field, Value)| if v == Value::Null { String::new() } else { f.show(&v) };
    let row = |r: usize| Record { line: r + 2, values: fields.iter().zip(t.columns().iter().map(|c| c.get(r))).map(text).collect() };
    Ok(std::iter::once(head).chain((0..t.rows()).map(row)).collect())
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
