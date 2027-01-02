//! Random plans over edge-case-heavy data: the rewritten plan must have the same
//! schema and return the same rows, or fail when the original fails, on the
//! reference interpreter. The generators follow jssdb-execution/tests/differential.rs,
//! with more nesting. Set JSSDB_SEED / JSSDB_CASES to explore further.

use jssdb_execution::{VectorOptions, Backend, Limits, QueryResult, execute, share};
use jssdb_jqir::{build::*, *};
use jssdb_optimizer::{Statistics, estimate, repeated_eagerly, rewrite, rewrite_eagerly};
use jssdb_storage::{Database, Table};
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

/// A sub-plan. Column names carry `tag`, so that joined sides never clash.
fn plan(r: &mut Rng, db: &Database, tag: &str, joins: usize) -> Node {
    let source = r.pick(&["t", "u"]);
    let all: Vec<_> = (0..db.table(source).unwrap().columns().len()).collect();
    let mut n = scan(source, &all);
    let names: Vec<String> = all.iter().map(|c| format!("{tag}s{c}")).collect();
    if joins > 0 || r.chance(30) || tag.len() > 1 {
        n = n.project(names.iter().map(String::as_str).zip(all.iter().map(|c| col(*c))).collect());
    }
    let mut joins = joins;
    for step in 0..r.below(6) {
        let s = schema_of(&n, db);
        n = match r.below(14) {
            13 => {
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
                    Windowed { name: format!("{tag}w{step}_{i}"), func, arg }
                }).collect();
                // The reference needs quadratic time.
                let joined = format!("{n:?}").contains("Join");
                let n = if joined { n.sort(vec![]).slice(0, 200) } else { n };
                n.window(&partition, order, funcs)
            }
            12 => {
                let other = plan(r, db, &format!("{tag}{step}"), 0);
                let os = schema_of(&other, db);
                let exprs = s.fields.iter().enumerate().map(|(i, f)| (format!("{tag}{step}o{i}"), expr(r, &os, f.ty, 1)));
                let other = Node::Project { exprs: exprs.collect(), input: other.into() };
                n.union(other)
            }
            0..=1 => {
                let mut part = |d| expr(r, &s, DataType::Bool, d);
                let (shared, a, b, c) = (part(1), part(1), part(1), part(1));
                let first = if r.chance(20) { shared.clone() } else { and(shared.clone(), a) };
                n.filter(or(first, if r.chance(50) { and(shared, b) } else { and(b, and(c, shared)) }))
            }
            2..=4 => n.filter(expr(r, &s, DataType::Bool, 3)),
            5..=6 => {
                let k = 1 + r.below(3);
                let mut exprs = named(r, &s, k, &format!("{tag}p{step}_"));
                if r.chance(50) {
                    // Plain columns let predicates through.
                    exprs.iter_mut().for_each(|(_, e)| *e = col(r.below(s.fields.len())));
                }
                Node::Project { exprs, input: n.into() }
            }
            7 => {
                let k = r.below(3);
                let keys = named(r, &s, k, &format!("{tag}k{step}_"));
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
                    // What AVG asks for.
                    let whole: Vec<usize> = (0..s.fields.len()).filter(|c| s.fields[*c].ty == DataType::Int64).collect();
                    let arg = if func == AggFunc::Sum && !whole.is_empty() && r.chance(40) { Some(to_f64(col(r.pick(&whole)))) } else { arg };
                    let arg = if func == AggFunc::LongSum { arg.map(|e| long_of(r, e)) } else { arg };
                    let by = matches!(func, AggFunc::ArgMin | AggFunc::ArgMax).then(|| {
                        let t = r.pick(&TYPES);
                        expr(r, &s, t, 2)
                    });
                    Aggregate { by, ..agg(&format!("{tag}a{step}_{i}"), func, arg) }
                }).collect();
                Node::Aggregate { keys, aggs, input: n.into() }
            }
            8..=10 if joins > 0 => {
                joins -= 1;
                let right = plan(r, db, &format!("{tag}{step}"), joins);
                let rs = schema_of(&right, db);
                let pairs: Vec<_> = (0..s.fields.len())
                    .flat_map(|a| (0..rs.fields.len()).map(move |b| (a, b)))
                    .filter(|(a, b)| s.fields[*a].ty == rs.fields[*b].ty)
                    .collect();
                if pairs.is_empty() { continue; }
                let on: Vec<_> = (0..1 + r.below(2)).map(|_| r.pick(&pairs)).collect();
                let both = Schema::new(s.fields.iter().chain(&rs.fields).cloned().collect());
                let kind = if r.chance(50) { JoinKind::Inner } else { r.pick(JoinKind::ALL) };
                let conditional = kind != JoinKind::Inner && r.chance(60);
                let condition = conditional.then(|| expr(r, &both, DataType::Bool, 2));
                n.join_as(kind, right, &on, condition)
            }
            _ => {
                let keys = (0..r.below(3)).map(|_| SortKey {
                    column: r.below(s.fields.len()), descending: r.chance(50), nulls_first: r.chance(50),
                }).collect();
                let sorted = n.sort(keys);
                if r.chance(50) { sorted.slice(r.pick(&[0, 0, 1, 7]), r.below(20) as u64) } else { sorted }
            }
        };
    }
    n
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

