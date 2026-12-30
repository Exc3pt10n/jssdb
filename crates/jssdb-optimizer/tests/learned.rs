//! Saving what the learner knows, and going on with it in another process.

use jssdb_optimizer::*;
use std::time::Duration;

const V: BackendId = BackendId::Vectorized { threads: 8 };
const J: BackendId = BackendId::Jit { threads: 8 };
const G: BackendId = BackendId::Gpu;
const HERE: &str = "build 1; cpu A";

fn candidate(backend: BackendId, execute: f64) -> Candidate { Candidate { backend, execute, one_time: 0.0 } }

fn learner() -> Learner {
    Learner::new(LearnerConfig { budget: Duration::from_secs(3600), ..LearnerConfig::default() })
}

fn step(l: &mut Learner, q: u64, c: &[Candidate], one_time: f64, time: impl Fn(BackendId) -> f64) -> (BackendId, Choice) {
    let ns = |v: f64| Duration::from_nanos(v as u64);
    let d = l.decide(q, c).unwrap();
    let (b, choice) = (d.backend(), d.choice());
    let one_time = if b == V { 0.0 } else { one_time };
    l.observe(d, Outcome::Finished { one_time: ns(one_time), execute: ns(time(b)) });
    (b, choice)
}

fn reload(l: &Learner) -> Learner {
    let mut new = learner();
    let Loaded::Used(r) = new.load(l.save(HERE).as_bytes(), HERE).unwrap() else { panic!("same environment") };
    assert_eq!(r.rejected, 0);
    new
}

fn favour_jit(b: BackendId) -> f64 {
    if b == V { 1e6 } else if b == J { 0.5e6 } else { 1.5e6 }
}

#[test]
fn a_reloaded_learner_decides_like_the_one_that_went_on() {
    let c = [candidate(V, 1e6), candidate(J, 1.2e6), candidate(G, 1.8e6)];
    for runs in [0, 1, 5, 20, 100, 700] {
        let mut a = learner();
        (0..runs).for_each(|i| _ = step(&mut a, i % 3, &c, 0.0, favour_jit));
        let mut b = reload(&a);
        assert_eq!(a.save(HERE), b.save(HERE));
        for i in 0..300 {
            // The adopted backend gets slow, so that the guard is compared as well.
            let time = |b| if b == J && i > 150 { 4e6 } else { favour_jit(b) };
            assert_eq!(step(&mut a, i % 4, &c, 0.0, time), step(&mut b, i % 4, &c, 0.0, time), "{runs} {i}");
        }
        assert_eq!(a.save(HERE), b.save(HERE));
    }
}

/// A process per query, which is how the command line runs them.
#[test]
fn processes_that_run_one_query_learn_together() {
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    // Each of them has to compile, so that is part of the price.
    for (compile, want) in [(0.1e6, J), (0.8e6, V)] {
        let mut l = learner();
        let mut used = Vec::new();
        for _ in 0..200 {
            used.push(step(&mut l, 1, &c, compile, favour_jit).0);
            l = reload(&l);
        }
        let late = used[100..].iter().filter(|b| **b == want).count();
        assert!(late >= 90, "{want}: {late}");
    }
}

#[test]
fn nothing_is_taken_from_elsewhere() {
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let mut l = learner();
    (0..50).for_each(|_| _ = step(&mut l, 1, &c, 0.0, favour_jit));
    let (text, before) = (l.save(HERE), learner().save("build 2; cpu A"));
    let mut other = learner();
    assert_eq!(other.load(text.as_bytes(), "build 2; cpu A").unwrap(), Loaded::Foreign(HERE.into()));
    assert_eq!(other.save("build 2; cpu A"), before);
    for wrong in ["", "jssdb-telemetry 1\n", "jssdb-learned 2\n", "k:i64\n1\n"] {
        assert!(other.load(wrong.as_bytes(), HERE).is_err(), "{wrong}");
    }
    // A name with a line break must not end the line.
    let odd = "cpu\nB\r";
    assert!(matches!(other.load(l.save(odd).as_bytes(), odd).unwrap(), Loaded::Used(_)));
    assert_eq!(other.decide(1, &c).unwrap().backend(), J);
}

#[test]
fn a_choice_needs_times_that_justify_it() {
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let choice = |arms: &str| {
        let mut l = learner();
        let line = format!("{:016x} 40 0 v8 j8 {arms}", 1);
        let text = format!("jssdb-learned 1\n{HERE}\n{}\n", line.trim_end());
        assert_eq!(l.load(text.as_bytes(), HERE).unwrap(), Loaded::Used(LoadReport { accepted: 1, rejected: 0 }));
        l.decide(1, &c).unwrap().choice()
    };
    assert_eq!(choice("j8:1:0:0:5,5,5 v8:1:0:0:9,9,9"), Choice::Learned);
    for arms in [
        "",
        "j8:1:0:0:5,5,5",
        "j8:1:0:0:5,5 v8:1:0:0:9,9,9",
        "j8:1:0:0:5,5,5 v8:1:0:0:9,9",
        "j8:1:0:0:19,19,19 v8:1:0:0:9,9,9",
        "j8:1:99:1:5,5,5 v8:1:0:0:9,9,9",
    ] {
        assert_ne!(choice(arms), Choice::Learned, "{arms}");
    }
}

