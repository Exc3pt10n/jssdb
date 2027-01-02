//! Canonical S-expression encoding of JQIR. `parse(print(p)) == p`.

use crate::*;
use jssdb_types::{Error, Meaning, Reading, Result, Rounding};
use std::fmt::Write;

#[derive(Debug)]
enum Sexp {
    Atom(String),
    Str(String),
    List(Vec<Sexp>),
}

fn err<T>(m: impl Into<String>) -> Result<T> {
    Err(Error::Parse(m.into()))
}

struct Reader<'a> {
    s: &'a str,
    pos: usize,
    items: usize,
    regexes: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.as_bytes().get(self.pos).copied()
    }

    fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c == b';' {
                while self.peek().is_some_and(|c| c != b'\n') {
                    self.pos += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn read(&mut self, depth: usize) -> Result<Sexp> {
        self.items += 1;
        // Several s-expressions make up one node, so allow a small multiple.
        if depth > 4 * MAX_DEPTH || self.items > 8 * MAX_NODES {
            return err("input is nested too deeply or too large");
        }
        self.skip_space();
        match self.peek() {
            None => err("unexpected end of input"),
            Some(b')') => err(format!("unexpected ')' at byte {}", self.pos)),
            Some(b'(') => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_space();
                    if self.peek() == Some(b')') {
                        self.pos += 1;
                        return Ok(Sexp::List(items));
                    }
                    items.push(self.read(depth + 1)?);
                }
            }
            Some(b'"') => self.string(),
            Some(_) => {
                let start = self.pos;
                while self.peek().is_some_and(|c| {
                    !c.is_ascii_whitespace() && !matches!(c, b'(' | b')' | b'"' | b';')
                }) {
                    self.pos += 1;
                }
                let atom = &self.s[start..self.pos];
                self.regexes += usize::from(atom == "regexp-replace");
                if self.regexes > MAX_REGEXES {
                    return err("too many regular expressions");
                }
                Ok(Sexp::Atom(atom.to_string()))
            }
        }
    }

    fn string(&mut self) -> Result<Sexp> {
        let mut out = String::new();
        let mut chars = self.s[self.pos + 1..].char_indices();
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    self.pos += i + 2;
                    return Ok(Sexp::Str(out));
                }
                '\\' => out.push(match chars.next() {
                    Some((_, 'n')) => '\n',
                    Some((_, 'r')) => '\r',
                    Some((_, 't')) => '\t',
                    Some((_, c @ ('"' | '\\'))) => c,
                    _ => return err("bad string escape"),
                }),
                c => out.push(c),
            }
        }
        err("unterminated string")
    }
}

impl Sexp {
    fn list(&self) -> Result<&[Sexp]> {
        match self {
            Sexp::List(l) => Ok(l),
            o => err(format!("expected a list, found {o:?}")),
        }
    }
    fn atom(&self) -> Result<&str> {
        match self {
            Sexp::Atom(a) => Ok(a),
            _ => err("expected an atom"),
        }
    }
    fn string(&self) -> Result<String> {
        match self {
            Sexp::Str(s) => Ok(s.clone()),
            _ => err("expected a quoted string"),
        }
    }
    fn number<T: std::str::FromStr>(&self) -> Result<T> {
        let a = self.atom()?;
        a.parse().or_else(|_| err(format!("bad number '{a}'")))
    }
    /// Split `(head args...)`.
    fn form(&self) -> Result<(&str, &[Sexp])> {
        match self.list()?.split_first() {
            Some((h, rest)) => Ok((h.atom()?, rest)),
            None => err("empty form"),
        }
    }
    fn tagged(&self, tag: &str) -> Result<&[Sexp]> {
        match self.form()? {
            (h, rest) if h == tag => Ok(rest),
            (h, _) => err(format!("expected ({tag} ...), found ({h} ...)")),
        }
    }
}

