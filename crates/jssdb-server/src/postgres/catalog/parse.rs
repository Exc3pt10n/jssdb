//! Reads queries about the system tables. They come from tools written for PostgreSQL, so this is PostgreSQL's SQL, of which
//! JSSDB's own frontend has much less.

use crate::postgres::wire::{Problem, Res};

/// Of brackets, calls and subqueries inside of each other.
const MAX_DEPTH: usize = 60;
/// Of operators in a row, except AND and OR.
const MAX_CHAIN: usize = 60;

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// In lower case, as PostgreSQL reads names without quotes.
    Word(String),
    Quoted(String),
    Str(String),
    Num(String),
    Param(usize),
    Op(&'static str),
    End,
}

/// Longer ones first.
const OPS: [&str; 34] = [
    "!~~*", "!~~", "!~*", "!~", "~~*", "~~", "~*", "~", "<=", ">=", "<>", "!=", "||", "::", "<", ">", "=", "+", "-", "*", "/", "%", "&", "|",
    "(", ")", "[", "]", ",", ".", ";", ":", "{", "}",
];

/// The tokens and where each begins.
pub fn lex(sql: &str) -> Res<Vec<(Tok, usize)>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(c) = sql[at..].chars().next() {
        let s = &sql[at..];
        let next = s[c.len_utf8()..].chars().next();
        let (tok, n) = if c.is_whitespace() {
            at += c.len_utf8();
            continue;
        } else if s.starts_with("--") {
            at += s.find('\n').unwrap_or(s.len());
            continue;
        } else if s.starts_with("/*") {
            at += s.find("*/").map_or(s.len(), |n| n + 2);
            continue;
        } else if c == '\'' || c == '"' {
            let (text, n) = quoted(s, c, false).ok_or_else(|| at_offset(Problem::new("42601", "a quote is not closed"), at))?;
            (if c == '"' { Tok::Quoted(text) } else { Tok::Str(text) }, n)
        } else if matches!(c, 'e' | 'E') && next == Some('\'') {
            let (text, n) = quoted(&s[1..], '\'', true).ok_or_else(|| at_offset(Problem::new("42601", "a quote is not closed"), at))?;
            (Tok::Str(text), n + 1)
        } else if c.is_ascii_digit() {
            let n = s.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(s.len());
            (Tok::Num(s[..n].into()), n)
        } else if c == '$' && next.is_some_and(|c| c.is_ascii_digit()) {
            let n = 1 + s[1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len() - 1);
            match s[1..n].parse() {
                Ok(i @ 1..=65535) => (Tok::Param(i), n),
                _ => return Err(at_offset(Problem::new("42P02", "there is no such parameter"), at)),
            }
        } else if c.is_alphabetic() || c == '_' {
            let n = s.find(|c: char| !c.is_alphanumeric() && c != '_' && c != '$').unwrap_or(s.len());
            (Tok::Word(s[..n].to_lowercase()), n)
        } else {
            match OPS.iter().find(|o| s.starts_with(**o)) {
                Some(o) => (Tok::Op(o), o.len()),
                None => return Err(at_offset(Problem::new("42601", format!("unexpected '{c}'")), at)),
            }
        };
        out.push((tok, at));
        at += n;
    }
    out.push((Tok::End, sql.len()));
    Ok(out)
}

pub fn at_offset(p: Problem, at: usize) -> Problem {
    Problem { offset: p.offset.or(Some(at)), ..p }
}

/// The text between quotes and the length with them.
fn quoted(s: &str, quote: char, escapes: bool) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut chars = s.char_indices().skip(1).peekable();
    while let Some((i, c)) = chars.next() {
        if c == quote {
            if chars.peek().is_some_and(|(_, c)| *c == quote) {
                chars.next();
            } else {
                return Some((text, i + 1));
            }
        } else if c == '\\' && escapes {
            text.push(match chars.next()?.1 {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                c => c,
            });
            continue;
        }
        text.push(c);
    }
    None
}

