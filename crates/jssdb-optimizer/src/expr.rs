//! Expression helpers shared by the rewriter and the estimator.

use jssdb_jqir::{ArithOp, CmpOp, Expr, expr_field};
use jssdb_types::{DataType, Schema, Value, to_text};

pub fn children(e: &Expr) -> Vec<&Expr> {
    match e {
        Expr::Column(_) | Expr::Literal(..) => vec![],
        Expr::Arith(_, a, b) | Expr::Compare(_, a, b) | Expr::And(a, b) | Expr::Or(a, b) | Expr::Concat(a, b) => vec![a, b],
        Expr::Not(a) | Expr::IsNull(a) | Expr::ToF64(a) | Expr::Text(_, a) | Expr::DatePart(_, a) | Expr::Zone(_, a) | Expr::ToText(_, a) | Expr::FromText(_, a) | Expr::Round(_, a) => vec![a],
        Expr::If(c, a, b) => vec![c, a, b],
        Expr::Long(_, args) | Expr::Call(_, args) => args.iter().collect(),
    }
}

/// Rebuild `e` with every child replaced.
pub fn map_children(e: &Expr, f: &mut impl FnMut(&Expr) -> Expr) -> Expr {
    let mut g = |x: &Expr| Box::new(f(x));
    match e {
        Expr::Column(_) | Expr::Literal(..) => e.clone(),
        Expr::Arith(op, a, b) => Expr::Arith(*op, g(a), g(b)),
        Expr::Compare(op, a, b) => Expr::Compare(*op, g(a), g(b)),
        Expr::And(a, b) => Expr::And(g(a), g(b)),
        Expr::Or(a, b) => Expr::Or(g(a), g(b)),
        Expr::Not(a) => Expr::Not(g(a)),
        Expr::IsNull(a) => Expr::IsNull(g(a)),
        Expr::ToF64(a) => Expr::ToF64(g(a)),
        Expr::If(c, a, b) => Expr::If(g(c), g(a), g(b)),
        Expr::Text(f, a) => Expr::Text(f.clone(), g(a)),
        Expr::DatePart(p, a) => Expr::DatePart(*p, g(a)),
        Expr::Zone(z, a) => Expr::Zone(*z, g(a)),
        Expr::Long(f, args) => Expr::Long(*f, args.iter().map(|a| *g(a)).collect()),
        Expr::Call(f, args) => Expr::Call(*f, args.iter().map(|a| *g(a)).collect()),
        Expr::Concat(a, b) => Expr::Concat(g(a), g(b)),
        Expr::ToText(m, a) => Expr::ToText(*m, g(a)),
        Expr::FromText(r, a) => Expr::FromText(*r, g(a)),
        Expr::Round(r, a) => Expr::Round(*r, g(a)),
    }
}

pub fn size(e: &Expr) -> usize {
    1 + children(e).into_iter().map(size).sum::<usize>()
}

pub fn for_each_column(e: &Expr, f: &mut impl FnMut(usize)) {
    if let Expr::Column(i) = e {
        f(*i);
    }
    children(e).into_iter().for_each(|c| for_each_column(c, f));
}

/// Only i64 arithmetic, the strict reading of texts and rounding to an i64 can fail. `input` must be the schema `e` was validated on.
pub fn infallible(e: &Expr, input: &Schema) -> bool {
    let int = matches!(e, Expr::Arith(..))
        && !matches!(expr_field(e, input), Ok((DataType::Float64, _)));
    let other = match e {
        Expr::FromText(r, _) => r.strict,
        Expr::Round(r, _) => r.can_fail(),
        Expr::Long(..) => true,
        Expr::Call(f, _) => f.can_fail(),
        _ => false,
    };
    !int && !other && children(e).into_iter().all(|c| infallible(c, input))
}

/// Replace `$i` by `with[i]`.
pub fn substitute(e: &Expr, with: &[Expr]) -> Expr {
    match e {
        Expr::Column(i) => with[*i].clone(),
        _ => map_children(e, &mut |c| substitute(c, with)),
    }
}

/// Size of `substitute(e, with)`, without building it.
pub fn substituted_size(e: &Expr, with: &[Expr]) -> usize {
    match e {
        Expr::Column(i) => size(&with[*i]),
        _ => 1 + children(e).into_iter().map(|c| substituted_size(c, with)).sum::<usize>(),
    }
}

pub fn conjuncts<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    if let Expr::And(a, b) = e {
        conjuncts(a, out);
        conjuncts(b, out);
    } else {
        out.push(e);
    }
}

/// Whether two expressions are the same. `==` alone would identify the literals 0.0 and
/// -0.0, and dividing by them differs.
pub fn same(a: &Expr, b: &Expr) -> bool {
    a == b && format!("{a:?}") == format!("{b:?}")
}

