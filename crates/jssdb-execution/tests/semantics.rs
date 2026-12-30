//! Hand-computed expectations for the rules in docs/jqir-specification.md,
//! checked on every backend.

use jssdb_execution::{Backend, Limits, VectorOptions, execute};
use jssdb_jqir::{build::*, *};
use jssdb_storage::{Database, Table, load_csv};
use jssdb_types::{DataType::*, Error, Field, Result, Value};

fn backends() -> Vec<Backend> {
    let v = VectorOptions::default();
    vec![
        Backend::Reference,
        Backend::Vectorized(v),
        Backend::Vectorized(VectorOptions::portable().with_threads(1)),
        Backend::Vectorized(v.with_batch(64).with_threads(3)),
    ]
}

fn run_all(db: &Database, root: Node) -> Result<Vec<Vec<Value>>> {
    let plan = validate(root.into_plan(db), db).expect("valid plan");
    let mut results = backends().into_iter().map(|b| execute(&plan, db, b, Limits::default()));
    let first = results.next().unwrap();
    for r in results {
        match (&first, &r) {
            (Ok(a), Ok(b)) => assert!(a.same_as(b), "{:?}\n{:?}", a.rows, b.rows),
            (a, b) => assert_eq!(a.as_ref().err(), b.as_ref().err()),
        }
    }
    first.map(|r| r.rows)
}

fn db(csv: &str) -> Database {
    let mut d = Database::default();
    d.insert("t", load_csv(csv).unwrap());
    d
}
fn i(v: i64) -> Value { Value::Int64(v) }
fn f(v: f64) -> Value { Value::Float64(v) }
fn s(v: &str) -> Value { Value::Utf8(v.into()) }
const N: Value = Value::Null;

fn sum(e: Expr) -> Vec<Aggregate> { vec![agg("s", AggFunc::Sum, Some(e))] }

#[test]
fn filter_projection_sum() {
    let d = db("a:i64,b:i64?\n1,10\n2,\n3,30\n4,40\n");
    let q = scan("t", &[0, 1])
        .filter(cmp(CmpOp::Gt, col(0), int(1)))
        .project(vec![("x", arith(ArithOp::Add, col(0), col(1)))])
        .aggregate(vec![], sum(col(0)));
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![i(33 + 44)]]);
}

#[test]
fn filter_keeps_only_true_not_null() {
    let d = db("b:i64?\n1\n\n3\n");
    let gt = || cmp(CmpOp::Gt, col(0), int(1));
    assert_eq!(run_all(&d, scan("t", &[0]).filter(gt())).unwrap(), vec![vec![i(3)]]);
    assert_eq!(run_all(&d, scan("t", &[0]).filter(not(gt()))).unwrap(), vec![vec![i(1)]]);
    assert_eq!(run_all(&d, scan("t", &[0]).filter(is_null(col(0)))).unwrap(), vec![vec![N]]);
    assert!(run_all(&d, scan("t", &[0]).filter(null(Bool))).unwrap().is_empty());
}

#[test]
fn three_valued_logic_truth_table() {
    let d = db("x:i64\n1\n");
    let vals = [Some(true), Some(false), None];
    let lit = |v: Option<bool>| v.map_or(null(Bool), boolean);
    let val = |v: Option<bool>| v.map_or(N, Value::Bool);
    for a in vals {
        for b in vals {
            let and_ = if a == Some(false) || b == Some(false) { Some(false) }
                else if a.is_none() || b.is_none() { None } else { Some(true) };
            let or_ = if a == Some(true) || b == Some(true) { Some(true) }
                else if a.is_none() || b.is_none() { None } else { Some(false) };
            let q = scan("t", &[0]).project(vec![
                ("and", and(lit(a), lit(b))),
                ("or", or(lit(a), lit(b))),
                ("not", not(lit(a))),
            ]);
            assert_eq!(run_all(&d, q).unwrap(), vec![vec![val(and_), val(or_), val(a.map(|x| !x))]]);
        }
    }
}

