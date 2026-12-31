//! Functions on text. Their patterns are checked and compiled when they are built,
//! so an expression can only hold working ones.

use memchr::memmem::Finder;
use jssdb_types::{DataType, Error, Result, Value};
use std::borrow::Cow;
use std::sync::Arc;

/// Regular expressions a plan read from outside may contain; each takes memory.
pub const MAX_REGEXES: usize = 64;
const MAX_REGEX_BYTES: usize = 1 << 20;

/// A plan must not ask for any amount of memory.
pub const MAX_PAD: u64 = 1_000;

/// One text in, one value out, and NULL for NULL. None of them can fail.
#[derive(Clone, Debug, PartialEq)]
pub enum TextFn {
    /// Length in bytes of UTF-8.
    ByteLength,
    Lower,
    Upper,
    Like(Arc<Like>),
    Replace(Arc<Replace>),
    /// At most `take` characters after the first `skip`.
    Substring { skip: u64, take: u64 },
    /// Exactly `to` characters: cut at the end, or filled up on one side with `with` again and again.
    Pad { left: bool, to: u64, with: Arc<str> },
}

impl TextFn {
    pub fn like(pattern: &str) -> Self {
        TextFn::Like(Like::new(pattern).into())
    }
    pub fn replace(pattern: &str, with: &str) -> Result<Self> {
        Ok(TextFn::Replace(Replace::new(pattern, with)?.into()))
    }
    pub fn pad(left: bool, to: u64, with: &str) -> Result<Self> {
        if to > MAX_PAD || with.is_empty() {
            return Err(Error::Validation(format!("padding needs a length of at most {MAX_PAD} and a text to fill with")));
        }
        Ok(TextFn::Pad { left, to, with: with.into() })
    }
    pub fn output(&self) -> DataType {
        match self {
            TextFn::ByteLength => DataType::Int64,
            TextFn::Like(_) => DataType::Bool,
            TextFn::Lower | TextFn::Upper | TextFn::Replace(_) | TextFn::Substring { .. } | TextFn::Pad { .. } => DataType::Utf8,
        }
    }
    /// The result for one value, NULL included.
    pub fn apply(&self, v: &Value) -> Value {
        let Value::Utf8(s) = v else { return Value::Null };
        match self {
            TextFn::ByteLength => Value::Int64(s.len() as i64),
            TextFn::Lower => Value::Utf8(lower(s).into_owned()),
            TextFn::Upper => Value::Utf8(upper(s).into_owned()),
            TextFn::Like(l) => Value::Bool(l.matches(s)),
            TextFn::Replace(r) => Value::Utf8(r.replace(s, &mut r.slots()).into_owned()),
            TextFn::Substring { skip, take } => Value::Utf8(substring(s, *skip, *take).into()),
            TextFn::Pad { left, to, with } => Value::Utf8(pad(s, *left, *to, with)),
        }
    }
}

/// See `TextFn::Pad`. An empty `with` fills nothing.
pub fn pad(s: &str, left: bool, to: u64, with: &str) -> String {
    let there = s.chars().count() as u64;
    if there >= to || with.is_empty() {
        return substring(s, 0, to).into();
    }
    let fill = with.chars().cycle().take((to - there) as usize);
    if left { fill.chain(s.chars()).collect() } else { s.chars().chain(fill).collect() }
}

/// Every character in lower case, one by one. Those whose lower case is several characters stay, as in PostgreSQL,
/// so the number of characters never changes.
pub fn lower(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return if s.bytes().any(|b| b.is_ascii_uppercase()) { s.to_ascii_lowercase().into() } else { s.into() };
    }
    s.chars().map(|c| single(c, c.to_lowercase())).collect::<String>().into()
}

/// Like `lower`, so `ß` stays `ß`.
pub fn upper(s: &str) -> Cow<'_, str> {
    if s.is_ascii() {
        return if s.bytes().any(|b| b.is_ascii_lowercase()) { s.to_ascii_uppercase().into() } else { s.into() };
    }
    s.chars().map(|c| single(c, c.to_uppercase())).collect::<String>().into()
}

