//! The open connections. Strangers must not be able to take all of them, so those of people who
//! have not signed in make room for others. Everybody is a stranger until the head of a request has been read.

use crate::tries::network;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How many connections are served at once. Each open page asks every few seconds, and an overview for all its tiles at
/// once. Most systems let a program have 1,024 files and connections open, and the tables need some of them.
pub const MAX_CONNECTIONS: usize = 512;
/// How many strangers from one address can be there at once. Behind a proxy a whole company is one address.
const MAX_STRANGERS: usize = 256;
/// How many more may wait for a place, and how many if the program may have only 1,024 files open.
const MAX_WAITING: usize = 1024;
const FEW_WAITING: usize = 384;
/// How long everybody has to send a request before somebody else gets the place.
const IN_PEACE: Duration = Duration::from_secs(1);
/// A password takes time to check, longer if many sign in at once. So a stranger with a whole request has to go for others
/// from the same address only after this.
const ASKING: Duration = Duration::from_secs(5);
/// In a flood from one address, how long everybody from there has for a request.
const IN_HURRY: Duration = Duration::from_millis(250);
/// The same if so many come that not even all of them can wait. The first bytes of an honest one are on the way for some
/// time, and then it takes a moment until its request is read.
const CROWDED: Duration = Duration::from_millis(50);
/// If more come than can wait, and for longer than this, it is a flood. People who all begin at the same moment are done by then.
const RUSH: Duration = Duration::from_secs(2);
/// So long it must not have happened again before a new rush may begin. Otherwise short waves of a flood would all be one.
const CALM: Duration = Duration::from_secs(60);
/// How often those who wait look whether they have got something to read, and whether somebody has to go.
const LOOK: Duration = Duration::from_millis(50);
/// Nobody waits longer.
const PATIENCE: Duration = Duration::from_secs(20);

/// One connection.
pub struct Visitor {
    pub address: IpAddr,
    stream: TcpStream,
    since: Instant,
    /// Since when it is served. Until then it waits, and nobody reads from it.
    inside: OnceLock<Instant>,
    turn: Condvar,
    /// Has sent something.
    spoke: AtomicBool,
    /// Has sent a whole request, and waits for the answer.
    asked: AtomicBool,
    /// Does not count as a stranger: has sent a request as somebody who is signed in, or has been sent away already.
    known: AtomicBool,
}

impl Visitor {
    pub fn is_known(&self) {
        self.known.store(true, Ordering::Relaxed);
    }
    pub fn has_spoken(&self) {
        self.spoke.store(true, Ordering::Relaxed);
    }
    pub fn has_asked(&self) {
        self.asked.store(true, Ordering::Relaxed);
    }
    fn send_away(&self) {
        self.is_known();
        let _ = self.stream.shutdown(Shutdown::Both);
        self.turn.notify_all();
    }
    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
    fn is_stranger(&self) -> bool {
        !self.known.load(Ordering::Relaxed)
    }
    fn waits(&self) -> bool {
        self.inside.get().is_none() && self.is_stranger()
    }
    /// Whether something has come while it waits. Strangers who say nothing get no place that somebody else could use.
    fn speaks(&self) -> bool {
        if !self.spoke.load(Ordering::Relaxed) && self.stream.peek(&mut [0]).is_ok_and(|n| n > 0) {
            self.has_spoken();
        }
        self.spoke.load(Ordering::Relaxed)
    }
    /// Since when a stranger has had a place.
    fn served(&self) -> Option<Instant> {
        self.inside.get().filter(|_| self.is_stranger()).copied()
    }
}

type All = HashMap<usize, Arc<Visitor>>;

pub struct Visitors {
    /// By number, which grows.
    all: Mutex<All>,
    /// When too many have come for the first time and the last time, without calm between them. Locked only by who has `all`.
    crowded: Mutex<Option<(Instant, Instant)>>,
    /// So many may wait.
    most: usize,
}

impl Default for Visitors {
    fn default() -> Visitors {
        Visitors { all: Mutex::default(), crowded: Mutex::default(), most: if many_files() { MAX_WAITING } else { FEW_WAITING } }
    }
}

