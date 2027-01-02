//! Delivered CSV files as people and programs write them: with German numbers and dates, any
//! separator, and old character sets.

use crate::model::{Field, Table, Type};
use crate::model::SumLines;
use crate::untidy::{self, Found, Line, Odd, Said, Sums, Verdict};
use std::collections::BTreeMap;
use jssdb_types::{DataType, Meaning, Value, decimal, time};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateFormat {
    Iso,
    German,
    DayFirst,
    MonthFirst,
    /// Months only. They are read as their first day.
    GermanMonth,
    SlashMonth,
    IsoMonth,
    /// With years of two digits: 70 to 99 are in the last century.
    GermanShort,
    DayFirstShort,
    MonthFirstShort,
    Dashes,
    /// Days of cells in a workbook, and texts such as 01.02.2026 beside them.
    Cell,
}

impl DateFormat {
    pub const ALL: [DateFormat; 11] = [
        DateFormat::Iso, DateFormat::German, DateFormat::DayFirst, DateFormat::MonthFirst, DateFormat::GermanMonth, DateFormat::SlashMonth,
        DateFormat::IsoMonth, DateFormat::GermanShort, DateFormat::DayFirstShort, DateFormat::MonthFirstShort, DateFormat::Dashes,
    ];

    pub fn name(self) -> &'static str {
        match self {
            DateFormat::Iso => "JJJJ-MM-TT",
            DateFormat::German => "TT.MM.JJJJ",
            DateFormat::DayFirst => "TT/MM/JJJJ",
            DateFormat::MonthFirst => "MM/TT/JJJJ",
            DateFormat::GermanMonth => "MM.JJJJ",
            DateFormat::SlashMonth => "MM/JJJJ",
            DateFormat::IsoMonth => "JJJJ-MM",
            DateFormat::GermanShort => "TT.MM.JJ",
            DateFormat::DayFirstShort => "TT/MM/JJ",
            DateFormat::MonthFirstShort => "MM/TT/JJ",
            DateFormat::Dashes => "TT-MM-JJJJ",
            DateFormat::Cell => "TT.MM.JJJJ oder JJJJ-MM-TT",
        }
    }

    /// Whether its years have two digits.
    pub fn is_short(self) -> bool {
        matches!(self, DateFormat::GermanShort | DateFormat::DayFirstShort | DateFormat::MonthFirstShort)
    }

    /// Whether there are no days in it.
    pub fn is_month(self) -> bool {
        matches!(self, DateFormat::GermanMonth | DateFormat::SlashMonth | DateFormat::IsoMonth)
    }

    /// Days since 1970-01-01.
    pub fn parse(self, s: &str) -> Option<i64> {
        if self == DateFormat::Cell {
            return DateFormat::Iso.parse(s).or_else(|| DateFormat::German.parse(s));
        }
        if self == DateFormat::Iso {
            // SAP writes 20270131.
            if s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()) {
                return time::parse_date(&format!("{}-{}-{}", &s[..4], &s[4..6], &s[6..]));
            }
            return time::parse_date(s);
        }
        if self.is_month() {
            let (month, year) = match self {
                DateFormat::GermanMonth => s.split_once('.')?,
                DateFormat::SlashMonth => s.split_once('/')?,
                _ => s.split_once('-').map(|(year, month)| (month, year))?,
            };
            let digits = |p: &str, len| p.len() == len && p.bytes().all(|b| b.is_ascii_digit());
            return (digits(month, 2) && digits(year, 4)).then(|| time::parse_date(&format!("{year}-{month}-01")))?;
        }
        let mut parts = s.split(match self {
            DateFormat::German | DateFormat::GermanShort => '.',
            DateFormat::Dashes => '-',
            _ => '/',
        });
        let (a, b, year) = (parts.next()?, parts.next()?, parts.next()?);
        let digits = |p: &str, max| p.len() <= max && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        if parts.next().is_some() || !digits(a, 2) || !digits(b, 2) || year.len() != if self.is_short() { 2 } else { 4 } || !digits(year, 4) {
            return None;
        }
        let century = match self.is_short() {
            true if *year >= *"70" => "19",
            true => "20",
            false => "",
        };
        let (day, month) = if matches!(self, DateFormat::MonthFirst | DateFormat::MonthFirstShort) { (b, a) } else { (a, b) };
        time::parse_date(&format!("{century}{year}-{month:0>2}-{day:0>2}"))
    }
}

/// How a file is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub separator: char,
    pub decimal: char,
    pub date: DateFormat,
    /// Windows-1252 instead of UTF-8.
    pub latin: bool,
}

impl Default for Format {
    fn default() -> Self {
        Format { separator: ',', decimal: '.', date: DateFormat::Iso, latin: false }
    }
}

/// A text in a cell says nothing about its decimal sign. It counts if it can be read in one way only.
pub const EITHER: char = '\0';

