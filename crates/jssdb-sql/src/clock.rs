//! The point in time that `NOW()` and its like stand for. It is the same everywhere in a statement, also in the
//! views it reads, whose texts are parsed on the way.

use std::cell::Cell;
use std::time::{SystemTime, UNIX_EPOCH};

thread_local! {
    static READ: Cell<Option<i64>> = const { Cell::new(None) };
}

/// Calls `f` for one statement, and says whether it has asked for the time.
pub fn with_clock<T>(f: impl FnOnce() -> T) -> (T, bool) {
    READ.set(None);
    let out = f();
    (out, READ.take().is_some())
}

/// Microseconds since 1970 in UTC.
pub fn now() -> i64 {
    let time = READ.get().unwrap_or_else(|| {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        i64::try_from(since.as_micros()).unwrap_or(i64::MAX)
    });
    READ.set(Some(time));
    time
}
