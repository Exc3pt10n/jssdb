//! CSV loading. The input is cut into chunks of whole records, which are parsed
//! straight into typed column parts on all threads and joined at the end. Only
//! finding the cuts needs a single pass in order, because of quoted line breaks.

use crate::chunks::{Chunk, Plain};
use crate::{Part, Room, Spool, Table, parallel};
use jssdb_types::{Error, Field, Meaning, Result, Schema, long};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};

/// Small enough for a core's own cache, large enough to make cutting cheap.
const CHUNK_BYTES: usize = 1 << 20;
/// UTF-8 byte order mark, which Excel writes.
const BOM: &[u8] = "\u{feff}".as_bytes();

/// `read_csv` for text in memory.
pub fn load_csv(text: &str) -> Result<Table> {
    read_csv(text.as_bytes())
}

/// Load CSV whose header is `name:type` or `name:type?` (nullable). As it
/// contains a comma, `"price:decimal(15,2)"` needs quotes. An empty
/// unquoted field is NULL; `""` is the empty string.
///
/// Besides the table, this holds about 1 MiB of input per thread, or twice the
/// longest record if that is more.
pub fn read_csv(input: impl Read + Send) -> Result<Table> {
    read_csv_with(input, CHUNK_BYTES, parallel::available())
}

/// `read_csv` with a chosen chunk size and thread count, neither of which
/// affects the result.
#[doc(hidden)]
pub fn read_csv_with(input: impl Read + Send, chunk_bytes: usize, threads: usize) -> Result<Table> {
    load(input, chunk_bytes, threads, &CsvOptions::default(), Room::default())
}

/// `read_csv_in` with a chosen chunk size and thread count.
#[doc(hidden)]
pub fn read_csv_as_with(input: impl Read + Send, chunk_bytes: usize, threads: usize, options: &CsvOptions, room: Room) -> Result<Table> {
    load(input, chunk_bytes, threads, options, room)
}

/// How a CSV file is written, and what its columns are.
#[derive(Clone, Copy, Debug)]
pub struct CsvOptions<'a> {
    /// An ASCII character other than a quote or a line break.
    pub delimiter: u8,
    /// Without a header, the columns are all of `types` in their order.
    pub header: bool,
    /// Gives the types by name, so that the header needs none. The header may name some of
    /// these columns in any order. If it says a type, too, that must be the same.
    pub types: Option<&'a Schema>,
}

impl Default for CsvOptions<'_> {
    fn default() -> Self {
        CsvOptions { delimiter: b',', header: true, types: None }
    }
}

/// `read_csv` for other kinds of CSV. The table has the columns that the file has. A byte order
/// mark at the beginning is skipped.
pub fn read_csv_as(input: impl Read + Send, options: &CsvOptions) -> Result<Table> {
    read_csv_in(input, options, Room::default())
}

/// `read_csv_as`, but what there is no room for in memory goes to a temporary file. The columns of the table then stay there.
pub fn read_csv_in(input: impl Read + Send, options: &CsvOptions, room: Room) -> Result<Table> {
    if !options.delimiter.is_ascii() || matches!(options.delimiter, b'"' | b'\n' | b'\r') {
        return Err(Error::Storage("this character cannot separate csv fields".into()));
    }
    load(input, CHUNK_BYTES, parallel::available(), options, room)
}

