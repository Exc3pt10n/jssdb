use crate::{Res, syntax, unsupported};

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// An unquoted word: keyword or identifier.
    Word(String),
    Quoted(String),
    Number(String),
    Str(String),
    /// `$1` is 0.
    Param(usize),
    Sym(&'static str),
    End,
}

#[derive(Clone, Debug)]
pub struct Token {
    pub tok: Tok,
    pub pos: usize,
    pub end: usize,
}

/// As many as the PostgreSQL protocol can carry.
const MAX_PARAMS: usize = 65_535;

/// Longest first.
const SYMBOLS: [&str; 19] =
    ["||", "::", "<=", ">=", "<>", "!=", "(", ")", ",", ".", ";", "*", "+", "-", "/", "=", "<", ">", "%"];
/// Checked before `SYMBOLS`, so that `a // b` or `a == b` is not misread.
const UNSUPPORTED: [&str; 11] =
    ["//", "->", "<<", ">>", "==", "^", "|", "&", "~", "[", "?"];

pub fn lex(sql: &str) -> Res<Vec<Token>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(c) = sql[pos..].chars().next() {
        let rest = &sql[pos..];
        let start = pos;
        let word_end = |s: &str| {
            s.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(s.len())
        };
        let tok = if c.is_whitespace() {
            pos += c.len_utf8();
            continue;
        } else if rest.starts_with("--") {
            pos += rest.find('\n').unwrap_or(rest.len());
            continue;
        } else if let Some(body) = rest.strip_prefix("/*") {
            let Some(n) = body.find("*/") else { return syntax(pos, "unterminated comment") };
            if body[..n].contains("/*") {
                return unsupported(pos, "nested comments");
            }
            pos += n + 4;
            continue;
        } else if c == '\'' || c == '"' {
            let (s, len) = quoted(rest, c, pos)?;
            pos += len;
            match c {
                '"' if s.is_empty() => return syntax(start, "empty identifier"),
                // Such names are for internal use.
                '"' if s.contains('\0') => return syntax(start, "a name with the character 0"),
                '"' => Tok::Quoted(s),
                _ => Tok::Str(s),
            }
        } else if c.is_ascii_digit()
            || c == '.' && rest[1..].starts_with(|c: char| c.is_ascii_digit())
        {
            pos += number_len(rest.as_bytes());
            if word_end(&sql[pos..]) > 0 {
                return syntax(start, "malformed number");
            }
            Tok::Number(sql[start..pos].to_string())
        } else if c == '$' && rest[1..].starts_with(|c: char| c.is_ascii_digit()) {
            let end = 1 + word_end(&rest[1..]);
            pos += end;
            match rest[1..end].parse::<usize>() {
                Ok(n @ 1..=MAX_PARAMS) => Tok::Param(n - 1),
                _ => return syntax(start, format!("parameters are $1 to ${MAX_PARAMS}")),
            }
        } else if c.is_alphabetic() || c == '_' {
            pos += word_end(rest);
            Tok::Word(sql[start..pos].to_string())
        } else if let Some(s) = UNSUPPORTED.iter().find(|s| rest.starts_with(**s) && !rest.starts_with("||")) {
            return unsupported(pos, format!("operator '{s}'"));
        } else if let Some(s) = SYMBOLS.iter().find(|s| rest.starts_with(**s)) {
            pos += s.len();
            Tok::Sym(s)
        } else {
            return syntax(pos, format!("unexpected character {c:?}"));
        };
        out.push(Token { tok, pos: start, end: pos });
    }
    out.push(Token { tok: Tok::End, pos: sql.len(), end: sql.len() });
    Ok(out)
}

/// Contents of a quoted token, where a doubled quote stands for one, and its length.
fn quoted(rest: &str, q: char, pos: usize) -> Res<(String, usize)> {
    let mut s = String::new();
    let mut at = 1;
    loop {
        let Some(n) = rest[at..].find(q) else {
            let what = if q == '"' { "identifier" } else { "string" };
            return syntax(pos, format!("unterminated quoted {what}"));
        };
        s.push_str(&rest[at..at + n]);
        at += n + 1;
        if !rest[at..].starts_with(q) {
            return Ok((s, at));
        }
        s.push(q);
        at += 1;
    }
}

fn number_len(b: &[u8]) -> usize {
    let digits = |mut i: usize| {
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        i
    };
    let mut i = digits(0);
    if b.get(i) == Some(&b'.') {
        i = digits(i + 1);
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let from = i + 1 + usize::from(matches!(b.get(i + 1), Some(b'+' | b'-')));
        let end = digits(from);
        if end > from {
            i = end;
        }
    }
    i
}
