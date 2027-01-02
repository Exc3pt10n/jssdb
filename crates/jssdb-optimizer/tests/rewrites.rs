//! The intended rewrites happen, and the forbidden ones do not.

use jssdb_jqir::{build::*, *};
use jssdb_optimizer::{Statistics, rewrite};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Field, Value};

/// `big(a i64, b i64?, x f64)` has 200 rows, `small(k i64, y f64)` 10.
fn setup() -> (Database, Statistics) {
    let table = |rows: i64, fields: Vec<Field>| {
        let value = |i: i64, f: &Field| match f.ty {
            DataType::Int64 => Value::Int64(i),
            _ => Value::Float64(i as f64),
        };
        let rows: Vec<Vec<Value>> = (0..rows).map(|i| fields.iter().map(|f| value(i, f)).collect()).collect();
        Table::from_rows(fields, &rows).unwrap()
    };
    let f = |n: &str, t, null| Field::new(n, t, null);
    let mut db = Database::default();
    let (int, float) = (DataType::Int64, DataType::Float64);
    db.insert("big", table(200, vec![f("a", int, false), f("b", int, true), f("x", float, false)]));
    db.insert("small", table(10, vec![f("k", int, false), f("y", float, false)]));
    let mut stats = Statistics::default();
    ["big", "small"].iter().for_each(|t| _ = stats.collect(t, db.table(t).unwrap()));
    (db, stats)
}

fn check(plan: Node, want: Node) {
    let (db, stats) = setup();
    let new = rewrite(&validate(plan.into_plan(&db), &db).unwrap(), &db, &stats);
    // The table list keeps the order of the original plan.
    let want = Plan { root: want, ..new.plan().clone() };
    assert_eq!(print(new.plan()), print(&want));
}

fn big() -> Node { scan("big", &[0, 1, 2]) }
fn small() -> Node { scan("small", &[0, 1]) }
fn lt(c: usize, v: i64) -> Expr { cmp(CmpOp::Lt, col(c), int(v)) }
fn plus_one(c: usize) -> Expr { arith(ArithOp::Add, col(c), int(1)) }
fn half(c: usize) -> Expr { arith(ArithOp::Mul, col(c), float(0.5)) }

#[test]
fn filter_moves_below_infallible_projection_only() {
    let p = || cmp(CmpOp::Gt, col(0), float(3.0));
    check(
        big().project(vec![("h", half(2)), ("a", col(0))]).filter(p()),
        big().filter(cmp(CmpOp::Gt, half(2), float(3.0))).project(vec![("h", half(2)), ("a", col(0))]),
    );
    // Overflow in a projected row must still be reported.
    let kept = || big().project(vec![("h", half(2)), ("a", plus_one(0))]).filter(p());
    check(kept(), kept());
}

#[test]
fn filters_merge_unless_the_upper_one_can_fail() {
    check(big().filter(lt(0, 5)).filter(lt(1, 6)), big().filter(and(lt(0, 5), lt(1, 6))));
    let kept = || big().filter(lt(0, 5)).filter(cmp(CmpOp::Eq, plus_one(0), int(3)));
    check(kept(), kept());
    let kept = || big().filter(cmp(CmpOp::Eq, plus_one(0), int(3))).filter(lt(0, 5));
    check(kept(), kept());
}

#[test]
fn filter_splits_into_join_sides() {
    let on: &[(usize, usize)] = &[(0, 0)];
    let across = || cmp(CmpOp::Lt, col(2), col(4));
    check(
        big().join(small(), on).filter(and(and(lt(1, 150), lt(3, 7)), across())),
        big().filter(lt(1, 150)).join(small().filter(lt(0, 7)), on).filter(across()),
    );
    // On rows that find no partner this would be a new error.
    let kept = || big().join(small(), on).filter(and(lt(1, 150), cmp(CmpOp::Lt, plus_one(0), int(9))));
    check(kept(), kept());
}

