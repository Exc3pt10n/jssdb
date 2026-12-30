//! A bounded log of executed queries, with a line-based text form.
//!
//! The text form is untrusted when read. Each line is checked on its own, and
//! nothing in a record can do more than bias estimates and advice.

use crate::cost::{BackendId, PlanFeatures};
use crate::environment::{begin, body};
use crate::estimate::{ColumnUse, Estimate};
use jssdb_types::Result;
use std::collections::VecDeque;
use std::fmt::Write;
use std::time::Duration;

const HEADER: &str = "jssdb-telemetry 2";
/// Did not name its environment, so its times could be from anywhere.
const OLD_HEADER: &[u8] = b"jssdb-telemetry 1\n";
/// Longer lines are rejected when loading.
pub const MAX_LINE_BYTES: usize = 1 << 17;
/// Column uses kept per record.
pub const MAX_USES: usize = 64;
const MAX_NAME_BYTES: usize = 256;
/// No genuine count, byte size or nanosecond value is larger.
pub(crate) const MAX_NUMBER: f64 = 1e18;

#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    pub fingerprint: u64,
    pub backend: BackendId,
    pub features: PlanFeatures,
    pub estimated_rows: f64,
    pub actual_rows: u64,
    pub compile_ns: u64,
    pub execute_ns: u64,
    /// Columns read, with their layout at the time.
    pub uses: Vec<ColumnUse>,
    /// Uses left out: beyond `MAX_USES`, or with an overlong table name.
    pub dropped_uses: u32,
}

impl Record {
    pub fn new(e: &Estimate, backend: BackendId, actual_rows: u64, compile: Duration, execute: Duration) -> Self {
        let ns = |d: Duration| d.as_nanos().min(MAX_NUMBER as u128) as u64;
        let fits = e.uses.iter().filter(|u| u.table.len() <= MAX_NAME_BYTES);
        let uses: Vec<_> = fits.take(MAX_USES).cloned().collect();
        let cap = |v: f64| if v.is_finite() { v.clamp(0.0, MAX_NUMBER) } else { MAX_NUMBER };
        Record {
            fingerprint: e.fingerprint,
            backend,
            features: PlanFeatures::from_array(e.features.to_array().map(cap)),
            estimated_rows: cap(e.rows),
            actual_rows: actual_rows.min(MAX_NUMBER as u64),
            compile_ns: ns(compile),
            execute_ns: ns(execute),
            dropped_uses: (e.uses.len() - uses.len()) as u32,
            uses,
        }
    }

    fn print(&self, out: &mut String) {
        // Writing to a string cannot fail.
        let _ = write!(
            out,
            "{:016x} {} {} {} {} {} {}",
            self.fingerprint, self.backend, self.estimated_rows, self.actual_rows, self.compile_ns,
            self.execute_ns, self.dropped_uses
        );
        self.features.to_array().iter().for_each(|f| _ = write!(out, " {f}"));
        for u in &self.uses {
            out.push(' ');
            for b in u.table.bytes() {
                let plain = b.is_ascii_alphanumeric() || b == b'_';
                let _ = if plain { write!(out, "{}", b as char) } else { write!(out, "%{b:02x}") };
            }
            let flags = [u.dictionary, u.joined, u.grouped, u.filtered];
            let flags = flags.iter().fold(0, |acc, f| acc << 1 | u8::from(*f));
            let _ = write!(out, ":{}:{flags}:{}:{}:{}", u.column, u.selectivity, u.read_fraction, u.share);
        }
        out.push('\n');
    }

