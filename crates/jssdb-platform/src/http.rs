//! As much HTTP as forms in a browser need.

use crate::visitors::Visitor;
use crate::web::{LOAD, SHIP, UPLOAD};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_HEAD: u64 = 16 << 10;
const MAX_BODY: usize = 64 << 10;
/// A whole model.
const MAX_MODEL: usize = 8 << 20;
/// For a whole request, and again for its answer. Otherwise a few slow senders could keep everybody out.
const PATIENCE: Duration = Duration::from_secs(20);

/// A connection that has to be done with reading or writing at some time.
pub struct Hurried<'a> {
    visitor: &'a Visitor,
    until: Instant,
}

impl<'a> Hurried<'a> {
    pub fn new(visitor: &'a Visitor) -> Hurried<'a> {
        Hurried { visitor, until: Instant::now() + PATIENCE }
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
        let mut stream = self.visitor.stream();
        stream.set_read_timeout(self.left()?)?;
        let n = stream.read(to)?;
        if n > 0 {
            self.visitor.has_spoken();
        }
        Ok(n)
    }
}

impl Write for Hurried<'_> {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        let mut stream = self.visitor.stream();
        stream.set_write_timeout(self.left()?)?;
        stream.write(from)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.visitor.stream().flush()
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
    /// The connection that it came over.
    pub visitor: Option<Arc<Visitor>>,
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

pub fn decode(s: &str) -> io::Result<String> {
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
    // A server in front of this one must not read a request in another way, so nothing unclear is accepted.
    let token = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines.filter(|l| !l.is_empty()) {
        let (n, v) = line.split_once(':').filter(|(n, v)| token(n) && !v.contains(|c: char| c.is_control() && c != '\t')).ok_or(bad("bad header"))?;
        let n = n.to_ascii_lowercase();
        if ["host", "content-length", "cookie", "origin", "authorization"].contains(&n.as_str()) && headers.iter().any(|(h, _)| *h == n) {
            return Err(bad("a header twice"));
        }
        headers.push((n, v.trim().into()));
    }
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut r = Request { method: method.into(), path: decode(path)?, values: Vec::new(), file: Vec::new(), headers, visitor: None };
    if r.header("transfer-encoding").is_some() {
        return Err(bad("transfer encodings are not supported"));
    }
    r.values = form(query)?;
    if let Some(length) = r.header("content-length") {
        // `parse` alone would take "+5" as well.
        let length = Some(length).filter(|l| l.bytes().all(|b| b.is_ascii_digit())).and_then(|l| l.parse::<usize>().ok()).ok_or(bad("bad length"))?;
        // Asked for every body, because people who are known are not sent away while they send it.
        let known = length > 0 && known(&r);
        if length > MAX_BODY && (length > MAX_MODEL || ![SHIP, LOAD, UPLOAD].contains(&r.path.as_str()) || !known) {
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

/// A file to keep. `name` comes from an address, so only what is harmless in a header stays.
pub fn attachment(name: &str) -> String {
    let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' }).take(100).collect();
    format!("Content-Disposition: attachment; filename=\"{name}\"\r\n")
}

/// `encrypted` is the port, if the connection is.
pub fn write(mut stream: impl Write, r: &Response, encrypted: Option<u16>) -> io::Result<()> {
    // Pages run only what this server sends, and no other page can frame them.
    // Scripts cannot read the cookie, and requests from other pages do not carry it.
    let secure = if encrypted.is_some() { "; Secure" } else { "" };
    // Holds for all ports of this name. On another one than the usual, the name probably belongs to something else as well.
    let always = if encrypted == Some(443) { "Strict-Transport-Security: max-age=31536000\r\n" } else { "" };
    let cookie = r.cookie.as_ref().map_or(String::new(), |(n, v)| {
        let end = if v.is_empty() { "; Max-Age=0" } else { "" };
        format!("Set-Cookie: {n}={v}; Path=/; HttpOnly; SameSite=Strict{secure}{end}\r\n")
    });
    let kind = if r.kind.starts_with("text/") && !r.kind.contains("version=") || r.kind == "application/json" { format!("{}; charset=utf-8", r.kind) } else { r.kind.into() };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\nCross-Origin-Resource-Policy: same-origin\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
         form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\n{always}{cookie}{}\r\n",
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
    fn nothing_unclear_is_accepted() {
        let ok = |lines: &str| read(format!("POST /x HTTP/1.1\r\nHost: a\r\n{lines}\r\nabcde").as_bytes(), |_| false).is_ok();
        assert!(ok("Content-Length: 5\r\nX-A:b\tc\r\nX-A: d\r\n") && ok(""));
        for lines in [
            "Content-Length: 5\r\nContent-Length: 5\r\n", "Host: b\r\n", "Cookie: a=b\r\ncookie: c=d\r\n", "Authorization: Bearer a\r\nAuthorization: Bearer b\r\n", "Content-Length: +5\r\n", "Content-Length:\r\n", "Content-Length : 5\r\n",
            "X-A: b\r\n c\r\n", "X-A\r\n", ": b\r\n", "X-A: b\nX-B: c\r\n", "X-A: b\0\r\n", "Transfer-Encoding: chunked\r\n",
        ] {
            assert!(!ok(lines), "{lines:?}");
        }
    }

    #[test]
    fn forms_and_strings() {
        assert_eq!(form("a=1%2C5&b=S%C3%BCd+x&c").unwrap()[1].1, "Süd x");
        assert_eq!(decode(&encode("ä b&=+%/~")).unwrap(), "ä b&=+%/~");
        assert!(form("a=%4").is_err() && form("a=%ff").is_err());
        assert_eq!(text("a\"\\\n\u{80}ü"), "\"a\\\"\\\\\\u000a\\u0080ü\"");
    }
}
