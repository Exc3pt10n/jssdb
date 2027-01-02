//! The reference interpreter. Optimised for being obviously right, not fast.

use crate::memory::{Held, Memory, heap, row_bytes};
use crate::sort_rows;
use jssdb_jqir::{AggFunc, Aggregate, ArithOp, Edge, Expr, Frame, FrameFunc, FrameUnit, JoinKind, Node, SortKey, WindowFunc, Windowed, node_width};
use jssdb_storage::Database;
use jssdb_types::{Cancel, Error, ExactSum, Result, Value, WideMoments, canonical_f64, long, to_text};
use std::collections::BTreeMap;

type Row = Vec<Value>;

/// Count a row and return it.
fn keep(row: Row, held: &mut Held) -> Result<Row> {
    held.add(row_bytes(row.len()) + row.iter().map(heap).sum::<usize>())?;
    Ok(row)
}

/// `cancel` is checked in every loop over rows, but not within a sort.
pub fn run<'m>(node: &Node, db: &Database, memory: &'m Memory, cancel: &Cancel) -> Result<(Vec<Row>, Held<'m>)> {
    let run = |input: &Node| run(input, db, memory, cancel);
    let mut held = memory.nothing();
    let rows = match node {
        Node::Scan { table, columns } => {
            let t = db.table(table).expect("dependencies were checked");
            let row = |r| {
                cancel.check_at(r)?;
                keep(columns.iter().map(|c| t.columns()[*c].get(r)).collect(), &mut held)
            };
            (0..t.rows()).map(row).collect::<Result<_>>()?
        }
        Node::Filter { predicate, input } => {
            let (rows, all) = run(input)?;
            held = all;
            let mut out = Vec::new();
            for (i, row) in rows.into_iter().enumerate() {
                cancel.check_at(i)?;
                if matches!(eval(predicate, &row)?, Value::Bool(true)) {
                    out.push(row);
                }
            }
            out
        }
        Node::Project { exprs, input } => {
            let project = |(i, row): (usize, &Row)| {
                cancel.check_at(i)?;
                keep(exprs.iter().map(|(_, e)| eval(e, row)).collect::<Result<_>>()?, &mut held)
            };
            let (rows, _input) = run(input)?;
            rows.iter().enumerate().map(project).collect::<Result<_>>()?
        }
        Node::Aggregate { keys, aggs, input } => {
            let (rows, _input) = run(input)?;
            aggregate(keys, aggs, &rows, &mut held, cancel)?
        }
        Node::Join { kind, on, condition, left, right } => {
            let ((l, _left), (r, _right)) = (run(left)?, run(right)?);
            let hit = |a: &Row, b: &Row| {
                on.iter().all(|(i, j)| !a[*i].is_null() && !b[*j].is_null() && a[*i] == b[*j])
            };
            let (mut out, mut pairs) = (Vec::new(), 0);
            for a in &l {
                let mut matched = false;
                for b in &r {
                    cancel.check_at(pairs)?;
                    pairs += 1;
                    if !hit(a, b) {
                        continue;
                    }
                    let both = [a.as_slice(), b.as_slice()].concat();
                    if let Some(c) = condition
                        && !matches!(eval(c, &both)?, Value::Bool(true))
                    {
                        continue;
                    }
                    matched = true;
                    if matches!(kind, JoinKind::Inner | JoinKind::Left) {
                        out.push(keep(both, &mut held)?);
                    }
                }
                match kind {
                    JoinKind::Left if !matched => {
                        let nulls = vec![Value::Null; node_width(right)];
                        out.push(keep([a.as_slice(), &nulls].concat(), &mut held)?);
                    }
                    JoinKind::Semi if matched => out.push(keep(a.clone(), &mut held)?),
                    JoinKind::Anti if !matched => out.push(keep(a.clone(), &mut held)?),
                    _ => {}
                }
            }
            out
        }
        Node::Union { inputs } => {
            let mut out = Vec::new();
            for input in inputs {
                let (rows, all) = run(input)?;
                out.extend(rows);
                held.join(all);
            }
            out
        }
        Node::Window { partition, order, funcs, input } => {
            let (mut rows, all) = run(input)?;
            held = all;
            let first = partition.iter().map(|c| SortKey { column: *c, descending: false, nulls_first: false });
            sort_rows(&mut rows, &first.chain(order.iter().copied()).collect::<Vec<_>>());
            // The number of the peers that each row belongs to, without regard to partitions.
            let mut peers = vec![0usize; rows.len()];
            for i in 1..rows.len() {
                let same = order.iter().all(|k| rows[i - 1][k.column].semantic_cmp(&rows[i][k.column]).is_eq());
                peers[i] = peers[i - 1] + usize::from(!same);
            }
            let mut out = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                cancel.check_at(i)?;
                let mut new = row.clone();
                for w in funcs {
                    new.push(window(w, partition, order, &rows, &peers, i)?);
                }
                out.push(keep(new, &mut held)?);
            }
            out
        }
        Node::Sort { keys, input } => {
            let (mut rows, all) = run(input)?;
            held = all;
            sort_rows(&mut rows, keys);
            rows
        }
        Node::Limit { count, skip, input } => {
            let (mut rows, all) = run(input)?;
            held = all;
            let size = |n: &u64| usize::try_from(*n).unwrap_or(usize::MAX);
            rows.drain(..size(skip).min(rows.len()));
            rows.truncate(size(count));
            rows
        }
    };
    Ok((rows, held))
}

