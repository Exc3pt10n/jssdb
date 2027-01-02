//! Counts the memory that a query holds, so that it fails before the process does.
//!
//! Whoever builds something that grows with the data keeps a `Held` next to it. Arrays are
//! counted before they are allocated, texts and other small pieces after each batch.

use crate::Limits;
use jssdb_storage::{Column, Table};
use jssdb_types::{Error, Result, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// What one query holds, over all its threads.
pub struct Memory {
    limit: usize,
    used: AtomicUsize,
    /// Whether anybody could not get what they asked for.
    refused: AtomicBool,
    /// Whether that was only expected, see `give_up`.
    gave_up: AtomicBool,
    /// Part of `used`: groups that stay in memory although other rows of theirs may go to temporary files.
    kept: AtomicUsize,
}

impl Memory {
    pub fn new(limits: Limits) -> Self {
        Memory { limit: limits.max_bytes, used: AtomicUsize::new(0), refused: AtomicBool::new(false), gave_up: AtomicBool::new(false), kept: AtomicUsize::new(0) }
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn has_refused(&self) -> bool {
        self.refused.load(Ordering::Relaxed)
    }

    pub fn hold(&self, bytes: usize) -> Result<Held<'_>> {
        let mut h = self.nothing();
        h.add(bytes)?;
        Ok(h)
    }

    /// The error for a query that cannot go on with what it may hold.
    pub fn refuse(&self) -> Error {
        self.refused.store(true, Ordering::Relaxed);
        Error::ResourceLimit(format!("the query needs more than {} bytes of memory", self.limit))
    }

    /// `refuse`, before the memory is really used up.
    pub fn give_up(&self) -> Error {
        self.gave_up.store(true, Ordering::Relaxed);
        self.refuse()
    }

    pub fn has_given_up(&self) -> bool {
        self.gave_up.load(Ordering::Relaxed)
    }

    pub fn nothing(&self) -> Held<'_> {
        Held { memory: Some(self), bytes: 0 }
    }

    /// Nobody counts here what is kept: whoever changes that does.
    pub fn kept(&self) -> &AtomicUsize {
        &self.kept
    }

    /// Would `bytes` more leave half of the limit free?
    pub fn has_plenty(&self, bytes: usize) -> bool {
        self.used.load(Ordering::Relaxed).saturating_add(bytes) <= self.limit / 2
    }
}

/// Some counted bytes, given back when dropped. The default counts nothing.
#[derive(Default)]
pub struct Held<'m> {
    memory: Option<&'m Memory>,
    bytes: usize,
}

impl Held<'_> {
    /// Fails, and changes nothing, if the query would then hold too much.
    pub fn add(&mut self, bytes: usize) -> Result<()> {
        let Some(m) = self.memory.filter(|_| bytes > 0) else { return Ok(()) };
        let fits = |used: usize| used.checked_add(bytes).filter(|sum| *sum <= m.limit);
        if m.used.try_update(Ordering::Relaxed, Ordering::Relaxed, fits).is_err() {
            return Err(m.refuse());
        }
        self.bytes += bytes;
        Ok(())
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn sub(&mut self, bytes: usize) {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        if let Some(m) = self.memory {
            m.used.fetch_sub(bytes, Ordering::Relaxed);
        }
    }

    /// Hold `bytes` in total. Costs next to nothing if that is what it holds already.
    pub fn set(&mut self, bytes: usize) -> Result<()> {
        match bytes.checked_sub(self.bytes) {
            Some(more) => self.add(more),
            None => {
                self.sub(self.bytes - bytes);
                Ok(())
            }
        }
    }

    /// Move `bytes` of this, or what there is, to a holder of their own.
    pub fn split(&mut self, bytes: usize) -> Self {
        let bytes = bytes.min(self.bytes);
        self.bytes -= bytes;
        Held { memory: self.memory, bytes }
    }

    /// Take over what `other` holds.
    pub fn join(&mut self, mut other: Self) {
        self.bytes += std::mem::take(&mut other.bytes);
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.sub(self.bytes);
    }
}

/// Make room for `more` further items. The new array is counted before it is allocated and
/// together with the old one, since one is copied to the other.
pub fn reserve<T>(v: &mut Vec<T>, more: usize, held: &mut Held) -> Result<()> {
    let old = v.capacity();
    if old - v.len() < more {
        let new = (2 * old).max(v.len() + more);
        held.add(new * size_of::<T>())?;
        v.reserve_exact(new - v.len());
        held.sub(old * size_of::<T>());
    }
    Ok(())
}

/// What a value holds besides itself.
pub fn heap(v: &Value) -> usize {
    match v {
        Value::Utf8(s) => s.capacity(),
        _ => 0,
    }
}

/// A row of boxed values without its texts, with something for the allocator.
pub fn row_bytes(columns: usize) -> usize {
    size_of::<Vec<Value>>() + 16 + columns * size_of::<Value>()
}

pub fn rows_bytes(rows: &[Vec<Value>]) -> usize {
    rows.iter().map(|r| row_bytes(r.len()) + r.iter().map(heap).sum::<usize>()).sum()
}

/// A table that only the query sees.
pub fn table_bytes(t: &Table) -> usize {
    t.columns().iter().map(Column::heap_bytes).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_counted_is_given_back() {
        let m = Memory::new(Limits { max_bytes: 100 });
        let used = || m.used.load(Ordering::Relaxed);
        let mut a = m.hold(60).unwrap();
        assert!(matches!(m.hold(41), Err(Error::ResourceLimit(_))));
        assert!(a.set(101).is_err() && a.add(usize::MAX).is_err());
        assert_eq!((used(), m.has_plenty(0)), (60, false));
        a.set(40).unwrap();
        assert!(m.has_plenty(10) && !m.has_plenty(11));
        let mut b = a.split(30);
        assert_eq!((a.bytes, b.bytes, used()), (10, 30, 40));
        drop(a);
        b.join(m.hold(5).unwrap());
        assert_eq!((b.bytes, used()), (35, 35));
        drop(b);
        assert_eq!(used(), 0);
        let mut free = Held::default();
        free.add(1000).unwrap();
        assert_eq!(free.bytes, 0);
    }
}
