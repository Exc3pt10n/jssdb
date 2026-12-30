//! CSV loading. The input is cut into chunks of whole records, which are parsed
//! straight into typed column parts on all threads and joined at the end. Only
//! finding the cuts needs a single pass in order, because of quoted line breaks.

use crate::append::push_bits;
use crate::{Bits, Column, ColumnData, Table, parallel};
use jssdb_types::{DataType, Error, Field, Meaning, Result, Schema, time};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};

/// Small enough for a core's own cache, large enough to make cutting cheap.
const CHUNK_BYTES: usize = 1 << 20;

/// `read_csv` for text in memory.
pub fn load_csv(text: &str) -> Result<Table> {
    read_csv(text.as_bytes())
}

/// Load CSV whose header is `name:type` or `name:type?` (nullable). An empty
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
    let mut chunks = Chunks { input, size: chunk_bytes.max(1), rest: Vec::new(), ended: false };
    let first = chunks.next().unwrap_or(Ok(Vec::new())).map_err(unreadable)?;
    let mut records = Records::new(&first);
    let fields = header(&mut records).map_err(|m| bad_record(1, m))?;
    let body = first[records.at..].to_vec();

    let threads = if chunks.ended { 1 } else { threads };
    let failed = AtomicBool::new(false);
    // Chunks are taken in order and always finished, so the first error in the
    // file is found even if a later one stops the reading.
    let chunks = std::iter::once(Ok(body)).chain(chunks).take_while(|_| !failed.load(Ordering::Relaxed));
    let parsed = parallel::map(chunks, threads, |chunk| {
        let parsed = chunk.map(|c| parse(&c, &fields));
        if !matches!(parsed, Ok(Ok(_))) {
            failed.store(true, Ordering::Relaxed);
        }
        parsed
    });

    let mut columns: Vec<Vec<Part>> = fields.iter().map(|_| Vec::with_capacity(parsed.len())).collect();
    let mut rows = 0;
    for chunk in parsed {
        let parts = chunk.map_err(unreadable)?.map_err(|(row, m)| bad_record(rows + row + 2, m))?;
        rows += parts[0].len;
        columns.iter_mut().zip(parts).for_each(|(c, p)| c.push(p));
    }
    let columns = parallel::map(columns.into_iter(), threads.min(fields.len()), join);
    Table::new(Schema::new(fields), columns)
}

fn unreadable(e: io::Error) -> Error {
    Error::Storage(format!("cannot read csv: {e}"))
}

fn bad_record(number: usize, message: String) -> Error {
    Error::Storage(format!("csv record {number}: {message}"))
}

fn header(records: &mut Records) -> std::result::Result<Vec<Field>, String> {
    if !records.next()? {
        return Err("missing header".into());
    }
    let field = |s: &Span| {
        let h = s.text(records.text);
        let (name, ty) = h.rsplit_once(':').ok_or_else(|| format!("'{h}' lacks a type"))?;
        let (ty, nullable) = ty.strip_suffix('?').map_or((ty, false), |t| (t, true));
        let (ty, meaning) = Meaning::parse_type(ty).ok_or_else(|| format!("unknown type '{ty}'"))?;
        Ok(Field::new(name, ty, nullable).meaning(meaning))
    };
    records.spans.iter().map(field).collect()
}

/// Cuts the input into pieces of about `size` bytes that end where a record ends.
struct Chunks<R> {
    input: R,
    size: usize,
    /// Read, but not part of a chunk yet.
    rest: Vec<u8>,
    ended: bool,
}

