//! Growing arrays whose clones share their memory.
//!
//! A clone of a `Buffer` costs nothing and never changes when the original grows. Adding values
//! writes behind the values that others can see, so that nothing has to be copied:
//!
//! ```text
//! memory    1 2 3 4 5 . . .     taken = 5
//! a clone   1 2 3               len = 3, may read only these
//! latest    1 2 3 4 5           len = 5
//! ```
//!
//! A slice is a clone that also begins later. Only who holds the last value that was ever written may go on in the same memory. Everybody else,
//! here the clone, gets memory of its own when it grows.
//!
//! This crate exists to keep the unsafe code for that in one small place.
#![deny(unsafe_op_in_unsafe_fn)]

use std::fmt;
use std::mem::ManuallyDrop;
use std::ops::{Deref, Range};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Memory for `capacity` values that came from a `Vec`.
///
/// Rules on which all unsafe code here relies:
/// 1. The first `taken` places belong to somebody, and `taken` only grows. A place belongs to the call of
///    `extend_from_slice` that raised `taken` past it, and only that call writes to it, once.
/// 2. A `Buffer` exists only once the places from `from` to `end` are written. Nobody writes to them afterwards.
struct Memory<T> {
    start: NonNull<T>,
    capacity: usize,
    taken: AtomicUsize,
}

// SAFETY: like a `Vec<T>` that is shared: other threads read values, and by rule 1 the one that writes
// a place is alone with it. A thread that did not create the memory may free it, hence `Send`.
unsafe impl<T: Send + Sync> Send for Memory<T> {}
// SAFETY: see above.
unsafe impl<T: Send + Sync> Sync for Memory<T> {}

impl<T> Drop for Memory<T> {
    fn drop(&mut self) {
        // SAFETY: `start` and `capacity` are those of a `Vec<T>` that was given up in `from`. With length 0 no
        // value is dropped, which is right, because `Buffer` only takes `Copy` types.
        drop(unsafe { Vec::from_raw_parts(self.start.as_ptr(), 0, self.capacity) });
    }
}

/// An array that only grows. Reads like a slice.
pub struct Buffer<T: Copy> {
    memory: Arc<Memory<T>>,
    /// Its places in the memory, `from <= end <= capacity`.
    from: usize,
    end: usize,
}

impl<T: Copy> Clone for Buffer<T> {
    fn clone(&self) -> Self {
        Buffer { memory: self.memory.clone(), ..*self }
    }
}

impl<T: Copy> From<Vec<T>> for Buffer<T> {
    /// Takes the memory over, spare capacity included.
    fn from(values: Vec<T>) -> Self {
        let mut values = ManuallyDrop::new(values);
        let (len, capacity) = (values.len(), values.capacity());
        let start = NonNull::new(values.as_mut_ptr()).expect("the pointer of a Vec is never null");
        Buffer { memory: Arc::new(Memory { start, capacity, taken: AtomicUsize::new(len) }), from: 0, end: len }
    }
}

impl<T: Copy> Deref for Buffer<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: by rule 2 these places are written and stay as they are. The memory lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.memory.start.as_ptr().add(self.from), self.end - self.from) }
    }
}

impl<T: Copy> Buffer<T> {
    /// Make room for `more` further values, so that adding them copies nothing, unless a clone adds some first.
    pub fn reserve(&mut self, more: usize) {
        if self.has_room(more) {
            return;
        }
        // Some more, so that growing step by step copies each value only a few times. The system
        // provides memory for large arrays only as it is used.
        let needed = self.len().checked_add(more).expect("capacity overflow");
        let mut values = Vec::with_capacity(needed.saturating_add(needed / 4));
        values.extend_from_slice(self);
        *self = values.into();
    }

    /// Whether `more` values can be added without copying those that are there, unless a clone adds some first.
    pub fn has_room(&self, more: usize) -> bool {
        self.memory.taken.load(Ordering::Relaxed) == self.end && more <= self.memory.capacity - self.end
    }

