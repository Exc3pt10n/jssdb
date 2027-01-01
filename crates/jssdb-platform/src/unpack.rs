//! How much memory an Excel file takes that somebody has sent. A small file can unpack to very much, and a server
//! that runs out of memory stops for everybody.

use calamine::{DataRef, Reader, Xlsx};
use std::io::{Cursor, Read};
use zip::ZipArchive;

const TOO_LARGE: &str = "die Excel-Datei braucht ausgepackt zu viel Speicher. Speichere die Daten als CSV-Datei oder verteile sie auf mehrere Dateien";

/// Excel allows 32,767 characters in a cell.
const MAX_TEXT: u64 = 16 << 20;

/// What may be used for one file: a part of what this computer has.
pub fn budget() -> u64 {
    (jssdb_hardware::memory().unwrap_or(4 << 30) / 4).clamp(128 << 20, 2 << 30)
}

/// Bytes that stay in memory for an element with this name. What is in cells is counted by `cells`.
fn held(name: &[u8]) -> u64 {
    let local = name.iter().rposition(|b| *b == b':').map_or(name, |i| &name[i + 1..]);
    match local {
        b"c" | b"v" | b"f" | b"row" | b"is" | b"t" | b"r" => 0,
        b"si" => 64,
        // How parts of a text look.
        b"rPr" | b"sz" | b"color" | b"rFont" | b"family" | b"scheme" | b"charset" | b"b" | b"i" | b"u" | b"strike" | b"vertAlign" | b"phoneticPr" | b"rPh" => 0,
        // Such as a style, which has many parts.
        _ => 1024,
    }
}

/// Unpack everything once without keeping it. The sizes that the file itself gives can be wrong.
pub fn parts(bytes: &[u8], budget: u64) -> Result<(), String> {
    let wrong = |e: String| format!("die Excel-Datei ist nicht lesbar: {e}");
    // What begins otherwise can be a file of another kind, too.
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(wrong("sie ist keine .xlsx-Datei".into()));
    }
    let mut zip = ZipArchive::new(Cursor::new(bytes)).map_err(|e| wrong(e.to_string()))?;
    let (mut all, mut kept) = (0, 0);
    let mut some = vec![0; 1 << 16];
    for i in 0..zip.len() {
        let mut from = zip.by_index(i).map_err(|e| wrong(e.to_string()))?;
        // The name of the element that has begun, and the bytes since the last one.
        let (mut name, mut since): (Option<Vec<u8>>, u64) = (None, 0);
        loop {
            let n = from.read(&mut some).map_err(|e| wrong(e.to_string()))?;
            if n == 0 {
                break;
            }
            all += n as u64;
            for b in &some[..n] {
                since += 1;
                if *b == b'<' {
                    (name, since) = (Some(Vec::new()), 0);
                } else if let Some(known) = &mut name {
                    let ends = b.is_ascii_whitespace() || matches!(b, b'>' | b'/');
                    if !ends && known.len() < 64 {
                        known.push(*b);
                    } else {
                        // The end of an element has no name here.
                        kept += if known.is_empty() { 0 } else { held(known) };
                        name = None;
                    }
                }
                if since > MAX_TEXT {
                    return Err(TOO_LARGE.into());
                }
            }
            if all > budget / 2 || kept > budget / 2 {
                return Err(TOO_LARGE.into());
            }
        }
    }
    Ok(())
}

