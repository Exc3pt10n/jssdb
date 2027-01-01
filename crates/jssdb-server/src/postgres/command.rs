//! Tells apart the statements of a message, and understands those that concern the connection and not the tables.

use super::wire::{Problem, Res, fail};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Empty,
    /// For the SQL frontend.
    Query,
    /// A query of PostgreSQL's system tables.
    System,
    /// For the SQL frontend, but it changes tables.
    Write,
    /// What it says about READ ONLY or READ WRITE.
    Begin { read_only: Option<bool> },
    Commit,
    Rollback,
    Savepoint(String),
    RollbackTo(String),
    Release(String),
    Set { name: String, value: String, local: bool },
    /// `None` resets everything.
    Reset(Option<String>),
    Show(String),
    /// `None` forgets all of them.
    Deallocate(Option<String>),
    DiscardAll,
    /// Has nothing to do here. The text confirms it.
    Nothing(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// In lower case.
    Word(String),
    Quoted(String),
    Sym(char),
}

/// The token at the start of `s` and its length. White space and comments count as `None`.
fn token(s: &str) -> (Option<Token>, usize) {
    let c = s.chars().next().unwrap_or(' ');
    if s.starts_with("--") {
        return (None, s.find('\n').unwrap_or(s.len()));
    }
    if let Some(body) = s.strip_prefix("/*") {
        return (None, body.find("*/").map_or(s.len(), |n| n + 4));
    }
    if c.is_whitespace() {
        return (None, c.len_utf8());
    }
    if c == '\'' || c == '"' {
        let mut at = 1;
        loop {
            let Some(n) = s[at..].find(c) else { return (Some(Token::Quoted(s[1..].into())), s.len()) };
            at += n + 1;
            if !s[at..].starts_with(c) {
                let twice: String = [c, c].iter().collect();
                return (Some(Token::Quoted(s[1..at - 1].replace(&twice, &c.to_string()))), at);
            }
            at += 1;
        }
    }
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '-' | '+');
    match s.find(|c| !word(c)).unwrap_or(s.len()) {
        0 => (Some(Token::Sym(c)), c.len_utf8()),
        n => {
            // A comment may follow a word directly.
            let n = s[..n].find("--").unwrap_or(n);
            (Some(Token::Word(s[..n].to_lowercase())), n)
        }
    }
}

/// The statements between the semicolons, without those that are empty.
///
/// The SQL frontend reads quotes and comments in the same way. Where PostgreSQL reads them differently, as in
/// `E'\''` or `$$`, the frontend refuses the statement, and then none of those behind it is executed.
pub fn split(sql: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut at, mut any) = (0, 0, false);
    while at < sql.len() {
        let (t, n) = token(&sql[at..]);
        if t == Some(Token::Sym(';')) {
            if any {
                out.push(start..at);
            }
            (start, any) = (at + n, false);
        } else {
            any |= t.is_some();
        }
        at += n;
    }
    if any {
        out.push(start..sql.len());
    }
    out
}

/// What a single statement is.
pub fn classify(sql: &str) -> Res<Command> {
    let mut tokens = Vec::new();
    let mut at = 0;
    // Enough for every statement that is understood here.
    while at < sql.len() && tokens.len() < 32 {
        let (t, n) = token(&sql[at..]);
        tokens.extend(t);
        at += n;
    }
    while tokens.last() == Some(&Token::Sym(';')) {
        tokens.pop();
    }
    let words: Vec<&str> = tokens.iter().map(|t| if let Token::Word(w) = t { w.as_str() } else { "" }).collect();
    Ok(match words[..] {
        [] => Command::Empty,
        ["insert" | "update" | "delete" | "merge" | "create" | "drop" | "alter" | "copy", ..] => Command::Write,
        ["begin", ref rest @ ..] | ["start", "transaction", ref rest @ ..] => {
            let rest = if let ["work" | "transaction", rest @ ..] = rest { rest } else { rest };
            Command::Begin { read_only: modes(rest)? }
        }
        ["commit" | "end"] | ["commit" | "end", "work" | "transaction"] => Command::Commit,
        ["rollback" | "abort"] | ["rollback" | "abort", "work" | "transaction"] => Command::Rollback,
        ["savepoint", _] => Command::Savepoint(name(tokens.last())?),
        ["release", _] | ["release", "savepoint", _] => Command::Release(name(tokens.last())?),
        ["rollback" | "abort", "to", _]
        | ["rollback" | "abort", "to", "savepoint", _]
        | ["rollback" | "abort", "work" | "transaction", "to", _]
        | ["rollback" | "abort", "work" | "transaction", "to", "savepoint", _] => Command::RollbackTo(name(tokens.last())?),
        ["savepoint" | "release", ..] => return fail("42601", "expected the name of a savepoint"),
        ["rollback", ..] => return Err(Problem::unsupported("this form of ending a transaction")),
        ["commit" | "end" | "abort", ..] => return Err(Problem::unsupported("this form of ending a transaction")),
        ["set", ..] => return set(&tokens[1..]),
        ["reset", "all"] => Command::Reset(None),
        ["reset", name] if !name.is_empty() => Command::Reset(Some(name.into())),
        ["show", "transaction", "isolation", "level"] => Command::Show("transaction_isolation".into()),
        ["show", "time", "zone"] => Command::Show("timezone".into()),
        ["show", name] if !name.is_empty() => Command::Show(name.into()),
        ["deallocate", ref rest @ ..] => {
            let skip = usize::from(rest.len() > 1 && rest[0] == "prepare");
            match &tokens[1 + skip..] {
                [Token::Word(w)] if w == "all" => Command::Deallocate(None),
                [Token::Word(w) | Token::Quoted(w)] => Command::Deallocate(Some(w.clone())),
                _ => return fail("42601", "expected DEALLOCATE and a name"),
            }
        }
        ["discard", "all"] => Command::DiscardAll,
        // There are no cursors and no notifications.
        ["close", "all"] => Command::Nothing("CLOSE CURSOR ALL"),
        ["unlisten", ..] => Command::Nothing("UNLISTEN"),
        _ => Command::Query,
    })
}

