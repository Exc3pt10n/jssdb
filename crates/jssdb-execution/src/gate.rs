//! Limits how many queries run at once.

use jssdb_types::{Cancel, Error, Result};
use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How often a waiting query looks at its token, which cannot wake it.
const POLL: Duration = Duration::from_millis(10);

/// Lets a fixed number of queries run and makes the others wait in order of arrival.
/// Queries that compete for cores, caches and memory bandwidth slow one another down
/// more than waiting does.
///
/// Short queries need not wait for long ones: when waiting takes too long, there is one more
/// place for trials. See `run`.
pub struct Gate {
    limit: usize,
    /// How long a trial may take, and how long a query waits for one unless the places have
    /// been stuck for that long already. Zero: no trials.
    short: Duration,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    running: usize,
    trial: bool,
    /// When a query last got a regular place.
    entered: Option<Instant>,
    /// The waiting queries by ticket, so oldest first, and since when they wait for a trial,
    /// if they may have one.
    waiting: BTreeMap<u64, Option<Instant>>,
    next: u64,
}

/// The right to run. Dropping it, also in a panic, lets the next query in.
pub struct Pass<'a> {
    gate: &'a Gate,
    trial: bool,
    /// How many queries were running when this one started, itself included.
    pub running: usize,
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        let mut s = self.gate.state();
        match self.trial {
            true => s.trial = false,
            false => s.running -= 1,
        }
        self.gate.changed.notify_all();
    }
}

impl Gate {
    /// A limit of 0 counts as 1.
    pub fn new(limit: usize) -> Gate {
        Gate { limit: limit.max(1), short: Duration::ZERO, state: Mutex::default(), changed: Condvar::new() }
    }

    /// Allow trials of this length, one at a time beyond the limit.
    pub fn with_trials(self, short: Duration) -> Gate {
        Gate { short, ..self }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Join the end of the queue.
    fn queue(&self, may_try: bool) -> u64 {
        let mut s = self.state();
        s.next += 1;
        let ticket = s.next;
        s.waiting.insert(ticket, may_try.then(Instant::now));
        ticket
    }

    /// Wait for a turn, or fail once `cancel` fires. A query must not enter twice:
    /// it could wait for itself.
    pub fn enter(&self, cancel: &Cancel) -> Result<Pass<'_>> {
        self.wait(self.queue(false), cancel)
    }

    /// Wait for a turn and call `query` with the number of running queries and a token that
    /// it has to check. While longer queries hold all places, it may be called early, as a
    /// trial. If that takes too long, its token fires, and `query` is called once more, from
    /// the start, when its regular turn comes. It keeps its place in the queue for that, and
    /// there is only one trial per query, so long queries are not held up for ever.
    pub fn run<T>(&self, cancel: &Cancel, query: impl Fn(usize, &Cancel) -> Result<T>) -> Result<T> {
        let ticket = self.queue(!self.short.is_zero());
        let pass = self.wait(ticket, cancel)?;
        if pass.trial {
            let result = query(pass.running, &cancel.with_timeout(self.short));
            drop(pass);
            // The deadline was that of the trial if the caller's token has not fired.
            if !matches!(result, Err(Error::DeadlineExceeded)) || cancel.check().is_err() {
                return result;
            }
            self.state().waiting.insert(ticket, None);
            let pass = self.wait(ticket, cancel)?;
            return query(pass.running, cancel);
        }
        query(pass.running, cancel)
    }

    fn wait(&self, ticket: u64, cancel: &Cancel) -> Result<Pass<'_>> {
        let mut s = self.state();
        loop {
            let checked = cancel.check();
            let first = s.waiting.first_key_value().is_some_and(|(t, _)| *t == ticket);
            let regular = first && s.running < self.limit;
            if checked.is_ok() && !regular && !self.trial_is_due(&s, ticket) {
                s = self.changed.wait_timeout(s, POLL).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            s.waiting.remove(&ticket);
            // The next in line may have been waiting only for this one, or there may be
            // room for one more.
            self.changed.notify_all();
            checked?;
            if regular {
                s.running += 1;
                s.entered = Some(Instant::now());
            } else {
                s.trial = true;
            }
            return Ok(Pass { gate: self, trial: !regular, running: s.running + usize::from(s.trial) });
        }
    }