fn load(input: impl Read + Send, chunk_bytes: usize, threads: usize, options: &CsvOptions, room: Room) -> Result<Table> {
    let delimiter = options.delimiter;
    let mut chunks = Chunks { input, size: chunk_bytes.max(1), delimiter, rest: Vec::new(), ended: false };
    let mut first = chunks.next().unwrap_or(Ok(Vec::new())).map_err(unreadable)?;
    if first.starts_with(BOM) {
        first.drain(..BOM.len());
    }
    let mut records = Records::new(&first, delimiter);
    let headers = usize::from(options.header);
    let fields = match (options.header, options.types) {
        (true, types) => header(&mut records, types).map_err(|m| bad_record(1, m))?,
        (false, Some(types)) => types.fields.clone(),
        (false, None) => return Err(Error::Storage("a csv file without a header needs a table that gives the types".into())),
    };
    let body = first[records.at..].to_vec();

    let threads = if chunks.ended { 1 } else { threads };
    let (failed, spool) = (AtomicBool::new(false), Spool::new(room));
    // Chunks are taken in order and always finished, so the first error in the
    // file is found even if a later one stops the reading.
    let chunks = std::iter::once(Ok(body)).chain(chunks).take_while(|_| !failed.load(Ordering::Relaxed));
    let parsed = parallel::map(chunks, threads, |chunk| {
        let parsed = chunk.map(|c| {
            let parts = parse(&c, &fields, delimiter)?;
            let rows = parts[0].len;
            Ok((rows, parts.into_iter().map(|p| spool.put(p)).collect::<Result<Vec<_>>>()))
        });
        if !matches!(parsed, Ok(Ok((_, Ok(_))))) {
            failed.store(true, Ordering::Relaxed);
        }
        parsed
    });

    let mut columns: Vec<Vec<Part>> = fields.iter().map(|_| Vec::with_capacity(parsed.len())).collect();
    let mut rows = 0;
    for chunk in parsed {
        let (n, parts) = chunk.map_err(unreadable)?.map_err(|(row, m)| bad_record(rows + row + 1 + headers, m))?;
        rows += n;
        columns.iter_mut().zip(parts?).for_each(|(c, p)| c.push(p));
    }
    spool.table(fields, columns, threads)
}

fn unreadable(e: io::Error) -> Error {
    Error::Storage(format!("cannot read csv: {e}"))
}

fn bad_record(number: usize, message: String) -> Error {
    Error::Storage(format!("csv record {number}: {message}"))
}

fn header(records: &mut Records, types: Option<&Schema>) -> std::result::Result<Vec<Field>, String> {
    if !records.next()? {
        return Err("missing header".into());
    }
    let field = |s: &Span| {
        let h = s.text(records.text);
        if let Some(types) = types {
            return typed(&h, types);
        }
        let (name, ty) = h.rsplit_once(':').ok_or_else(|| format!("'{h}' lacks a type"))?;
        let (ty, nullable) = ty.strip_suffix('?').map_or((ty, false), |t| (t, true));
        let (ty, meaning) = Meaning::parse_type(ty).ok_or_else(|| format!("unknown type '{ty}'"))?;
        Ok(Field::new(name, ty, nullable).meaning(meaning))
    };
    records.spans.iter().map(field).collect()
}

/// The field of `types` that a header without types, or with the same type, names.
fn typed(h: &str, types: &Schema) -> std::result::Result<Field, String> {
    if let Some(i) = types.index_of(h) {
        return Ok(types.fields[i].clone());
    }
    let declared = h.rsplit_once(':').and_then(|(name, ty)| {
        Some((types.index_of(name)?, Meaning::parse_type(ty.strip_suffix('?').unwrap_or(ty))?))
    });
    match declared.map(|(i, ty)| (&types.fields[i], ty)) {
        Some((f, ty)) if ty == (f.ty, f.meaning) => Ok(f.clone()),
        Some((f, _)) => Err(format!("'{h}', but the column of the table is {}", f.type_name())),
        None => Err(format!("the table has no column '{h}'")),
    }
}

/// Cuts the input into pieces of about `size` bytes that end where a record ends.
struct Chunks<R> {
    input: R,
    size: usize,
    delimiter: u8,
    /// Read, but not part of a chunk yet.
    rest: Vec<u8>,
    ended: bool,
}

