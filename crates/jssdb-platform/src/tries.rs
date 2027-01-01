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
/// The same for one name from all addresses together. Of each only the first `FREE` count, and as many as here come back
/// in the time `FORGET`, so that it takes ten addresses that go on and on to keep new browsers out.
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
    /// Whether the free ones come back one by one, also while others go on.
    leaks: bool,
}

impl Counter {
    fn new(key: String, free: u32) -> Counter {
        Counter { key, free, longest: MAX_WAIT, leaks: false }
    }
    /// For a person in the directory of the company, by whatever name.
    pub fn person(id: &str) -> Counter {
        Counter::new(format!("person {id}"), FREE)
    }
}

/// What a try for one name counts for.
pub struct Limits {
    own: Vec<Counter>,
    /// For the name from everywhere: the first tries of an address, and those of addresses that have used them up.
    /// If these counted as well, a single address could keep everybody else out by going on for hours.
    name: Option<[Counter; 2]>,
}

impl Limits {
    fn only(own: Vec<Counter>) -> Limits {
        Limits { own, name: None }
    }
    /// For somebody who has signed in already and types the old password.
    pub fn signed_in(name: &str) -> Limits {
        Limits::only(vec![Counter::new(format!("signed-in {name}"), FREE)])
    }
    pub fn person(id: &str) -> Limits {
        Limits::only(vec![Counter::person(id)])
    }
}

struct Wrong {
    times: u32,
    last: Instant,
    /// Up to when `times` has leaked.
    leaked: Instant,
}

/// The wrong passwords of the last minutes.
#[derive(Default)]
pub struct Tries(Mutex<HashMap<String, Wrong>>);

impl Tries {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Wrong>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Fails if this try has to wait. Otherwise it counts as a wrong one for what is returned, until `right` or `undo`.
    pub fn count(&self, limits: &Limits) -> Result<Vec<Counter>, String> {
        self.count_at(limits, Instant::now())
    }

    fn count_at(&self, limits: &Limits, now: Instant) -> Result<Vec<Counter>, String> {
        let mut all = self.all();
        all.retain(|_, t| now.duration_since(t.last) < FORGET);
        let mut counters = limits.own.clone();
        if let Some([first, more]) = &limits.name {
            let used_up = counters.iter().any(|c| all.get(&c.key).is_some_and(|t| t.times >= c.free));
            counters.push(if used_up { more } else { first }.clone());
        }
        waits(&mut all, &counters, now)?;
        for c in &counters {
            add(&mut all, c, now);
        }
        Ok(counters)
    }

    /// Fails if it has to wait, and counts nothing.
    pub fn check(&self, counter: &Counter) -> Result<(), String> {
        waits(&mut self.all(), std::slice::from_ref(counter), Instant::now())
    }

