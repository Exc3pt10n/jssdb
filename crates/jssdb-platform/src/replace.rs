//! Puts something else in the place of values, the same for equal ones, so that tables still fit
//! together. It takes a secret to compute it, and that never leaves the server.
//!
//! Numbers and codes are permuted among those that look alike, so two of them never become one.

use aws_lc_rs::hmac;
use std::collections::{HashMap, HashSet};

/// Rounds of the network that permutes. Small sets need more than the usual four.
const ROUNDS: u8 = 12;
/// Longer codes are replaced sign by sign.
const LARGEST: u128 = 1 << 118;
/// Texts without digits up to this length are codes, such as units and currencies.
const SHORT: usize = 4;

pub struct Replacer {
    key: hmac::Key,
    /// What the model itself names stays, because its queries look for it.
    kept: HashSet<String>,
    known: HashMap<String, String>,
    /// Figures are multiplied by it.
    scale: f64,
}

/// Digits without the zeros in front, if the text is nothing else.
fn number(text: &str) -> Option<&str> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())).then(|| text.trim_start_matches('0'))
}

/// How equal things are written the same: `00815` in one system is 815 in another.
fn canonical(text: &str) -> &str {
    let text = text.trim();
    match number(text) {
        Some("") => "0",
        Some(n) => n,
        None => text,
    }
}

/// The signs that can stand in the place of one.
fn alike(c: u8) -> Option<(u8, u128)> {
    match c {
        b'0'..=b'9' => Some((b'0', 10)),
        b'a'..=b'z' => Some((b'a', 26)),
        b'A'..=b'Z' => Some((b'A', 26)),
        _ => None,
    }
}

