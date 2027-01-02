//! Malformed input must be rejected with an error, never a panic.
use jssdb_jqir::{build::*, *};
use jssdb_types::zone::Zone;
use jssdb_types::{DataType::*, Field, Meaning, Reading, Rounding, Schema};

struct One(Schema);
impl Catalog for One {
    fn table_schema(&self, n: &str) -> Option<&Schema> { (n == "t").then_some(&self.0) }
}
fn catalog() -> One {
    One(Schema::new(vec![
        Field::new("a", Int64, false), Field::new("b", Float64, true), Field::new("c", Utf8, true),
    ]))
}
fn rejects(n: Node) -> String {
    let c = catalog();
    validate(n.into_plan(&c), &c).expect_err("must be rejected").to_string()
}
fn sample() -> Plan {
    let c = catalog();
    let key = SortKey { column: 1, descending: true, nulls_first: false };
    scan("t", &[0, 1, 2])
        .filter(and(cmp(CmpOp::Ge, col(0), int(-5)), not(is_null(cmp(CmpOp::Eq, col(2), text("q\"\\\n"))))))
        .project(vec![
            ("x", arith(ArithOp::Mul, to_f64(col(0)), float(1.5))),
            ("c", if_else(text_fn(TextFn::like("%a_\""), col(2)), col(2), null(Utf8))),
            ("w", text_fn(TextFn::ByteLength, text_fn(TextFn::Lower, text_fn(TextFn::Upper, col(2))))),
            ("q", date_part(DatePart::QuarterStart, date_part(DatePart::WeekStart, col(0)))),
            ("m", date_part(DatePart::Month, col(0))),
            ("t", concat(concat(to_text(Meaning::Plain, float(1.5)), to_text(Meaning::Date, col(0))),
                concat(to_text(Meaning::Timestamp, col(0)), to_text(Meaning::Decimal(18), col(0))))),
            ("f", from_text(Reading { ty: Int64, meaning: Meaning::Decimal(3), strict: true }, col(2))),
            ("g", from_text(Reading { ty: Bool, meaning: Meaning::Plain, strict: false }, col(2))),
            ("h", from_text(Reading { ty: Float64, meaning: Meaning::Plain, strict: true }, col(2))),
            ("i", from_text(Reading { ty: Int64, meaning: Meaning::Date, strict: false }, col(2))),
            ("j", from_text(Reading { ty: Int64, meaning: Meaning::Timestamp, strict: true }, col(2))),
            ("k", from_text(Reading { ty: Int64, meaning: Meaning::Plain, strict: false }, col(2))),
            ("y", zone(ZoneFn { zone: Zone::find("Europe/Berlin").unwrap(), to_utc: true }, from_text(Reading { ty: Int64, meaning: Meaning::Instant, strict: true }, to_text(Meaning::Instant, col(0))))),
            ("c1", call(CallFn::Split, vec![text("a-b"), text("-"), int(2)])),
            ("l1", long(LongFn::Add, vec![long(LongFn::Of, vec![col(0)]), long(LongFn::Up(3), vec![from_text(Reading { ty: Utf8, meaning: Meaning::Long(2), strict: false }, text("1.5"))])])),
            ("l2", to_text(Meaning::Long(2), long(LongFn::Down(1), vec![long(LongFn::Join, (0..4).map(|i| long(LongFn::Part(i), vec![text("V")])).collect())]))),
            ("l3", long(LongFn::ToF64(4), vec![long(LongFn::FromF64(1), vec![float(0.5)])])),
            ("z", zone(ZoneFn { zone: Zone::find("utc").unwrap(), to_utc: false }, col(0))),
            ("o", round(Rounding::Places(2), round(Rounding::Root, to_f64(round(Rounding::Decimal(18), to_f64(round(Rounding::Whole, float(1.5)))))))),
            ("p", text_fn(TextFn::pad(true, 5, "0é").unwrap(), text_fn(TextFn::pad(false, 3, "\"").unwrap(), col(2)))),
            ("l", text_fn(TextFn::ByteLength, text_fn(TextFn::Substring { skip: 1, take: 300 }, col(2)))),
            ("r", text_fn(TextFn::ByteLength, text_fn(TextFn::replace("(a+)b", "\\1\n").unwrap(), col(2)))),
        ])
        .aggregate(vec![("c", col(1))], vec![agg("s", AggFunc::Sum, Some(col(0))), agg("n", AggFunc::Count, None),
            agg("q", AggFunc::Squares, Some(col(0))), agg("l", AggFunc::LongSum, Some(long(LongFn::Of, vec![col(2)]))), agg("m", AggFunc::Quantile(Share { part: 1, whole: 300, between: false }), Some(col(0))),
            arg_best("b", true, col(2), col(0)), arg_best("w", false, col(0), col(1)),
            agg("h", AggFunc::Quantile(Share { part: 1, whole: 2, between: true }), Some(col(0)))])
        .project(vec![("c", col(0)), ("s", col(1)), ("n", col(2))])
        .join(scan("t", &[2, 0]).project(vec![("d", col(0)), ("e", null(Int64))]), &[(0, 0)])
        .union(scan("t", &[2, 0]).project(vec![("c", col(0)), ("s", to_f64(col(1))), ("n", int(1)), ("d", col(0)), ("e", col(1))]))
        .window(&[2, 0], vec![SortKey { column: 1, ..key }], vec![
            Windowed { name: "w0".into(), func: WindowFunc::Lag(300), arg: Some(1) },
            Windowed { name: "w1".into(), func: WindowFunc::DenseRank, arg: None },
            Windowed { name: "w2".into(), func: WindowFunc::Running(AggFunc::Max), arg: Some(0) },
            Windowed { name: "w3".into(), func: WindowFunc::Aggregate(AggFunc::Count), arg: None },
            Windowed { name: "w4".into(), func: WindowFunc::Framed(FrameFunc::Aggregate(AggFunc::Count), Frame { unit: FrameUnit::Rows, from: Edge::First, to: Edge::Near(i64::MIN) }), arg: None },
            Windowed { name: "w5".into(), func: WindowFunc::Framed(FrameFunc::Last(true), Frame { unit: FrameUnit::Range, from: Edge::Near(0), to: Edge::Last }), arg: Some(1) },
            Windowed { name: "w6".into(), func: WindowFunc::Framed(FrameFunc::Nth(3), Frame { unit: FrameUnit::Groups, from: Edge::Near(i64::MAX), to: Edge::Near(0) }), arg: Some(0) },
            Windowed { name: "w7".into(), func: WindowFunc::Collect, arg: Some(0) },
        ])
        .sort(vec![key])
        .slice(2, 3)
        .into_plan(&c)
}