    pub fn wrong(&self, counter: &Counter) {
        add(&mut self.all(), counter, Instant::now());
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

fn waits(all: &mut HashMap<String, Wrong>, counters: &[Counter], now: Instant) -> Result<(), String> {
    for c in counters {
        let Some(t) = all.get_mut(&c.key) else { continue };
        if c.leaks {
            let each = FORGET / c.free;
            let gone = u32::try_from(now.duration_since(t.leaked).as_nanos() / each.as_nanos()).unwrap_or(u32::MAX);
            t.leaked = if gone >= t.times { now } else { t.leaked + each * gone };
            t.times = t.times.saturating_sub(gone);
        }
        if t.times < c.free {
            continue;
        }
        let wait = Duration::from_secs(1 << (t.times - c.free).min(6)).min(c.longest);
        if now.duration_since(t.last) < wait {
            return Err(format!("zu viele falsche Versuche. Warte {} Sekunden", wait.as_secs()));
        }
    }
    Ok(())
}

fn add(all: &mut HashMap<String, Wrong>, c: &Counter, now: Instant) {
    if all.len() >= MAX && !all.contains_key(&c.key) {
        // Refusing instead would let made-up names keep everybody out.
        let oldest = all.iter().min_by_key(|(_, t)| t.last).map(|(n, _)| n.clone());
        oldest.and_then(|n| all.remove(&n));
    }
    let t = all.entry(c.key.clone()).or_insert(Wrong { times: 0, last: now, leaked: now });
    (t.times, t.last) = (t.times.saturating_add(1), now);
}

/// What counts as one address. With IPv6 a single computer can have as many as it wants in its network, and whoever rents a server often gets 65,536 networks.
pub fn network(address: IpAddr) -> IpAddr {
    match address.to_canonical() {
        IpAddr::V6(a) => IpAddr::V6(Ipv6Addr::from_bits(a.to_bits() & !(u128::MAX >> 48))),
        a => a,
    }
}

/// The counter of an address alone.
pub fn of_address(from: &From) -> Counter {
    Counter { key: format!("address {}", network(from.address)), free: FREE_ADDRESS, longest: MAX_WAIT_ADDRESS, leaks: false }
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

    fn own(&self, from: &From, name: &str) -> (Vec<Counter>, bool) {
        match self.known(from.devices, name) {
            Some(number) => (vec![Counter::new(format!("device {number}"), FREE)], true),
            None => (vec![Counter::new(format!("from {} {name}", network(from.address)), FREE)], false),
        }
    }

    /// What a try counts for if the password is checked here.
    pub fn local(&self, from: &From, name: &str) -> Limits {
        let (own, known) = self.own(from, name);
        let first = Counter { leaks: true, ..Counter::new(format!("name {name}"), FREE_ANYWHERE) };
        Limits { own, name: (!known).then(|| [first, Counter::new(format!("more {name}"), FREE_ANYWHERE)]) }
    }

    /// An Active Directory locks the whole account after some wrong passwords, so strangers get fewer, and all of theirs count.
    pub fn directory(&self, from: &From, name: &str) -> Limits {
        let (mut own, known) = self.own(from, name);
        if !known {
            own.push(Counter::new(format!("name {name}"), FREE));
        }
        Limits::only(own)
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
        assert_eq!([of("2001:db8:1:2:3::4"), of("::ffff:10.0.0.7"), of("10.0.0.7")], ["2001:db8:1::", "10.0.0.7", "10.0.0.7"]);
    }

    #[test]
    fn the_oldest_is_forgotten() {
        let t = Tries::default();
        let old = Instant::now().checked_sub(Duration::from_secs(60)).unwrap();
        t.all().extend((0..MAX).map(|i| (format!("x{i}"), Wrong { times: 1, last: old + Duration::from_millis(i as u64), leaked: old })));
        t.count(&Limits::only(vec![Counter::new("new".into(), FREE)])).unwrap();
        let all = t.all();
        assert!(all.len() == MAX && !all.contains_key("x0") && all.contains_key("x1") && all.contains_key("new"));
    }

    /// Ten hours in which some addresses try the name of anna every ten seconds. How often, of all the times she looks in
    /// from a new browser elsewhere, she has to wait, and how many passwords the others can try in an hour.
    fn siege(addresses: u8) -> (usize, usize) {
        let (t, d, begin) = (Tries::default(), Devices::new(), Instant::now());
        let at = |i: u8| From { address: IpAddr::from([10, 0, 0, i]), devices: "" };
        let (mut out, mut tried) = (0, 0);
        for step in 0..3600u32 {
            let now = begin + Duration::from_secs(10) * step;
            tried += (1..=addresses).filter(|&i| t.count_at(&d.local(&at(i), "anna"), now).is_ok()).count();
            if step % 30 == 29 {
                match t.count_at(&d.local(&at(200), "anna"), now) {
                    Ok(counted) => t.undo(&counted),
                    Err(_) => out += 1,
                }
            }
        }
        (out, tried / 10)
    }

    #[test]
    fn one_address_keeps_nobody_out_for_hours() {
        for addresses in [1, 5] {
            assert_eq!(siege(addresses).0, 0);
        }
        // However many they are, guessing stays slow.
        let (_, tried) = siege(150);
        assert!((50..400).contains(&tried), "{tried}");
    }
}
