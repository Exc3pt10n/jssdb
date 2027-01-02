//! One file that several threads use at once.
//!
//! Windows lets only one thread at a time read or write through a handle, the others wait even if all of it is in the memory of
//! the system. Four threads that read small blocks through one handle took five times as long there as with a handle for each.

use std::fs::File;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};

/// More threads than this share them.
const MOST: usize = 16;

pub struct Handles {
    /// At least one, all of the same file.
    files: Vec<File>,
}

impl Handles {
    /// `again` opens the same file once more. All are opened now, because later another file may have its name.
    pub fn new(file: File, again: impl Fn() -> io::Result<File>) -> Self {
        let most = if cfg!(windows) { std::thread::available_parallelism().map_or(1, |n| n.get().min(MOST)) } else { 1 };
        Handles::some(file, again, most)
    }

    fn some(file: File, again: impl Fn() -> io::Result<File>, most: usize) -> Self {
        let mut files = vec![file];
        // Fewer will do.
        files.extend((1..most).map_while(|_| again().ok()));
        Handles { files }
    }

    fn mine(&self) -> &File {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        // The workers of a query start together, so they have numbers that follow each other.
        thread_local!(static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed));
        &self.files[NUMBER.with(|n| *n) % self.files.len()]
    }

    /// Read some bytes from `at` on. None are left if the result is 0.
    pub fn read_at(&self, at: u64, out: &mut [u8]) -> io::Result<usize> {
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::read_at(self.mine(), out, at);
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_read(self.mine(), out, at);
    }

    pub fn write_at(&self, at: u64, bytes: &[u8]) -> io::Result<usize> {
        #[cfg(unix)]
        return std::os::unix::fs::FileExt::write_at(self.mine(), bytes, at);
        #[cfg(windows)]
        return std::os::windows::fs::FileExt::seek_write(self.mine(), bytes, at);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn threads_see_one_file_through_their_handles() {
        let path = std::env::temp_dir().join(format!("jssdb-handles-{}", std::process::id()));
        let open = || File::options().read(true).write(true).create(true).truncate(false).open(&path);
        let left = Cell::new(3);
        let again = || if left.replace(left.get() - 1) == 0 { Err(io::ErrorKind::Other.into()) } else { open() };
        let all = Handles::some(open().unwrap(), again, 9);
        assert_eq!(all.files.len(), 4);
        std::thread::scope(|s| {
            for i in 0..8u8 {
                let all = &all;
                s.spawn(move || assert_eq!(all.write_at(u64::from(i) * 100, &[i; 100]).unwrap(), 100));
            }
        });
        let mut out = [9; 1000];
        assert_eq!(all.read_at(0, &mut out).unwrap(), 800);
        assert!(out[..800].iter().enumerate().all(|(i, b)| usize::from(*b) == i / 100));
        drop(all);
        std::fs::remove_file(path).unwrap();
    }
}
