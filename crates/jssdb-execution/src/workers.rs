//! Threads for one query.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::Scope;

struct Job<'e, T> {
    /// Threads that may still be started.
    left: AtomicUsize,
    more: &'e (dyn Fn() -> bool + Sync),
    work: &'e (dyn Fn() -> T + Sync),
    done: Mutex<Vec<T>>,
}

/// Run `work` on this thread and on up to `threads - 1` others; it should take
/// pieces off a shared list until none are left. Starting a thread takes as long as
/// processing many thousand rows, so this thread starts one helper and gets to work,
/// and every helper starts up to two more, each only while `more` says that enough
/// is left to do. Short queries thus finish before many threads were started.
pub fn spread<T: Send>(threads: usize, more: &(dyn Fn() -> bool + Sync), work: &(dyn Fn() -> T + Sync)) -> Vec<T> {
    let job = Job { left: AtomicUsize::new(threads.saturating_sub(1)), more, work, done: Mutex::new(vec![]) };
    std::thread::scope(|s| run(s, &job, 1));
    job.done.into_inner().unwrap_or_else(PoisonError::into_inner)
}

fn run<'s, T: Send>(s: &'s Scope<'s, '_>, job: &'s Job<'_, T>, helpers: usize) {
    for _ in 0..helpers {
        let free = || job.left.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok();
        if !(job.more)() || !free() {
            break;
        }
        s.spawn(|| run(s, job, 2));
    }
    let result = (job.work)();
    job.done.lock().unwrap_or_else(PoisonError::into_inner).push(result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_work_is_done_once_by_a_bounded_number_of_threads() {
        for threads in [0, 1, 2, 5, 24] {
            for pieces in [0, 1, 2, 7, 1000] {
                let next = AtomicUsize::new(0);
                let work = || {
                    let mut mine = vec![];
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= pieces {
                            return mine;
                        }
                        mine.push(i);
                        std::thread::yield_now();
                    }
                };
                let parts = spread(threads, &|| next.load(Ordering::Relaxed) < pieces, &work);
                assert!((1..=threads.max(1)).contains(&parts.len()));
                let mut all = parts.concat();
                all.sort_unstable();
                assert!(all.into_iter().eq(0..pieces));
            }
        }
    }

    #[test]
    #[should_panic]
    fn a_panicking_worker_is_not_ignored() {
        let first = AtomicUsize::new(0);
        spread(2, &|| true, &|| if first.fetch_add(1, Ordering::Relaxed) == 1 { panic!("worker") });
    }
}