/// How values are written that come from cells of a workbook.
pub const CELLS: Format = Format { separator: ',', decimal: EITHER, date: DateFormat::Cell, latin: false };

/// The characters of 0x80 to 0x9f. The five unused bytes are control characters.
const WINDOWS: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“',
    '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

/// The marks of UTF-16 at the beginning of a file, as Excel writes it for "Unicode Text" and SAP for lists.
pub fn is_wide(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff])
}

fn unit(pair: [u8; 2], big: bool) -> u16 {
    if big { u16::from_be_bytes(pair) } else { u16::from_le_bytes(pair) }
}

/// Whether a file is in Windows-1252, if the model says so. One that is UTF-8 all over is UTF-8, whoever says what,
/// because otherwise all its umlauts would be broken. Only an accident makes other files look like it.
pub fn is_latin(bytes: &[u8], said: bool) -> bool {
    said && !is_wide(bytes) && std::str::from_utf8(bytes).is_err()
}

/// All of a file.
pub fn decode(bytes: &[u8], latin: bool) -> Result<String, String> {
    Decoder::new(is_latin(bytes, latin)).decode(bytes, true)
}

/// Windows-1252, whatever the bytes are.
pub fn windows(bytes: &[u8]) -> String {
    let char = |b: &u8| match b {
        0x80..=0x9f => WINDOWS[usize::from(b - 0x80)],
        b => char::from(*b),
    };
    bytes.iter().map(char).collect()
}

/// A part of a file in this character set.
pub fn decode_part(bytes: &[u8], latin: bool) -> Result<String, String> {
    if bytes.contains(&0) {
        return Err(NO_TEXT.into());
    }
    if latin {
        // Nobody writes control characters. Other old character sets have an ü there.
        if bytes.iter().any(|b| matches!(b, 0x81 | 0x8d | 0x8f | 0x90 | 0x9d)) {
            return Err(NOT_WINDOWS.into());
        }
        return Ok(windows(bytes));
    }
    std::str::from_utf8(bytes).map(String::from).map_err(|_| NOT_UTF8.to_string())
}

/// The bytes of a text in a file. What Windows-1252 cannot write becomes a question mark.
pub fn encode(text: &str, latin: bool) -> Vec<u8> {
    if !latin {
        return text.as_bytes().to_vec();
    }
    let byte = |c: char| match WINDOWS.iter().position(|w| *w == c) {
        Some(i) => 0x80 + i as u8,
        None => u8::try_from(c).unwrap_or(b'?'),
    };
    text.chars().map(byte).collect()
}

/// Decode a file in pieces.
pub struct Decoder {
    latin: bool,
    /// Whether this is not the beginning.
    begun: bool,
    /// Whether it is UTF-16, and then whether the larger half of a character stands first.
    wide: Option<bool>,
    /// The beginning of a character that goes on in the next piece.
    rest: Vec<u8>,
}

impl Decoder {
    /// See `is_latin`.
    pub fn new(latin: bool) -> Decoder {
        Decoder { latin, begun: false, wide: None, rest: Vec::new() }
    }

    /// `last` says that nothing follows.
    pub fn decode(&mut self, bytes: &[u8], last: bool) -> Result<String, String> {
        if self.latin && self.begun {
            return decode_part(bytes, true);
        }
        self.rest.extend_from_slice(bytes);
        if !self.begun {
            if self.rest.len() < 3 && !last {
                return Ok(String::new());
            }
            self.begun = true;
            if is_wide(&self.rest) {
                self.wide = Some(self.rest[0] == 0xfe);
                self.rest.drain(..2);
            } else if self.rest.starts_with("\u{feff}".as_bytes()) {
                self.rest.drain(..3);
            }
        }
        if let Some(big) = self.wide {
            let mut units: Vec<u16> = self.rest.as_chunks().0.iter().map(|p| unit(*p, big)).collect();
            if !last && units.last().is_some_and(|u| (0xd800..0xdc00).contains(u)) {
                units.pop();
            }
            if last && self.rest.len() % 2 > 0 {
                return Err(CUT.into());
            }
            self.rest.drain(..units.len() * 2);
            return String::from_utf16(&units).map_err(|_| CUT.into());
        }
        let cut = match std::str::from_utf8(&self.rest) {
            Err(e) if !self.latin && !last && e.error_len().is_none() => e.valid_up_to(),
            _ => self.rest.len(),
        };
        let rest = self.rest.split_off(cut);
        let all = std::mem::replace(&mut self.rest, rest);
        decode_part(&all, self.latin)
    }
}

const NOT_UTF8: &str = "die Datei ist kein UTF-8, vielleicht hilft zeichensatz: windows-1252";
const NOT_WINDOWS: &str = "in der Datei stehen Zeichen, die es in windows-1252 nicht gibt. Vermutlich kommt sie aus einem alten Programm (DOS, Zeichensatz 850), und Umlaute kämen falsch an. \
                           Speichere sie als CSV UTF-8";