fn name(t: Option<&Token>) -> Res<String> {
    match t {
        Some(Token::Word(w) | Token::Quoted(w)) => Ok(w.clone()),
        _ => fail("42601", "expected a name"),
    }
}

/// `ISOLATION LEVEL ...`, `READ ONLY` and the like. Returns whether it is to be read only, if that is said.
fn modes(mut words: &[&str]) -> Res<Option<bool>> {
    let mut read_only = None;
    loop {
        words = match words {
            [] => return Ok(read_only),
            ["read", w @ ("only" | "write"), rest @ ..] => {
                read_only = Some(*w == "only");
                rest
            }
            ["", rest @ ..] | ["not", "deferrable", rest @ ..] | ["deferrable", rest @ ..] => rest,
            // All of them get the last one.
            ["isolation", "level", "read", "committed" | "uncommitted", rest @ ..] | ["isolation", "level", "repeatable", "read", rest @ ..] => rest,
            ["isolation", "level", ..] => return Err(Problem::unsupported("isolation levels above REPEATABLE READ")),
            _ => return fail("42601", "unknown transaction mode"),
        }
    }
}

/// What follows `SET`.
fn set(tokens: &[Token]) -> Res<Command> {
    let word = |i: usize| if let Some(Token::Word(w)) = tokens.get(i) { w.as_str() } else { "" };
    let (local, tokens) = match word(0) {
        "local" => (true, &tokens[1..]),
        "session" if word(1) == "characteristics" => {
            let words: Vec<&str> = tokens.iter().map(|t| if let Token::Word(w) = t { w.as_str() } else { "" }).collect();
            let ["session", "characteristics", "as", "transaction", rest @ ..] = &words[..] else {
                return fail("42601", "expected SET SESSION CHARACTERISTICS AS TRANSACTION");
            };
            let read_only = modes(rest)?;
            let name = "default_transaction_read_only".into();
            return Ok(match read_only {
                Some(on) => Command::Set { name, value: if on { "on" } else { "off" }.into(), local: false },
                None => Command::Nothing("SET"),
            });
        }
        "transaction" => {
            let words: Vec<&str> = tokens[1..].iter().map(|t| if let Token::Word(w) = t { w.as_str() } else { "" }).collect();
            return match modes(&words)? {
                Some(true) => Err(Problem::unsupported("SET TRANSACTION READ ONLY; write BEGIN READ ONLY")),
                _ => Ok(Command::Nothing("SET")),
            };
        }
        "session" => (false, &tokens[1..]),
        _ => (false, tokens),
    };
    let word = |i: usize| if let Some(Token::Word(w)) = tokens.get(i) { w.as_str() } else { "" };
    let (name, values) = match (word(0), word(1)) {
        ("time", "zone") => ("timezone", &tokens[2..]),
        ("names", _) => ("client_encoding", &tokens[1..]),
        ("role" | "authorization", _) => return Err(Problem::unsupported("roles")),
        (name, "to") if !name.is_empty() => (name, &tokens[2..]),
        (name, _) if !name.is_empty() && tokens.get(1) == Some(&Token::Sym('=')) => (name, &tokens[2..]),
        _ => return fail("42601", "expected SET name = value"),
    };
    let mut value = String::new();
    for t in values {
        match t {
            Token::Word(s) | Token::Quoted(s) => value += s,
            Token::Sym(',') => value += ", ",
            Token::Sym(c) => return fail("42601", format!("unexpected '{c}' in SET")),
        }
    }
    if values.is_empty() {
        return fail("42601", "SET needs a value");
    }
    if value == "default" && matches!(values, [Token::Word(_)]) {
        return Ok(Command::Reset(Some(name.into())));
    }
    Ok(Command::Set { name: name.into(), value, local })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_are_told_apart() {
        for (sql, want) in [
            ("", vec![]), (" ; ;\n--x;\n;/* ; */", vec![]), ("a;b", vec!["a", "b"]), ("a;", vec!["a"]),
            ("a ';' b; \"x;\"\"\" ; c--;\n d", vec!["a ';' b", " \"x;\"\"\" ", " c--;\n d"]),
            ("'it''s;'; b", vec!["'it''s;'", " b"]), ("a '; b", vec!["a '; b"]), ("a/*;*/b;é", vec!["a/*;*/b", "é"]),
            ("/* ;", vec![]),
        ] {
            assert_eq!(split(sql).into_iter().map(|r| &sql[r]).collect::<Vec<_>>(), want, "{sql}");
        }
    }

    #[test]
    fn commands() {
        let set = |name: &str, value: &str, local| Command::Set { name: name.into(), value: value.into(), local };
        for (sql, want) in [
            ("/* hi */ select 1", Command::Query),
            ("WITH x AS (SELECT 1) SELECT * FROM x", Command::Query),
            ("insert into t values (1)", Command::Write),
            ("BEGIN", Command::Begin { read_only: None }),
            ("begin--x", Command::Begin { read_only: None }),
            ("BEGIN ISOLATION LEVEL READ COMMITTED, READ ONLY;", Command::Begin { read_only: Some(true) }),
            ("START TRANSACTION ISOLATION LEVEL REPEATABLE READ READ WRITE", Command::Begin { read_only: Some(false) }),
            ("COMMIT WORK", Command::Commit),
            ("abort", Command::Rollback),
            ("SAVEPOINT Sa_1", Command::Savepoint("sa_1".into())),
            ("RELEASE \"_Pg\"", Command::Release("_Pg".into())),
            ("RELEASE SAVEPOINT a;", Command::Release("a".into())),
            ("ROLLBACK TO \"savepoint\"", Command::RollbackTo("savepoint".into())),
            ("ROLLBACK WORK TO SAVEPOINT a", Command::RollbackTo("a".into())),
            ("SET extra_float_digits = 3", set("extra_float_digits", "3", false)),
            ("SET SESSION application_name TO 'My ''App'", set("application_name", "My 'App", false)),
            ("SET LOCAL statement_timeout=-1", set("statement_timeout", "-1", true)),
            ("SET datestyle TO ISO, mdy", set("datestyle", "iso, mdy", false)),
            ("SET search_path = \"$user\", public", set("search_path", "$user, public", false)),
            ("SET TIME ZONE 'Europe/Berlin'", set("timezone", "Europe/Berlin", false)),
            ("SET NAMES 'utf8'", set("client_encoding", "utf8", false)),
            ("set timezone to default", Command::Reset(Some("timezone".into()))),
            ("SET SESSION CHARACTERISTICS AS TRANSACTION ISOLATION LEVEL READ COMMITTED, READ ONLY", set("default_transaction_read_only", "on", false)),
            ("SET SESSION CHARACTERISTICS AS TRANSACTION READ WRITE", set("default_transaction_read_only", "off", false)),
            ("SHOW TRANSACTION ISOLATION LEVEL", Command::Show("transaction_isolation".into())),
            ("show server_version", Command::Show("server_version".into())),
            ("DEALLOCATE PREPARE \"Q 1\"", Command::Deallocate(Some("Q 1".into()))),
            ("DEALLOCATE ALL", Command::Deallocate(None)),
            ("UNLISTEN *", Command::Nothing("UNLISTEN")),
            ("SHOW", Command::Query),
        ] {
            assert_eq!(classify(sql).unwrap(), want, "{sql}");
        }
        for (sql, state) in [("SAVEPOINT", "42601"), ("RELEASE a b", "42601"), ("ROLLBACK TO ;", "0A000"), ("ROLLBACK PREPARED 'a'", "0A000"), ("BEGIN ISOLATION LEVEL SERIALIZABLE", "0A000"),
            ("SET", "42601"), ("SET TRANSACTION READ ONLY", "0A000"), ("SET x", "42601"), ("SET x =", "42601"), ("SET x = (1)", "42601"), ("SET ROLE a", "0A000"),
            ("SET SESSION AUTHORIZATION a", "0A000"), ("BEGIN nonsense", "42601"), ("DEALLOCATE", "42601"), ("SET LOCAL", "42601")] {
            assert_eq!(classify(sql).unwrap_err().state, state, "{sql}");
        }
    }
}
