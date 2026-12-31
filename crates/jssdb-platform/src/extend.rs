//! Extends the files of a model instead of putting new ones beside them. Only lines are added, so
//! what people have written stays as it is.

use crate::model::{Kind, Project, Table};
use crate::yaml::{self, Value};

/// A text with more entries, such as `"  menge: ganzzahl"`, in the map or list `key`, or at the end if
/// the key is not there. `None` if the text is written in a way that this does not understand.
pub fn add(text: &str, key: &str, entries: &[String], map: bool) -> Option<String> {
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let head = format!("{key}:");
    let joined = |old: &str| {
        let open = if map { ('{', '}') } else { ('[', ']') };
        let old = old.trim();
        let within = old.strip_prefix(open.0)?.strip_suffix(open.1)?.trim().trim_end_matches(',');
        let all: Vec<&str> = Some(within).filter(|w| !w.is_empty()).into_iter().chain(entries.iter().map(String::as_str)).collect();
        Some(format!("{}{}{}", open.0, all.join(", "), open.1))
    };
    match lines.iter().position(|l| l.starts_with(&head)) {
        None if map => lines.extend(std::iter::once(head).chain(entries.iter().map(|e| format!("  {e}")))),
        None => {
            // Behind the key of the table, where people look for it.
            let at = lines.iter().position(|l| l.starts_with("schluessel:") && l.contains(']')).map_or(lines.len(), |i| i + 1);
            lines.insert(at, format!("{head} [{}]", entries.join(", ")));
        }
        Some(at) => {
            let rest = lines[at][head.len()..].to_string();
            let (value, comment) = rest.split_once(" #").map_or((rest.as_str(), String::new()), |(v, c)| (v.trim_end(), format!("  #{c}")));
            if value.trim().is_empty() {
                // One entry per line. They end before the next line that is not indented.
                let own = |l: &String| l.starts_with([' ', '\t']) || !map && l.starts_with('-');
                let last = (at + 1..lines.len()).take_while(|i| own(&lines[*i]) || lines[*i].trim().is_empty() || lines[*i].starts_with('#')).filter(|i| own(&lines[*i])).last()?;
                let first = lines[at + 1..].iter().find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))?;
                let indent = &first[..first.len() - first.trim_start().len()];
                let new: Vec<String> = entries.iter().map(|e| if map { format!("{indent}{e}") } else { format!("{indent}- {e}") }).collect();
                lines.splice(last + 1..last + 1, new);
            } else {
                lines[at] = format!("{head} {}{comment}", joined(value)?);
            }
        }
    }
    let new = lines.join("\n") + "\n";
    // Whatever was there must still be there.
    let entries_of = |t: &str| match yaml::parse(t.trim_start_matches('\u{feff}')).ok()?.value {
        Value::Map(all) => Some(all.into_iter().map(|(k, n)| (k, shape(&n.value))).collect::<Vec<_>>()),
        _ => None,
    };
    let (old, all) = (entries_of(text)?, entries_of(&new)?);
    let kept = |(k, v): &(String, Vec<String>)| all.iter().any(|(n, w)| n == k && if k == key { v.iter().all(|x| w.contains(x)) && w.len() > v.len() } else { v == w });
    (old.iter().all(kept) && all.iter().any(|(k, _)| k == key)).then_some(new)
}

/// What a value contains, without its lines.
fn shape(v: &Value) -> Vec<String> {
    match v {
        Value::Text(t) if t.is_empty() => Vec::new(),
        Value::Text(t) => vec![t.clone()],
        Value::List(all) => all.iter().map(|n| shape(&n.value).join(" ")).collect(),
        Value::Map(all) => all.iter().map(|(k, n)| format!("{k}: {}", shape(&n.value).join(" "))).collect(),
    }
}

/// The words, texts and signs of a query without spaces and comments: where each begins and ends, and
/// in how many brackets it stands. An opening bracket counts as within.
pub fn pieces(sql: &str) -> Vec<(std::ops::Range<usize>, i32)> {
    let (mut depth, mut at, mut out) = (0i32, 0, Vec::new());
    while let Some(c) = sql[at..].chars().next() {
        let rest = &sql[at..];
        let until = |end: &str, from: usize| rest.get(from..).and_then(|r| r.find(end)).map_or(rest.len(), |i| from + i + end.len());
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let (length, code) = match c {
            '\'' => (until("'", 1), true),
            '"' => (until("\"", 1), true),
            '-' if rest.starts_with("--") => (until("\n", 2), false),
            '/' if rest.starts_with("/*") => (until("*/", 2), false),
            c if word(c) => (rest.find(|c| !word(c)).unwrap_or(rest.len()), true),
            c => {
                depth += i32::from(c == '(') - i32::from(c == ')');
                (c.len_utf8(), !c.is_whitespace())
            }
        };
        if code {
            out.push((at..at + length, depth));
        }
        at += length;
    }
    out
}

