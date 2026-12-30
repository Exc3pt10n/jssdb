//! As much HTTP as a form in a browser on the same computer needs.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const MAX_HEAD: u64 = 16 << 10;
const MAX_BODY: usize = 64 << 10;
const PATIENCE: Duration = Duration::from_secs(10);

pub struct Request {
    pub method: String,
    pub path: String,
    /// Decoded names and values of the address, then of the body.
    pub values: Vec<(String, String)>,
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
    pub body: String,
    /// Name and value of a cookie to keep, or an empty value to forget it.
    pub cookie: Option<(String, String)>,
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

fn form(s: &str) -> io::Result<Vec<(String, String)>> {
    let pair = |p: &str| {
        let (n, v) = p.split_once('=').unwrap_or((p, ""));
        Ok((decode(n)?, decode(v)?))
    };
    s.split('&').filter(|p| !p.is_empty()).map(pair).collect()
}

pub fn read(stream: &TcpStream) -> io::Result<Request> {
    stream.set_read_timeout(Some(PATIENCE))?;
    stream.set_write_timeout(Some(PATIENCE))?;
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
    let mut r = Request { method: method.into(), path: decode(path)?, values: Vec::new(), headers };
    if r.header("transfer-encoding").is_some() {
        return Err(bad("transfer encodings are not supported"));
    }
    r.values = form(query)?;
    if let Some(length) = r.header("content-length") {
        let length: usize = length.parse().map_err(|_| bad("bad length"))?;
        if length > MAX_BODY {
            return Err(bad("body too long"));
        }
        let mut body = vec![0; length];
        input.read_exact(&mut body)?;
        r.values.extend(form(std::str::from_utf8(&body).map_err(|_| bad("not UTF-8"))?)?);
    }
    Ok(r)
}

pub fn write(mut stream: &TcpStream, r: &Response) -> io::Result<()> {
    // Pages run only what this server sends, and no other page can frame them.
    // Scripts cannot read the cookie, and requests from other pages do not carry it.
    let cookie = r.cookie.as_ref().map_or(String::new(), |(n, v)| {
        let end = if v.is_empty() { "; Max-Age=0" } else { "" };
        format!("Set-Cookie: {n}={v}; Path=/; HttpOnly; SameSite=Strict{end}\r\n")
    });
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
         form-action 'none'; base-uri 'none'; frame-ancestors 'none'\r\n{cookie}\r\n",
        r.status, r.kind, r.body.len()
    );
    stream.write_all(&[head.as_bytes(), r.body.as_bytes()].concat())?;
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
    fn forms_and_strings() {
        assert_eq!(form("a=1%2C5&b=S%C3%BCd+x&c").unwrap()[1].1, "Süd x");
        assert!(form("a=%4").is_err() && form("a=%ff").is_err());
        assert_eq!(text("a\"\\\n\u{80}ü"), "\"a\\\"\\\\\\u000a\\u0080ü\"");
    }
}