/// Whether this program may have several thousand files and connections open.
fn many_files() -> bool {
    // A line of it: `Max open files            1024                 524288               files`.
    let limits = std::fs::read_to_string("/proc/self/limits").unwrap_or_default();
    let soft = limits.lines().find_map(|l| l.strip_prefix("Max open files")?.split_whitespace().next());
    cfg!(windows) || soft.is_some_and(|n| n == "unlimited" || n.parse::<u64>().is_ok_and(|n| n >= 4096))
}

/// A connection that counts until this is dropped.
pub struct Visit<'a>(&'a Visitors, usize);

impl Drop for Visit<'_> {
    fn drop(&mut self) {
        let mut all = self.0.all();
        all.remove(&self.1);
        self.0.let_in(&all);
    }
}

fn inside(all: &All) -> usize {
    all.values().filter(|v| v.inside.get().is_some()).count()
}

impl Visitors {
    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Give places to those who wait, for each address first to those who have spoken, in the order in which they came.
    /// Only for them others have to go.
    fn let_in(&self, all: &All) {
        let mut waiting: Vec<_> = all.iter().filter(|(_, v)| v.waits()).collect();
        if waiting.is_empty() {
            return;
        }
        let spoke = |v: &Visitor| v.spoke.load(Ordering::Relaxed);
        waiting.sort_unstable_by_key(|(n, v)| (!spoke(v), **n));
        let mut free = MAX_CONNECTIONS.saturating_sub(inside(all));
        let mut strangers = HashMap::<IpAddr, usize>::new();
        all.values().filter(|v| v.served().is_some()).for_each(|v| *strangers.entry(v.address).or_default() += 1);
        // Who has to go if somebody else from there waits, the one who has been there longest last.
        let mut slow = HashMap::<IpAddr, Vec<(Instant, &Arc<Visitor>)>>::new();
        let in_peace = if self.is_flooded() { IN_HURRY } else { IN_PEACE };
        for v in all.values() {
            let most = if v.asked.load(Ordering::Relaxed) { ASKING } else { in_peace };
            if let Some(t) = v.served().filter(|t| t.elapsed() >= most) {
                slow.entry(v.address).or_default().push((t, v));
            }
        }
        slow.values_mut().for_each(|s| s.sort_unstable_by_key(|(t, _)| Reverse(*t)));
        let mut full = HashSet::new();
        for (_, v) in waiting {
            if free == 0 {
                break;
            }
            if full.contains(&v.address) {
                continue;
            }
            let there = strangers.entry(v.address).or_default();
            if *there >= MAX_STRANGERS {
                let Some((_, old)) = slow.get_mut(&v.address).filter(|_| spoke(v)).and_then(Vec::pop) else {
                    full.insert(v.address);
                    continue;
                };
                old.send_away();
                *there -= 1;
            }
            *there += 1;
            free -= 1;
            let _ = v.inside.set(Instant::now());
            v.turn.notify_all();
        }
    }

    /// Ends the connection of a stranger if all places are taken: the one that has been there longest, from the address with most of them.
    pub fn make_room(&self) -> bool {
        let all = self.all();
        if inside(&all) < MAX_CONNECTIONS {
            return true;
        }
        let strangers = || all.values().filter_map(|v| Some((v.served()?, v)));
        let mut by = HashMap::<IpAddr, usize>::new();
        strangers().for_each(|(_, v)| *by.entry(v.address).or_default() += 1);
        let oldest = strangers().filter(|(t, _)| t.elapsed() >= IN_PEACE).max_by_key(|(t, v)| (by[&v.address], Reverse(*t)));
        if let Some((_, v)) = oldest {
            v.send_away();
        }
        false
    }

