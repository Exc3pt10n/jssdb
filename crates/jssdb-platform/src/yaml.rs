//! The part of YAML that models need: maps, lists and text, each with its line. Every scalar is
//! text, so `nein` or `1.10` mean what is written there. Anchors, aliases and tags are refused.

use saphyr_parser::{Event, Parser};

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub line: usize,
    pub value: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    List(Vec<Node>),
    /// In the order of the file, without repeated keys.
    Map(Vec<(String, Node)>),
}

/// Line and message.
pub type Failure = (usize, String);

const MAX_DEPTH: usize = 16;

enum Open {
    List(usize, Vec<Node>),
    /// With the key that waits for its value.
    Map(usize, Vec<(String, Node)>, Option<String>),
}

pub fn parse(text: &str) -> Result<Node, Failure> {
    let mut open: Vec<Open> = Vec::new();
    let mut root = None;
    for event in Parser::new_from_str(text) {
        let (event, span) = event.map_err(|e| (e.marker().line(), format!("kein gültiges YAML: {}", e.info())))?;
        let line = span.start.line();
        let fail = |m: &str| Err((line, m.to_string()));
        let done = match event {
            Event::Alias(_) => return fail("Verweise mit * werden nicht unterstützt"),
            Event::Scalar(_, _, anchor, _) | Event::SequenceStart(anchor, _) | Event::MappingStart(anchor, _)
                if anchor != 0 =>
            {
                return fail("Anker mit & werden nicht unterstützt");
            }
            Event::Scalar(.., Some(_)) | Event::SequenceStart(_, Some(_)) | Event::MappingStart(_, Some(_)) => {
                return fail("Typangaben mit ! werden nicht unterstützt");
            }
            Event::Scalar(text, ..) => Node { line, value: Value::Text(text.into_owned()) },
            Event::SequenceStart(..) | Event::MappingStart(..) => {
                if open.len() == MAX_DEPTH {
                    return fail("zu tief verschachtelt");
                }
                open.push(match event {
                    Event::SequenceStart(..) => Open::List(line, Vec::new()),
                    _ => Open::Map(line, Vec::new(), None),
                });
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => match open.pop() {
                Some(Open::List(line, items)) => Node { line, value: Value::List(items) },
                Some(Open::Map(line, entries, _)) => Node { line, value: Value::Map(entries) },
                None => return fail("unerwartetes Ende"),
            },
            Event::DocumentStart(_) if root.is_some() => return fail("eine Datei enthält nur ein Dokument"),
            _ => continue,
        };
        match open.last_mut() {
            None => root = Some(done),
            Some(Open::List(_, items)) => items.push(done),
            Some(Open::Map(_, entries, key)) => match (key.take(), done.value) {
                (Some(k), value) => entries.push((k, Node { line: done.line, value })),
                (None, Value::Text(k)) => {
                    if entries.iter().any(|(e, _)| *e == k) {
                        return Err((line, format!("'{k}' steht doppelt da")));
                    }
                    *key = Some(k);
                }
                (None, _) => return fail("ein Schlüssel muss Text sein"),
            },
        }
    }
    root.ok_or((1, "die Datei ist leer".into()))
}

/// Text as a double-quoted scalar.
pub fn quote(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\U{:08X}", c as u32)),
            c => out.push(c),
        }
    }
    out + "\""
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalars_stay_text_and_lines_are_kept() {
        let n = parse("a: nein\nb: [1.10, x]\nc:\n  d: {e: \"f: g\"}\n").unwrap();
        let Value::Map(m) = n.value else { panic!() };
        assert_eq!(m[0].1, Node { line: 1, value: Value::Text("nein".into()) });
        let Value::List(l) = &m[1].1.value else { panic!() };
        assert_eq!(l[0].value, Value::Text("1.10".into()));
        let Value::Map(c) = &m[2].1.value else { panic!() };
        assert_eq!(c[0].1.line, 4);
    }

    #[test]
    fn what_models_do_not_need_is_refused() {
        for (text, line, word) in [
            ("a: 1\na: 2", 2, "doppelt"),
            ("a: &x 1\nb: *x", 1, "Anker"),
            ("a: !!int 1", 1, "Typangaben"),
            ("a: 1\n---\nb: 1", 2, "nur ein Dokument"),
            ("", 1, "leer"),
            ("a: [1", 1, "kein gültiges YAML"),
        ] {
            let (at, m) = parse(text).unwrap_err();
            assert!(m.contains(word), "{text:?}: {m}");
            assert!(at >= line, "{text:?}: {at}");
        }
        assert!(parse(&"[".repeat(1000)).is_err());
    }

    #[test]
    fn quoted_text_is_read_back() {
        for t in ["", "a\"b\\c", "Umsatz: €", "x\ty\nz\r", "\u{7}", "# kein Kommentar"] {
            let Value::Map(m) = parse(&format!("k: {}", quote(t))).unwrap().value else { panic!() };
            assert_eq!(m[0].1.value, Value::Text(t.into()));
        }
    }
}
