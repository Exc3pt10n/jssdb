//! Stopping a running query from outside.

use crate::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Asks a query to stop, by hand or at a deadline. Clones share one state. Execution
/// checks it between pieces of work, so a query stops soon but not at once.
#[derive(Clone, Debug, Default)]
pub struct Cancel {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl Cancel {
    /// Never fires unless `cancel` is called.
    pub fn new() -> Self {
        Cancel::default()
    }

    /// Fires at `deadline` too. The flag is shared with `self`.
    pub fn with_deadline(&self, deadline: Instant) -> Self {
        let deadline = self.deadline.map_or(deadline, |d| d.min(deadline));
        Cancel { cancelled: self.cancelled.clone(), deadline: Some(deadline) }
    }

    /// Fires after `limit`, counted from now, unless that lies beyond all time.
    pub fn with_timeout(&self, limit: Duration) -> Self {
        Instant::now().checked_add(limit).map_or_else(|| self.clone(), |end| self.with_deadline(end))
    }

    /// The time until the deadline, if there is one.
    pub fn time_left(&self) -> Option<Duration> {
        self.deadline.map(|d| d.saturating_duration_since(Instant::now()))
    }

    /// Cannot be undone, so once `check` has failed it keeps failing.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// An error once the query should stop. Reading the clock costs some 25 ns, so
    /// call this per piece of work, not per row.
    pub fn check(&self) -> Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        match self.deadline {
            Some(d) if Instant::now() >= d => Err(Error::DeadlineExceeded),
            _ => Ok(()),
        }
    }

    /// `check` for a loop over rows: looks only when `i` is a multiple of 65,536.
    #[inline]
    pub fn check_at(&self, i: usize) -> Result<()> {
        if i.is_multiple_of(1 << 16) { self.check() } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_the_flag_and_deadlines_only_tighten() {
        let c = Cancel::new();
        let long = c.with_timeout(Duration::from_secs(3600));
        assert_eq!((c.check(), long.check(), c.with_timeout(Duration::MAX).check()), (Ok(()), Ok(()), Ok(())));
        assert!(c.time_left().is_none() && long.time_left().is_some_and(|t| t > Duration::from_secs(3000)));
        let over = long.with_deadline(Instant::now());
        assert_eq!(over.time_left(), Some(Duration::ZERO));
        // A later deadline does not revive it, and the others do not notice.
        assert_eq!(over.with_timeout(Duration::from_secs(3600)).check(), Err(Error::DeadlineExceeded));
        assert_eq!((long.check(), over.check_at(1)), (Ok(()), Ok(())));
        assert_eq!(over.check_at(1 << 17), Err(Error::DeadlineExceeded));
        long.cancel();
        assert_eq!((c.check(), over.check()), (Err(Error::Cancelled), Err(Error::Cancelled)));
    }
}
