//! Numbers for Prometheus and other programs that read its text format, and the secret that opens them.

use crate::protocol::note;
use crate::runs::{FAILED, last_whole, now};
use crate::steps::fresh;
use crate::users::{guarded, write_private};
use crate::watch::{Health, STEPS, Watch};
use crate::model::Project;
use aws_lc_rs::{constant_time::verify_slices_are_equal, digest::{SHA256, digest}};
use jssdb_storage::Database;
use std::fmt::Write;
use std::{fs, io};
use std::path::{Path, PathBuf};

/// In the folder `zugang`: a fingerprint of the secret, which nobody can get the secret from.
const FILE: &str = "ueberwachung.txt";
/// The kind of text that Prometheus expects.
pub const KIND: &str = "text/plain; version=0.0.4; charset=utf-8";

/// The secret with which a program reads the numbers, without being a user.
pub struct Secret {
    dir: PathBuf,
}

fn print(secret: &str) -> String {
    digest(&SHA256, secret.as_bytes()).as_ref().iter().fold(String::new(), |out, b| out + &format!("{b:02x}"))
}

impl Secret {
    pub fn of(project: &Path) -> Secret {
        Secret { dir: project.join("zugang") }
    }

    fn read(&self) -> Result<Option<String>, String> {
        let file = self.dir.join(FILE);
        match fs::read_to_string(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            text => text.map(|t| Some(t.trim().to_string())).map_err(|e| format!("{}: {e}", file.display())),
        }
    }

    pub fn exists(&self) -> Result<bool, String> {
        self.read().map(|s| s.is_some())
    }

    /// Make a new one, which takes the place of the old one.
    pub fn renew(&self, who: &str) -> Result<String, String> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| format!("keine Zufallszahlen: {e}"))?;
        let secret = bytes.iter().fold(String::new(), |out, b| out + &format!("{b:02x}"));
        guarded(&self.dir, || {
            note(&self.dir, who, "rechte", "Neues Geheimnis für die Überwachung")?;
            write_private(&self.dir, FILE, &format!("{}\n", print(&secret)))
        })?;
        Ok(secret)
    }

    pub fn delete(&self, who: &str) -> Result<(), String> {
        guarded(&self.dir, || {
            if !self.exists()? {
                return Err("es gibt kein Geheimnis für die Überwachung".into());
            }
            note(&self.dir, who, "rechte", "Geheimnis für die Überwachung gelöscht")?;
            fs::remove_file(self.dir.join(FILE)).map_err(|e| e.to_string())
        })
    }

    /// Whether a request with this header `Authorization` brings it.
    pub fn opens(&self, header: Option<&str>) -> bool {
        let given = header.and_then(|h| h.strip_prefix("Bearer "));
        let (Some(given), Ok(Some(known))) = (given, self.read()) else { return false };
        verify_slices_are_equal(print(given.trim()).as_bytes(), known.as_bytes()).is_ok()
    }
}

/// What a page of numbers is made from.
pub struct Measured<'a> {
    pub watch: &'a Watch,
    pub project: &'a Project,
    pub db: &'a Database,
    pub log_bytes: u64,
    pub start: i64,
    pub connections: usize,
    /// When the certificate ends.
    pub until: Option<i64>,
    /// How many people or channels could not be reached with the last message.
    pub unreached: usize,
}

fn quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

struct Page(String);

