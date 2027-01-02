//! Random typed plans over edge-case-heavy data. Every backend configuration must
//! return the reference interpreter's rows, or fail when it fails. Plans also go
//! through both serialisations. Set JSSDB_SEED / JSSDB_CASES to explore further.

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, collect, execute, execute_with};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Column, Database, Dictionary, LoadError, Room, Source, Table, Zones};
use std::ops::Range;
use std::sync::Arc;
use jssdb_types::zone::Zone;
use jssdb_types::{Cancel, DataType, Error, Field, Meaning, Reading, Rounding, Schema, Value};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn below(&mut self, n: usize) -> usize { (self.next() % n as u64) as usize }
    fn chance(&mut self, pct: usize) -> bool { self.below(100) < pct }
    fn pick<T: Copy>(&mut self, xs: &[T]) -> T { xs[self.below(xs.len())] }
}

const TYPES: [DataType; 4] = [DataType::Bool, DataType::Int64, DataType::Float64, DataType::Utf8];

fn value(r: &mut Rng, t: DataType, tame: bool) -> Value {
    match t {
        DataType::Bool => Value::Bool(r.chance(50)),
        DataType::Int64 if tame || r.chance(80) => Value::Int64(r.below(9) as i64 - 3),
        DataType::Int64 => Value::Int64(r.pick(&[i64::MIN, i64::MAX, i64::MAX - 1, 1 << 53, -(1 << 40)])),
        DataType::Float64 if tame || r.chance(60) => Value::Float64(r.below(9) as f64 / 4.0 - 1.0),
        DataType::Float64 => Value::Float64(r.pick(&[
            f64::NAN, -f64::NAN, -0.0, 0.0, f64::INFINITY, f64::NEG_INFINITY,
            f64::MAX, f64::MIN, 5e-324, 0.1, 1e100, -1e100, 1e16,
        ])),
        DataType::Utf8 => Value::Utf8(r.pick(&["", "a", "ab", "b", "Z", "é", "日本", "\u{0}"]).into()),
    }
}

fn table(r: &mut Rng, prefix: &str) -> Table {
    let fields: Vec<_> = (0..1 + r.below(5))
        .map(|i| Field::new(format!("{prefix}{i}"), r.pick(&TYPES), r.chance(60)))
        .collect();
    let rows = match r.below(10) { 0 => 0, 1 => 64, 2..=6 => r.below(70), _ => r.below(400) };
    let tame = r.chance(60);
    let rows: Vec<Vec<Value>> = (0..rows)
        .map(|_| fields.iter().map(|f| {
            if f.nullable && r.chance(20) { Value::Null } else { value(r, f.ty, tame) }
        }).collect())
        .collect();
    Table::from_rows(fields, &rows).unwrap()
}

fn expr(r: &mut Rng, s: &Schema, t: DataType, depth: usize) -> Expr {
    let cols: Vec<usize> = (0..s.fields.len()).filter(|i| s.fields[*i].ty == t).collect();
    if depth == 0 || r.chance(30) {
        if !cols.is_empty() && r.chance(80) { return col(r.pick(&cols)); }
        if r.chance(8) { return null(t); }
        return Expr::Literal(t, value(r, t, true));
    }
    let d = depth - 1;
    if r.chance(10) {
        return if_else(expr(r, s, DataType::Bool, d), expr(r, s, t, d), expr(r, s, t, d));
    }
    match t {
        DataType::Bool => match r.below(7) {
            6 => {
                let p = r.pick(&["%", "", "a%", "%b", "_", "%a%", "%_b", "日_"]);
                text_fn(TextFn::like(p), expr(r, s, DataType::Utf8, d))
            }
            0 => and(expr(r, s, t, d), expr(r, s, t, d)),
            1 => or(expr(r, s, t, d), expr(r, s, t, d)),
            2 => not(expr(r, s, t, d)),
            3 => { let u = r.pick(&TYPES); is_null(expr(r, s, u, d)) }
            _ => { let u = r.pick(&TYPES); cmp(r.pick(CmpOp::ALL), expr(r, s, u, d), expr(r, s, u, d)) }
        },
        DataType::Int64 if r.chance(8) => {
            let f = r.pick(&[LongFn::ToI64, LongFn::Part(0), LongFn::Part(1), LongFn::Part(3)]);
            long(f, vec![long_expr(r, s, d)])
        }
        t if t != DataType::Bool && r.chance(10) => {
            let all: Vec<CallFn> = CallFn::ALL.into_iter().filter(|f| f.output() == t && (!f.can_fail() || r.chance(20))).collect();
            let f = r.pick(&all);
            let args = f.inputs().iter().enumerate().map(|(i, t)| match t {
                DataType::Int64 if r.chance(70) => int(r.pick(&[-2i64, -1, 0, 1, 2, 3])),
                DataType::Utf8 if i > 0 && r.chance(70) => text(r.pick(&["a", "b", "", "é", "ab", " "])),
                t => expr(r, s, *t, d),
            });
            call(f, args.collect())
        }
        DataType::Float64 if r.chance(8) => long(LongFn::ToF64(r.pick(&[0, 2, 30])), vec![long_expr(r, s, d)]),
        DataType::Utf8 if r.chance(8) => long_expr(r, s, d),
        DataType::Utf8 if r.chance(5) => to_text(Meaning::Long(r.pick(&[0, 3])), long_expr(r, s, d)),
        DataType::Float64 if r.chance(20) => to_f64(expr(r, s, DataType::Int64, d)),
        DataType::Int64 if r.chance(20) => {
            let name = r.pick(&["Europe/Berlin", "America/St_Johns", "UTC", "Pacific/Apia"]);
            zone(ZoneFn { zone: Zone::find(name).unwrap(), to_utc: r.chance(50) }, expr(r, s, DataType::Int64, d))
        }
        DataType::Int64 if r.chance(10) => date_part(r.pick(DatePart::ALL), expr(r, s, DataType::Int64, d)),
        DataType::Int64 if r.chance(15) => text_fn(TextFn::ByteLength, expr(r, s, DataType::Utf8, d)),
        DataType::Float64 if r.chance(8) => round(r.pick(&[Rounding::Places(0), Rounding::Places(1), Rounding::Places(2), Rounding::Root]), expr(r, s, t, d)),
        DataType::Int64 if r.chance(5) => round(r.pick(&[Rounding::Whole, Rounding::Decimal(0), Rounding::Decimal(2)]), expr(r, s, DataType::Float64, d)),
        // Mostly texts of numbers, so that not every query fails.
        t if t != DataType::Utf8 && r.chance(6) => {
            let meaning = if t == DataType::Int64 { r.pick(&[Meaning::Plain, Meaning::Plain, Meaning::Date, Meaning::Decimal(1)]) } else { Meaning::Plain };
            let of = if r.chance(70) { to_text(meaning, expr(r, s, t, d)) } else { expr(r, s, DataType::Utf8, d) };
            from_text(Reading { ty: t, meaning, strict: r.chance(50) }, of)
        }
        DataType::Int64 | DataType::Float64 => {
            let op = if t == DataType::Int64 && !r.chance(15) {
                r.pick(&[ArithOp::Add, ArithOp::Sub, ArithOp::Mul])
            } else { r.pick(ArithOp::ALL) };
            arith(op, expr(r, s, t, d), expr(r, s, t, d))
        }
        DataType::Utf8 if r.chance(8) => text_fn(if r.chance(50) { TextFn::Lower } else { TextFn::Upper }, expr(r, s, DataType::Utf8, d)),
        DataType::Utf8 if r.chance(8) => text_fn(TextFn::Substring { skip: r.below(3) as u64, take: r.pick(&[0, 1, 2, u64::MAX]) }, expr(r, s, DataType::Utf8, d)),
        DataType::Utf8 if r.chance(12) => concat(expr(r, s, t, d), expr(r, s, t, d)),
        DataType::Utf8 if r.chance(8) => {
            let m = r.pick(&[Meaning::Plain, Meaning::Date, Meaning::Timestamp, Meaning::Instant, Meaning::Decimal(2)]);
            to_text(m, expr(r, s, DataType::Int64, d))
        }
        DataType::Utf8 if r.chance(8) => {
            let from = r.pick(&[DataType::Bool, DataType::Float64]);
            to_text(Meaning::Plain, expr(r, s, from, d))
        }
        DataType::Utf8 if r.chance(40) => {
            let (p, w) = r.pick(&[("a", "x"), ("^(.)b$", "\\1"), ("", "é"), ("[^a]+", "")]);
            text_fn(TextFn::replace(p, w).unwrap(), expr(r, s, t, d))
        }
        DataType::Utf8 => expr(r, s, t, 0),
    }
}