/// Conditions that all branches of an OR share, and what the branches say about one side.
#[test]
fn conditions_inside_or_move_below_a_join() {
    let on: &[(usize, usize)] = &[(0, 0)];
    let key = || cmp(CmpOp::Eq, col(3), col(0));
    let (cheap, near) = (|| lt(1, 150), |c, v| cmp(CmpOp::Gt, col(c), float(v)));
    // The key is checked by the join itself.
    let branch = |b, y| and(and(key(), cheap()), and(lt(0, b), near(4, y)));
    let either = || or(and(lt(0, 5), near(4, 1.0)), and(lt(0, 7), near(4, 2.0)));
    let want = |across| {
        big().filter(and(cheap(), or(lt(0, 5), lt(0, 7)))).join(small().filter(or(near(1, 1.0), near(1, 2.0))), on).filter(across)
    };
    check(big().join(small(), on).filter(or(branch(5, 1.0), branch(7, 2.0))), want(either()));
    // Nothing is derived twice.
    let above = || cmp(CmpOp::Lt, col(2), col(4));
    check(
        big().join(small(), on).filter(or(branch(5, 1.0), branch(7, 2.0))).filter(above()),
        want(and(either(), above())),
    );
    // One branch says nothing about the right side, and `x or (x and y)` is `x`.
    check(
        big().join(small(), on).filter(or(lt(1, 9), and(lt(1, 8), near(4, 1.0)))),
        big().filter(or(lt(1, 9), lt(1, 8))).join(small(), on).filter(or(lt(1, 9), and(lt(1, 8), near(4, 1.0)))),
    );
    check(big().filter(or(lt(0, 5), and(lt(1, 6), lt(0, 5)))), big().filter(lt(0, 5)));
    // Rows without a partner would appear if the right side of a left join lost some.
    let left = |r: Node| big().join_as(JoinKind::Left, r, on, None);
    let gone = || or(and(lt(0, 5), is_null(col(3))), and(lt(0, 7), is_null(col(4))));
    check(left(small()).filter(gone()), big().filter(or(lt(0, 5), lt(0, 7))).join_as(JoinKind::Left, small(), on, None).filter(gone()));
    // An error must not depend on where a condition is checked.
    let kept = || big().join(small(), on).filter(or(and(lt(0, 5), lt(1, 9)), and(lt(0, 5), cmp(CmpOp::Lt, plus_one(0), int(9)))));
    check(kept(), kept());
}

/// The output keeps its schema, although the column can no longer be NULL.
fn nullable(column: usize, ty: DataType) -> Expr {
    let yes = Expr::Literal(DataType::Bool, Value::Bool(true));
    Expr::If(yes.into(), col(column).into(), Expr::Literal(ty, Value::Null).into())
}

#[test]
fn a_left_join_becomes_an_inner_one_if_rows_without_a_partner_vanish() {
    let on: &[(usize, usize)] = &[(0, 0)];
    let left = |c| big().join_as(JoinKind::Left, small(), on, c);
    let near = |c, v| cmp(CmpOp::Gt, col(c), float(v));
    let sum = |n: Node| n.aggregate(vec![("a", col(0))], vec![agg("s", AggFunc::Count, Some(col(4)))]);
    // Without NULLs, counting values is counting rows.
    let rows = |n: Node| n.aggregate(vec![("a", col(0))], vec![agg("s", AggFunc::Count, None)]);
    let inner = || big().join(small().filter(near(1, 1.0)), on);
    check(sum(left(None).filter(near(4, 1.0))), rows(inner()));
    check(
        left(None).filter(near(4, 1.0)),
        inner().project(vec![
            ("a", col(0)),
            ("b", col(1)),
            ("x", col(2)),
            ("k", nullable(3, DataType::Int64)),
            ("y", nullable(4, DataType::Float64)),
        ]),
    );
    // The condition of the join holds for all rows that stay.
    check(sum(left(Some(lt(1, 9))).filter(near(4, 1.0))), rows(big().filter(lt(1, 9)).join(small().filter(near(1, 1.0)), on)));
    // These filters keep rows without a partner, or could fail for them.
    for f in [is_null(col(4)), or(near(4, 1.0), lt(1, 9)), and(near(4, 1.0), cmp(CmpOp::Lt, plus_one(3), int(9)))] {
        let n = sum(left(None).filter(f));
        check(n.clone(), n);
    }
}

#[test]
fn smaller_join_input_moves_to_the_right() {
    let names = || vec![("k", col(3)), ("y", col(4)), ("a", col(0)), ("b", col(1)), ("x", col(2))];
    check(small().join(big(), &[(0, 1)]), big().join(small(), &[(1, 0)]).project(names()));
    // The restoring projection disappears into the aggregate.
    let count = |c| vec![agg("n", AggFunc::Max, Some(col(c)))];
    check(
        small().join(big(), &[(0, 1)]).aggregate(vec![("k", col(0))], count(4)),
        big().join(small(), &[(1, 0)]).aggregate(vec![("k", col(3))], count(2)),
    );
}

