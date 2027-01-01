//! As much HTTP as forms in a browser need.

use crate::web::{LOAD, SHIP, UPLOAD};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

const MAX_HEAD: u64 = 16 << 10;
const MAX_BODY: usize = 64 << 10;
/// A whole model.
const MAX_MODEL: usize = 8 << 20;
/// For a whole request, and again for its answer. Otherwise a few slow senders could keep everybody out.
const PATIENCE: Duration = Duration::from_secs(20);

/// A connection that has to be done with reading or writing at some time.
pub struct Hurried<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl<'a> Hurried<'a> {
    pub fn new(stream: &'a TcpStream) -> Hurried<'a> {
        Hurried { stream, until: Instant::now() + PATIENCE }
    }
    pub fn restart(&mut self) {
        self.until = Instant::now() + PATIENCE;
    }
    fn left(&self) -> io::Result<Option<Duration>> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(Some(left)) }
    }
}

impl Read for Hurried<'_> {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(self.left()?)?;
        self.stream.read(to)
    }
}

impl Write for Hurried<'_> {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(self.left()?)?;
        self.stream.write(from)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub struct Request {
    pub method: String,
    pub path: String,
    /// Decoded names and values of the address, then of the body.
    pub values: Vec<(String, String)>,
    /// The body, if it is a file.
    pub file: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
    pub fn cookie(&self, name: &str) -> Option<&str> {
        let pairs = self.header("cookie")?.split(';').filter_map(|p| p.trim().split_once('='));
        pairs.filter(|(n, _)| *n == name).map(|(_, v)| v).next()
    }
    pub fn value(&self, name: &str) -> Option<&str> {
        self.values.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

pub struct Response {
    pub status: &'static str,
    pub kind: &'static str,
    pub body: Vec<u8>,
    /// Name and value of a cookie to keep, or an empty value to forget it.
    pub cookie: Option<(String, String)>,
    /// Whole lines, each with its end.
    pub headers: String,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn decode(s: &str) -> io::Result<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => {
                let mut digit = || bytes.next().and_then(|b| char::from(b).to_digit(16)).ok_or(bad("bad escape"));
                (digit()? * 16 + digit()?) as u8
            }
            b => b,
        });
    }
    String::from_utf8(out).map_err(|_| bad("not UTF-8"))
}

/// A value in an address or a form.
pub fn encode(s: &str) -> String {
    let one = |b: u8| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { char::from(b).to_string() } else { format!("%{b:02X}") };
    s.bytes().map(one).collect()
}

fn form(s: &str) -> io::Result<Vec<(String, String)>> {
    let pair = |p: &str| {
        let (n, v) = p.split_once('=').unwrap_or((p, ""));
        Ok((decode(n)?, decode(v)?))
    };
    s.split('&').filter(|p| !p.is_empty()).map(pair).collect()
}

/// `known` tells whether whoever sends this may send a whole model or a file.
pub fn read(stream: impl Read, known: impl Fn(&Request) -> bool) -> io::Result<Request> {
    let mut input = BufReader::new(stream);
    let mut head = Vec::new();
    let mut limited = (&mut input).take(MAX_HEAD);
    while !head.ends_with(b"\r\n\r\n") {
        if limited.read_until(b'\n', &mut head)? == 0 {
            return Err(bad("head too long or cut off"));
        }
    }
    let head = String::from_utf8(head).map_err(|_| bad("not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some("HTTP/1.1" | "HTTP/1.0"), None) = (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(bad("no HTTP request"));
    };
    let header = |l: &str| l.split_once(':').map(|(n, v)| (n.to_ascii_lowercase(), v.trim().to_string()));
    let headers: Vec<_> = lines.filter_map(header).collect();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut r = Request { method: method.into(), path: decode(path)?, values: Vec::new(), file: Vec::new(), headers };
    if r.header("transfer-encoding").is_some() {
        return Err(bad("transfer encodings are not supported"));
    }
    r.values = form(query)?;
    if let Some(length) = r.header("content-length") {
        let length: usize = length.parse().map_err(|_| bad("bad length"))?;
        if length > MAX_BODY && (length > MAX_MODEL || ![SHIP, LOAD, UPLOAD].contains(&r.path.as_str()) || !known(&r)) {
            return Err(bad("body too long"));
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body)?;
        if [LOAD, UPLOAD].contains(&r.path.as_str()) {
            r.file = body;
            return Ok(r);
        }
        r.values.extend(form(std::str::from_utf8(&body).map_err(|_| bad("not UTF-8"))?)?);
    }
    Ok(r)
}

pub fn write(mut stream: impl Write, r: &Response, encrypted: bool) -> io::Result<()> {
    // Pages run only what this server sends, and no other page can frame them.
    // Scripts cannot read the cookie, and requests from other pages do not carry it.
    let secure = if encrypted { "; Secure" } else { "" };
    let cookie = r.cookie.as_ref().map_or(String::new(), |(n, v)| {
        let end = if v.is_empty() { "; Max-Age=0" } else { "" };
        format!("Set-Cookie: {n}={v}; Path=/; HttpOnly; SameSite=Strict{secure}{end}\r\n")
    });
    let kind = if r.kind.starts_with("text/") && !r.kind.contains("version=") || r.kind == "application/json" { format!("{}; charset=utf-8", r.kind) } else { r.kind.into() };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
         form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\n{cookie}{}\r\n",
        r.status, kind, r.body.len(), r.headers
    );
    stream.write_all(&[head.as_bytes(), &r.body].concat())?;
    stream.flush()
}

/// A JSON string.
pub fn text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

pub fn list(items: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", items.into_iter().collect::<Vec<_>>().join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_people_send_much() {
        let sent = |path: &str, length: usize| format!("POST {path} HTTP/1.1\r\nContent-Length: {length}\r\n\r\n{}", "a".repeat(length));
        let ok = |path: &str, length, known| read(sent(path, length).as_bytes(), |_| known).is_ok();
        assert!(ok("/x", MAX_BODY, false) && ok(crate::web::SHIP, MAX_BODY + 1, true));
        assert!(!ok("/x", MAX_BODY + 1, true) && !ok(crate::web::SHIP, MAX_BODY + 1, false) && !ok(crate::web::SHIP, MAX_MODEL + 1, true));
    }

    #[test]
    fn forms_and_strings() {
        assert_eq!(form("a=1%2C5&b=S%C3%BCd+x&c").unwrap()[1].1, "Süd x");
        assert_eq!(decode(&encode("ä b&=+%/~")).unwrap(), "ä b&=+%/~");
        assert!(form("a=%4").is_err() && form("a=%ff").is_err());
        assert_eq!(text("a\"\\\n\u{80}ü"), "\"a\\\"\\\\\\u000a\\u0080ü\"");
    }
}
