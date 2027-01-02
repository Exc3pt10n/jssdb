//! What files have beside their data, as SAP and Excel write them: lines with sums, headings that come again, lines
//! that only frame a list, and values that got broken on their way.

use crate::csv::Record;
use jssdb_types::{Meaning, Value};

/// Whether a line only frames a table, such as `|-----|` or `----;----`.
pub fn is_rule(r: &Record) -> bool {
    let mut filled = r.values.iter().map(|v| v.trim()).filter(|v| !v.is_empty()).peekable();
    filled.peek().is_some()
        && filled.clone().all(|v| v.bytes().all(|b| matches!(b, b'-' | b'=' | b'+')))
        && filled.any(|v| v.contains("---") || v.contains("==="))
}

/// Whether the headings are those of a list that SAP has printed: `|BuKr|Konto |   Betrag|`.
pub fn is_list(head: &Record, separator: char) -> bool {
    let blank = |v: Option<&String>| v.is_some_and(|v| v.trim().is_empty());
    separator == '|' && head.values.len() > 2 && blank(head.values.first()) && blank(head.values.last())
}

/// Whether a line is the one with the headings once more, as on each page of a list or where files were put together.
pub fn is_head(r: &Record, head: &Record) -> bool {
    let same = |v: &str, h: &str| v.trim_start_matches('\u{feff}').trim() == h.trim();
    r.values.len() == head.values.len() && r.values.iter().zip(&head.values).all(|(v, h)| same(v, h)) && r.values.iter().filter(|v| !v.trim().is_empty()).count() > 1
}

/// The columns that the headings reach to. Behind them a line may have more separators, or fewer.
pub fn width(head: &Record) -> usize {
    head.values.iter().rposition(|h| !h.trim().is_empty()).map_or(0, |i| i + 1)
}

/// Gives a line as many values as the headings have, unless it has too few or something stands behind the last one.
pub fn fit(r: &mut Record, head: &Record) -> bool {
    let (is, want) = (r.values.len(), head.values.len());
    if is != want && (is < width(head) || r.values.iter().skip(want).any(|v| !v.trim().is_empty())) {
        return false;
    }
    r.values.resize(want, String::new());
    true
}

/// What is wrong with a text that gets a value of its own in reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Odd {
    Shortened,
    Failed,
    Garbled,
    Narrow,
    Spaces,
}

impl Odd {
    pub fn of(v: &str) -> Option<Odd> {
        let bytes = v.as_bytes();
        let (first, last) = (*bytes.first()?, *bytes.last()?);
        if first == b'#' {
            const ERRORS: [&str; 16] = [
                "#NV", "#N/A", "#WERT!", "#VALUE!", "#BEZUG!", "#REF!", "#DIV/0!", "#NAME?", "#ZAHL!", "#NUM!", "#NULL!", "#ÜBERLAUF!", "#SPILL!", "#KALK!", "#CALC!", "#FELD!",
            ];
            if ERRORS.contains(&v.trim()) {
                return Some(Odd::Failed);
            }
            if v.len() > 3 && bytes.iter().all(|b| *b == b'#') {
                return Some(Odd::Narrow);
            }
        }
        if first.is_ascii_digit() && is_shortened(v) {
            return Some(Odd::Shortened);
        }
        if !v.is_ascii() {
            // What UTF-8 looks like when it is read as Windows-1252: ä, ö, ü, Ä, Ö, Ü, ß, and the character for no character.
            let mut chars = v.chars().peekable();
            while let Some(c) = chars.next() {
                if c == '\u{fffd}' || c == 'Ã' && chars.peek().is_some_and(|n| matches!(n, '¤' | '¶' | '¼' | '„' | '–' | 'œ' | 'Ÿ' | '\u{84}' | '\u{96}' | '\u{9c}' | '\u{9f}')) {
                    return Some(Odd::Garbled);
                }
            }
        }
        let odd = |b: u8| b <= b' ' || b >= 0x80;
        ((odd(first) || odd(last)) && v.trim().len() < v.len() && !v.trim().is_empty()).then_some(Odd::Spaces)
    }