/// A decimal with more than 18 digits, or now and then any text.
fn long_expr(r: &mut Rng, s: &Schema, depth: usize) -> Expr {
    let d = depth.saturating_sub(1);
    match r.below(if depth == 0 { 20 } else { 60 }) {
        0 => expr(r, s, DataType::Utf8, d),
        1..=2 => from_text(Reading { ty: DataType::Utf8, meaning: Meaning::Long(1), strict: r.chance(50) }, expr(r, s, DataType::Utf8, d)),
        3..=4 => long(LongFn::FromF64(r.pick(&[0, 3])), vec![expr(r, s, DataType::Float64, d)]),
        5..=19 => long(LongFn::Of, vec![expr(r, s, DataType::Int64, d)]),
        20..=29 => long(r.pick(&[LongFn::Up(0), LongFn::Up(1), LongFn::Up(19), LongFn::UpTo(30)]), vec![long_expr(r, s, d)]),
        30..=35 => long(LongFn::Down(r.pick(&[0, 1, 20])), vec![long_expr(r, s, d)]),
        36..=37 => long(LongFn::Join, (0..4).map(|_| expr(r, s, DataType::Int64, d)).collect()),
        _ => long(r.pick(&[LongFn::Add, LongFn::Sub, LongFn::Mul]), vec![long_expr(r, s, d), long_expr(r, s, d)]),
    }
}

fn named(r: &mut Rng, s: &Schema, n: usize, p: &str) -> Vec<(String, Expr)> {
    (0..n).map(|i| { let t = r.pick(&TYPES); (format!("{p}{i}"), expr(r, s, t, 2)) }).collect()
}

fn schema_of(n: &Node, db: &Database) -> Schema {
    validate(n.clone().into_plan(db), db).expect("generator emits valid plans").output_schema().clone()
}

/// A decimal with many digits made from an i64, sometimes so large that a few of them overflow.
fn long_of(r: &mut Rng, e: Expr) -> Expr {
    let x = long(LongFn::Of, vec![e]);
    match r.below(4) {
        0 => long(LongFn::Up(r.below(39) as u8), vec![x]),
        1 => long(LongFn::UpTo(r.below(38) as u8), vec![x]),
        2 => long(LongFn::Add, vec![x.clone(), long(LongFn::Down(1), vec![x])]),
        _ => x,
    }
}

fn plan(r: &mut Rng, db: &Database) -> Node {
    let all = |t: &str| (0..db.table(t).unwrap().columns().len()).collect::<Vec<_>>();
    let mut n = scan("t", &all("t"));
    let mut joined = false;
    for step in 0..r.below(5) {
        let s = schema_of(&n, db);
        n = match r.below(12) {
            11 => {
                let column = |r: &mut Rng| r.below(s.fields.len());
                let partition: Vec<_> = (0..r.below(3)).map(|_| column(r)).collect();
                let order: Vec<_> = (0..r.below(3)).map(|_| SortKey { column: column(r), descending: r.chance(50), nulls_first: r.chance(50) }).collect();
                let by_i64 = matches!(&order[..], [k] if s.fields[k.column].ty == DataType::Int64);
                let funcs = (0..1 + r.below(3)).map(|i| {
                    let c = column(r);
                    let f = r.pick(AggFunc::ALL);
                    let f = if f == AggFunc::Sum && matches!(s.fields[c].ty, DataType::Bool | DataType::Utf8) { AggFunc::Max } else { f };
                    let edge = |r: &mut Rng, no: Edge| match r.pick(&[Edge::First, Edge::Last, Edge::Near(0), Edge::Near(-1), Edge::Near(2), Edge::Near(-3), Edge::Near(i64::MIN), Edge::Near(i64::MAX)]) {
                        e if e == no => Edge::Near(1),
                        e => e,
                    };
                    let mut frame = Frame { unit: r.pick(FrameUnit::ALL), from: edge(r, Edge::Last), to: edge(r, Edge::First) };
                    if frame.unit == FrameUnit::Range && !by_i64 {
                        frame.unit = FrameUnit::Groups;
                    }
                    let (func, arg) = match r.below(14) {
                        13 if s.fields[c].ty == DataType::Utf8 => (WindowFunc::Collect, Some(c)),
                        8 => (WindowFunc::Framed(r.pick(&[FrameFunc::First(false), FrameFunc::First(true), FrameFunc::Last(false), FrameFunc::Last(true)]), frame), Some(c)),
                        9 => (WindowFunc::Framed(FrameFunc::Nth(r.pick(&[1, 2, 5, u64::MAX])), frame), Some(c)),
                        10 if r.chance(20) => (WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Count), frame), None),
                        10..13 => (WindowFunc::Framed(FrameFunc::Aggregate(f), frame), Some(c)),
                        0 => (WindowFunc::RowNumber, None),
                        1 => (WindowFunc::Rank, None),
                        2 => (WindowFunc::DenseRank, None),
                        3 => (WindowFunc::Lag(r.pick(&[0, 1, 3, u64::MAX])), Some(c)),
                        4 => (WindowFunc::Lead(r.pick(&[0, 1, 3, u64::MAX])), Some(c)),
                        5 => (WindowFunc::Running(f), Some(c)),
                        6 if r.chance(20) => (WindowFunc::Aggregate(AggFunc::Count), None),
                        _ => (WindowFunc::Aggregate(f), Some(c)),
                    };
                    Windowed { name: format!("w{step}_{i}"), func, arg }
                }).collect();
                n.window(&partition, order, funcs)
            }
            10 => {
                // With a filtered or recomputed copy of itself, or with columns of `u`.
                let mut both = vec![n.clone()];
                for _ in 0..1 + r.below(2) {
                    let other = if r.chance(50) { n.clone().filter(expr(r, &s, DataType::Bool, 2)) } else { scan("u", &all("u")) };
                    let os = schema_of(&other, db);
                    let exprs = s.fields.iter().map(|f| (format!("o{}", f.name), expr(r, &os, f.ty, 1))).collect();
                    let project = os.fields.len() != s.fields.len() || r.chance(50) || other == scan("u", &all("u"));
                    both.push(if project { Node::Project { exprs, input: other.into() } } else { other });
                }
                Node::Union { inputs: both }
            }
            0..=2 => n.filter(expr(r, &s, DataType::Bool, 3)),
            3..=4 => {
                let k = 1 + r.below(3);
                Node::Project { exprs: named(r, &s, k, &format!("p{step}_")), input: n.into() }
            }
            5..=6 => {
                let k = r.below(3);
                let keys = named(r, &s, k, &format!("k{step}_"));
                let aggs = (0..1 + r.below(3)).map(|i| {
                    let func = match r.below(11) {
                        8 => AggFunc::LongSum,
                        9 => AggFunc::ArgMin,
                        10 => AggFunc::ArgMax,
                        0 => AggFunc::Squares,
                        1 => AggFunc::Quantile(Share { part: r.below(8) as i64, whole: 7, between: r.chance(50) }),
                        _ => r.pick(AggFunc::ALL),
                    };
                    let t = match func {
                        AggFunc::Quantile(s) if s.between => DataType::Float64,
                        AggFunc::Sum | AggFunc::Squares | AggFunc::Quantile(_) => r.pick(&TYPES[1..3]),
                        AggFunc::LongSum => DataType::Int64,
                        _ => r.pick(&TYPES),
                    };
                    let star = func == AggFunc::Count && r.chance(50);
                    let arg = (!star).then(|| expr(r, &s, t, 2));
                    let arg = if func == AggFunc::LongSum { arg.map(|e| long_of(r, e)) } else { arg };
                    let by = matches!(func, AggFunc::ArgMin | AggFunc::ArgMax).then(|| {
                        let t = r.pick(&TYPES);
                        expr(r, &s, t, 2)
                    });
                    Aggregate { by, ..agg(&format!("a{step}_{i}"), func, arg) }
                }).collect();
                Node::Aggregate { keys, aggs, input: n.into() }
            }
            7..=8 if !joined => {
                let mut right = scan("u", &all("u"));
                let rs = schema_of(&right, db);
                if r.chance(40) { right = right.filter(expr(r, &rs, DataType::Bool, 2)); }
                let both = Schema::new(s.fields.iter().chain(&rs.fields).cloned().collect());
                let pairs: Vec<_> = (0..s.fields.len())
                    .flat_map(|a| (0..rs.fields.len()).map(move |b| (a, b)))
                    .filter(|(a, b)| s.fields[*a].ty == rs.fields[*b].ty)
                    .collect();
                if pairs.is_empty() { continue; }
                joined = true;
                let on: Vec<_> = (0..1 + r.below(2)).map(|_| r.pick(&pairs)).collect();
                let kind = r.pick(JoinKind::ALL);
                let conditional = kind != JoinKind::Inner && r.chance(60);
                let condition = conditional.then(|| expr(r, &both, DataType::Bool, 2));
                n.join_as(kind, right, &on, condition)
            }
            _ => {
                let keys = (0..r.below(3)).map(|_| SortKey {
                    column: r.below(s.fields.len()), descending: r.chance(50), nulls_first: r.chance(50),
                }).collect();
                let sorted = n.sort(keys);
                if r.chance(50) { sorted.slice(r.pick(&[0, 0, 1, 7, 100]), r.below(20) as u64) } else { sorted }
            }
        };
    }
    n
}

