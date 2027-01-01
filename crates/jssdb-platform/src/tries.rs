//! Keeps strangers from guessing passwords without letting them keep somebody else out. Wrong
//! passwords count for the name together with the address that they come from, and for both alone
//! only when there are far more. A browser in which somebody has signed in before counts for itself,
//! so whatever strangers do elsewhere, it gets its tries.

use crate::users::{guarded, random_text, write_private};
use aws_lc_rs::hmac::{HMAC_SHA256, Key, sign, verify};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Wrong passwords before the next try has to wait.
pub const FREE: u32 = 5;
/// The same for one name from all addresses together.
const FREE_ANYWHERE: u32 = 50;
/// The same for one address and all names together. Many people can share one.
const FREE_ADDRESS: u32 = 100;
const MAX_WAIT: Duration = Duration::from_secs(60);
/// Colleagues at the address of an attacker wait no longer than this.
const MAX_WAIT_ADDRESS: Duration = Duration::from_secs(4);
/// After this time without a try, wrong passwords are forgotten.
const FORGET: Duration = Duration::from_secs(15 * 60);
/// What to remember. Of more, the oldest is forgotten.
const MAX: usize = 30_000;
/// Belongs to this project on this server. Left out of backups, because whoever has it can make browsers that count for themselves.
pub const KEY: &str = "geraete.schluessel";
/// How many people one browser can know.
const MAX_PEOPLE: usize = 5;

/// Where somebody signs in from.
pub struct From<'a> {
    pub address: IpAddr,
    /// What the browser keeps from earlier times.
    pub devices: &'a str,
}

/// Something that wrong passwords are counted for.
#[derive(Clone, Debug, PartialEq)]
pub struct Counter {
    /// Names have no spaces, so nobody can choose one that is another counter.
    key: String,
    free: u32,
    longest: Duration,
}

impl Counter {
    fn new(key: String, free: u32) -> Counter {
        Counter { key, free, longest: MAX_WAIT }
    }
    /// For somebody who has signed in already and types the old password.
    pub fn own(name: &str) -> Counter {
        Counter::new(format!("signed-in {name}"), FREE)
    }
    /// For a person in the directory of the company, by whatever name.
    pub fn person(id: &str) -> Counter {
        Counter::new(format!("person {id}"), FREE)
    }
}

struct Wrong {
    times: u32,
    last: Instant,
}

/// The wrong passwords of the last minutes.
#[derive(Default)]
pub struct Tries(Mutex<HashMap<String, Wrong>>);

impl Tries {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Wrong>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fails if one of them has to wait. Otherwise the try counts as a wrong one until `right` or `undo`.
    pub fn count(&self, counters: &[Counter]) -> Result<(), String> {
        let mut all = self.all();
        all.retain(|_, t| t.last.elapsed() < FORGET);
        waits(&all, counters)?;
        for c in counters {
            add(&mut all, c);
        }
        Ok(())
    }

    /// Fails if it has to wait, and counts nothing.
    pub fn check(&self, counter: &Counter) -> Result<(), String> {
        waits(&self.all(), std::slice::from_ref(counter))
    }

    pub fn wrong(&self, counter: &Counter) {
        add(&mut self.all(), counter);
    }

    pub fn right(&self, counters: &[Counter]) {
        let mut all = self.all();
        for c in counters {
            all.remove(&c.key);
        }
    }

    /// Nobody has looked at the password.
    pub fn undo(&self, counters: &[Counter]) {
        let mut all = self.all();
        for c in counters {
            if let Some(t) = all.get_mut(&c.key) {
                t.times = t.times.saturating_sub(1);
            }
        }
    }
}

fn waits(all: &HashMap<String, Wrong>, counters: &[Counter]) -> Result<(), String> {
    for c in counters {
        let Some(t) = all.get(&c.key).filter(|t| t.times >= c.free) else { continue };
        let wait = Duration::from_secs(1 << (t.times - c.free).min(6)).min(c.longest);
        if t.last.elapsed() < wait {
            return Err(format!("zu viele falsche Versuche. Warte {} Sekunden", wait.as_secs()));
        }
    }
    Ok(())
}

fn add(all: &mut HashMap<String, Wrong>, c: &Counter) {
    if all.len() >= MAX && !all.contains_key(&c.key) {
        // Refusing instead would let made-up names keep everybody out.
        let oldest = all.iter().min_by_key(|(_, t)| t.last).map(|(n, _)| n.clone());
        oldest.and_then(|n| all.remove(&n));
    }
    let t = all.entry(c.key.clone()).or_insert(Wrong { times: 0, last: Instant::now() });
    (t.times, t.last) = (t.times.saturating_add(1), Instant::now());
}

/// What counts as one address. With IPv6 a single computer can have as many as it wants in its network.
pub fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(a) => IpAddr::V6(Ipv6Addr::from_bits(a.to_bits() & !u128::from(u64::MAX))),
        a => a,
    }
}

/// The counter of an address alone.
pub fn of_address(from: &From) -> Counter {
    Counter { key: format!("address {}", network(from.address)), free: FREE_ADDRESS, longest: MAX_WAIT_ADDRESS }
}

/// Recognizes browsers in which somebody has signed in before.
pub struct Devices(Key);

