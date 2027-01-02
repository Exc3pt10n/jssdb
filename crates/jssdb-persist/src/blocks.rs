//! Blocks of table files that were read and checked, for all files of the process.
//!
//! Queries on tables that do not fit into the memory read pieces of columns. A piece is smaller than a block, and several
//! columns are read in turn, so some blocks must stay from one piece to the next. More stay as long as there is
//! room, see `Source::keep`, so that the next query on these columns need not read and check them again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The number of a file, and the place in it.
type Key = (u64, usize);

/// So many may always stay while a query runs.
const LEAST: usize = 64;
/// Blocks that were used since so many others were read are likely to be needed for the next piece.
const BUSY: u64 = 32;

struct Block {
    key: Key,
    bytes: Arc<Vec<u8>>,
    /// The value of `Blocks::read` at that time.
    used: u64,
}

pub(crate) struct Blocks {
    places: HashMap<Key, usize>,
    all: Vec<Block>,
    most: usize,
    /// Blocks read so far.
    read: u64,
    seed: u64,
}

static BLOCKS: Mutex<Option<Blocks>> = Mutex::new(None);

pub(crate) struct Guard(MutexGuard<'static, Option<Blocks>>);

pub(crate) fn blocks() -> Guard {
    let mut all = BLOCKS.lock().unwrap_or_else(PoisonError::into_inner);
    all.get_or_insert_with(|| Blocks::new(LEAST));
    Guard(all)
}

impl std::ops::Deref for Guard {
    type Target = Blocks;
    fn deref(&self) -> &Blocks {
        self.0.as_ref().expect("made above")
    }
}

impl std::ops::DerefMut for Guard {
    fn deref_mut(&mut self) -> &mut Blocks {
        self.0.as_mut().expect("made above")
    }
}

impl Blocks {
    fn new(most: usize) -> Blocks {
        Blocks { places: HashMap::new(), all: vec![], most, read: 0, seed: 1 }
    }

    /// A block, or memory for reading it.
    pub(crate) fn find(&mut self, key: Key) -> Result<Arc<Vec<u8>>, Vec<u8>> {
        if let Some(place) = self.places.get(&key) {
            let b = &mut self.all[*place];
            b.used = self.read;
            return Ok(b.bytes.clone());
        }
        // Others may be reading, too. If this waited until all places are taken, those would get new memory.
        let old = if self.all.len() + BUSY as usize / 2 > self.most { Some(self.take()) } else { None };
        Err(old.and_then(|b| Arc::try_unwrap(b).ok()).unwrap_or_default())
    }

    pub(crate) fn add(&mut self, key: Key, bytes: Arc<Vec<u8>>) {
        self.read += 1;
        // Another thread may have read the same.
        if self.places.contains_key(&key) {
            return;
        }
        while self.all.len() >= self.most {
            self.take();
        }
        self.places.insert(key, self.all.len());
        self.all.push(Block { key, bytes, used: self.read });
    }

    /// Take out any block that is not busy, if there is one. If queries read a whole column again and again, and it does not
    /// fit, the block that was not used for the longest time would be the very next that they need.
    fn take(&mut self) -> Arc<Vec<u8>> {
        let mut best: Option<usize> = None;
        for _ in 0..8 {
            self.seed = self.seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
            let place = (self.seed >> 33) as usize % self.all.len();
            if best.is_none_or(|b| self.all[place].used < self.all[b].used) {
                best = Some(place);
            }
            if self.all[place].used + BUSY < self.read {
                break;
            }
        }
        self.remove(best.expect("there is a block"))
    }

    fn remove(&mut self, place: usize) -> Arc<Vec<u8>> {
        let b = self.all.swap_remove(place);
        self.places.remove(&b.key);
        if let Some(moved) = self.all.get(place) {
            self.places.insert(moved.key, place);
        }
        b.bytes
    }

    /// From now on, this many may stay, and a few in any case.
    pub(crate) fn keep(&mut self, most: usize) {
        self.most = most.max(LEAST);
        while self.all.len() > self.most {
            self.take();
        }
    }

    /// Nobody needs more than these now.
    pub(crate) fn rest(&mut self, most: usize) {
        while self.all.len() > most {
            self.take();
        }
    }

    /// A file was closed.
    pub(crate) fn forget(&mut self, file: u64) {
        let mut place = 0;
        while place < self.all.len() {
            if self.all[place].key.0 == file {
                self.remove(place);
            } else {
                place += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(all: &mut Blocks, key: Key) -> bool {
        match all.find(key) {
            Ok(b) => {
                assert_eq!(b[..], [key.0 as u8, key.1 as u8]);
                true
            }
            Err(mut old) => {
                old.clear();
                old.extend([key.0 as u8, key.1 as u8]);
                all.add(key, Arc::new(old));
                false
            }
        }
    }

    #[test]
    fn what_fits_stays_and_of_the_rest_a_part() {
        let mut all = Blocks::new(LEAST);
        all.keep(120);
        let round = |all: &mut Blocks, file, n| (0..n).filter(|i| read(all, (file, *i))).count();
        assert_eq!((round(&mut all, 1, 100), round(&mut all, 1, 100)), (0, 100));
        // Reading twice as much as fits, again and again, still finds some. Without chance there would be none.
        let found: usize = (0..20).map(|_| round(&mut all, 2, 240)).sum();
        assert!(found > 20 * 240 / 30, "{found}");
        assert!(all.all.len() <= 120);
        round(&mut all, 1, 10);
        all.forget(2);
        assert!(!all.all.is_empty() && all.all.iter().all(|b| b.key.0 == 1));
        assert!(all.all.iter().enumerate().all(|(i, b)| all.places[&b.key] == i) && all.places.len() == all.all.len());
        all.keep(0);
        round(&mut all, 3, 200);
        assert!(all.all.len() <= LEAST);
        all.rest(3);
        assert_eq!(all.all.len(), 3);
        all.rest(0);
        assert!(all.all.is_empty() && all.places.is_empty());
    }

    #[test]
    fn a_block_for_many_pieces_mostly_stays() {
        let mut all = Blocks::new(LEAST);
        let again = (0..5000).filter(|i| !read(&mut all, (4, 0)) | read(&mut all, (5, *i))).count();
        assert!(again < 50, "{again}");
    }
}