#[test]
fn round_trips() {
    let p = sample();
    assert_eq!(parse(&print(&p)).unwrap(), p);
    assert_eq!(decode(&encode(&p)).unwrap(), p);
    validate(p, &catalog()).unwrap();
}

#[test]
fn validator_rejects_bad_plans() {
    let s = || scan("t", &[0, 1, 2]);
    assert!(rejects(scan("nope", &[0])).contains("unknown table"));
    assert!(rejects(scan("t", &[9])).contains("no column"));
    assert!(rejects(scan("t", &[0, 0])).contains("duplicate"));
    assert!(rejects(scan("t", &[])).contains("at least one column"));
    assert!(rejects(s().filter(col(0))).contains("expected bool"));
    assert!(rejects(s().filter(cmp(CmpOp::Eq, col(0), col(1)))).contains("cannot compare"));
    assert!(rejects(s().project(vec![("x", arith(ArithOp::Add, col(0), float(1.0)))])).contains("cannot add"));
    assert!(rejects(s().project(vec![("x", col(7))])).contains("out of range"));
    assert!(rejects(s().aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(col(2)))])).contains("cannot sum"));
    assert!(rejects(s().aggregate(vec![], vec![agg("s", AggFunc::Min, None)])).contains("needs an argument"));
    assert!(rejects(s().limit(1)).contains("directly above sort"));
    assert!(rejects(s().join(s(), &[(0, 0)])).contains("duplicate"));
    assert!(rejects(s().join(s(), &[(0, 1)])).contains("cannot join"));
    assert!(rejects(s().join(s(), &[])).contains("at least one key"));
    assert!(rejects(s().union(scan("t", &[0]))).contains("3 columns with 1"));
    assert!(rejects(s().union(scan("t", &[1, 0, 2]))).contains("unite i64 with f64"));
    assert!(rejects(Node::Union { inputs: vec![s()] }).contains("two inputs"));
    assert!(rejects(Node::Union { inputs: vec![] }).contains("two inputs"));
    let w = |func, arg| s().window(&[0], vec![], vec![Windowed { name: "w".into(), func, arg }]);
    assert!(rejects(s().window(&[], vec![], vec![])).contains("at least one function"));
    assert!(rejects(s().window(&[3], vec![], vec![Windowed { name: "w".into(), func: WindowFunc::Rank, arg: None }])).contains("column 3 out of range"));
    assert!(rejects(w(WindowFunc::Lag(1), Some(3))).contains("argument out of range"));
    assert!(rejects(w(WindowFunc::Lag(1), None)).contains("needs an argument"));
    assert!(rejects(w(WindowFunc::Rank, Some(0))).contains("no argument"));
    assert!(rejects(w(WindowFunc::Collect, Some(0))).contains("only utf8"));
    let like = || text_fn(TextFn::like("a"), col(0));
    assert!(rejects(s().filter(like())).contains("needs utf8"));
    assert!(rejects(s().project(vec![("x", if_else(boolean(true), col(0), col(1)))])).contains("equal types"));
    assert!(rejects(s().project(vec![("x", if_else(col(0), col(0), col(0)))])).contains("if needs a bool"));
    let wrong = Expr::Literal(Int64, jssdb_types::Value::Bool(true));
    assert!(rejects(s().project(vec![("x", wrong)])).contains("declared as"));
    let deep = (0..200).fold(boolean(true), |e, _| not(e));
    assert!(rejects(s().filter(deep)).contains("deeper"));
    let mut p = sample();
    p.tables[0].1 ^= 1;
    assert!(validate(p, &catalog()).unwrap_err().to_string().contains("changed"));
}