#[derive(Clone, Debug)]
pub enum Expr {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Param(usize),
    /// With what stands in front of it: table, schema.
    Column(Vec<String>, usize),
    /// `(x).name`
    Member(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Call(Box<Call>),
    Cast(Box<Expr>, String, usize),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Minus(Box<Expr>),
    /// And where the operator stands.
    Binary(&'static str, Box<Expr>, Box<Expr>, usize),
    /// Pattern and escape, with `not` as part of the operator.
    Like(&'static str, Box<Expr>, Box<Expr>, Box<Expr>),
    IsNull(Box<Expr>),
    /// `IS TRUE`, `IS FALSE`
    IsBool(Box<Expr>, bool),
    /// `IS NOT DISTINCT FROM`
    Same(Box<Expr>, Box<Expr>),
    Between(Box<Expr>, Box<Expr>, Box<Expr>),
    In(Box<Expr>, Vec<Expr>),
    /// Compares with the elements of an array or the rows of a query. True: with all, false: with any.
    Each(&'static str, Box<Expr>, bool, Box<Expr>, usize),
    Case(Option<Box<Expr>>, Vec<(Expr, Expr)>, Option<Box<Expr>>),
    Query(Box<Query>),
    Exists(Box<Query>),
    Array(Vec<Expr>),
    ArrayQuery(Box<Query>),
}

#[derive(Clone, Debug)]
pub struct Call {
    pub schema: Option<String>,
    pub name: String,
    pub args: Vec<Expr>,
    pub star: bool,
    pub distinct: bool,
    pub order: Vec<Order>,
    pub filter: Option<Expr>,
    /// PARTITION BY and ORDER BY of a window.
    pub over: Option<(Vec<Expr>, Vec<Order>)>,
    pub at: usize,
}

#[derive(Clone, Debug)]
pub struct Order {
    pub by: Expr,
    pub descending: bool,
    pub nulls_first: bool,
}

/// A name and those of the columns.
pub type Alias = Option<(String, Vec<String>)>;

#[derive(Clone, Debug)]
pub enum From {
    Table { schema: Option<String>, name: String, alias: Alias, at: usize },
    Query { query: Box<Query>, lateral: bool, alias: Alias },
    /// With a number behind each row or without.
    Call { call: Call, ordinality: bool, alias: Alias },
    Join { left: Box<From>, right: Box<From>, outer: bool, on: Option<Expr> },
}

#[derive(Clone, Debug)]
pub enum Item {
    /// Of all tables or of one.
    Star(Option<String>),
    Expr(Expr, Option<String>),
}

#[derive(Clone, Debug, Default)]
pub struct Select {
    pub distinct: bool,
    /// DISTINCT ON
    pub distinct_on: Vec<Expr>,
    pub items: Vec<Item>,
    pub from: Vec<From>,
    pub filter: Option<Expr>,
    pub group: Vec<Expr>,
    pub having: Option<Expr>,
}

#[derive(Clone, Debug)]
pub enum Body {
    Select(Box<Select>),
    Values(Vec<Vec<Expr>>),
    Query(Box<Query>),
}

#[derive(Clone, Debug)]
pub struct Query {
    pub with: Vec<(String, Vec<String>, Query)>,
    pub recursive: bool,
    /// Joined by UNION; whether by UNION ALL with what is before it.
    pub parts: Vec<(Body, bool)>,
    pub order: Vec<Order>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

/// Words that end an expression or table and so are no names without AS.
const RESERVED: [&str; 38] = [
    "from", "where", "group", "having", "order", "limit", "offset", "fetch", "for", "union", "intersect", "except", "window", "on", "using", "join", "inner",
    "left", "right", "full", "cross", "natural", "as", "and", "or", "not", "is", "in", "like", "ilike", "between", "case", "when", "then", "else", "end",
    "collate", "select",
];

pub struct Parser {
    toks: Vec<(Tok, usize)>,
    at: usize,
    depth: usize,
}

pub fn parse(toks: Vec<(Tok, usize)>) -> Res<Query> {
    let mut p = Parser { toks, at: 0, depth: 0 };
    let q = p.query()?;
    p.op(";");
    if *p.peek() != Tok::End {
        return p.unexpected("the end");
    }
    Ok(q)
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.at].0
    }
    fn peek_at(&self, n: usize) -> &Tok {
        &self.toks[(self.at + n).min(self.toks.len() - 1)].0
    }
    fn pos(&self) -> usize {
        self.toks[self.at].1
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        self.at = (self.at + 1).min(self.toks.len() - 1);
        t
    }
    fn is(&self, word: &str) -> bool {
        matches!(self.peek(), Tok::Word(w) if w == word)
    }
    fn is_at(&self, n: usize, word: &str) -> bool {
        matches!(self.peek_at(n), Tok::Word(w) if w == word)
    }
    fn word(&mut self, word: &str) -> bool {
        let is = self.is(word);
        if is {
            self.next();
        }
        is
    }
    fn is_op(&self, op: &str) -> bool {
        matches!(self.peek(), Tok::Op(o) if *o == op)
    }
    fn op(&mut self, op: &str) -> bool {
        let is = self.is_op(op);
        if is {
            self.next();
        }
        is
    }
    fn unexpected<T>(&self, wanted: &str) -> Res<T> {
        let found = match self.peek() {
            Tok::Word(w) | Tok::Quoted(w) | Tok::Num(w) => format!("'{w}'"),
            Tok::Str(_) => "a text".into(),
            Tok::Param(n) => format!("${n}"),
            Tok::Op(o) => format!("'{o}'"),
            Tok::End => "the end".into(),
        };
        Err(at_offset(Problem::new("42601", format!("expected {wanted}, found {found}")), self.pos()))
    }
    fn need_word(&mut self, word: &str) -> Res<()> {
        if self.word(word) { Ok(()) } else { self.unexpected(&word.to_uppercase()) }
    }
    fn need(&mut self, op: &str) -> Res<()> {
        if self.op(op) { Ok(()) } else { self.unexpected(&format!("'{op}'")) }
    }
    fn name(&mut self) -> Res<String> {
        match self.next() {
            Tok::Word(w) | Tok::Quoted(w) => Ok(w),
            _ => {
                self.at -= 1;
                self.unexpected("a name")
            }
        }
    }
    fn unsupported<T>(&self, what: &str) -> Res<T> {
        Err(at_offset(Problem::unsupported(format!("{what} in a query of system tables")), self.pos()))
    }
    fn deeper<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return Err(at_offset(Problem::new("54001", format!("nested deeper than {MAX_DEPTH} levels")), self.pos()));
        }
        self.depth += 1;
        let r = f(self);
        self.depth -= 1;
        r
    }
    fn list<T>(&mut self, mut f: impl FnMut(&mut Self) -> Res<T>) -> Res<Vec<T>> {
        let mut out = vec![f(self)?];
        while self.op(",") {
            out.push(f(self)?);
        }
        Ok(out)
    }

    /// Whether a query begins here, and not an expression such as `(SELECT ...)::text`.
    fn starts_query(&self) -> bool {
        let end = if self.is_op("(") { self.after_bracket(0) } else { 0 };
        let whole = matches!(self.peek_at(end), Tok::Op(")") | Tok::End) || ["union", "order", "limit", "offset"].iter().any(|w| self.is_at(end, w));
        (end == 0 || whole) && self.starts_query_in(0)
    }

    /// Whether a query begins after `n` tokens, perhaps in brackets.
    fn starts_query_in(&self, mut n: usize) -> bool {
        while matches!(self.peek_at(n), Tok::Op("(")) {
            n += 1;
        }
        ["select", "with", "values"].iter().any(|w| self.is_at(n, w))
    }

    fn query(&mut self) -> Res<Query> {
        self.deeper(Self::query_)
    }

    fn query_(&mut self) -> Res<Query> {
        let mut with = Vec::new();
        let mut recursive = false;
        if self.word("with") {
            recursive = self.word("recursive");
            with = self.list(|p| {
                let name = p.name()?;
                let columns = p.names()?;
                p.need_word("as")?;
                let _ = p.word("not");
                let _ = p.word("materialized");
                p.need("(")?;
                let q = p.query()?;
                p.need(")")?;
                Ok((name, columns, q))
            })?;
        }
        let mut parts = vec![(self.body()?, true)];
        while self.word("union") {
            let all = self.word("all");
            let _ = self.word("distinct");
            parts.push((self.body()?, all));
        }
        if self.is("intersect") || self.is("except") {
            return self.unsupported("INTERSECT and EXCEPT");
        }
        let order = self.order()?;
        let (mut limit, mut offset) = (None, None);
        loop {
            if self.word("limit") {
                limit = if self.word("all") { None } else { Some(self.expr()?) };
            } else if self.word("offset") {
                offset = Some(self.expr()?);
                let _ = self.word("rows") || self.word("row");
            } else {
                break;
            }
        }
        if self.is("fetch") || self.is("for") {
            return self.unsupported("FETCH and FOR");
        }
        Ok(Query { with, recursive, parts, order, limit, offset })
    }

    fn body(&mut self) -> Res<Body> {
        if self.op("(") {
            let q = self.query()?;
            self.need(")")?;
            return Ok(Body::Query(Box::new(q)));
        }
        if self.word("values") {
            let rows = self.list(|p| {
                p.need("(")?;
                let row = p.list(Self::expr)?;
                p.need(")")?;
                Ok(row)
            })?;
            return Ok(Body::Values(rows));
        }
        self.need_word("select")?;
        let mut s = Select::default();
        if self.word("distinct") {
            s.distinct = !self.word("on");
            if !s.distinct {
                self.need("(")?;
                s.distinct_on = self.list(Self::expr)?;
                self.need(")")?;
            }
        } else {
            let _ = self.word("all");
        }
        if !self.is("from") {
            s.items = self.list(Self::item)?;
        }
        if self.word("from") {
            s.from = self.list(Self::from)?;
        }
        if self.word("where") {
            s.filter = Some(self.expr()?);
        }
        if self.word("group") {
            self.need_word("by")?;
            s.group = self.list(Self::expr)?;
        }
        if self.word("having") {
            s.having = Some(self.expr()?);
        }
        Ok(Body::Select(Box::new(s)))
    }

    fn item(&mut self) -> Res<Item> {
        if self.op("*") {
            return Ok(Item::Star(None));
        }
        if let (Tok::Word(t) | Tok::Quoted(t), Tok::Op("."), Tok::Op("*")) = (self.peek().clone(), self.peek_at(1), self.peek_at(2)) {
            self.at += 3;
            return Ok(Item::Star(Some(t)));
        }
        let e = self.expr()?;
        let name = if self.word("as") {
            Some(self.name()?)
        } else {
            self.bare_name()
        };
        Ok(Item::Expr(e, name))
    }

    /// A name that may be missing.
    fn bare_name(&mut self) -> Option<String> {
        match self.peek() {
            Tok::Word(w) if !RESERVED.contains(&w.as_str()) => self.name().ok(),
            Tok::Quoted(_) => self.name().ok(),
            _ => None,
        }
    }

    /// `(a, b)`, or nothing.
    fn names(&mut self) -> Res<Vec<String>> {
        if !self.op("(") {
            return Ok(vec![]);
        }
        let names = self.list(Self::name)?;
        self.need(")")?;
        Ok(names)
    }

    fn alias(&mut self) -> Res<Alias> {
        let name = if self.word("as") { Some(self.name()?) } else { self.bare_name() };
        name.map(|n| Ok((n, self.names()?))).transpose()
    }

    fn from(&mut self) -> Res<From> {
        self.deeper(Self::from_)
    }

    fn from_(&mut self) -> Res<From> {
        let mut left = self.table()?;
        let mut joins = 0;
        loop {
            let outer = self.is("left");
            let cross = self.is("cross");
            if outer {
                self.next();
                let _ = self.word("outer");
            } else if cross || self.is("inner") {
                self.next();
            } else if self.is("right") || self.is("full") || self.is("natural") {
                return self.unsupported("RIGHT, FULL and NATURAL JOIN");
            } else if !self.is("join") {
                return Ok(left);
            }
            self.need_word("join")?;
            joins += 1;
            if joins > MAX_CHAIN {
                return Err(at_offset(Problem::new("54001", format!("more than {MAX_CHAIN} joins")), self.pos()));
            }
            let right = self.table()?;
            let on = if cross {
                None
            } else if self.is("using") {
                return self.unsupported("USING");
            } else {
                self.need_word("on")?;
                Some(self.expr()?)
            };
            left = From::Join { left: Box::new(left), right: Box::new(right), outer, on };
        }
    }

    fn table(&mut self) -> Res<From> {
        let lateral = self.word("lateral");
        let at = self.pos();
        if self.is_op("(") {
            if self.starts_query_in(1) && !self.nested_join() {
                self.next();
                let query = Box::new(self.query()?);
                self.need(")")?;
                return Ok(From::Query { query, lateral, alias: self.alias()? });
            }
            self.next();
            let f = self.from()?;
            self.need(")")?;
            return Ok(f);
        }
        let mut names = vec![self.name()?];
        while self.op(".") {
            names.push(self.name()?);
        }
        let name = names.pop().expect("one was read");
        let schema = names.pop();
        if self.is_op("(") {
            let call = self.call(schema, name, at)?;
            if call.name == "pg_show_all_settings" && call.args.is_empty() {
                return Ok(From::Table { schema: None, name: "pg_settings".into(), alias: self.alias()?, at });
            }
            let ordinality = self.word("with");
            if ordinality {
                self.need_word("ordinality")?;
            }
            return Ok(From::Call { call, ordinality, alias: self.alias()? });
        }
        Ok(From::Table { schema, name, alias: self.alias()?, at })
    }

    /// Whether the brackets that begin here are around a join, as in `((SELECT ...) a JOIN b ON ...)`.
    fn nested_join(&self) -> bool {
        if !matches!(self.peek_at(1), Tok::Op("(")) {
            return false;
        }
        let n = self.after_bracket(1);
        !matches!(self.peek_at(n), Tok::Op(")") | Tok::End) && !["union", "order", "limit"].iter().any(|w| self.is_at(n, w))
    }

    /// Where it goes on after the bracket that opens at `n`.
    fn after_bracket(&self, mut n: usize) -> usize {
        let mut open = 0;
        loop {
            match self.peek_at(n) {
                Tok::Op("(") => open += 1,
                Tok::Op(")") => open -= 1,
                Tok::End => return n,
                _ => {}
            }
            n += 1;
            if open == 0 {
                return n;
            }
        }
    }

    fn order(&mut self) -> Res<Vec<Order>> {
        if !self.word("order") {
            return Ok(vec![]);
        }
        self.need_word("by")?;
        self.list(|p| {
            let by = p.expr()?;
            let descending = p.word("desc");
            let _ = !descending && p.word("asc");
            let mut nulls_first = descending;
            if p.word("nulls") {
                nulls_first = p.word("first");
                if !nulls_first {
                    p.need_word("last")?;
                }
            }
            Ok(Order { by, descending, nulls_first })
        })
    }

    pub fn expr(&mut self) -> Res<Expr> {
        self.binding(0)
    }

    /// An expression of operators that bind more strongly than `min`.
    fn binding(&mut self, min: u8) -> Res<Expr> {
        self.deeper(|p| p.binding_(min))
    }

    fn binding_(&mut self, min: u8) -> Res<Expr> {
        let mut left = if self.word("not") {
            Expr::Not(Box::new(self.binding(3)?))
        } else if self.op("-") {
            Expr::Minus(Box::new(self.binding(10)?))
        } else if self.op("+") {
            self.binding(10)?
        } else {
            self.primary()?
        };
        let mut chain = 0;
        loop {
            let at = self.pos();
            // AND and OR collect all of their kind, because some drivers write hundreds of them.
            if min < 1 && self.is("or") {
                let mut all = vec![left];
                while self.word("or") {
                    all.push(self.binding(1)?);
                }
                left = Expr::Or(all);
                continue;
            }
            if min < 2 && self.is("and") {
                let mut all = vec![left];
                while self.word("and") {
                    all.push(self.binding(2)?);
                }
                left = Expr::And(all);
                continue;
            }
            chain += 1;
            if chain > MAX_CHAIN {
                return Err(at_offset(Problem::new("54001", format!("more than {MAX_CHAIN} operators in a row")), at));
            }
            if min < 4 && self.is("is") {
                self.next();
                let not = self.word("not");
                let l = Box::new(left);
                let is = if self.word("null") {
                    Expr::IsNull(l)
                } else if self.word("true") {
                    Expr::IsBool(l, true)
                } else if self.word("false") {
                    Expr::IsBool(l, false)
                } else if self.word("distinct") {
                    self.need_word("from")?;
                    let same = Expr::Same(l, Box::new(self.binding(4)?));
                    left = if not { same } else { Expr::Not(Box::new(same)) };
                    continue;
                } else {
                    return self.unexpected("NULL, TRUE, FALSE or DISTINCT FROM");
                };
                left = if not { Expr::Not(Box::new(is)) } else { is };
                continue;
            }
            let not = self.is("not") && ["in", "like", "ilike", "between"].iter().any(|w| self.is_at(1, w));
            let word = |w| self.is_at(usize::from(not), w);
            if min < 6 && (word("in") || word("like") || word("ilike") || word("between")) {
                let l = Box::new(left);
                self.at += usize::from(not);
                let found = if self.word("in") {
                    self.need("(")?;
                    let e = if self.starts_query() {
                        Expr::Each("=", l, false, Box::new(Expr::Query(Box::new(self.query()?))), at)
                    } else {
                        Expr::In(l, self.list(Self::expr)?)
                    };
                    self.need(")")?;
                    e
                } else if self.word("between") {
                    let low = self.binding(6)?;
                    self.need_word("and")?;
                    Expr::Between(l, Box::new(low), Box::new(self.binding(6)?))
                } else {
                    let op = if self.word("ilike") { "~~*" } else { self.next(); "~~" };
                    let pattern = Box::new(self.binding(6)?);
                    let escape = if self.word("escape") { self.binding(6)? } else { Expr::Str("\\".into()) };
                    Expr::Like(op, l, pattern, Box::new(escape))
                };
                left = if not { Expr::Not(Box::new(found)) } else { found };
                continue;
            }
            if self.word("collate") {
                // All texts are ordered by their bytes.
                self.name()?;
                while self.op(".") {
                    self.name()?;
                }
                continue;
            }
            let Some((op, power, n)) = self.operator()? else { return Ok(left) };
            if power <= min {
                return Ok(left);
            }
            self.at += n;
            let l = Box::new(left);
            let each = ["any", "some", "all"].into_iter().find(|w| self.is(w) && matches!(self.peek_at(1), Tok::Op("(")));
            if let Some(word) = each {
                self.at += 2;
                let r = if self.starts_query() { Expr::Query(Box::new(self.query()?)) } else { self.expr()? };
                self.need(")")?;
                left = Expr::Each(op, l, word == "all", Box::new(r), at);
                continue;
            }
            let r = Box::new(self.binding(power)?);
            left = match op {
                "~~" | "~~*" => Expr::Like(op, l, r, Box::new(Expr::Str("\\".into()))),
                "!~~" => Expr::Not(Box::new(Expr::Like("~~", l, r, Box::new(Expr::Str("\\".into()))))),
                "!~~*" => Expr::Not(Box::new(Expr::Like("~~*", l, r, Box::new(Expr::Str("\\".into()))))),
                _ => Expr::Binary(op, l, r, at),
            };
        }
    }

    /// The operator that comes next, how strongly it binds and its number of tokens.
    fn operator(&self) -> Res<Option<(&'static str, u8, usize)>> {
        let power = |op| match op {
            "=" | "<" | ">" | "<=" | ">=" | "<>" | "!=" => Some(5),
            "||" | "~" | "~*" | "!~" | "!~*" | "~~" | "~~*" | "!~~" | "!~~*" | "&" | "|" => Some(7),
            "+" | "-" => Some(8),
            "*" | "/" | "%" => Some(9),
            _ => None,
        };
        if let Tok::Op(op) = self.peek() {
            return Ok(power(op).map(|p| (*op, p, 1)));
        }
        if !self.is("operator") || !matches!(self.peek_at(1), Tok::Op("(")) {
            return Ok(None);
        }
        // OPERATOR(pg_catalog.~)
        let n = if matches!(self.peek_at(3), Tok::Op(".")) { 4 } else { 2 };
        match (self.peek_at(n), self.peek_at(n + 1)) {
            (Tok::Op(op), Tok::Op(")")) if power(op).is_some() => Ok(Some((op, 7, n + 2))),
            _ => self.unexpected("a known operator"),
        }
    }

    fn primary(&mut self) -> Res<Expr> {
        let mut e = self.simple()?;
        for _ in 0..MAX_CHAIN {
            let at = self.pos();
            if self.op("::") {
                e = Expr::Cast(Box::new(e), self.type_name()?, at);
            } else if self.op("[") {
                let i = self.expr()?;
                if self.is_op(":") {
                    return self.unsupported("parts of an array");
                }
                self.need("]")?;
                e = Expr::Index(Box::new(e), Box::new(i));
            } else if self.is_op(".") && !matches!(e, Expr::Num(_)) {
                self.next();
                e = Expr::Member(Box::new(e), self.name()?);
            } else {
                return Ok(e);
            }
        }
        Err(at_offset(Problem::new("54001", format!("more than {MAX_CHAIN} operators in a row")), self.pos()))
    }

    fn simple(&mut self) -> Res<Expr> {
        let at = self.pos();
        match self.peek().clone() {
            Tok::Str(s) => {
                self.next();
                Ok(Expr::Str(s))
            }
            Tok::Num(n) => {
                self.next();
                Ok(Expr::Num(n))
            }
            Tok::Param(n) => {
                self.next();
                Ok(Expr::Param(n))
            }
            Tok::Op("(") => {
                self.next();
                let e = if self.starts_query() { Expr::Query(Box::new(self.query()?)) } else { self.expr()? };
                if self.is_op(",") {
                    return self.unsupported("rows as values");
                }
                self.need(")")?;
                Ok(e)
            }
            Tok::Word(w) if RESERVED.contains(&w.as_str()) && w != "case" && w != "left" && w != "right" => self.unexpected("an expression"),
            Tok::Word(w) => {
                let open = matches!(self.peek_at(1), Tok::Op("("));
                match w.as_str() {
                    "null" | "true" | "false" => {
                        self.next();
                        Ok(if w == "null" { Expr::Null } else { Expr::Bool(w == "true") })
                    }
                    "case" => {
                        self.next();
                        self.case()
                    }
                    "exists" if open => {
                        self.at += 2;
                        let q = self.query()?;
                        self.need(")")?;
                        Ok(Expr::Exists(Box::new(q)))
                    }
                    "array" if matches!(self.peek_at(1), Tok::Op("[")) => {
                        self.at += 2;
                        let items = if self.is_op("]") { vec![] } else { self.list(Self::expr)? };
                        self.need("]")?;
                        Ok(Expr::Array(items))
                    }
                    "array" if open => {
                        self.at += 2;
                        let q = self.query()?;
                        self.need(")")?;
                        Ok(Expr::ArrayQuery(Box::new(q)))
                    }
                    "cast" if open => {
                        self.at += 2;
                        let e = self.expr()?;
                        self.need_word("as")?;
                        let ty = self.type_name()?;
                        self.need(")")?;
                        Ok(Expr::Cast(Box::new(e), ty, at))
                    }
                    _ => self.path(at),
                }
            }
            Tok::Quoted(_) => self.path(at),
            _ => self.unexpected("an expression"),
        }
    }

    /// A column or a call.
    fn path(&mut self, at: usize) -> Res<Expr> {
        let mut names = vec![self.name()?];
        while self.is_op(".") && matches!(self.peek_at(1), Tok::Word(_) | Tok::Quoted(_)) {
            self.next();
            names.push(self.name()?);
        }
        if self.is_op("(") {
            let name = names.pop().expect("one was read");
            return Ok(Expr::Call(Box::new(self.call(names.pop(), name, at)?)));
        }
        Ok(Expr::Column(names, at))
    }

    /// From the opening bracket on.
    fn call(&mut self, schema: Option<String>, name: String, at: usize) -> Res<Call> {
        self.need("(")?;
        let mut c = Call { schema, name, args: vec![], star: false, distinct: false, order: vec![], filter: None, over: None, at };
        if self.op("*") {
            c.star = true;
        } else if c.name == "trim" && ["both", "leading", "trailing"].iter().any(|w| self.is(w)) {
            // trim(both '"' from x)
            let Tok::Word(side) = self.next() else { return self.unexpected("BOTH") };
            c.name = match side.as_str() { "both" => "btrim", "leading" => "ltrim", _ => "rtrim" }.into();
            let what = if self.is("from") { Expr::Str(" ".into()) } else { self.expr()? };
            self.need_word("from")?;
            c.args = vec![self.expr()?, what];
        } else if !self.is_op(")") {
            c.distinct = self.word("distinct");
            c.args = self.list(Self::expr)?;
            if c.name == "substring" && self.word("from") {
                c.args.push(self.expr()?);
                if self.word("for") {
                    c.args.push(self.expr()?);
                }
            }
            c.order = self.order()?;
            if c.name == "trim" {
                c.name = "btrim".into();
            }
        }
        self.need(")")?;
        if self.is("filter") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.at += 2;
            self.need_word("where")?;
            c.filter = Some(self.expr()?);
            self.need(")")?;
        }
        if self.is("over") && matches!(self.peek_at(1), Tok::Op("(")) {
            self.at += 2;
            let mut by = vec![];
            if self.word("partition") {
                self.need_word("by")?;
                by = self.list(Self::expr)?;
            }
            c.over = Some((by, self.order()?));
            self.need(")")?;
        }
        Ok(c)
    }