impl Replacer {
    pub fn new(secret: &str, kept: impl IntoIterator<Item = String>) -> Replacer {
        let kept = kept.into_iter().map(|k| canonical(&k).to_string()).collect();
        let mut r = Replacer { key: hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes()), kept, known: HashMap::new(), scale: 1.0 };
        // From half to double.
        r.scale = 2f64.powf(r.share("scale", "") * 2.0 - 1.0);
        r
    }

    /// One of its own for each group of columns. Otherwise a running number in one of them would
    /// tell what the numbers in the others were.
    pub fn group(secret: &str, name: &str, kept: impl IntoIterator<Item = String>) -> Replacer {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let own = hmac::sign(&key, name.as_bytes());
        Replacer::new(&own.as_ref().iter().map(|b| format!("{b:02x}")).collect::<String>(), kept)
    }

    /// Where a row stands among the others.
    pub fn place(&self, row: usize) -> u128 {
        self.random(&[b"row", &row.to_le_bytes()])
    }

    fn random(&self, parts: &[&[u8]]) -> u128 {
        let mut c = hmac::Context::with_key(&self.key);
        for p in parts {
            c.update(&(p.len() as u64).to_le_bytes());
            c.update(p);
        }
        c.sign().as_ref()[..16].iter().fold(0, |n, b| n << 8 | u128::from(*b))
    }

    /// From 0 to below 1.
    fn share(&self, what: &str, of: &str) -> f64 {
        (self.random(&[what.as_bytes(), of.as_bytes()]) >> 75) as f64 / (1u64 << 53) as f64
    }

    /// The place of `x` in a secret order of the numbers below `n`.
    fn permute(&self, what: &str, mut x: u128, n: u128) -> u128 {
        let half = (128 - n.saturating_sub(1).leading_zeros()).div_ceil(2).max(1);
        let mask = (1u128 << half) - 1;
        loop {
            let (mut l, mut r) = (x >> half, x & mask);
            for round in 0..ROUNDS {
                let f = self.random(&[what.as_bytes(), &n.to_le_bytes(), &[round], &r.to_le_bytes()]);
                (l, r) = (r, l ^ (f & mask));
            }
            x = l << half | r;
            // The network permutes some more numbers. Going on until one fits permutes those that do.
            if x < n {
                return x;
            }
        }
    }

    /// Whether the rows of a value are among so many percent.
    pub fn chosen(&self, text: &str, percent: u32) -> bool {
        self.share("chosen", canonical(text)) * 100.0 < f64::from(percent)
    }

    pub fn text(&mut self, text: &str) -> String {
        let key = canonical(text);
        // Zeros stand for nothing, as in SAP.
        if key.is_empty() || key == "0" || self.kept.contains(key) {
            return text.into();
        }
        let new = match self.known.get(key) {
            Some(new) => new.clone(),
            None => {
                let new = self.compute(key);
                self.known.insert(key.into(), new.clone());
                new
            }
        };
        // As many zeros in front as before.
        match number(text.trim()) {
            Some(n) => "0".repeat(text.trim().len() - n.len()) + &new,
            None => new,
        }
    }

    pub fn number(&mut self, n: i64) -> i64 {
        let new = self.text(&n.unsigned_abs().to_string()).parse::<i64>().unwrap_or(n);
        if n < 0 { -new } else { new }
    }

    fn compute(&self, key: &str) -> String {
        // Those that stay must not be given to others.
        let free = |step: &dyn Fn(String) -> String| {
            let mut new = step(key.into());
            while self.kept.contains(&new) {
                new = step(new);
            }
            new
        };
        let digits = key.len() as u32;
        if number(key).is_some() && digits <= 19 {
            let least = 10u128.pow(digits - 1);
            // All of them must fit into the type.
            let count = (least * 9).min(i64::MAX as u128 + 1 - least);
            if key.parse::<u128>().is_ok_and(|n| n - least < count) {
                return free(&|x| (least + self.permute("number", x.parse::<u128>().unwrap_or(least) - least, count)).to_string());
            }
        }
        let code = key.is_ascii() && !key.contains(char::is_whitespace) && (key.len() <= SHORT || key.contains(|c: char| c.is_ascii_digit()));
        if code && key.bytes().any(|b| alike(b).is_some()) { free(&|x| self.code(&x)) } else { free(&|x| self.name(&x)) }
    }

    /// Other letters and digits in the same places.
    fn code(&self, text: &str) -> String {
        let shape: Vec<u8> = text.bytes().map(|b| alike(b).map_or(b, |a| a.0)).collect();
        let sizes = || text.bytes().filter_map(alike).map(|a| a.1);
        let count = sizes().try_fold(1u128, |n, s| n.checked_mul(s).filter(|n| *n <= LARGEST));
        let mut digits: Vec<u128> = match count {
            Some(count) => {
                let x = text.bytes().filter_map(|b| alike(b).map(|(first, s)| (u128::from(b - first), s))).fold(0, |x, (d, s)| x * s + d);
                let mut y = self.permute(&format!("code {}", String::from_utf8_lossy(&shape)), x, count);
                let mut out: Vec<u128> = sizes().collect::<Vec<_>>().into_iter().rev().map(|s| {
                    let d = y % s;
                    y /= s;
                    d
                }).collect();
                out.reverse();
                out
            }
            // So many that two becoming equal need not be feared.
            None => sizes().enumerate().map(|(i, s)| self.random(&[b"sign", text.as_bytes(), &i.to_le_bytes()]) % s).collect(),
        };
        let mut next = digits.drain(..);
        shape.iter().map(|b| char::from(if alike(*b).is_some() { b + next.next().unwrap_or(0) as u8 } else { *b })).collect()
    }

    /// Two words that can be spoken. They do not even tell how long the text was.
    fn name(&self, text: &str) -> String {
        const FIRST: &[u8; 16] = b"bdfghjklmnprstvw";
        const SECOND: &[u8; 5] = b"aeiou";
        let mut n = self.random(&[b"name", text.as_bytes()]);
        let mut out = String::new();
        for syllable in 0..7 {
            let first = char::from(FIRST[(n % 16) as usize]);
            if syllable == 3 {
                out.push(' ');
            }
            out.push(if syllable % 3 == 0 && syllable < 6 { first.to_ascii_uppercase() } else { first });
            out.push(char::from(SECOND[(n / 16 % 5) as usize]));
            n /= 80;
        }
        out
    }

    /// A figure that is up to a tenth off and in another scale. Equal ones stay equal, and so does the
    /// sign, so that sums and rules mostly still work.
    pub fn blur(&self, n: f64, written: &str) -> f64 {
        n * self.scale * (0.9 + 0.2 * self.share("figure", written))
    }

    pub fn blur_whole(&self, n: i64, scale: u8) -> i64 {
        // 12.5 and 12.50 are the same.
        let (mut short, mut places) = (n, scale);
        while places > 0 && short % 10 == 0 {
            (short, places) = (short / 10, places - 1);
        }
        let new = self.blur(n as f64, &format!("{} {places}", short.unsigned_abs())).round() as i64;
        // Something does not become nothing.
        if new == 0 { n.signum() } else { new }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_values_stay_different_and_keep_their_look() {
        let mut r = Replacer::new("secret", ["17", "A1", "EUR"].map(String::from));
        for all in [1..=9, 10..=99, 1000..=9999] {
            let new: HashSet<i64> = all.clone().map(|n| r.number(n)).collect();
            assert_eq!(new, all.collect());
        }
        assert_eq!((r.number(17), r.number(0), r.number(-17)), (17, 0, -17));
        let codes: Vec<String> = ('A'..='Z').flat_map(|c| (0..10).map(move |d| format!("{c}{d}"))).collect();
        let new: HashSet<String> = codes.iter().map(|c| r.text(c)).collect();
        assert_eq!(new, codes.iter().cloned().collect());
        assert_eq!((r.text("A1"), r.text("EUR"), r.text("")), ("A1".into(), "EUR".into(), String::new()));
        assert!((0..2000).filter(|n| r.number(1_000_000 + n) == 1_000_000 + n).count() < 3);

        // The same thing in several systems.
        let n = r.number(815);
        assert_eq!((r.text("0000815"), r.text("815"), r.text(" 815")), (format!("0000{n}"), n.to_string(), n.to_string()));
        assert!([i64::MAX, 1_000_000_000_000_000_000, i64::MIN + 1].iter().all(|n| r.number(*n) != *n));
        let k = r.text("K-1023/ab");
        assert!(k != "K-1023/ab" && k.len() == 9 && &k[1..2] == "-" && &k[6..7] == "/", "{k}");
        assert_eq!(r.text(&"a1".repeat(40)).len(), 80);
        let name = r.text("Müller & Söhne GmbH");
        assert!(name.len() == 15 && r.text("Müller & Söhne GmbH ") == name && r.text("Muller") != name, "{name}");
        // Another secret gives something else, and so does another group.
        let group = |name: &str| Replacer::group("secret", name, []).number(123_456);
        assert!(group("a") == group("a") && group("a") != group("b"));
        assert_ne!(Replacer::new("other", []).text("Müller & Söhne GmbH"), name);
    }

    #[test]
    fn figures_keep_their_sign_and_their_order_of_size() {
        let r = Replacer::new("secret", []);
        for n in [1, 50, -300, 1_000_000] {
            let new = r.blur_whole(n, 2);
            assert!(new.signum() == n.signum() && (n.abs() * 2 / 5..=n.abs() * 9 / 4 + 1).contains(&new.abs()), "{n} {new}");
        }
        assert_eq!((r.blur_whole(0, 0), r.blur_whole(1250, 2)), (0, r.blur_whole(1250, 2)));
        assert!((r.blur_whole(12_500, 3) - r.blur_whole(1250, 2) * 10).abs() <= 5);
    }
}