/// The same tables with every utf8 column dictionary-encoded, worthwhile or not.
fn encoded(db: &Database) -> Database {
    let mut out = Database::default();
    for name in ["t", "u"] {
        let Some(t) = db.table(name) else { continue };
        let cols = t.columns().iter();
        let cols = cols.map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
        out.insert(name, Table::new(t.schema().clone(), cols.collect()).unwrap());
    }
    out
}

/// Stands for the file of a table.
struct Elsewhere(Table);

impl Source for Elsewhere {
    fn read(&self, _: usize, _: usize) -> Result<Column, LoadError> {
        panic!("the column is loaded")
    }
    fn bytes(&self, _: usize) -> usize {
        1
    }
    fn piece(&self, column: usize, rows: Range<usize>) -> Result<Column, LoadError> {
        let wide = rows.start / 65_536 % 2 == 1;
        let c = self.0.columns()[column].slice(rows).unwrap();
        // Pieces of a file are narrow if that is possible, each in a way of its own.
        let plain = c.widen().unwrap_or(c);
        Ok(if wide { plain } else { plain.narrow().unwrap_or(plain) })
    }
    fn dictionary(&self, column: usize) -> Result<Option<Dictionary>, LoadError> {
        Ok(self.0.columns()[column].dictionary().cloned())
    }
    fn zones(&self, column: usize) -> Result<Arc<Zones>, LoadError> {
        Ok(Arc::new(self.0.columns()[column].zones().clone()))
    }
}

/// The same tables, but without room for any column. Rows were removed from the middle, and the last ones
/// were added later.
fn streamed(db: &Database, r: &mut Rng) -> Database {
    let mut out = Database::default();
    out.set_room(0);
    for (name, t) in db.tables() {
        let (n, m) = (r.below(t.rows() + 1), r.below(t.rows() + 1));
        let part = |r: Range<usize>| t.select(if r.is_empty() { &[] } else { std::slice::from_ref(&r) }).unwrap();
        let mut file = part(0..n);
        file.append(&part(0..m)).unwrap();
        let tail = r.below(m + 1);
        file.append(&part(n..n + tail.min(t.rows() - n))).unwrap();
        let after = file.rows() - n - m;
        let mut one = Database::default();
        one.insert(name, file.moved_to(&(Arc::new(Elsewhere(file.clone())) as Arc<dyn Source>)));
        one.release(0);
        let mut file = one.remove(name).unwrap();
        if m > 0 {
            file.remove(std::slice::from_ref(&(n..n + m))).unwrap();
        }
        if n + after < t.rows() {
            file.append(&part(n + after..t.rows())).unwrap();
        }
        // Columns without any value count as loaded.
        assert!(file.rows() == t.rows() && (n + after == 0 || file.columns().iter().all(|c| !c.is_loaded())));
        out.insert(name, file);
    }
    out
}

fn agree(a: &Result<QueryResult, Error>, b: &Result<QueryResult, Error>) -> bool {
    match (a, b) {
        (Ok(a), Ok(b)) => a.same_as(b),
        // Which of several failing rows is reported first is unspecified.
        (Err(a), Err(b)) => {
            let data = |e: &Error| matches!(e, Error::Overflow | Error::DivisionByZero | Error::Unreadable(_));
            data(a) && data(b)
        }
        _ => false,
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// The rows of `collect`.
fn as_table(v: &ValidatedPlan, db: &Database, o: VectorOptions, limits: Limits, room: Room) -> Result<QueryResult, Error> {
    let t = collect(v, db, o, limits, room, &Cancel::new())?;
    t.load()?;
    let rows = (0..t.rows()).map(|r| t.columns().iter().map(|c| c.get(r)).collect()).collect();
    Ok(QueryResult { schema: t.schema().clone(), rows, ordered: matches!(v.root(), Node::Sort { .. } | Node::Limit { .. }) })
}

fn campaign(part: u64) {
    let (seed, cases) = (env("JSSDB_SEED", 1), env("JSSDB_CASES", 5_000));
    let base = VectorOptions::default();
    let backends = [
        ("simd", base),
        ("portable/1 thread", VectorOptions::portable().with_threads(1)),
        ("batch 64/3 threads", base.with_batch(64).with_threads(3)),
        ("temporary files", base.with_threads(2).with_spill(0)),
        ("temporary files, some in memory", base.with_batch(64).with_threads(1).with_spill(3_000)),
    ];
    let (mut ok, mut failed, mut non_empty, mut with_codes) = (0u64, 0u64, 0u64, 0u64);
    for case in 0..cases {
        let id = seed << 40 | part << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        db.insert("t", table(&mut r, "t"));
        db.insert("u", table(&mut r, "u"));
        let p = plan(&mut r, &db).into_plan(&db);
        // Printed forms are canonical, so they also compare NaN literals.
        assert_eq!(print(&parse(&print(&p)).unwrap()), print(&p));
        assert_eq!(print(&decode(&encode(&p)).unwrap()), print(&p));
        let v = validate(p.clone(), &db).unwrap();
        let limits = Limits::default();
        let want = execute(&v, &db, Backend::Reference, limits);
        match &want {
            Ok(q) => { ok += 1; non_empty += u64::from(!q.rows.is_empty()); }
            Err(_) => failed += 1,
        }
        let coded = encoded(&db);
        let got = execute(&v, &coded, Backend::Reference, limits);
        assert!(agree(&want, &got), "case {id}\n{}\nwant {want:?}\ngot {got:?}", print(&p));
        let in_pieces = [streamed(&db, &mut r), streamed(&coded, &mut r)];
        for (name, o) in backends {
            for db in &in_pieces {
                let got = execute(&v, db, Backend::Vectorized(o), limits);
                assert!(agree(&want, &got), "case {id} on {name}, in pieces\n{}\nwant {want:?}\ngot {got:?}", print(&p));
            }
            let got = execute(&v, &coded, Backend::Vectorized(o), limits);
            assert!(agree(&want, &got), "case {id} on {name}, encoded\n{}\nwant {want:?}\ngot {got:?}", print(&p));
            let room = Room { bytes: r.pick(&[0, 200, usize::MAX]), dir: None };
            let got = as_table(&v, &coded, o, limits, room);
            assert!(agree(&want, &got), "case {id} on {name}, as a table\n{}\nwant {want:?}\ngot {got:?}", print(&p));
            let got = execute(&v, &db, Backend::Vectorized(o), limits);
            assert!(agree(&want, &got), "case {id} on {name}\n{}\nwant {want:?}\ngot {got:?}", print(&p));
        }
        // From now on, text columns with few values have codes next to them.
        for c in db.tables().flat_map(|(_, t)| t.columns()) {
            c.code_text(2, usize::MAX, &Cancel::new()).unwrap();
        }
        // Queries choose the columns for which they use codes. In half of the cases all are read that way.
        let all: Vec<_> = db.tables().flat_map(|(n, t)| (0..t.columns().len()).map(move |c| (n, c))).collect();
        let all = if case % 2 == 0 { db.with_codes(&all) } else { None };
        with_codes += u64::from(all.is_some());
        for (name, o) in backends {
            let got = execute(&v, all.as_ref().unwrap_or(&db), Backend::Vectorized(o), limits);
            assert!(agree(&want, &got), "case {id} on {name}, with codes\n{}\nwant {want:?}\ngot {got:?}", print(&p));
        }
    }
    println!("part {part}: {cases} plans, {ok} succeeded ({non_empty} non-empty), {failed} raised errors, {with_codes} read codes");
    // Guard against a generator that only produces trivial cases.
    assert!(non_empty * 2 > cases && failed > 0 && with_codes * 4 > cases);
}

// Independent parts, so the test runner executes them in parallel.
#[test] fn random_plans_0() { campaign(0) }
#[test] fn random_plans_1() { campaign(1) }
#[test] fn random_plans_2() { campaign(2) }
#[test] fn random_plans_3() { campaign(3) }

/// Keys that become one number: from bounds, dictionaries, literals and small plain columns,
/// also through joins and unions, with few and with many possible values.
#[test]
fn packed_keys_match_reference() {
    const ROWS: i64 = 90_000;
    let mut r = Rng(11);
    let field = |name: &str, ty, nullable| Field::new(name, ty, nullable);
    let mut rows = |n: i64, texts: i64, first: i64| -> Vec<Vec<Value>> {
        (0..n).map(|i| {
            let mut maybe = |v| if r.chance(3) { Value::Null } else { v };
            vec![
                maybe(Value::Utf8(format!("p{}", i * 7919 % texts + first))), maybe(Value::Int64(i % 13 + 202_601)),
                maybe(Value::Bool(i % 7 == 0)), maybe(Value::Int64(if i % 3 == 0 { i64::MAX } else { -(i64::MAX / 2) - i % 5 })),
                maybe(Value::Float64([0.0, -0.0, f64::NAN, -1.5, f64::INFINITY][(i / 11 % 5) as usize])), Value::Int64(i),
            ]
        }).collect()
    };
    let fields = |p: &str| vec![
        field(&format!("{p}s"), DataType::Utf8, true), field(&format!("{p}m"), DataType::Int64, true),
        field(&format!("{p}b"), DataType::Bool, true), field(&format!("{p}v"), DataType::Int64, true),
        field(&format!("{p}x"), DataType::Float64, true), field(&format!("{p}i"), DataType::Int64, false),
    ];
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields("t"), &rows(ROWS, 400, 0)).unwrap());
    // Shares some texts with `t`.
    db.insert("u", Table::from_rows(fields("u"), &rows(300, 300, 200)).unwrap());
    db.insert("e", Table::from_rows(fields("e"), &[]).unwrap());
    let all = |t: &str| scan(t, &[0, 1, 2, 3, 4, 5]);
    // Sums leave the range of i64 on the way, and end within it or do not.
    let aggs = || vec![
        agg("a1", AggFunc::Count, None), agg("a2", AggFunc::Count, Some(col(3))), agg("a3", AggFunc::Min, Some(col(3))),
        agg("a4", AggFunc::Max, Some(col(4))), agg("a5", AggFunc::Min, Some(col(4))), agg("a6", AggFunc::Max, Some(col(0))),
    ];
    let sum = |keys| (keys, vec![agg("a7", AggFunc::Sum, Some(col(3)))]);
    let empty = || vec![("s", null(DataType::Utf8)), ("m", null(DataType::Int64)), ("b", col(2)), ("v", col(3)), ("x", col(4)), ("i", col(5))];
    let named = || vec![("s", Expr::Literal(DataType::Utf8, Value::Utf8("p7x".into()))), ("m", int(7)), ("b", col(2)), ("v", col(3)), ("x", col(4)), ("i", col(5))];
    let union = || Node::Union { inputs: vec![all("t"), all("e"), all("u"), all("u").project(empty()), all("u").project(named())] };
    let joined = |kind| union().join_as(kind, all("u"), &[(0, 0)], None);
    let text = || if_else(cmp(CmpOp::Lt, col(5), int(1000)), col(0), Expr::Literal(DataType::Utf8, Value::Utf8("rest".into())));
    let mut plans = vec![];
    for input in [all("t"), union(), union().filter(cmp(CmpOp::Ge, col(5), int(100)))] {
        plans.push(input.clone().aggregate(vec![("s", col(0)), ("m", col(1)), ("b", col(2))], aggs()));
        plans.push(input.clone().aggregate(vec![("s", col(0))], aggs()));
        plans.push(input.clone().aggregate(vec![("m", col(1))], aggs()));
        plans.push(input.clone().aggregate(vec![("m", date_part(DatePart::MonthStart, col(1))), ("d", date_part(DatePart::Day, col(1)))], aggs()));
        plans.push(input.clone().aggregate(vec![("c", text()), ("b", col(2))], aggs()));
        // Many possible values, with rows scattered by range and by hash.
        plans.push(input.clone().aggregate(vec![("i", col(5)), ("b", col(2))], aggs()));
        plans.push(input.clone().aggregate(vec![("i", col(5)), ("m", col(1)), ("s", col(0))], aggs()));
        // One of the keys cannot be numbered.
        plans.push(input.clone().aggregate(vec![("x", col(4)), ("s", col(0)), ("m", col(1))], aggs()));
        for div in [1, 4] {
            let (keys, sums) = sum(vec![("m", col(1)), ("k", arith(ArithOp::Div, col(5), int(div)))]);
            plans.push(input.clone().aggregate(keys, sums));
        }
        let (keys, sums) = sum(vec![("b", col(2))]);
        plans.push(input.aggregate(keys, sums));
    }
    for kind in [JoinKind::Inner, JoinKind::Left] {
        plans.push(joined(kind).aggregate(vec![("s", col(6)), ("m", col(1)), ("n", col(7))], aggs()));
    }
    plans.push(joined(JoinKind::Semi).aggregate(vec![("s", col(0))], aggs()));
    // What was unpacked is grouped again.
    let twice = union().aggregate(vec![("s", col(0)), ("m", col(1))], aggs());
    plans.push(twice.aggregate(vec![("again", col(0))], vec![agg("total", AggFunc::Sum, Some(col(2)))]));
    let mut coded = Database::default();
    for name in ["t", "u", "e"] {
        let t = db.table(name).unwrap();
        let cols = t.columns().iter().map(|c| c.dictionary_encode(usize::MAX).or_else(|| c.narrow()).unwrap_or_else(|| c.clone()));
        coded.insert(name, Table::new(t.schema().clone(), cols.collect()).unwrap());
    }
    let (mut ok, mut failed) = (0, 0);
    for p in plans {
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        *(if want.is_ok() { &mut ok } else { &mut failed }) += 1;
        for (db, threads, batch) in [(&db, 4, 2048), (&coded, 1, 2048), (&coded, 4, 2048), (&coded, 3, 64)] {
            let o = VectorOptions::default().with_threads(threads).with_batch(batch);
            let got = execute(&v, db, Backend::Vectorized(o), Limits::default());
            assert!(agree(&want, &got), "{threads} threads, batch {batch}:\n{}", print(v.plan()));
        }
    }
    assert!(ok > 20 && failed > 0, "{ok} succeeded, {failed} raised errors");
}