#[test]
fn constants_fold_without_hiding_errors() {
    let one_plus_two = arith(ArithOp::Add, int(1), int(2));
    check(big().filter(cmp(CmpOp::Lt, col(0), one_plus_two)), big().filter(lt(0, 3)));
    check(big().filter(not(lt(0, 3))), big().filter(cmp(CmpOp::Ge, col(0), int(3))));
    check(big().filter(or(boolean(true), lt(0, 3))), big());
    let div = || cmp(CmpOp::Eq, arith(ArithOp::Div, int(1), int(0)), int(1));
    check(big().filter(div()), big().filter(div()));
    let kept = || big().filter(and(boolean(false), cmp(CmpOp::Eq, plus_one(0), int(1))));
    check(kept(), kept());
    // `1 + 2` never fails, but folding `false and null` would change nullability.
    let sum = arith(ArithOp::Add, int(1), int(2));
    let mixed = || and(boolean(false), null(DataType::Bool));
    check(big().project(vec![("c", sum), ("d", mixed())]), big().project(vec![("c", int(3)), ("d", mixed())]));
}

#[test]
fn only_useless_sorts_are_dropped() {
    let key = || vec![SortKey { column: 0, descending: true, nulls_first: false }];
    let count = || vec![agg("n", AggFunc::Count, None)];
    check(big().sort(key()).aggregate(vec![], count()), big().aggregate(vec![], count()));
    let kept = || big().sort(key()).limit(3).filter(lt(0, 5));
    check(kept(), kept());
    // Dropping the filter as well would make an unordered result ordered.
    let kept = || big().sort(key()).limit(3).filter(boolean(true));
    check(kept(), kept());
}

/// Plans at the depth limit cannot take the projection that a swap needs.
#[test]
fn depth_limit_falls_back() {
    let (db, stats) = setup();
    let mut n = small().join(big(), &[(0, 1)]);
    for i in 0..MAX_DEPTH - 1 {
        // Aggregates are not absorbed, so nothing makes the plan shallower.
        n = n.aggregate(vec![(if i % 2 == 0 { "k" } else { "l" }, col(0))], vec![]);
    }
    let v = validate(n.into_plan(&db), &db).unwrap();
    let new = rewrite(&v, &db, &stats);
    assert_eq!(new.output_schema(), v.output_schema());
}

/// Each projection doubles the size of the predicate moved below it.
#[test]
fn predicates_do_not_explode() {
    let (db, stats) = setup();
    let mut n = big().project(vec![("x", col(2))]);
    for _ in 0..60 {
        n = n.project(vec![("x", arith(ArithOp::Add, col(0), col(0)))]);
    }
    let v = validate(n.filter(cmp(CmpOp::Gt, col(0), float(1.0))).into_plan(&db), &db).unwrap();
    let new = rewrite(&v, &db, &stats);
    assert!(print(new.plan()).len() < 20_000);
}

/// `fact(k i64, v i64, w i64)` has 100,000 rows with 10,000 keys, and a sum over `w` can
/// overflow. `dim(id i64, tag i64)` has 10,000 rows.
fn check_reduced(plan: Node, want: Node) {
    let table = |rows: i64, names: &[&str], row: fn(i64) -> Vec<i64>| {
        let fields = names.iter().map(|n| Field::new(*n, DataType::Int64, false)).collect();
        let rows: Vec<Vec<Value>> = (0..rows).map(|i| row(i).into_iter().map(Value::Int64).collect()).collect();
        Table::from_rows(fields, &rows).unwrap()
    };
    let mut db = Database::default();
    db.insert("fact", table(100_000, &["k", "v", "w"], |i| vec![i % 10_000, i, i64::MAX - i]));
    db.insert("dim", table(10_000, &["id", "tag"], |i| vec![i, i * 7919 % 1000]));
    let mut stats = Statistics::default();
    ["fact", "dim"].iter().for_each(|t| _ = stats.collect(t, db.table(t).unwrap()));
    let new = rewrite(&validate(plan.into_plan(&db), &db).unwrap(), &db, &stats);
    let want = Plan { root: want, ..new.plan().clone() };
    assert_eq!(print(new.plan()), print(&want));
}

fn few() -> Node { scan("dim", &[0, 1]).filter(lt(1, 10)) }
fn sums(column: usize) -> Vec<Aggregate> { vec![agg("s", AggFunc::Sum, Some(col(column)))] }