#[test]
fn integer_errors() {
    let d = db("a:i64,b:i64?\n9223372036854775807,1\n-9223372036854775808,-1\n5,0\n7,\n");
    let q = |op, keep: i64| {
        scan("t", &[0, 1])
            .filter(cmp(CmpOp::Eq, col(0), int(keep)))
            .project(vec![("x", arith(op, col(0), col(1)))])
    };
    assert_eq!(run_all(&d, q(ArithOp::Add, i64::MAX)), Err(Error::Overflow));
    assert_eq!(run_all(&d, q(ArithOp::Add, i64::MIN)), Err(Error::Overflow));
    assert_eq!(run_all(&d, q(ArithOp::Mul, i64::MIN)), Err(Error::Overflow));
    assert_eq!(run_all(&d, q(ArithOp::Div, i64::MIN)), Err(Error::Overflow));
    assert_eq!(run_all(&d, q(ArithOp::Div, 5)), Err(Error::DivisionByZero));
    assert_eq!(run_all(&d, q(ArithOp::Div, 7)).unwrap(), vec![vec![N]]);
    // Truncating division, and no error from rows the filter removed.
    let q = scan("t", &[0]).filter(cmp(CmpOp::Eq, col(0), int(7)));
    let q = q.project(vec![("x", arith(ArithOp::Div, int(-7), int(2)))]);
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![i(-3)]]);
}

#[test]
fn and_does_not_hide_errors() {
    let d = db("a:i64\n0\n");
    let div = cmp(CmpOp::Gt, arith(ArithOp::Div, int(1), col(0)), int(0));
    let q = scan("t", &[0]).filter(and(cmp(CmpOp::Ne, col(0), int(0)), div.clone()));
    assert_eq!(run_all(&d, q), Err(Error::DivisionByZero));
    // The supported way to guard: a separate filter below.
    let q = scan("t", &[0]).filter(cmp(CmpOp::Ne, col(0), int(0))).filter(div);
    assert_eq!(run_all(&d, q).unwrap(), Vec::<Vec<Value>>::new());
}

#[test]
fn integer_sum_overflow_is_judged_on_the_total() {
    let d = db("a:i64\n9223372036854775807\n1\n-1\n");
    let q = scan("t", &[0]).aggregate(vec![], sum(col(0)));
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![i(i64::MAX)]]);
    let d = db("a:i64\n9223372036854775807\n1\n");
    let q = scan("t", &[0]).aggregate(vec![], sum(col(0)));
    assert_eq!(run_all(&d, q), Err(Error::Overflow));
}

#[test]
fn float_sum_is_exact() {
    let d = db("a:f64\n1e100\n1\n-1e100\n");
    let q = scan("t", &[0]).aggregate(vec![], sum(col(0)));
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![f(1.0)]]);
}

#[test]
fn nan_and_signed_zero() {
    let d = db("a:f64\nNaN\n-0.0\n0.0\ninf\n");
    let count = |p| scan("t", &[0]).filter(p).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
    assert_eq!(run_all(&d, count(cmp(CmpOp::Eq, col(0), float(f64::NAN)))).unwrap(), vec![vec![i(1)]]);
    assert_eq!(run_all(&d, count(cmp(CmpOp::Gt, col(0), float(f64::INFINITY)))).unwrap(), vec![vec![i(1)]]);
    assert_eq!(run_all(&d, count(cmp(CmpOp::Eq, col(0), float(0.0)))).unwrap(), vec![vec![i(2)]]);
    let q = scan("t", &[0]).aggregate(vec![("k", col(0))], vec![agg("n", AggFunc::Count, None)]);
    assert_eq!(run_all(&d, q).unwrap().len(), 3);
    // MIN of {-0, +0} is +0 whatever the row order: 1/min must be +inf.
    let q = scan("t", &[0])
        .aggregate(vec![], vec![agg("m", AggFunc::Min, Some(col(0)))])
        .project(vec![("r", arith(ArithOp::Div, float(1.0), col(0)))]);
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![f(f64::INFINITY)]]);
}

#[test]
fn empty_input() {
    let d = db("a:i64\n");
    let aggs = || vec![agg("n", AggFunc::Count, None), agg("s", AggFunc::Sum, Some(col(0)))];
    assert_eq!(run_all(&d, scan("t", &[0]).aggregate(vec![], aggs())).unwrap(), vec![vec![i(0), N]]);
    assert!(run_all(&d, scan("t", &[0]).aggregate(vec![("k", col(0))], aggs())).unwrap().is_empty());
    assert!(run_all(&d, scan("t", &[0])).unwrap().is_empty());
}

#[test]
fn grouping_and_utf8_order() {
    let d = db("k:utf8?,v:i64\nb,1\n\"\",2\n,3\nb,4\nZ,5\né,6\n,7\n");
    let q = scan("t", &[0, 1])
        .aggregate(vec![("k", col(0))], sum(col(1)))
        .sort(vec![SortKey { column: 0, descending: false, nulls_first: true }]);
    let want = vec![
        vec![N, i(10)], vec![s(""), i(2)], vec![s("Z"), i(5)], vec![s("b"), i(5)], vec![s("é"), i(6)],
    ];
    assert_eq!(run_all(&d, q).unwrap(), want);
}