impl<R: Read> Iterator for Chunks<R> {
    type Item = io::Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut chunk = std::mem::take(&mut self.rest);
        let mut cut = Cut { delimiter: self.delimiter, at: 0, quoted: false, end: 0 };
        while !self.ended {
            // Doubling keeps a very long record from being copied over and over.
            let wanted = self.size.max(chunk.len() * 2) - chunk.len();
            chunk.reserve_exact(wanted);
            match self.input.by_ref().take(wanted as u64).read_to_end(&mut chunk) {
                Ok(n) => self.ended = n < wanted,
                Err(e) => {
                    self.ended = true;
                    return Some(Err(e));
                }
            }
            cut.advance(&chunk);
            if !self.ended && cut.end > 0 {
                self.rest = chunk.split_off(cut.end);
                break;
            }
        }
        (!chunk.is_empty()).then_some(Ok(chunk))
    }
}

/// Finds the end of the last complete record without splitting fields. It agrees
/// with `Records` up to the first malformed record, and nothing after that counts.
struct Cut {
    delimiter: u8,
    at: usize,
    quoted: bool,
    end: usize,
}

impl Cut {
    /// Continue with `bytes`, which must begin with what was passed before.
    fn advance(&mut self, bytes: &[u8]) {
        loop {
            let quote = find(&bytes[self.at..], b'"').map(|q| self.at + q);
            if self.quoted {
                let Some(q) = quote else { break };
                match bytes.get(q + 1) {
                    Some(b'"') => self.at = q + 2,
                    Some(_) => (self.at, self.quoted) = (q + 1, false),
                    // What it means depends on the next byte.
                    None => {
                        self.at = q;
                        return;
                    }
                }
            } else {
                let plain = self.at..quote.unwrap_or(bytes.len());
                if let Some(n) = bytes[plain.clone()].iter().rposition(|b| *b == b'\n') {
                    self.end = plain.start + n + 1;
                }
                let Some(q) = quote else { break };
                // Elsewhere than at the start of a field it is an ordinary character.
                self.quoted = q == 0 || bytes[q - 1] == b'\n' || bytes[q - 1] == self.delimiter;
                self.at = q + 1;
            }
        }
        self.at = bytes.len();
    }
}

fn find(bytes: &[u8], wanted: u8) -> Option<usize> {
    // Without an early exit inside a block, the compiler can use SIMD.
    let without = |b: &&[u8]| !b.iter().fold(false, |found, x| found | (*x == wanted));
    let skipped = bytes.chunks(64).take_while(without).count() * 64;
    Some(skipped + bytes.get(skipped..)?.iter().position(|b| *b == wanted)?)
}

/// Where a field is, without its outer quotes.
struct Span {
    start: usize,
    end: usize,
    quoted: bool,
    /// Contains doubled quotes, which stand for one.
    escaped: bool,
}

impl Span {
    fn text<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        let s = &text[self.start..self.end];
        if self.escaped { s.replace("\"\"", "\"").into() } else { s.into() }
    }
}

struct Records<'a> {
    text: &'a str,
    delimiter: u8,
    /// The input goes on after `text`, but not as UTF-8.
    invalid: bool,
    at: usize,
    /// Fields of the current record.
    spans: Vec<Span>,
}