fn single(c: char, mut changed: impl Iterator<Item = char>) -> char {
    match (changed.next(), changed.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// At most `take` characters after the first `skip`.
pub fn substring(s: &str, skip: u64, take: u64) -> &str {
    let after = |s: &str, chars: u64| {
        let n = usize::try_from(chars).unwrap_or(usize::MAX);
        // Often the part before the cut is ASCII, where characters are bytes.
        match s.as_bytes().get(..n) {
            None if s.len() <= n => s.len(),
            Some(b) if b.is_ascii() => n,
            _ => s.char_indices().nth(n).map_or(s.len(), |(i, _)| i),
        }
    };
    let rest = &s[after(s, skip)..];
    &rest[..after(rest, take)]
}

/// A SQL `LIKE` pattern: `%` is any text, `_` any one character. There is no escape.
#[derive(Debug)]
pub struct Like {
    pattern: String,
    /// The texts between the `%`.
    parts: Vec<Part>,
}

impl PartialEq for Like {
    fn eq(&self, o: &Self) -> bool {
        self.pattern == o.pattern
    }
}

#[derive(Debug)]
struct Part {
    text: String,
    /// Contains `_`.
    wild: bool,
    /// Prepared once, which is worth it from a few rows on.
    finder: Finder<'static>,
}

impl Part {
    /// What follows this part at the start of `s`.
    fn strip_prefix<'s>(&self, s: &'s str) -> Option<&'s str> {
        if !self.wild {
            return s.strip_prefix(self.text.as_str());
        }
        let mut rest = s.chars();
        self.text.chars().all(|p| rest.next().is_some_and(|c| p == '_' || p == c)).then_some(rest.as_str())
    }
    fn is_suffix(&self, s: &str) -> bool {
        if !self.wild {
            return s.ends_with(self.text.as_str());
        }
        let mut rest = s.chars().rev();
        self.text.chars().rev().all(|p| rest.next().is_some_and(|c| p == '_' || p == c))
    }
    /// What follows the first occurrence in `s`.
    fn after<'s>(&self, s: &'s str) -> Option<&'s str> {
        if !self.wild {
            return self.finder.find(s.as_bytes()).map(|i| &s[i + self.text.len()..]);
        }
        s.char_indices().find_map(|(i, _)| self.strip_prefix(&s[i..]))
    }
}

impl Like {
    pub fn new(pattern: &str) -> Self {
        let part = |t: &str| Part { text: t.into(), wild: t.contains('_'), finder: Finder::new(t).into_owned() };
        Like { pattern: pattern.into(), parts: pattern.split('%').map(part).collect() }
    }
    pub fn pattern(&self) -> &str {
        &self.pattern
    }
    /// The longest text that every match contains. It is likely the rarest, too.
    fn longest(&self) -> Option<&Part> {
        self.parts.iter().filter(|p| !p.wild && !p.text.is_empty()).max_by_key(|p| p.text.len())
    }
    /// Can it `search`?
    pub fn has_text(&self) -> bool {
        self.longest().is_some()
    }
    /// Call `hit` with every row that matches, in order. Row `i` is `text[offsets[i]..offsets[i + 1]]`.
    /// Needs `has_text`.
    pub fn search(&self, text: &str, offsets: &[usize], mut hit: impl FnMut(usize)) {
        let (Some(part), Some(end)) = (self.longest(), offsets.last()) else { return };
        let only = matches!(&self.parts[..], [a, _, c] if a.text.is_empty() && c.text.is_empty());
        let (mut row, mut from) = (0, offsets[0]);
        while let Some(at) = part.finder.find(&text.as_bytes()[from..*end]) {
            let at = from + at;
            while offsets[row + 1] <= at {
                row += 1;
            }
            // If the first one in this row reaches into the next row, so do all others.
            let inside = at + part.text.len() <= offsets[row + 1];
            if inside && (only || self.matches(&text[offsets[row]..offsets[row + 1]])) {
                hit(row);
            }
            row += 1;
            from = offsets[row];
        }
    }
    pub fn matches(&self, s: &str) -> bool {
        match &self.parts[..] {
            [all] => all.strip_prefix(s) == Some(""),
            [first, middle @ .., last] => {
                // Taking the first occurrence of each part leaves the most for the next ones.
                let rest = first.strip_prefix(s).and_then(|s| middle.iter().try_fold(s, |s, p| p.after(s)));
                rest.is_some_and(|r| last.is_suffix(r))
            }
            [] => unreachable!("splitting yields at least one part"),
        }
    }
}

/// Replaces the first match of a regular expression.
#[derive(Debug)]
pub struct Replace {
    pattern: String,
    with: String,
    regex: regex::Regex,
    pieces: Vec<Piece>,
}

impl PartialEq for Replace {
    fn eq(&self, o: &Self) -> bool {
        (&self.pattern, &self.with) == (&o.pattern, &o.with)
    }
}

/// A piece of the replacement.
#[derive(Debug)]
enum Piece {
    Text(String),
    Group(usize),
}

/// Reusable memory for the positions of one match.
pub struct Slots(regex::CaptureLocations);