    fn parse(line: &str) -> Option<Record> {
        let mut words = line.split(' ');
        let mut word = || words.next();
        let fingerprint = u64::from_str_radix(word().filter(|w| w.len() == 16)?, 16).ok()?;
        let backend = BackendId::parse(word()?)?;
        let estimated_rows = number(word()?, MAX_NUMBER)?;
        let mut count = || word()?.parse::<u64>().ok().filter(|v| *v <= MAX_NUMBER as u64);
        let (actual_rows, compile_ns, execute_ns) = (count()?, count()?, count()?);
        let dropped_uses = u32::try_from(count()?).ok()?;
        let mut features = [0.0; PlanFeatures::COUNT];
        for f in &mut features {
            *f = number(word()?, MAX_NUMBER)?;
        }
        let features = PlanFeatures::from_array(features);
        let mut uses = Vec::new();
        for w in words {
            if uses.len() == MAX_USES {
                return None;
            }
            uses.push(parse_use(w)?);
        }
        let shares: f64 = uses.iter().map(|u: &ColumnUse| u.share).sum();
        let consistent = shares <= 1.0 + 1e-6 && features.selectivity <= 1.0;
        consistent.then_some(Record {
            fingerprint, backend, features, estimated_rows, actual_rows, compile_ns, execute_ns, uses,
            dropped_uses,
        })
    }
}

pub(crate) fn number(s: &str, max: f64) -> Option<f64> {
    s.parse().ok().filter(|v| (0.0..=max).contains(v))
}

fn parse_use(s: &str) -> Option<ColumnUse> {
    let parts: Vec<&str> = s.splitn(7, ':').collect();
    let [name, column, flags, selectivity, read, share] = parts[..] else { return None };
    let mut table = Vec::new();
    let mut bytes = name.bytes();
    while let Some(b) = bytes.next() {
        table.push(match b {
            b'%' => {
                let digit = |b: Option<u8>| char::from(b?).to_digit(16);
                (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
            }
            b => b,
        });
    }
    let table = String::from_utf8(table).ok().filter(|t| t.len() <= MAX_NAME_BYTES)?;
    let flags: u8 = flags.parse().ok().filter(|f| *f < 16)?;
    Some(ColumnUse {
        table,
        column: column.parse().ok()?,
        filtered: flags & 1 != 0,
        grouped: flags & 2 != 0,
        joined: flags & 4 != 0,
        dictionary: flags & 8 != 0,
        selectivity: number(selectivity, 1.0)?,
        read_fraction: number(read, 1.0)?,
        share: number(share, 1.0)?,
    })
}

/// The most recent records, up to a fixed number.
#[derive(Clone, Debug)]
pub struct TelemetryLog {
    records: VecDeque<Record>,
    capacity: usize,
    seen: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoadReport {
    pub accepted: usize,
    pub rejected: usize,
}

impl TelemetryLog {
    pub fn new(capacity: usize) -> Self {
        TelemetryLog { records: VecDeque::new(), capacity: capacity.max(1), seen: 0 }
    }

    pub fn push(&mut self, r: Record) {
        if self.records.len() == self.capacity {
            self.records.pop_front();
        }
        self.records.push_back(r);
        self.seen += 1;
    }

    /// Oldest first.
    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.records.iter()
    }
    pub fn len(&self) -> usize {
        self.records.len()
    }
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }
    /// Records ever pushed, including those dropped since.
    pub fn seen(&self) -> u64 {
        self.seen
    }

    /// `environment` must name everything besides the query and the backend that times
    /// depend on.
    pub fn save(&self, environment: &str) -> String {
        let mut out = begin(HEADER, environment);
        self.records.iter().for_each(|r| r.print(&mut out));
        out
    }

    /// Read what `save` wrote in the same environment; `None` if it was another one.
    /// Malformed lines are skipped and counted; only a wrong header is an error. Keeps
    /// the last `capacity` records.
    pub fn load(input: &[u8], capacity: usize, environment: &str) -> Result<Option<(Self, LoadReport)>> {
        if input.starts_with(OLD_HEADER) {
            return Ok(None);
        }
        let Ok(lines) = body(input, HEADER, environment)? else { return Ok(None) };
        let (mut log, mut report) = (TelemetryLog::new(capacity), LoadReport::default());
        for line in lines {
            let text = std::str::from_utf8(line).ok().filter(|l| l.len() <= MAX_LINE_BYTES);
            match text.and_then(Record::parse) {
                Some(r) => {
                    log.push(r);
                    report.accepted += 1;
                }
                None => report.rejected += 1,
            }
        }
        Ok(Some((log, report)))
    }
}
