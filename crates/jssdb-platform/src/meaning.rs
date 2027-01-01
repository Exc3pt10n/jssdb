//! Finds columns that mean the same as a `Merkmal` of the project under another name. Equal values
//! say more than names, so the files that the project knows already are read for them.

use crate::csv::value;
use crate::model::{Kind, Project, Table, Type};
use crate::source::{Found, find, lines};
use std::collections::{BTreeMap, BTreeSet, HashSet};

/// Files with more bytes than this altogether are not compared, because a proposal should not take minutes.
const MOST: u64 = 100_000_000;
/// Fewer equal values can be chance.
const ENOUGH: usize = 3;

/// A column of a new table.
pub struct Fresh<'a> {
    pub name: &'a str,
    pub ty: Type,
    pub values: HashSet<String>,
    /// The `Merkmal` that it is already. Then only one with `Stammdaten` says more, or the names in its own.
    pub is: Option<&'a str>,
}

#[derive(Debug, PartialEq)]
pub struct Match {
    /// The `Merkmal`.
    pub of: String,
    /// How many values the column has, the `Merkmal` has, and both have. None if there was nothing to compare with.
    pub values: Option<(usize, usize, usize)>,
    pub similar_names: bool,
    /// The types differ, and the values are equal without the zeros in front.
    pub other_type: bool,
    /// How long all values of the `Merkmal` are, if this one lacks the zeros in front.
    pub length: Option<usize>,
    /// Names and values both say so.
    pub certain: bool,
    /// The values are only equal if case, spaces and signs do not count.
    pub loose: bool,
}

/// Whether values of a type can tell one `Merkmal` from another.
pub fn comparable(ty: Type) -> bool {
    ty == Type::TEXT || ty == Type::INTEGER
}

/// For each column the `Merkmal` that it probably is.
pub fn matches(p: &Project, columns: &[Fresh]) -> Vec<Option<Match>> {
    if columns.is_empty() {
        return Vec::new();
    }
    let known = known(p);
    // Names are hardly equal by chance, and people write some of them in another way.
    let texts: HashSet<&str> = p.traits.values().filter(|t| t.master.is_some()).filter_map(|t| t.text.as_ref()).map(|t| t.0.as_str()).collect();
    let mut out: Vec<Option<Match>> = columns.iter().map(|c| {
        let master = |of: &str| p.traits.get(of).is_some_and(|t| t.master.is_some());
        // Under the heading of the key may stand the names.
        let key = c.is.and_then(|is| p.traits.get(is)).filter(|t| t.master.is_some());
        let fits = |of: &str| match key {
            Some(t) => t.text.as_ref().is_some_and(|n| n.0 == of),
            None => c.is.is_none_or(|is| is != of && master(of)),
        };
        let keys = key.and_then(|_| known.get(c.is?)?.as_ref()).map_or(0, |k| c.values.intersection(k).count());
        let all = known.iter().filter(|(of, _)| fits(of)).filter_map(|(of, there)| compare(c, of, p.traits.get(of)?.ty, there.as_ref(), if texts.contains(of.as_str()) { 6 } else { 9 }));
        // One that lists its things says more than one where all kinds of them stand.
        let all = all.filter(|m| c.is.is_none() || m.values.is_some_and(|v| key.is_none() || v.2 > keys));
        all.max_by_key(|m| (m.certain, m.values.map_or(0, |(a, b, both)| both * 1000 / a.min(b).max(1)), m.similar_names, master(&m.of),
            std::cmp::Reverse(m.values.map_or(0, |v| v.1))))
    }).collect();
    // Two columns for one Merkmal play different roles, such as sender and receiver.
    for i in 0..out.len() {
        let twice = out[i].as_ref().is_some_and(|m| out.iter().enumerate().any(|(j, o)| i != j && o.as_ref().is_some_and(|o| o.of == m.of)));
        if let (Some(m), true) = (&mut out[i], twice) {
            m.certain = false;
        }
    }
    out
}

