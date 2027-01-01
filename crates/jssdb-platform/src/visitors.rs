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
/// How many more may wait for a place. With those who are served it must stay below that number, too.
const MAX_WAITING: usize = 384;
/// How long everybody has to send a request before somebody from elsewhere gets the place.
const IN_PEACE: Duration = Duration::from_secs(1);
/// The same for somebody who waits at the same address, if nothing at all has come, and if something has. A password takes
/// time to check, longer if many sign in at once, so a stranger with a whole request stays for longer.
const SILENT: Duration = Duration::from_millis(250);
const SPEAKING: Duration = Duration::from_millis(500);
const ASKING: Duration = Duration::from_secs(5);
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

#[derive(Default)]
pub struct Visitors {
    /// By number, which grows.
    all: Mutex<All>,
}

/// A connection that counts until this is dropped.
pub struct Visit<'a>(&'a Visitors, usize);

impl Drop for Visit<'_> {
    fn drop(&mut self) {
        let mut all = self.0.all();
        all.remove(&self.1);
        let_in(&all);
    }
}

fn inside(all: &All) -> usize {
    all.values().filter(|v| v.inside.get().is_some()).count()
}

/// Give places to those who wait, for each address first to those who have spoken, in the order in which they came.
/// Only for them others have to go.
fn let_in(all: &All) {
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
    for v in all.values() {
        let most = if v.asked.load(Ordering::Relaxed) { ASKING } else if spoke(v) { SPEAKING } else { SILENT };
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

impl Visitors {
    fn all(&self) -> MutexGuard<'_, All> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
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

    /// Takes a new one in, who then has to `wait`. If too many wait, one from the address with most of them has to go:
    /// the one who has been silent for the longest time, or else the last one.
    pub fn enter(&self, number: usize, stream: TcpStream, from: SocketAddr) -> Arc<Visitor> {
        let v = Arc::new(Visitor {
            address: network(from.ip()), stream, since: Instant::now(), inside: OnceLock::new(), turn: Condvar::new(),
            spoke: AtomicBool::new(false), asked: AtomicBool::new(false), known: AtomicBool::new(false),
        });
        let mut all = self.all();
        all.insert(number, v.clone());
        let_in(&all);
        if !v.waits() {
            return v;
        }
        // So that `speaks` does not wait for an answer.
        if v.stream.set_nonblocking(true).is_err() {
            v.send_away();
        }
        let mut waiting: Vec<_> = all.iter().filter(|(_, v)| v.waits()).collect();
        if waiting.len() > MAX_WAITING {
            let mut by = HashMap::<IpAddr, usize>::new();
            waiting.iter().for_each(|(_, v)| *by.entry(v.address).or_default() += 1);
            let most = by.into_iter().max_by_key(|(_, n)| *n).map(|(a, _)| a);
            waiting.retain(|(_, v)| Some(v.address) == most);
            waiting.sort_unstable_by_key(|(n, _)| **n);
            if let Some((_, one)) = waiting.iter().find(|(_, v)| !v.speaks()).or(waiting.last()) {
                one.send_away();
            }
        }
        v
    }

    /// Until there is a place. Says whether there is one, otherwise the connection has ended.
    pub fn wait(&self, v: &Visitor) -> bool {
        let mut all = self.all();
        if v.waits() {
            loop {
                if v.speaks() {
                    let_in(&all);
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
        fn come(&mut self, all: &Visitors, number: usize, address: &str) -> Arc<Visitor> {
            self.1.push(TcpStream::connect(self.0.local_addr().unwrap()).unwrap());
            all.enter(number, self.0.accept().unwrap().0, format!("{address}:1").parse().unwrap())
        }
    }

    fn is_inside(v: &Visitor) -> bool {
        v.inside.get().is_some() && v.is_stranger()
    }

    #[test]
    fn a_crowd_from_one_address_waits_and_keeps_nobody_else_out() {
        let (all, mut door) = (Visitors::default(), Door::new());
        let crowd: Vec<_> = (0..MAX_STRANGERS + 2).map(|n| door.come(&all, n, "10.0.0.1")).collect();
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
        let crowd: Vec<_> = (0..MAX_STRANGERS + 2).map(|n| door.come(&all, n, "10.0.0.1")).collect();
        crowd[0].has_asked();
        let began = Instant::now();
        door.1.last_mut().unwrap().write_all(b"GET").unwrap();
        assert!(all.wait(&crowd[MAX_STRANGERS + 1]));
        // It overtook the other one.
        assert!(crowd[MAX_STRANGERS].waits());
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
        let first: Vec<_> = (0..MAX_STRANGERS).map(|n| door.come(&all, n, "10.0.0.1")).collect();
        first.iter().for_each(|v| v.is_known());
        assert!(is_inside(&door.come(&all, 1000, "10.0.0.1")));
    }

    #[test]
    fn if_too_many_wait_a_silent_one_from_there_goes() {
        let (all, mut door) = (Visitors::default(), Door::new());
        let mut crowd = Vec::new();
        for n in 0..MAX_STRANGERS + MAX_WAITING {
            crowd.push(door.come(&all, n, "10.0.0.1"));
        }
        crowd[MAX_STRANGERS].has_spoken();
        door.come(&all, 1000, "10.0.0.1");
        assert!(crowd[MAX_STRANGERS].waits() && crowd[MAX_STRANGERS + 2].waits());
        assert!(!all.wait(&crowd[MAX_STRANGERS + 1]));
    }
}
