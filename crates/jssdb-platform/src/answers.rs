//! Answers to reports, kept while the data stay the same. Many people look at the same overview,
//! and all of them ask again as soon as something has changed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// All that is kept together may be this long.
const MOST: usize = 64 << 20;

#[derive(Default)]
struct Kept {
    /// Held by the one who computes it. The others wait here for the answer.
    text: Arc<Mutex<Option<Arc<str>>>>,
    bytes: usize,
    /// When it was last asked for, counted in requests.
    used: u64,
}

#[derive(Default)]
struct All {
    kept: HashMap<String, Kept>,
    bytes: usize,
    clock: u64,
}

pub struct Answers {
    all: Mutex<All>,
    most: usize,
}

impl Default for Answers {
    fn default() -> Answers {
        Answers { all: Mutex::default(), most: MOST }
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Answers {
    /// Forget all, because they say something that nobody may know any more.
    pub fn clear(&self) {
        *locked(&self.all) = All::default();
    }

    /// The answer for `key`, which must name everything that it depends on. If several ask at
    /// once, one computes it. A failure is not kept, so the next one tries for itself.
    pub fn get<E>(&self, key: String, compute: impl FnOnce() -> Result<String, E>) -> Result<Arc<str>, E> {
        let own = {
            let mut all = locked(&self.all);
            all.clock += 1;
            let now = all.clock;
            let kept = all.kept.entry(key.clone()).or_default();
            kept.used = now;
            kept.text.clone()
        };
        let mut text = locked(&own);
        if let Some(text) = &*text {
            return Ok(text.clone());
        }
        let done = compute().map(Arc::<str>::from);
        let mut all = locked(&self.all);
        // Somebody may have thrown it out meanwhile, to make room.
        let mine = all.kept.get(&key).is_some_and(|k| Arc::ptr_eq(&k.text, &own));
        match &done {
            Ok(new) => {
                *text = Some(new.clone());
                if mine {
                    let bytes = key.len() + new.len();
                    all.kept.entry(key).or_default().bytes = bytes;
                    all.bytes += bytes;
                    all.make_room(self.most);
                }
            }
            Err(_) if mine => drop(all.kept.remove(&key)),
            Err(_) => {}
        }
        done
    }
}

impl All {
    /// Throw out what nobody has asked for the longest. What is being computed has no size yet.
    fn make_room(&mut self, most: usize) {
        if self.bytes <= most {
            return;
        }
        let mut old: Vec<_> = self.kept.iter().filter(|(_, k)| k.bytes > 0).map(|(n, k)| (k.used, n.clone())).collect();
        old.sort_unstable();
        // Some more than needed, so that this does not happen with every answer.
        for (_, name) in old {
            if self.bytes <= most / 4 * 3 {
                break;
            }
            self.bytes -= self.kept.remove(&name).map_or(0, |k| k.bytes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn many_at_once_compute_an_answer_once() {
        let (answers, count, start) = (Answers::default(), AtomicUsize::new(0), Barrier::new(8));
        std::thread::scope(|s| {
            for i in 0..8 {
                let (answers, count, start) = (&answers, &count, &start);
                s.spawn(move || {
                    start.wait();
                    let compute = || {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        count.fetch_add(1, Ordering::Relaxed);
                        Ok::<_, ()>(format!("answer {}", i % 2))
                    };
                    assert_eq!(&*answers.get(format!("{}", i % 2), compute).unwrap(), format!("answer {}", i % 2));
                });
            }
        });
        assert_eq!(count.into_inner(), 2);
    }

    #[test]
    fn failures_are_not_kept() {
        let answers = Answers::default();
        assert_eq!(answers.get("a".into(), || Err("no")), Err("no"));
        assert_eq!(answers.get("a".into(), || Ok::<_, ()>("yes".into())).as_deref(), Ok("yes"));
        assert_eq!(answers.get("a".into(), || Err("no")).as_deref(), Ok("yes"));
    }

    #[test]
    fn the_oldest_make_room() {
        let answers = Answers { most: 1000, ..Answers::default() };
        let ask = |n: usize| {
            let mut new = false;
            answers.get(format!("{n:010}"), || { new = true; Ok::<_, ()>("x".repeat(90)) }).unwrap();
            new
        };
        assert!((0..10).all(ask) && !ask(0));
        // The eleventh is too much. The first one was just used.
        assert!(ask(10) && !ask(0) && ask(1));
        let all = answers.all.lock().unwrap();
        assert!(all.bytes <= 1000 && all.bytes == all.kept.values().map(|k| k.bytes).sum::<usize>());
    }
}