/// A query that yields more columns of the table that it reads. `None` unless it is a single `SELECT`
/// that keeps the rows as they are.
pub fn select(sql: &str, columns: &[String]) -> Option<String> {
    let all = pieces(sql);
    let (mut selects, mut from) = (0, None);
    for (i, (at, depth)) in all.iter().enumerate() {
        let word = sql[at.clone()].to_ascii_lowercase();
        if *depth == 0 {
            match word.as_str() {
                "select" => selects += 1,
                "from" if from.is_none() && selects == 1 => from = Some(all[i - 1].0.end),
                "group" | "union" | "distinct" | "having" | "limit" | "intersect" | "except" => return None,
                _ => {}
            }
        }
        // Sums of everything have no GROUP BY.
        let called = all.get(i + 1).is_some_and(|n| &sql[n.0.clone()] == "(");
        if called && ["sum", "count", "min", "max", "avg", "over"].contains(&word.as_str()) {
            return None;
        }
    }
    let from = from.filter(|_| selects == 1)?;
    Some(format!("{},\n  {}{}", &sql[..from], columns.join(",\n  "), &sql[from..]))
}

/// The words of a query as they count, whatever its spaces and capitals are.
fn words(sql: &str) -> Vec<(String, i32)> {
    let word = |w: &str| if w.starts_with('\'') { w.to_string() } else { w.trim_matches('"').to_lowercase() };
    pieces(sql).into_iter().map(|(at, depth)| (word(&sql[at]), depth)).collect()
}

/// Everything from the first `FROM` on: which rows a query yields.
pub fn rest(sql: &str) -> Vec<String> {
    words(sql).into_iter().skip_while(|(w, d)| *d != 0 || w != "from").map(|w| w.0).filter(|w| w != ";").collect()
}

/// Whether both queries leave out rows, and not the same ones. Then they are about different things.
pub fn choose_others(a: &str, b: &str) -> bool {
    let only = |sql: &str| {
        let all = words(sql).into_iter().skip_while(|(w, d)| *d != 0 || w != "where");
        all.take_while(|(w, d)| *d != 0 || !["group", "order", "limit", "having"].contains(&w.as_str())).map(|w| w.0).filter(|w| w != ";").collect::<Vec<_>>()
    };
    let (a, b) = (only(a), only(b));
    !a.is_empty() && !b.is_empty() && a != b
}

/// Whether [`join`] made the second query from the first. Then its columns stay as they were.
pub fn joins_to(old: &str, new: &str) -> bool {
    let all = |s: &str| words(s).into_iter().map(|w| w.0).filter(|w| w != ";").collect::<Vec<_>>();
    let (old, new) = (all(old), all(new));
    let start = ["from", "("].map(String::from);
    let Some(at) = new.windows(2).position(|w| w == start) else { return false };
    let Some(end) = new[at + 2..].strip_prefix(&old[..]) else { return false };
    let [close, as_, bisher, left, join, table, as2, neu, on, a, d1, k1, eq, b, d2, k2] = end else { return false };
    let own = |c: &[String]| matches!(c, [t, dot, _] if dot == "." && (t == "bisher" || t == "neu"));
    [close, as_, bisher, left, join, as2, neu, on, a, d1, eq, b, d2] == [")", "as", "bisher", "left", "join", "as", "neu", "on", "neu", ".", "=", "bisher", "."]
        && k1 == k2 && !table.is_empty() && new[1..at].split(|w| w == ",").all(own)
}

/// How a query that is a single `SELECT` computes each column: its name, and the way written the same
/// whatever the spaces, capitals and names of tables are. A sum counts as what it adds up.
pub fn recipes(sql: &str) -> Option<Vec<(String, String)>> {
    let all = words(sql);
    let top = |w: &str| all.iter().filter(|(t, d)| *d == 0 && t == w).count();
    if top("select") != 1 || all[0].0 != "select" || top("union") + top("intersect") + top("except") > 0 {
        return None;
    }
    let end = all.iter().position(|(t, d)| *d == 0 && t == "from")?;
    let mut out = Vec::new();
    for item in all[1..end].split(|(t, d)| *d == 0 && t == ",") {
        let named = item.iter().rposition(|(t, d)| *d == 0 && t == "as").unwrap_or(item.len());
        let mut words: Vec<&str> = Vec::new();
        for (i, (w, _)) in item[..named].iter().enumerate() {
            // `b.betrag` is `betrag`, but 1.5 stays.
            let table = |w: &str| w.starts_with(|c: char| c.is_alphabetic() || c == '_');
            if item[..named].get(i + 1).is_some_and(|n| n.0 == ".") && table(w) || w == "." && i > 0 && table(&item[i - 1].0) {
                continue;
            }
            words.push(w);
        }
        if words.len() > 3 && words[..2] == ["sum", "("] && item[..named].iter().skip(1).rposition(|(_, d)| *d == 0).is_some_and(|i| i + 2 == named) && item[1..named - 1].iter().all(|(_, d)| *d > 0) {
            words = words[2..words.len() - 1].to_vec();
        }
        let name = item.last().filter(|_| named < item.len() || words.len() == 1).map_or(String::new(), |w| w.0.clone());
        out.push((name, words.join(" ").replace(" . ", ".")));
    }
    Some(out)
}