const NO_TEXT: &str = "die Datei hat Bytes, die es in Text nicht gibt. Sie ist beschädigt, in UTF-16 ohne Kennzeichen geschrieben oder gar keine CSV-Datei. Speichere sie als CSV UTF-8";
const CUT: &str = "die Datei ist in UTF-16 geschrieben, aber mitten in einem Zeichen zu Ende oder beschädigt";

/// One line of the file, which may contain line breaks within quotes.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub line: usize,
    pub values: Vec<String>,
    /// What there is to know about cells of a workbook.
    pub notes: Vec<(usize, Note)>,
}

impl Record {
    pub fn new(line: usize, values: Vec<String>) -> Record {
        Record { line, values, notes: Vec::new() }
    }

    pub fn note(&self, column: usize) -> Option<Note> {
        self.notes.iter().find(|n| n.0 == column).map(|n| n.1)
    }
}

/// What the text of a cell does not tell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// A text such as 1.234, and how other texts in the column say it is meant.
    Decimal(char),
    /// Nothing says it.
    Unclear,
    /// A formula without a result.
    Uncomputed,
}

/// Split into records. Lines without any content are left out.
pub fn records(text: &str, separator: char) -> Result<Vec<Record>, String> {
    let (mut out, mut s) = (Vec::new(), Splitter::new(separator));
    let mut each = |r| {
        out.push(r);
        Ok(())
    };
    s.feed(text, &mut each)?;
    s.finish(&mut each)?;
    Ok(out)
}

/// As many columns as in Excel. Each takes memory, even if it is empty.
const MAX_FIELDS: usize = 16_384;
/// Bytes of one line. More is no line, but a file of another kind or a quote that nobody closed.
const MAX_LINE: usize = 16 << 20;

/// Splits a text that comes in pieces.
pub struct Splitter {
    separator: char,
    line: usize,
    start: usize,
    values: Vec<String>,
    value: String,
    /// Bytes since the line began.
    long: usize,
    quoted: bool,
    /// The last character, whose meaning depends on the next one.
    last: Option<char>,
}

type Each<'a> = &'a mut dyn FnMut(Record) -> Result<(), String>;

impl Splitter {
    pub fn new(separator: char) -> Splitter {
        Splitter { separator, line: 1, start: 1, values: Vec::new(), value: String::new(), long: 0, quoted: false, last: None }
    }

    pub fn feed(&mut self, text: &str, each: Each) -> Result<(), String> {
        for next in text.chars() {
            if let Some(c) = self.last.replace(next)
                && self.take(c, Some(next), each)?
            {
                self.last = None;
            }
        }
        Ok(())
    }

    pub fn finish(mut self, each: Each) -> Result<(), String> {
        if let Some(c) = self.last.take() {
            self.take(c, None, each)?;
        }
        if self.quoted {
            return Err(format!("Zeile {}: ein Anführungszeichen wird nicht geschlossen", self.start));
        }
        if !self.values.is_empty() || !self.value.is_empty() { self.end(each) } else { Ok(()) }
    }

    fn end(&mut self, each: Each) -> Result<(), String> {
        self.values.push(std::mem::take(&mut self.value));
        self.long = 0;
        let width = self.values.len();
        let values = std::mem::replace(&mut self.values, Vec::with_capacity(width));
        // Programs for DOS end a file with this character.
        let is_empty = values.iter().all(String::is_empty) || values == ["\u{1a}"];
        if is_empty { Ok(()) } else { each(Record::new(self.start, values)) }
    }

    /// Whether `next` is done, too.
    fn take(&mut self, c: char, next: Option<char>, each: Each) -> Result<bool, String> {
        self.line += usize::from(c == '\n');
        self.long += c.len_utf8();
        if self.long > MAX_LINE {
            let why = if self.quoted { ", vielleicht wird ein Anführungszeichen nicht geschlossen" } else { "" };
            return Err(format!("Zeile {}: sie ist länger als {} MB{why}", self.start, MAX_LINE >> 20));
        }
        match c {
            '"' if self.quoted && next == Some('"') => {
                self.value.push('"');
                return Ok(true);
            }
            '"' if self.quoted => {
                self.quoted = false;
                if next.is_some_and(|n| n != self.separator && !matches!(n, '\r' | '\n')) {
                    return Err(format!("Zeile {}: nach einem schließenden Anführungszeichen steht noch Text", self.line));
                }
            }
            c if self.quoted => self.value.push(c),
            '"' if self.value.is_empty() => self.quoted = true,
            '\r' if matches!(next, Some('\n' | '\r')) => {}
            // Excel for the Mac ends lines only with this one.
            '\n' | '\r' => {
                self.line += usize::from(c == '\r');
                self.end(each)?;
                self.start = self.line;
            }
            c if c == self.separator => {
                self.values.push(std::mem::take(&mut self.value));
                if self.values.len() >= MAX_FIELDS {
                    return Err(format!("Zeile {}: sie hat mehr als {MAX_FIELDS} Spalten", self.start));
                }
            }
            c => self.value.push(c),
        }
        Ok(false)
    }
}

