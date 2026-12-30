//! Bounded learning of the best backend per query.
//!
//! The cost model's choice is the baseline. Alternatives are tried only if they
//! are predicted to be close, only after the baseline was measured here, and only
//! while a fixed time budget can cover the worst case. Every candidate must return
//! exact results; the learner picks one of them and affects nothing else.

use crate::cost::{BackendId, CostModel, PlanFeatures};
use crate::{median, mix};
use std::collections::{BTreeMap, VecDeque};
use std::time::Duration;

mod saved;
pub use saved::Loaded;

#[derive(Clone, Copy, Debug)]
pub struct LearnerConfig {
    /// Off: always the baseline, and nothing is recorded.
    pub enabled: bool,
    pub seed: u64,
    /// Total extra time all exploration together may cost.
    pub budget: Duration,
    /// An alternative qualifies if predicted at most this many times slower than
    /// the baseline. Its run may take this many times the measured baseline.
    pub explore_factor: f64,
    /// Explore in about one of this many runs of a query.
    pub explore_every: u64,
    /// Runs of a backend before its median counts.
    pub min_samples: usize,
    /// Recent runs kept per query and backend.
    pub window: usize,
    /// Adopt an alternative only if its median is lower by this fraction.
    pub adopt_margin: f64,
    /// Drop an adopted one if its median exceeds the baseline's by this fraction.
    pub regression_margin: f64,
    /// Runs of the query for which a dropped backend is blocked. Doubles each time.
    pub block_runs: u64,
    /// Measure the baseline again after this many runs of an adopted backend.
    pub recheck_every: u64,
    /// Queries remembered; the least recently used one is forgotten first.
    pub max_queries: usize,
}

impl Default for LearnerConfig {
    fn default() -> Self {
        LearnerConfig {
            enabled: true,
            seed: 0,
            budget: Duration::from_secs(1),
            explore_factor: 2.0,
            explore_every: 4,
            min_samples: 3,
            window: 9,
            adopt_margin: 0.1,
            regression_margin: 0.2,
            block_runs: 64,
            recheck_every: 32,
            max_queries: 4096,
        }
    }
}

/// A backend that supports the plan and returns exact results for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Candidate {
    pub backend: BackendId,
    /// Predicted nanoseconds, see `Prediction`.
    pub execute: f64,
    pub one_time: f64,
}