    /// A message about a column, with an example.
    pub fn says(self, heading: &str, example: &str) -> String {
        let (what, then) = match self {
            Odd::Shortened => ("hat Excel lange Nummern gekürzt", "Ihre letzten Ziffern sind verloren. Formatiere die Spalte in Excel als Text oder als Zahl ohne Nachkommastellen und speichere die Datei neu"),
            Odd::Failed => ("stehen Fehler aus Excel statt Werten", "Berichtige die Formel, sonst wird der Fehler in Berichten zu einem eigenen Wert"),
            Odd::Garbled => ("sind Umlaute zerstört", "Das ist beim Speichern der Datei passiert, nicht in JSSDB. Speichere sie neu als CSV UTF-8"),
            Odd::Narrow => ("stehen Rauten statt Werten", "In Excel war die Spalte zu schmal. Mach sie breiter und speichere die Datei neu"),
            Odd::Spaces => ("haben Texte Leerzeichen am Rand", "Sie gelten als andere Werte als ohne. Mit 'leerzeichen: weglassen' in der Tabelle gehen sie weg"),
        };
        format!("In der Spalte \"{}\" {what}, zum Beispiel {example}. {then}", heading.trim())
    }
}

/// Whether Excel has shortened a number of at least twelve digits to something like 4,00123E+12.
pub fn is_shortened(v: &str) -> bool {
    let Some((digits, power)) = v.trim().split_once("E+") else { return false };
    let all = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
    let (whole, part) = digits.split_once([',', '.']).unwrap_or((digits, "0"));
    whole.len() == 1 && all(whole) && all(part) && all(power) && power.parse::<u32>().is_ok_and(|p| (11..=30).contains(&p))
}

/// What a line calls itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Said {
    /// Nothing but `Summe` or `**`.
    Exactly,
    /// `Ergebnis Nord`.
    Strongly,
    /// `Total Nord`, but a company can have such a name, too.
    Loosely,
}

impl Said {
    pub fn of(v: &str) -> Option<Said> {
        let v = v.trim();
        // Most values are over here.
        if v.is_empty() || v.len() > 80 || !v.bytes().any(|b| matches!(b, b's' | b'S' | b'g' | b'G' | b't' | b'T' | b'*')) {
            return None;
        }
        if v.len() < 10 && v.bytes().all(|b| b == b'*') {
            return Some(Said::Exactly);
        }
        const STRONG: [&str; 9] = ["summe", "gesamtsumme", "gesamtergebnis", "ergebnis", "endsumme", "zwischensumme", "teilsumme", "teilergebnis", "subtotal"];
        const LOOSE: [&str; 5] = ["gesamt", "insgesamt", "total", "sum", "result"];
        let word = |w: &str, all: &[&str]| all.iter().any(|a| a.len() == w.len() && a.eq_ignore_ascii_case(w));
        let words = || v.split(|c: char| c.is_whitespace() || matches!(c, ':' | '(' | ')')).filter(|w| !w.is_empty());
        let strong = words().any(|w| word(w, &STRONG));
        if !strong && !words().any(|w| word(w, &LOOSE)) {
            return None;
        }
        let with = ["grand", "overall", "alle", "aller"];
        Some(if words().all(|w| word(w, &STRONG) || word(w, &LOOSE) || word(w, &with)) { Said::Exactly } else if strong { Said::Strongly } else { Said::Loosely })
    }
}

/// A number of a line in the smallest unit of its column.
pub fn units(v: &Value, meaning: Meaning) -> Option<i128> {
    match v {
        Value::Int64(v) if matches!(meaning, Meaning::Plain | Meaning::Decimal(_)) => Some((*v).into()),
        #[allow(clippy::cast_possible_truncation, reason = "checked")]
        Value::Float64(v) if v.abs() < 1e25 => Some((v * 1e6).round() as i128),
        _ => None,
    }
}

/// A line that was found, with whether it says to be a sum and nothing else, or for one that is none: whether it is the last.
pub type Judged = (Found, bool);

/// A line that has the sum of others.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub line: usize,
    /// What it calls itself, if it does.
    pub label: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Verdict {
    Data,
    /// The sum of lines above it.
    Sum,
    /// It calls itself a sum and nothing else, but is none of those above. `finish` knows more.
    Claims,
}

struct Claim {
    found: Found,
    exact: bool,
    numbers: Vec<Option<i128>>,
    /// The sums before it, and the number of lines.
    before: (Vec<i128>, usize),
}

/// More sums than this are not compared with each other.
const MOST: usize = 1000;

/// Finds lines with sums of others, while a file goes by.
pub struct Sums {
    all: Vec<i128>,
    rows: usize,
    /// How it was after each sum, and at the beginning.
    marks: Vec<(Vec<i128>, usize)>,
    claims: Vec<Claim>,
    last: usize,
}

/// A line as `Sums` sees it.
pub struct Line<'a> {
    pub line: usize,
    /// What the values that are texts say, if one of them speaks of a sum.
    pub said: Option<(Said, &'a str)>,
    pub numbers: Vec<Option<i128>>,
    /// The columns with texts and days, and how many of them are empty.
    pub traits: usize,
    pub empty: usize,
}