/// Whether the cells of these sheets fit, where `None` is the first sheet. All cells between two others take room.
pub fn check(bytes: &[u8], sheets: &[Option<&str>], budget: u64) -> Result<(), String> {
    parts(bytes, budget)?;
    let wrong = |e: calamine::XlsxError| format!("die Excel-Datei ist nicht lesbar: {e}");
    let mut book: Xlsx<_> = Xlsx::new(Cursor::new(bytes)).map_err(wrong)?;
    let names = book.sheet_names();
    for sheet in sheets {
        // That one is missing says whoever reads it.
        let Some(name) = names.iter().find(|n| sheet.is_none_or(|s| s == **n)) else { continue };
        let Ok(mut reader) = book.worksheet_cells_reader(name) else { continue };
        let (mut cells, mut text) = (0, 0);
        let mut bounds: Option<[u32; 4]> = None;
        while let Some(cell) = reader.next_cell().map_err(wrong)? {
            let (row, column) = cell.get_position();
            text += match cell.get_value() {
                DataRef::Empty => continue,
                DataRef::String(s) | DataRef::DateTimeIso(s) | DataRef::DurationIso(s) => s.len(),
                DataRef::SharedString(s) => s.len(),
                _ => 0,
            } as u64;
            cells += 1;
            let b = bounds.get_or_insert([row, row, column, column]);
            *b = [b[0].min(row), b[1].max(row), b[2].min(column), b[3].max(column)];
            let area = u64::from(b[1] - b[0] + 1) * u64::from(b[3] - b[2] + 1);
            if cells * CELL + area * PLACE + text * COPIES > budget {
                return Err(TOO_LARGE.into());
            }
        }
    }
    Ok(())
}

/// Measured: what a cell with a value takes until its row is stored, what every place between the outermost cells does, and how often a text is there at once.
const CELL: u64 = 160;
const PLACE: u64 = 64;
const COPIES: u64 = 6;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::{SimpleFileOptions, ZipWriter};

    fn book(strings: &str, rows: &str) -> Vec<u8> {
        let mut z = ZipWriter::new(Cursor::new(Vec::new()));
        let office = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
        for (name, text) in [
            ("_rels/.rels", format!("<Relationships><Relationship Id=\"r1\" Type=\"{office}/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>")),
            ("xl/workbook.xml", format!("<workbook xmlns:r=\"{office}\"><sheets><sheet name=\"T\" sheetId=\"1\" r:id=\"r1\"/></sheets></workbook>")),
            ("xl/_rels/workbook.xml.rels", format!("<Relationships><Relationship Id=\"r1\" Type=\"{office}/worksheet\" Target=\"worksheets/sheet1.xml\"/></Relationships>")),
            ("xl/sharedStrings.xml", format!("<sst>{strings}</sst>")),
            ("xl/worksheets/sheet1.xml", format!("<worksheet><sheetData>{rows}</sheetData></worksheet>")),
        ] {
            z.start_file(name, SimpleFileOptions::default()).unwrap();
            z.write_all(text.as_bytes()).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn what_unpacks_to_too_much_is_refused() {
        const MB: u64 = 1 << 20;
        let fits = |strings: &str, rows: &str, budget: u64| match check(&book(strings, rows), &[None], budget) {
            Ok(()) => true,
            Err(e) => {
                assert_eq!(e, TOO_LARGE);
                false
            }
        };
        let text = |n: usize| format!("<row r=\"1\"><c r=\"A1\" t=\"inlineStr\"><is><t>{}</t></is></c></row>", "a".repeat(n));
        assert!(fits("", &text(1000), 32 * MB) && !fits("", &text(17 << 20), 1000 * MB) && !fits("", &text(8 << 20), 32 * MB));
        // One cell far away, with and without a value.
        let far = |value: &str| format!("<row r=\"1\"><c r=\"A1\"><v>1</v></c></row><row r=\"1000000\"><c r=\"CV1000000\">{value}</c></row>");
        assert!(!fits("", &far("<v>1</v>"), 1000 * MB) && fits("", &far(""), 32 * MB));
        // Many cells with one long text, which is there only once.
        let shared = format!("<si><t>{}</t></si>", "a".repeat(30_000));
        let rows = |n: usize| "<row><c t=\"s\"><v>0</v></c></row>".repeat(n);
        assert!(fits(&shared, &rows(100), 32 * MB) && !fits(&shared, &rows(2000), 32 * MB));
        assert!(!fits("", &rows(300_000).replace(" t=\"s\"", ""), 32 * MB));
        // Small elements that take much room.
        assert!(!fits(&"<xf/>".repeat(100_000), "", 32 * MB) && !fits(&"<a:xf/>".repeat(100_000), "", 32 * MB) && !fits(&"<si/>".repeat(1_000_000), "", 32 * MB));
        assert!(check(b"\xd0\xcf\x11\xe0", &[None], 32 * MB).unwrap_err().contains("keine .xlsx"));
    }
}