impl Devices {
    /// With the key of a project, which is made at the first use. Without it all browsers would be new after a restart.
    pub fn of(project: &Path) -> Result<Devices, String> {
        let dir = project.join("zugang");
        let key = guarded(&dir, || match std::fs::read_to_string(dir.join(KEY)) {
            Ok(k) if k.trim().len() >= 64 => Ok(k.trim().to_string()),
            // Nothing depends on the old one but that people have to wait if somebody guesses their password.
            Ok(_) => renew(&dir),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => renew(&dir),
            Err(e) => Err(format!("zugang/{KEY}: {e}")),
        })?;
        Ok(Devices(Key::new(HMAC_SHA256, key.as_bytes())))
    }

    #[cfg(test)]
    pub fn new() -> Devices {
        Devices(Key::new(HMAC_SHA256, b"only for tests"))
    }

    /// The number of this browser, if `name` has signed in there.
    fn known<'a>(&self, devices: &'a str, name: &str) -> Option<&'a str> {
        parts(devices).find(|(number, proof)| bytes(proof).is_some_and(|p| verify(&self.0, said(number, name).as_bytes(), &p).is_ok())).map(|(n, _)| n)
    }

    /// What the browser keeps from now on, because `name` has signed in there.
    pub fn remember(&self, devices: &str, name: &str) -> Result<String, String> {
        let number = random_text()?;
        let proof: String = sign(&self.0, said(&number, name).as_bytes()).as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let old = self.known(devices, name);
        let others = parts(devices).filter(|(n, _)| Some(*n) != old).take(MAX_PEOPLE - 1).map(|(n, p)| format!("{n}-{p}"));
        Ok(std::iter::once(format!("{number}-{proof}")).chain(others).collect::<Vec<_>>().join("."))
    }

    /// For which counters a wrong password of this name counts. `anywhere` is how many are free from all addresses together.
    fn counters(&self, from: &From, name: &str, anywhere: u32) -> Vec<Counter> {
        match self.known(from.devices, name) {
            Some(number) => vec![Counter::new(format!("device {number}"), FREE)],
            None => vec![Counter::new(format!("from {} {name}", network(from.address)), FREE), Counter::new(format!("name {name}"), anywhere)],
        }
    }

    pub fn local(&self, from: &From, name: &str) -> Vec<Counter> {
        self.counters(from, name, FREE_ANYWHERE)
    }

    /// An Active Directory locks the whole account after some wrong passwords, so strangers get fewer.
    pub fn directory(&self, from: &From, name: &str) -> Vec<Counter> {
        self.counters(from, name, FREE)
    }

    pub fn is_known(&self, from: &From, name: &str) -> bool {
        self.known(from.devices, name).is_some()
    }
}

fn renew(dir: &Path) -> Result<String, String> {
    let new = random_text()?;
    write_private(dir, KEY, &new)?;
    Ok(new)
}

fn said(number: &str, name: &str) -> String {
    format!("{number} {name}")
}

/// Numbers with their proofs. What looks different is not from here, and must not get into a header.
fn parts(devices: &str) -> impl Iterator<Item = (&str, &str)> {
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    devices.split('.').filter_map(|p| p.split_once('-')).filter(move |(n, p)| hex(n) && hex(p)).take(MAX_PEOPLE)
}

fn bytes(hex: &str) -> Option<Vec<u8>> {
    (0..hex.len() / 2).map(|i| u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_browser_is_known_only_for_who_signed_in_there() {
        let d = Devices::new();
        let one = d.remember("", "anna").unwrap();
        assert!(d.known(&one, "anna").is_some() && d.known(&one, "ben").is_none());
        let both = d.remember(&one, "ben").unwrap();
        assert!(d.known(&both, "anna").is_some() && d.known(&both, "ben").is_some());
        // Somebody who signs in again gets a new number, and the old one goes.
        let again = d.remember(&both, "anna").unwrap();
        assert!(d.known(&again, "anna") != d.known(&both, "anna") && parts(&again).count() == 2);
        // Another key, a changed proof, and something that would end a header.
        let other = Devices(Key::new(HMAC_SHA256, b"another"));
        assert!(other.known(&one, "anna").is_none());
        let last = if one.ends_with('0') { "1" } else { "0" };
        assert!(d.known(&format!("{}{last}", &one[..one.len() - 1]), "anna").is_none());
        assert_eq!(parts(&d.remember("a-b.\r\nSet-Cookie: x=y.é-é", "anna").unwrap()).count(), 1);
        let many = (0..9).fold(String::new(), |all, i| d.remember(&all, &format!("n{i}")).unwrap());
        assert!(parts(&many).count() == MAX_PEOPLE && many.len() < 700 && d.known(&many, "n8").is_some() && d.known(&many, "n0").is_none());
    }

    #[test]
    fn one_network_is_one_address() {
        let of = |a: &str| network(a.parse().unwrap()).to_string();
        assert_eq!([of("2001:db8:1:2:3::4"), of("::ffff:10.0.0.7"), of("10.0.0.7")], ["2001:db8:1:2::", "10.0.0.7", "10.0.0.7"]);
    }

    #[test]
    fn the_oldest_is_forgotten() {
        let t = Tries::default();
        let old = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        t.all().extend((0..MAX).map(|i| (format!("x{i}"), Wrong { times: 1, last: old + Duration::from_millis(i as u64) })));
        t.count(&[Counter::new("new".into(), FREE)]).unwrap();
        let all = t.all();
        assert!(all.len() == MAX && !all.contains_key("x0") && all.contains_key("x1") && all.contains_key("new"));
    }
}