    fn case(&mut self) -> Res<Expr> {
        let operand = if self.is("when") { None } else { Some(Box::new(self.expr()?)) };
        let mut whens = vec![];
        while self.word("when") {
            let when = self.expr()?;
            self.need_word("then")?;
            whens.push((when, self.expr()?));
        }
        if whens.is_empty() {
            return self.unexpected("WHEN");
        }
        let otherwise = if self.word("else") { Some(Box::new(self.expr()?)) } else { None };
        self.need_word("end")?;
        Ok(Expr::Case(operand, whens, otherwise))
    }

    /// The name of a type as `pg_type` has it, with `_` in front for an array.
    fn type_name(&mut self) -> Res<String> {
        let quoted = matches!(self.peek(), Tok::Quoted(_));
        let mut name = self.name()?;
        let mut quoted = quoted;
        while self.op(".") {
            quoted = matches!(self.peek(), Tok::Quoted(_));
            name = self.name()?;
        }
        if !quoted {
            if name == "double" {
                self.need_word("precision")?;
            }
            if name == "character" && self.word("varying") {
                name = "varchar".into();
            }
            if (name == "timestamp" || name == "time") && (self.is("with") || self.is("without")) {
                let with = self.is("with");
                self.next();
                self.need_word("time")?;
                self.need_word("zone")?;
                if with {
                    name += "tz";
                }
            }
            name = super::types::short_name(&name).into();
        }
        if self.op("(") {
            // The length changes nothing that a query of system tables could notice.
            self.list(Self::expr)?;
            self.need(")")?;
        }
        let mut array = false;
        while self.op("[") {
            if matches!(self.peek(), Tok::Num(_)) {
                self.next();
            }
            self.need("]")?;
            array = true;
        }
        Ok(if array { format!("_{name}") } else { name })
    }
}