#[test]
fn parsers_reject_garbage() {
    let deep = "(".repeat(500_000);
    let future = print(&sample()).replacen("jqir 1", "jqir 2", 1);
    for bad in ["", "(", ")", "(jqir)", "(jqir 1 (tables) (plan))", "\"", &deep, &future] {
        assert!(parse(bad).is_err());
    }
    assert!(decode(b"").is_err());
    assert!(decode(b"JQIR").is_err());
    let mut nested = b"JQIR\x01\x00".to_vec();
    nested.extend([1u8, 4].repeat(300_000));
    assert!(decode(&nested).is_err());
    // A huge declared list length must not cause a huge allocation.
    assert!(decode(b"JQIR\x01\xff\xff\xff\xff\xff\xff\xff\xff\x7f").is_err());
}

#[test]
fn regular_expressions_are_checked_and_counted() {
    let c = catalog();
    let f = |n: usize| {
        let one = |i| (format!("x{i}"), text_fn(TextFn::replace("a", "b").unwrap(), col(0)));
        Node::Project { exprs: (0..n).map(one).collect(), input: scan("t", &[2]).into() }.into_plan(&c)
    };
    assert_eq!(parse(&print(&f(MAX_REGEXES))).unwrap(), f(MAX_REGEXES));
    assert_eq!(decode(&encode(&f(MAX_REGEXES))).unwrap(), f(MAX_REGEXES));
    assert!(parse(&print(&f(MAX_REGEXES + 1))).is_err());
    assert!(decode(&encode(&f(MAX_REGEXES + 1))).is_err());
    assert!(parse(&print(&f(1)).replace("\"a\"", "\"(\"")).unwrap_err().to_string().contains("regular expression"));
}

/// Deterministic mutation fuzzing of both parsers plus the validator.
#[test]
fn mutation_fuzz() {
    let (text, bin) = (print(&sample()), encode(&sample()));
    let c = catalog();
    let mut s = 0x1234_5678_9abc_def1u64;
    let mut next = move || { s ^= s << 13; s ^= s >> 7; s ^= s << 17; s as usize };
    let (mut parsed, mut valid) = (0, 0);
    for round in 0..200_000 {
        let mut b = if round % 2 == 0 { text.clone().into_bytes() } else { bin.clone() };
        for _ in 0..1 + next() % 3 {
            if b.len() < 2 { break; }
            let (i, j) = (next() % b.len(), next() % b.len());
            match next() % 5 {
                0 => b[i] = next() as u8,
                1 => b[i] ^= 1 << (next() % 8),
                2 => { b.remove(i); }
                3 => { let x = b[j]; b.insert(i, x) }
                _ => b.truncate(i.max(1)),
            }
        }
        let p = if round % 2 == 0 { std::str::from_utf8(&b).ok().and_then(|t| parse(t).ok()) } else { decode(&b).ok() };
        if let Some(p) = p {
            parsed += 1;
            assert_eq!(encode(&decode(&encode(&p)).unwrap()), encode(&p));
            valid += usize::from(validate(p, &c).is_ok());
        }
    }
    println!("{parsed} mutants parsed, {valid} validated");
    assert!(parsed > 1000 && valid > 100);
}

#[test]
fn recursive_tables() {
    let c = catalog();
    let first = scan("t", &[0]);
    let step = scan("r", &[0]).filter(cmp(CmpOp::Lt, col(0), int(9))).project(vec![("a", arith(ArithOp::Add, col(0), int(1)))]);
    let plan = |name: &str, step: Node, root: Node| {
        let mut p = root.into_plan(&c);
        p.tables = scan("t", &[0]).into_plan(&c).tables;
        p.recursions = vec![Recursion { name: name.into(), distinct: true, first: first.clone(), step }];
        p
    };
    let p = plan("r", step.clone(), scan("r", &[0]));
    assert_eq!(parse(&print(&p)).unwrap(), p);
    assert_eq!(decode(&encode(&p)).unwrap(), p);
    let v = validate(p.clone(), &c).unwrap();
    // The recursion may add a NULL, whatever the first part says.
    assert!(v.output_schema().fields[0].nullable);
    let bytes = encode(&p);
    (0..bytes.len()).for_each(|n| drop(decode(&bytes[..n])));
    assert!(decode(&[&bytes[..], &[0]].concat()).is_err());
    for (p, says) in [
        (plan("t", step.clone(), scan("t", &[0])), "already is a table"),
        (plan("r", scan("t", &[1]), scan("r", &[0])), "different columns"),
        (plan("r", scan("q", &[0]), scan("r", &[0])), "not a declared dependency"),
    ] {
        let e = validate(p, &c).unwrap_err().to_string();
        assert!(e.contains(says), "{e}");
    }
}