#[test]
fn sort_limit_breaks_ties_by_value() {
    let d = db("a:i64,b:i64?\n1,9\n1,2\n0,5\n1,\n");
    let key = |column, descending, nulls_first| SortKey { column, descending, nulls_first };
    let q = scan("t", &[0, 1]).sort(vec![key(0, true, false)]).limit(2);
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![i(1), i(2)], vec![i(1), i(9)]]);
    let q = scan("t", &[1]).sort(vec![key(0, true, true)]);
    assert_eq!(run_all(&d, q).unwrap(), vec![vec![N], vec![i(9)], vec![i(5)], vec![i(2)]]);
}

#[test]
fn join_semantics() {
    let mut d = db("k:f64?,a:i64\n1,1\n-0.0,2\nNaN,3\n,4\n1,5\n");
    d.insert("u", load_csv("j:f64?,b:utf8\n1,x\n1,y\n0.0,z\nNaN,n\n,null\n7,q\n").unwrap());
    let q = scan("t", &[0, 1]).join(scan("u", &[0, 1]), &[(0, 0)]).project(vec![("a", col(1)), ("b", col(3))]);
    let q = q.sort(vec![]);
    let want: Vec<_> = [(1, "x"), (1, "y"), (2, "z"), (3, "n"), (5, "x"), (5, "y")]
        .iter().map(|(a, b)| vec![i(*a), s(b)]).collect();
    assert_eq!(run_all(&d, q).unwrap(), want);
}

#[test]
fn schema_drift_and_limits_are_caught() {
    let mut d = db("a:i64\n1\n2\n");
    let plan = validate(scan("t", &[0]).into_plan(&d), &d).unwrap();
    let small = Limits { max_bytes: 1 };
    let sorted = validate(scan("t", &[0]).sort(vec![]).into_plan(&d), &d).unwrap();
    for b in backends() {
        assert!(matches!(execute(&plan, &d, b, small), Err(Error::ResourceLimit(_))));
        assert!(matches!(execute(&sorted, &d, b, small), Err(Error::ResourceLimit(_))));
    }
    d.insert("t", Table::from_rows(vec![Field::new("a", Float64, false)], &[]).unwrap());
    for b in backends() {
        assert!(matches!(execute(&plan, &d, b, Limits::default()), Err(Error::Validation(_))));
    }
}

#[test]
fn union_keeps_repeated_rows_and_the_first_names() {
    let d = db("a:i64,b:i64?,c:utf8\n1,10,x\n2,,y\n");
    let first = || scan("t", &[0, 2]);
    let second = || scan("t", &[1, 2]).filter(is_null(col(0)));
    let all = Node::Union { inputs: vec![first(), second(), first()] };
    let sorted = all.clone().sort(vec![]);
    let x = || vec![i(1), s("x")];
    let y = || vec![i(2), s("y")];
    assert_eq!(run_all(&d, sorted).unwrap(), vec![x(), x(), y(), y(), vec![N, s("y")]]);
    let plan = validate(all.clone().into_plan(&d), &d).unwrap();
    // Nullable as soon as one input is.
    assert_eq!(plan.output_schema().fields, vec![Field::new("a", Int64, true), Field::new("c", Utf8, false)]);
    // The consumer reads one column, and groups across inputs.
    let grouped = all.clone().aggregate(vec![("c", col(1))], vec![agg("n", AggFunc::Count, None)]).sort(vec![]);
    assert_eq!(run_all(&d, grouped).unwrap(), vec![vec![s("x"), i(2)], vec![s("y"), i(3)]]);
    // Both sides of a join. NULL matches nothing.
    let other = first().project(vec![("k", col(0))]).union(scan("t", &[0]));
    let joined = all.join(other, &[(0, 0)]).aggregate(vec![], vec![agg("n", AggFunc::Count, None)]);
    assert_eq!(run_all(&d, joined).unwrap(), vec![vec![i(8)]]);
    // An error in any input is one of the whole.
    let bad = first().union(first().project(vec![("a", arith(ArithOp::Div, col(0), int(0))), ("c", col(1))]));
    assert_eq!(run_all(&d, bad).unwrap_err(), Error::DivisionByZero);
}