/// A query with more columns that another table has for the same `key`.
pub fn join(sql: &str, columns: &[String], key: &str, table: &str, new: &[String]) -> String {
    let own = columns.iter().map(|c| format!("  bisher.\"{c}\""));
    let more = new.iter().map(|c| format!("  neu.\"{c}\""));
    let sql = sql.trim_end().trim_end_matches(';');
    format!("SELECT\n{}\nFROM (\n{sql}\n) AS bisher\nLEFT JOIN \"{table}\" AS neu ON neu.\"{key}\" = bisher.\"{key}\"\n", own.chain(more).collect::<Vec<_>>().join(",\n"))
}

/// The tables that a query of the model fills from these `Rohdaten`, the one with their name first.
pub fn filled_by<'a>(p: &'a Project, raw: &str) -> Vec<(&'a String, &'a Table)> {
    let uses = crate::uses::Uses::of(p);
    let mut all: Vec<_> = p.tables.iter().filter(|(n, t)| t.kind != Kind::Raw && uses.tables_of(n).contains(&raw)).collect();
    all.sort_by_key(|(n, _)| Some(n.as_str()) != raw.strip_suffix("_roh"));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_added_as_the_file_is_written() {
        let more = ["x: text".to_string()];
        for (old, new) in [
            ("a: 1\nfelder:\n  # erst\n  b: text\n\nc: 2\n", "a: 1\nfelder:\n  # erst\n  b: text\n  x: text\n\nc: 2\n"),
            ("felder: {b: text}  # alle\n", "felder: {b: text, x: text}  # alle\n"),
            ("felder: {}\n", "felder: {x: text}\n"),
            ("a: 1\n", "a: 1\nfelder:\n  x: text\n"),
            ("felder:\n    b:\n      typ: text\n", "felder:\n    b:\n      typ: text\n    x: text\n"),
        ] {
            assert_eq!(add(old, "felder", &more, true).as_deref(), Some(new));
        }
        // Over two lines, and one that is there already.
        assert_eq!(add("felder: {b: text,\n  c: text}\n", "felder", &more, true), None);
        assert_eq!(add("felder: {x: zahl}\n", "felder", &more, true), None);
        let more = ["x".to_string(), "y".to_string()];
        for (old, new) in [
            ("schluessel: [a]\naus: b\n", "schluessel: [a]\nfelder: [x, y]\naus: b\n"),
            ("felder: []   # keine\n", "felder: [x, y]  # keine\n"),
            ("felder:\n- a\naus: b\n", "felder:\n- a\n- x\n- y\naus: b\n"),
        ] {
            assert_eq!(add(old, "felder", &more, false).as_deref(), Some(new));
        }
    }

    #[test]
    fn a_query_gets_more_columns() {
        let add = |sql: &str| select(sql, &["\"x\"".into()]);
        assert_eq!(add("SELECT a, -- from here\n  EXTRACT(YEAR FROM d) AS j -- c\nFROM t WHERE b = 'from'").unwrap(),
            "SELECT a, -- from here\n  EXTRACT(YEAR FROM d) AS j,\n  \"x\" -- c\nFROM t WHERE b = 'from'");
        for sql in ["SELECT a, SUM(b) FROM t GROUP BY a", "SELECT DISTINCT a FROM t", "SELECT a FROM t UNION ALL SELECT a FROM u", "SELECT MAX(a) FROM t"] {
            assert_eq!(add(sql), None, "{sql}");
        }
    }

    #[test]
    fn a_joined_query_is_known_again() {
        let old = "SELECT kunde, name FROM k_roh WHERE a = 1;\n";
        let new = join(old, &["kunde".into(), "name".into()], "kunde", "mehr", &["ort".into()]);
        assert!(joins_to(old, &new));
        assert!(!joins_to("SELECT kunde, name FROM k_roh", &new));
        assert!(!joins_to(old, &new.replace("LEFT", "INNER")) && !joins_to(old, &new.replace("neu.\"kunde\"", "neu.\"ort\"")));
        assert!(!joins_to(old, &new.replace("bisher.\"name\"", "'x'")));
    }

    #[test]
    fn recipes_do_not_depend_on_how_they_are_written() {
        let of = |s: &str| recipes(s).unwrap().into_iter().map(|r| r.1).collect::<Vec<_>>();
        assert_eq!(of("SELECT b.Betrag AS umsatz, SUM(\"betrag\") AS s, betrag*1.19 -- mit Steuer\n FROM b"), ["betrag", "betrag", "betrag * 1.19"]);
        assert_eq!(of("select sum(a) - sum(b) as x, 'As, From' as t from r"), ["sum ( a ) - sum ( b )", "'As, From'"]);
        assert_eq!(recipes("SELECT a FROM x UNION ALL SELECT a FROM y"), None);
    }
}