/// Sums that are added up in lanes: small and large integers, floats of like and of very different sizes, with NULL and
/// NaN, in few groups and in the most that take this way.
#[test]
fn sums_of_few_groups_match_reference() {
    const ROWS: usize = 150_000;
    let mut r = Rng(5);
    let (int_type, float_type) = (DataType::Int64, DataType::Float64);
    let fields = vec![
        Field::new("one", int_type, false), Field::new("few", int_type, true), Field::new("many", int_type, false), Field::new("row", int_type, false),
        Field::new("small", int_type, false), Field::new("large", int_type, true), Field::new("price", float_type, false), Field::new("maybe", float_type, true),
        Field::new("any", float_type, false), Field::new("grows", float_type, true), Field::new("odd", float_type, true), Field::new("tiny", float_type, false),
        Field::new("edge", int_type, false),
    ];
    let rows: Vec<Vec<Value>> = (0..ROWS).map(|i| {
        let mut maybe = |v: Value| if r.chance(10) { Value::Null } else { v };
        let few = maybe(Value::Int64(i as i64 % 7));
        let gone = maybe(Value::Float64(0.0)).is_null();
        // In one part of the table they do not fit the lanes.
        let middle = (70_000..71_000).contains(&i);
        let large = if middle { r.next() as i64 >> 4 } else { r.next() as i64 >> 17 };
        let odd = if middle { r.pick(&[f64::NAN, f64::INFINITY, -0.0, 5e-324, 1e300]) } else { r.below(1000) as f64 / 8.0 };
        let any = f64::from_bits((r.next() % (40 << 52) + (1000 << 52)) | (r.next() & 1 << 63));
        vec![
            Value::Int64(3), few, Value::Int64(r.below(4094) as i64), Value::Int64(i as i64),
            Value::Int64(r.below(200) as i64 - 50), if gone { Value::Null } else { Value::Int64(large) },
            Value::Float64(r.below(1_000_000) as f64 / 100.0), if gone { Value::Null } else { Value::Float64(r.below(90) as f64 / 10.0 - 4.0) },
            Value::Float64(any), if gone { Value::Null } else { Value::Float64(1.1f64.powi((i / 1000) as i32) * 0.3) },
            if gone { Value::Null } else { Value::Float64(odd) }, Value::Float64(-1e-300 * r.below(9) as f64),
            Value::Int64(if i % 2 == 0 { (1 << 48) - 1 } else { -(1 << 48) }),
        ]
    }).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let all = || scan("t", &(0..13).collect::<Vec<_>>());
    let sum = |c: usize| agg(&format!("s{c}"), AggFunc::Sum, Some(col(c)));
    let count = |c: usize| agg(&format!("n{c}"), AggFunc::Count, Some(col(c)));
    let mut every: Vec<_> = (4..13).map(sum).collect();
    every.extend([count(7), count(4), agg("rows", AggFunc::Count, None), agg("c", AggFunc::Sum, Some(int(2)))]);
    every.push(agg("none", AggFunc::Sum, Some(null(float_type))));
    every.push(agg("e", AggFunc::Sum, Some(arith(ArithOp::Mul, col(6), float(-0.1)))));
    every.push(agg("i", AggFunc::Sum, Some(arith(ArithOp::Add, col(5), col(4)))));
    let mut sets = vec![every, vec![sum(6)], vec![sum(4), sum(6)], vec![sum(8)], vec![sum(9)], vec![sum(10)], vec![sum(12), sum(5)], vec![count(5)]];
    // One more than what is known there.
    sets.push(vec![sum(6), agg("lo", AggFunc::Min, Some(col(6)))]);
    let parity = || cmp(CmpOp::Ne, arith(ArithOp::Mul, arith(ArithOp::Div, col(3), int(3)), int(3)), col(3));
    let mut plans = vec![];
    for aggs in sets {
        for key in [0, 1, 2] {
            plans.push(all().aggregate(vec![("k", col(key))], aggs.clone()));
        }
        plans.push(all().filter(parity()).aggregate(vec![("a", col(0)), ("b", col(1))], aggs.clone()));
        plans.push(all().filter(cmp(CmpOp::Ge, col(3), int(149_000))).aggregate(vec![("k", col(1))], aggs));
    }
    let coded = encoded(&db);
    let (plain, codes) = (streamed(&db, &mut Rng(3)), streamed(&coded, &mut Rng(4)));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || while let Some(p) = plans.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
        let v = validate(p.clone().into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        for (db, threads, batch, portable) in [(&db, 1, 2048, false), (&coded, 4, 2048, false), (&plain, 2, 500, true), (&codes, 3, 100_000, false), (&codes, 1, 2048, true)] {
            let o = if portable { VectorOptions::portable() } else { VectorOptions::default() };
            let got = execute(&v, db, Backend::Vectorized(o.with_threads(threads).with_batch(batch)), Limits::default());
            assert!(agree(&want, &got), "{threads} threads, batch {batch}:\n{}", print(v.plan()));
        }
    };
    std::thread::scope(|s| (0..4).for_each(|_| drop(s.spawn(work))));
}