fn campaign(part: u64) {
    let (seed, cases) = (env("JSSDB_SEED", 1), env("JSSDB_CASES", 6_000));
    let limits = Limits { max_bytes: 40 << 20 };
    let mut reduced = 0u64;
    let (mut ok, mut failed, mut non_empty, mut changed, mut skipped) = (0u64, 0u64, 0u64, 0u64, 0u64);
    for case in 0..cases {
        let id = seed << 40 | part << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        db.insert("t", table(&mut r, "t"));
        db.insert("u", table(&mut r, "u"));
        let mut stats = Statistics::new(r.pick(&[1, 16, 1024]));
        stats.collect("t", db.table("t").unwrap());
        if r.chance(90) { stats.collect("u", db.table("u").unwrap()); }
        let p = plan(&mut r, &db, "x", 2).into_plan(&db);
        let v = validate(p.clone(), &db).unwrap();
        // The tables are too small for reductions to pay.
        let new = if case % 4 == 0 { rewrite(&v, &db, &stats) } else { rewrite_eagerly(&v, &db, &stats, id) };
        reduced += u64::from(print(new.plan()).contains("reduced"));
        assert_eq!(v.output_schema(), new.output_schema(), "case {id}");
        changed += u64::from(print(new.plan()) != print(&p));
        let e = estimate(&v, &stats);
        let input: f64 = e.features.rows_scanned.max(1.0);
        assert!(e.rows.is_finite() && e.rows >= 0.0 && e.features.to_array().iter().all(|f| f.is_finite() && *f >= 0.0), "case {id}: {e:?}");
        let joins = print(&p).contains("join (");
        // In a union, each aggregate without keys may add a row that was not scanned.
        let single = print(&p).matches("(aggregate (keys) ").count() as f64;
        assert!(joins || e.rows <= (input + single) * (1.0 + 1e-9), "case {id}: {e:?}");
        let want = execute(&v, &db, Backend::Reference, limits);
        if matches!(want, Err(Error::ResourceLimit(_))) { skipped += 1; continue; }
        // Rewritten plans and other backends may need more memory.
        let got = execute(&new, &db, Backend::Reference, Limits::default());
        assert!(agree(&want, &got), "case {id}\n{}\nrewritten\n{}\nwant {want:?}\ngot {got:?}", print(&p), print(new.plan()));
        let options = VectorOptions::default().with_threads(r.pick(&[1, 3])).with_batch(r.pick(&[64, 2048]));
        let fast = execute(&new, &db, Backend::Vectorized(options), Limits::default());
        assert!(agree(&want, &fast), "vectorized, case {id}\n{}\nrewritten\n{}\nwant {want:?}\ngot {fast:?}", print(&p), print(new.plan()));
        match &want {
            Ok(q) => { ok += 1; non_empty += u64::from(!q.rows.is_empty()); }
            Err(_) => failed += 1,
        }
    }
    println!("part {part}: {cases} plans, {changed} rewritten, {reduced} reduced, {ok} succeeded ({non_empty} non-empty), {failed} raised errors, {skipped} too large");
    assert!(non_empty * 3 > cases && failed > cases / 50 && changed * 3 > cases);
}