impl<'a> Records<'a> {
    fn new(bytes: &'a [u8], delimiter: u8) -> Records<'a> {
        let (text, invalid) = match std::str::from_utf8(bytes) {
            Ok(t) => (t, false),
            Err(e) => (std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("checked"), true),
        };
        Records { text, delimiter, invalid, at: 0, spans: Vec::new() }
    }

    /// Go to the next record; false if there is none.
    fn next(&mut self) -> std::result::Result<bool, String> {
        self.spans.clear();
        if self.at == self.text.len() && !self.invalid {
            return Ok(false);
        }
        match self.split() {
            // The record goes on where the text stops being UTF-8.
            Ok(false) | Err(_) if self.invalid && self.at == self.text.len() => Err("not valid UTF-8".into()),
            r => r.map(|_| true),
        }
    }

    /// Find the fields of a record. False if it ends with the text, not with a line break.
    fn split(&mut self) -> std::result::Result<bool, String> {
        let bytes = self.text.as_bytes();
        loop {
            let quoted = bytes.get(self.at) == Some(&b'"');
            let (mut escaped, start) = (false, self.at + usize::from(quoted));
            let end = if quoted {
                let mut from = start;
                loop {
                    let Some(q) = bytes[from..].iter().position(|b| *b == b'"') else {
                        self.at = bytes.len();
                        return Err("unterminated quote".into());
                    };
                    from += q + 1;
                    if bytes.get(from) != Some(&b'"') {
                        break;
                    }
                    escaped = true;
                    from += 1;
                }
                self.at = from;
                from - 1
            } else {
                let special = |b: &u8| *b == self.delimiter || matches!(b, b'\n' | b'\r');
                self.at = bytes[start..].iter().position(special).map_or(bytes.len(), |n| start + n);
                self.at
            };
            self.spans.push(Span { start, end, quoted, escaped });
            let line_break = match &bytes[self.at..] {
                [] => return Ok(false),
                [b, ..] if *b == self.delimiter => {
                    self.at += 1;
                    continue;
                }
                [b'\n', ..] => 1,
                [b'\r', b'\n', ..] => 2,
                [b'\r', ..] if !quoted => return Err("carriage return without line feed".into()),
                _ => return Err("text after closing quote".into()),
            };
            self.at += line_break;
            return Ok(true);
        }
    }
}

impl Chunk {
    fn push(&mut self, field: &Field, span: &Span, text: &str) -> std::result::Result<(), String> {
        let (word, bit) = (self.len / 64, self.len % 64);
        if bit == 0 {
            self.validity.push(0);
            if let Plain::Bool(b) = &mut self.data {
                b.push(0);
            }
        }
        self.len += 1;
        let null = span.start == span.end && !span.quoted;
        if null && !field.nullable {
            return Err(format!("NULL in non-nullable column '{}'", field.name));
        }
        self.nulls |= null;
        self.validity[word] |= u64::from(!null) << bit;
        if let Plain::Utf8 { offsets, bytes } = &mut self.data {
            match field.meaning {
                Meaning::Long(scale) if !null => match long::parse(&span.text(text), scale) {
                    Some(v) => bytes.push_str(&long::encode(v)),
                    None => return Err(format!("'{}' is not {}", span.text(text), field.type_name())),
                },
                _ => bytes.push_str(&span.text(text)),
            }
            offsets.push(bytes.len());
            return Ok(());
        }
        // Doubled quotes are never part of the types that are left.
        let s = &text[span.start..span.end];
        let ok = match &mut self.data {
            Plain::Bool(b) if !null => s.parse().map(|v: bool| b[word] |= u64::from(v) << bit).is_ok(),
            Plain::Bool(_) => true,
            Plain::Int64(d) if null => push(d, Some(0)),
            Plain::Int64(d) => push(d, field.meaning.parse_int(s)),
            Plain::Float64(d) if null => push(d, Some(0.0)),
            Plain::Float64(d) => push(d, s.parse().ok()),
            Plain::Utf8 { .. } => unreachable!("handled"),
        };
        if ok { Ok(()) } else { Err(format!("'{}' is not {}", span.text(text), field.type_name())) }
    }
}

fn push<T>(to: &mut Vec<T>, value: Option<T>) -> bool {
    value.map(|v| to.push(v)).is_some()
}

/// Parse whole records, one part per column. Errors carry the row within the chunk.
fn parse(chunk: &[u8], fields: &[Field], delimiter: u8) -> std::result::Result<Vec<Chunk>, (usize, String)> {
    let mut parts: Vec<Chunk> = fields.iter().map(|f| Chunk::empty(f.ty)).collect();
    let mut records = Records::new(chunk, delimiter);
    let mut row = 0;
    while records.next().map_err(|m| (row, m))? {
        if records.spans.len() != fields.len() {
            return Err((row, format!("{} fields, expected {}", records.spans.len(), fields.len())));
        }
        for ((part, field), span) in parts.iter_mut().zip(fields).zip(&records.spans) {
            part.push(field, span, records.text).map_err(|m| (row, m))?;
        }
        row += 1;
    }
    parts.iter_mut().for_each(Chunk::shrink);
    Ok(parts)
}
