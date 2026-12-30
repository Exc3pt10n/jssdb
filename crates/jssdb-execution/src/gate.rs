//! Limits how many queries run at once.

use jssdb_types::{Cancel, Result};
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// How often a waiting query looks at its token, which cannot wake it.
const POLL: Duration = Duration::from_millis(10);

/// Lets a fixed number of queries run and makes the others wait in order of arrival.
/// Queries that compete for cores, caches and memory bandwidth slow one another down
/// more than waiting does.
pub struct Gate {
    limit: usize,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    running: usize,
    /// Tickets of the waiting queries, oldest first.
    waiting: VecDeque<u64>,
    next: u64,
}

/// The right to run. Dropping it, also in a panic, lets the next query in.
pub struct Pass<'a> {
    gate: &'a Gate,
    /// How many queries were running when this one started, itself included.
    pub running: usize,
}

impl Drop for Pass<'_> {
    fn drop(&mut self) {
        self.gate.state().running -= 1;
        self.gate.changed.notify_all();
    }
}

impl Gate {
    /// A limit of 0 counts as 1.
    pub fn new(limit: usize) -> Gate {
        Gate { limit: limit.max(1), state: Mutex::default(), changed: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wait for a turn, or fail once `cancel` fires. A query must not enter twice:
    /// it could wait for itself.
    pub fn enter(&self, cancel: &Cancel) -> Result<Pass<'_>> {
        let mut s = self.state();
        let ticket = s.next;
        s.next += 1;
        s.waiting.push_back(ticket);
        loop {
            if let Err(e) = cancel.check() {
                s.waiting.retain(|t| *t != ticket);
                // The next in line may have been waiting only for this one.
                self.changed.notify_all();
                return Err(e);
            }
            if s.running < self.limit && s.waiting.front() == Some(&ticket) {
                s.waiting.pop_front();
                s.running += 1;
                // There may be room for one more.
                self.changed.notify_all();
                return Ok(Pass { gate: self, running: s.running });
            }
            s = self.changed.wait_timeout(s, POLL).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.state().waiting.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::Error;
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
}