pub fn parse(input: &str) -> Result<Plan> {
    if input.len() > MAX_TEXT_BYTES {
        return err("input too large");
    }
    let mut r = Reader { s: input, pos: 0, items: 0, regexes: 0 };
    let top = r.read(0)?;
    r.skip_space();
    if r.pos != input.len() {
        return err("trailing input after plan");
    }
    let [version, tables, recursions @ .., plan] = top.tagged("jqir")? else {
        return err("expected (jqir VERSION (tables ...) (recursive ...) ... (plan ...))");
    };
    let version: u32 = version.number()?;
    if version != JQIR_VERSION {
        return err(format!("unsupported JQIR version {version}, expected {JQIR_VERSION}"));
    }
    let tables = tables
        .tagged("tables")?
        .iter()
        .map(|t| match t.list()? {
            [name, fp] => {
                let fp = fp.atom()?;
                let ok = fp.len() == 16 && fp.bytes().all(|b| b.is_ascii_hexdigit());
                match u64::from_str_radix(fp, 16) {
                    Ok(v) if ok => Ok((name.string()?, v)),
                    _ => err("bad schema fingerprint"),
                }
            }
            _ => err("expected (\"table\" fingerprint)"),
        })
        .collect::<Result<_>>()?;
    let recursions = recursions
        .iter()
        .map(|r| match r.tagged("recursive")? {
            [name, rows, first, step] => {
                let distinct = match rows.atom()? {
                    "all" => false,
                    "distinct" => true,
                    _ => return err("expected all or distinct"),
                };
                Ok(Recursion { name: name.string()?, distinct, first: node(first)?, step: node(step)? })
            }
            _ => err("expected (recursive \"name\" all NODE NODE)"),
        })
        .collect::<Result<_>>()?;
    let [root] = plan.tagged("plan")? else { return err("expected (plan NODE)") };
    Ok(Plan { tables, recursions, root: node(root)? })
}

fn named(s: &Sexp) -> Result<(String, Expr)> {
    match s.list()? {
        [n, e] => Ok((n.string()?, expr(e)?)),
        _ => err("expected (\"name\" EXPR)"),
    }
}

fn node(s: &Sexp) -> Result<Node> {
    Ok(match s.form()? {
        ("scan", [table, cols @ ..]) => Node::Scan {
            table: table.string()?,
            columns: cols.iter().map(Sexp::number).collect::<Result<_>>()?,
        },
        ("filter", [p, n]) => Node::Filter { predicate: expr(p)?, input: node(n)?.into() },
        ("project", [es, n]) => Node::Project {
            exprs: es.list()?.iter().map(named).collect::<Result<_>>()?,
            input: node(n)?.into(),
        },
        ("aggregate", [keys, aggs, n]) => Node::Aggregate {
            keys: keys.tagged("keys")?.iter().map(named).collect::<Result<_>>()?,
            aggs: aggs.tagged("aggs")?.iter().map(aggregate).collect::<Result<_>>()?,
            input: node(n)?.into(),
        },
        (kind @ ("join" | "left-join" | "semi-join" | "anti-join"), [on, condition @ .., l, r]) if condition.len() <= 1 => Node::Join {
            kind: JoinKind::parse(kind).expect("the names listed here"),
            condition: condition.first().map(expr).transpose()?,
            on: on
                .list()?
                .iter()
                .map(|p| match p.list()? {
                    [a, b] => Ok((a.number()?, b.number()?)),
                    _ => err("expected (LEFT RIGHT)"),
                })
                .collect::<Result<_>>()?,
            left: node(l)?.into(),
            right: node(r)?.into(),
        },
        ("union", inputs) => Node::Union { inputs: inputs.iter().map(node).collect::<Result<_>>()? },
        ("window", [partition, order, funcs, n]) => Node::Window {
            partition: partition.list()?.iter().map(Sexp::number).collect::<Result<_>>()?,
            order: order.list()?.iter().map(sort_key).collect::<Result<_>>()?,
            funcs: funcs.list()?.iter().map(windowed).collect::<Result<_>>()?,
            input: node(n)?.into(),
        },
        ("sort", [keys, n]) => Node::Sort {
            keys: keys.list()?.iter().map(sort_key).collect::<Result<_>>()?,
            input: node(n)?.into(),
        },
        ("limit", [c, n]) => node(n)?.limit(c.number()?),
        ("limit", [c, skip, n]) => node(n)?.slice(skip.number()?, c.number()?),
        (h, args) => return err(format!("unknown node ({h}) with {} arguments", args.len())),
    })
}