    /// Takes a new one in, who then has to `wait`. If too many wait, one from the address with most of them has to go: the
    /// one who has waited in silence for the longest time, or if all speak the last one. But behind a flood nobody would
    /// ever get a place like that. So when this goes on, a new one from there takes the place of the stranger who has been
    /// served for the longest time without having sent a whole request.
    pub fn enter(&self, number: usize, stream: TcpStream, from: SocketAddr) -> Arc<Visitor> {
        let v = Arc::new(Visitor {
            address: network(from.ip()), stream, since: Instant::now(), inside: OnceLock::new(), turn: Condvar::new(),
            spoke: AtomicBool::new(false), asked: AtomicBool::new(false), known: AtomicBool::new(false),
        });
        let mut all = self.all();
        all.insert(number, v.clone());
        self.let_in(&all);
        if !v.waits() {
            return v;
        }
        // So that `speaks` does not wait for an answer.
        if v.stream.set_nonblocking(true).is_err() {
            v.send_away();
        }
        let mut waiting: Vec<_> = all.iter().filter(|(_, v)| v.waits()).collect();
        if waiting.len() > self.most {
            let mut by = HashMap::<IpAddr, usize>::new();
            waiting.iter().for_each(|(_, v)| *by.entry(v.address).or_default() += 1);
            let most = by.into_iter().max_by_key(|(_, n)| *n).map(|(a, _)| a);
            waiting.retain(|(_, v)| Some(v.address) == most);
            waiting.sort_unstable_by_key(|(n, _)| **n);
            self.note_crowd();
            let flooded = self.is_flooded();
            let unfinished = all.values().filter(|o| flooded && Some(o.address) == most && !o.asked.load(Ordering::Relaxed));
            let slow = unfinished.filter_map(|o| Some((o.served()?, o))).min_by_key(|(t, _)| *t).filter(|(t, _)| t.elapsed() >= CROWDED);
            if let Some((_, silent)) = waiting.iter().find(|(_, v)| v.since.elapsed() >= CROWDED && !v.speaks()) {
                silent.send_away();
            } else if let Some((_, slow)) = slow.filter(|_| Some(v.address) == most) {
                slow.send_away();
                let _ = v.inside.set(Instant::now());
            } else if let Some((_, last)) = waiting.last() {
                last.send_away();
            }
        }
        v
    }

    fn crowded(&self) -> MutexGuard<'_, Option<(Instant, Instant)>> {
        self.crowded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// More have come than can wait.
    fn note_crowd(&self) {
        let (mut crowded, now) = (self.crowded(), Instant::now());
        let first = crowded.filter(|(_, last)| now - *last < CALM).map_or(now, |(first, _)| first);
        *crowded = Some((first, now));
    }

    fn is_flooded(&self) -> bool {
        self.crowded().is_some_and(|(first, last)| last.elapsed() < CALM && last - first >= RUSH)
    }

    /// Until there is a place. Says whether there is one, otherwise the connection has ended.
    pub fn wait(&self, v: &Visitor) -> bool {
        let mut all = self.all();
        if v.waits() {
            loop {
                if v.speaks() {
                    self.let_in(&all);
                }
                if !v.waits() {
                    break;
                }
                if v.since.elapsed() > PATIENCE {
                    v.send_away();
                    break;
                }
                all = v.turn.wait_timeout(all, LOOK).unwrap_or_else(PoisonError::into_inner).0;
            }
        }
        drop(all);
        v.inside.get().is_some() && v.stream.set_nonblocking(false).is_ok()
    }

    pub fn count(&self) -> usize {
        self.all().len()
    }

