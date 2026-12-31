//! Delivered CSV files as people and programs write them: with German numbers and dates, any
//! separator, and old character sets.

use crate::model::{Field, Table, Type};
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
}

impl DateFormat {
    pub const ALL: [DateFormat; 7] = [
        DateFormat::Iso, DateFormat::German, DateFormat::DayFirst, DateFormat::MonthFirst, DateFormat::GermanMonth, DateFormat::SlashMonth,
        DateFormat::IsoMonth,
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
        }
    }

    /// Whether there are no days in it.
    pub fn is_month(self) -> bool {
        matches!(self, DateFormat::GermanMonth | DateFormat::SlashMonth | DateFormat::IsoMonth)
    }

    /// Days since 1970-01-01.
    pub fn parse(self, s: &str) -> Option<i64> {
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
        let mut parts = s.split(if self == DateFormat::German { '.' } else { '/' });
        let (a, b, year) = (parts.next()?, parts.next()?, parts.next()?);
        let digits = |p: &str, max| p.len() <= max && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
        if parts.next().is_some() || !digits(a, 2) || !digits(b, 2) || year.len() != 4 || !digits(year, 4) {
            return None;
        }
        let (day, month) = if self == DateFormat::MonthFirst { (b, a) } else { (a, b) };
        time::parse_date(&format!("{year}-{month:0>2}-{day:0>2}"))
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

/// The characters of 0x80 to 0x9f. The five unused bytes are control characters.
const WINDOWS: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}', '\u{90}', '‘', '’', '“',
    '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

pub fn decode(bytes: &[u8], latin: bool) -> Result<String, String> {
    if latin {
        let char = |b: &u8| match b {
            0x80..=0x9f => WINDOWS[usize::from(b - 0x80)],
            b => char::from(*b),
        };
        return Ok(bytes.iter().map(char).collect());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "die Datei ist kein UTF-8, vielleicht hilft zeichensatz: windows-1252".to_string())?;
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// One line of the file, which may contain line breaks within quotes.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub line: usize,
    pub values: Vec<String>,
}

/// Split into records. Lines without any content are left out.
pub fn records(text: &str, separator: char) -> Result<Vec<Record>, String> {
    let mut out = Vec::new();
    let (mut line, mut start) = (1, 1);
    let (mut values, mut value, mut quoted) = (Vec::new(), String::new(), false);
    let mut it = text.chars().peekable();
    let mut end = |values: &mut Vec<String>, value: &mut String, line| {
        values.push(std::mem::take(value));
        let values = std::mem::take(values);
        if values.iter().any(|v| !v.is_empty()) {
            out.push(Record { line, values });
        }
    };
    while let Some(c) = it.next() {
        line += usize::from(c == '\n');
        match c {
            '"' if quoted && it.peek() == Some(&'"') => {
                it.next();
                value.push('"');
            }
            '"' if quoted => {
                quoted = false;
                if it.peek().is_some_and(|n| *n != separator && !matches!(n, '\r' | '\n')) {
                    return Err(format!("Zeile {line}: nach einem schließenden Anführungszeichen steht noch Text"));
                }
            }
            c if quoted => value.push(c),
            '"' if value.is_empty() => quoted = true,
            '\r' if it.peek() == Some(&'\n') => {}
            '\n' => {
                end(&mut values, &mut value, start);
                start = line;
            }
            c if c == separator => values.push(std::mem::take(&mut value)),
            c => value.push(c),
        }
    }
    if quoted {
        return Err(format!("Zeile {start}: ein Anführungszeichen wird nicht geschlossen"));
    }
    if !values.is_empty() || !value.is_empty() {
        end(&mut values, &mut value, start);
    }
    Ok(out)
}