impl Page {
    /// One kind of number, with one line for each of `lines`: names and values of labels, and the number.
    fn add(&mut self, name: &str, kind: &str, help: &str, lines: impl IntoIterator<Item = (Vec<(&'static str, String)>, f64)>) {
        let mut lines = lines.into_iter().peekable();
        if lines.peek().is_none() {
            return;
        }
        let _ = writeln!(self.0, "# HELP jssdb_{name} {help}\n# TYPE jssdb_{name} {kind}");
        for (labels, n) in lines {
            self.line(name, &labels, n);
        }
    }

    fn line(&mut self, name: &str, labels: &[(&'static str, String)], n: f64) {
        let all: Vec<_> = labels.iter().map(|(l, v)| format!("{l}=\"{}\"", quoted(v))).collect();
        let all = if all.is_empty() { String::new() } else { format!("{{{}}}", all.join(",")) };
        let _ = writeln!(self.0, "jssdb_{name}{all} {n}");
    }

    fn one(&mut self, name: &str, help: &str, n: impl Into<Option<f64>>) {
        self.add(name, "gauge", help, n.into().map(|n| (Vec::new(), n)));
    }
}

fn seconds(micros: i64) -> f64 {
    micros as f64 / 1e6
}

pub fn page(m: &Measured) -> Result<String, String> {
    let (mut p, now, w) = (Page(String::new()), now(), m.watch);
    let flag = |b: bool| f64::from(u8::from(b));
    p.add("info", "gauge", "Version of the program.", [(vec![("version", env!("CARGO_PKG_VERSION").to_string())], 1.0)]);
    p.one("start_time_seconds", "When the platform was started.", seconds(m.start));
    p.one("healthy", "1 if nothing is wrong, 0.5 if somebody should look, 0 if it is broken.", match w.health(now) {
        Health::Fine => 1.0,
        Health::Warning => 0.5,
        Health::Broken => 0.0,
    });
    let checks = w.checks(now);
    let named = |k: &str| vec![("check", k.to_string())];
    p.add("check_ok", "gauge", "Whether what the platform watches about itself is fine.", checks.iter().map(|(k, ok, _)| (named(k), flag(*ok))));
    p.add("check_last_ok_timestamp_seconds", "gauge", "When it was fine the last time.",
        checks.iter().filter_map(|(k, _, at)| Some((named(k), seconds((*at)?)))));
    p.add("trouble", "gauge", "Everything that is wrong now, also with loading data.", w.all(now).iter().map(|t| (named(&t.key), 1.0)));
    let rooms = w.rooms();
    p.add("disk_free_bytes", "gauge", "Room on the disks that the platform writes to.", rooms.iter().map(|(k, r)| (named(k), r.free as f64)));
    p.add("disk_size_bytes", "gauge", "Size of these disks.", rooms.iter().map(|(k, r)| (named(k), r.total as f64)));
    p.one("certificate_expiry_timestamp_seconds", "When the certificate ends.", m.until.map(seconds));
    p.one("messages_unreached", "Recipients of messages who could not be reached.", m.unreached as f64);
    p.one("log_bytes", "Changes that are not in the table files yet.", m.log_bytes as f64);
    if let Some(l) = last_whole(m.db) {
        p.one("last_run_ok", "Whether the last load run worked.", flag(l.result != FAILED));
        p.one("last_run_timestamp_seconds", "When it began.", seconds(l.begin));
        p.one("last_run_duration_seconds", "How long it took.", seconds(l.end - l.begin));
    }
    let tables = fresh(m.project, m.db)?;
    let of = |t: &str| vec![("table", t.to_string())];
    p.add("table_rows", "gauge", "Rows of each table of the model.", tables.iter().map(|t| (of(&t.table), t.rows as f64)));
    p.add("table_changed_timestamp_seconds", "gauge", "When a run changed the table the last time.",
        tables.iter().filter_map(|t| Some((of(&t.table), seconds(t.changed.as_ref()?.end())))));
    p.one("connections", "Connections that are open.", m.connections as f64);
    let (answered, quick, took) = w.requests();
    p.add("requests_total", "counter", "Answers by the kind of their status.",
        answered.iter().enumerate().skip(1).map(|(i, n)| (vec![("status", format!("{i}xx"))], *n as f64)));
    let all = answered.iter().sum::<u64>() as f64;
    let _ = writeln!(p.0, "# HELP jssdb_request_duration_seconds How long answers took.\n# TYPE jssdb_request_duration_seconds histogram");
    for (limit, n) in STEPS.iter().zip(quick) {
        p.line("request_duration_seconds_bucket", &[("le", limit.to_string())], n as f64);
    }
    p.line("request_duration_seconds_bucket", &[("le", "+Inf".into())], all);
    p.line("request_duration_seconds_sum", &[], took);
    p.line("request_duration_seconds_count", &[], all);
    Ok(p.0)
}