    pub fn visit(&self, number: usize) -> Visit<'_> {
        Visit(self, number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Connections to nobody in particular, which are kept open.
    struct Door(TcpListener, Vec<TcpStream>);

    impl Door {
        fn new() -> Door {
            Door(TcpListener::bind("127.0.0.1:0").unwrap(), Vec::new())
        }
        fn open(&mut self) -> TcpStream {
            self.1.push(TcpStream::connect(self.0.local_addr().unwrap()).unwrap());
            self.0.accept().unwrap().0
        }
        fn come(&mut self, all: &Visitors, number: usize, address: &str) -> Arc<Visitor> {
            all.enter(number, self.open(), format!("{address}:1").parse().unwrap())
        }
        /// Many at the same moment. To open the connections can take longer than the first ones are left in peace.
        fn crowd(&mut self, all: &Visitors, many: usize) -> Vec<Arc<Visitor>> {
            let open: Vec<_> = (0..many).map(|_| self.open()).collect();
            open.into_iter().enumerate().map(|(n, s)| all.enter(n, s, "10.0.0.1:1".parse().unwrap())).collect()
        }
    }

    fn is_inside(v: &Visitor) -> bool {
        v.inside.get().is_some() && v.is_stranger()
    }

    #[test]
    fn a_crowd_from_one_address_waits_and_keeps_nobody_else_out() {
        let (all, mut door) = (Visitors::default(), Door::new());
        let crowd = door.crowd(&all, MAX_STRANGERS + 2);
        // Nobody was sent away for the last two.
        assert!(crowd[..MAX_STRANGERS].iter().all(|v| is_inside(v)));
        assert!(crowd[MAX_STRANGERS..].iter().all(|v| v.waits()));
        // Somebody from elsewhere need not wait.
        assert!(is_inside(&door.come(&all, 1000, "10.0.0.2")));
        // A place that gets free goes to the first of them, if all are silent.
        drop(all.visit(7));
        assert!(all.wait(&crowd[MAX_STRANGERS]) && crowd[MAX_STRANGERS + 1].waits());
    }

    #[test]
    fn who_speaks_gets_the_place_of_who_is_silent() {
        let (all, mut door) = (Visitors::default(), Door::new());
        let crowd = door.crowd(&all, MAX_STRANGERS + 2);
        crowd[0].has_asked();
        let began = Instant::now();
        door.1.last_mut().unwrap().write_all(b"GET").unwrap();
        assert!(all.wait(&crowd[MAX_STRANGERS + 1]));
        // It overtook the other one.
        assert!(crowd[MAX_STRANGERS].waits());
        // Not since `began`: to let all of them in can take a while.
        assert!(crowd[1].inside.get().unwrap().elapsed() >= IN_PEACE);
        if began.elapsed() < ASKING {
            assert!(is_inside(&crowd[0]) && !is_inside(&crowd[1]));
        }
        // What has come is still there to be read.
        let mut text = [0; 3];
        crowd[MAX_STRANGERS + 1].stream().read_exact(&mut text).unwrap();
        assert_eq!(&text, b"GET");
    }

    #[test]
    fn who_signed_in_makes_room() {
        let (all, mut door) = (Visitors::default(), Door::new());
        let first = door.crowd(&all, MAX_STRANGERS);
        first.iter().for_each(|v| v.is_known());
        assert!(is_inside(&door.come(&all, 1000, "10.0.0.1")));
    }

    #[test]
    fn if_too_many_wait_a_silent_one_from_there_goes() {
        let (all, mut door) = (Visitors { most: 20, ..Visitors::default() }, Door::new());
        let crowd = door.crowd(&all, MAX_STRANGERS + 20);
        crowd[MAX_STRANGERS].has_spoken();
        std::thread::sleep(CROWDED);
        door.come(&all, 1000, "10.0.0.1");
        assert!(crowd[MAX_STRANGERS].waits() && crowd[MAX_STRANGERS + 2].waits());
        assert!(!all.wait(&crowd[MAX_STRANGERS + 1]));
    }

    #[test]
    fn a_flood_keeps_nobody_out() {
        let (all, mut door) = (Visitors { most: 20, ..Visitors::default() }, Door::new());
        let crowd = door.crowd(&all, MAX_STRANGERS + 20);
        crowd.iter().for_each(|v| v.has_spoken());
        crowd[0].has_asked();
        std::thread::sleep(CROWDED);
        // At first it may be people who all begin at once. None of those who are there goes for another one.
        assert!(!all.wait(&door.come(&all, 1000, "10.0.0.1")));
        assert!(crowd.iter().all(|v| v.is_stranger()));
        // When it goes on, the new one gets a place, not from somebody with a whole request.
        let begun = Instant::now().checked_sub(RUSH).unwrap();
        *all.crowded() = Some((begun, begun));
        assert!(is_inside(&door.come(&all, 1001, "10.0.0.1")));
        assert!(is_inside(&crowd[0]) && !is_inside(&crowd[1]));
    }
}