/// `most`: how many of ten values must be equal.
fn compare(c: &Fresh, of: &str, ty: Type, there: Option<&HashSet<String>>, most: usize) -> Option<Match> {
    let similar_names = similar(c.name, of);
    let other_type = c.ty != ty;
    let Some(there) = there.filter(|t| !t.is_empty() && !c.values.is_empty()) else {
        return (similar_names && !other_type).then(|| Match { of: of.into(), values: None, similar_names, other_type, length: None, certain: false, loose: false });
    };
    let bare = |s: &HashSet<String>| -> HashSet<String> { s.iter().map(|v| v.trim_start_matches('0').to_string()).collect() };
    let mut both: Vec<String> = if other_type {
        bare(&c.values).intersection(&bare(there)).cloned().collect()
    } else {
        c.values.intersection(there).cloned().collect()
    };
    let least = c.values.len().min(there.len());
    let enough = |n: usize| n >= ENOUGH && n * 10 >= least * most;
    // Only names are written in several ways. `most` is lower for them.
    let mut loose = false;
    if most < 9 && !other_type && !enough(both.len()) {
        let there: HashSet<String> = there.iter().map(|v| folded(v)).collect();
        let all: Vec<String> = c.values.iter().filter(|v| there.contains(&folded(v))).cloned().collect();
        if enough(all.len()) {
            (both, loose) = (all, true);
        }
    }
    let most_equal = enough(both.len());
    // Small numbers and single letters are in many columns that have nothing to do with each other.
    let telling = both.iter().all(|v| v.parse::<i64>().map_or(v.chars().count() > 1, |n| n.abs() >= 100));
    let found = match similar_names {
        true if other_type => most_equal,
        true => most_equal || !both.is_empty() || least < ENOUGH,
        false => most_equal && telling,
    };
    let mut lengths = there.iter().map(|v| v.chars().count());
    let length = lengths.next().filter(|l| other_type && ty == Type::TEXT && lengths.all(|o| o == *l) && c.values.iter().any(|v| v.chars().count() < *l));
    found.then(|| Match {
        of: of.into(),
        values: Some((c.values.len(), there.len(), both.len())),
        similar_names,
        other_type,
        length,
        certain: similar_names && most_equal && !other_type && !loose,
        loose,
    })
}

