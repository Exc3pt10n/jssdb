//! Malformed input must be rejected with an error, never a panic.
use nexus_nqir::{build::*, *};
use nexus_types::{DataType::*, Field, Schema};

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
        .project(vec![("x", arith(ArithOp::Mul, to_f64(col(0)), float(1.5))), ("c", col(2))])
        .aggregate(vec![("c", col(1))], vec![agg("s", AggFunc::Sum, Some(col(0))), agg("n", AggFunc::Count, None)])
        .join(scan("t", &[2, 0]).project(vec![("d", col(0)), ("e", null(Int64))]), &[(0, 0)])
        .sort(vec![key])
        .limit(3)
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
    let wrong = Expr::Literal(Int64, nexus_types::Value::Bool(true));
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
    let future = print(&sample()).replacen("nqir 1", "nqir 2", 1);
    for bad in ["", "(", ")", "(nqir)", "(nqir 1 (tables) (plan))", "\"", &deep, &future] {
        assert!(parse(bad).is_err());
    }
    assert!(decode(b"").is_err());
    assert!(decode(b"NQIR").is_err());
    let mut nested = b"NQIR\x01\x00".to_vec();
    nested.extend([1u8, 4].repeat(300_000));
    assert!(decode(&nested).is_err());
    // A huge declared list length must not cause a huge allocation.
    assert!(decode(b"NQIR\x01\xff\xff\xff\xff\xff\xff\xff\xff\x7f").is_err());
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
