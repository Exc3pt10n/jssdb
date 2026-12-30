//! Regular expressions for `~`, as far as tools use them on names. Every pattern takes time in proportion to its length
//! times that of the text, whatever it is.

use crate::postgres::wire::{Problem, Res};

/// Of parts after repetitions such as `{3}` are written out.
const MAX_SIZE: usize = 2000;
const MAX_DEPTH: usize = 50;

enum Part {
    One(Set),
    Start,
    End,
    /// Go on at both.
    Split(usize, usize),
    Jump(usize),
    Match,
}

struct Set {
    not: bool,
    ranges: Vec<(char, char)>,
}

impl Set {
    fn has(&self, c: char) -> bool {
        self.ranges.iter().any(|(a, b)| (*a..=*b).contains(&c)) != self.not
    }
}

pub struct Regex {
    parts: Vec<Part>,
    fold: bool,
}

/// What a pattern consists of.
enum Node {
    One(Vec<(char, char)>, bool),
    Start,
    End,
    All(Vec<Node>),
    Any(Vec<Node>),
    Repeat(Box<Node>, usize, Option<usize>),
}

struct Reader<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    depth: usize,
}

fn bad(what: &str) -> Problem {
    Problem::new("2201B", format!("invalid regular expression: {what}"))
}

fn class(c: char) -> Option<(Vec<(char, char)>, bool)> {
    let ranges = match c.to_ascii_lowercase() {
        'd' => vec![('0', '9')],
        'w' => vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
        's' => vec![(' ', ' '), ('\t', '\r')],
        _ => return None,
    };
    Some((ranges, c.is_ascii_uppercase()))
}

impl Reader<'_> {
    fn any(&mut self) -> Res<Node> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(bad("nested too deeply"));
        }
        let mut all = vec![vec![]];
        while let Some(c) = self.chars.peek().copied() {
            if c == ')' {
                break;
            }
            self.chars.next();
            if c == '|' {
                all.push(vec![]);
                continue;
            }
            let node = match c {
                '^' => Node::Start,
                '$' => Node::End,
                '.' => Node::One(vec![], true),
                '(' => {
                    if self.chars.peek() == Some(&'?') {
                        self.chars.next();
                        if self.chars.next() != Some(':') {
                            return Err(bad("of the forms (?...) only (?:...) is supported"));
                        }
                    }
                    let inner = self.any()?;
                    if self.chars.next() != Some(')') {
                        return Err(bad("a bracket is not closed"));
                    }
                    inner
                }
                '[' => self.set()?,
                '*' | '+' | '?' => return Err(bad("nothing to repeat")),
                '\\' => {
                    let c = self.chars.next().ok_or_else(|| bad("it ends with \\"))?;
                    match class(c) {
                        Some((ranges, not)) => Node::One(ranges, not),
                        None if c.is_alphanumeric() => return Err(bad(&format!("\\{c} is not supported"))),
                        None => Node::One(vec![(c, c)], false),
                    }
                }
                c => Node::One(vec![(c, c)], false),
            };
            let node = self.repeated(node)?;
            all.last_mut().expect("never empty").push(node);
        }
        self.depth -= 1;
        Ok(Node::Any(all.into_iter().map(Node::All).collect()))
    }

    fn repeated(&mut self, node: Node) -> Res<Node> {
        let (min, max) = match self.chars.peek() {
            Some('*') => (0, None),
            Some('+') => (1, None),
            Some('?') => (0, Some(1)),
            Some('{') => {
                let inner: String = self.chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                let (min, max) = inner.split_once(',').map_or((inner.as_str(), Some(inner.as_str())), |(a, b)| (a, Some(b).filter(|b| !b.is_empty())));
                let number = |s: &str| s.parse::<usize>().ok().filter(|n| *n <= 255).ok_or_else(|| bad("a wrong number of repetitions"));
                let (min, max) = (number(min)?, max.map(number).transpose()?);
                if max.is_some_and(|m| m < min) {
                    return Err(bad("a wrong number of repetitions"));
                }
                return Ok(Node::Repeat(Box::new(node), min, max));
            }
            _ => return Ok(node),
        };
        self.chars.next();
        // Whether as much or as little as possible is taken makes no difference to whether there is a match.
        self.chars.next_if_eq(&'?');
        Ok(Node::Repeat(Box::new(node), min, max))
    }

    fn set(&mut self) -> Res<Node> {
        let not = self.chars.next_if_eq(&'^').is_some();
        let mut ranges = vec![];
        let mut first = true;
        loop {
            let c = self.chars.next().ok_or_else(|| bad("a [ is not closed"))?;
            if c == ']' && !std::mem::take(&mut first) {
                return Ok(Node::One(ranges, not));
            }
            first = false;
            let c = match c {
                '[' if matches!(self.chars.peek(), Some(':' | '.' | '=')) => return Err(bad("[: :] is not supported")),
                '\\' => {
                    let c = self.chars.next().ok_or_else(|| bad("it ends with \\"))?;
                    if let Some((more, not)) = class(c) {
                        if not {
                            return Err(bad("a negated class inside of [ ]"));
                        }
                        ranges.extend(more);
                        continue;
                    }
                    c
                }
                c => c,
            };
            let mut ahead = self.chars.clone();
            if ahead.next() == Some('-') && ahead.next().is_some_and(|c| c != ']') {
                self.chars.next();
                let to = self.chars.next().filter(|to| *to >= c).ok_or_else(|| bad("a range from high to low"))?;
                ranges.push((c, to));
            } else {
                ranges.push((c, c));
            }
        }
    }
}