/// Large enough that several workers really claim morsels.
#[test]
fn thread_count_never_changes_results() {
    let mut r = Rng(99);
    let fields = vec![Field::new("k", DataType::Int64, true), Field::new("x", DataType::Float64, true)];
    let rows: Vec<Vec<Value>> = (0..300_000).map(|_| {
        let k = if r.chance(5) { Value::Null } else { Value::Int64(r.below(500) as i64) };
        let x = (r.next() as i64 as f64) * 2f64.powi(r.below(200) as i32 - 100);
        vec![k, if r.chance(5) { Value::Null } else { Value::Float64(x) }]
    }).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let aggs = || vec![
        agg("s", AggFunc::Sum, Some(col(1))), agg("n", AggFunc::Count, Some(col(1))),
        agg("lo", AggFunc::Min, Some(col(1))), agg("hi", AggFunc::Max, Some(col(1))),
    ];
    let shifted = || arith(ArithOp::Mul, col(0), int(1 << 40));
    for keys in [vec![], vec![("k", col(0))], vec![("k", shifted())], vec![("k", to_f64(col(0)))]] {
        let p = validate(scan("t", &[0, 1]).aggregate(keys, aggs()).into_plan(&db), &db).unwrap();
        let want = execute(&p, &db, Backend::Reference, Limits::default()).unwrap();
        for threads in [1, 2, 7, 24] {
            let o = VectorOptions::default().with_batch(256).with_threads(threads);
            let got = execute(&p, &db, Backend::Vectorized(o), Limits::default()).unwrap();
            assert!(want.same_as(&got), "{threads} threads");
        }
    }
}

/// Paths that only large inputs reach: partitioned merges, zone pruning over
/// several zones, bounded top-N, and dense as well as sparse join keys.
#[test]
fn large_input_paths_match_reference() {
    const ROWS: i64 = 200_000;
    let mut r = Rng(7);
    let fields = vec![
        Field::new("id", DataType::Int64, false), Field::new("k", DataType::Int64, true),
        Field::new("s", DataType::Utf8, false), Field::new("x", DataType::Float64, true),
        Field::new("wide", DataType::Int64, true),
    ];
    let rows: Vec<Vec<Value>> = (0..ROWS).map(|i| {
        let k = r.below(60_000) as i64;
        // One zone holds nothing but NULL and NaN.
        let x = if (65_536..131_072).contains(&i) {
            if r.chance(50) { Value::Null } else { Value::Float64(f64::NAN) }
        } else { Value::Float64(i as f64 / 8.0) };
        let wide = if r.chance(3) { Value::Null } else { Value::Int64(r.below(150_000) as i64 - 70_000) };
        vec![Value::Int64(i), if k == 0 { Value::Null } else { Value::Int64(k) }, Value::Utf8(format!("s{k}")), x, wide]
    }).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let count = || vec![agg("n", AggFunc::Count, None), agg("hi", AggFunc::Max, Some(col(0)))];
    let all = || scan("t", &[0, 1, 2, 3, 4]);
    let mut plans = vec![
        all().aggregate(vec![("k", col(1))], count()),
        all().aggregate(vec![("k", arith(ArithOp::Mul, col(1), int(1 << 30)))], count()),
        all().aggregate(vec![("s", col(2))], count()),
        all().aggregate(vec![("s", col(2)), ("k", col(1))], count()),
        all().sort(vec![SortKey { column: 1, descending: true, nulls_first: false }]).limit(50),
        all().sort(vec![SortKey { column: 1, descending: false, nulls_first: true }]).limit(50),
        all().sort(vec![SortKey { column: 3, descending: true, nulls_first: true }]).limit(0),
        // An error in a zone that pruning would otherwise skip.
        all().filter(and(
            cmp(CmpOp::Lt, col(0), int(10)),
            cmp(CmpOp::Gt, arith(ArithOp::Div, int(1), arith(ArithOp::Sub, col(0), int(150_000))), int(5)),
        )),
    ];
    // Many groups per worker: scattering by range, and adaptively by hash.
    let every = || vec![
        agg("n", AggFunc::Count, None), agg("m", AggFunc::Count, Some(col(3))),
        agg("s", AggFunc::Sum, Some(col(0))), agg("f", AggFunc::Sum, Some(col(3))),
        agg("lo", AggFunc::Min, Some(col(2))), agg("c", AggFunc::Sum, Some(int(2))),
    ];
    let odd = || cmp(CmpOp::Ne, arith(ArithOp::Div, col(0), int(3)), int(5));
    plans.push(all().aggregate(vec![("w", col(4))], every()));
    plans.push(all().filter(odd()).aggregate(vec![("w", col(4))], every()));
    plans.push(all().aggregate(vec![("w", arith(ArithOp::Mul, col(4), int(1 << 30)))], every()));
    plans.push(all().aggregate(vec![("w", to_f64(col(4))), ("b", odd())], every()));
    plans.push(all().aggregate(vec![("i", col(0))], every()));
    plans.push(all().sort(vec![SortKey { column: 4, descending: true, nulls_first: true }]));
    // Full sorts: by text, above the row count that top-N handles, with few distinct
    // rows, and as input of another operator.
    let key = |column, descending| SortKey { column, descending, nulls_first: descending };
    plans.push(all().sort(vec![key(2, false), key(3, true)]).limit(15_000));
    for (skip, count) in [(9_990, 10), (9_995, 10), (30_000, 25_000), (0, u64::MAX), (u64::MAX, u64::MAX), (5, 0)] {
        plans.push(all().sort(vec![key(2, false), key(3, true)]).slice(skip, count));
        plans.push(all().sort(vec![key(3, true)]).slice(skip, count).aggregate(vec![], every()));
    }
    plans.push(all().project(vec![("b", odd()), ("n", is_null(col(3)))]).sort(vec![key(0, true)]));
    // The first rows, when most of the table need not be read for them. Its order is that of the first column.
    for (column, descending, nulls_first) in (0..5).flat_map(|c| [(c, true, true), (c, true, false), (c, false, true), (c, false, false)]) {
        let first = |n: Node, column| n.sort(vec![SortKey { column, descending, nulls_first }, key(0, true)]).slice(2, 5);
        plans.push(first(all(), column));
        plans.push(first(all().filter(cmp(CmpOp::Gt, col(4), int(70_000))), column));
        plans.push(first(all().filter(odd()), column));
        let named = || vec![("other", col(0)), ("key", col(column)), ("half", to_f64(col(4))), ("s", col(2))];
        plans.push(first(all().project(named()).filter(cmp(CmpOp::Ne, col(2), float(3.0))), 1));
        plans.push(first(Node::Union { inputs: vec![all().filter(cmp(CmpOp::Lt, col(0), int(70_000))), all()] }, column));
        // This fails in one row that is none of the first.
        let mut wrong = named();
        wrong.push(("e", arith(ArithOp::Div, int(1), arith(ArithOp::Sub, col(0), int(100_000)))));
        plans.push(first(all().project(wrong), 1));
    }
    plans.push(all().sort(vec![key(3, true)]).limit(70_000).aggregate(vec![("k", col(1))], every()));
    for &op in CmpOp::ALL {
        for c in [-1, 0, 65_535, 65_536, 131_072, ROWS - 1, ROWS] {
            plans.push(all().filter(cmp(op, col(0), int(c))).aggregate(vec![], count()));
        }
        for c in [0.0, 8192.0, 16_384.0, f64::INFINITY, f64::NAN] {
            plans.push(all().filter(cmp(op, float(c), col(3))).aggregate(vec![], count()));
        }
    }
    let coded = encoded(&db);
    let results = |db: &Database, b| plans.iter().map(|p| {
        let v = validate(p.clone().into_plan(db), db).unwrap();
        execute(&v, db, b, Limits::default())
    }).collect::<Vec<_>>();
    std::thread::scope(|s| {
        let want = s.spawn(|| results(&db, Backend::Reference));
        let in_pieces = [streamed(&db, &mut Rng(1)), streamed(&coded, &mut Rng(2))];
        let [plain, codes] = &in_pieces;
        let runs = [
            (1, 2048, &db), (8, 2048, &db), (24, 256, &coded), (3, 100_000, &db), (1, 2048, &coded),
            (4, 2048, plain), (4, 2048, codes), (3, 100_000, codes),
        ];
        let got: Vec<_> = runs.map(|(threads, batch, db)| {
            results(db, Backend::Vectorized(VectorOptions::default().with_threads(threads).with_batch(batch)))
        }).into();
        let want = want.join().unwrap();
        assert!(want[7].is_err());
        let spilled = [(3, 0, &db), (4, 200_000, codes), (1, 3_000_000, plain)].map(|(threads, share, db)| {
            results(db, Backend::Vectorized(VectorOptions::default().with_threads(threads).with_spill(share)))
        });
        for got in got.iter().chain(&spilled) {
            for (i, (a, b)) in want.iter().zip(got).enumerate() {
                assert!(agree(a, b), "plan {i}: {}", print(&plans[i].clone().into_plan(&db)));
            }
        }
    });

    // The range of the keys promises many groups, so rows are scattered at once. That
    // needs 3 MiB or more, but there are only two groups: workers fall back.
    let rows2: Vec<_> = (0..ROWS).map(|i| vec![Value::Int64(i % 2 * ROWS), Value::Int64(i)]).collect();
    let fields = vec![Field::new("g", DataType::Int64, false), Field::new("i", DataType::Int64, false)];
    db.insert("two", Table::from_rows(fields, &rows2).unwrap());
    let sum = vec![agg("s", AggFunc::Sum, Some(col(1)))];
    let v = validate(scan("two", &[0, 1]).aggregate(vec![("g", col(0))], sum).into_plan(&db), &db).unwrap();
    let options = VectorOptions::default().with_threads(8).with_batch(256);
    let want = execute(&v, &db, Backend::Vectorized(options.with_threads(1)), Limits::default()).unwrap();
    for tight in [1 << 20, 2 << 20, 4 << 20] {
        assert!(want.same_as(&execute(&v, &db, Backend::Vectorized(options), Limits { max_bytes: tight }).unwrap()));
    }

    // Joins against a hash-map model: the reference is quadratic.
    let mut model = std::collections::HashMap::<i64, i64>::new();
    for row in &rows[..50_000] {
        if let Value::Int64(k) = row[1] { *model.entry(k).or_default() += 1; }
    }
    let pairs: i64 = rows.iter().filter_map(|r| if let Value::Int64(k) = r[1] { model.get(&k) } else { None }).sum();
    for scale in [1, 1 << 40] {
        let side = |id: &str, k: &str| {
            let keys = vec![(id, col(0)), (k, arith(ArithOp::Mul, col(1), int(scale)))];
            all().project(keys)
        };
        let right = all().filter(cmp(CmpOp::Lt, col(0), int(50_000)))
            .project(vec![("rid", col(0)), ("rk", arith(ArithOp::Mul, col(1), int(scale)))]);
        let p = side("id", "k").join(right, &[(1, 1)]).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
        let v = validate(p.into_plan(&db), &db).unwrap();
        let got = execute(&v, &db, Backend::Vectorized(VectorOptions::default()), Limits::default()).unwrap();
        assert_eq!(got.rows, vec![vec![Value::Int64(pairs)]]);
    }
}

