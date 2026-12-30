//! Stopping a running query from outside.

use crate::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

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
}
