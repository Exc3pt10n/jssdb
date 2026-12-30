//! The learner in simulated environments whose true costs are known.

use jssdb_optimizer::*;
use std::time::Duration;

const V: BackendId = BackendId::Vectorized { threads: 8 };
const J: BackendId = BackendId::Jit { threads: 8 };
const G: BackendId = BackendId::Gpu;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (self.0 ^ (self.0 >> 33)).wrapping_mul(0xff51_afd7_ed55_8ccd) >> 11
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 { self.next() as f64 / (1u64 << 53) as f64 }
}

fn ns(v: f64) -> Duration { Duration::from_nanos(v as u64) }
fn candidate(backend: BackendId, execute: f64) -> Candidate { Candidate { backend, execute, one_time: 0.0 } }
fn done(t: f64) -> Outcome { Outcome::Finished { one_time: Duration::ZERO, execute: ns(t) } }

/// Run once, stopping at the time limit like a caller that can cancel. Returns the
/// backend and the extra time compared with `normal`.
fn step(l: &mut Learner, q: u64, c: &[Candidate], time: &mut dyn FnMut(BackendId) -> f64) -> (BackendId, Choice, f64) {
    let d = l.decide(q, c).unwrap();
    let (b, choice, limit) = (d.backend(), d.choice(), d.time_limit());
    let t = time(b);
    match limit {
        Some(limit) if ns(t) > limit => {
            l.observe(d, Outcome::Aborted { elapsed: limit });
            (b, choice, limit.as_nanos() as f64)
        }
        _ => {
            l.observe(d, done(t));
            (b, choice, t)
        }
    }
}

#[test]
fn converges_to_the_fastest_despite_noise_and_outliers() {
    for seed in 0..50 {
        let mut l = Learner::new(LearnerConfig { seed, ..LearnerConfig::default() });
        let c = [candidate(V, 1e6), candidate(J, 1.2e6), candidate(G, 1.8e6)];
        let mut r = Rng(seed);
        let mut time = |b| {
            let base = if b == V { 1e6 } else if b == J { 0.5e6 } else { 1.5e6 };
            // One run in twenty is disturbed by something else on the machine.
            base * (0.95 + 0.1 * r.unit()) * if r.unit() < 0.05 { 8.0 } else { 1.0 }
        };
        let late: Vec<_> = (0..600).map(|_| step(&mut l, 7, &c, &mut time)).skip(300).collect();
        let good = late.iter().filter(|(b, ..)| *b == J).count();
        assert!(good * 10 >= late.len() * 6, "seed {seed}: {good} of {}", late.len());
        assert!(l.spent() <= Duration::from_secs(1));
    }
}

#[test]
fn same_seed_same_decisions() {
    let run = |seed| {
        let mut l = Learner::new(LearnerConfig { seed, ..LearnerConfig::default() });
        let mut time = |b| if b == V { 1e6 } else { 1.1e6 };
        let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
        (0..200).map(|q| step(&mut l, q % 3, &c, &mut time).0).collect::<Vec<_>>()
    };
    assert_eq!(run(5), run(5));
    assert_ne!(run(5), run(6));
}

#[test]
fn far_predictions_and_expensive_compilation_are_not_tried() {
    let mut l = Learner::new(LearnerConfig { explore_every: 1, ..LearnerConfig::default() });
    let compile = Candidate { backend: J, execute: 1e6, one_time: 50e6 };
    for run in 1..=200u64 {
        let d = l.decide(1, &[candidate(V, 1e6), candidate(G, 2.1e6), compile]).unwrap();
        assert_ne!(d.backend(), G);
        // 50 ms of compilation needs 50 runs of 1 ms first.
        assert!(d.backend() == V || run >= 50, "run {run}");
        l.observe(d, done(1e6));
    }
}

/// Whatever predictions and times do, true extra time stays within the budget if
/// time limits are respected, and only candidates are ever returned.
#[test]
fn budget_holds_in_hostile_environments() {
    for seed in 0..300u64 {
        let mut r = Rng(seed);
        let budget = 1e5 + r.unit() * 1e8;
        let config = LearnerConfig {
            seed,
            budget: ns(budget),
            explore_factor: [1.0, 2.0, 50.0, f64::NAN][seed as usize % 4],
            explore_every: 1 + seed % 3,
            min_samples: 1 + seed as usize % 4,
            max_queries: 5,
            recheck_every: 4,
            block_runs: 3,
            ..LearnerConfig::default()
        };
        let mut l = Learner::new(config);
        let mut spent_reported = 0.0;
        let mut open: Vec<(Decision, f64)> = Vec::new();
        for _ in 0..3000 {
            let q = r.next() % 8;
            let mut c = Vec::new();
            for b in [V, J, G] {
                let odd = [0.0, -1.0, f64::NAN, f64::INFINITY, 1e300, 1e3];
                let pick = |r: &mut Rng| {
                    if r.unit() < 0.2 { odd[r.next() as usize % odd.len()] } else { 1e6 * r.unit() }
                };
                let (execute, one_time) = (pick(&mut r), if r.unit() < 0.7 { 0.0 } else { pick(&mut r) });
                if r.unit() < 0.8 { c.push(Candidate { backend: b, execute, one_time }); }
            }
            let Some(d) = l.decide(q, &c) else { assert!(c.is_empty()); continue };
            assert!(c.iter().any(|x| x.backend == d.backend()));
            // Several queries are in flight at once.
            open.push((d, 10f64.powf(3.0 + 6.0 * r.unit())));
            while open.len() > 4 || (!open.is_empty() && r.unit() < 0.5) {
                let (d, t) = open.swap_remove(r.next() as usize % open.len());
                let limit = d.time_limit().map(|l| l.as_nanos() as f64);
                let before = l.spent();
                let outcome = match limit {
                    Some(limit) if t > limit => Outcome::Aborted { elapsed: ns(limit) },
                    _ if r.unit() < 0.1 => Outcome::Discarded { elapsed: ns(t) },
                    _ if r.unit() < 0.02 => continue, // Lost: `d` is never observed.
                    _ => done(t),
                };
                let explored = d.choice() == Choice::Explore;
                l.observe(d, outcome);
                assert!(explored || l.spent() == before, "only exploration is charged");
                assert!(l.spent() >= before);
                spent_reported = l.spent().as_nanos() as f64;
            }
        }
        assert!(spent_reported <= budget, "seed {seed}: {spent_reported} of {budget}");
    }
}