    pub fn extend_from_slice(&mut self, more: &[T]) {
        if more.is_empty() {
            return;
        }
        self.reserve(more.len());
        let (end, new) = (self.end, self.end + more.len());
        // A clone may have been faster. The values themselves reach other threads together with a
        // `Buffer` that has the new end, so this needs no ordering.
        if self.memory.taken.compare_exchange(end, new, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            let new = self.len() + more.len();
            let mut values = Vec::with_capacity(new.saturating_add(new / 4));
            values.extend_from_slice(self);
            values.extend_from_slice(more);
            *self = values.into();
            return;
        }
        // SAFETY: `reserve` has seen to `new <= capacity`, and has not been followed by a change of `memory`. By rule 1
        // the places from `end` to `new` now belong to this call. `more` cannot overlap them, since it
        // consists of values that exist, and by rule 2 no `Buffer` reaches there.
        unsafe { std::ptr::copy_nonoverlapping(more.as_ptr(), self.memory.start.as_ptr().add(end), more.len()) };
        self.end = new;
    }

    /// The memory without its values, if nobody else has any of it.
    pub fn into_spare(self) -> Option<Vec<T>> {
        let memory = ManuallyDrop::new(Arc::try_unwrap(self.memory).ok()?);
        // SAFETY: as in `drop`, which does not run for this one. No other `Buffer` can read the places any more.
        Some(unsafe { Vec::from_raw_parts(memory.start.as_ptr(), 0, memory.capacity) })
    }

    pub fn push(&mut self, value: T) {
        self.extend_from_slice(&[value]);
    }

    /// Whether both have the same values because they share them.
    pub fn is_same(&self, other: &Buffer<T>) -> bool {
        Arc::ptr_eq(&self.memory, &other.memory) && (self.from, self.end) == (other.from, other.end)
    }

    /// Some of the values, without copying them. All memory stays in use as long as the slice.
    pub fn slice(&self, range: Range<usize>) -> Buffer<T> {
        assert!(range.start <= range.end && range.end <= self.len(), "{range:?} of {} values", self.len());
        Buffer { memory: self.memory.clone(), from: self.from + range.start, end: self.from + range.end }
    }
}

impl<T: Copy> Default for Buffer<T> {
    fn default() -> Self {
        Vec::new().into()
    }
}

impl<T: Copy> FromIterator<T> for Buffer<T> {
    fn from_iter<I: IntoIterator<Item = T>>(values: I) -> Self {
        Vec::from_iter(values).into()
    }
}

impl<T: Copy + fmt::Debug> fmt::Debug for Buffer<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: Copy + PartialEq> PartialEq for Buffer<T> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// Text like a `Buffer`. Reads like a `str`.
#[derive(Clone, Default, PartialEq)]
pub struct Text(Buffer<u8>);

impl From<String> for Text {
    fn from(s: String) -> Text {
        Text(s.into_bytes().into())
    }
}

impl From<&str> for Text {
    fn from(s: &str) -> Text {
        String::from(s).into()
    }
}

impl Deref for Text {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        // SAFETY: the bytes come from a `String` and from whole `str`s added to it, and a clone ends where
        // one of them ended.
        unsafe { std::str::from_utf8_unchecked(&self.0) }
    }
}

impl Text {
    pub fn push_str(&mut self, more: &str) {
        self.0.extend_from_slice(more.as_bytes());
    }
    /// See `Buffer::reserve`.
    pub fn reserve(&mut self, more: usize) {
        self.0.reserve(more);
    }
}

impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_keeps_its_values_and_the_latest_grows_in_place() {
        let mut a = Buffer::from(vec![1, 2, 3]);
        a.reserve(100);
        let (start, old) = (a.as_ptr(), a.clone());
        for i in 4..=100 {
            a.push(i);
        }
        assert_eq!(a.as_ptr(), start);
        assert_eq!((&old[..], old.as_ptr()), (&[1, 2, 3][..], start));
        assert!(!old.is_same(&a) && old.is_same(&old.clone()));
        // The old one can grow, too, but not here.
        let mut b = old.clone();
        b.extend_from_slice(&[7, 8]);
        assert_eq!(b[..], [1, 2, 3, 7, 8]);
        assert_ne!(b.as_ptr(), start);
        assert_eq!(a[..], (1..=100).collect::<Vec<_>>()[..]);
        // Also after everybody else is gone, because the places are taken.
        drop(a);
        let mut old = old;
        old.push(9);
        assert_eq!(old[..], [1, 2, 3, 9]);
    }

    #[test]
    fn growing_step_by_step_copies_rarely() {
        let (mut a, mut moves) = (Buffer::default(), 0);
        for i in 0..5000u32 {
            let (before, clone) = (a.as_ptr(), a.clone());
            a.push(i);
            moves += usize::from(a.as_ptr() != before);
            assert_eq!(clone.len(), i as usize);
        }
        assert!(moves < 45, "{moves}");
        assert!(a.iter().copied().eq(0..5000));
    }

    #[test]
    fn empty_buffers_and_values_without_size() {
        let mut a = Buffer::<u64>::default();
        a.extend_from_slice(&[]);
        assert!(a.is_empty() && a.clone().is_empty());
        let mut z = Buffer::from(vec![(); 3]);
        let old = z.clone();
        z.push(());
        assert_eq!((z.len(), old.len()), (4, 3));
        assert_eq!(Buffer::from_iter([1.5, 2.5])[..], [1.5, 2.5]);
    }

    #[test]
    fn slices_share_and_grow_on_their_own() {
        let mut a = Buffer::from(vec![1, 2, 3, 4]);
        a.reserve(10);
        let (mut middle, mut tail, none) = (a.slice(1..3), a.slice(2..4), a.slice(4..4));
        assert_eq!((middle.as_ptr(), &middle[..], none.len()), (a[1..].as_ptr(), &[2, 3][..], 0));
        assert_eq!(middle.slice(1..2)[..], [3]);
        assert!(a.is_same(&a.slice(0..4)) && !a.is_same(&middle) && !middle.has_room(1));
        // The tail holds the last value, so it goes on in place and `a` cannot any more.
        let start = tail.as_ptr();
        tail.push(5);
        a.push(6);
        middle.push(7);
        assert_eq!((tail.as_ptr(), &tail[..], &a[..], &middle[..]), (start, &[3, 4, 5][..], &[1, 2, 3, 4, 6][..], &[2, 3, 7][..]));
        // Beyond the capacity.
        let mut tail = tail.slice(1..3);
        tail.extend_from_slice(&[8; 40]);
        assert_eq!((tail.len(), &tail[..3]), (42, &[4, 5, 8][..]));
    }

    #[test]
    #[should_panic(expected = "2..4 of 3 values")]
    fn a_slice_stays_within_the_buffer() {
        // Four values are there, but not for this one.
        Buffer::from(vec![1, 2, 3, 4]).slice(0..3).slice(2..4);
    }

    #[test]
    fn text_stays_text() {
        let mut a = Text::from("é");
        let old = a.clone();
        a.push_str("日本");
        a.push_str("");
        let mut b = old.clone();
        b.push_str("x");
        assert_eq!((&*old, &*a, &*b), ("é", "é日本", "éx"));
        assert_eq!(format!("{a:?} {:?}", Text::default()), "\"é日本\" \"\"");
    }

    /// Clones of one buffer race for the places behind it, and readers look on.
    #[test]
    fn only_one_of_several_threads_goes_on_in_place() {
        for round in 0..if cfg!(miri) { 5 } else { 300 } {
            let mut start = Buffer::from(vec![0u64; 10]);
            start.reserve(1000);
            let in_place = std::thread::scope(|s| {
                let threads: Vec<_> = (1..=4)
                    .map(|t| {
                        let mut mine = start.clone();
                        s.spawn(move || {
                            let first = mine.as_ptr();
                            for i in 0..20 {
                                let before = mine.clone();
                                mine.extend_from_slice(&[t * 1000 + i; 3]);
                                assert_eq!(before[..], mine[..before.len()]);
                            }
                            assert!(mine[..10].iter().all(|v| *v == 0));
                            assert!((0..60).all(|i| mine[10 + i] == t * 1000 + i as u64 / 3), "round {round}");
                            mine.as_ptr() == first
                        })
                    })
                    .collect();
                threads.into_iter().map(|t| usize::from(t.join().unwrap())).sum::<usize>()
            });
            assert_eq!((in_place, &start[..]), (1, &[0; 10][..]));
        }
    }
}