impl Candidate {
    pub fn new(model: &CostModel, f: &PlanFeatures, backend: BackendId, compile: bool) -> Self {
        let p = model.predict(f, backend, compile);
        Candidate { backend, execute: p.execute, one_time: p.one_time }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    /// The cost model's favourite.
    Baseline,
    /// Measured to be faster than the baseline.
    Learned,
    /// Tried to learn about it; charged to the budget.
    Explore,
}

/// What to run. Hand it back to `Learner::observe` with the outcome; one that is
/// never handed back keeps its part of the budget reserved.
#[derive(Debug)]
pub struct Decision {
    fingerprint: u64,
    backend: BackendId,
    choice: Choice,
    reserved: f64,
}

impl Decision {
    pub fn backend(&self) -> BackendId {
        self.backend
    }
    pub fn choice(&self) -> Choice {
        self.choice
    }
    /// Stop the run after this time and use another backend. The budget is a hard
    /// bound only if this is respected; otherwise a run may overshoot by the time it
    /// takes beyond the limit, after which exploration ends.
    pub fn time_limit(&self) -> Option<Duration> {
        (self.choice == Choice::Explore).then(|| Duration::from_nanos(self.reserved as u64))
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Outcome {
    Finished { one_time: Duration, execute: Duration },
    /// Stopped at the time limit, or failed for reasons of this backend, after this
    /// time. Counts as a run at least as long as the limit.
    Aborted { elapsed: Duration },
    /// Ended without telling anything about speed, such as a data-dependent error.
    Discarded { elapsed: Duration },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeReason {
    Faster,
    Regressed,
    RolledBack,
}

/// A change of the backend used for one query. `None` stands for the baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PolicyChange {
    pub version: u64,
    pub fingerprint: u64,
    pub from: Option<BackendId>,
    pub to: Option<BackendId>,
    pub reason: ChangeReason,
}

#[derive(Debug, Default)]
struct Arm {
    /// Nanoseconds, most recent last.
    times: VecDeque<f64>,
    finished: bool,
    blocked_until: u64,
    blocks: u32,
}

#[derive(Debug, Default)]
struct Query {
    runs: u64,
    last_used: u64,
    adopted: Option<BackendId>,
    /// Runs of the adopted backend since the baseline was last measured.
    since_recheck: u64,
    /// The most recent baseline, against which adoption is judged.
    baseline: Option<BackendId>,
    arms: BTreeMap<BackendId, Arm>,
}

/// Backends remembered per query.
const MAX_ARMS: usize = 16;
/// Policy changes that can be undone one by one.
const MAX_CHANGES: usize = 1024;

#[derive(Debug)]
pub struct Learner {
    config: LearnerConfig,
    queries: BTreeMap<u64, Query>,
    clock: u64,
    spent: f64,
    reserved: f64,
    version: u64,
    changes: VecDeque<PolicyChange>,
}

fn ns(d: Duration) -> f64 {
    d.as_nanos() as f64
}

impl Arm {
    fn median(&self, min_samples: usize) -> Option<f64> {
        let v: Vec<f64> = self.times.iter().copied().collect();
        median(v).filter(|_| self.times.len() >= min_samples)
    }
    /// Looks at the last few runs only: a regression shows once `min_samples + 1` of
    /// them are slow, while fewer disturbed runs in a row change nothing.
    fn recent_median(&self, min_samples: usize) -> Option<f64> {
        let recent = self.times.iter().rev().take(2 * min_samples + 1).copied().collect();
        median(recent).filter(|_| self.times.len() >= min_samples)
    }
    fn record(&mut self, time: f64, window: usize) {
        if self.times.len() == window {
            self.times.pop_front();
        }
        self.times.push_back(time);
    }
    fn block(&mut self, now: u64, runs: u64) {
        self.blocked_until = now.saturating_add(runs.saturating_mul(1 << self.blocks.min(16)));
        self.blocks = self.blocks.saturating_add(1);
        // Old measurements must not decide what happens after the block.
        self.times.clear();
    }
}

impl Learner {
    /// Settings outside their sensible range are moved into it.
    pub fn new(config: LearnerConfig) -> Self {
        let at_least = |v: f64, min: f64| if v.is_finite() { v.max(min) } else { min };
        let min_samples = config.min_samples.max(1);
        let config = LearnerConfig {
            explore_factor: at_least(config.explore_factor, 1.0),
            adopt_margin: at_least(config.adopt_margin, 0.0).min(1.0),
            regression_margin: at_least(config.regression_margin, 0.0),
            explore_every: config.explore_every.max(1),
            min_samples,
            window: config.window.clamp(min_samples, min_samples.max(1024)),
            block_runs: config.block_runs.max(1),
            recheck_every: config.recheck_every.max(1),
            max_queries: config.max_queries.max(1),
            ..config
        };
        let (queries, changes) = (BTreeMap::new(), VecDeque::new());
        Learner { config, queries, clock: 0, spent: 0.0, reserved: 0.0, version: 0, changes }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.config.enabled = enabled;
    }
    /// Extra time exploration has cost so far, not counting runs in flight.
    pub fn spent(&self) -> Duration {
        Duration::from_nanos(self.spent as u64)
    }
    /// Increases with every change of a learned choice.
    pub fn version(&self) -> u64 {
        self.version
    }
    /// The latest changes, oldest first.
    pub fn changes(&self) -> impl Iterator<Item = &PolicyChange> {
        self.changes.iter()
    }

    /// Choose among `candidates`; `None` only if there are none.
    pub fn decide(&mut self, fingerprint: u64, candidates: &[Candidate]) -> Option<Decision> {
        self.choose(fingerprint, candidates, true)
    }

    /// The choice without exploring, for a query whose exploring run was stopped.
    /// The second attempt does not count as another run of the query.
    pub fn decide_again(&mut self, fingerprint: u64, candidates: &[Candidate]) -> Option<Decision> {
        self.choose(fingerprint, candidates, false)
    }

    fn choose(&mut self, fingerprint: u64, candidates: &[Candidate], explore: bool) -> Option<Decision> {
        let total = |c: &Candidate| {
            let t = c.execute + c.one_time;
            if t.is_finite() && c.execute >= 0.0 && c.one_time >= 0.0 { t } else { f64::INFINITY }
        };
        let baseline = *candidates.iter().min_by(|a, b| total(a).total_cmp(&total(b)))?;
        let run = |backend, choice, reserved| Some(Decision { fingerprint, backend, choice, reserved });
        if !self.config.enabled {
            return run(baseline.backend, Choice::Baseline, 0.0);
        }
        self.clock += 1;
        if !self.queries.contains_key(&fingerprint) && self.queries.len() >= self.config.max_queries {
            let oldest = self.queries.iter().min_by_key(|(_, q)| q.last_used).map(|(k, _)| *k);
            oldest.map(|k| self.queries.remove(&k));
        }
        let c = self.config;
        let available = c.budget.as_nanos() as f64 - self.spent - self.reserved;
        let q = self.queries.entry(fingerprint).or_default();
        q.last_used = self.clock;
        q.runs += u64::from(explore);
        q.baseline = Some(baseline.backend);
        // Backends no longer on offer, and a baseline that caught up, are no choice.
        let adopted = q.adopted.filter(|a| *a != baseline.backend);
        let adopted = adopted.filter(|a| candidates.iter().any(|c| c.backend == *a));
        let usual = || match adopted {
            Some(a) => run(a, Choice::Learned, 0.0),
            None => run(baseline.backend, Choice::Baseline, 0.0),
        };
        if !explore {
            return usual();
        }
        let measured = q.arms.get(&baseline.backend).and_then(|a| a.median(c.min_samples));
        if let Some(a) = adopted {
            // Judge the adopted backend against a baseline that is not out of date.
            let limit = q.arms.get(&a).and_then(|a| a.median(1)).unwrap_or(0.0).max(measured.unwrap_or(0.0));
            let limit = (limit * c.explore_factor).ceil();
            q.since_recheck += 1;
            if q.since_recheck > c.recheck_every && limit > 0.0 && limit <= available {
                q.since_recheck = 0;
                self.reserved += limit;
                return run(baseline.backend, Choice::Explore, limit);
            }
        }
        let Some(measured) = measured else { return usual() };
        if !mix(mix(c.seed ^ fingerprint) ^ q.runs).is_multiple_of(c.explore_every) {
            return usual();
        }
        let invested = measured * q.runs as f64;
        let runs = q.runs;
        let open = candidates.iter().filter(|x| {
            let near = total(x).is_finite() && x.execute <= c.explore_factor * baseline.execute;
            // Compile only once the query has cost as much as compiling would.
            let repays = x.one_time <= invested;
            let arm = q.arms.get(&x.backend);
            let known = arm.is_some_and(|a| a.times.len() >= c.min_samples || a.blocked_until > runs);
            near && repays && !known && x.backend != baseline.backend
        });
        let Some(x) = open.min_by(|a, b| a.execute.total_cmp(&b.execute)) else { return usual() };
        // The whole limit is lost if the run is stopped there.
        let limit = (c.explore_factor * (measured + x.one_time)).ceil();
        if limit > available {
            return usual();
        }
        self.reserved += limit;
        run(x.backend, Choice::Explore, limit)
    }

    /// Learn from a finished run.
    pub fn observe(&mut self, d: Decision, outcome: Outcome) {
        self.reserved = (self.reserved - d.reserved).max(0.0);
        let c = self.config;
        let query = self.queries.get(&d.fingerprint);
        // What the run would have cost without exploring.
        let normal = query.and_then(|q| {
            let usual = q.adopted.filter(|a| *a != d.backend).or(q.baseline)?;
            q.arms.get(&usual)?.median(1)
        });
        if d.choice == Choice::Explore {
            self.spent += match outcome {
                Outcome::Finished { one_time, execute } => {
                    (ns(one_time) + ns(execute) - normal.unwrap_or(0.0)).max(0.0)
                }
                Outcome::Aborted { elapsed } => ns(elapsed),
                // Another backend would have failed as well, but perhaps sooner.
                Outcome::Discarded { elapsed } => ns(elapsed),
            };
        }
        let Some(q) = self.queries.get_mut(&d.fingerprint).filter(|_| c.enabled) else { return };
        if !q.arms.contains_key(&d.backend) && q.arms.len() >= MAX_ARMS {
            return;
        }
        let arm = q.arms.entry(d.backend).or_default();
        match outcome {
            Outcome::Discarded { .. } => return,
            // A single disturbed run must not decide, so this is one sample of many.
            Outcome::Aborted { elapsed } => arm.record(ns(elapsed).max(d.reserved), c.window),
            Outcome::Finished { one_time, execute } => {
                // Compiling once is an investment. If it happens again, the code
                // cache does not help this query, and it is part of the price.
                let repeated = if arm.finished { ns(one_time) } else { 0.0 };
                arm.finished = true;
                arm.record(ns(execute) + repeated, c.window);
            }
        }
        self.judge(d.fingerprint, d.backend);
    }

    /// Adopt, drop or block `backend` according to the medians.
    fn judge(&mut self, fingerprint: u64, backend: BackendId) {
        let c = self.config;
        let Some(q) = self.queries.get_mut(&fingerprint) else { return };
        let Some(base) = q.baseline else { return };
        let Some(base_time) = q.arms.get(&base).and_then(|a| a.median(c.min_samples)) else { return };
        // Measured, but neither adopted nor blocked: it lost to an adopted backend that is
        // gone now, or was the baseline until the predictions changed. That also happens
        // when the adopted backend becomes the baseline, once its code is compiled.
        let undecided = || {
            let open = q.arms.iter().filter(|(b, a)| **b != base && a.blocked_until <= q.runs);
            let timed = open.filter_map(|(b, a)| Some((*b, a.median(c.min_samples)?)));
            timed.min_by(|a, b| a.1.total_cmp(&b.1)).map(|(b, _)| b)
        };
        // After the baseline itself ran, its new median may condemn the adopted one.
        let rival = || q.adopted.filter(|a| *a != base).or_else(undecided);
        let subject = if backend == base { rival() } else { Some(backend) };
        let Some(subject) = subject.filter(|s| *s != base) else { return };
        let adopted = q.adopted == Some(subject);
        let Some(arm) = q.arms.get(&subject) else { return };
        let blocked = arm.blocked_until > q.runs;
        let recent = arm.recent_median(c.min_samples);
        let Some(time) = (if blocked { Some(f64::INFINITY) } else { recent }) else { return };
        let limit = base_time * if adopted { 1.0 + c.regression_margin } else { 1.0 - c.adopt_margin };
        if time > limit {
            if !blocked && let Some(arm) = q.arms.get_mut(&subject) {
                arm.block(q.runs, c.block_runs);
            }
            if adopted {
                self.change(fingerprint, None, ChangeReason::Regressed);
            }
        } else if !adopted {
            // Replace an adopted backend only by a clearly better one.
            let rival = q.adopted.and_then(|a| q.arms.get(&a)).and_then(|a| a.median(1));
            if rival.is_none_or(|r| time <= r * (1.0 - c.adopt_margin)) {
                self.change(fingerprint, Some(subject), ChangeReason::Faster);
            }
        }
    }

    fn change(&mut self, fingerprint: u64, to: Option<BackendId>, reason: ChangeReason) {
        let Some(q) = self.queries.get_mut(&fingerprint) else { return };
        let from = std::mem::replace(&mut q.adopted, to);
        q.since_recheck = 0;
        self.version += 1;
        if self.changes.len() == MAX_CHANGES {
            self.changes.pop_front();
        }
        self.changes.push_back(PolicyChange { version: self.version, fingerprint, from, to, reason });
    }

    /// Restore the choices in force at `version`. If the history does not reach back
    /// that far, all queries return to their baseline. Undone choices are blocked, so
    /// that they are not simply learned again at once.
    pub fn rollback_to(&mut self, version: u64) {
        let undo: Vec<PolicyChange> = self.changes.iter().filter(|c| c.version > version).copied().collect();
        let complete = undo.len() as u64 == self.version.saturating_sub(version);
        let mut target: BTreeMap<u64, Option<BackendId>> = BTreeMap::new();
        for c in undo.iter().rev() {
            target.insert(c.fingerprint, c.from);
        }
        if !complete {
            target = self.queries.keys().map(|k| (*k, None)).collect();
        }
        for (fingerprint, to) in target {
            let Some(q) = self.queries.get_mut(&fingerprint).filter(|q| q.adopted != to) else { continue };
            if let Some(arm) = q.adopted.and_then(|a| q.arms.get_mut(&a)) {
                arm.block(q.runs, self.config.block_runs);
            }
            self.change(fingerprint, to, ChangeReason::RolledBack);
        }
    }
}