/// Text that queries group by for long gets codes, wherever in the plan the grouping is, unless it is also read in a
/// way that is slower with them. Results stay the same.
#[test]
fn text_gets_codes_after_long_groupings() {
    const ROWS: i64 = 120_000;
    const TOO_LITTLE: usize = 8;
    let like = |e| Expr::Text(TextFn::Like(Arc::new(Like::new("%77%"))), Box::new(e));
    let fields = || vec![Field::new("s", DataType::Utf8, true), Field::new("t", DataType::Utf8, false), Field::new("n", DataType::Int64, false)];
    let row = |i: i64| {
        let s = if i % 11 == 0 { Value::Null } else { Value::Utf8(format!("text {}", i * 7919 % 50_000)) };
        vec![s, Value::Utf8(format!("{}", i % 40_000)), Value::Int64(i)]
    };
    let rows: Vec<_> = (0..ROWS).map(row).collect();
    let table = Table::from_rows(fields(), &rows).unwrap();
    let all = || scan("t", &[2, 0, 1]);
    let n = || vec![agg("n", AggFunc::Count, None), agg("hi", AggFunc::Max, Some(col(0)))];
    let renamed = || all().project(vec![("x", col(2)), ("y", col(1))]).filter(cmp(CmpOp::Ne, col(1), text("text 7")));
    let plans = [
        (all().aggregate(vec![("s", col(1))], n()), [true, false]),
        (renamed().aggregate(vec![("y", col(1))], vec![agg("n", AggFunc::Count, None)]).sort(vec![SortKey { column: 1, descending: true, nulls_first: false }]).limit(9), [true, false]),
        (all().aggregate(vec![("s", col(1)), ("t", col(2))], vec![]).aggregate(vec![("t", col(1))], vec![agg("n", AggFunc::Count, None)]), [true, true]),
        (Node::Union { inputs: vec![renamed(), renamed()] }.aggregate(vec![("x", col(0))], vec![agg("n", AggFunc::Count, None)]), [false, true]),
        // The text of a group may also be sorted by.
        (all().aggregate(vec![("s", col(1))], n()).sort(vec![SortKey { column: 0, descending: false, nulls_first: false }]).limit(9), [true, false]),
        // One of the columns, or the only one, is searched, compared with another, joined by or asked for its largest text.
        (all().filter(like(col(1))).aggregate(vec![("s", col(1)), ("t", col(2))], vec![]), [false, true]),
        (all().aggregate(vec![("s", col(1))], n()).filter(like(col(0))), [false, false]),
        (all().filter(cmp(CmpOp::Lt, col(1), col(2))).aggregate(vec![("s", col(1))], n()), [false, false]),
        (all().aggregate(vec![("s", col(1))], vec![agg("hi", AggFunc::Max, Some(col(2)))]), [true, false]),
        (all().aggregate(vec![("t", col(2))], vec![agg("n", AggFunc::Count, Some(col(1))), agg("hi", AggFunc::Max, Some(col(2)))]), [false, false]),
        (all().aggregate(vec![], n()), [false, false]),
        (all().sort(vec![SortKey { column: 1, descending: false, nulls_first: true }]).limit(20), [false, false]),
    ];
    for (p, want_codes) in plans {
        let mut db = Database::default();
        db.insert("t", Table::new(table.schema().clone(), table.columns().iter().map(|c| c.piece(0..c.len()).unwrap()).collect()).unwrap());
        let v = validate(p.into_plan(&db), &db).unwrap();
        let run = |db: &Database| execute(&v, db, Backend::Vectorized(VectorOptions::default().with_threads(3)), Limits::default()).unwrap();
        let limited = |db: &Database, mib: usize, seconds| {
            let o = Backend::Vectorized(VectorOptions::default().with_threads(3));
            let cancel = Cancel::new().with_timeout(std::time::Duration::from_secs(seconds));
            execute_with(&v, db, o, Limits { max_bytes: mib << 20 }, &cancel)
        };
        let before = run(&db);
        let codes = |db: &Database| [0, 1].map(|c| db.table("t").unwrap().columns()[c].coded().is_some());
        assert_eq!(codes(&db), [false; 2]);
        db.table("t").unwrap().columns()[..2].iter().for_each(|c| c.grouped_for(std::time::Duration::from_secs(60)));
        // Not if there is too little room.
        db.set_room(4 << 20);
        assert!(before.same_as(&run(&db)));
        assert_eq!(codes(&db), [false; 2]);
        db.set_room(usize::MAX);
        // Nor if the time left might not suffice for a query of 60 seconds after it, or if there is too little memory on the way.
        assert!(before.same_as(&limited(&db, 2048, 110).unwrap()));
        assert_eq!(codes(&db), [false; 2]);
        match limited(&db, TOO_LITTLE, 1000) {
            Ok(got) => assert!(before.same_as(&got)),
            // The query itself may be refused, with or without that try: what it needs depends on how its workers take turns.
            Err(Error::ResourceLimit(m)) => assert!(m.starts_with("the query needs more than"), "{m}"),
            Err(e) => panic!("{e}"),
        }
        assert_eq!(codes(&db), [false; 2]);
        // That was a try, if any.
        db.table("t").unwrap().columns()[..2].iter().for_each(|c| c.grouped_for(std::time::Duration::from_secs(60)));
        assert!(before.same_as(&limited(&db, 2048, 1000).unwrap()));
        assert_eq!(codes(&db), want_codes, "{}", print(v.plan()));
        assert!(before.same_as(&run(&db)));
    }
}

