//! Messages of the PostgreSQL protocol, version 3. After the first one, each begins with a byte that
//! names its kind and four bytes with its length.

use crate::protocol::Failure;
use crate::{Input, Shared};
use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Instant;

/// PostgreSQL has the same limit. What a browser sends for a web page never gets past it: read as a length,
/// the beginning of HTTP, TLS or TURN is far larger.
const MAX_START: usize = 10_000;

/// An error as the client gets to see it.
#[derive(Debug)]
pub struct Problem {
    /// SQLSTATE.
    pub state: &'static str,
    pub message: String,
    pub hint: Option<&'static str>,
    /// Byte offset into the statement.
    pub offset: Option<usize>,
}

pub type Res<T> = Result<T, Problem>;

impl Problem {
    pub fn new(state: &'static str, message: impl Into<String>) -> Problem {
        Problem { state, message: message.into(), hint: None, offset: None }
    }
    pub fn unsupported(message: impl Into<String>) -> Problem {
        Problem::new("0A000", message)
    }
}

pub fn fail<T>(state: &'static str, message: impl Into<String>) -> Res<T> {
    Err(Problem::new(state, message))
}

impl From<Failure> for Problem {
    fn from(f: Failure) -> Problem {
        let state = match f.code {
            "sql" | "plan" => "42601",
            "read-only" => "25006",
            "storage" => "58030",
            "file" => "22P04",
            "conflict" => "40001",
            "aborted" => "25P02",
            "transaction" => "25P01",
            "limit" => "54000",
            "timeout" | "cancelled" => "57014",
            "shutdown" => "57P01",
            "execution" if f.message.contains("' is no ") => "22P02",
            "execution" if f.message.contains("division by zero") => "22012",
            "execution" if f.message.contains("overflow") => "22003",
            "execution" if f.message.contains("resource limit") => "53200",
            "execution" if f.message.contains("NULL in non-nullable") => "23502",
            "execution" if f.message.contains("violates the check constraint") => "23514",
            "execution" if f.message.contains("violates the unique constraint") || f.message.contains("violates the primary key") => "23505",
            "execution" if f.message.contains("violates the foreign key") => "23503",
            "execution" if f.message.contains("would break the foreign key") || f.message.contains("write CASCADE") || f.message.contains("would break a view") => "2BP01",
            "execution" => "22000",
            _ => "XX000",
        };
        let message = match f.code {
            // Here it can also have been a request to cancel.
            "cancelled" => "the statement was cancelled".into(),
            _ => f.message,
        };
        Problem::new(state, message)
    }
}

impl From<jssdb_sql::SqlError> for Problem {
    fn from(e: jssdb_sql::SqlError) -> Problem {
        use jssdb_sql::ErrorKind::*;
        let state = match e.kind {
            Syntax => "42601",
            Unsupported => "0A000",
            TooLarge => "54000",
            // Programs look for these.
            Semantic if e.message.starts_with("unknown table") || e.message.starts_with("unknown view") => "42P01",
            Semantic if e.message.starts_with("unknown column") => "42703",
            Semantic if (e.message.starts_with("table '") || e.message.starts_with("view '")) && e.message.ends_with("' exists") => "42P07",
            Semantic if e.message.contains("needs a value, since it cannot be NULL") => "23502",
            Semantic if e.message.contains("write CASCADE") => "2BP01",
            Semantic if e.message.contains("' is a view") || e.message.contains("' is a table") => "42809",
            Semantic => "42000",
        };
        let message = if e.kind == Unsupported { format!("not supported: {}", e.message) } else { e.message };
        Problem { offset: Some(e.offset), ..Problem::new(state, message) }
    }
}

/// The client's side. What has arrived is read at once, so that nothing left in the socket hides that the
/// client has closed it while its query runs.
pub struct Reader<'a> {
    stream: &'a TcpStream,
    shared: &'a Shared,
    buf: Vec<u8>,
    at: usize,
}

pub struct Message {
    pub kind: u8,
    pub body: Vec<u8>,
}

impl<'a> Reader<'a> {
    pub fn new(stream: &'a TcpStream, shared: &'a Shared) -> Self {
        Reader { stream, shared, buf: vec![], at: 0 }
    }

    /// The next `n` bytes, or `None` if the client has closed the connection before the first.
    fn take(&mut self, n: usize, end: Option<Instant>) -> io::Result<Option<Vec<u8>>> {
        while self.buf.len() - self.at < n {
            self.buf.drain(..self.at);
            self.at = 0;
            let mut chunk = [0; 16 * 1024];
            let got = Input { stream: self.stream, end, shared: self.shared }.read(&mut chunk)?;
            if got == 0 {
                return if self.buf.is_empty() { Ok(None) } else { Err(ErrorKind::UnexpectedEof.into()) };
            }
            self.buf.extend_from_slice(&chunk[..got]);
        }
        let taken = self.buf[self.at..self.at + n].to_vec();
        self.at += n;
        Ok(Some(taken))
    }

    fn body(&mut self, len: usize, end: Option<Instant>) -> io::Result<Vec<u8>> {
        self.take(len, end)?.ok_or(ErrorKind::UnexpectedEof.into())
    }

