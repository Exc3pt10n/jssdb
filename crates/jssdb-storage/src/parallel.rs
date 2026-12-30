use std::num::NonZero;
use std::sync::Mutex;

/// Threads worth starting for work that keeps the CPU busy.
pub(crate) fn available() -> usize {
    std::thread::available_parallelism().map_or(1, NonZero::get)
}

/// Apply `f` to every item on up to `threads` threads, the calling one included.
/// Results keep the order of the items. Only one thread at a time runs `items`,
/// and at most one item per thread is held, so this also suits items that are read.
pub(crate) fn map<T, R: Send>(
    items: impl Iterator<Item = T> + Send,
    threads: usize,
    f: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let items = Mutex::new(items.enumerate());
    let work = || {
        let mut done = Vec::new();
        loop {
            // A statement of its own, so that the lock is released before `f` runs.
            let next = items.lock().expect("no thread panicked").next();
            let Some((i, item)) = next else { return done };
            done.push((i, f(item)));
        }
    };
    let mut done = std::thread::scope(|s| {
        let others: Vec<_> = (1..threads).map(|_| s.spawn(work)).collect();
        let mut done = work();
        for o in others {
            done.extend(o.join().unwrap_or_else(|e| std::panic::resume_unwind(e)));
        }
        done
    });
    done.sort_unstable_by_key(|(i, _)| *i);
    done.into_iter().map(|(_, r)| r).collect()
}