/// Hardly any text comes twice, so workers scatter rows, and with less memory use temporary files. Texts are copied if
/// they are short, and begin or end so in some of the inputs.
#[test]
fn many_different_texts_match_reference() {
    const ROWS: i64 = 200_000;
    let mut r = Rng(11);
    let fields = vec![Field::new("a", DataType::Utf8, true), Field::new("b", DataType::Utf8, false), Field::new("n", DataType::Int64, false)];
    let rows: Vec<Vec<Value>> = (0..ROWS).map(|i| {
        let i = if r.chance(5) { i / 2 } else { i };
        let a = match i {
            _ if r.chance(2) => Value::Null,
            0..100_000 => Value::Utf8(format!("ä{i}")),
            _ => Value::Utf8(format!("{i} with much more text than would be copied")),
        };
        vec![a, Value::Utf8(if i % 3 == 0 { String::new() } else { format!("{}", i / 7) }), Value::Int64(i)]
    }).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let all = || scan("t", &[0, 1, 2]);
    let aggs = || vec![agg("n", AggFunc::Count, None), agg("s", AggFunc::Sum, Some(col(2))), agg("lo", AggFunc::Min, Some(col(1)))];
    let key = |column, descending| SortKey { column, descending, nulls_first: descending };
    let plans = [
        all().aggregate(vec![("a", col(0))], aggs()),
        all().aggregate(vec![("a", col(0)), ("b", col(1))], aggs()).sort(vec![key(2, true), key(0, false)]).limit(7),
        all().aggregate(vec![("b", col(1)), ("i", col(2))], aggs()).sort(vec![key(0, true), key(1, false)]).limit(20_000),
        all().filter(cmp(CmpOp::Lt, col(2), int(50_000))).project(vec![("k", col(0))]).join(all(), &[(0, 0)]).aggregate(vec![("b", col(2))], vec![agg("n", AggFunc::Count, None)]),
        all().sort(vec![key(1, true), key(0, true)]).slice(3, 9),
    ];
    let pieces = streamed(&db, &mut Rng(3));
    for p in plans {
        let v = validate(p.clone().into_plan(&db), &db).unwrap();
        // The reference joins every row with every other one.
        let backend = if print(v.plan()).contains("join") { Backend::Vectorized(VectorOptions::portable().with_threads(1)) } else { Backend::Reference };
        let want = execute(&v, &db, backend, Limits::default()).unwrap();
        for (db, threads, mib) in [(&db, 1, 2048), (&db, 4, 2048), (&db, 4, 48), (&pieces, 4, 2048), (&pieces, 4, 48), (&pieces, 1, 48)] {
            let options = VectorOptions::default().with_threads(threads);
            let got = execute(&v, db, Backend::Vectorized(options), Limits { max_bytes: mib << 20 });
            let got = got.unwrap_or_else(|e| panic!("{e} with {mib} MiB, {threads} threads: {}", print(&p.clone().into_plan(db))));
            assert!(want.same_as(&got), "{mib} MiB, {threads} threads: {}", print(&p.clone().into_plan(db)));
        }
    }
}

/// Enough rows that workers estimate how many groups there will be, and go to temporary files at once if these would not fit.
/// Keys that come in order or far fewer than their range suggests mislead them, which must not change the results.
#[test]
fn many_repeated_keys_match_reference() {
    const ROWS: i64 = 1_200_000;
    let fields = vec![
        Field::new("k", DataType::Int64, true), Field::new("sorted", DataType::Int64, false), Field::new("few", DataType::Int64, false),
        Field::new("far", DataType::Int64, false), Field::new("x", DataType::Float64, false),
    ];
    let mut r = Rng(5);
    let rows: Vec<Vec<Value>> = (0..ROWS).map(|i| {
        let k = r.below(150_000) as i64;
        let few = if i % 200_000 == 0 { i } else { k % 1000 };
        let k = if k == 7 { Value::Null } else { Value::Int64(k) };
        vec![k, Value::Int64(i / 9), Value::Int64(few), Value::Int64((i * 7919 % 90_000) << 30), Value::Float64(i as f64 / 8.0)]
    }).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let pieces = streamed(&db, &mut Rng(4));
    for key in 0..4 {
        let aggs = vec![agg("n", AggFunc::Count, None), agg("s", AggFunc::Sum, Some(col(1)))];
        let p = scan("t", &[key, 4]).aggregate(vec![("k", col(0))], aggs);
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default()).unwrap();
        // The result itself takes most of the smaller limits.
        for (db, threads, mib) in [(&db, 4, 2048), (&db, 4, 40), (&pieces, 4, 56), (&pieces, 2, 40)] {
            let got = execute(&v, db, Backend::Vectorized(VectorOptions::default().with_threads(threads)), Limits { max_bytes: mib << 20 });
            assert!(want.same_as(&got.unwrap_or_else(|e| panic!("{e} with {mib} MiB, key {key}"))), "{mib} MiB, {threads} threads, key {key}");
        }
    }
}

/// Build sides large enough that several workers insert into one index: every kind of
/// key, dense, sparse and repeated, with and without NULLs, filters and gaps.
#[test]
fn large_join_builds_match_reference() {
    let cases = (env("JSSDB_CASES", 5_000) / 100).max(1);
    let mut matched = 0;
    for case in 0..cases {
        let mut r = Rng(env("JSSDB_SEED", 1) << 40 | 9 << 32 | case);
        let build = 2_100 + r.below(5_000);
        // Distinct keys: as many as rows, some more, or fewer, so that keys repeat.
        let (repeat, step) = (r.pick(&[1, 1, 1, 2, 40]), r.pick(&[1i64, 1, 2, 3, 1 << 40, -1000]));
        let ty = r.pick(&[DataType::Int64, DataType::Int64, DataType::Float64, DataType::Utf8]);
        let nulls = [r.pick(&[0, 10]), r.pick(&[0, 10])];
        let key = |x: usize| {
            let x = (x / repeat) as i64 * step;
            match ty {
                DataType::Float64 if x == 0 => Value::Float64(-0.0),
                DataType::Float64 if x == step => Value::Float64(f64::NAN),
                DataType::Float64 => Value::Float64(x as f64 / 4.0),
                DataType::Utf8 => Value::Utf8(format!("key {x}")),
                _ => Value::Int64(x),
            }
        };
        let fields = |p: &str| vec![
            Field::new(format!("{p}k"), ty, true), Field::new(format!("{p}n"), DataType::Int64, false),
            Field::new(format!("{p}x"), DataType::Float64, true), Field::new(format!("{p}s"), DataType::Utf8, false),
            Field::new(format!("{p}b"), DataType::Bool, true),
        ];
        // Half of the probes find nothing if `spread` is 2.
        let spread = 1 + r.below(2);
        // Left sides that are much smaller, or not so much, or almost empty.
        let probe = r.pick(&[300, 300, 1_200, 5]);
        let mut side = |p: &str, rows: usize, shuffled: bool| {
            let rows: Vec<Vec<Value>> = (0..rows).map(|i| {
                let k = if shuffled { i * 7919 % rows } else { r.below(build * spread) };
                let null = r.chance(nulls[usize::from(shuffled)]);
                vec![
                    if null { Value::Null } else { key(k) }, Value::Int64(i as i64 % 97),
                    if null { Value::Null } else { Value::Float64(i as f64) },
                    Value::Utf8(format!("s{}", i % 5)), if i % 3 == 0 { Value::Null } else { Value::Bool(i % 2 == 0) },
                ]
            }).collect();
            Table::from_rows(fields(p), &rows).unwrap()
        };
        let mut db = Database::default();
        db.insert("t", side("t", probe, false));
        db.insert("u", side("u", build, true));
        let mut right = scan("u", &[0, 1, 2, 3, 4]);
        if r.chance(40) { right = right.filter(cmp(CmpOp::Lt, col(1), int(r.pick(&[0, 90])))); }
        let mut on = vec![(0, 0)];
        if r.chance(20) { on.push(r.pick(&[(1, 1), (3, 3), (4, 4)])); }
        let kind = r.pick(&[JoinKind::Inner, JoinKind::Inner, JoinKind::Left, JoinKind::Semi, JoinKind::Anti]);
        let conditional = kind != JoinKind::Inner && r.chance(50);
        let condition = conditional.then(|| cmp(r.pick(&[CmpOp::Lt, CmpOp::Ne]), col(1), col(6)));
        let mut left = scan("t", &[0, 1, 2, 3, 4]);
        if r.chance(30) { left = left.filter(cmp(CmpOp::Lt, col(1), int(r.pick(&[3, 50])))); }
        let mut all = left.join_as(kind, right, &on, condition);
        if repeat <= 2 && r.chance(30) {
            let kind = r.pick(&[JoinKind::Left, JoinKind::Semi, JoinKind::Anti]);
            all = all.join_as(kind, scan("u", &[0, 1]).project(vec![("k2", col(0)), ("n2", col(1))]), &[(0, 0)], r.chance(50).then(|| cmp(CmpOp::Ne, col(1), int(4))));
        }
        // Different output columns lead to different layouts of the build side.
        let columns: &[usize] = r.pick(&[&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9][..], &[1, 6], &[0, 5], &[3, 2], &[7, 8], &[9, 4]]);
        let one_sided = matches!(kind, JoinKind::Semi | JoinKind::Anti);
        let columns = if one_sided { r.pick(&[&[0, 1, 2, 3, 4][..], &[3], &[1, 4]]) } else { columns };
        let p = all.project(columns.iter().map(|c| (["a", "b", "c", "d", "e", "f", "g", "h", "i", "j"][*c], col(*c))).collect());
        let coded = encoded(&db);
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default()).unwrap();
        matched += usize::from(!want.rows.is_empty());
        for (threads, batch, db) in [(1, 64, &db), (8, 64, &db), (3, 64, &coded), (1, 2048, &coded)] {
            let o = VectorOptions::default().with_threads(threads).with_batch(batch);
            let got = execute(&v, db, Backend::Vectorized(o), Limits::default()).unwrap();
            assert!(want.same_as(&got), "case {case}, {threads} threads, batch {batch}: {ty:?} x{step} /{repeat}\n{}", print(v.plan()));
        }
    }
    assert!(matched as u64 * 3 > cases);
}

