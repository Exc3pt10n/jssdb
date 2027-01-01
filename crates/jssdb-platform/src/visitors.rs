//! The open connections. Strangers must not be able to take all of them, so those of people who
//! have not signed in make room for others.

use crate::tries::network;
use std::collections::HashMap;
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// How many strangers from one address can be there at once.
const MAX_STRANGERS: usize = 256;
/// How long everybody has to send a request before somebody else gets the place.
const IN_PEACE: Duration = Duration::from_secs(1);

/// One connection.
pub struct Visitor {
    pub address: IpAddr,
    stream: TcpStream,
    since: Instant,
    /// Does not count as a stranger: has sent a request as somebody who is signed in, or has been sent away already.
    known: AtomicBool,
}

impl Visitor {
    pub fn is_known(&self) {
        self.known.store(true, Ordering::Relaxed);
    }
    fn send_away(&self) {
        self.is_known();
        let _ = self.stream.shutdown(Shutdown::Both);
    }
    pub fn stream(&self) -> &TcpStream {
        &self.stream
    }
}

#[derive(Default)]
pub struct Visitors {
    all: Mutex<HashMap<usize, Arc<Visitor>>>,
}

/// A connection that counts until this is dropped.
pub struct Visit<'a>(&'a Visitors, usize);

impl Drop for Visit<'_> {
    fn drop(&mut self) {
        self.0.all().remove(&self.1);
    }
}

impl Visitors {
    fn all(&self) -> MutexGuard<'_, HashMap<usize, Arc<Visitor>>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the connection of a stranger if all places are taken: the one that has been there longest, from the address with most of them.
    pub fn make_room(&self, most: usize) -> bool {
        let all = self.all();
        if all.len() < most {
            return true;
        }
        let strangers = || all.values().filter(|v| !v.known.load(Ordering::Relaxed));
        let mut by = HashMap::<IpAddr, usize>::new();
        strangers().for_each(|v| *by.entry(v.address).or_default() += 1);
        let oldest = strangers().filter(|v| v.since.elapsed() >= IN_PEACE).max_by_key(|v| (by[&v.address], v.since.elapsed()));
        if let Some(v) = oldest {
            v.send_away();
        }
        false
    }

    /// Takes a new one in. If too many strangers from there are open, the oldest of them has to go.
    pub fn enter(&self, number: usize, stream: TcpStream, from: SocketAddr) -> Arc<Visitor> {
        let v = Arc::new(Visitor { address: network(from.ip()), stream, since: Instant::now(), known: AtomicBool::new(false) });
        let mut all = self.all();
        let own = || all.values().filter(|o| o.address == v.address && !o.known.load(Ordering::Relaxed));
        if own().count() >= MAX_STRANGERS && let Some(o) = own().min_by_key(|o| o.since) {
            o.send_away();
        }
        all.insert(number, v.clone());
        v
    }

    pub fn count(&self) -> usize {
        self.all().len()
    }

    pub fn visit(&self, number: usize) -> Visit<'_> {
        Visit(self, number)
    }
}