fn aggregate(s: &Sexp) -> Result<Aggregate> {
    let (name, func, arg) = match s.list()? {
        [n, f] => (n, f, None),
        [n, f, a] => (n, f, Some(expr(a)?)),
        [n, f, a, by] => {
            let func = match f.atom()? {
                "arg-min" => AggFunc::ArgMin,
                "arg-max" => AggFunc::ArgMax,
                f => return err(format!("aggregate '{f}' has one argument")),
            };
            return Ok(Aggregate { name: n.string()?, func, arg: Some(expr(a)?), by: Some(expr(by)?) });
        }
        [n, f, a, part, whole] => {
            let between = match f.atom()? {
                "quantile" => false,
                "quantile-between" => true,
                f => return err(format!("aggregate '{f}' has no share")),
            };
            let share = Share { part: part.number()?, whole: whole.number()?, between };
            return Ok(Aggregate { name: n.string()?, func: AggFunc::Quantile(share), arg: Some(expr(a)?), by: None });
        }
        _ => return err("expected (\"name\" FUNC [EXPR [PART WHOLE]])"),
    };
    let func = match func.atom()? {
        "squares" => AggFunc::Squares,
        "long-sum" => AggFunc::LongSum,
        f => match AggFunc::parse(f) {
            Some(f) => f,
            None => return err(format!("unknown aggregate '{f}'")),
        },
    };
    Ok(Aggregate { name: name.string()?, func, arg, by: None })
}

fn windowed(s: &Sexp) -> Result<Windowed> {
    let [name, func, args @ ..] = s.list()? else { return err("expected (\"name\" FUNC [COLUMN [ROWS]])") };
    let f = func.atom()?;
    if let [args @ .., frame @ Sexp::List(_)] = args {
        let [unit, from, to] = frame.list()? else { return err("expected (rows|range|groups FROM TO)") };
        let edge = |s: &Sexp| match s.atom()? {
            "first" => Ok(Edge::First),
            "last" => Ok(Edge::Last),
            _ => s.number().map(Edge::Near),
        };
        let Some(unit) = FrameUnit::parse(unit.atom()?) else { return err("expected rows, range or groups") };
        let (func, arg) = match (f, args) {
            ("first", [c]) => (FrameFunc::First(false), Some(c)),
            ("last", [c]) => (FrameFunc::Last(false), Some(c)),
            ("first-not-null", [c]) => (FrameFunc::First(true), Some(c)),
            ("last-not-null", [c]) => (FrameFunc::Last(true), Some(c)),
            ("nth", [c, n]) => (FrameFunc::Nth(n.number()?), Some(c)),
            (_, [] | [_]) if AggFunc::parse(f).is_some() => (FrameFunc::Aggregate(AggFunc::parse(f).expect("just parsed")), args.first()),
            _ => return err(format!("window function '{f}' with {} arguments and a frame", args.len())),
        };
        let func = WindowFunc::Framed(func, Frame { unit, from: edge(from)?, to: edge(to)? });
        return Ok(Windowed { name: name.string()?, func, arg: arg.map(Sexp::number).transpose()? });
    }
    let (func, arg) = match (f, args) {
        ("row-number", []) => (WindowFunc::RowNumber, None),
        ("rank", []) => (WindowFunc::Rank, None),
        ("dense-rank", []) => (WindowFunc::DenseRank, None),
        ("collect", [c]) => (WindowFunc::Collect, Some(c)),
        ("lag", [c, n]) => (WindowFunc::Lag(n.number()?), Some(c)),
        ("lead", [c, n]) => (WindowFunc::Lead(n.number()?), Some(c)),
        (_, [] | [_]) => {
            let (name, running) = f.strip_prefix("running-").map_or((f, false), |n| (n, true));
            let Some(a) = AggFunc::parse(name) else { return err(format!("unknown window function '{f}'")) };
            (if running { WindowFunc::Running(a) } else { WindowFunc::Aggregate(a) }, args.first())
        }
        _ => return err(format!("window function '{f}' with {} arguments", args.len())),
    };
    Ok(Windowed { name: name.string()?, func, arg: arg.map(Sexp::number).transpose()? })
}

