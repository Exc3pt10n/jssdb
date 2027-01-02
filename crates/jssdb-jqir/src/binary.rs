//! Compact binary JQIR: magic, version, then a pre-order walk. Integers are
//! LEB128 (signed ones zigzag-encoded) and strings are length-prefixed.

use crate::*;
use jssdb_types::{Error, Meaning, Reading, Result, Rounding};

const MAGIC: &[u8; 4] = b"JQIR";

fn err<T>(m: &str) -> Result<T> {
    Err(Error::Parse(m.into()))
}

/// The tags of `DatePart::ALL`. The first three are older.
const DATE_PARTS: [u8; DatePart::ALL.len()] = [11, 12, 13, 20, 21, 22, 23];

pub fn encode(plan: &Plan) -> Vec<u8> {
    let mut w = Writer(MAGIC.to_vec());
    w.uint(u64::from(JQIR_VERSION));
    w.uint(plan.tables.len() as u64);
    for (n, fp) in &plan.tables {
        w.text(n);
        w.0.extend(fp.to_le_bytes());
    }
    w.node(&plan.root);
    if !plan.recursions.is_empty() {
        w.uint(plan.recursions.len() as u64);
        for r in &plan.recursions {
            w.text(&r.name);
            w.0.push(r.distinct.into());
            w.node(&r.first);
            w.node(&r.step);
        }
    }
    w.0
}

/// Decode untrusted bytes. The plan still has to pass `validate`.
pub fn decode(bytes: &[u8]) -> Result<Plan> {
    if bytes.len() > MAX_TEXT_BYTES {
        return err("input too large");
    }
    let Some(rest) = bytes.strip_prefix(MAGIC) else { return err("not binary JQIR") };
    let mut r = Reader { b: rest, regexes: 0 };
    if r.uint()? != u64::from(JQIR_VERSION) {
        return err("unsupported JQIR version");
    }
    let tables = r.many(|r| Ok((r.text()?, u64::from_le_bytes(r.array()?))))?;
    let root = r.node(0)?;
    let recursions = match r.b {
        [] => vec![],
        _ => r.many(|r| Ok(Recursion { name: r.text()?, distinct: r.flag()?, first: r.node(0)?, step: r.node(0)? }))?,
    };
    if !r.b.is_empty() {
        return err("trailing bytes after plan");
    }
    Ok(Plan { tables, recursions, root })
}

struct Writer(Vec<u8>);