    /// The first message, which has no kind. `None` if this is not PostgreSQL's protocol.
    pub fn start(&mut self, end: Instant) -> io::Result<Option<Vec<u8>>> {
        let Some(len) = self.take(4, Some(end))? else { return Ok(None) };
        let len = u32::from_be_bytes(len.try_into().expect("four bytes")) as usize;
        if !(8..=MAX_START).contains(&len) {
            return Ok(None);
        }
        self.body(len - 4, Some(end)).map(Some)
    }

    /// The next message; an idle client may take as long as it likes to begin one. `None` at the end. An inner
    /// error means that the rest cannot be understood.
    pub fn message(&mut self) -> io::Result<Option<Res<Message>>> {
        let Some(kind) = self.take(1, None)? else { return Ok(None) };
        let end = Some(Instant::now() + self.shared.options.read_timeout);
        let len = u32::from_be_bytes(self.body(4, end)?.try_into().expect("four bytes")) as usize;
        let max = self.shared.options.max_request_bytes;
        let Some(len) = len.checked_sub(4) else {
            return Ok(Some(fail("08P01", "a message with an impossible length")));
        };
        if len > max {
            return Ok(Some(fail("54000", format!("a message may have at most {max} bytes"))));
        }
        Ok(Some(Ok(Message { kind: kind[0], body: self.body(len, end)? })))
    }

    /// Whether the next message is of this kind. It stays the next one.
    pub fn next_is(&mut self, kind: u8) -> io::Result<bool> {
        let Some(k) = self.take(1, None)? else { return Ok(false) };
        self.at -= 1;
        Ok(k[0] == kind)
    }
}

/// Reads the fields of a message.
pub struct Fields<'a>(pub &'a [u8]);

impl<'a> Fields<'a> {
    pub fn bytes(&mut self, n: usize) -> Res<&'a [u8]> {
        let Some((a, b)) = self.0.split_at_checked(n) else { return fail("08P01", "a message ends too early") };
        self.0 = b;
        Ok(a)
    }
    pub fn u8(&mut self) -> Res<u8> {
        Ok(self.bytes(1)?[0])
    }
    pub fn i16(&mut self) -> Res<i16> {
        Ok(i16::from_be_bytes(self.bytes(2)?.try_into().expect("two bytes")))
    }
    pub fn i32(&mut self) -> Res<i32> {
        Ok(i32::from_be_bytes(self.bytes(4)?.try_into().expect("four bytes")))
    }
    /// Text up to a zero byte.
    pub fn text(&mut self) -> Res<&'a str> {
        let Some(n) = self.0.iter().position(|b| *b == 0) else { return fail("08P01", "a text without its end") };
        let s = self.bytes(n)?;
        self.bytes(1)?;
        std::str::from_utf8(s).map_err(|_| Problem::new("22021", "text that is not UTF-8"))
    }
    /// A number of things, and those things.
    pub fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Res<T>) -> Res<Vec<T>> {
        let n = self.i16()? as u16;
        (0..n).map(|_| f(self)).collect()
    }
}

/// Collects one message for the client.
pub struct Reply(Vec<u8>);

impl Reply {
    pub fn new(kind: u8) -> Reply {
        Reply(vec![kind, 0, 0, 0, 0])
    }
    pub fn u8(mut self, v: u8) -> Reply {
        self.0.push(v);
        self
    }
    pub fn i16(mut self, v: i16) -> Reply {
        self.0.extend(v.to_be_bytes());
        self
    }
    pub fn i32(mut self, v: i32) -> Reply {
        self.0.extend(v.to_be_bytes());
        self
    }
    /// A zero byte would end the text early.
    pub fn text(mut self, s: &str) -> Reply {
        self.0.extend(s.bytes().filter(|b| *b != 0));
        self.0.push(0);
        self
    }
    /// A value with its length, which `write` appends unless it is NULL.
    pub fn value(&mut self, write: impl FnOnce(&mut Vec<u8>) -> Res<bool>) -> Res<()> {
        let at = self.0.len();
        self.0.extend([0; 4]);
        let len = if write(&mut self.0)? { (self.0.len() - at - 4) as i32 } else { -1 };
        self.0[at..at + 4].copy_from_slice(&len.to_be_bytes());
        Ok(())
    }
    pub fn send(mut self, out: &mut impl Write) -> io::Result<()> {
        let len = u32::try_from(self.0.len() - 1).map_err(|_| ErrorKind::InvalidData)?;
        self.0[1..5].copy_from_slice(&len.to_be_bytes());
        out.write_all(&self.0)
    }
}

/// `sql` is the statement that `Problem::offset` refers to, and `before` the number of characters in front of it.
pub fn send_problem(out: &mut impl Write, severity: &str, p: &Problem, sql: &str, before: usize) -> io::Result<()> {
    let mut r = Reply::new(b'E').u8(b'S').text(severity).u8(b'V').text(severity).u8(b'C').text(p.state);
    r = r.u8(b'M').text(&p.message);
    if let Some(h) = p.hint {
        r = r.u8(b'H').text(h);
    }
    if let Some(at) = p.offset.and_then(|o| sql.get(..o)) {
        r = r.u8(b'P').text(&(before + at.chars().count() + 1).to_string());
    }
    r.u8(0).send(out)
}
