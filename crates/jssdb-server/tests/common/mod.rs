//! A client that fails instead of hanging.
#![allow(dead_code)]

use jssdb_server::ServerHandle;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub struct Client(pub BufReader<TcpStream>);

impl Client {
    pub fn new(s: &ServerHandle) -> Client {
        let c = TcpStream::connect(s.local_addr()).unwrap();
        // A hanging server fails the test instead of blocking it.
        c.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        Client(BufReader::new(c))
    }
    pub fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
    }
    /// Lines up to END, DONE or ERROR.
    pub fn receive(&mut self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        loop {
            let mut l = String::new();
            assert!(self.0.read_line(&mut l).unwrap() > 0, "closed after {out:?}");
            let done = ["END ", "DONE ", "ERROR "].iter().any(|s| l.starts_with(s));
            out.push(l.trim_end_matches('\n').to_string());
            if done {
                return out;
            }
        }
    }
    pub fn ask(&mut self, language: &str, q: &str) -> Vec<String> {
        self.send(format!("{language} {}\n{q}", q.len()).as_bytes());
        self.receive()
    }
    pub fn sql(&mut self, q: &str) -> Vec<String> {
        self.ask("SQL", q)
    }
    pub fn assert_closed(&mut self) {
        match self.0.read(&mut [0; 16]) {
            Ok(0) => {}
            Err(e) if e.kind() == ErrorKind::ConnectionReset || e.kind() == ErrorKind::ConnectionAborted => {}
            r => panic!("still open: {r:?}"),
        }
    }
}