impl Writer {
    fn uint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.0.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn text(&mut self, s: &str) {
        self.uint(s.len() as u64);
        self.0.extend(s.as_bytes());
    }
    fn named(&mut self, es: &[(String, Expr)]) {
        self.uint(es.len() as u64);
        for (n, e) in es {
            self.text(n);
            self.expr(e);
        }
    }
    fn node(&mut self, n: &Node) {
        match n {
            Node::Scan { table, columns } => {
                self.0.push(0);
                self.text(table);
                self.uint(columns.len() as u64);
                columns.iter().for_each(|c| self.uint(*c as u64));
            }
            Node::Filter { predicate, input } => {
                self.0.push(1);
                self.expr(predicate);
                self.node(input);
            }
            Node::Project { exprs, input } => {
                self.0.push(2);
                self.named(exprs);
                self.node(input);
            }
            Node::Aggregate { keys, aggs, input } => {
                self.0.push(3);
                self.named(keys);
                self.uint(aggs.len() as u64);
                for a in aggs {
                    self.text(&a.name);
                    self.0.push(a.func.tag());
                    if let AggFunc::Quantile(s) = a.func {
                        self.uint(s.part as u64);
                        self.uint(s.whole as u64);
                    }
                    self.0.push(u8::from(a.arg.is_some()));
                    a.args().for_each(|e| self.expr(e));
                }
                self.node(input);
            }
            Node::Join { kind, on, condition, left, right } => {
                match kind {
                    JoinKind::Inner => self.0.push(4),
                    kind => {
                        self.0.extend([8, *kind as u8, u8::from(condition.is_some())]);
                        condition.iter().for_each(|c| self.expr(c));
                    }
                }
                self.uint(on.len() as u64);
                for (a, b) in on {
                    self.uint(*a as u64);
                    self.uint(*b as u64);
                }
                self.node(left);
                self.node(right);
            }
            Node::Union { inputs } => {
                self.0.push(9);
                self.uint(inputs.len() as u64);
                inputs.iter().for_each(|n| self.node(n));
            }
            Node::Sort { keys, input } => {
                self.0.push(5);
                self.sort_keys(keys);
                self.node(input);
            }
            Node::Window { partition, order, funcs, input } => {
                self.0.push(10);
                self.uint(partition.len() as u64);
                partition.iter().for_each(|c| self.uint(*c as u64));
                self.sort_keys(order);
                self.uint(funcs.len() as u64);
                for w in funcs {
                    self.text(&w.name);
                    let tag = |f: &AggFunc| u64::from(f.tag());
                    let (kind, more) = match &w.func {
                        WindowFunc::RowNumber => (0, None),
                        WindowFunc::Rank => (1, None),
                        WindowFunc::DenseRank => (2, None),
                        WindowFunc::Lag(n) => (3, Some(*n)),
                        WindowFunc::Lead(n) => (4, Some(*n)),
                        WindowFunc::Aggregate(f) => (5, Some(tag(f))),
                        WindowFunc::Running(f) => (6, Some(tag(f))),
                        WindowFunc::Framed(FrameFunc::Aggregate(f), _) => (7, Some(tag(f))),
                        WindowFunc::Framed(FrameFunc::First(skip), _) => (8, Some(u64::from(*skip))),
                        WindowFunc::Framed(FrameFunc::Last(skip), _) => (9, Some(u64::from(*skip))),
                        WindowFunc::Framed(FrameFunc::Nth(n), _) => (10, Some(*n)),
                        WindowFunc::Collect => (11, None),
                    };
                    self.0.push(kind);
                    more.into_iter().for_each(|n| self.uint(n));
                    if let WindowFunc::Framed(_, f) = &w.func {
                        self.0.push(FrameUnit::ALL.iter().position(|u| *u == f.unit).expect("listed") as u8);
                        for edge in [f.from, f.to] {
                            match edge {
                                Edge::First => self.0.push(0),
                                Edge::Last => self.0.push(1),
                                Edge::Near(n) => {
                                    self.0.push(2);
                                    self.uint((n << 1 ^ n >> 63) as u64);
                                }
                            }
                        }
                    }
                    self.0.push(u8::from(w.arg.is_some()));
                    w.arg.into_iter().for_each(|c| self.uint(c as u64));
                }
                self.node(input);
            }
            Node::Limit { count, skip, input } => {
                self.0.push(if *skip == 0 { 6 } else { 7 });
                self.uint(*count);
                if *skip > 0 {
                    self.uint(*skip);
                }
                self.node(input);
            }
        }
    }
    fn sort_keys(&mut self, keys: &[SortKey]) {
        self.uint(keys.len() as u64);
        for k in keys {
            self.uint(k.column as u64);
            self.0.push(u8::from(k.descending) | u8::from(k.nulls_first) << 1);
        }
    }
    fn expr(&mut self, e: &Expr) {
        let mut op = |tag: u8, subs: &[&Expr]| {
            self.0.push(tag);
            subs.iter().for_each(|s| self.expr(s));
        };
        match e {
            Expr::And(a, b) => op(2, &[a, b]),
            Expr::Or(a, b) => op(3, &[a, b]),
            Expr::Not(a) => op(4, &[a]),
            Expr::IsNull(a) => op(5, &[a]),
            Expr::ToF64(a) => op(6, &[a]),
            Expr::DatePart(p, a) => op(DATE_PARTS[*p as usize], &[a]),
            Expr::Concat(a, b) => op(26, &[a, b]),
            Expr::ToText(m, a) => {
                self.0.push(27);
                match m {
                    Meaning::Plain => self.0.push(0),
                    Meaning::Date => self.0.push(1),
                    Meaning::Timestamp => self.0.push(2),
                    Meaning::Instant => self.0.push(4),
                    Meaning::Decimal(scale) => self.0.extend([3, *scale]),
                    Meaning::Long(scale) => self.0.extend([5, *scale]),
                }
                self.expr(a);
            }
            Expr::Zone(z, a) => {
                self.0.extend([31, z.to_utc.into()]);
                self.text(z.zone.name());
                self.expr(a);
            }
            Expr::Long(f, args) => {
                self.0.extend([38, f.kind()]);
                self.0.extend(f.number());
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::Call(f, args) => {
                self.0.extend([39, *f as u8]);
                args.iter().for_each(|a| self.expr(a));
            }
            Expr::Round(r, a) => {
                self.0.push(30);
                match r {
                    Rounding::Places(p) => self.0.extend([0, *p]),
                    Rounding::Decimal(p) => self.0.extend([1, *p]),
                    Rounding::Whole => self.0.push(2),
                    Rounding::Root => self.0.push(3),
                }
                self.expr(a);
            }
            Expr::FromText(r, a) => {
                self.0.extend([28, r.strict.into()]);
                match (r.ty, r.meaning) {
                    (DataType::Bool, _) => self.0.push(4),
                    (DataType::Float64, _) => self.0.push(5),
                    (_, Meaning::Plain) => self.0.push(0),
                    (_, Meaning::Date) => self.0.push(1),
                    (_, Meaning::Timestamp) => self.0.push(2),
                    (_, Meaning::Instant) => self.0.push(6),
                    (_, Meaning::Decimal(scale)) => self.0.extend([3, scale]),
                    (_, Meaning::Long(scale)) => self.0.extend([7, scale]),
                }
                self.expr(a);
            }
            Expr::Arith(o, a, b) => op(16 + *o as u8, &[a, b]),
            Expr::Compare(o, a, b) => op(32 + *o as u8, &[a, b]),
            Expr::If(c, a, b) => op(7, &[c, a, b]),
            Expr::Text(f, a) => {
                match f {
                    TextFn::ByteLength => self.0.push(8),
                    TextFn::Lower => self.0.push(24),
                    TextFn::Upper => self.0.push(25),
                    TextFn::Like(l) => {
                        self.0.push(9);
                        self.text(l.pattern());
                    }
                    TextFn::Pad { left, to, with } => {
                        self.0.extend([29, (*left).into()]);
                        self.uint(*to);
                        self.text(with);
                    }
                    TextFn::Substring { skip, take } => {
                        self.0.push(14);
                        self.uint(*skip);
                        self.uint(*take);
                    }
                    TextFn::Replace(r) => {
                        self.0.push(10);
                        self.text(r.pattern());
                        self.text(r.with());
                    }
                }
                self.expr(a);
            }
            Expr::Column(i) => {
                self.0.push(0);
                self.uint(*i as u64);
            }
            Expr::Literal(ty, v) => {
                self.0.extend([1, *ty as u8, u8::from(!v.is_null())]);
                match v {
                    Value::Null => {}
                    Value::Bool(b) => self.0.push(u8::from(*b)),
                    Value::Int64(x) => self.uint(((x << 1) ^ (x >> 63)) as u64),
                    Value::Float64(x) => self.0.extend(x.to_bits().to_le_bytes()),
                    Value::Utf8(s) => self.text(s),
                }
            }
        }
    }
}

struct Reader<'a> {
    b: &'a [u8],
    regexes: usize,
}

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let Some((head, rest)) = self.b.split_first_chunk::<N>() else {
            return err("unexpected end of input");
        };
        self.b = rest;
        Ok(*head)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn flag(&mut self) -> Result<bool> {
        match self.byte()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => err("bad flag"),
        }
    }
    fn uint(&mut self) -> Result<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            // Reject overlong and overflowing forms: one value, one encoding.
            if (shift == 63 && b > 1) || (shift > 0 && b == 0) {
                return err("bad integer");
            }
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(v);
            }
        }
        err("bad integer")
    }
    fn index(&mut self) -> Result<usize> {
        usize::try_from(self.uint()?).or_else(|_| err("index too large"))
    }
    fn text(&mut self) -> Result<String> {
        let n = self.index()?;
        let Some((s, rest)) = self.b.split_at_checked(n) else {
            return err("unexpected end of input");
        };
        self.b = rest;
        String::from_utf8(s.to_vec()).or_else(|_| err("invalid UTF-8"))
    }
    /// A counted list. Never pre-allocates from the untrusted count.
    fn many<T>(&mut self, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let n = self.uint()?;
        if n > MAX_NODES as u64 {
            return err("list too long");
        }
        (0..n).map(|_| f(self)).collect()
    }
    fn named(&mut self) -> Result<Vec<(String, Expr)>> {
        self.many(|r| Ok((r.text()?, r.expr(0)?)))
    }
    fn node(&mut self, depth: usize) -> Result<Node> {
        if depth > MAX_DEPTH {
            return err("plan nested too deeply");
        }
        let d = depth + 1;
        Ok(match self.byte()? {
            0 => Node::Scan { table: self.text()?, columns: self.many(Self::index)? },
            1 => Node::Filter { predicate: self.expr(0)?, input: self.node(d)?.into() },
            2 => Node::Project { exprs: self.named()?, input: self.node(d)?.into() },
            3 => Node::Aggregate {
                keys: self.named()?,
                aggs: self.many(|r| {
                    let name = r.text()?;
                    let func = match r.byte()? {
                        4 => AggFunc::Squares,
                        7 => AggFunc::LongSum,
                        8 => AggFunc::ArgMin,
                        9 => AggFunc::ArgMax,
                        tag @ (5 | 6) => {
                            let mut number = || i64::try_from(r.uint()?).or_else(|_| err("a share is too large"));
                            AggFunc::Quantile(Share { part: number()?, whole: number()?, between: tag == 6 })
                        }
                        tag => match AggFunc::ALL.get(usize::from(tag)) {
                            Some(f) => *f,
                            None => return err("unknown aggregate"),
                        },
                    };
                    let arg = if r.flag()? { Some(r.expr(0)?) } else { None };
                    let by = if matches!(func, AggFunc::ArgMin | AggFunc::ArgMax) { Some(r.expr(0)?) } else { None };
                    Ok(Aggregate { name, func, arg, by })
                })?,
                input: self.node(d)?.into(),
            },
            tag @ (4 | 8) => {
                let (mut kind, mut condition) = (JoinKind::Inner, None);
                if tag == 8 {
                    kind = match JoinKind::ALL.get(self.byte()? as usize) {
                        Some(k) if *k != JoinKind::Inner => *k,
                        _ => return err("unknown kind of join"),
                    };
                    condition = if self.flag()? { Some(self.expr(0)?) } else { None };
                }
                Node::Join {
                    kind,
                    condition,
                    on: self.many(|r| Ok((r.index()?, r.index()?)))?,
                    left: self.node(d)?.into(),
                    right: self.node(d)?.into(),
                }
            }
            5 => Node::Sort {
                keys: self.many(Self::sort_key)?,
                input: self.node(d)?.into(),
            },
            tag @ (6 | 7) => {
                let count = self.uint()?;
                let skip = if tag == 7 { self.uint()? } else { 0 };
                if tag == 7 && skip == 0 {
                    return err("a limit that skips nothing has a shorter form");
                }
                self.node(d)?.slice(skip, count)
            }
            9 => Node::Union { inputs: self.many(|r| r.node(d))? },
            10 => Node::Window {
                partition: self.many(|r| r.index())?,
                order: self.many(Self::sort_key)?,
                funcs: self.many(|r| {
                    let name = r.text()?;
                    let kind = r.byte()?;
                    let func = match kind {
                        0 => WindowFunc::RowNumber,
                        1 => WindowFunc::Rank,
                        2 => WindowFunc::DenseRank,
                        3 => WindowFunc::Lag(r.uint()?),
                        4 => WindowFunc::Lead(r.uint()?),
                        5 | 6 => match AggFunc::ALL.get(r.index()?) {
                            Some(f) if kind == 5 => WindowFunc::Aggregate(*f),
                            Some(f) => WindowFunc::Running(*f),
                            None => return err("unknown aggregate"),
                        },
                        7..=10 => {
                            let func = match kind {
                                7 => match AggFunc::ALL.get(r.index()?) {
                                    Some(f) => FrameFunc::Aggregate(*f),
                                    None => return err("unknown aggregate"),
                                },
                                8 => FrameFunc::First(r.flag()?),
                                9 => FrameFunc::Last(r.flag()?),
                                _ => FrameFunc::Nth(r.uint()?),
                            };
                            let Some(unit) = FrameUnit::ALL.get(usize::from(r.byte()?)) else { return err("unknown unit of a frame") };
                            WindowFunc::Framed(func, Frame { unit: *unit, from: r.edge()?, to: r.edge()? })
                        }
                        11 => WindowFunc::Collect,
                        _ => return err("unknown window function"),
                    };
                    Ok(Windowed { name, func, arg: if r.flag()? { Some(r.index()?) } else { None } })
                })?,
                input: self.node(d)?.into(),
            },
            _ => return err("unknown node tag"),
        })
    }
    fn edge(&mut self) -> Result<Edge> {
        Ok(match self.byte()? {
            0 => Edge::First,
            1 => Edge::Last,
            2 => {
                let n = self.uint()?;
                Edge::Near((n >> 1) as i64 ^ -((n & 1) as i64))
            }
            _ => return err("unknown edge of a frame"),
        })
    }
    fn sort_key(&mut self) -> Result<SortKey> {
        let (column, flags) = (self.index()?, self.byte()?);
        if flags > 3 {
            return err("bad sort flags");
        }
        Ok(SortKey { column, descending: flags & 1 == 1, nulls_first: flags & 2 == 2 })
    }
    fn expr(&mut self, depth: usize) -> Result<Expr> {
        if depth > MAX_DEPTH {
            return err("expression nested too deeply");
        }
        let tag = self.byte()?;
        if tag == 0 {
            return Ok(Expr::Column(self.index()?));
        }
        if tag == 1 {
            return self.literal();
        }
        let function = match tag {
            8 => Some(TextFn::ByteLength),
            24 => Some(TextFn::Lower),
            25 => Some(TextFn::Upper),
            9 => Some(TextFn::like(&self.text()?)),
            10 => {
                self.regexes += 1;
                if self.regexes > MAX_REGEXES {
                    return err("too many regular expressions");
                }
                Some(TextFn::replace(&self.text()?, &self.text()?)?)
            }
            29 => Some(TextFn::pad(self.flag()?, self.uint()?, &self.text()?)?),
            14 => Some(TextFn::Substring { skip: self.uint()?, take: self.uint()? }),
            _ => None,
        };
        if let Some(f) = function {
            return Ok(Expr::Text(f, self.expr(depth + 1)?.into()));
        }
        if tag == 27 {
            let meaning = match self.byte()? {
                0 => Meaning::Plain,
                1 => Meaning::Date,
                2 => Meaning::Timestamp,
                3 => Meaning::Decimal(self.byte()?),
                4 => Meaning::Instant,
                5 => Meaning::Long(self.byte()?),
                _ => return err("unknown meaning"),
            };
            return Ok(Expr::ToText(meaning, self.expr(depth + 1)?.into()));
        }
        if tag == 38 {
            let kind = self.byte()?;
            let number = LongFn::of(kind, None).is_none().then(|| self.byte()).transpose()?;
            let Some(f) = LongFn::of(kind, number) else { return err("unknown function of a long decimal") };
            let args = f.inputs().iter().map(|_| self.expr(depth + 1)).collect::<Result<_>>()?;
            return Ok(Expr::Long(f, args));
        }
        if tag == 39 {
            let Some(f) = CallFn::ALL.get(usize::from(self.byte()?)) else { return err("unknown function") };
            let args = f.inputs().iter().map(|_| self.expr(depth + 1)).collect::<Result<_>>()?;
            return Ok(Expr::Call(*f, args));
        }
        if tag == 31 {
            let to_utc = self.flag()?;
            let Some(zone) = Zone::find(&self.text()?) else { return err("unknown time zone") };
            return Ok(Expr::Zone(ZoneFn { zone, to_utc }, self.expr(depth + 1)?.into()));
        }
        if tag == 30 {
            let rounding = match self.byte()? {
                0 => Rounding::Places(self.byte()?),
                1 => Rounding::Decimal(self.byte()?),
                2 => Rounding::Whole,
                3 => Rounding::Root,
                _ => return err("unknown way to round"),
            };
            return Ok(Expr::Round(rounding, self.expr(depth + 1)?.into()));
        }
        if tag == 28 {
            let strict = self.flag()?;
            let (ty, meaning) = match self.byte()? {
                0 => (DataType::Int64, Meaning::Plain),
                1 => (DataType::Int64, Meaning::Date),
                2 => (DataType::Int64, Meaning::Timestamp),
                3 => (DataType::Int64, Meaning::Decimal(self.byte()?)),
                4 => (DataType::Bool, Meaning::Plain),
                5 => (DataType::Float64, Meaning::Plain),
                6 => (DataType::Int64, Meaning::Instant),
                7 => (DataType::Utf8, Meaning::Long(self.byte()?)),
                _ => return err("unknown type of a text"),
            };
            return Ok(Expr::FromText(Reading { ty, meaning, strict }, self.expr(depth + 1)?.into()));
        }
        let mut sub = || self.expr(depth + 1).map(Box::new);
        if let Some(p) = DATE_PARTS.iter().position(|t| *t == tag) {
            return Ok(Expr::DatePart(DatePart::ALL[p], sub()?));
        }
        Ok(match tag {
            2 => Expr::And(sub()?, sub()?),
            3 => Expr::Or(sub()?, sub()?),
            4 => Expr::Not(sub()?),
            5 => Expr::IsNull(sub()?),
            6 => Expr::ToF64(sub()?),
            26 => Expr::Concat(sub()?, sub()?),
            7 => Expr::If(sub()?, sub()?, sub()?),
            16..=19 => Expr::Arith(ArithOp::ALL[tag as usize - 16], sub()?, sub()?),
            32..=37 => Expr::Compare(CmpOp::ALL[tag as usize - 32], sub()?, sub()?),
            _ => return err("unknown expression tag"),
        })
    }
    fn literal(&mut self) -> Result<Expr> {
        let types = [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8];
        let Some(ty) = types.get(self.byte()? as usize) else { return err("unknown type") };
        let v = if self.flag()? {
            match ty {
                DataType::Bool => Value::Bool(self.flag()?),
                DataType::Int64 => {
                    let z = self.uint()?;
                    Value::Int64((z >> 1) as i64 ^ -((z & 1) as i64))
                }
                DataType::Float64 => Value::Float64(f64::from_le_bytes(self.array()?)),
                DataType::Utf8 => Value::Utf8(self.text()?),
            }
        } else {
            Value::Null
        };
        Ok(Expr::Literal(*ty, v))
    }
}