// Independent parts, so the test runner executes them in parallel.
#[test] fn random_plans_0() { campaign(0) }
#[test] fn random_plans_1() { campaign(1) }
#[test] fn random_plans_2() { campaign(2) }
#[test] fn random_plans_3() { campaign(3) }

/// Trees of inner and left joins with picked columns and filters in between, in any order.
#[test]
fn join_orders_keep_the_rows() {
    let cases = env("JSSDB_CASES", 6_000) / 4;
    let (mut reordered, mut filled) = (0u64, 0u64);
    for case in 0..cases {
        let id = env("JSSDB_SEED", 1) << 40 | 7 << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        let mut stats = Statistics::new(64);
        let names = ["a", "b", "c"];
        for t in names {
            // One type for the keys, so that all can be joined, with repeats and NULLs.
            let ty = |i: usize| if i < 2 { DataType::Int64 } else { DataType::Float64 };
            let fields: Vec<_> = (0..4).map(|i| Field::new(format!("{t}{i}"), ty(i), true)).collect();
            let distinct = r.pick(&[3, 6, 20]);
            let rows: Vec<Vec<Value>> = (0..r.below(25)).map(|_| (0..4).map(|i| match (r.below(distinct), i) {
                _ if r.chance(8) => Value::Null,
                (x, 0..=1) => Value::Int64(x as i64),
                (0, _) => Value::Float64(r.pick(&[0.0, -0.0, f64::NAN])),
                (x, _) => Value::Float64(x as f64),
            }).collect()).collect();
            db.insert(t, Table::from_rows(fields, &rows).unwrap());
            stats.collect(t, db.table(t).unwrap());
        }
        let leaf = |r: &mut Rng, i: usize| {
            let n = scan(r.pick(&names), &[0, 1, 2, 3]);
            let n = if r.chance(20) { n.aggregate(vec![("0", col(0)), ("1", col(1)), ("2", col(2))], vec![agg("3", AggFunc::Max, Some(col(3)))]) } else { n };
            n.project((0..4).map(|c| (format!("l{i}_{c}"), col(c))).collect::<Vec<_>>().iter().map(|(n, e)| (n.as_str(), e.clone())).collect())
        };
        let leaves = 3 + r.below(3);
        let mut parts: Vec<Node> = (0..leaves).map(|i| leaf(&mut r, i)).collect();
        while parts.len() > 1 {
            let left = parts.swap_remove(r.below(parts.len()));
            let right = parts.swap_remove(r.below(parts.len()));
            let (a, b) = (schema_of(&left, &db), schema_of(&right, &db));
            let pairs: Vec<_> = (0..a.fields.len()).flat_map(|x| (0..b.fields.len()).map(move |y| (x, y)))
                .filter(|(x, y)| a.fields[*x].ty == b.fields[*y].ty).collect();
            let on: Vec<_> = (0..1 + r.below(8) / 6).map(|_| r.pick(&pairs)).collect();
            let kind = if r.chance(30) { JoinKind::Left } else { JoinKind::Inner };
            let both = Schema::new(a.fields.iter().chain(&b.fields).cloned().collect());
            let condition = (kind == JoinKind::Left && r.chance(30)).then(|| expr(&mut r, &both, DataType::Bool, 2));
            let mut n = left.join_as(kind, right, &on, condition);
            let s = schema_of(&n, &db);
            if r.chance(40) {
                let other: Vec<_> = (0..s.fields.len()).filter(|c| s.fields[*c].ty == DataType::Int64).collect();
                let (x, y) = (col(r.pick(&other)), col(r.pick(&other)));
                n = n.filter(match r.below(6) {
                    4 => expr(&mut r, &s, DataType::Bool, 3),
                    5 => is_null(col(r.below(s.fields.len()))),
                    0 => or(cmp(CmpOp::Lt, x, y), is_null(col(r.below(s.fields.len())))),
                    1 => cmp(CmpOp::Lt, arith(ArithOp::Add, x, int(1)), y),
                    2 => cmp(CmpOp::Ne, x, int(1)),
                    _ => cmp(CmpOp::Le, x, y),
                });
            }
            if r.chance(40) {
                // Some columns twice, some not at all, but always one of each type.
                let mut order: Vec<_> = (0..s.fields.len()).map(|_| r.below(s.fields.len())).collect();
                order.extend([0, s.fields.iter().position(|f| f.ty == DataType::Float64).unwrap_or(0)]);
                if !order.iter().any(|c| s.fields[*c].ty == DataType::Int64) {
                    order.push(s.fields.iter().position(|f| f.ty == DataType::Int64).unwrap());
                }
                let named: Vec<_> = order.iter().enumerate().map(|(i, c)| (format!("p{}_{case}_{i}", parts.len()), col(*c))).collect();
                n = n.project(named.iter().map(|(n, e)| (n.as_str(), e.clone())).collect());
            }
            parts.push(n);
        }
        let n = parts.remove(0);
        let v = validate(if r.chance(50) { n.aggregate(vec![], vec![agg("n", AggFunc::Count, None)]) } else { n }.into_plan(&db), &db).unwrap();
        let limits = Limits { max_bytes: 60 << 20 };
        let want = execute(&v, &db, Backend::Reference, limits);
        if matches!(want, Err(Error::ResourceLimit(_))) { continue; }
        for new in [rewrite_eagerly(&v, &db, &stats, id), rewrite(&v, &db, &stats)] {
            let scans = |p: &str| p.split("(scan ").skip(1).map(|s| s[..3].to_string()).collect::<Vec<_>>();
            reordered += u64::from(scans(&print(new.plan())) != scans(&print(v.plan())));
            let options = VectorOptions::default().with_threads(2).with_batch(64);
            let got = execute(&new, &db, Backend::Vectorized(options), Limits::default());
            assert!(agree(&want, &got), "case {id}\n{}\nrewritten\n{}\nwant {want:?}\ngot {got:?}", print(v.plan()), print(new.plan()));
        }
        filled += u64::from(want.is_ok_and(|q| !q.rows.is_empty()));
    }
    println!("{cases} trees, {filled} with rows, {reordered} reordered");
    assert!(filled * 3 > cases && reordered * 3 > cases);
}