fn sort_key(s: &Sexp) -> Result<SortKey> {
    let [c, dir, nulls] = s.list()? else {
        return err("expected (COLUMN asc|desc nulls-first|nulls-last)");
    };
    Ok(SortKey {
        column: c.number()?,
        descending: match dir.atom()? {
            "asc" => false,
            "desc" => true,
            o => return err(format!("bad sort direction '{o}'")),
        },
        nulls_first: match nulls.atom()? {
            "nulls-first" => true,
            "nulls-last" => false,
            o => return err(format!("bad null order '{o}'")),
        },
    })
}

fn expr(s: &Sexp) -> Result<Expr> {
    if let Sexp::Atom(a) = s {
        return match a.strip_prefix('$').and_then(|n| n.parse().ok()) {
            Some(i) => Ok(Expr::Column(i)),
            None => err(format!("expected $COLUMN, found '{a}'")),
        };
    }
    let (head, args) = s.form()?;
    if let [a, b] = args {
        let two = || Ok((Box::new(expr(a)?), Box::new(expr(b)?)));
        if let Some(op) = ArithOp::parse(head) {
            return two().map(|(a, b)| Expr::Arith(op, a, b));
        }
        if let Some(op) = CmpOp::parse(head) {
            return two().map(|(a, b)| Expr::Compare(op, a, b));
        }
        match head {
            "and" => return two().map(|(a, b)| Expr::And(a, b)),
            "concat" => return two().map(|(a, b)| Expr::Concat(a, b)),
            "or" => return two().map(|(a, b)| Expr::Or(a, b)),
            _ => {}
        }
    }
    if let Some(f) = LongFn::parse(head) {
        let n = f.inputs().len();
        let (operands, rest) = args.split_at(n.min(args.len()));
        let number = match rest {
            [] => None,
            [n] => Some(n.number()?),
            _ => return err(format!("too many operands of {head}")),
        };
        return match LongFn::of(f.kind(), number) {
            Some(f) if operands.len() == n => Ok(Expr::Long(f, operands.iter().map(expr).collect::<Result<_>>()?)),
            _ => err(format!("wrong operands of {head}")),
        };
    }
    if let Some(f) = CallFn::parse(head) {
        if args.len() != f.inputs().len() {
            return err(format!("{head} needs {} operands", f.inputs().len()));
        }
        return Ok(Expr::Call(f, args.iter().map(expr).collect::<Result<_>>()?));
    }
    Ok(match (head, args) {
        ("not", [a]) => Expr::Not(expr(a)?.into()),
        ("is-null", [a]) => Expr::IsNull(expr(a)?.into()),
        ("to-f64", [a]) => Expr::ToF64(expr(a)?.into()),
        ("year" | "month" | "day" | "week-start" | "month-start" | "quarter-start" | "year-start", [a]) => {
            build::date_part(DatePart::parse(head).expect("the names listed here"), expr(a)?)
        }
        ("if", [c, a, b]) => build::if_else(expr(c)?, expr(a)?, expr(b)?),
        ("to-text", [a]) => build::to_text(Meaning::Plain, expr(a)?),
        ("date-to-text", [a]) => build::to_text(Meaning::Date, expr(a)?),
        ("timestamp-to-text", [a]) => build::to_text(Meaning::Timestamp, expr(a)?),
        ("timestamptz-to-text", [a]) => build::to_text(Meaning::Instant, expr(a)?),
        ("from-utc" | "to-utc", [a, name]) => match Zone::find(&name.string()?) {
            Some(zone) => build::zone(ZoneFn { zone, to_utc: head == "to-utc" }, expr(a)?),
            None => return err("unknown time zone"),
        },
        ("decimal-to-text", [a, scale]) => build::to_text(Meaning::Decimal(scale.number()?), expr(a)?),
        ("long-to-text", [a, scale]) => build::to_text(Meaning::Long(scale.number()?), expr(a)?),
        ("text-to-long" | "try-text-to-long", [a, scale]) => {
            let meaning = Meaning::Long(scale.number()?);
            build::from_text(Reading { ty: DataType::Utf8, meaning, strict: !head.starts_with("try-") }, expr(a)?)
        }
        ("text-to-decimal" | "try-text-to-decimal", [a, scale]) => {
            let meaning = Meaning::Decimal(scale.number()?);
            build::from_text(Reading { ty: DataType::Int64, meaning, strict: !head.starts_with("try") }, expr(a)?)
        }
        (_, [a]) if head.contains("text-to-") => {
            let (strict, name) = head.strip_prefix("try-").map_or((true, head), |h| (false, h));
            let (ty, meaning) = match name.strip_prefix("text-to-") {
                Some("i64") => (DataType::Int64, Meaning::Plain),
                Some("date") => (DataType::Int64, Meaning::Date),
                Some("timestamp") => (DataType::Int64, Meaning::Timestamp),
                Some("timestamptz") => (DataType::Int64, Meaning::Instant),
                Some("f64") => (DataType::Float64, Meaning::Plain),
                Some("bool") => (DataType::Bool, Meaning::Plain),
                _ => return err(format!("unknown expression ({head})")),
            };
            build::from_text(Reading { ty, meaning, strict }, expr(a)?)
        }
        ("round", [a, places]) => build::round(Rounding::Places(places.number()?), expr(a)?),
        ("round-to-decimal", [a, scale]) => build::round(Rounding::Decimal(scale.number()?), expr(a)?),
        ("round-to-i64", [a]) => build::round(Rounding::Whole, expr(a)?),
        ("sqrt", [a]) => build::round(Rounding::Root, expr(a)?),
        ("byte-length", [a]) => build::text_fn(TextFn::ByteLength, expr(a)?),
        ("lower", [a]) => build::text_fn(TextFn::Lower, expr(a)?),
        ("upper", [a]) => build::text_fn(TextFn::Upper, expr(a)?),
        ("like", [a, p]) => build::text_fn(TextFn::like(&p.string()?), expr(a)?),
        ("substring", [a, skip, take]) => {
            let f = TextFn::Substring { skip: skip.number()?, take: take.number()? };
            build::text_fn(f, expr(a)?)
        }
        ("pad-left" | "pad-right", [a, to, with]) => {
            build::text_fn(TextFn::pad(head == "pad-left", to.number()?, &with.string()?)?, expr(a)?)
        }
        ("regexp-replace", [a, p, w]) => {
            build::text_fn(TextFn::replace(&p.string()?, &w.string()?)?, expr(a)?)
        }
        ("i64", [a]) => build::int(a.number()?),
        ("f64", [a]) => build::float(a.number()?),
        ("bool", [a]) => build::boolean(a.number()?),
        ("utf8", [a]) => build::text(&a.string()?),
        ("null", [a]) => match DataType::parse(a.atom()?) {
            Some(t) => build::null(t),
            None => return err("unknown type in null literal"),
        },
        _ => return err(format!("unknown expression ({head}) with {} arguments", args.len())),
    })
}