/// A number with `.` as decimal point and without separators of thousands.
pub fn plain_number(s: &str, decimal: char) -> Option<String> {
    let group = if decimal == ',' { '.' } else { ',' };
    let (sign, digits) = s.strip_prefix('-').map_or(("", s), |d| ("-", d));
    let (whole, part) = digits.split_once(decimal).map_or((digits, None), |(w, p)| (w, Some(p)));
    let number = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let mut groups = whole.split(group);
    let first = groups.next()?;
    let rest: Vec<&str> = groups.collect();
    let grouped = rest.is_empty() || first.len() <= 3;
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
    // No day in SAP.
    if ty.meaning == Meaning::Date && t == "00000000" {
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

impl std::fmt::Display for Bad {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.column.is_empty() {
            true => write!(f, "Zeile {}: {}", self.line, self.reason),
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

/// The rows of a file with the columns of a table. Further columns in the file are ignored, so
/// that a delivery with a new column still loads. Lines that do not fit come second. `star` is what
/// the `*` in the name of the file stands for.
pub fn read(records: Vec<Record>, format: &Format, t: &Table, star: &str) -> Result<(Vec<Vec<Value>>, Vec<Bad>), String> {
    let mut records = records.into_iter();
    let head = records.next().ok_or("die Datei ist leer")?;
    let column = |heading: &str| {
        let mut found = head.values.iter().enumerate().filter(|(_, h)| h.trim() == heading.trim());
        match (found.next(), found.next()) {
            (Some((i, _)), None) => Ok(i),
            (Some(_), Some(_)) => Err(format!("die Spalte \"{heading}\" kommt in der Datei mehrfach vor")),
            (None, _) => {
                let names: Vec<_> = head.values.iter().map(|h| format!("\"{}\"", h.trim())).collect();
                Err(format!("die Spalte \"{heading}\" fehlt in der Datei. Dort stehen: {}", names.join(", ")))
            }
        }
    };
    let place = |f: &Field| match &t.turn {
        Some(turn) if turn.field == f.name => Ok(Place::Meaning),
        Some(turn) if turn.value == f.name => Ok(Place::Cell),
        _ if f.from_name => {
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
    let (mut rows, mut bad) = (Vec::new(), Vec::new());
    for r in records {
        if r.values.len() != head.values.len() {
            let reason = format!("{} Werte statt {}", r.values.len(), head.values.len());
            bad.push(Bad { line: r.line, column: String::new(), value: String::new(), reason });
            continue;
        }
        let read = |f: &Field, i: usize, heading: &str| {
            let v = &r.values[i];
            value(v, f.ty, format).ok_or_else(|| {
                let reason = format!("ist kein Wert vom Typ {}", f.ty.name());
                Bad { line: r.line, column: heading.into(), value: v.clone(), reason }
            })
        };
        // What all rows of this line share is read, and found to be wrong, only once.
        let shared = |(f, p): (&Field, &Place)| match p {
            Place::Column(i) => read(f, *i, &f.heading),
            Place::Fixed(v) => Ok(v.clone()),
            Place::Meaning | Place::Cell => Ok(Value::Null),
        };
        let shared: Vec<Value> = match t.fields.iter().zip(&places).map(shared).collect() {
            Ok(row) => row,
            Err(b) => {
                bad.push(b);
                continue;
            }
        };
        for (i, heading, meaning) in &turned {
            let mut row = shared.clone();
            let mut wrong = None;
            for (v, (f, p)) in row.iter_mut().zip(t.fields.iter().zip(&places)) {
                match p {
                    Place::Meaning => *v = meaning.clone(),
                    Place::Cell => match read(f, *i, heading) {
                        Ok(cell) => *v = cell,
                        Err(b) => wrong = Some(b),
                    },
                    _ => {}
                }
            }
            match wrong {
                None => rows.push(row),
                Some(b) => bad.push(b),
            }
        }
    }
    Ok((rows, bad))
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
    fn records_keep_quotes_and_lines() {
        let r = records("a;b\r\n\"x;\"\"\ny\";2\n\n;;\n3;", ';').unwrap();
        let lines: Vec<_> = r.iter().map(|r| (r.line, r.values.clone())).collect();
        let v = |a: &str, b: &str| vec![a.to_string(), b.to_string()];
        assert_eq!(lines, [(1, v("a", "b")), (2, v("x;\"\ny", "2")), (6, v("3", ""))]);
        assert!(records("\"a", ';').is_err());
        assert!(records("\"a\"b", ';').is_err());
    }

    #[test]
    fn old_character_sets_are_read_if_named() {
        let bytes = b"Stra\xdfe \x80";
        assert!(decode(bytes, false).unwrap_err().contains("windows-1252"));
        assert_eq!(decode(bytes, true).unwrap(), "Straße €");
    }
}