/// The words of a name without case and signs.
fn parts_of(name: &str) -> Vec<String> {
    let plain = name.to_lowercase().replace('ä', "ae").replace('ö', "oe").replace('ü', "ue").replace('ß', "ss");
    plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

fn folded(name: &str) -> String {
    parts_of(name).concat()
}

/// Whether one word of a longer name lacks a letter within it, or has two of them swapped. Another letter in its place or at
/// the end often is another name, such as Meier and Maier or Peter and Peters.
fn slipped(a: &[String], b: &[String]) -> bool {
    let mut other = a.iter().zip(b).filter(|(a, b)| a != b);
    let (Some((a, b)), None, true) = (other.next(), other.next(), a.len() == b.len() && a.concat().chars().count() >= 8) else { return false };
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    if short.len() < 5 || short.iter().chain(long).any(|c| c.is_numeric()) || short[0] != long[0] || short.last() != long.last() {
        return false;
    }
    let at = short.iter().zip(long).take_while(|(a, b)| a == b).count();
    match long.len() - short.len() {
        0 => short[at] == long[at + 1] && short[at + 1] == long[at] && short[at + 2..] == long[at + 2..],
        1 => short[at..] == long[at + 1..],
        _ => false,
    }
}

/// Names that the `Merkmal` does not have, each with the only one that it resembles: the same but for case,
/// spaces and signs, or with more words behind it, such as a legal form, or with a slip of the pen. Numbers tell things apart.
pub fn alike(p: &Project, of: &str, names: &HashSet<String>) -> Vec<(String, String)> {
    let Some(there) = known(p).remove(of).flatten() else { return Vec::new() };
    let all: Vec<(Vec<String>, String, &String)> = there.iter().map(|n| (parts_of(n), folded(n), n)).filter(|n| !n.1.is_empty()).collect();
    let begins = |a: &[String], b: &[String]| {
        let (short, long) = if a.len() < b.len() { (a, b) } else { (b, a) };
        let more = long.strip_prefix(short).unwrap_or_default();
        short.concat().chars().count() >= 4 && !more.is_empty() && more.iter().all(|w| !w.contains(|c: char| c.is_numeric()))
    };
    let mut out: Vec<(String, String)> = names.iter().filter(|n| !there.contains(*n)).filter_map(|n| {
        let (words, whole) = (parts_of(n), folded(n));
        let same: Vec<_> = all.iter().filter(|a| a.1 == whole).collect();
        let found = if same.is_empty() { all.iter().filter(|a| begins(&words, &a.0)).collect() } else { same };
        let found = if found.is_empty() { all.iter().filter(|a| slipped(&words, &a.0)).collect() } else { found };
        match found[..] {
            [one] => Some((n.clone(), one.2.clone())),
            _ => None,
        }
    }).collect();
    out.sort();
    out
}

/// Whether nearly all of these texts are values of a `Merkmal` just as they are written.
pub fn are_values_of(p: &Project, of: &str, texts: &[&str]) -> bool {
    let all: HashSet<&str> = texts.iter().map(|t| t.trim()).collect();
    known(p).remove(of).flatten().is_some_and(|there| !all.is_empty() && all.iter().filter(|t| there.contains(**t)).count() * 10 >= all.len() * 9)
}

/// Whether names differ only in their ending and in parts such as `nr`.
pub fn similar(a: &str, b: &str) -> bool {
    let stem = |name: &str| {
        const PARTS: [&str; 9] = ["nr", "no", "nummer", "number", "num", "id", "code", "schluessel", "key"];
        let parts = name.split('_').filter(|p| !PARTS.contains(p));
        parts.map(|p| ["nummer", "nr", "schluessel"].iter().find_map(|e| p.strip_suffix(e)).unwrap_or(p)).collect::<String>()
    };
    let (a, b) = (stem(a), stem(b));
    let (short, long) = if a.len() <= b.len() { (&a, &b) } else { (&b, &a) };
    short.len() >= 3 && long.strip_prefix(short.as_str()).is_some_and(|rest| ["", "n", "en", "e", "s", "es", "er", "ns"].contains(&rest))
}

/// Words that people use for the same thing. They only lead to a question or to something to look at, never to a
/// change, because what counts as turnover differs from company to company.
const SENSES: [&[&str]; 11] = [
    &["umsatz", "umsaetze", "erloes", "erloese", "einnahme", "einnahmen", "verkaufswert", "revenue", "sales", "turnover"],
    &["kosten", "aufwand", "aufwendungen", "ausgabe", "ausgaben", "cost", "costs", "expenses"],
    &["menge", "mengen", "anzahl", "stueckzahl", "quantity", "qty"],
    &["gewinn", "ergebnis", "ueberschuss", "profit"],
    &["kunde", "kunden", "kundin", "abnehmer", "auftraggeber", "customer", "client"],
    &["lieferant", "lieferanten", "zulieferer", "supplier", "vendor"],
    &["mitarbeiter", "mitarbeiterin", "beschaeftigte", "angestellte", "employee"],
    &["artikel", "produkt", "produkte", "material", "ware", "waren", "product", "item"],
    &["filiale", "filialen", "standort", "standorte", "niederlassung", "zweigstelle", "branch", "site"],
    &["abteilung", "abteilungen", "department"],
    &["bestand", "vorrat", "lagerbestand", "stock", "inventory"],
];

/// What a name is about. German words say it at their end: `eintrittserloese` are `erloese`.
fn senses(name: &str) -> BTreeSet<usize> {
    let is = |part: &str, word: &str| part == word || word.len() >= 5 && part.ends_with(word);
    let of = |part: &str| SENSES.iter().position(|all| all.contains(&part)).or_else(|| SENSES.iter().position(|all| all.iter().any(|w| is(part, w))));
    name.split('_').filter_map(of).collect()
}

/// Whether names of the model are about the same, though in other words.
pub fn same_sense(a: &str, b: &str) -> bool {
    let of = senses(a);
    // The number of customers is neither a number nor a customer.
    !of.is_empty() && of == senses(b)
}

/// The `Merkmale` in tables that are filled from files or databases, with their values if those can be read here.
fn known(p: &Project) -> BTreeMap<String, Option<HashSet<String>>> {
    let mut out: BTreeMap<String, Option<HashSet<String>>> = BTreeMap::new();
    let mut left = MOST;
    for (raw_name, raw) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        // Fields and the Merkmale that they become.
        let mut fields: Vec<(&str, &str)> = Vec::new();
        for t in p.tables.values().filter(|t| t.kind != Kind::Raw) {
            let words = words(&t.sql.1);
            if !words.contains(raw_name) {
                continue;
            }
            for (name, _) in t.key.iter().chain(&t.attributes) {
                if p.traits.get(name).is_some_and(|t| comparable(t.ty)) {
                    let field = raw.fields.iter().find(|f| !f.from_name && becomes(&words, &f.name, name));
                    fields.extend(field.map(|f| (f.name.as_str(), name.as_str())));
                }
            }
        }
        fields.sort_unstable();
        fields.dedup();
        let values = if fields.is_empty() { None } else { read(p, raw, &fields, &mut left) };
        for (i, (_, name)) in fields.iter().enumerate() {
            let entry = out.entry(name.to_string()).or_default();
            if let Some(values) = &values {
                entry.get_or_insert_default().extend(values[i].iter().cloned());
            }
        }
    }
    out
}

