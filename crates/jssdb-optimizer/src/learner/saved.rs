//! The learner's knowledge as text, so that it outlives the process.
//!
//! Times say nothing about another machine or another build, so the text names the
//! environment it was made in and is used in no other. It is untrusted when read:
//! each line is checked on its own, and a wrong one can only cost time.

use super::{Arm, Learner, MAX_ARMS, Query};
use crate::cost::BackendId;
use crate::telemetry::{LoadReport, MAX_NUMBER, number};
use jssdb_types::{Error, Result};
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write;

const HEADER: &str = "jssdb-learned 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Loaded {
    /// Lines used, one per query, and malformed ones skipped.
    Used(LoadReport),
    /// Nothing was used, because it was learned in this other environment.
    Foreign(String),
}

/// The environment has a line of its own.
fn one_line(s: &str) -> String {
    s.replace(char::is_control, " ")
}

fn print(fingerprint: u64, q: &Query, out: &mut String) {
    let id = |b: Option<BackendId>| b.map_or("-".into(), |b| b.to_string());
    // Writing to a string cannot fail.
    let (runs, since) = (q.runs.min(MAX_NUMBER as u64), q.since_recheck.min(MAX_NUMBER as u64));
    let _ = write!(out, "{fingerprint:016x} {runs} {since} {} {}", id(q.baseline), id(q.adopted));
    for (b, a) in &q.arms {
        let _ = write!(out, " {b}:{}:{}:{}:", u8::from(a.finished), a.blocked_until, a.blocks);
        for (i, t) in a.times.iter().enumerate() {
            let _ = write!(out, "{}{}", if i > 0 { "," } else { "" }, t.min(MAX_NUMBER));
        }
    }
    out.push('\n');
}

fn parse(line: &str) -> Option<(u64, Query)> {
    let mut words = line.split(' ');
    let fingerprint = u64::from_str_radix(words.next().filter(|w| w.len() == 16)?, 16).ok()?;
    let mut count = || words.next()?.parse::<u64>().ok().filter(|v| *v <= MAX_NUMBER as u64);
    let (runs, since_recheck) = (count()?, count()?);
    let mut id = || match words.next()? {
        "-" => Some(None),
        b => BackendId::parse(b).map(Some),
    };
    let (baseline, adopted) = (id()?, id()?);
    let mut arms = BTreeMap::new();
    for w in words {
        let (backend, arm) = parse_arm(w)?;
        if arms.len() == MAX_ARMS || arms.insert(backend, arm).is_some() {
            return None;
        }
    }
    Some((fingerprint, Query { runs, last_used: 0, adopted, since_recheck, baseline, arms }))
}

fn parse_arm(s: &str) -> Option<(BackendId, Arm)> {
    let parts: Vec<&str> = s.splitn(6, ':').collect();
    let [backend, finished, blocked_until, blocks, times] = parts[..] else { return None };
    let finished = match finished {
        "0" => false,
        "1" => true,
        _ => return None,
    };
    let times = match times {
        "" => VecDeque::new(),
        t => t.split(',').map(|t| number(t, MAX_NUMBER)).collect::<Option<_>>()?,
    };
    let (blocked_until, blocks) = (blocked_until.parse().ok()?, blocks.parse().ok()?);
    Some((BackendId::parse(backend)?, Arm { times, finished, blocked_until, blocks }))
}

impl Learner {
    /// What was measured and chosen, for `load`. `environment` must name everything
    /// besides the query and the backend that times depend on.
    ///
    /// The budget and the history of changes are not part of it.
    pub fn save(&self, environment: &str) -> String {
        let mut out = format!("{HEADER}\n{}\n", one_line(environment));
        let mut queries: Vec<_> = self.queries.iter().collect();
        // The least recently used first, which is the order of forgetting.
        queries.sort_by_key(|(_, q)| q.last_used);
        queries.into_iter().for_each(|(f, q)| print(*f, q, &mut out));
        out
    }

    /// Go on with what `save` wrote in the same environment, instead of what is known
    /// now. In another environment nothing changes. Fails only if this is no such text.
    ///
    /// A saved choice is taken over only if the saved times still justify it. From then
    /// on it is watched like any other. `rollback_to` an earlier version undoes it.
    pub fn load(&mut self, input: &[u8], environment: &str) -> Result<Loaded> {
        let mut lines = input.split(|b| *b == b'\n');
        if lines.next() != Some(HEADER.as_bytes()) {
            return Err(Error::Parse(format!("what was learned must start with '{HEADER}'")));
        }
        let saved = String::from_utf8_lossy(lines.next().unwrap_or_default());
        if saved != one_line(environment) {
            return Ok(Loaded::Foreign(one_line(&saved)));
        }
        let (mut queries, mut report) = (Vec::new(), LoadReport::default());
        for line in lines.filter(|l| !l.is_empty()) {
            match std::str::from_utf8(line).ok().and_then(parse) {
                Some(q) => {
                    queries.push(q);
                    report.accepted += 1;
                }
                None => report.rejected += 1,
            }
        }
        self.queries.clear();
        let forgotten = queries.len().saturating_sub(self.config.max_queries);
        for (fingerprint, mut q) in queries.into_iter().skip(forgotten) {
            for arm in q.arms.values_mut() {
                arm.times.drain(..arm.times.len().saturating_sub(self.config.window));
            }
            q.adopted = q.adopted.filter(|a| self.justified(&q, *a));
            self.clock += 1;
            q.last_used = self.clock;
            self.queries.insert(fingerprint, q);
        }
        // Without a history that reaches back, a rollback returns to the baselines.
        self.changes.clear();
        self.version += 1;
        Ok(Loaded::Used(report))
    }

    /// Whether the guard would keep `adopted`.
    fn justified(&self, q: &Query, adopted: BackendId) -> bool {
        let c = self.config;
        let base = q.baseline.and_then(|b| q.arms.get(&b)).and_then(|a| a.median(c.min_samples));
        let arm = q.arms.get(&adopted).filter(|a| a.blocked_until <= q.runs);
        let time = arm.and_then(|a| a.recent_median(c.min_samples));
        matches!((time, base), (Some(t), Some(b)) if t <= b * (1.0 + c.regression_margin))
    }
}