/// Except for `if`, all operands are evaluated, those of AND and OR included, so
/// whether an error is raised never depends on evaluation order.
fn eval(e: &Expr, row: &Row) -> Result<Value> {
    Ok(match e {
        Expr::Column(i) => row[*i].clone(),
        Expr::Literal(_, v) => v.clone(),
        Expr::Arith(op, a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Int64(a), Value::Int64(b)) => {
                if *op == ArithOp::Div && b == 0 {
                    return Err(Error::DivisionByZero);
                }
                let r = match op {
                    ArithOp::Add => a.checked_add(b),
                    ArithOp::Sub => a.checked_sub(b),
                    ArithOp::Mul => a.checked_mul(b),
                    ArithOp::Div => a.checked_div(b),
                };
                Value::Int64(r.ok_or(Error::Overflow)?)
            }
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
            if a.is_null() || b.is_null() {
                Value::Null
            } else {
                Value::Bool(op.matches(a.semantic_cmp(&b)))
            }
        }
        Expr::And(a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Bool(false), _) | (_, Value::Bool(false)) => Value::Bool(false),
            (Value::Bool(true), Value::Bool(true)) => Value::Bool(true),
            _ => Value::Null,
        },
        Expr::Or(a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Bool(true), _) | (_, Value::Bool(true)) => Value::Bool(true),
            (Value::Bool(false), Value::Bool(false)) => Value::Bool(false),
            _ => Value::Null,
        },
        Expr::Not(a) => match eval(a, row)? {
            Value::Bool(b) => Value::Bool(!b),
            _ => Value::Null,
        },
        Expr::IsNull(a) => Value::Bool(eval(a, row)?.is_null()),
        Expr::If(c, a, b) => {
            let chosen = if matches!(eval(c, row)?, Value::Bool(true)) { a } else { b };
            eval(chosen, row)?
        }
        Expr::Concat(a, b) => match (eval(a, row)?, eval(b, row)?) {
            (Value::Utf8(a), Value::Utf8(b)) => Value::Utf8(a + &b),
            _ => Value::Null,
        },
        Expr::ToText(m, a) => to_text(*m, &eval(a, row)?),
        Expr::Round(r, a) => match eval(a, row)? {
            Value::Float64(x) => r.apply(x)?,
            _ => Value::Null,
        },
        Expr::FromText(r, a) => match eval(a, row)? {
            Value::Utf8(s) => r.read(&s)?,
            _ => Value::Null,
        },
        Expr::Text(f, a) => f.apply(&eval(a, row)?),
        Expr::Long(f, args) => f.apply(&args.iter().map(|a| eval(a, row)).collect::<Result<Vec<_>>>()?)?,
        Expr::Call(f, args) => f.apply(&args.iter().map(|a| eval(a, row)).collect::<Result<Vec<_>>>()?)?,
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