#[test]
fn damaged_lines_are_skipped_and_do_no_harm() {
    let good = "0000000000000001 40 0 v8 j8 j8:1:0:0:5,5,5 v8:1:0:0:9,9,9";
    for bad in [
        "1 40 0 v8 j8", "0000000000000001 40 0 v8", "0000000000000001 -1 0 v8 j8", "0000000000000001 4 0 x j8",
        "0000000000000001 40 0 v8 j8 j8:1:0:0:NaN", "0000000000000001 40 0 v8 j8 j8:1:0:0:-5",
        "0000000000000001 40 0 v8 j8 j8:1:0:0:1e300", "0000000000000001 40 0 v8 j8 j8:2:0:0:5",
        "0000000000000001 40 0 v8 j8 j8:1:0:0:5 j8:1:0:0:5", "0000000000000001 40 0 v8 j8 j8:1:0:0",
        "0000000000000001 40 0 v8 j8 ", "0000000000000001 99999999999999999999 0 v8 j8",
    ] {
        let text = format!("jssdb-learned 1\n{HERE}\n{bad}\n{good}\n");
        let report = learner().load(text.as_bytes(), HERE).unwrap();
        assert_eq!(report, Loaded::Used(LoadReport { accepted: 1, rejected: 1 }), "{bad}");
    }

    // Random changes, including to the largest numbers allowed.
    let c = [candidate(V, 1e6), candidate(J, 1.2e6), candidate(G, 1.5e6)];
    let extreme = format!("{:016x} {n} {n} v8 j8 j8:1:{m}:{b}:5,5,5 v8:1:{m}:{b}:9,9,9 g:0:0:{b}:{n}",
        2, n = 1_000_000_000_000_000_000u64, m = u64::MAX, b = u32::MAX);
    let text = format!("jssdb-learned 1\n{HERE}\n{good}\n{extreme}\n");
    let start = text.len() - good.len() - extreme.len() - 2;
    let mut r = 1u64;
    let mut next = |n: usize| {
        r = r.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (r >> 33) as usize % n
    };
    let mut accepted = 0;
    for i in 0..5000 {
        let mut bytes = text.clone().into_bytes();
        for _ in 0..i % 4 {
            let at = start + next(bytes.len() - start);
            bytes[at] = b"0123456789:, -vjg.e\n\xff"[next(21)];
        }
        let mut l = learner();
        let Loaded::Used(report) = l.load(&bytes, HERE).unwrap() else { panic!("the environment is intact") };
        accepted += report.accepted;
        for run in 0..40 {
            let time = |b| if run % 2 == 0 { 1e9 } else { favour_jit(b) };
            step(&mut l, 1 + run % 2, &c, 0.0, time);
        }
        assert_eq!(reload(&l).save(HERE), l.save(HERE));
    }
    assert!(accepted > 5000, "{accepted}");
}

#[test]
fn a_rollback_undoes_loading() {
    let c = [candidate(V, 1e6), candidate(J, 1.2e6)];
    let mut a = learner();
    (0..50).for_each(|_| _ = step(&mut a, 1, &c, 0.0, favour_jit));
    let mut b = learner();
    let before = b.version();
    b.load(a.save(HERE).as_bytes(), HERE).unwrap();
    assert_eq!(b.decide(1, &c).unwrap().backend(), J);
    b.rollback_to(b.version());
    assert_eq!(b.decide(1, &c).unwrap().backend(), J);
    b.rollback_to(before);
    assert_eq!(b.decide(1, &c).unwrap().backend(), V);
}

#[test]
fn smaller_limits_keep_what_is_most_recent() {
    let c = [candidate(V, 1e6)];
    let mut a = learner();
    for run in 0..9 {
        (0..10).for_each(|q| _ = step(&mut a, q, &c, 0.0, |_| f64::from(run)));
    }
    let mut b = Learner::new(LearnerConfig { max_queries: 3, window: 4, ..LearnerConfig::default() });
    b.load(a.save(HERE).as_bytes(), HERE).unwrap();
    let text = b.save(HERE);
    let lines: Vec<&str> = text.lines().skip(2).collect();
    assert_eq!(lines.len(), 3, "{text}");
    for (line, q) in lines.iter().zip(7..) {
        assert!(line.starts_with(&format!("{q:016x} ")) && line.ends_with(":5,6,7,8"), "{line}");
    }
}

/// With another cost model the baseline may change to a backend that is known to be
/// slower. What was measured about the old one must not be stuck.
#[test]
fn the_old_baseline_is_adopted_if_the_new_one_is_slower() {
    let mut l = learner();
    (0..10).for_each(|_| _ = step(&mut l, 1, &[candidate(J, 1e6), candidate(V, 5e6)], 0.0, favour_jit));
    let mut l = reload(&l);
    let c = [candidate(V, 1e6), candidate(J, 5e6)];
    let used: Vec<_> = (0..10).map(|_| step(&mut l, 1, &c, 0.0, favour_jit)).collect();
    assert_eq!(used[2], (V, Choice::Baseline));
    assert_eq!(used[3], (J, Choice::Learned));
}

/// Compiling makes the JIT the second choice at first. Once it is adopted and its code
/// is there, it is also the baseline, and the other backend must stay in the running.
#[test]
fn an_adopted_backend_that_becomes_the_baseline_still_has_a_rival() {
    let cold = [candidate(V, 1e6), Candidate { backend: J, execute: 0.8e6, one_time: 1e6 }];
    let warm = [candidate(V, 1e6), candidate(J, 0.8e6)];
    let mut l = learner();
    while step(&mut l, 1, &cold, 0.0, favour_jit) != (J, Choice::Learned) {}
    (0..20).for_each(|_| _ = step(&mut l, 1, &warm, 0.0, favour_jit));
    let slow_jit = |b| if b == J { 4e6 } else { 1e6 };
    let used: Vec<_> = (0..1000).map(|_| step(&mut l, 1, &warm, 0.0, slow_jit).0).collect();
    assert!(used[500..].iter().filter(|b| **b == V).count() > 400);
}