/// Balanced, because the depth of an expression is limited.
pub fn balanced(parts: &[Expr], join: fn(Box<Expr>, Box<Expr>) -> Expr) -> Expr {
    match parts {
        [p] => p.clone(),
        _ => {
            let (a, b) = parts.split_at(parts.len() / 2);
            join(balanced(a, join).into(), balanced(b, join).into())
        }
    }
}

/// `column op literal`, with the operands in either order.
pub fn column_op_literal(e: &Expr) -> Option<(usize, CmpOp, &Value)> {
    let Expr::Compare(op, a, b) = e else { return None };
    match (&**a, &**b) {
        (Expr::Column(c), Expr::Literal(_, v)) => Some((*c, *op, v)),
        (Expr::Literal(_, v), Expr::Column(c)) => Some((*c, op.flip(), v)),
        _ => None,
    }
}

/// Texts joined in a plan may double again and again, so there they stay short.
const MAX_JOINED: usize = 1 << 12;

/// Evaluate as the specification says; `None` where it demands an error, or the text would be very long.
pub fn eval(e: &Expr, row: &[Value]) -> Option<Value> {
    let bool3 = |v: &Value| if let Value::Bool(b) = v { Some(*b) } else { None };
    let from3 = |b: Option<bool>| b.map_or(Value::Null, Value::Bool);
    Some(match e {
        Expr::Column(i) => row[*i].clone(),
        Expr::Literal(_, v) => v.clone(),
        Expr::Arith(op, a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Int64(a), Value::Int64(b)) => Value::Int64(match op {
                ArithOp::Add => a.checked_add(b)?,
                ArithOp::Sub => a.checked_sub(b)?,
                ArithOp::Mul => a.checked_mul(b)?,
                ArithOp::Div => a.checked_div(b)?,
            }),
            (Value::Float64(a), Value::Float64(b)) => Value::Float64(match op {
                ArithOp::Add => a + b,
                ArithOp::Sub => a - b,
                ArithOp::Mul => a * b,
                ArithOp::Div => a / b,
            }),
            _ => Value::Null,
        },
        Expr::Compare(op, a, b) => {
            let (a, b) = (eval(a, row)?, eval(b, row)?);
            let null = a.is_null() || b.is_null();
            if null { Value::Null } else { Value::Bool(op.matches(a.semantic_cmp(&b))) }
        }
        Expr::And(a, b) => from3(match (bool3(&eval(a, row)?), bool3(&eval(b, row)?)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (a, b) => a.and(b),
        }),
        Expr::Or(a, b) => from3(match (bool3(&eval(a, row)?), bool3(&eval(b, row)?)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (a, b) => a.and(b),
        }),
        Expr::Not(a) => from3(bool3(&eval(a, row)?).map(|b| !b)),
        Expr::IsNull(a) => Value::Bool(eval(a, row)?.is_null()),
        Expr::If(c, a, b) => eval(if bool3(&eval(c, row)?) == Some(true) { a } else { b }, row)?,
        Expr::Concat(a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Utf8(a), Value::Utf8(b)) if a.len() + b.len() > MAX_JOINED => return None,
            (Value::Utf8(a), Value::Utf8(b)) => Value::Utf8(a + &b),
            _ => Value::Null,
        },
        Expr::ToText(m, a) => to_text(*m, &eval(a, row)?),
        Expr::Round(r, a) => match eval(a, row)? {
            Value::Float64(x) => r.apply(x).ok()?,
            _ => Value::Null,
        },
        Expr::FromText(r, a) => match eval(a, row)? {
            Value::Utf8(s) => r.read(&s).ok()?,
            _ => Value::Null,
        },
        Expr::Text(f, a) => f.apply(&eval(a, row)?),
        Expr::Call(f, args) => match f.apply(&args.iter().map(|a| eval(a, row)).collect::<Option<Vec<_>>>()?).ok()? {
            Value::Utf8(s) if s.len() > MAX_JOINED => return None,
            v => v,
        },
        Expr::Long(f, args) => f.apply(&args.iter().map(|a| eval(a, row)).collect::<Option<Vec<_>>>()?).ok()?,
        Expr::Zone(z, a) => match eval(a, row)? {
            Value::Int64(t) => Value::Int64(z.of(t)),
            _ => Value::Null,
        },
        Expr::DatePart(p, a) => match eval(a, row)? {
            Value::Int64(d) => Value::Int64(p.of(d)),
            _ => Value::Null,
        },
        Expr::ToF64(a) => match eval(a, row)? {
            Value::Int64(v) => Value::Float64(v as f64),
            _ => Value::Null,
        },
    })
}