/// Groupings by the keys of a join, which can be computed before it.
#[test]
fn grouping_before_a_join_keeps_the_rows() {
    let cases = env("JSSDB_CASES", 6_000) / 2;
    let (mut early, mut filled, mut failed) = (0u64, 0u64, 0u64);
    for case in 0..cases {
        let id = env("JSSDB_SEED", 1) << 40 | 10 << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        db.insert("t", table(&mut r, "t"));
        db.insert("u", table(&mut r, "u"));
        let schema = |db: &Database, t: &str| db.table(t).unwrap().schema().clone();
        let (a, b) = (schema(&db, "t"), schema(&db, "u"));
        let pairs: Vec<(usize, usize)> = (0..a.fields.len()).flat_map(|i| (0..b.fields.len()).map(move |j| (i, j)))
            .filter(|(i, j)| a.fields[*i].ty == b.fields[*j].ty).collect();
        if pairs.is_empty() { continue; }
        let on: Vec<_> = (0..1 + r.below(2)).map(|_| r.pick(&pairs)).collect();
        let kind = r.pick(&[JoinKind::Inner, JoinKind::Left]);
        let all: Vec<usize> = (0..a.fields.len()).collect();
        let (left, right) = (scan("t", &all), scan("u", &(0..b.fields.len()).collect::<Vec<_>>()));
        let joined = left.join_as(kind, right, &on, None);
        let s = schema_of(&joined, &db);
        let of_right = r.chance(30);
        let mut keys: Vec<_> = on.iter().enumerate()
            .map(|(i, (x, y))| (format!("k{i}"), col(if of_right { a.fields.len() + y } else { *x }))).collect();
        let more = r.below(3);
        keys.extend(named(&mut r, &s, more, "m"));
        let side: Vec<usize> = if of_right { (a.fields.len()..s.fields.len()).collect() } else { all };
        let mut aggs: Vec<_> = (0..1 + r.below(3)).map(|i| {
            let c = r.pick(&side);
            let sums = matches!(s.fields[c].ty, DataType::Int64 | DataType::Float64);
            let func = r.pick(AggFunc::ALL);
            let func = if func == AggFunc::Sum && !sums { AggFunc::Count } else { func };
            agg(&format!("a{i}"), func, if func == AggFunc::Count && r.chance(50) { None } else { Some(col(c)) })
        }).collect();
        if r.chance(15) {
            // These keep the grouping where it is. Two may differ in nothing but what they compare by.
            let (arg, greatest) = (r.pick(&side), r.chance(50));
            aggs.extend((0..2).map(|i| arg_best(&format!("b{i}"), greatest, col(arg), col(r.pick(&side)))));
        }
        let n = Node::Aggregate { keys, aggs, input: joined.into() };
        let v = validate(n.into_plan(&db), &db).unwrap();
        let mut stats = Statistics::new(1024);
        for t in ["t", "u"] { stats.collect(t, db.table(t).unwrap()); }
        let new = rewrite_eagerly(&v, &db, &stats, id);
        assert_eq!(v.output_schema(), new.output_schema(), "case {id}");
        early += u64::from(print(new.plan()).contains("early"));
        let want = execute(&v, &db, Backend::Reference, Limits::default());
        for b in [Backend::Reference, Backend::Vectorized(VectorOptions::default().with_threads(2).with_batch(64))] {
            let got = execute(&new, &db, b, Limits::default());
            assert!(agree(&want, &got), "case {id}\n{}\nrewritten\n{}\nwant {want:?}\ngot {got:?}", print(v.plan()), print(new.plan()));
        }
        failed += u64::from(want.is_err());
        filled += u64::from(want.is_ok_and(|q| !q.rows.is_empty()));
    }
    println!("{cases} groupings, {early} early, {filled} with rows, {failed} raised errors");
    assert!(filled * 3 > cases && early * 8 > cases);
}