#[test]
fn window_functions() {
    let d = db("g:utf8,o:i64?,v:i64?,x:f64,id:i64\na,2,5,-0.0,1\na,1,,1.5,2\nb,,7,nan,3\na,2,1,0.5,4\nb,3,2,2.0,5\na,,4,-1.0,6\n");
    let w = |name: &str, func, arg| Windowed { name: name.into(), func, arg };
    let asc = |column| SortKey { column, descending: false, nulls_first: false };
    let over = |partition: &[usize], order: Vec<SortKey>, funcs| {
        let n = scan("t", &[0, 1, 2, 3, 4]).window(partition, order, funcs);
        let width = node_width(&n);
        let exprs = (4..width).map(|c| (format!("c{c}"), col(c))).collect();
        run_all(&d, Node::Project { exprs, input: n.into() }.sort(vec![]))
    };
    // Rows 1 and 4 are peers; by all columns 4 comes first. NULL is last and its own peer.
    use WindowFunc::*;
    let ranks = vec![w("n", RowNumber, None), w("r", Rank, None), w("d", DenseRank, None)];
    let want = [[1, 3, 2, 2], [2, 1, 1, 1], [3, 2, 2, 2], [4, 2, 2, 2], [5, 1, 1, 1], [6, 4, 4, 3]];
    assert_eq!(over(&[0], vec![asc(1)], ranks).unwrap(), want.map(|r| r.map(i).to_vec()));
    let near = vec![w("l", Lag(1), Some(2)), w("m", Lead(2), Some(4)), w("z", Lag(u64::MAX), Some(0))];
    let want = [vec![i(1), i(1), N, N], vec![i(2), N, i(1), N], vec![i(3), i(2), N, N], vec![i(4), N, i(6), N], vec![i(5), N, N, N], vec![i(6), i(5), N, N]];
    assert_eq!(over(&[0], vec![asc(1)], near).unwrap(), want);
    // Peers see each other unless the frame ends at the row. Nothing but NULL sums to NULL.
    let sums = vec![w("s", Aggregate(AggFunc::Sum), Some(2)), w("t", Running(AggFunc::Sum), Some(2)), w("c", Running(AggFunc::Count), Some(2)), w("a", Aggregate(AggFunc::Count), None)];
    let want = [vec![i(1), i(6), i(6), i(2), i(3)], vec![i(2), N, N, i(0), i(1)], vec![i(3), i(9), i(9), i(2), i(2)], vec![i(4), i(6), i(1), i(1), i(3)], vec![i(5), i(2), i(2), i(1), i(1)], vec![i(6), i(10), i(10), i(3), i(4)]];
    assert_eq!(over(&[0], vec![asc(1)], sums).unwrap(), want);
    // Over everything. NaN is the largest number.
    let all = vec![w("s", Aggregate(AggFunc::Sum), Some(2)), w("m", Aggregate(AggFunc::Min), Some(3)), w("h", Aggregate(AggFunc::Max), Some(0)), w("r", Rank, None)];
    let got = over(&[], vec![], all).unwrap();
    assert_eq!(got, (1..7).map(|n| vec![i(n), i(19), f(-1.0), s("b"), i(1)]).collect::<Vec<_>>());
    let floats = over(&[0], vec![], vec![w("m", Aggregate(AggFunc::Max), Some(3)), w("s", Aggregate(AggFunc::Sum), Some(3))]).unwrap();
    assert!(matches!(floats[2][..], [_, Value::Float64(m), Value::Float64(s)] if m.is_nan() && s.is_nan()));
    assert_eq!(floats[0], vec![i(1), f(1.5), f(1.0)]);
    // Only a sum that a row sees can overflow.
    let d = db("a:i64\n9223372036854775807\n1\n-2\n");
    let sum = |func, descending| scan("t", &[0]).window(&[], vec![SortKey { column: 0, descending, nulls_first: false }], vec![w("s", func, Some(0))]);
    assert_eq!(run_all(&d, sum(Running(AggFunc::Sum), true)), Err(Error::Overflow));
    assert_eq!(run_all(&d, sum(Running(AggFunc::Sum), false).sort(vec![])).unwrap()[2], vec![i(i64::MAX), i(i64::MAX - 1)]);
    // No rows.
    let none = scan("t", &[0]).filter(boolean(false)).window(&[0], vec![], vec![w("s", RowNumber, None)]);
    assert!(run_all(&d, none).unwrap().is_empty());
}