/// The limit counts the build side, wherever its rows come from.
#[test]
fn build_rows_count_against_the_limit() {
    let mut r = Rng(5);
    let mut db = Database::default();
    for (name, n) in [("t", 10), ("u", 3_000)] {
        let rows: Vec<_> = (0..n).map(|_| vec![Value::Int64(r.below(5_000) as i64)]).collect();
        db.insert(name, Table::from_rows(vec![Field::new(name, DataType::Int64, false)], &rows).unwrap());
    }
    let every = cmp(CmpOp::Ge, col(0), int(0));
    for right in [scan("u", &[0]), scan("u", &[0]).filter(every)] {
        let p = scan("t", &[0]).join(right, &[(0, 0)]).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
        let v = validate(p.into_plan(&db), &db).unwrap();
        for threads in [1, 4] {
            let o = Backend::Vectorized(VectorOptions::default().with_batch(64).with_threads(threads));
            let run = |bytes| execute(&v, &db, o, Limits { max_bytes: bytes });
            let want = run(1 << 20).unwrap();
            // Partitions are smaller, but need memory, too.
            assert!(run(12_000).unwrap().same_as(&want));
            assert!(matches!(run(1_000), Err(Error::ResourceLimit(_))));
        }
    }
}

/// Many workers insert the same few keys at once; no row may get lost.
#[test]
fn contended_join_builds_keep_every_row() {
    const ROWS: usize = 200_000;
    let int = |name: &str| vec![Field::new(name, DataType::Int64, false)];
    // Dense keys, and keys that have to be hashed.
    for step in [1, 1 << 40] {
        let rows = |n: usize| (0..n).map(|i| vec![Value::Int64((i % 5) as i64 * step)]).collect::<Vec<_>>();
        let mut db = Database::default();
        db.insert("t", Table::from_rows(int("t"), &rows(5)).unwrap());
        db.insert("u", Table::from_rows(int("u"), &rows(ROWS)).unwrap());
        let p = scan("t", &[0]).join(scan("u", &[0]), &[(0, 0)]).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
        let v = validate(p.into_plan(&db), &db).unwrap();
        for _ in 0..5 {
            let o = VectorOptions::default().with_batch(64).with_threads(8);
            let got = execute(&v, &db, Backend::Vectorized(o), Limits::default()).unwrap();
            assert_eq!(got.rows, [[Value::Int64(ROWS as i64)]]);
        }
    }
}

/// A few keys far apart, looked up by many rows, get an array with mostly gaps.
#[test]
fn few_scattered_keys_match_reference() {
    let mut r = Rng(3);
    let mut db = Database::default();
    for (name, n) in [("t", 90_000), ("u", 40)] {
        let mut key = || if r.chance(5) { Value::Null } else { Value::Int64(r.below(9_000) as i64 * 1_000_000_007 % 9_001 - 4_000) };
        let rows: Vec<_> = (0..n).map(|i| vec![key(), Value::Int64(i)]).collect();
        let fields = vec![Field::new(format!("{name}k"), DataType::Int64, true), Field::new(format!("{name}v"), DataType::Int64, false)];
        db.insert(name, Table::from_rows(fields, &rows).unwrap());
    }
    for kind in JoinKind::ALL.iter().copied() {
        let p = scan("t", &[0, 1]).join_as(kind, scan("u", &[0, 1]), &[(0, 0)], None);
        let last = if matches!(kind, JoinKind::Inner | JoinKind::Left) { 3 } else { 1 };
        let p = p.aggregate(vec![], vec![agg("n", AggFunc::Count, Some(col(last))), agg("s", AggFunc::Sum, Some(col(last))), agg("v", AggFunc::Sum, Some(col(1)))]);
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default()).unwrap();
        for threads in [1, 4] {
            let got = execute(&v, &db, Backend::Vectorized(VectorOptions::default().with_threads(threads)), Limits::default()).unwrap();
            assert!(want.same_as(&got), "{kind:?}, {threads} threads: {want:?} {got:?}");
        }
    }
}

/// Workers put tables aside that are full of groups whose rows follow each other.
#[test]
fn rows_of_documents_match_reference() {
    let mut r = Rng(11);
    let fields = vec![
        Field::new("d", DataType::Utf8, true), Field::new("n", DataType::Int64, true), Field::new("x", DataType::Float64, false),
        Field::new("s", DataType::Utf8, false),
    ];
    let (mut rows, mut document) = (vec![], 0u64);
    while rows.len() < 1_000_000 {
        // Some documents come back much later, the last third comes in any order.
        document = if rows.len() > 800_000 || r.chance(1) { r.next() % 300_000 } else { document + 1 };
        let d = if document % 30_000 == 7 { Value::Null } else { Value::Utf8(format!("D{document:09}")) };
        for _ in 0..1 + r.below(6) {
            let n = if r.chance(5) { Value::Null } else { Value::Int64(r.below(1000) as i64) };
            rows.push(vec![d.clone(), n, Value::Float64(r.below(64) as f64), Value::Utf8(format!("s{}", r.below(50)))]);
        }
    }
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let all = || scan("t", &[0, 1, 2, 3]);
    // Reading the documents in another way than grouping by them keeps queries from using codes for them.
    let few = vec![agg("n", AggFunc::Count, None), agg("sum", AggFunc::Sum, Some(col(1))), agg("d2", AggFunc::Max, Some(col(0)))];
    let many = vec![
        agg("c", AggFunc::Count, Some(col(0))), agg("x", AggFunc::Sum, Some(col(2))), agg("low", AggFunc::Min, Some(col(3))),
        agg("high", AggFunc::Max, Some(col(1))), agg("half", AggFunc::Quantile(Share { part: 1, whole: 2, between: false }), Some(col(1))),
    ];
    let over = all().filter(cmp(CmpOp::Gt, col(1), int(300)));
    // The groups of the last plan do not fit.
    let mut fitted = 0;
    for p in [
        all().aggregate(vec![("d", col(0))], few),
        all().aggregate(vec![("d", col(0))], many.clone()),
        over.aggregate(vec![("d", col(0)), ("s", col(3))], many),
    ] {
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        for (threads, bytes) in [(1, usize::MAX), (4, usize::MAX), (2, 60 << 20), (4, 60 << 20)] {
            let o = VectorOptions::default().with_threads(threads);
            let got = execute(&v, &db, Backend::Vectorized(o), Limits { max_bytes: bytes });
            if bytes == usize::MAX || got.is_ok() {
                fitted += usize::from(bytes < usize::MAX);
                assert!(agree(&want, &got), "{threads} threads, {bytes} bytes: {:?}", got.map(|g| g.rows.len()));
            }
        }
    }
    assert_eq!(fitted, 4);
    // From the second of these queries on, zones are skipped by their least and greatest text.
    for op in [CmpOp::Eq, CmpOp::Ne, CmpOp::Lt, CmpOp::Le, CmpOp::Gt, CmpOp::Ge, CmpOp::Eq] {
        let text = Expr::Literal(DataType::Utf8, Value::Utf8(format!("D{:09}", r.next() % 320_000)));
        let p = all().filter(cmp(op, col(0), text)).aggregate(vec![], vec![agg("n", AggFunc::Count, None), agg("x", AggFunc::Sum, Some(col(1)))]);
        let v = validate(p.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        assert!(agree(&want, &execute(&v, &db, Backend::Vectorized(VectorOptions::default().with_threads(2)), Limits::default())), "{op:?}");
    }
}
