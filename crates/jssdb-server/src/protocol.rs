//! Request: `SQL <bytes>\n` or `JQIR <bytes>\n`, then that many bytes.
//! Response: `COLUMNS`, `ROW`* and `END` lines, or one `DONE` or `ERROR` line. Values are
//! escaped, so data never contains a raw tab or line break.

use jssdb_execution::QueryResult;
use jssdb_types::{Meaning, Value};
use std::io::{self, ErrorKind, Read, Write};

pub enum Language {
    Sql,
    Jqir,
}

pub struct Failure {
    pub code: &'static str,
    pub message: String,
}

impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure { code, message: message.into() }
    }
}

const MAX_HEADER: usize = 32;
const MAX_ERROR_CHARS: usize = 1000;

type Request = Result<(Language, Vec<u8>), Failure>;

/// Nothing that a browser sends for a web page is a request: its first line starts with a method, and
/// what follows the space is never a number. The connection must be closed then, since
/// the rest of the input may be chosen by the page.
///
/// `Ok(None)` at a clean end of input. An inner error means that the framing is lost.
pub fn read_request(input: &mut impl Read, max_bytes: usize) -> io::Result<Option<Request>> {
    let mut header = Vec::new();
    loop {
        // Byte by byte, so that nothing of the body is consumed; headers are tiny.
        let mut b = [0];
        match input.read(&mut b) {
            Ok(0) if header.is_empty() => return Ok(None),
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(_) if b[0] == b'\n' => break,
            Ok(_) => header.push(b[0]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
        if header.len() > MAX_HEADER {
            break;
        }
    }
    let Some((language, len)) = parse_header(&header) else {
        return Ok(Some(Err(Failure::new("request", "expected 'SQL <bytes>' or 'JQIR <bytes>'"))));
    };
    if len > max_bytes as u64 {
        let m = format!("a request may have at most {max_bytes} bytes");
        return Ok(Some(Err(Failure::new("too-large", m))));
    }
    // The buffer grows with the data received, not with the announced size.
    let mut body = Vec::new();
    if input.take(len).read_to_end(&mut body)? as u64 != len {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(Ok((language, body))))
}

fn parse_header(header: &[u8]) -> Option<(Language, u64)> {
    let header = std::str::from_utf8(header).ok()?;
    let (word, len) = header.strip_suffix('\r').unwrap_or(header).split_once(' ')?;
    let language = match word {
        "SQL" => Language::Sql,
        "JQIR" => Language::Jqir,
        _ => return None,
    };
    // `parse` alone would accept a plus sign.
    let digits = !len.is_empty() && len.bytes().all(|b| b.is_ascii_digit());
    Some((language, len.parse().ok().filter(|_| digits)?))
}

fn write_escaped(out: &mut impl Write, s: &str) -> io::Result<()> {
    let mut plain = 0;
    for (i, b) in s.bytes().enumerate() {
        let escape: &[u8] = match b {
            b'\\' => b"\\\\",
            b'\t' => b"\\t",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            _ => continue,
        };
        out.write_all(&s.as_bytes()[plain..i])?;
        out.write_all(escape)?;
        plain = i + 1;
    }
    out.write_all(&s.as_bytes()[plain..])
}

pub fn write_error(out: &mut impl Write, code: &str, message: &str) -> io::Result<()> {
    let end = message.char_indices().nth(MAX_ERROR_CHARS).map_or(message.len(), |(i, _)| i);
    let mut line = Vec::new();
    write!(line, "ERROR {code} ")?;
    write_escaped(&mut line, &message[..end])?;
    line.push(b'\n');
    out.write_all(&line)
}

/// The answer to a statement that changes something.
pub fn write_done(out: &mut impl Write, rows: usize, done: &str) -> io::Result<()> {
    writeln!(out, "DONE {rows} {done}")
}

pub fn write_result(out: &mut impl Write, r: &QueryResult) -> io::Result<()> {
    out.write_all(b"COLUMNS")?;
    for (i, f) in r.schema.fields.iter().enumerate() {
        out.write_all(if i == 0 { b" " } else { b"\t" })?;
        write_escaped(out, &f.name)?;
        write!(out, ":{}{}", f.type_name(), if f.nullable { "?" } else { "" })?;
    }
    out.write_all(b"\n")?;
    for row in &r.rows {
        out.write_all(b"ROW")?;
        for (i, (v, f)) in row.iter().zip(&r.schema.fields).enumerate() {
            out.write_all(if i == 0 { b" " } else { b"\t" })?;
            match v {
                // Distinct from the text `\N`, which is written `\\N`.
                Value::Null => out.write_all(b"\\N")?,
                // A long decimal is stored as a text, too.
                Value::Utf8(s) if f.meaning == Meaning::Plain => write_escaped(out, s)?,
                v => out.write_all(f.show(v).as_bytes())?,
            }
        }
        out.write_all(b"\n")?;
    }
    writeln!(out, "END {} {}", r.rows.len(), if r.ordered { "ordered" } else { "unordered" })
}