/// All tables that a query names, except those that it defines itself, and all functions and types.
#[derive(Default, Debug)]
pub struct Names {
    pub tables: Vec<(Option<String>, String)>,
    pub others: Vec<String>,
}

impl Names {
    /// Reads the tokens and not the query, so that it also works for what cannot be read.
    pub fn of(toks: &[(Tok, usize)]) -> Names {
        let mut names = Names::default();
        let word = |i: usize| match toks.get(i) {
            Some((Tok::Word(w) | Tok::Quoted(w), _)) => Some(w.as_str()),
            _ => None,
        };
        let op = |i: usize, op: &str| matches!(toks.get(i), Some((Tok::Op(o), _)) if *o == op);
        // Per bracket whether a table can come after a comma.
        let mut lists = vec![false];
        let mut i = 0;
        while i < toks.len() {
            let keyword = matches!(toks[i].0, Tok::Word(_));
            match word(i) {
                Some("from" | "join") if keyword => {
                    *lists.last_mut().expect("never empty") = true;
                    // FROM (a JOIN b ON ...)
                    while op(i + 1, "(") {
                        lists.push(true);
                        i += 1;
                    }
                    i = names.table(i + 1, &word, &op);
                    continue;
                }
                Some("select" | "where" | "group" | "order" | "union" | "having" | "values") if keyword => *lists.last_mut().expect("never empty") = false,
                Some(w) if op(i + 1, "(") || (i > 0 && op(i - 1, "::")) || op(i + 1, ".") => names.others.push(w.into()),
                Some("current_schema" | "regclass" | "regtype" | "regnamespace") => names.others.push(word(i).unwrap_or_default().into()),
                _ if op(i, "(") => lists.push(false),
                _ if op(i, ")") && lists.len() > 1 => drop(lists.pop()),
                _ if op(i, ",") && *lists.last().expect("never empty") => {
                    i = names.table(i + 1, &word, &op);
                    continue;
                }
                _ => {}
            }
            i += 1;
        }
        // WITH name AS (
        let defined = |n: &str| (0..toks.len()).any(|i| word(i) == Some(n) && word(i + 1) == Some("as") && op(i + 2, "("));
        names.tables.retain(|(s, n)| s.is_some() || !defined(n));
        names
    }

    fn table<'a>(&mut self, i: usize, word: &impl Fn(usize) -> Option<&'a str>, op: &impl Fn(usize, &str) -> bool) -> usize {
        match word(i) {
            Some("select" | "lateral" | "with" | "values") | None => i,
            Some(schema) if op(i + 1, ".") && word(i + 2).is_some() => {
                if op(i + 3, "(") {
                    self.others.push(schema.into());
                } else {
                    self.tables.push((Some(schema.into()), word(i + 2).unwrap_or_default().into()));
                }
                i + 3
            }
            Some(name) if op(i + 1, "(") => {
                self.others.push(name.into());
                i + 1
            }
            Some(name) => {
                self.tables.push((None, name.into()));
                i + 1
            }
        }
    }
}

pub fn no_such(what: &str, name: &str, state: &'static str, at: usize) -> Problem {
    at_offset(Problem::new(state, format!("unknown {what} '{name}'")), at)
}