/// A part that is used two or three times, each time with something else above it.
#[test]
fn shared_parts_keep_the_rows() {
    let cases = env("JSSDB_CASES", 6_000) / 4;
    let (mut shared, mut filled, mut failed) = (0u64, 0u64, 0u64);
    for case in 0..cases {
        let id = env("JSSDB_SEED", 1) << 40 | 9 << 32 | case;
        let mut r = Rng(id);
        let mut db = Database::default();
        db.insert("t", table(&mut r, "t"));
        db.insert("u", table(&mut r, "u"));
        let part = plan(&mut r, &db, "p", 2);
        let schema = validate(part.clone().into_plan(&db), &db).unwrap().output_schema().clone();
        let mut use_of = |i: usize| {
            let mut n = part.clone();
            if r.chance(50) { n = n.filter(expr(&mut r, &schema, DataType::Bool, 1)); }
            let names: Vec<_> = (0..schema.fields.len()).map(|c| format!("q{i}_{c}")).collect();
            n.project(names.iter().enumerate().map(|(c, n)| (n.as_str(), col(c))).collect())
        };
        let (a, b, c) = (use_of(0), use_of(1), use_of(2));
        let n = match r.below(4) {
            0 => a.join(b, &[(0, 0)]),
            1 => a.join_as(r.pick(&[JoinKind::Left, JoinKind::Semi, JoinKind::Anti]), b, &[(0, 0)], None),
            2 => a.join_as(JoinKind::Semi, b, &[(0, 0)], None).join_as(JoinKind::Anti, c, &[(0, 0)], None),
            _ => Node::Union { inputs: vec![a, b, c] },
        };
        let v = validate(n.into_plan(&db), &db).unwrap();
        let want = execute(&v, &db, Backend::Reference, Limits { max_bytes: 4 << 20 });
        if matches!(want, Err(Error::ResourceLimit(_))) { continue; }
        for v in [&v, &rewrite(&v, &db, &Statistics::default())] {
            let vectorized = Backend::Vectorized(VectorOptions::default().with_threads(2).with_batch(64));
            let parts = repeated_eagerly(v, &db);
            let got = match share(v, &parts, &db, vectorized, Limits::default(), &Cancel::new()).unwrap() {
                Some(p) => {
                    shared += 1;
                    let (rest, db) = (p.plan, p.db);
                    assert_eq!(rest.output_schema(), v.output_schema(), "case {id}");
                    execute(&rest, &db, vectorized, Limits::default())
                }
                None => execute(v, &db, vectorized, Limits::default()),
            };
            assert!(agree(&want, &got), "case {id}\n{}\nwant {want:?}\ngot {got:?}", print(v.plan()));
        }
        filled += u64::from(want.as_ref().is_ok_and(|q| !q.rows.is_empty()));
        failed += u64::from(want.is_err());
    }
    println!("{cases} plans, {shared} shared, {filled} with rows, {failed} raised errors");
    assert!(shared * 3 > cases && filled * 5 > cases && failed > 0);
}