fn quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn show(e: &Expr) -> String {
    match e {
        Expr::Column(i) => format!("${i}"),
        Expr::Literal(t, Value::Null) => format!("(null {t})"),
        Expr::Literal(_, Value::Utf8(s)) => format!("(utf8 {})", quote(s)),
        Expr::Literal(t, v) => format!("({t} {v})"),
        Expr::Arith(op, a, b) => format!("({} {} {})", op.name(), show(a), show(b)),
        Expr::Compare(op, a, b) => format!("({} {} {})", op.name(), show(a), show(b)),
        Expr::And(a, b) => format!("(and {} {})", show(a), show(b)),
        Expr::Or(a, b) => format!("(or {} {})", show(a), show(b)),
        Expr::Not(a) => format!("(not {})", show(a)),
        Expr::IsNull(a) => format!("(is-null {})", show(a)),
        Expr::ToF64(a) => format!("(to-f64 {})", show(a)),
        Expr::DatePart(p, a) => format!("({} {})", p.name(), show(a)),
        Expr::Long(f, args) => {
            let parts = args.iter().map(show).chain(f.number().map(|n| n.to_string()));
            format!("({} {})", f.name(), parts.collect::<Vec<_>>().join(" "))
        }
        Expr::Call(f, args) => format!("({} {})", f.name(), args.iter().map(show).collect::<Vec<_>>().join(" ")),
        Expr::Zone(z, a) => format!("({} {} {})", if z.to_utc { "to-utc" } else { "from-utc" }, show(a), quote(z.zone.name())),
        Expr::If(c, a, b) => format!("(if {} {} {})", show(c), show(a), show(b)),
        Expr::Concat(a, b) => format!("(concat {} {})", show(a), show(b)),
        Expr::ToText(m, a) => match m {
            Meaning::Plain => format!("(to-text {})", show(a)),
            Meaning::Date => format!("(date-to-text {})", show(a)),
            Meaning::Timestamp => format!("(timestamp-to-text {})", show(a)),
            Meaning::Instant => format!("(timestamptz-to-text {})", show(a)),
            Meaning::Decimal(scale) => format!("(decimal-to-text {} {scale})", show(a)),
            Meaning::Long(scale) => format!("(long-to-text {} {scale})", show(a)),
        },
        Expr::Round(r, a) => match r {
            Rounding::Places(places) => format!("(round {} {places})", show(a)),
            Rounding::Decimal(scale) => format!("(round-to-decimal {} {scale})", show(a)),
            Rounding::Whole => format!("(round-to-i64 {})", show(a)),
            Rounding::Root => format!("(sqrt {})", show(a)),
        },
        Expr::FromText(r, a) => {
            let attempt = if r.strict { "" } else { "try-" };
            match r.meaning {
                Meaning::Plain => format!("({attempt}text-to-{} {})", r.ty, show(a)),
                Meaning::Date => format!("({attempt}text-to-date {})", show(a)),
                Meaning::Timestamp => format!("({attempt}text-to-timestamp {})", show(a)),
                Meaning::Instant => format!("({attempt}text-to-timestamptz {})", show(a)),
                Meaning::Decimal(scale) => format!("({attempt}text-to-decimal {} {scale})", show(a)),
                Meaning::Long(scale) => format!("({attempt}text-to-long {} {scale})", show(a)),
            }
        }
        Expr::Text(f, a) => match f {
            TextFn::ByteLength => format!("(byte-length {})", show(a)),
            TextFn::Lower => format!("(lower {})", show(a)),
            TextFn::Upper => format!("(upper {})", show(a)),
            TextFn::Like(l) => format!("(like {} {})", show(a), quote(l.pattern())),
            TextFn::Substring { skip, take } => format!("(substring {} {skip} {take})", show(a)),
            TextFn::Pad { left, to, with } => format!("(pad-{} {} {to} {})", if *left { "left" } else { "right" }, show(a), quote(with)),
            TextFn::Replace(r) => {
                format!("(regexp-replace {} {} {})", show(a), quote(r.pattern()), quote(r.with()))
            }
        },
    }
}