impl Regex {
    pub fn new(pattern: &str, fold: bool) -> Res<Regex> {
        let folded;
        let pattern = if fold {
            // Classes such as \W must stay as they are.
            let mut escaped = false;
            folded = pattern.chars().map(|c| {
                let keep = escaped;
                escaped = c == '\\' && !keep;
                if keep { c } else { c.to_ascii_lowercase() }
            }).collect::<String>();
            &folded
        } else {
            pattern
        };
        let mut r = Reader { chars: pattern.chars().peekable(), depth: 0 };
        let node = r.any()?;
        if r.chars.next().is_some() {
            return Err(bad("a ) too many"));
        }
        let mut regex = Regex { parts: vec![], fold };
        regex.add(&node)?;
        regex.parts.push(Part::Match);
        Ok(regex)
    }

    fn add(&mut self, node: &Node) -> Res<()> {
        if self.parts.len() > MAX_SIZE {
            return Err(bad("too long"));
        }
        match node {
            Node::One(ranges, not) => self.parts.push(Part::One(Set { not: *not, ranges: ranges.clone() })),
            Node::Start => self.parts.push(Part::Start),
            Node::End => self.parts.push(Part::End),
            Node::All(nodes) => nodes.iter().try_for_each(|n| self.add(n))?,
            Node::Any(nodes) => {
                let mut jumps = vec![];
                for (i, n) in nodes.iter().enumerate() {
                    let split = self.parts.len();
                    if i + 1 < nodes.len() {
                        self.parts.push(Part::Match);
                    }
                    self.add(n)?;
                    if i + 1 < nodes.len() {
                        jumps.push(self.parts.len());
                        self.parts.push(Part::Match);
                        self.parts[split] = Part::Split(split + 1, self.parts.len());
                    }
                }
                let end = self.parts.len();
                jumps.into_iter().for_each(|j| self.parts[j] = Part::Jump(end));
            }
            Node::Repeat(node, min, max) => {
                (0..*min).try_for_each(|_| self.add(node))?;
                let start = self.parts.len();
                match max {
                    None => {
                        self.parts.push(Part::Match);
                        self.add(node)?;
                        self.parts.push(Part::Jump(start));
                        self.parts[start] = Part::Split(start + 1, self.parts.len());
                    }
                    Some(max) => {
                        let mut splits = vec![];
                        for _ in *min..*max {
                            splits.push(self.parts.len());
                            self.parts.push(Part::Match);
                            self.add(node)?;
                        }
                        let end = self.parts.len();
                        splits.into_iter().for_each(|s| self.parts[s] = Part::Split(s + 1, end));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether any part of the text matches.
    pub fn matches(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().map(|c| if self.fold { c.to_ascii_lowercase() } else { c }).collect();
        let (mut now, mut next) = (vec![], vec![]);
        // In which step a part was last reached.
        let mut seen = vec![usize::MAX; self.parts.len()];
        let mut todo = vec![];
        for at in 0..=chars.len() {
            todo.push(0);
            todo.append(&mut now);
            while let Some(i) = todo.pop() {
                if std::mem::replace(&mut seen[i], at) == at {
                    continue;
                }
                match &self.parts[i] {
                    Part::Match => return true,
                    Part::Split(a, b) => todo.extend([*a, *b]),
                    Part::Jump(a) => todo.push(*a),
                    Part::Start if at == 0 => todo.push(i + 1),
                    Part::End if at == chars.len() => todo.push(i + 1),
                    Part::One(set) if at < chars.len() && set.has(chars[at]) => next.push(i + 1),
                    _ => {}
                }
            }
            std::mem::swap(&mut now, &mut next);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::Regex;

    #[test]
    fn patterns_of_tools() {
        for (pattern, yes, no) in [
            ("^(t)$", &["t"][..], &["tt", "", "T"][..]),
            ("^(t.*)$", &["t", "tab"], &["at"]),
            ("^pg_", &["pg_class"], &["xpg_", "pg"]),
            ("a|b|", &["", "x"], &[]),
            ("^(a|bc)+$", &["a", "abcbc"], &["b", ""]),
            ("^[a-c_\\-]+[^x]$", &["ab-_y", "aé"], &["x", "abx"]),
            ("^a{2,3}$", &["aa", "aaa"], &["a", "aaaa"]),
            ("^a{2}b?$", &["aa", "aab"], &["aabb"]),
            ("^(a{2,}|\\d+)$", &["aaaa", "42"], &["a", "4a"]),
            ("x.z", &["axyzb"], &["xz"]),
            ("^[]a]$", &["]", "a"], &["b"]),
            ("^(a*)*$", &["", "aaaa"], &["b"]),
            ("\\.", &["a.b"], &["ab"]),
            ("^(?:ab)*?$", &["", "abab"], &["aba"]),
        ] {
            let r = Regex::new(pattern, false).unwrap_or_else(|p| panic!("{pattern}: {}", p.message));
            yes.iter().for_each(|t| assert!(r.matches(t), "{pattern} {t}"));
            no.iter().for_each(|t| assert!(!r.matches(t), "{pattern} {t}"));
        }
        assert!(Regex::new("^PG_\\W$", true).unwrap().matches("pg_-"));
        for p in ["(", ")", "[a", "*", "a{2,1}", "a{999}", "\\", "(?=a)", "(((a{200}){200}){200})", &"(".repeat(1000), "[b-a]"] {
            assert!(Regex::new(p, false).is_err(), "{p}");
        }
    }

    #[test]
    fn no_pattern_takes_long() {
        let r = Regex::new("^(a*)*(a*)*(a|a|a)*b$", false).unwrap();
        assert!(!r.matches(&"a".repeat(20_000)));
    }
}
