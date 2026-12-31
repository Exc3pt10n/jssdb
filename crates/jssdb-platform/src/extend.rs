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

/// A query that yields more columns of the table that it reads. `None` unless it is a single `SELECT`
/// that keeps the rows as they are.
pub fn select(sql: &str, columns: &[String]) -> Option<String> {
    let (mut depth, mut at, mut end, mut from) = (0i32, 0, 0, None);
    let mut selects = 0;
    while at < sql.len() {
        let rest = &sql[at..];
        let c = rest.chars().next()?;
        let until = |end: &str, from: usize| rest.get(from..).and_then(|r| r.find(end)).map_or(rest.len(), |i| from + i + end.len());
        let (length, code) = match c {
            '\'' => (until("'", 1), true),
            '"' => (until("\"", 1), true),
            '-' if rest.starts_with("--") => (until("\n", 2), false),
            '/' if rest.starts_with("/*") => (until("*/", 2), false),
            c if c.is_alphabetic() || c == '_' => (rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len()), true),
            c => {
                depth += i32::from(c == '(') - i32::from(c == ')');
                (c.len_utf8(), !c.is_whitespace())
            }
        };
        let word = rest[..length].to_ascii_lowercase();
        if depth == 0 {
            match word.as_str() {
                "select" => selects += 1,
                "from" if from.is_none() && selects == 1 => from = Some(end),
                "group" | "union" | "distinct" | "having" | "limit" | "intersect" | "except" => return None,
                _ => {}
            }
        }
        // Sums of everything have no GROUP BY.
        if ["sum", "count", "min", "max", "avg", "over"].contains(&word.as_str()) && sql[at + length..].trim_start().starts_with('(') {
            return None;
        }
        at += length;
        if code {
            end = at;
        }
    }
    let from = from.filter(|_| selects == 1)?;
    Some(format!("{},\n  {}{}", &sql[..from], columns.join(",\n  "), &sql[from..]))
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
}