/// The words and signs of a query, without quotes and comments.
fn words(sql: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in sql.lines() {
        let line = line.split("--").next().unwrap_or("");
        let mut within = false;
        for c in line.chars() {
            let part = c.is_alphanumeric() || c == '_';
            match out.last_mut().filter(|_| part && within) {
                Some(last) => last.push(c),
                None if c.is_whitespace() || c == '"' => {}
                None => out.push(c.to_string()),
            }
            within = part;
        }
    }
    out
}

/// Whether a query hands on a field as it is under a name.
fn becomes(words: &[String], field: &str, name: &str) -> bool {
    // A table may stand before it: `r.kunde`.
    let begins = |i: usize| i > 0 && (words[i - 1] == "," || words[i - 1].eq_ignore_ascii_case("select") || words[i - 1] == "." && i > 2 && words[i - 3] != ".");
    let ends = |i: usize| words.get(i).is_some_and(|w| w == "," || w.eq_ignore_ascii_case("from"));
    words.iter().enumerate().any(|(i, w)| {
        let renamed = words.get(i + 1).is_some_and(|w| w.eq_ignore_ascii_case("as")) && words.get(i + 2).is_some_and(|w| w == name) && ends(i + 3);
        w == field && begins(i) && (renamed || field == name && ends(i + 1))
    })
}