pub fn print(plan: &Plan) -> String {
    let mut o = format!("(jqir {JQIR_VERSION}\n (tables");
    for (n, fp) in &plan.tables {
        let _ = write!(o, " ({} {fp:016x})", quote(n));
    }
    o.push(')');
    for r in &plan.recursions {
        let _ = write!(o, "\n (recursive {} {}", quote(&r.name), if r.distinct { "distinct" } else { "all" });
        show_node(&r.first, 2, &mut o);
        show_node(&r.step, 2, &mut o);
        o.push(')');
    }
    o.push_str("\n (plan");
    show_node(&plan.root, 2, &mut o);
    o.push_str("))\n");
    o
}

fn show_keys(keys: &[SortKey]) -> String {
    let show = |k: &SortKey| {
        let dir = if k.descending { "desc" } else { "asc" };
        let nulls = if k.nulls_first { "nulls-first" } else { "nulls-last" };
        format!("({} {dir} {nulls})", k.column)
    };
    keys.iter().map(show).collect::<Vec<_>>().join(" ")
}

fn show_node(n: &Node, indent: usize, o: &mut String) {
    let named = |es: &[(String, Expr)]| -> String {
        let es: Vec<_> = es.iter().map(|(n, e)| format!("({} {})", quote(n), show(e))).collect();
        es.join(" ")
    };
    let _ = write!(o, "\n{}", " ".repeat(indent));
    let several: Vec<&Node>;
    let inputs: &[&Node] = match n {
        Node::Scan { table, columns } => {
            let _ = write!(o, "(scan {}", quote(table));
            for c in columns {
                let _ = write!(o, " {c}");
            }
            &[]
        }
        Node::Filter { predicate, input } => {
            let _ = write!(o, "(filter {}", show(predicate));
            &[input]
        }
        Node::Project { exprs, input } => {
            let _ = write!(o, "(project ({})", named(exprs));
            &[input]
        }
        Node::Aggregate { keys, aggs, input } => {
            let sep = if keys.is_empty() { "" } else { " " };
            let _ = write!(o, "(aggregate (keys{sep}{}) (aggs", named(keys));
            for a in aggs {
                let arg: String = a.args().map(|e| format!(" {}", show(e))).collect();
                let share = if let AggFunc::Quantile(s) = a.func { format!(" {} {}", s.part, s.whole) } else { String::new() };
                let _ = write!(o, " ({} {}{arg}{share})", quote(&a.name), a.func.name());
            }
            o.push(')');
            &[input]
        }
        Node::Join { kind, on, condition, left, right } => {
            let on: Vec<_> = on.iter().map(|(a, b)| format!("({a} {b})")).collect();
            let _ = write!(o, "({} ({})", kind.name(), on.join(" "));
            if let Some(c) = condition {
                let _ = write!(o, " {}", show(c));
            }
            &[left, right]
        }
        Node::Union { inputs } => {
            o.push_str("(union");
            several = inputs.iter().collect();
            &several
        }
        Node::Sort { keys, input } => {
            let _ = write!(o, "(sort ({})", show_keys(keys));
            &[input]
        }
        Node::Window { partition, order, funcs, input } => {
            let partition: Vec<_> = partition.iter().map(usize::to_string).collect();
            let show_edge = |e: Edge| match e {
                Edge::First => "first".to_string(),
                Edge::Near(n) => n.to_string(),
                Edge::Last => "last".to_string(),
            };
            let show_func = |w: &Windowed| {
                let mut frame = String::new();
                let (func, more) = match w.func {
                    WindowFunc::RowNumber => ("row-number".into(), None),
                    WindowFunc::Rank => ("rank".into(), None),
                    WindowFunc::DenseRank => ("dense-rank".into(), None),
                    WindowFunc::Collect => ("collect".into(), None),
                    WindowFunc::Lag(n) => ("lag".into(), Some(n)),
                    WindowFunc::Lead(n) => ("lead".into(), Some(n)),
                    WindowFunc::Aggregate(f) => (f.name().to_string(), None),
                    WindowFunc::Running(f) => (format!("running-{}", f.name()), None),
                    WindowFunc::Framed(f, Frame { unit, from, to }) => {
                        frame = format!(" ({} {} {})", unit.name(), show_edge(from), show_edge(to));
                        match f {
                            FrameFunc::Aggregate(f) => (f.name().to_string(), None),
                            FrameFunc::First(skip) => (if skip { "first-not-null" } else { "first" }.into(), None),
                            FrameFunc::Last(skip) => (if skip { "last-not-null" } else { "last" }.into(), None),
                            FrameFunc::Nth(n) => ("nth".into(), Some(n)),
                        }
                    }
                };
                let arg = w.arg.map_or(String::new(), |c| format!(" {c}"));
                format!("({} {func}{arg}{}{frame})", quote(&w.name), more.map_or(String::new(), |n| format!(" {n}")))
            };
            let funcs: Vec<_> = funcs.iter().map(show_func).collect();
            let _ = write!(o, "(window ({}) ({}) ({})", partition.join(" "), show_keys(order), funcs.join(" "));
            &[input]
        }
        Node::Limit { count, skip, input } => {
            let _ = write!(o, "(limit {count}");
            if *skip > 0 {
                let _ = write!(o, " {skip}");
            }
            &[input]
        }
    };
    for i in inputs {
        show_node(i, indent + 1, o);
    }
    o.push(')');
}