impl<R: Read> Iterator for Chunks<R> {
    type Item = io::Result<Vec<u8>>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut chunk = std::mem::take(&mut self.rest);
        let mut cut = Cut::default();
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
#[derive(Default)]
struct Cut {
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
                self.quoted = q == 0 || matches!(bytes[q - 1], b',' | b'\n');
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
    /// The input goes on after `text`, but not as UTF-8.
    invalid: bool,
    at: usize,
    /// Fields of the current record.
    spans: Vec<Span>,
}

impl<'a> Records<'a> {
    fn new(bytes: &'a [u8]) -> Records<'a> {
        let (text, invalid) = match std::str::from_utf8(bytes) {
            Ok(t) => (t, false),
            Err(e) => (std::str::from_utf8(&bytes[..e.valid_up_to()]).expect("checked"), true),
        };
        Records { text, invalid, at: 0, spans: Vec::new() }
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
                let special = |b: &u8| matches!(b, b',' | b'\n' | b'\r');
                self.at = bytes[start..].iter().position(special).map_or(bytes.len(), |n| start + n);
                self.at
            };
            self.spans.push(Span { start, end, quoted, escaped });
            let line_break = match &bytes[self.at..] {
                [] => return Ok(false),
                [b',', ..] => {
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

/// The values of one column in one chunk.
struct Part {
    data: ColumnData,
    validity: Bits,
    nulls: bool,
    len: usize,
}

impl Part {
    fn new(ty: DataType) -> Part {
        Part { data: ColumnData::empty(ty), validity: vec![], nulls: false, len: 0 }
    }

    fn push(&mut self, field: &Field, span: &Span, text: &str) -> std::result::Result<(), String> {
        let (word, bit) = (self.len / 64, self.len % 64);
        if bit == 0 {
            self.validity.push(0);
            if let ColumnData::Bool(b) = &mut self.data {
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
        if let ColumnData::Utf8 { offsets, bytes } = &mut self.data {
            bytes.push_str(&span.text(text));
            offsets.push(bytes.len());
            return Ok(());
        }
        // Doubled quotes are never part of the types that are left.
        let s = &text[span.start..span.end];
        let ok = match &mut self.data {
            ColumnData::Bool(b) if !null => s.parse().map(|v: bool| b[word] |= u64::from(v) << bit).is_ok(),
            ColumnData::Bool(_) => true,
            ColumnData::Int64(d) if null => push(d, Some(0)),
            ColumnData::Int64(d) => push(d, match field.meaning {
                Meaning::Plain => s.parse().ok(),
                Meaning::Date => time::parse_date(s),
                Meaning::Timestamp => time::parse_timestamp(s),
            }),
            ColumnData::Float64(d) if null => push(d, Some(0.0)),
            ColumnData::Float64(d) => push(d, s.parse().ok()),
            ColumnData::Utf8 { .. } | ColumnData::Dictionary { .. } => unreachable!("handled or never built"),
        };
        if ok { Ok(()) } else { Err(format!("'{}' is not {}", span.text(text), field.type_name())) }
    }

    /// Parts wait for the end of the file, so they should not hold spare memory.
    fn shrink(&mut self) {
        self.validity.shrink_to_fit();
        match &mut self.data {
            ColumnData::Bool(b) => b.shrink_to_fit(),
            ColumnData::Int64(d) => d.shrink_to_fit(),
            ColumnData::Float64(d) => d.shrink_to_fit(),
            ColumnData::Utf8 { offsets, bytes } => {
                offsets.shrink_to_fit();
                bytes.shrink_to_fit();
            }
            ColumnData::Dictionary { .. } => {}
        }
    }
}

fn push<T>(to: &mut Vec<T>, value: Option<T>) -> bool {
    value.map(|v| to.push(v)).is_some()
}

/// Parse whole records, one part per column. Errors carry the row within the chunk.
fn parse(chunk: &[u8], fields: &[Field]) -> std::result::Result<Vec<Part>, (usize, String)> {
    let mut parts: Vec<Part> = fields.iter().map(|f| Part::new(f.ty)).collect();
    let mut records = Records::new(chunk);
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
    parts.iter_mut().for_each(Part::shrink);
    Ok(parts)
}

/// Join the parts of one column, freeing each as soon as it is copied.
fn join(mut parts: Vec<Part>) -> Column {
    if parts.len() == 1 {
        let p = parts.remove(0);
        return Column::assemble(p.data, p.nulls.then_some(p.validity), p.len);
    }
    let rows: usize = parts.iter().map(|p| p.len).sum();
    let nulls = parts.iter().any(|p| p.nulls);
    let text = |p: &Part| if let ColumnData::Utf8 { bytes, .. } = &p.data { bytes.len() } else { 0 };
    let text: usize = parts.iter().map(text).sum();
    let mut data = ColumnData::empty(parts[0].data.data_type());
    match &mut data {
        ColumnData::Bool(b) => b.reserve_exact(rows.div_ceil(64)),
        ColumnData::Int64(d) => d.reserve_exact(rows),
        ColumnData::Float64(d) => d.reserve_exact(rows),
        ColumnData::Utf8 { offsets, bytes } => {
            offsets.reserve_exact(rows);
            bytes.reserve_exact(text);
        }
        ColumnData::Dictionary { .. } => {}
    }
    let (mut validity, mut len) = (Bits::with_capacity(if nulls { rows.div_ceil(64) } else { 0 }), 0);
    for p in parts {
        if nulls {
            push_bits(&mut validity, len, &p.validity, p.len);
        }
        match (&mut data, p.data) {
            (ColumnData::Bool(a), ColumnData::Bool(b)) => push_bits(a, len, &b, p.len),
            (ColumnData::Int64(a), ColumnData::Int64(b)) => a.extend(b),
            (ColumnData::Float64(a), ColumnData::Float64(b)) => a.extend(b),
            (ColumnData::Utf8 { offsets, bytes }, ColumnData::Utf8 { offsets: o, bytes: b }) => {
                let base = bytes.len();
                offsets.extend(o[1..].iter().map(|o| base + o));
                bytes.push_str(&b);
            }
            _ => unreachable!("parts of a column have one type"),
        }
        len += p.len;
    }
    Column::assemble(data, nulls.then_some(validity), len)
}