/// The values of some fields in the files of a table, or None if not all of them could be read.
fn read(p: &Project, t: &Table, fields: &[(&str, &str)], left: &mut u64) -> Option<Vec<HashSet<String>>> {
    if t.origin.is_some() {
        return None;
    }
    let files = find(&p.root, &t.file).ok().filter(|f| !f.is_empty())?;
    let size = |f: &Found| std::fs::metadata(p.root.join(&f.name)).map_or(u64::MAX, |m| m.len());
    *left = left.checked_sub(files.iter().map(size).fold(0, u64::saturating_add))?;
    let mut out = vec![HashSet::new(); fields.len()];
    for f in files {
        let bytes = std::fs::read(p.root.join(&f.name)).ok()?;
        let (records, format) = lines(&f.name, &bytes, &t.part, &t.format).ok()?;
        let head = &records.first()?.values;
        for (i, (field, _)) in fields.iter().enumerate() {
            let field = t.fields.iter().find(|f| f.name == *field)?;
            let at = head.iter().position(|h| h.trim() == field.heading.trim())?;
            let values = records[1..].iter().filter_map(|r| r.values.get(at)).filter(|v| !v.trim().is_empty());
            out[i].extend(values.filter_map(|v| value(v, field.ty, &format)).map(|v| v.to_string()));
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_words_mean_the_same() {
        for (a, b, want) in [
            ("umsatz", "erloes", true), ("einnahmen", "erloes", true), ("umsatz_netto", "kurserloese", true), ("umsatz", "kosten", false),
            ("menge", "anzahl_kunden", false), ("kunde", "anzahl_kunden", false), ("region", "gebaeude", false), ("ware", "software", false),
        ] {
            assert_eq!(same_sense(a, b), want, "{a} {b}");
        }
    }

    #[test]
    fn names_are_similar() {
        for (a, b, want) in [("kunde", "kunden_nr", true), ("kundennummer", "kunde", true), ("artikel", "artikel_nr", true), ("customer_id", "customer", true),
            ("kunde", "kundengruppe", false), ("kunde", "kundenname", false), ("nr", "id", false), ("auftrag", "auftraggeber", false)] {
            assert_eq!(similar(a, b), want, "{a} {b}");
        }
    }

    #[test]
    fn fields_are_followed_through_a_query() {
        let w = words("SELECT\n  \"kunden_nr\" AS \"kunde\", -- old AS new,\n  r.ort, UPPER(x) AS land, a + b AS summe\nFROM \"kunden_roh\" r");
        assert!(w.contains(&"kunden_roh".to_string()));
        for (field, name, want) in [("kunden_nr", "kunde", true), ("ort", "ort", true), ("x", "land", false), ("b", "summe", false), ("old", "new", false)] {
            assert_eq!(becomes(&w, field, name), want, "{field}");
        }
    }

    #[test]
    fn values_decide() {
        let set = |v: &[&str]| v.iter().map(|v| v.to_string()).collect::<HashSet<_>>();
        let check = |name, ty, here: &[&str], ty_there, there: &[&str]| {
            compare(&Fresh { name, ty, values: set(here), is: None }, "kunde", ty_there, Some(&set(there)), 9).map(|m| m.certain)
        };
        let k = ["K1", "K2", "K3", "K4"];
        assert_eq!(check("kunden_nr", Type::TEXT, &k, Type::TEXT, &k[1..]), Some(true));
        assert_eq!(check("kunden_nr", Type::TEXT, &k, Type::TEXT, &["K1", "K2", "X", "Y"]), Some(false));
        assert_eq!(check("kunden_nr", Type::TEXT, &k, Type::TEXT, &["A", "B", "C"]), None);
        assert_eq!(check("debitor", Type::TEXT, &k, Type::TEXT, &k), Some(false));
        assert_eq!(check("debitor", Type::TEXT, &["A", "B", "C"], Type::TEXT, &["A", "B", "C"]), None);
        assert_eq!(check("zeile", Type::INTEGER, &["1", "2", "3"], Type::INTEGER, &["1", "2", "3"]), None);
        assert_eq!(check("debitor", Type::INTEGER, &["101", "102", "103"], Type::TEXT, &["00101", "00102", "00103"]), Some(false));
    }

    #[test]
    fn slips_of_the_pen_are_told_from_other_names() {
        let is = |a: &str, b: &str| slipped(&parts_of(a), &parts_of(b)) && slipped(&parts_of(b), &parts_of(a));
        for (a, b) in [("Bäckerei Hansn", "Bäckerei Hansen"), ("Bäckerei Hansen", "Bäckreei Hansen"), ("Nordfisch Kontor", "Nordfich Kontor")] {
            assert!(is(a, b), "{a} {b}");
        }
        let other = [("Praxis Meier", "Praxis Maier"), ("Praxis Peter", "Praxis Peters"), ("Bäckerei Hansen", "Bäckerei Jansen"), ("Hansn", "Hansen"),
            ("Filiale Nord", "Filiale Nordost"), ("Lager A12345", "Lager A1245"), ("Bäckerei Hansen", "Bäckerei Hansen"), ("Bäckreei Hansn", "Bäckerei Hansen")];
        for (a, b) in other {
            assert!(!is(a, b), "{a} {b}");
        }
    }
}