/// `Value` keyed by semantic order, so NaN, NULL and signed zero group properly.
struct Key(Row);
impl PartialEq for Key {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Key {}
impl PartialOrd for Key {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Key {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        let mut pairs = self.0.iter().zip(&o.0).map(|(a, b)| a.semantic_cmp(b));
        pairs.find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
    }
}

fn canonical(v: Value) -> Value {
    match v {
        Value::Float64(f) => Value::Float64(canonical_f64(f)),
        v => v,
    }
}

fn aggregate(
    keys: &[(String, Expr)],
    aggs: &[Aggregate],
    rows: &[Row],
    held: &mut Held,
    cancel: &Cancel,
) -> Result<Vec<Row>> {
    let mut groups: BTreeMap<Key, Vec<Vec<Value>>> = BTreeMap::new();
    if keys.is_empty() {
        groups.insert(Key(vec![]), vec![Vec::new(); aggs.len()]);
    }
    for (i, row) in rows.iter().enumerate() {
        cancel.check_at(i)?;
        let key = keys.iter().map(|(_, e)| eval(e, row).map(canonical)).collect::<Result<_>>()?;
        let before = groups.len();
        let group = groups.entry(Key(key)).or_insert_with(|| vec![Vec::new(); aggs.len()]);
        for (a, seen) in aggs.iter().zip(group) {
            // COUNT(*) counts rows; everything else ignores NULL inputs.
            let v = a.arg.as_ref().map_or(Ok(Value::Bool(true)), |e| eval(e, row))?;
            let by = a.by.as_ref().map(|e| eval(e, row)).transpose()?;
            if !v.is_null() && !by.as_ref().is_some_and(Value::is_null) {
                // With two arguments they take turns.
                for v in std::iter::once(v).chain(by) {
                    held.add(size_of::<Value>() + heap(&v))?;
                    seen.push(v);
                }
            }
        }
        if groups.len() > before {
            held.add(row_bytes(keys.len()) + aggs.len() * size_of::<Row>())?;
        }
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(i, (key, inputs))| {
            cancel.check_at(i)?;
            let mut out = key.0;
            for (a, vals) in aggs.iter().zip(inputs) {
                out.push(finish(a.func, vals)?);
            }
            Ok(out)
        })
        .collect()
}

/// The value of a window function for the row at `i`, straight from its definition.
fn window(w: &Windowed, partition: &[usize], order: &[SortKey], rows: &[Row], peers: &[usize], i: usize) -> Result<Value> {
    let same = |j: usize, c: usize| rows[i][c].semantic_cmp(&rows[j][c]).is_eq();
    let inside = |j: &usize| partition.iter().all(|c| same(*j, *c));
    let peer = |j: &usize| inside(j) && order.iter().all(|k| same(*j, k.column));
    let at = |j: Option<usize>| match (j.filter(|j| *j < rows.len()).filter(inside), w.arg) {
        (Some(j), Some(c)) => rows[j][c].clone(),
        _ => Value::Null,
    };
    let start = (0..=i).find(inside).expect("the row itself");
    let first_peer = (0..=i).find(peer).expect("the row itself");
    let last_peer = (i..rows.len()).take_while(peer).last().expect("the row itself");
    let aggregate = |f, last: usize| {
        let values = rows[start..=last].iter().map(|r| w.arg.map_or(Value::Bool(true), |c| r[c].clone()));
        finish(f, values.filter(|v| !v.is_null()).collect())
    };
    let distance = |n: u64| usize::try_from(n).unwrap_or(usize::MAX);
    Ok(match w.func {
        WindowFunc::RowNumber => Value::Int64((i - start + 1) as i64),
        WindowFunc::Rank => Value::Int64((first_peer - start + 1) as i64),
        WindowFunc::DenseRank => {
            let mut firsts = rows[start..=i].to_vec();
            firsts.dedup_by(|a, b| order.iter().all(|k| a[k.column].semantic_cmp(&b[k.column]).is_eq()));
            Value::Int64(firsts.len() as i64)
        }
        WindowFunc::Lag(n) => at(i.checked_sub(distance(n))),
        WindowFunc::Lead(n) => at(i.checked_add(distance(n))),
        WindowFunc::Aggregate(f) => aggregate(f, last_peer)?,
        WindowFunc::Running(f) => aggregate(f, i)?,
        WindowFunc::Collect => {
            let all = rows[i..].iter().enumerate().take_while(|(j, _)| inside(&(i + j)));
            let texts: Vec<_> = all.filter_map(|(_, r)| match &r[w.arg.expect("validated argument")] {
                Value::Utf8(s) => Some(&**s),
                _ => None,
            }).collect();
            if i > start || texts.is_empty() { Value::Null } else { Value::Utf8(texts.concat()) }
        }
        WindowFunc::Framed(f, frame) => {
            let last = (i..rows.len()).take_while(inside).last().expect("the row itself");
            let frame: Vec<usize> = (start..=last).filter(|j| is_in_frame(frame, order, rows, peers, i, *j)).collect();
            let has = |j: &&usize| !rows[**j][w.arg.expect("validated argument")].is_null();
            match f {
                FrameFunc::Aggregate(f) => {
                    let values = frame.iter().map(|j| w.arg.map_or(Value::Bool(true), |c| rows[*j][c].clone()));
                    finish(f, values.filter(|v| !v.is_null()).collect())?
                }
                FrameFunc::First(skip) => at(frame.iter().find(|j| !skip || has(j)).copied()),
                FrameFunc::Last(skip) => at(frame.iter().rfind(|j| !skip || has(j)).copied()),
                FrameFunc::Nth(n) => at(frame.get(distance(n - 1)).copied()),
            }
        }
    })
}

/// Whether the row at `j` is in the frame of the one at `i`, both being in one partition.
fn is_in_frame(f: Frame, order: &[SortKey], rows: &[Row], peers: &[usize], i: usize, j: usize) -> bool {
    // How far `j` is behind `i`.
    let far = match f.unit {
        FrameUnit::Rows => j as i128 - i as i128,
        FrameUnit::Groups => peers[j] as i128 - peers[i] as i128,
        FrameUnit::Range if peers[i] == peers[j] => 0,
        FrameUnit::Range => match (order, &rows[i][order[0].column], &rows[j][order[0].column]) {
            ([k], Value::Int64(a), Value::Int64(b)) => (i128::from(*b) - i128::from(*a)) * if k.descending { -1 } else { 1 },
            _ => if j < i { i128::MIN } else { i128::MAX },
        },
    };
    // NULL is at any distance from NULL.
    let both_null = f.unit == FrameUnit::Range && peers[i] == peers[j] && matches!(order, [k] if rows[i][k.column].is_null());
    let starts = match f.from {
        Edge::First => true,
        Edge::Near(n) => far >= i128::from(n) || both_null,
        Edge::Last => false,
    };
    let ends = match f.to {
        Edge::First => false,
        Edge::Near(n) => far <= i128::from(n) || both_null,
        Edge::Last => true,
    };
    starts && ends
}

fn finish(func: AggFunc, vals: Vec<Value>) -> Result<Value> {
    if func == AggFunc::Count {
        return Ok(Value::Int64(vals.len() as i64));
    }
    if vals.is_empty() {
        return Ok(Value::Null);
    }
    Ok(match func {
        AggFunc::Min => canonical(vals.into_iter().min_by(Value::semantic_cmp).unwrap()),
        AggFunc::Max => canonical(vals.into_iter().max_by(Value::semantic_cmp).unwrap()),
        AggFunc::Squares => {
            let mut all = WideMoments::default();
            for v in vals {
                match v {
                    Value::Float64(x) => all.add(x),
                    Value::Int64(x) => all.add_int(x),
                    _ => unreachable!("validated aggregate"),
                }
            }
            Value::Float64(all.finish().expect("not empty"))
        }
        AggFunc::Quantile(share) => {
            let mut vals = vals;
            vals.sort_by(Value::semantic_cmp);
            let (at, rest) = share.place(vals.len());
            match (&vals[at], vals.get(at + 1)) {
                (Value::Float64(low), Some(Value::Float64(high))) if rest > 0 => {
                    Value::Float64(canonical_f64(share.between(canonical_f64(*low), canonical_f64(*high), rest)))
                }
                (v, _) => canonical(v.clone()),
            }
        }
        AggFunc::ArgMin | AggFunc::ArgMax => {
            let better = |a: &[Value], b: &[Value]| {
                let by = a[1].semantic_cmp(&b[1]);
                let by = if func == AggFunc::ArgMax { by.reverse() } else { by };
                by.then(a[0].semantic_cmp(&b[0]))
            };
            canonical(vals.chunks(2).min_by(|a, b| better(a, b)).expect("not empty")[0].clone())
        }
        AggFunc::LongSum => {
            // In two parts, because a part of the sum may need more than 128 bits.
            let (mut high, mut low) = (0i128, 0i128);
            for v in vals {
                let Value::Utf8(s) = v else { unreachable!("validated aggregate") };
                let v = long::value(&s)?;
                (high, low) = (high + (v >> 64), low + (v & i128::from(u64::MAX)));
            }
            let sum = (high + (low >> 64)).checked_mul(1 << 64).and_then(|s| s.checked_add(low & i128::from(u64::MAX)));
            Value::Utf8(long::encode(long::checked(sum.ok_or(Error::Overflow)?)?))
        }
        _ if matches!(vals[0], Value::Float64(_)) => {
            let mut s = ExactSum::new();
            for v in vals {
                if let Value::Float64(f) = v {
                    s.add(f);
                }
            }
            Value::Float64(s.finish())
        }
        _ => {
            // Overflow is judged on the final sum, never on a partial one.
            let ints = vals.iter().map(|v| if let Value::Int64(i) = v { i128::from(*i) } else { 0 });
            Value::Int64(i64::try_from(ints.sum::<i128>()).map_err(|_| Error::Overflow)?)
        }
    })
}