/// A number with `.` as decimal point and without separators of thousands. The minus may stand behind it, as SAP
/// writes it, and thousands may also be separated by spaces or apostrophes.
pub fn plain_number(s: &str, decimal: char) -> Option<String> {
    if decimal == EITHER {
        // Cells with numbers have a point and nothing else.
        let digits = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        let is_plain = |s: &str| s.strip_prefix('-').unwrap_or(s).split_once('.').is_some_and(|(w, p)| digits(w) && digits(p));
        return match (plain_number(s, ','), plain_number(s, '.')) {
            (Some(a), Some(b)) => (a == b || is_plain(s)).then_some(b),
            (a, b) => a.or(b),
        };
    }
    let group = if decimal == ',' { '.' } else { ',' };
    let (sign, digits) = match s.strip_prefix(['-', '\u{2212}']).or_else(|| s.strip_suffix('-')) {
        Some(d) => ("-", d),
        None => ("", s.strip_prefix('+').unwrap_or(s)),
    };
    let (whole, part) = digits.split_once(decimal).map_or((digits, None), |(w, p)| (w, Some(p)));
    let number = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let group = [' ', '\u{a0}', '\u{202f}', '\'', '\u{2019}'].into_iter().find(|g| whole.contains(*g)).unwrap_or(group);
    let mut groups = whole.split(group);
    let first = groups.next()?;
    let rest: Vec<&str> = groups.collect();
    // Nobody writes 750 as 0.750. Somebody used the other decimal sign, and it would become a thousand times as much.
    let grouped = rest.is_empty() || first.len() <= 3 && !first.starts_with('0');
    if !number(first) || !grouped || !rest.iter().all(|g| g.len() == 3 && number(g)) || !part.is_none_or(number) {
        return None;
    }
    let part = part.map_or(String::new(), |p| format!(".{p}"));
    Some(format!("{sign}{first}{}{part}", rest.concat()))
}

/// Read one value. An empty one is NULL.
pub fn value(s: &str, ty: Type, format: &Format) -> Option<Value> {
    if ty.ty != DataType::Utf8 && s.trim().is_empty() || s.is_empty() {
        return Some(Value::Null);
    }
    let t = s.trim();
    // No day in SAP, as it is stored and as it is shown.
    let no_day = || t.bytes().all(|b| matches!(b, b'0' | b'.' | b'-' | b'/' | b':' | b' ' | b'T')) && t.bytes().filter(|b| *b == b'0').count() >= if t.contains(['.', '-', '/']) { 6 } else { 8 };
    if matches!(ty.meaning, Meaning::Date | Meaning::Timestamp) && t.starts_with('0') && no_day() {
        return Some(Value::Null);
    }
    Some(match (ty.ty, ty.meaning) {
        (DataType::Utf8, _) => Value::Utf8(s.into()),
        (DataType::Bool, _) => Value::Bool(match t.to_lowercase().as_str() {
            "ja" | "true" | "wahr" => true,
            "nein" | "false" | "falsch" => false,
            _ => return None,
        }),
        (DataType::Float64, _) => {
            let v: f64 = match t.contains(['e', 'E']) {
                true => t.replace(format.decimal, ".").parse().ok()?,
                false => plain_number(t, format.decimal)?.parse().ok()?,
            };
            Value::Float64(v)
        }
        (DataType::Int64, Meaning::Date) => Value::Int64(format.date.parse(t)?),
        (DataType::Int64, Meaning::Timestamp) => {
            let (day, clock) = t.split_once([' ', 'T']).unwrap_or((t, "00:00"));
            Value::Int64(time::parse_timestamp(&format!("{} {clock}", time::format_date(format.date.parse(day)?)))?)
        }
        (DataType::Int64, Meaning::Long(_)) => return None,
        // No model has such a column.
        (DataType::Int64, Meaning::Instant) => Value::Int64(time::parse_instant(t)?),
        (DataType::Int64, Meaning::Decimal(scale)) => Value::Int64(decimal::parse(&plain_number(t, format.decimal)?, scale)?),
        (DataType::Int64, Meaning::Plain) => Value::Int64(plain_number(t, format.decimal)?.parse().ok()?),
    })
}

/// Why a line of a file cannot be used.
#[derive(Clone, Debug, PartialEq)]
pub struct Bad {
    pub line: usize,
    /// The heading, or nothing if the whole line is wrong.
    pub column: String,
    pub value: String,
    pub reason: String,
}

/// More wrong lines than this say that the file is wrong. All of them are in memory.
const MAX_BAD: usize = 1_000_000;