impl Sums {
    pub fn new(numbers: usize) -> Sums {
        Sums { all: vec![0; numbers], rows: 0, marks: vec![(vec![0; numbers], 0)], claims: Vec::new(), last: 0 }
    }

    /// Whether these are the sums of the lines from one place to another: all numbers, or any.
    fn equal(numbers: &[Option<i128>], (from, first): (&[i128], usize), (to, last): (&[i128], usize), round: bool) -> (bool, bool) {
        let rows = (last - first) as i128;
        let same = |n: i128, i: usize| {
            let sum = to[i] - from[i];
            // What is shown in the file may be rounded in each line.
            let most = if round { (rows / 2).min((sum.abs() / 10_000).max(2)).min(sum.abs() / 100) } else { 0 };
            (n - sum).abs() <= most.max(sum.abs() >> 40)
        };
        let there = || numbers.iter().enumerate().filter_map(|(i, n)| n.map(|n| (n, same(n, i))));
        let nothing = there().all(|(n, _)| n == 0);
        let all = there().next().is_some() && there().all(|(_, s)| s);
        (all, if nothing { all } else { there().any(|(n, s)| s && n != 0) })
    }

    pub fn look(&mut self, l: &Line) -> Verdict {
        self.last = l.line;
        let unnamed = l.said.is_none() && l.traits > 0 && (l.empty == l.traits || l.traits > 2 && l.empty + 1 == l.traits);
        if l.said.is_some() || unnamed {
            let is_sum = self.marks.iter().rev().filter(|m| m.1 < self.rows).any(|m| {
                let (all, any) = Sums::equal(&l.numbers, (&m.0, m.1), (&self.all, self.rows), l.said.is_some());
                let several = self.rows - m.1 > 1;
                match l.said {
                    Some((Said::Exactly, _)) => any,
                    Some((Said::Strongly, _)) => all || any && l.empty > 0,
                    Some((Said::Loosely, _)) => all && (several || l.empty > 0) || any && several && l.empty > 0,
                    // Zeros say nothing.
                    None => all && several && l.numbers.iter().flatten().any(|n| *n != 0),
                }
            });
            if is_sum {
                if self.marks.len() > MOST {
                    self.marks.remove(1);
                }
                self.marks.push((self.all.clone(), self.rows));
                return Verdict::Sum;
            }
        }
        let exact = matches!(l.said, Some((Said::Exactly, _)));
        if let Some((_, label)) = l.said.filter(|_| self.claims.len() < MOST) {
            let found = Found { line: l.line, label: Some(label.trim().into()) };
            self.claims.push(Claim { found, exact, numbers: l.numbers.clone(), before: (self.all.clone(), self.rows + usize::from(!exact)) });
        }
        if exact {
            return Verdict::Claims;
        }
        for (sum, n) in self.all.iter_mut().zip(&l.numbers) {
            *sum += n.unwrap_or(0);
        }
        self.rows += 1;
        if let Some(c) = self.claims.last_mut().filter(|c| c.found.line == l.line && l.said.is_some()) {
            c.before.0.clone_from(&self.all);
        }
        Verdict::Data
    }