#[test]
fn only_groups_that_a_join_needs_are_built() {
    let on: &[(usize, usize)] = &[(0, 0)];
    let grouped = |input: Node, c| input.aggregate(vec![("g", col(0))], sums(c));
    let fact = || scan("fact", &[0, 1, 2]);
    let keys = || few().project(vec![("reduced", col(0))]);
    let reduced = || fact().join_as(JoinKind::Semi, keys(), on, None);
    for kind in [JoinKind::Left, JoinKind::Semi, JoinKind::Anti] {
        check_reduced(few().join_as(kind, grouped(fact(), 1), on, None), few().join_as(kind, grouped(reduced(), 1), on, None));
        // A group that nobody asks for may overflow, and the error must stay.
        let kept = || few().join_as(kind, grouped(fact(), 2), on, None);
        check_reduced(kept(), kept());
        let kept = || few().join_as(kind, grouped(fact(), 1).filter(cmp(CmpOp::Lt, plus_one(1), int(5))), on, None);
        check_reduced(kept(), kept());
    }
    // The left rows of a left join all stay, whatever the right side has.
    let kept = || grouped(fact(), 1).join_as(JoinKind::Left, few(), on, None);
    check_reduced(kept(), kept());
    // All keys are needed.
    let kept = || scan("dim", &[0, 1]).join_as(JoinKind::Left, grouped(fact(), 1), on, None);
    check_reduced(kept(), kept());
}

#[test]
fn a_semi_join_moves_to_where_its_key_comes_from() {
    let on: &[(usize, usize)] = &[(0, 0)];
    let fact = || scan("fact", &[0, 1]);
    let dim = || scan("dim", &[0, 1]);
    for kind in [JoinKind::Semi, JoinKind::Anti] {
        let some = || if kind == JoinKind::Semi { few() } else { dim().filter(cmp(CmpOp::Ge, col(1), int(10))) };
        let want = |n: Node| n.join_as(kind, some().project(vec![("x", col(0))]), on, None);
        let all = || some().project(vec![("x", col(0))]);
        check_reduced(
            fact().aggregate(vec![("g", col(0))], sums(1)).join_as(kind, all(), on, None),
            want(fact()).aggregate(vec![("g", col(0))], sums(1)),
        );
        // On the right side of a left join, NULL would take the place of what is removed. A
        // semi join removes the rows without a partner anyway, which makes the join an inner one.
        let plan = || dim().join_as(JoinKind::Left, fact(), on, None).join_as(kind, all(), &[(3, 0)], None);
        let inner = || {
            let fact = fact().join_as(kind, all(), &[(1, 0)], None);
            dim().join(fact, on).project(vec![("id", col(0)), ("tag", col(1)), ("k", nullable(2, DataType::Int64)), ("v", nullable(3, DataType::Int64))])
        };
        check_reduced(plan(), if kind == JoinKind::Semi { inner() } else { plan() });
    }
}

#[test]
fn averages_add_up_integers() {
    let sum = |name, e| agg(name, AggFunc::Sum, Some(e));
    let count = |name, e| agg(name, AggFunc::Count, e);
    let by = || vec![("g", col(1))];
    check(
        big().aggregate(by(), vec![count("n", Some(col(0))), sum("s", to_f64(col(0))), count("m", None), sum("i", col(0)), sum("t", to_f64(col(1)))]),
        big().aggregate(by(), vec![count("n", None), sum("s", col(0)), sum("t", col(1))])
            .project(vec![("g", col(0)), ("n", col(1)), ("s", to_f64(col(2))), ("m", col(1)), ("i", col(2)), ("t", to_f64(col(3)))]),
    );
    // NULLs are not counted, and nothing is known about the size of a sum behind a join or an expression.
    for kept in [
        || big().aggregate(vec![], vec![agg("n", AggFunc::Count, Some(col(1))), agg("m", AggFunc::Count, None)]),
        || big().aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(to_f64(plus_one(0))))]),
        || big().join(small(), &[(0, 0)]).aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(to_f64(col(0))))]),
    ] {
        check(kept(), kept());
    }
    // Zeros of both signs are equal, but not what is divided by them.
    let least = |name, zero| agg(name, AggFunc::Min, Some(arith(ArithOp::Div, col(2), float(zero))));
    let kept = || big().aggregate(vec![], vec![least("a", 0.0), least("b", -0.0)]);
    check(kept(), kept());
}

/// A float has room for 53 bits, so longer integers are rounded before they are added.
#[test]
fn averages_of_long_integers_stay_sums_of_floats() {
    for (long, turned) in [((1i64 << 53) / 3, true), ((1 << 53) / 3 + 1, false), (i64::MIN, false)] {
        let mut db = Database::default();
        let rows: Vec<_> = [long, 1, 2].iter().map(|v| vec![Value::Int64(*v)]).collect();
        db.insert("t", Table::from_rows(vec![Field::new("a", DataType::Int64, false)], &rows).unwrap());
        let mut stats = Statistics::default();
        stats.collect("t", db.table("t").unwrap());
        let p = scan("t", &[0]).aggregate(vec![], vec![agg("s", AggFunc::Sum, Some(to_f64(col(0))))]);
        let new = rewrite(&validate(p.into_plan(&db), &db).unwrap(), &db, &stats);
        assert_eq!(matches!(new.root(), Node::Project { .. }), turned, "{long}");
    }
}