fn keep(bad: &mut Vec<Bad>, b: Bad) -> Result<(), String> {
    bad.push(b);
    if bad.len() > MAX_BAD { Err(format!("mehr als {MAX_BAD} Zeilen passen nicht. {}", bad[0])) } else { Ok(()) }
}

/// The beginning of a long text, for messages.
fn short(s: &str) -> String {
    const MOST: usize = 200;
    s.char_indices().nth(MOST).map_or(s.into(), |(i, _)| format!("{}…", &s[..i]))
}

impl std::fmt::Display for Bad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.column.is_empty() {
            true => write!(f, "Zeile {}: {}", self.line, self.reason),
            false if self.value.is_empty() => write!(f, "Zeile {}, Spalte \"{}\": {}", self.line, self.column, self.reason),
            false => write!(f, "Zeile {}, Spalte \"{}\": '{}' {}", self.line, self.column, self.value, self.reason),
        }
    }
}

/// Where the value of a field comes from.
enum Place {
    Column(usize),
    /// The same for the whole file.
    Fixed(Value),
    /// What the columns that become rows stand for, and what is in them.
    Meaning,
    Cell,
}

/// Turns the lines of a file into rows with the columns of a table. Further columns in the file are ignored, so
/// that a delivery with a new column still loads.
pub struct Reading<'a> {
    t: &'a Table,
    format: Format,
    places: Vec<Place>,
    turned: Vec<(usize, &'a str, Value)>,
    head: Record,
    /// Whether texts lose spaces around them.
    trims: bool,
    is_list: bool,
    /// The columns with numbers, those with texts and days, and the lines with their sums.
    numbers: Vec<(usize, Type)>,
    traits: Vec<usize>,
    sums: Sums,
    /// Odd texts by column: how many there are, and the first one.
    odd: BTreeMap<(Odd, usize), (usize, usize, String)>,
    /// Sums that are not loaded, or that count although they should perhaps not.
    left_out: Vec<Found>,
    kept: Vec<Found>,
    /// Lines that do not fit.
    pub bad: Vec<Bad>,
}

/// What there is to say about a file after all lines.
#[derive(Debug, Default)]
pub struct Outcome {
    pub bad: Vec<Bad>,
    pub warnings: Vec<String>,
    /// Lines with sums that were not loaded.
    pub left_out: Vec<usize>,
    /// Lines with sums that were loaded.
    pub kept: Vec<Found>,
}

/// Whether texts of this file lose the spaces around them.
pub fn trims(t: &Table, head: &Record, format: &Format) -> bool {
    t.trims || untidy::is_list(head, format.separator)
}

/// What to say about lines with sums that count.
pub fn says_sums(all: &[Found]) -> String {
    let (are, count) = if all.len() == 1 { ("ist", "zählt") } else { ("sind", "zählen") };
    format!("{} {are} wohl die Summe anderer Zeilen und {count} mit, dann ist alles doppelt. Mit 'summenzeilen: weglassen' in der Tabelle bleiben solche Zeilen weg, \
             mit 'summenzeilen: behalten' kommt dieser Hinweis nicht mehr", lines(all))
}

pub fn lines(all: &[Found]) -> String {
    const MOST: usize = 5;
    let some: Vec<String> = all.iter().take(MOST).map(|f| f.label.as_ref().map_or(f.line.to_string(), |l| format!("{} (\"{}\")", f.line, short(l)))).collect();
    let more = if all.len() > MOST { format!(" und {} weitere", all.len() - MOST) } else { String::new() };
    format!("{} {}{more}", if all.len() == 1 { "Zeile" } else { "Zeilen" }, some.join(", "))
}