    /// The lines that stand above what they sum up, which were taken for data unless they call themselves a sum and
    /// nothing else. And those that claim it, but are no sum of anything.
    pub fn finish(self) -> (Vec<Judged>, Vec<Judged>) {
        let end = (&self.all[..], self.rows);
        let (mut sums, mut others) = (Vec::new(), Vec::new());
        for (i, c) in self.claims.iter().enumerate() {
            let next = self.claims.get(i + 1).map_or(end, |n| (&n.before.0[..], n.before.1 - usize::from(!n.exact)));
            let from = (&c.before.0[..], c.before.1);
            let is = |from: (&[i128], usize), to: (&[i128], usize)| to.1 > from.1 && {
                let (all, any) = Sums::equal(&c.numbers, from, to, true);
                if c.exact { any } else { all && to.1 - from.1 > 1 }
            };
            let start = vec![0; self.all.len()];
            // The sums of the next one are in `next` already, if it was taken for data.
            let next = match self.claims.get(i + 1) {
                Some(n) if !n.exact => (next.0.iter().zip(&n.numbers).map(|(s, n)| s - n.unwrap_or(0)).collect(), next.1),
                _ => (next.0.to_vec(), next.1),
            };
            if is(from, (&next.0, next.1)) || is(from, end) || c.exact && is((&start, 0), end) {
                sums.push((c.found.clone(), c.exact));
            } else if c.exact {
                others.push((c.found.clone(), c.found.line == self.last));
            }
        }
        (sums, others)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is said about each line, with a label, other texts and a number, and about the whole.
    fn verdicts(lines: &[(&str, &str, i128)]) -> (String, Vec<usize>, Vec<usize>) {
        let (mut s, mut out) = (Sums::new(1), String::new());
        for (i, (label, other, n)) in lines.iter().enumerate() {
            let said = Said::of(label).map(|s| (s, *label));
            let empty = [label, other].iter().filter(|v| v.is_empty()).count();
            out.push(match s.look(&Line { line: i, said, numbers: vec![Some(*n)], traits: 2, empty }) {
                Verdict::Data => '.',
                Verdict::Sum => 'S',
                Verdict::Claims => '?',
            });
        }
        let (sums, others) = s.finish();
        (out, sums.iter().map(|s| s.0.line).collect(), others.iter().map(|s| s.0.line).collect())
    }

    #[test]
    fn sums_are_told_from_data() {
        let all = |lines: &[(&str, &str, i128)]| verdicts(lines);
        assert_eq!(all(&[("A", "x", 1), ("B", "x", 2), ("Summe", "", 3)]), ("..S".into(), vec![], vec![]));
        // On several levels.
        assert_eq!(all(&[("N", "x", 1), ("N", "y", 2), ("Ergebnis N", "", 3), ("S", "x", 5), ("S Ergebnis", "", 5), ("*", "", 8)]).0, "..S.SS");
        assert_eq!(all(&[("N", "x", 1), ("*", "", 1), ("S", "x", 5), ("*", "", 5), ("**", "", 6), ("T", "x", 7), ("*", "", 7), ("**", "", 7), ("***", "", 13)]).0, ".S.SS.SSS");
        // Above their lines.
        assert_eq!(all(&[("Gesamtergebnis", "", 8), ("N", "x", 3), ("S", "x", 5)]), ("?..".into(), vec![0], vec![]));
        assert_eq!(all(&[("Ergebnis N", "", 3), ("N", "x", 1), ("N", "y", 2), ("Ergebnis S", "", 9), ("S", "x", 5), ("S", "y", 4)]), ("......".into(), vec![0, 3], vec![]));
        // Without a name.
        assert_eq!(all(&[("A", "x", 1), ("B", "x", 2), ("", "", 3)]).0, "..S");
        assert_eq!(all(&[("A", "x", 1), ("", "", 1), ("", "", 5)]).0, "...");
        assert_eq!(all(&[("A", "x", 0), ("B", "x", 0), ("", "", 0)]).0, "...");
        // Somebody called Total, and a sum that is none.
        assert_eq!(all(&[("A", "x", 4), ("Total Energies", "x", 4), ("B", "x", 2)]), ("...".into(), vec![], vec![]));
        assert_eq!(all(&[("A", "x", 4), ("Total", "x", 7), ("B", "x", 2)]), (".?.".into(), vec![], vec![1]));
        assert_eq!(all(&[("A", "x", 400), ("B", "x", 200), ("Summe", "", 900)]), ("..?".into(), vec![], vec![2]));
        // Rounded in each line.
        assert_eq!(all(&[("A", "x", 333), ("B", "x", 333), ("C", "x", 333), ("Summe", "", 1000)]).0, "...S");
    }

    #[test]
    fn labels_are_words() {
        for (v, want) in [
            ("Summe", Some(Said::Exactly)), (" GESAMT: ", Some(Said::Exactly)), ("Grand Total", Some(Said::Exactly)), ("**", Some(Said::Exactly)), ("Nord Ergebnis", Some(Said::Strongly)),
            ("Total Nord", Some(Said::Loosely)), ("Gesamtschule", None), ("Nord", None), ("", None), ("* Hinweis", None),
        ] {
            assert_eq!(Said::of(v), want, "{v:?}");
        }
    }

    #[test]
    fn broken_texts_are_noticed() {
        for (v, want) in [
            ("4,00123E+12", Some(Odd::Shortened)), ("1,5E+03", None), ("#NV", Some(Odd::Failed)), ("#", None), ("#1", None), ("#####", Some(Odd::Narrow)), ("MÃ¼ller", Some(Odd::Garbled)),
            ("São Paulo", None), ("M\u{fffd}ller", Some(Odd::Garbled)), ("Nord ", Some(Odd::Spaces)), ("\u{a0}Nord", Some(Odd::Spaces)), ("Köln", None), ("Café", None), (" ", None), ("", None),
        ] {
            assert_eq!(Odd::of(v), want, "{v:?}");
        }
    }
}