/// 0.0 and -0.0 are equal, but what comes of dividing by them is not.
#[test]
fn parts_that_differ_in_the_sign_of_a_zero_are_not_shared() {
    let fields = vec![Field::new("k", DataType::Int64, false), Field::new("x", DataType::Float64, false)];
    let rows: Vec<_> = (0..20).map(|i| vec![Value::Int64(i % 3), Value::Float64(i as f64 + 1.0)]).collect();
    let mut db = Database::default();
    db.insert("t", Table::from_rows(fields, &rows).unwrap());
    let part = |zero: f64| {
        let m = Expr::Arith(ArithOp::Div, Box::new(col(1)), Box::new(float(zero)));
        scan("t", &[0, 1]).aggregate(vec![("k", col(0))], vec![agg("m", AggFunc::Min, Some(m))])
    };
    let one = |zero| part(zero).project(vec![("m", col(1))]);
    let plan = Node::Union { inputs: vec![one(0.0), one(0.0), one(-0.0)] };
    let v = validate(plan.into_plan(&db), &db).unwrap();
    let parts = repeated_eagerly(&v, &db);
    assert_eq!(parts.len(), 1);
    let p = share(&v, &parts, &db, Backend::Reference, Limits::default(), &Cancel::new()).unwrap().unwrap();
    let got = execute(&p.plan, &p.db, Backend::Reference, Limits::default()).unwrap();
    let want: Vec<_> = (0..9).map(|i| vec![Value::Float64(if i < 6 { f64::INFINITY } else { f64::NEG_INFINITY })]).collect();
    assert_eq!(got.rows, want);

    // Nor are conditions taken out of an OR because of it.
    let by = |zero: f64, k| {
        let x = Expr::Arith(ArithOp::Div, Box::new(col(1)), Box::new(float(zero)));
        and(cmp(CmpOp::Gt, x, float(0.0)), cmp(CmpOp::Eq, col(0), int(k)))
    };
    let v = validate(scan("t", &[0, 1]).filter(or(by(0.0, 1), by(-0.0, 2))).into_plan(&db), &db).unwrap();
    let count = |v: &ValidatedPlan| execute(v, &db, Backend::Reference, Limits::default()).unwrap().rows.len();
    assert_eq!((count(&v), count(&rewrite_eagerly(&v, &db, &Statistics::default(), 1))), (7, 7));
}