impl<'a> Reading<'a> {
    /// `star` is what the `*` in the name of the file stands for.
    pub fn new(head: &Record, format: &Format, t: &'a Table, star: &str) -> Result<Reading<'a>, String> {
        let column = |heading: &str| {
            let mut found = head.values.iter().enumerate().filter(|(_, h)| h.trim() == heading.trim());
            match (found.next(), found.next()) {
                (Some((i, _)), None) => Ok(i),
                (Some(_), Some(_)) => Err(format!("die Spalte \"{heading}\" kommt in der Datei mehrfach vor")),
                (None, _) => {
                    const MOST: usize = 100;
                    let names: Vec<_> = head.values.iter().take(MOST).map(|h| format!("\"{}\"", short(h.trim()))).collect();
                    let more = head.values.len() - names.len();
                    let more = if more > 0 { format!(" und {more} weitere") } else { String::new() };
                    Err(format!("die Spalte \"{heading}\" fehlt in der Datei. Dort stehen: {}{more}", names.join(", ")))
                }
            }
        };
        let place = |f: &Field| match &t.turn {
            Some(turn) if turn.field == f.name => Ok(Place::Meaning),
            Some(turn) if turn.value == f.name => Ok(Place::Cell),
            _ if f.from_name => {
                let star = star.split('/').nth(f.star).unwrap_or("");
                let v = value(star, f.ty, &Format::default());
                v.map(Place::Fixed).ok_or_else(|| format!("'{star}' aus dem Namen der Datei ist kein Wert vom Typ {} für '{}'", f.ty.name(), f.name))
            }
            _ => column(&f.heading).map(Place::Column),
        };
        let places = t.fields.iter().map(place).collect::<Result<Vec<_>, _>>()?;
        // Without columns to turn, each line is one row.
        let turned = match &t.turn {
            Some(turn) => turn.columns.iter().map(|(heading, v)| Ok((column(heading)?, heading.as_str(), v.clone()))).collect::<Result<Vec<_>, String>>()?,
            None => vec![(0, "", Value::Null)],
        };
        let mut numbers: Vec<(usize, Type)> = Vec::new();
        let mut traits = Vec::new();
        for (f, p) in t.fields.iter().zip(&places) {
            match p {
                Place::Column(i) if f.ty.is_number() => numbers.push((*i, f.ty)),
                Place::Column(i) if f.heading != crate::source::SHEET => traits.push(*i),
                Place::Cell if f.ty.is_number() => numbers.extend(turned.iter().map(|c| (c.0, f.ty))),
                _ => {}
            }
        }
        Ok(Reading {
            t, format: *format, places, turned, sums: Sums::new(numbers.len()), numbers, traits, head: head.clone(), trims: trims(t, head, format),
            is_list: untidy::is_list(head, format.separator), odd: BTreeMap::new(), left_out: Vec::new(), kept: Vec::new(), bad: Vec::new(),
        })
    }

    pub fn line(&mut self, mut r: Record, each: &mut dyn FnMut(Vec<Value>) -> Result<(), String>) -> Result<(), String> {
        let (t, format) = (self.t, &self.format);
        // A list has its title on each page.
        if untidy::is_rule(&r) || self.is_list && r.values.len() == 1 || untidy::is_head(&r, &self.head) {
            return Ok(());
        }
        // Each sheet counts its lines anew.
        let sheet = r.values.last().filter(|_| !t.part.more.is_empty()).map_or(String::new(), |s| format!(" (Blatt '{s}')"));
        if r.values.len() != self.head.values.len() {
            let reason = format!("{} Werte statt {}{}", r.values.len(), self.head.values.len(), sheet);
            if !untidy::fit(&mut r, &self.head) {
                return keep(&mut self.bad, Bad { line: r.line, column: String::new(), value: String::new(), reason });
            }
        }
        if self.trims {
            r.values.iter_mut().filter(|v| v.trim().len() < v.len()).for_each(|v| *v = v.trim().into());
        }
        let said = if t.sums == SumLines::Keep { None } else { r.values.iter().find_map(|v| Some((Said::of(v)?, v.as_str()))) };
        // Where a sum says what it is, there need not be a number.
        let unread = |i: usize| said.is_some_and(|(_, v)| v == r.values[i]);
        let wrong = |f: &Field, i: usize, heading: &str| {
            let reason = match r.note(i) {
                Some(Note::Uncomputed) => "hier steht eine Formel, deren Ergebnis nicht in der Datei steht. Öffne sie in Excel und speichere sie".into(),
                Some(Note::Unclear) => "steht dort als Text und kann zwei Zahlen bedeuten, weil nichts sagt, ob Punkt oder Komma das Dezimalzeichen ist. Mach in Excel eine Zahl daraus".into(),
                _ => format!("ist kein Wert vom Typ {}", f.ty.name()),
            };
            Bad { line: r.line, column: heading.into(), value: short(&r.values[i]), reason: reason + &sheet }
        };
        let read = |f: &Field, i: usize, heading: &str| {
            let of = |format: &Format| value(&r.values[i], f.ty, format).ok_or_else(|| wrong(f, i, heading));
            match r.note(i).filter(|_| !r.notes.is_empty()) {
                Some(Note::Uncomputed) => Err(wrong(f, i, heading)),
                Some(Note::Unclear) if f.ty.is_number() => Err(wrong(f, i, heading)),
                Some(Note::Decimal(decimal)) => of(&Format { decimal, ..*format }),
                _ => of(format),
            }
        };
        // What all rows of this line share is read, and found to be wrong, only once.
        let mut failed = None;
        let shared = |(f, p): (&Field, &Place)| match p {
            Place::Column(i) => read(f, *i, &f.heading).or_else(|b| {
                if !unread(*i) {
                    return Err(b);
                }
                failed = Some(b);
                Ok(Value::Null)
            }),
            Place::Fixed(v) => Ok(v.clone()),
            Place::Meaning | Place::Cell => Ok(Value::Null),
        };
        let shared: Vec<Value> = match t.fields.iter().zip(&self.places).map(shared).collect() {
            Ok(row) => row,
            Err(b) => return keep(&mut self.bad, b),
        };
        let cell = self.places.iter().position(|p| matches!(p, Place::Cell));
        let cells: Vec<Result<Value, Bad>> = match cell {
            Some(c) => self.turned.iter().map(|(i, heading, _)| read(&t.fields[c], *i, heading)).collect(),
            None => Vec::new(),
        };

        if t.sums != SumLines::Keep && !self.numbers.is_empty() {
            let numbers = self.places.iter().zip(&t.fields).enumerate().flat_map(|(n, (p, f))| {
                let values: Vec<Option<&Value>> = match p {
                    Place::Column(_) if f.ty.is_number() => vec![Some(&shared[n])],
                    Place::Cell if f.ty.is_number() => cells.iter().map(|c| c.as_ref().ok()).collect(),
                    _ => Vec::new(),
                };
                values.into_iter().map(|v| untidy::units(v?, f.ty.meaning))
            });
            let empty = self.traits.iter().filter(|i| r.values[**i].trim().is_empty()).count();
            let line = Line { line: r.line, said, numbers: numbers.collect(), traits: self.traits.len(), empty };
            let verdict = self.sums.look(&line);
            let found = || Found { line: r.line, label: said.map(|s| s.1.trim().into()) };
            match (verdict, t.sums) {
                (Verdict::Sum, SumLines::LeaveOut) => {
                    self.left_out.push(found());
                    return Ok(());
                }
                // What is said about it waits for the end.
                (Verdict::Claims, SumLines::LeaveOut) => return Ok(()),
                (Verdict::Sum, _) if failed.is_none() => self.kept.push(found()),
                _ => {}
            }
        }
        if let Some(b) = failed {
            return keep(&mut self.bad, b);
        }
        for (i, (f, p)) in t.fields.iter().zip(&self.places).enumerate() {
            if let (DataType::Utf8, Place::Column(at)) = (f.ty.ty, p)
                && let Some(odd) = Odd::of(&r.values[*at])
            {
                self.odd.entry((odd, i)).or_insert_with(|| (0, r.line, short(&r.values[*at]))).0 += 1;
            }
        }
        if cell.is_none() {
            return each(shared);
        }
        for ((_, _, meaning), v) in self.turned.iter().zip(cells) {
            let v = match v {
                Ok(v) => v,
                Err(b) => {
                    keep(&mut self.bad, b)?;
                    continue;
                }
            };
            let mut row = shared.clone();
            for (to, p) in row.iter_mut().zip(&self.places) {
                match p {
                    Place::Meaning => *to = meaning.clone(),
                    Place::Cell => *to = v.clone(),
                    _ => {}
                }
            }
            each(row)?;
        }
        Ok(())
    }

    /// After the last line.
    pub fn finish(mut self) -> Result<Outcome, String> {
        let mut warnings = Vec::new();
        let (sums, others) = self.sums.finish();
        let leave_out = self.t.sums == SumLines::LeaveOut;
        let bad = |f: Found, reason: &str| Bad { line: f.line, column: String::new(), value: String::new(), reason: format!("sie heißt \"{}\", {reason}", short(&f.label.unwrap_or_default())) };
        for (f, exact) in sums {
            if leave_out && exact {
                self.left_out.push(f);
            } else if leave_out {
                keep(&mut self.bad, bad(f, "und ist die Summe der Zeilen darunter. Weglassen kann JSSDB so eine Zeile nur, wenn sie unter den anderen steht. Lösche sie in der Datei"))?;
            } else {
                self.kept.push(f);
            }
        }
        for (f, is_last) in others {
            if leave_out && !self.bad.is_empty() {
                // Without these lines nobody can tell.
                self.left_out.push(f);
            } else if leave_out {
                keep(&mut self.bad, bad(f, "ist aber nicht die Summe der anderen Zeilen. Fehlen welche, oder ist es keine Summe? Dann gehört 'summenzeilen: behalten' in die Tabelle"))?;
            } else if is_last {
                self.kept.push(f);
            }
        }
        self.kept.sort_by_key(|f| f.line);
        for ((odd, field), (count, line, first)) in self.odd {
            let more = if count > 1 { format!(" und in {} weiteren", count - 1) } else { String::new() };
            warnings.push(odd.says(&self.t.fields[field].heading, &format!("\"{first}\" in Zeile {line}{more}")));
        }
        Ok(Outcome { bad: self.bad, warnings, left_out: self.left_out.iter().map(|f| f.line).collect(), kept: self.kept })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_dates_as_people_write_them() {
        let german = Format { decimal: ',', date: DateFormat::German, ..Format::default() };
        let d = Type::decimal(2);
        for (s, ty, want) in [
            ("1.234,5", d, Some(Value::Int64(123_450))),
            ("-0,07", d, Some(Value::Int64(-7))),
            ("1.23,5", d, None),
            ("1234.567", d, None),
            ("1,234", d, None),
            ("1.234", Type::INTEGER, Some(Value::Int64(1234))),
            ("", d, Some(Value::Null)),
            ("1.2.2027", Type::DATE, Some(Value::Int64(time::parse_date("2027-02-01").unwrap()))),
            ("31.02.2027", Type::DATE, None),
            ("01.02.27", Type::DATE, None),
            ("1,5e3", Type::FLOAT, Some(Value::Float64(1500.0))),
            ("inf", Type::FLOAT, None),
            ("Ja", Type::BOOL, Some(Value::Bool(true))),
            (" x ", Type::TEXT, Some(Value::Utf8(" x ".into()))),
        ] {
            assert_eq!(value(s, ty, &german), want, "{s:?}");
        }
        assert_eq!(DateFormat::Iso.parse("20270131"), DateFormat::Iso.parse("2027-01-31"));
        assert_eq!((DateFormat::Iso.parse("20270231"), DateFormat::Iso.parse("2027013")), (None, None));
        assert_eq!(value("00000000", Type::DATE, &Format::default()), Some(Value::Null));
        assert!(matches!(value("99991231", Type::DATE, &Format::default()), Some(Value::Int64(_))));
        assert_eq!(DateFormat::MonthFirst.parse("2/1/2027"), DateFormat::DayFirst.parse("1/2/2027"));
        let first = time::parse_date("2027-02-01");
        for (format, s, want) in [
            (DateFormat::GermanMonth, "02.2027", first), (DateFormat::SlashMonth, "02/2027", first), (DateFormat::IsoMonth, "2027-02", first),
            (DateFormat::GermanMonth, "13.2027", None), (DateFormat::GermanMonth, "2.2027", None), (DateFormat::GermanMonth, "01.02.2027", None),
            (DateFormat::IsoMonth, "2027-02-01", None), (DateFormat::Iso, "2027-02", None),
        ] {
            assert_eq!(format.parse(s), want, "{s:?}");
        }
    }

    #[test]
    fn one_line_cannot_take_all_memory() {
        let all = |text: &str| records(text, ',').map(|r| r.len());
        assert_eq!(all(&format!("a{}\nb\n", ",".repeat(MAX_FIELDS - 1))), Ok(2));
        assert!(all(&format!("a\nb{}", ",".repeat(MAX_FIELDS))).unwrap_err().starts_with("Zeile 2: sie hat mehr als 16384"));
        let long = "x".repeat(MAX_LINE / 2);
        assert_eq!(all(&format!("{long}\n{long}\n{long}\n")), Ok(3));
        assert!(all(&format!("\"{long}{long}")).unwrap_err().contains("Anführungszeichen"));
        assert_eq!((short("äb"), short(&"ä".repeat(500)).chars().count()), ("äb".into(), 201));
    }

    #[test]
    fn records_keep_quotes_and_lines() {
        let r = records("a;b\r\n\"x;\"\"\ny\";2\n\n;;\n3;", ';').unwrap();
        let lines: Vec<_> = r.iter().map(|r| (r.line, r.values.clone())).collect();
        let v = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        assert_eq!(lines, [(1, v("a", "b")), (2, v("x;\"\ny", "2")), (6, v("3", ""))]);
        assert!(records("\"a", ';').is_err());
        assert!(records("\"a\"b", ';').is_err());
    }

    #[test]
    fn a_file_in_pieces_is_the_same_as_in_one() {
        for text in ["\u{feff}a;b\r\n\"x;\"\"\ny\";€\n\n;;\n3;", "ä\"\"\n\"\"\"\"\"\";\"\"\r\n\"b\"", "a;\"b", "\"a\"b", "\r\r\nx\r"] {
            let whole = records(&decode(text.as_bytes(), false).unwrap(), ';');
            for size in 1..9 {
                let (mut out, mut d, mut s) = (Vec::new(), Decoder::new(false), Splitter::new(';'));
                let mut each = |r| {
                    out.push(r);
                    Ok(())
                };
                let mut pieces = text.as_bytes().chunks(size).chain([&[][..]]);
                let done = pieces.try_for_each(|p| s.feed(&d.decode(p, p.is_empty()).unwrap(), &mut each));
                let done = done.and_then(|()| s.finish(&mut each));
                assert_eq!(done.map(|()| out), whole, "{text:?} {size}");
            }
        }
        assert!(Decoder::new(false).decode(b"a\xc3", true).is_err());
        assert!(Decoder::new(false).decode(b"\xffab", false).is_err());
    }

    #[test]
    fn old_character_sets_are_read_if_named() {
        let bytes = b"Stra\xdfe \x80";
        assert!(decode(bytes, false).unwrap_err().contains("windows-1252"));
        assert_eq!(decode(bytes, true).unwrap(), "Straße €");
    }
}