impl Replace {
    /// In `with`, `\1` to `\9` are the groups, `\0` is the whole match and `\\` a backslash.
    pub fn new(pattern: &str, with: &str) -> Result<Self> {
        let bad = |m: String| Error::Parse(format!("regular expression: {m}"));
        let built = regex::RegexBuilder::new(pattern).size_limit(MAX_REGEX_BYTES).build();
        let regex = built.map_err(|e| {
            // The library draws a picture over several lines; its last line says it all.
            let m = e.to_string();
            bad(m.lines().last().unwrap_or_default().trim_start_matches("error: ").into())
        })?;
        let mut pieces = Vec::new();
        let mut text = String::new();
        let mut chars = with.chars();
        while let Some(c) = chars.next() {
            let next = if c == '\\' { chars.next() } else { Some(c) };
            match next {
                Some(d) if c == '\\' && d.is_ascii_digit() => {
                    let group = d as usize - '0' as usize;
                    if group >= regex.captures_len() {
                        return Err(bad(format!("the replacement uses group {group}, which does not exist")));
                    }
                    if !text.is_empty() {
                        pieces.push(Piece::Text(std::mem::take(&mut text)));
                    }
                    pieces.push(Piece::Group(group));
                }
                Some(d) if c != '\\' || d == '\\' => text.push(d),
                _ => return Err(bad("a backslash in the replacement needs a digit or a backslash after it".into())),
            }
        }
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        Ok(Replace { pattern: pattern.into(), with: with.into(), regex, pieces })
    }
    pub fn pattern(&self) -> &str {
        &self.pattern
    }
    pub fn with(&self) -> &str {
        &self.with
    }
    pub fn slots(&self) -> Slots {
        Slots(self.regex.capture_locations())
    }
    /// Borrows from `s` where the result is a part of it.
    pub fn replace<'s>(&self, s: &'s str, slots: &mut Slots) -> Cow<'s, str> {
        let Some(hit) = self.regex.captures_read(&mut slots.0, s) else { return s.into() };
        // A group that took no part in the match is empty.
        let group = |i: usize| slots.0.get(i).map_or("", |(a, b)| &s[a..b]);
        if let ([Piece::Group(i)], 0) = (&self.pieces[..], s.len() - hit.len()) {
            return group(*i).into();
        }
        let mut out = String::from(&s[..hit.start()]);
        for p in &self.pieces {
            out.push_str(match p {
                Piece::Text(t) => t,
                Piece::Group(i) => group(*i),
            });
        }
        out.push_str(&s[hit.end()..]);
        out.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition of LIKE, without any cleverness.
    fn naive(p: &[char], s: &[char]) -> bool {
        match (p.first(), s.first()) {
            (None, _) => s.is_empty(),
            (Some('%'), _) => (0..=s.len()).any(|i| naive(&p[1..], &s[i..])),
            (Some(a), Some(b)) => (*a == '_' || a == b) && naive(&p[1..], &s[1..]),
            _ => false,
        }
    }

    #[test]
    fn like_follows_its_definition() {
        let words = |alphabet: &[char], longest: usize| {
            let mut all = vec![vec![]];
            let mut last = all.clone();
            for _ in 0..longest {
                last = last.iter().flat_map(|w: &Vec<char>| alphabet.iter().map(move |c| [&w[..], &[*c]].concat())).collect();
                all.extend(last.iter().cloned());
            }
            all
        };
        let texts = words(&['a', 'é'], 5);
        for p in words(&['a', 'é', '%', '_'], 5) {
            let like = Like::new(&p.iter().collect::<String>());
            for s in &texts {
                assert_eq!(like.matches(&s.iter().collect::<String>()), naive(&p, s), "{s:?} like {p:?}");
            }
            // All of them in a row, after something that is not to be read.
            let (mut all, mut offsets) = (String::from("aé"), vec![3]);
            for s in &texts {
                all.extend(s);
                offsets.push(all.len());
            }
            all.push_str("éa");
            let mut hits = vec![];
            like.search(&all, &offsets, |i| hits.push(i));
            let want: Vec<_> = (0..texts.len()).filter(|i| like.has_text() && naive(&p, &texts[*i])).collect();
            assert_eq!(hits, want, "{p:?}");
        }
    }

    #[test]
    fn substrings() {
        for s in ["", "abc", "aéb", "日本語", "ab語"] {
            for skip in 0..5 {
                for take in [0, 1, 2, 9, u64::MAX] {
                    let want: String = s.chars().skip(skip as usize).take(take.min(99) as usize).collect();
                    assert_eq!(substring(s, skip, take), want, "{s} {skip} {take}");
                }
            }
        }
    }

    #[test]
    fn cases() {
        for (s, low, up) in [("aB1", "ab1", "AB1"), ("Süß", "süß", "SÜß"), ("ΟΔΟΣ", "οδοσ", "ΟΔΟΣ"), ("İ", "İ", "İ"), ("", "", "")] {
            assert_eq!((&*lower(s), &*upper(s)), (low, up));
        }
    }

    #[test]
    fn replacement() {
        let run = |p: &str, w: &str, s: &str| {
            let r = Replace::new(p, w).unwrap();
            r.replace(s, &mut r.slots()).into_owned()
        };
        let host = r"^https?://(?:www\.)?([^/]+)/.*$";
        assert_eq!(run(host, r"\1", "http://www.example.com/a/b"), "example.com");
        assert_eq!(run(host, r"\1", "http://example.com"), "http://example.com");
        assert_eq!(run("/", "-", "a/b/c"), "a-b/c");
        assert_eq!(run("(a)(b)", r"<\2\1\0\\>", "xaby"), r"x<baab\>y");
        assert_eq!(run("a|(b)", r"[\1]", "a"), "[]");
        assert_eq!(run("é", "", "aéb"), "ab");
        assert_eq!(run("", "x", "ab"), "xab");
        for (p, w) in [("(", ""), ("a", r"\1"), ("a", r"\x"), ("a", r"\"), ("(((a{1000}){1000}){1000})", "")] {
            let e = Replace::new(p, w).unwrap_err().to_string();
            assert!(e.contains("regular expression: ") && !e.contains('\n'), "{e}");
        }
    }
}