/// The same, with the extra time computed here instead of asking the learner, many
/// decisions in flight, and a budget that is too small for all there is to try.
#[test]
fn true_extra_time_stays_within_a_scarce_budget() {
    for seed in 0..50 {
        let budget = 2e7;
        let mut l = Learner::new(LearnerConfig { seed, budget: ns(budget), ..LearnerConfig::default() });
        let c = [candidate(V, 1e6), candidate(J, 1.2e6), candidate(G, 1.5e6)];
        let mut extra = 0.0;
        for _ in 0..50 {
            let batch: Vec<_> = (0..60).map(|q| l.decide(q, &c).unwrap()).collect();
            for (q, d) in batch.into_iter().enumerate() {
                let limit = d.time_limit().map_or(f64::INFINITY, |l| l.as_nanos() as f64);
                let t = if d.backend() == V { 1e6 } else if q % 2 == 0 { 1.4e6 } else { 1e9 };
                let stopped = t > limit;
                extra += if stopped { limit } else { t - 1e6 };
                l.observe(d, if stopped { Outcome::Aborted { elapsed: ns(limit) } } else { done(t) });
            }
        }
        assert!(extra <= budget && extra > budget * 0.8, "seed {seed}: {extra} of {budget}");
        assert_eq!(l.spent().as_nanos() as f64, extra);
    }
}

/// Without cancellation one slow run can overshoot, and then exploration is over.
#[test]
fn an_overshoot_ends_exploration() {
    let config = LearnerConfig { explore_every: 1, budget: ns(1e7), ..LearnerConfig::default() };
    let mut l = Learner::new(config);
    let c = [candidate(V, 1e6), candidate(J, 1e6 + 1.0)];
    let mut explored = 0;
    for _ in 0..500 {
        let d = l.decide(1, &c).unwrap();
        explored += u32::from(d.choice() == Choice::Explore);
        let t = if d.backend() == V { 1e6 } else { 1e9 };
        l.observe(d, done(t));
    }
    assert_eq!(explored, 1);
}

#[test]
fn guard_drops_a_regression_and_blocks_it() {
    let config = LearnerConfig { explore_every: 1, block_runs: 50, ..LearnerConfig::default() };
    let mut l = Learner::new(config);
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let mut good = |b| if b == V { 1e6 } else { 0.5e6 };
    (0..20).for_each(|_| _ = step(&mut l, 1, &c, &mut good));
    assert_eq!(l.decide(1, &c).unwrap().choice(), Choice::Learned);
    // The learned backend becomes slow: at most `min_samples + 1` runs are affected.
    let mut bad = |b| if b == V { 1e6 } else { 3e6 };
    let runs: Vec<_> = (0..40).map(|_| step(&mut l, 1, &c, &mut bad)).collect();
    let slow = runs.iter().filter(|(b, ..)| *b == J).count();
    assert!(slow <= 4, "{slow} slow runs");
    let last = l.changes().last().unwrap();
    assert_eq!((last.from, last.to, last.reason), (Some(J), None, ChangeReason::Regressed));
}

/// A baseline that becomes fast again is noticed, although it no longer runs.
#[test]
fn baseline_is_rechecked() {
    let mut l = Learner::new(LearnerConfig::default());
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let mut before = |b| if b == V { 1e6 } else { 0.6e6 };
    (0..60).for_each(|_| _ = step(&mut l, 1, &c, &mut before));
    let mut after = |b| if b == V { 0.2e6 } else { 0.6e6 };
    let runs: Vec<_> = (0..600).map(|_| step(&mut l, 1, &c, &mut after)).collect();
    assert!(runs[400..].iter().filter(|(b, ..)| *b == V).count() > 180);
}

#[test]
fn off_switch_and_rollback() {
    let config = LearnerConfig { explore_every: 1, ..LearnerConfig::default() };
    let mut l = Learner::new(config);
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let mut time = |b| if b == V { 1e6 } else { 0.5e6 };
    let v0 = l.version();
    (0..20).for_each(|_| _ = step(&mut l, 1, &c, &mut time));
    assert!(l.version() > v0);
    l.set_enabled(false);
    for _ in 0..20 {
        assert_eq!(step(&mut l, 1, &c, &mut time).1, Choice::Baseline);
    }
    l.set_enabled(true);
    assert_eq!(l.decide(1, &c).unwrap().backend(), J);
    l.rollback_to(v0);
    for _ in 0..20 {
        assert_eq!(step(&mut l, 1, &c, &mut time).0, V);
    }
    assert!(l.decide(1, &[]).is_none());
}