    /// Is it time for a trial, and this query the first in line for one?
    fn trial_is_due(&self, s: &State, ticket: u64) -> bool {
        if s.trial || s.running < self.limit {
            return false;
        }
        let first = s.waiting.iter().find_map(|(t, since)| since.map(|since| (*t, since)));
        first.is_some_and(|(t, since)| {
            t == ticket && s.entered.map_or(since, |e| e.min(since)).elapsed() >= self.short
        })
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.state().waiting.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread::{scope, sleep, yield_now};

    #[test]
    fn never_more_than_the_limit_run_and_all_get_their_turn() {
        for limit in [0, 1, 3] {
            let (gate, live) = (Gate::new(limit), Cancel::new());
            let (now, most, done) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
            scope(|s| {
                for _ in 0..12 {
                    s.spawn(|| {
                        for _ in 0..20 {
                            let _pass = gate.enter(&live).unwrap();
                            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                            sleep(Duration::from_micros(100));
                            now.fetch_sub(1, Ordering::SeqCst);
                            done.fetch_add(1, Ordering::SeqCst);
                        }
                    });
                }
            });
            assert_eq!((most.into_inner(), done.into_inner()), (limit.max(1), 240));
        }
    }

    #[test]
    fn queries_enter_in_order_and_one_that_gives_up_blocks_nobody() {
        let (gate, live, quits) = (Gate::new(1), Cancel::new(), Cancel::new());
        let order = Mutex::new(vec![]);
        let first = gate.enter(&live).unwrap();
        scope(|s| {
            for i in 0..6 {
                let (gate, order, token) = (&gate, &order, if i % 3 == 0 { &quits } else { &live });
                s.spawn(move || match gate.enter(token) {
                    Ok(_pass) => order.lock().unwrap().push(i),
                    Err(e) => assert_eq!((e, i % 3), (Error::Cancelled, 0)),
                });
                while gate.waiting() <= i {
                    yield_now();
                }
            }
            quits.cancel();
            while gate.waiting() > 4 {
                yield_now();
            }
            drop(first);
        });
        assert_eq!(*order.lock().unwrap(), [1, 2, 4, 5]);
    }

    #[test]
    fn waiting_ends_at_the_deadline_and_a_panic_gives_the_place_back() {
        let (gate, live) = (Gate::new(1), Cancel::new());
        let pass = gate.enter(&live).unwrap();
        let limited = live.with_timeout(Duration::from_millis(20));
        assert_eq!(gate.enter(&limited).err(), Some(Error::DeadlineExceeded));
        drop(pass);
        let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _pass = gate.enter(&live).unwrap();
            panic!("query");
        }));
        assert!(crash.is_err() && gate.enter(&live).is_ok());
    }

    /// Long enough that a busy machine does not end a trial by accident.
    const SHORT: Duration = Duration::from_millis(200);

    /// Runs until its token fires.
    fn endless(_: usize, cancel: &Cancel) -> Result<()> {
        loop {
            cancel.check()?;
            sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn short_queries_overtake_long_ones_and_long_ones_keep_their_order() {
        let gate = Gate::new(2).with_trials(SHORT);
        let (gate, live) = (&gate, &Cancel::new());
        let order = &Mutex::new(vec![]);
        scope(|s| {
            let blockers = [gate.enter(live).unwrap(), gate.enter(live).unwrap()];
            // Two that are too long for a trial, then a short one.
            for i in 0..2 {
                s.spawn(move || {
                    let calls = AtomicUsize::new(0);
                    let r = gate.run(live, |running, token| {
                        assert!(running <= 3);
                        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                            return endless(running, token);
                        }
                        order.lock().unwrap().push(i);
                        Ok(())
                    });
                    assert_eq!((r, calls.into_inner()), (Ok(()), 2));
                });
                while gate.state().next < 3 + i {
                    yield_now();
                }
            }
            assert_eq!(gate.run(live, |running, _| Ok(running)), Ok(3));
            // Both had their trial before it, and each has only one.
            while gate.waiting() < 2 {
                yield_now();
            }
            sleep(SHORT * 2);
            assert_eq!((gate.waiting(), gate.state().trial), (2, false));
            assert!(order.lock().unwrap().is_empty());
            // One place, so that they follow each other.
            let [a, _b] = blockers;
            drop(a);
            while order.lock().unwrap().len() < 2 {
                yield_now();
            }
        });
        assert_eq!(*order.lock().unwrap(), [0, 1]);
        assert_eq!(gate.state().running, 0);
    }

    #[test]
    fn a_trial_waits_until_the_places_are_stuck_and_only_happens_if_allowed() {
        let (gate, live) = (Gate::new(1).with_trials(SHORT), Cancel::new());
        // With a free place there is no trial, so no deadline either.
        let start = Instant::now();
        assert_eq!(gate.run(&live, |n, token| { sleep(SHORT * 2); token.check().map(|()| n) }), Ok(1));
        assert!(start.elapsed() >= SHORT * 2);
        let start = Instant::now();
        let pass = gate.enter(&live).unwrap();
        assert_eq!(gate.run(&live, |n, _| Ok(n)), Ok(2));
        assert!(start.elapsed() >= SHORT);
        drop(pass);
        let gate = Gate::new(1);
        let _pass = gate.enter(&live).unwrap();
        let limited = live.with_timeout(SHORT);
        assert_eq!(gate.run(&limited, |n, _| Ok(n)), Err(Error::DeadlineExceeded));
    }

    #[test]
    fn a_trial_ends_with_the_callers_token_an_error_or_a_panic() {
        let (gate, live) = (Gate::new(1).with_trials(SHORT), Cancel::new());
        let _pass = gate.enter(&live).unwrap();
        sleep(SHORT);
        let calls = AtomicUsize::new(0);
        let counted = |n, token: &Cancel| {
            calls.fetch_add(1, Ordering::SeqCst);
            endless(n, token)
        };
        // The caller's deadline lies within the trial.
        assert_eq!(gate.run(&live.with_timeout(SHORT / 2), counted), Err(Error::DeadlineExceeded));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // It lies after it, so the query is waiting for its regular turn.
        assert_eq!(gate.run(&live.with_timeout(SHORT * 2), counted), Err(Error::DeadlineExceeded));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let e = Error::ResourceLimit("memory".into());
        assert_eq!(gate.run(&live, |_, _| Err::<(), _>(e.clone())), Err(e.clone()));
        let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            gate.run(&live, |_, _| -> Result<()> { panic!("query") })
        }));
        assert!(crash.is_err());
        assert_eq!((gate.waiting(), gate.run(&live, |n, _| Ok(n))), (0, Ok(2)));
    }
}
