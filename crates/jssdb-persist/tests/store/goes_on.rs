//! Long random histories in which writes fail again and again, against a model. The store has to go on.
//! For more of them: SEED=2 RUNS=3000.

use crate::data::{Op, Rng, check_derived, content, op};
use crate::sim::{Fault, Sim};
use jssdb_persist::{Error, Store};
use jssdb_storage::Database;

fn env(n: &str, or: u64) -> u64 {
    std::env::var(n).ok().and_then(|s| s.parse().ok()).unwrap_or(or)
}

#[derive(Default, Debug)]
struct Seen { ok: usize, taken_back: usize, stuck: usize, freed: usize, refused: usize, restarts: usize, came_back: usize, opens_failed: usize }

trait Disk {
    fn before(&mut self, r: &mut Rng);
    fn calm(&mut self);
    /// Die. `known`: power may be lost, too.
    fn die(&mut self, r: &mut Rng, known: bool);
    fn open(&mut self) -> Result<Store, Error>;
}

fn go(d: &mut dyn Disk, r: &mut Rng, steps: usize, rows: &[usize], n: &mut Seen, tag: &str) {
    let mut model = Database::default();
    let mut s = d.open().unwrap();
    let mut open = None;
    // What a failed write would have made of it, while it is not taken back.
    let mut pending: Option<String> = None;
    for i in 0..steps {
        let c = format!("{tag} step {i}");
        if r.below(12) == 0 {
            open = None;
            drop(s);
            d.die(r, pending.is_none());
            n.restarts += 1;
            let mut tries = 0;
            s = loop {
                match d.open() {
                    Ok(s) => break s,
                    Err(e) => {
                        assert!(matches!(e, Error::Io(_) | Error::Full(_)), "{c}: {e}");
                        n.opens_failed += 1;
                        tries += 1;
                        d.die(r, false);
                        if tries > 3 { d.calm() }
                    }
                }
            };
            let got = content(s.database());
            if pending.take().is_some_and(|p| p == got) && got != content(&model) {
                n.came_back += 1;
                let names: Vec<_> = model.tables().map(|t| t.0.to_string()).collect();
                names.iter().for_each(|t| drop(model.remove(t)));
                s.database().tables().for_each(|(t, x)| model.insert(t.to_string(), x.clone()));
            }
            assert!(got == content(&model), "{c}: after a restart");
            check_derived(s.database());
        }
        let o = match r.below(8) {
            0 if open.is_none() => Op::Begin,
            1 if open.is_some() => Op::Write,
            2 if open.is_some() => Op::Finish,
            _ => { let m = r.pick(rows); op(r, &model, m) }
        };
        d.before(r);
        let was_stuck = s.has_failed();
        match o.run_beside(&mut s, &mut open) {
            Ok(()) => {
                n.ok += 1;
                n.freed += usize::from(was_stuck && !s.has_failed());
                o.model(&mut model);
            }
            Err(e) => {
                match &e {
                    Error::Rejected(m) => assert!(m.contains("the checkpoint is not complete") || m.contains("under way"), "{c}: {m}"),
                    Error::Failed => { assert!(was_stuck && s.has_failed(), "{c}"); n.refused += 1 }
                    Error::Io(_) | Error::Full(_) if s.has_failed() => {
                        n.stuck += 1;
                        if matches!(o, Op::Write) { assert!(was_stuck, "{c}") } else {
                            let mut after = Database::default();
                            model.tables().for_each(|(t, x)| after.insert(t.to_string(), x.clone()));
                            o.model(&mut after);
                            pending = Some(content(&after));
                        }
                    }
                    Error::Io(_) | Error::Full(_) => n.taken_back += 1,
                    e => panic!("{c}: {o:?} {e}"),
                }
            }
        }
        if !s.has_failed() { pending = None }
        assert!(content(s.database()) == content(&model), "{c}: in memory");
    }
    drop((open, s));
    d.die(r, pending.is_none());
    d.calm();
    let s = d.open().unwrap();
    let got = content(s.database());
    assert!(got == content(&model) || pending == Some(got), "{tag}: at the end");
}

struct Simulated(Sim);
impl Disk for Simulated {
    fn before(&mut self, r: &mut Rng) {
        if r.below(3) == 0 {
            let more = if r.below(2) == 0 { Fault::Once } else { Fault::For(1 + r.below(14)) };
            self.0.fail_in(1 + r.below(16), more);
        }
    }
    fn calm(&mut self) { self.0.restart_process() }
    fn die(&mut self, r: &mut Rng, known: bool) {
        if known && r.below(2) == 0 { self.0.lose_power() } else { self.0.restart_process() }
        if r.below(3) == 0 { self.0.fail_in(1 + r.below(6), Fault::Once) }
    }
    fn open(&mut self) -> Result<Store, Error> { self.0.open() }
}

#[test]
fn a_store_goes_on_after_many_errors() {
    let (from, mut n) = (env("SEED", 1) * 1_000_000, Seen::default());
    for seed in from..from + env("RUNS", 400) {
        go(&mut Simulated(Sim::new(seed)), &mut Rng(seed), 60, &[3, 8, 300], &mut n, &format!("seed {seed}"));
    }
    println!("{n:?}");
}
