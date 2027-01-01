//! Computes the rows of a query of system tables.

use super::Context;
use super::compile::{Agg, Cmp, E, Part, Plan, Sel, Sort, Source, Step};
use super::regex::Regex;
use super::tables::{self, Definition, Row};
use super::types::*;
use crate::postgres::wire::{Problem, Res, fail};
use jssdb_types::Value;
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::rc::Rc;

/// Bytes that a query may fill in total, roughly counted.
const MAX_BYTES: usize = 1 << 30;

/// Of a setting, by `set_config`.
pub struct Change {
    pub name: String,
    pub value: String,
    /// Only until the end of the transaction.
    pub local: bool,
}

type Index = Rc<HashMap<String, Vec<usize>>>;

pub struct Run<'a> {
    pub context: &'a Context<'a>,
    pub params: &'a [V],
    pub changes: RefCell<Vec<Change>>,
    /// Fails when the query is to stop.
    pub check: &'a dyn Fn() -> Res<()>,
    pub steps: Cell<usize>,
    pub bytes: Cell<usize>,
    pub tables: RefCell<HashMap<u32, Rc<Vec<Row>>>>,
    /// Results of queries that do not depend on those around them.
    pub plans: RefCell<HashMap<*const Plan, Rc<Vec<Row>>>>,
    /// The last rows of recursive queries by their numbers.
    pub last: RefCell<HashMap<usize, Rc<Vec<Row>>>>,
    /// The rows of a table by the key of a step.
    pub indexes: RefCell<HashMap<*const Step, Index>>,
    pub regexes: RefCell<HashMap<(String, bool), Rc<Regex>>>,
}

/// The rows that an expression can refer to.
#[derive(Clone, Copy, Default)]
struct Env<'e> {
    row: &'e [V],
    aggs: &'e [V],
    wins: &'e [V],
    sets: &'e [V],
    outer: Option<&'e Env<'e>>,
}

fn overflow() -> Problem {
    Problem::new("22003", "a number out of range")
}

/// Equal for equal values, as far as both have the same type.
fn key(values: &[V]) -> String {
    format!("{values:?}")
}

/// `None` if it cannot be known because of a NULL.
fn compare(a: &V, b: &V) -> Option<Ordering> {
    Some(match (a, b) {
        (V::Null, _) | (_, V::Null) => return None,
        (V::Int(a), V::Int(b)) => a.cmp(b),
        (V::Int(a), V::Float(b)) => jssdb_types::cmp_f64(*a as f64, *b),
        (V::Float(a), V::Int(b)) => jssdb_types::cmp_f64(*a, *b as f64),
        (V::Float(a), V::Float(b)) => jssdb_types::cmp_f64(*a, *b),
        (V::Text(a), V::Text(b)) => a.cmp(b),
        (V::Bool(a), V::Bool(b)) => a.cmp(b),
        // In arrays, NULL counts as a value behind all others.
        (V::Array(a), V::Array(b)) => {
            a.iter().zip(b.iter()).map(|(a, b)| sorted(a, b, false, false)).find(|o| o.is_ne()).unwrap_or(a.len().cmp(&b.len()))
        }
        _ => return None,
    })
}

fn sorted(a: &V, b: &V, descending: bool, nulls_first: bool) -> Ordering {
    match (a == &V::Null, b == &V::Null) {
        (true, true) => Ordering::Equal,
        (true, false) => if nulls_first { Ordering::Less } else { Ordering::Greater },
        (false, true) => if nulls_first { Ordering::Greater } else { Ordering::Less },
        _ => {
            let o = compare(a, b).unwrap_or(Ordering::Equal);
            if descending { o.reverse() } else { o }
        }
    }
}

fn boolean(o: Option<bool>) -> V {
    o.map_or(V::Null, V::Bool)
}

fn truth(v: &V) -> Option<bool> {
    if let V::Bool(b) = v { Some(*b) } else { None }
}

/// True if one is true, and unknown if one is unknown.
fn any(mut all: impl Iterator<Item = Res<Option<bool>>>) -> Res<Option<bool>> {
    all.try_fold(Some(false), |found, b| Ok(match (found, b?) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (None, _) | (_, None) => None,
        _ => Some(false),
    }))
}

fn like(text: &str, pattern: &str, escape: &str, fold: bool) -> bool {
    let chars = |s: &str| s.chars().map(|c| if fold { c.to_ascii_lowercase() } else { c }).collect::<Vec<_>>();
    let (text, raw, escape) = (chars(text), chars(pattern), escape.chars().next());
    // `None` for %, `Some(None)` for _.
    let mut pattern = vec![];
    let mut raw = raw.into_iter();
    while let Some(c) = raw.next() {
        pattern.push(match c {
            c if Some(c) == escape => Some(raw.next()),
            '%' => None,
            '_' => Some(None),
            c => Some(Some(c)),
        });
    }
    // On a mismatch, only the last % needs to take one more.
    let (mut t, mut p, mut back) = (0, 0, None);
    while t < text.len() {
        match pattern.get(p) {
            Some(None) => {
                back = Some((t, p));
                p += 1;
            }
            Some(Some(c)) if c.is_none_or(|c| c == text[t]) => (t, p) = (t + 1, p + 1),
            _ => match back {
                Some((from, at)) => {
                    back = Some((from + 1, at));
                    (t, p) = (from + 1, at + 1);
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(Option::is_none)
}

impl Run<'_> {
    fn tick(&self) -> Res<()> {
        self.steps.set(self.steps.get() + 1);
        if self.steps.get() % 1024 == 0 { (self.check)() } else { Ok(()) }
    }

    fn charge(&self, bytes: usize) -> Res<()> {
        self.bytes.set(self.bytes.get().saturating_add(bytes));
        if self.bytes.get() > MAX_BYTES {
            return fail("54000", "the query of system tables needs too much memory");
        }
        Ok(())
    }

    fn table(&self, def: &'static Definition) -> Rc<Vec<Row>> {
        self.tables.borrow_mut().entry(def.oid).or_insert_with(|| Rc::new(tables::rows(def, self.context))).clone()
    }

    /// The rows as the client gets them.
    pub fn result(&self, plan: &Plan) -> Res<Vec<Row>> {
        let rows = self.plan(plan, None)?;
        let mut rows = Rc::try_unwrap(rows).unwrap_or_else(|r| (*r).clone());
        for row in &mut rows {
            for (v, (_, ty)) in row.iter_mut().zip(&plan.columns) {
                if let V::Int(i) = v
                    && is_reg(*ty)
                {
                    *v = V::Named(*i, reg_name(*i, *ty, self.context).into());
                }
            }
        }
        Ok(rows)
    }

    fn plan(&self, plan: &Plan, outer: Option<&Env>) -> Res<Rc<Vec<Row>>> {
        if plan.correlated {
            return Ok(Rc::new(self.compute(plan, outer)?));
        }
        let at: *const Plan = plan;
        if let Some(rows) = self.plans.borrow().get(&at) {
            return Ok(rows.clone());
        }
        let rows = Rc::new(self.compute(plan, None)?);
        self.plans.borrow_mut().insert(at, rows.clone());
        Ok(rows)
    }

    fn compute(&self, plan: &Plan, outer: Option<&Env>) -> Res<Vec<Row>> {
        let mut rows: Vec<Row> = vec![];
        for (i, (part, all)) in plan.parts.iter().enumerate() {
            match part {
                Part::Select(s) => rows.extend(self.select(s, outer, plan.columns.len())?),
                Part::Plan(p) => rows.extend(self.plan(p, outer)?.iter().cloned()),
                Part::Recursive(first, next, number) => {
                    rows = self.plan(first, outer)?.to_vec();
                    if !all {
                        distinct(&mut rows, plan.columns.len());
                    }
                    let mut new = rows.clone();
                    // One recursive query can be in the middle of another one or of itself.
                    let before = self.last.borrow().get(number).cloned();
                    while !new.is_empty() {
                        self.last.borrow_mut().insert(*number, Rc::new(new));
                        new = self.compute(next, outer)?;
                        self.charge(size_of::<V>() * new.len() * plan.columns.len())?;
                        let known = rows.len();
                        rows.append(&mut new);
                        if !all {
                            distinct(&mut rows, plan.columns.len());
                        }
                        new = rows[known..].to_vec();
                    }
                    self.last.borrow_mut().extend(before.map(|b| (*number, b)));
                }
                Part::Values(values) => {
                    let env = Env { outer, ..Env::default() };
                    for v in values {
                        rows.push(self.all(v, &env)?);
                    }
                }
            }
            if i > 0 && !all {
                distinct(&mut rows, plan.columns.len());
            }
        }
        if !plan.order.is_empty() {
            rows.sort_by(|a, b| {
                let by = |s: &Sort| sorted(&a[s.column], &b[s.column], s.descending, s.nulls_first);
                plan.order.iter().map(by).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
            });
        }
        if !plan.first_of.is_empty() {
            let mut seen = std::collections::HashSet::new();
            rows.retain(|r| seen.insert(plan.first_of.iter().map(|c| key(&r[*c..=*c])).collect::<Vec<_>>()));
        }
        let env = Env { outer, ..Env::default() };
        let count = |e: &Option<E>| match e.as_ref().map(|e| self.eval(e, &env)).transpose()? {
            Some(V::Int(n)) => usize::try_from(n).map(Some).map_err(|_| Problem::new("2201W", "LIMIT and OFFSET must not be negative")),
            _ => Ok(None),
        };
        if let Some(n) = count(&plan.offset)? {
            rows.drain(..n.min(rows.len()));
        }
        if let Some(n) = count(&plan.limit)? {
            rows.truncate(n);
        }
        rows.iter_mut().for_each(|r| r.truncate(plan.columns.len()));
        Ok(rows)
    }

    fn holds(&self, all: &[E], env: &Env) -> Res<bool> {
        for e in all {
            if truth(&self.eval(e, env)?) != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn all(&self, all: &[E], env: &Env) -> Res<Vec<V>> {
        all.iter().map(|e| self.eval(e, env)).collect()
    }

    fn index(&self, step: &Step, rows: &[Row]) -> Res<Index> {
        // A subquery joins the same tables again and again, but the last rows of a recursion change.
        let stays = !matches!(step.source, Source::Last(_));
        if let Some(index) = self.indexes.borrow().get(&std::ptr::from_ref(step)).filter(|_| stays) {
            return Ok(index.clone());
        }
        let mut index: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, r) in rows.iter().enumerate() {
            self.tick()?;
            let k: Vec<V> = step.keys.iter().map(|(_, c)| r[*c].clone()).collect();
            index.entry(key(&k)).or_default().push(i);
        }
        let index = Rc::new(index);
        self.indexes.borrow_mut().insert(step, index.clone());
        Ok(index)
    }

    fn join(&self, step: &Step, left: Vec<Row>, outer: Option<&Env>) -> Res<Vec<Row>> {
        let mut out = vec![];
        let fixed = match &step.source {
            Source::Table(def) => Some(self.table(def)),
            Source::Plan(p, _) if !p.correlated => Some(self.plan(p, None)?),
            Source::Last(number) => self.last.borrow().get(number).cloned(),
            _ => None,
        };
        let index = match &fixed {
            Some(rows) if !step.keys.is_empty() => self.index(step, rows)?,
            _ => Rc::default(),
        };
        for l in left {
            let env = Env { row: &l, outer, ..Env::default() };
            let wanted = step.keys.iter().map(|(e, _)| self.eval(e, &env)).collect::<Res<Vec<_>>>()?;
            let own;
            let (rows, picked) = match (&fixed, &step.source) {
                (Some(rows), _) if step.keys.is_empty() => (&**rows, None),
                (Some(rows), _) => (&**rows, Some(index.get(&key(&wanted)).map_or(&[][..], |v| v))),
                (None, Source::Set(name, args, ordinality)) => {
                    own = Rc::new(self.set(name, args, &env)?.into_iter().zip(1..).map(|(v, n)| {
                        let mut row = match v {
                            V::Array(r) if *name == "_pg_expandarray" => r.to_vec(),
                            v => vec![v],
                        };
                        row.extend(ordinality.then_some(V::Int(n)));
                        row
                    }).collect::<Vec<_>>());
                    (&*own, None)
                }
                (None, Source::One(e)) => {
                    own = Rc::new(vec![vec![self.eval(e, &env)?]]);
                    (&*own, None)
                }
                (None, Source::Plan(p, up)) => {
                    let mut around = Some(&env);
                    for _ in 0..*up {
                        around = around.and_then(|e| e.outer);
                    }
                    own = self.plan(p, around)?;
                    (&*own, None)
                }
                (None, Source::Table(_) | Source::Last(_)) => return fail("XX000", "a table without rows"),
            };
            let mut matched = false;
            for i in 0..picked.map_or(rows.len(), <[usize]>::len) {
                self.tick()?;
                let r = &rows[picked.map_or(i, |p| p[i])];
                let equal = step.keys.iter().zip(&wanted).all(|((_, c), w)| compare(&r[*c], w) == Some(Ordering::Equal));
                if !equal {
                    continue;
                }
                let row: Row = l.iter().chain(&r[..step.width]).cloned().collect();
                let env = Env { row: &row, outer, ..Env::default() };
                if let Some(on) = &step.outer
                    && !self.holds(on, &env)?
                {
                    continue;
                }
                matched = true;
                if self.holds(&step.filters, &env)? {
                    self.charge(size_of::<V>() * row.len())?;
                    out.push(row);
                }
            }
            if !matched && step.outer.is_some() {
                let mut row = l;
                row.resize(step.start + step.width, V::Null);
                if self.holds(&step.filters, &Env { row: &row, outer, ..Env::default() })? {
                    out.push(row);
                }
            }
        }
        Ok(out)
    }

    fn select(&self, s: &Sel, outer: Option<&Env>, visible: usize) -> Res<Vec<Row>> {
        let mut rows = vec![vec![]];
        if !self.holds(&s.first, &Env { outer, ..Env::default() })? {
            rows.clear();
        }
        for step in &s.steps {
            rows = self.join(step, rows, outer)?;
        }
        // Each with the results of the aggregates.
        let mut rows: Vec<(Row, Vec<V>)> = if s.grouped {
            let mut groups: Vec<Vec<Row>> = vec![];
            let mut known = HashMap::new();
            for row in rows {
                self.tick()?;
                let k = key(&self.all(&s.group, &Env { row: &row, outer, ..Env::default() })?);
                let i = *known.entry(k).or_insert(groups.len());
                if i == groups.len() {
                    groups.push(vec![]);
                }
                groups[i].push(row);
            }
            if groups.is_empty() && s.group.is_empty() {
                groups.push(vec![]);
            }
            let width = s.steps.last().map_or(0, |s| s.start + s.width);
            let mut out = vec![];
            for group in groups {
                let aggs = s.aggs.iter().map(|a| self.aggregate(a, &group, outer)).collect::<Res<Vec<_>>>()?;
                let row = group.into_iter().next().unwrap_or_else(|| vec![V::Null; width]);
                let env = Env { row: &row, aggs: &aggs, outer, ..Env::default() };
                if self.holds(s.having.as_slice(), &env)? {
                    out.push((row, aggs));
                }
            }
            out
        } else {
            rows.into_iter().map(|r| (r, vec![])).collect()
        };
        let mut numbers = vec![vec![V::Null; s.wins.len()]; rows.len()];
        for (w, (partition, order)) in s.wins.iter().enumerate() {
            let mut keyed = vec![];
            for (i, (row, aggs)) in rows.iter().enumerate() {
                let env = Env { row, aggs, outer, ..Env::default() };
                keyed.push((key(&self.all(partition, &env)?), self.sort_key(order, &env)?, i));
            }
            keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| by(order, &a.1, &b.1)));
            let mut n = 0;
            for i in 0..keyed.len() {
                n = if i > 0 && keyed[i].0 == keyed[i - 1].0 { n + 1 } else { 1 };
                numbers[keyed[i].2][w] = V::Int(n);
            }
        }
        let mut out = vec![];
        for ((row, aggs), wins) in rows.drain(..).zip(&numbers) {
            self.tick()?;
            let mut env = Env { row: &row, aggs: &aggs, wins, outer, ..Env::default() };
            if s.sets.is_empty() {
                out.push(self.all(&s.items, &env)?);
                continue;
            }
            // Functions with several rows go side by side.
            let sets = s.sets.iter().map(|(name, args)| self.set(name, args, &env)).collect::<Res<Vec<_>>>()?;
            for i in 0..sets.iter().map(Vec::len).max().unwrap_or(0) {
                let now: Vec<V> = sets.iter().map(|s| s.get(i).cloned().unwrap_or(V::Null)).collect();
                env = Env { row: &row, aggs: &aggs, wins, sets: &now, outer };
                self.charge(size_of::<V>() * s.items.len())?;
                out.push(self.all(&s.items, &env)?);
            }
        }
        if s.distinct {
            distinct(&mut out, visible);
        }
        Ok(out)
    }

    fn sort_key(&self, order: &[(E, Sort)], env: &Env) -> Res<Vec<V>> {
        order.iter().map(|(e, _)| self.eval(e, env)).collect()
    }

    fn aggregate(&self, a: &Agg, rows: &[Row], outer: Option<&Env>) -> Res<V> {
        let mut values = vec![];
        for row in rows {
            self.tick()?;
            let env = Env { row, outer, ..Env::default() };
            if let Some(f) = &a.filter
                && truth(&self.eval(f, &env)?) != Some(true)
            {
                continue;
            }
            let args = self.all(&a.args, &env)?;
            // Only array_agg and count(*) take NULL into account.
            if a.name != "array_agg" && args.first() == Some(&V::Null) {
                continue;
            }
            values.push((self.sort_key(&a.order, &env)?, args));
        }
        values.sort_by(|x, y| by(&a.order, &x.0, &y.0));
        let mut values: Vec<Row> = values.into_iter().map(|(_, args)| args).collect();
        if a.distinct {
            distinct(&mut values, 1);
        }
        let first = values.iter().map(|v| v.first().unwrap_or(&V::Null));
        let better = |wanted: Ordering| first.clone().cloned().reduce(|a, b| if compare(&b, &a) == Some(wanted) { b } else { a }).unwrap_or(V::Null);
        Ok(match a.name {
            "count" => V::Int(values.len() as i64),
            "min" => better(Ordering::Less),
            "max" => better(Ordering::Greater),
            _ if values.is_empty() => V::Null,
            "array_agg" => V::Array(Rc::new(first.cloned().collect())),
            "bool_or" => V::Bool(first.clone().any(|v| *v == V::Bool(true))),
            "bool_and" | "every" => V::Bool(first.clone().all(|v| *v == V::Bool(true))),
            "sum" if a.float => V::Float(first.map(|v| match v { V::Float(f) => *f, V::Int(i) => *i as f64, _ => 0.0 }).sum()),
            "sum" => V::Int(first.map(|v| if let V::Int(i) = v { *i } else { 0 }).try_fold(0i64, i64::checked_add).ok_or_else(overflow)?),
            "string_agg" => {
                let mut s = String::new();
                for (i, v) in values.iter().enumerate() {
                    if let [V::Text(t), by] = &v[..] {
                        if let V::Text(by) = by
                            && i > 0
                        {
                            s += by;
                        }
                        s += t;
                        self.charge(t.len())?;
                    }
                }
                text(s)
            }
            name => return fail("XX000", format!("the aggregate {name}")),
        })
    }

    /// The values of a function that returns several rows.
    fn set(&self, name: &str, args: &[E], env: &Env) -> Res<Vec<V>> {
        let args = self.all(args, env)?;
        if args.contains(&V::Null) {
            return Ok(vec![]);
        }
        let numbers = |from: i64, n: usize| (0..n as i64).map(move |i| V::Int(from + i));
        Ok(match (name, &args[..]) {
            ("unnest", [V::Array(a)]) => a.to_vec(),
            // Rights are always the default ones, which the tables show as NULL.
            ("aclexplode", _) => vec![],
            ("generate_subscripts", [V::Array(a), V::Int(first)]) => numbers(*first, a.len()).collect(),
            ("_pg_expandarray", [V::Array(a)]) => a.iter().cloned().zip(numbers(1, a.len())).map(|(x, n)| V::Array(Rc::new(vec![x, n]))).collect(),
            ("generate_series", [V::Int(from), V::Int(to), step @ ..]) => {
                let step = if let [V::Int(s)] = step { *s } else { 1 };
                if step == 0 {
                    return fail("22023", "the step must not be zero");
                }
                let mut out = vec![];
                let mut at = Some(*from);
                while let Some(i) = at.filter(|i| if step > 0 { i <= to } else { i >= to }) {
                    self.tick()?;
                    self.charge(size_of::<V>())?;
                    out.push(V::Int(i));
                    at = i.checked_add(step);
                }
                out
            }
            _ => return fail("42883", format!("wrong arguments for {name}")),
        })
    }

    fn regex(&self, pattern: &str, fold: bool) -> Res<Rc<Regex>> {
        let k = (pattern.to_string(), fold);
        if let Some(r) = self.regexes.borrow().get(&k) {
            return Ok(r.clone());
        }
        let r = Rc::new(Regex::new(pattern, fold)?);
        self.regexes.borrow_mut().insert(k, r.clone());
        Ok(r)
    }

    fn eval(&self, e: &E, env: &Env) -> Res<V> {
        let eval = |e: &E| self.eval(e, env);
        Ok(match e {
            E::Const(v) => v.clone(),
            E::Param(i) => self.params.get(*i).cloned().unwrap_or(V::Null),
            E::Col(up, i) => {
                let mut env = env;
                for _ in 0..*up {
                    env = env.outer.ok_or_else(|| Problem::new("XX000", "a subquery without its outer query"))?;
                }
                env.row[*i].clone()
            }
            E::Agg(i) => env.aggs[*i].clone(),
            E::Win(i) => env.wins[*i].clone(),
            E::Set(i) => env.sets[*i].clone(),
            E::Member(e, i) => match eval(e)? {
                V::Array(items) => items[*i].clone(),
                _ => V::Null,
            },
            E::Index(a, i, first) => match (eval(a)?, eval(i)?) {
                (V::Array(a), V::Int(i)) => i.checked_sub(*first).and_then(|i| usize::try_from(i).ok()).and_then(|i| a.get(i).cloned()).unwrap_or(V::Null),
                _ => V::Null,
            },
            E::Call("coalesce", args, _) => {
                for a in args {
                    let v = eval(a)?;
                    if v != V::Null {
                        return Ok(v);
                    }
                }
                V::Null
            }
            E::Call(name, args, types) => self.call(name, &self.all(args, env)?, types)?,
            E::Cast(e, from, to) => {
                let v = cast(&eval(e)?, *from, *to, self.context)?;
                if let V::Text(s) = &v {
                    self.charge(s.len())?;
                }
                v
            }
            E::And(all) => {
                let mut found = Some(true);
                for e in all {
                    match truth(&eval(e)?) {
                        Some(false) => return Ok(V::Bool(false)),
                        None => found = None,
                        _ => {}
                    }
                }
                boolean(found)
            }
            E::Or(all) => {
                let mut found = Some(false);
                for e in all {
                    match truth(&eval(e)?) {
                        Some(true) => return Ok(V::Bool(true)),
                        None => found = None,
                        _ => {}
                    }
                }
                boolean(found)
            }
            E::Not(e) => boolean(truth(&eval(e)?).map(|b| !b)),
            E::Minus(e) => match eval(e)? {
                V::Int(i) => V::Int(i.checked_neg().ok_or_else(overflow)?),
                V::Float(f) => V::Float(-f),
                _ => V::Null,
            },
            E::Compare(cmp, a, b, _) => boolean(compare(&eval(a)?, &eval(b)?).map(|o| cmp.holds(o))),
            E::Arith(op, a, b) => arithmetic(op, &eval(a)?, &eval(b)?)?,
            E::Regex(fold, a, p) => match (eval(a)?, eval(p)?) {
                (V::Text(a), V::Text(p)) => V::Bool(self.regex(&p, *fold)?.matches(&a)),
                _ => V::Null,
            },
            E::Like(fold, a, p, escape) => match (eval(a)?, eval(p)?, eval(escape)?) {
                (V::Text(a), V::Text(p), V::Text(e)) => V::Bool(like(&a, &p, &e, *fold)),
                _ => V::Null,
            },
            E::IsNull(e) => V::Bool(eval(e)? == V::Null),
            E::IsBool(e, b) => V::Bool(eval(e)? == V::Bool(*b)),
            E::Same(a, b) => {
                let (a, b) = (eval(a)?, eval(b)?);
                V::Bool(compare(&a, &b).map_or(a == b, Ordering::is_eq))
            }
            E::Between(e, low, high) => {
                let e = eval(e)?;
                let low = compare(&e, &eval(low)?).map(Ordering::is_ge);
                let high = compare(&e, &eval(high)?).map(Ordering::is_le);
                boolean(match (low, high) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                })
            }
            E::In(e, list) => {
                let e = eval(e)?;
                boolean(any(list.iter().map(|i| Ok(compare(&e, &eval(i)?).map(Ordering::is_eq))))?)
            }
            E::Each(cmp, e, all, array) => match (eval(e)?, eval(array)?) {
                (e, V::Array(items)) => boolean(each(*cmp, &e, *all, items.iter())?),
                _ => V::Null,
            },
            E::EachRow(cmp, e, all, plan) => {
                let e = eval(e)?;
                boolean(each(*cmp, &e, *all, self.plan(plan, Some(env))?.iter().map(|r| &r[0]))?)
            }
            E::Case(operand, whens, otherwise) => {
                let operand = operand.as_ref().map(|e| eval(e)).transpose()?;
                for (when, then) in whens {
                    let v = eval(when)?;
                    let holds = match &operand {
                        None => v == V::Bool(true),
                        Some(o) => compare(o, &v) == Some(Ordering::Equal),
                    };
                    if holds {
                        return eval(then);
                    }
                }
                eval(otherwise)?
            }
            E::Query(plan) => match &self.plan(plan, Some(env))?[..] {
                [] => V::Null,
                [row] => row[0].clone(),
                _ => return fail("21000", "a subquery that is used as a value returned more than one row"),
            },
            E::Exists(plan) => V::Bool(!self.plan(plan, Some(env))?.is_empty()),
            E::Array(items) => {
                self.charge(size_of::<V>() * items.len())?;
                V::Array(Rc::new(self.all(items, env)?))
            }
            E::ArrayQuery(plan) => V::Array(Rc::new(self.plan(plan, Some(env))?.iter().map(|r| r[0].clone()).collect())),
        })
    }

    fn call(&self, name: &str, args: &[V], types: &[u32]) -> Res<V> {
        let c = self.context;
        let shown = |i: usize| match &args[i] {
            V::Null => Ok(String::new()),
            // Unlike a conversion, which makes it `true`.
            V::Bool(b) if name.starts_with("concat") => Ok(if *b { "t" } else { "f" }.into()),
            v => Ok::<_, Problem>(match cast(v, types[i], TEXT, c)? { V::Text(s) => s.to_string(), _ => String::new() }),
        };
        // These take NULL for a value.
        match name {
            "nullif" => return Ok(if compare(&args[0], &args[1]) == Some(Ordering::Equal) { V::Null } else { args[0].clone() }),
            "greatest" | "least" => {
                let wanted = if name == "least" { Ordering::Less } else { Ordering::Greater };
                let values = args.iter().filter(|v| **v != V::Null).cloned();
                return Ok(values.reduce(|a, b| if compare(&b, &a) == Some(wanted) { b } else { a }).unwrap_or(V::Null));
            }
            "concat" => {
                let s = (0..args.len()).map(shown).collect::<Res<Vec<_>>>()?.concat();
                self.charge(s.len())?;
                return Ok(text(s));
            }
            "concat_ws" if args[0] != V::Null => {
                let parts = (1..args.len()).filter(|i| args[*i] != V::Null).map(shown).collect::<Res<Vec<_>>>()?;
                let s = parts.join(&shown(0)?);
                self.charge(s.len())?;
                return Ok(text(s));
            }
            "format_type" => {
                let V::Int(oid) = args[0] else { return Ok(V::Null) };
                return Ok(text(show_type(oid, if let Some(V::Int(m)) = args.get(1) { *m } else { -1 })));
            }
            // Names and values in turn.
            "row_to_json" | "json_build_object" => {
                let (colon, comma) = if name == "row_to_json" { (":", ",") } else { (" : ", ", ") };
                let mut parts = vec![];
                for i in (0..args.len()).step_by(2) {
                    let Some(v) = args.get(i + 1) else { return fail("22023", "a name without a value for json_build_object") };
                    if args[i] == V::Null {
                        return fail("22004", "a name for json_build_object must not be NULL");
                    }
                    let value = match kind(types[i + 1]) {
                        _ if *v == V::Null => "null".into(),
                        Kind::Bool | Kind::Int | Kind::Float if types[i + 1] != OID && !is_reg(types[i + 1]) => shown(i + 1)?,
                        Kind::Array | Kind::Record => return Err(Problem::unsupported(format!("arrays in {name}"))),
                        _ if types[i + 1] == JSON => shown(i + 1)?,
                        _ => json(&shown(i + 1)?),
                    };
                    parts.push(format!("{}{colon}{value}", json(&shown(i)?)));
                }
                let s = format!("{{{}}}", parts.join(comma));
                self.charge(s.len())?;
                return Ok(text(s));
            }
            "array_cat" => {
                return Ok(match (&args[0], &args[1]) {
                    (V::Null, v) | (v, V::Null) => v.clone(),
                    (V::Array(a), V::Array(b)) => {
                        self.charge(size_of::<V>() * (a.len() + b.len()))?;
                        V::Array(Rc::new(a.iter().chain(b.iter()).cloned().collect()))
                    }
                    _ => V::Null,
                });
            }
            "array_to_string" => {
                let (V::Array(items), V::Text(by)) = (&args[0], &args[1]) else { return Ok(V::Null) };
                let null = if let Some(V::Text(n)) = args.get(2) { Some(n.to_string()) } else { None };
                let elem = element(types[0]).unwrap_or(TEXT);
                let mut parts = vec![];
                for i in items.iter() {
                    match cast(i, elem, TEXT, c)? {
                        V::Text(s) => parts.push(s.to_string()),
                        _ => parts.extend(null.clone()),
                    }
                }
                let s = parts.join(by);
                self.charge(s.len())?;
                return Ok(text(s));
            }
            "string_to_array" => {
                let V::Text(s) = &args[0] else { return Ok(V::Null) };
                let parts: Vec<String> = match &args[1] {
                    _ if s.is_empty() => vec![],
                    V::Text(by) if by.is_empty() => vec![s.to_string()],
                    V::Text(by) => s.split(&**by).map(String::from).collect(),
                    _ => s.chars().map(String::from).collect(),
                };
                self.charge(size_of::<V>() * parts.len() + s.len())?;
                let null = args.get(2);
                return Ok(V::Array(Rc::new(parts.into_iter().map(text).map(|p| if Some(&p) == null { V::Null } else { p }).collect())));
            }
            // There are no comments, defaults, rules and the like that they could show.
            "col_description" | "obj_description" | "shobj_description" | "pg_get_constraintdef" | "pg_get_expr" | "pg_get_function_arguments"
            | "pg_get_function_identity_arguments" | "pg_get_function_result" | "pg_get_functiondef" | "pg_get_indexdef" | "pg_get_partkeydef"
            | "pg_get_ruledef" | "pg_get_serial_sequence" | "pg_get_statisticsobjdef_columns" | "pg_get_triggerdef"
            | "inet_server_addr" | "inet_server_port" => return Ok(V::Null),
            "pg_get_viewdef" => {
                let oid = match &args[0] {
                    V::Int(oid) => Some(*oid),
                    V::Text(name) => tables::table_number(name, self.context),
                    _ => None,
                };
                return Ok(oid.and_then(|oid| tables::view_definition(oid, self.context)).map_or(V::Null, text));
            }
            _ if args.contains(&V::Null) => return Ok(V::Null),
            _ => {}
        }
        let chars = |s: &str| s.chars().collect::<Vec<char>>();
        let part = |s: &[char], from: i64, to: i64| {
            let at = |i: i64| usize::try_from(i).unwrap_or(0).min(s.len());
            text(s[at(from)..at(to).max(at(from))].iter().collect::<String>())
        };
        let trim = |s: &str, left: bool, right: bool| {
            let set = if let Some(V::Text(set)) = args.get(1) { chars(set) } else { vec![' '] };
            let s = if left { s.trim_start_matches(&set[..]) } else { s };
            text(if right { s.trim_end_matches(&set[..]) } else { s })
        };
        Ok(match (name, args) {
            ("||", _) => {
                let s = shown(0)? + &shown(1)?;
                self.charge(s.len())?;
                text(s)
            }
            ("abs", [V::Int(i)]) => V::Int(i.checked_abs().ok_or_else(overflow)?),
            // All arrays here have one dimension.
            ("array_length" | "array_upper" | "array_lower", [V::Array(a), V::Int(1)]) if !a.is_empty() => {
                let first = i64::from(!matches!(types[0], INT2VECTOR | OIDVECTOR));
                V::Int(match name { "array_length" => a.len() as i64, "array_lower" => first, _ => first + a.len() as i64 - 1 })
            }
            ("array_length" | "array_upper" | "array_lower", _) => V::Null,
            ("cardinality", [V::Array(a)]) => V::Int(a.len() as i64),
            ("array_position", [V::Array(a), v]) => a.iter().position(|i| compare(i, v) == Some(Ordering::Equal)).map_or(V::Null, |i| V::Int(i as i64 + 1)),
            ("btrim", [V::Text(s), ..]) => trim(s, true, true),
            ("ltrim", [V::Text(s), ..]) => trim(s, true, false),
            ("rtrim", [V::Text(s), ..]) => trim(s, false, true),
            ("char_length" | "length", [V::Text(s)]) => V::Int(s.chars().count() as i64),
            ("lower", [V::Text(s)]) => text(s.to_lowercase()),
            ("upper", [V::Text(s)]) => text(s.to_uppercase()),
            ("left", [V::Text(s), V::Int(n)]) => {
                let s = chars(s);
                part(&s, 0, if *n < 0 { s.len() as i64 + n } else { *n })
            }
            ("right", [V::Text(s), V::Int(n)]) => {
                let s = chars(s);
                part(&s, if *n < 0 { -n } else { s.len() as i64 - n }, s.len() as i64)
            }
            ("substr" | "substring", [V::Text(s), V::Int(from), rest @ ..]) => {
                let s = chars(s);
                let from = from.saturating_sub(1);
                let to = match rest {
                    [V::Int(n)] if *n < 0 => return fail("22011", "a negative length for substring"),
                    [V::Int(n)] => from.saturating_add(*n),
                    _ => s.len() as i64,
                };
                part(&s, from, to)
            }
            ("position" | "strpos", [V::Text(s), V::Text(what)]) => V::Int(s.find(&**what).map_or(0, |i| s[..i].chars().count() as i64 + 1)),
            ("split_part", [V::Text(s), V::Text(by), V::Int(n)]) => {
                let parts: Vec<&str> = if by.is_empty() { vec![s] } else { s.split(&**by).collect() };
                let i = if *n < 0 { parts.len() as i64 + n } else { n - 1 };
                text(usize::try_from(i).ok().and_then(|i| parts.get(i)).unwrap_or(&""))
            }
            ("replace", [V::Text(s), V::Text(from), V::Text(to)]) => {
                if from.is_empty() {
                    return Ok(args[0].clone());
                }
                self.charge(s.len() + s.matches(&**from).count().saturating_mul(to.len()))?;
                text(s.replace(&**from, to))
            }
            ("quote_ident", [V::Text(s)]) => text(quote(s)),
            ("current_schemas", [V::Bool(all)]) => V::Array(Rc::new(if *all { vec![text("pg_catalog"), text("public")] } else { vec![text("public")] })),
            ("current_setting", [V::Text(n), rest @ ..]) => match c.settings.get(&n.to_lowercase()) {
                Ok((_, v)) => text(v),
                Err(_) if rest == [V::Bool(true)] => V::Null,
                Err(p) => return Err(p),
            },
            ("set_config", [V::Text(n), V::Text(v), V::Bool(local)]) => {
                self.changes.borrow_mut().push(Change { name: n.to_lowercase(), value: v.to_string(), local: *local });
                args[1].clone()
            }
            ("has_table_privilege" | "has_any_column_privilege" | "has_column_privilege" | "has_schema_privilege" | "has_database_privilege", [.., V::Text(p)]) => {
                // Several can be asked for at once, of which one is enough.
                let possible = |p: &str| match p.trim().to_lowercase().split(" with ").next().unwrap_or_default() {
                    "select" | "usage" | "connect" => true,
                    "insert" | "update" | "delete" => c.writable,
                    _ => false,
                };
                V::Bool(p.split(',').any(possible))
            }
            ("pg_tablespace_location", _) => text(""),
            ("pg_is_wal_replay_paused", _) => V::Bool(false),
            ("has_function_privilege" | "pg_has_role", _) => V::Bool(true),
            ("pg_table_is_visible", [V::Int(oid)]) => tables::table_name(*oid, c).map_or(V::Null, |(s, _)| V::Bool(s != "information_schema")),
            ("pg_type_is_visible" | "pg_function_is_visible" | "pg_collation_is_visible", _) => V::Bool(true),
            ("pg_encoding_to_char", [V::Int(n)]) => text(match *n { tables::UTF8 => "UTF8", 0 => "SQL_ASCII", _ => "" }),
            ("pg_get_userbyid", [V::Int(oid)]) => text(if *oid == tables::OWNER { c.user.into() } else { format!("unknown (OID={oid})") }),
            ("pg_is_other_temp_schema" | "pg_relation_is_publishable", _) => V::Bool(false),
            ("pg_my_temp_schema", _) => V::Int(0),
            ("pg_table_size" | "pg_relation_size" | "pg_total_relation_size", [V::Int(oid), rest @ ..]) => {
                // Besides the rows, PostgreSQL has other parts such as 'fsm'.
                let main = !matches!(rest, [V::Text(p)] if &**p != "main");
                tables::table_size(*oid, c).map_or(V::Null, |n| V::Int(if main { n } else { 0 }))
            }
            ("pg_indexes_size", _) => V::Int(0),
            ("pg_database_size", _) => V::Int(c.tables.values().filter_map(|oid| tables::table_size(*oid, c)).sum()),
            ("pg_size_pretty", [V::Int(n)]) => text(pretty(*n)),
            ("to_regclass" | "to_regtype" | "to_regnamespace", [V::Text(s)]) => {
                let to = match name { "to_regclass" => REGCLASS, "to_regtype" => REGTYPE, _ => REGNAMESPACE };
                reg_number(s, to, c).map_or(V::Null, V::Int)
            }
            _ => return Err(Problem::unsupported(format!("the function {name} with these arguments"))),
        })
    }
}

fn each<'v>(cmp: Cmp, e: &V, all: bool, mut items: impl Iterator<Item = &'v V>) -> Res<Option<bool>> {
    // ALL holds if there is none for which the comparison does not.
    let holds = |i: &V| compare(e, i).map(|o| cmp.holds(o));
    Ok(if all { any(items.by_ref().map(|i| Ok(holds(i).map(|b| !b))))?.map(|b| !b) } else { any(items.by_ref().map(|i| Ok(holds(i))))? })
}

fn by(order: &[(E, Sort)], a: &[V], b: &[V]) -> Ordering {
    let one = |(i, (_, s)): (usize, &(E, Sort))| sorted(&a[i], &b[i], s.descending, s.nulls_first);
    order.iter().enumerate().map(one).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
}

/// Keeps the first of all rows that are equal in the first `n` columns.
fn distinct(rows: &mut Vec<Row>, n: usize) {
    let mut seen = std::collections::HashSet::new();
    rows.retain(|r| seen.insert(key(&r[..n.min(r.len())])));
}

fn arithmetic(op: &str, a: &V, b: &V) -> Res<V> {
    let float = |v: &V| match v {
        V::Int(i) => Some(*i as f64),
        V::Float(f) => Some(*f),
        _ => None,
    };
    let zero = || Problem::new("22012", "division by zero");
    if let (V::Int(a), V::Int(b)) = (a, b) {
        let r = match op {
            "+" => a.checked_add(*b),
            "-" => a.checked_sub(*b),
            "*" => a.checked_mul(*b),
            "/" | "%" if *b == 0 => return Err(zero()),
            "/" => a.checked_div(*b),
            "%" => Some(a.wrapping_rem(*b)),
            "&" => Some(a & b),
            _ => Some(a | b),
        };
        return r.map(V::Int).ok_or_else(overflow);
    }
    let (Some(a), Some(b)) = (float(a), float(b)) else { return Ok(V::Null) };
    Ok(V::Float(match op {
        "+" => a + b,
        "-" => a - b,
        "*" => a * b,
        "/" | "%" if b == 0.0 => return Err(zero()),
        "/" => a / b,
        _ => a % b,
    }))
}

/// As `pg_size_pretty`: the unit changes from 10 of the next one on.
fn pretty(n: i64) -> String {
    if n.unsigned_abs() < 10 * 1024 {
        return format!("{n} bytes");
    }
    // Twice the value, to round half of a unit up.
    let mut half = i128::from(n) / 512;
    for unit in ["kB", "MB", "GB", "TB"] {
        if half.unsigned_abs() < 2 * 10 * 1024 - 1 || unit == "TB" {
            return format!("{} {unit}", (half + half.signum()) / 2);
        }
        half /= 1024;
    }
    unreachable!("TB is the last unit")
}

/// A text in JSON.
fn json(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out += "\\n",
            '\t' => out += "\\t",
            '\r' => out += "\\r",
            c if c < ' ' => out += &format!("\\u{:04x}", c as u32),
            c => out.push(c),
        }
    }
    out + "\""
}

fn quote(name: &str) -> String {
    let plain = name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !["all", "and", "as", "case", "check", "column", "create", "default", "desc", "distinct", "end", "from", "grant", "group", "having", "in",
            "limit", "not", "null", "offset", "on", "or", "order", "select", "table", "then", "to", "union", "user", "when", "where", "with"].contains(&name);
    if plain { name.into() } else { format!("\"{}\"", name.replace('"', "\"\"")) }
}

/// The names of functions by their numbers.
fn functions() -> impl Iterator<Item = (i64, &'static str)> {
    include_str!("functions.txt").lines().filter_map(|l| {
        let mut parts = l.split('|');
        Some((parts.next()?.parse().ok()?, parts.next()?))
    })
}

/// The text for a number of a type such as `regclass`.
fn reg_name(oid: i64, ty: u32, c: &Context) -> String {
    let name = match ty {
        _ if oid == 0 => Some("-".into()),
        REGCLASS => tables::table_name(oid, c).map(|(s, n)| if s == "information_schema" { format!("{s}.{}", quote(n)) } else { quote(n) }),
        REGTYPE => Some(show_type(oid, -1)).filter(|t| t != "???"),
        REGNAMESPACE => tables::NAMESPACES.iter().find(|(o, _)| *o == oid).map(|(_, n)| n.to_string()),
        REGPROC => functions().find(|(o, _)| *o == oid).map(|(_, n)| n.into()),
        _ => (oid == tables::OWNER).then(|| quote(c.user)),
    };
    name.unwrap_or_else(|| oid.to_string())
}

fn reg_number(s: &str, ty: u32, c: &Context) -> Option<i64> {
    let s = s.trim();
    if s == "-" {
        return Some(0);
    }
    if s.starts_with(|c: char| c.is_ascii_digit()) {
        return s.parse().ok();
    }
    let plain = s.strip_prefix("pg_catalog.").unwrap_or(s).trim_matches('"');
    match ty {
        REGCLASS => tables::table_number(s, c),
        REGTYPE => parse_type(s).map(i64::from),
        REGNAMESPACE => tables::NAMESPACES.iter().find(|(_, n)| *n == plain).map(|(o, _)| *o),
        REGPROC => functions().find(|(_, n)| *n == plain).map(|(o, _)| o),
        _ => (plain == c.user).then_some(tables::OWNER),
    }
}

pub fn cast(v: &V, from: u32, to: u32, c: &Context) -> Res<V> {
    Ok(match (v, kind(to)) {
        (V::Null, _) => V::Null,
        (V::Text(s), _) if is_reg(to) => match reg_number(s, to, c) {
            Some(oid) => V::Int(oid),
            None if to == REGCLASS => return fail("42P01", format!("unknown table '{s}'")),
            None => return fail("42704", format!("unknown {} '{s}'", show_type(to.into(), -1).trim_start_matches("reg"))),
        },
        (V::Text(s), Kind::Text) => {
            if to == CHAR { text(s.chars().take(1).collect::<String>()) } else { V::Text(s.clone()) }
        }
        (V::Text(s), _) => parse(s, to)?,
        (V::Array(items), Kind::Array) => {
            let (from, to) = (element(from).unwrap_or(TEXT), element(to).unwrap_or(TEXT));
            V::Array(Rc::new(items.iter().map(|i| cast(i, from, to, c)).collect::<Res<_>>()?))
        }
        (V::Int(i), Kind::Text) if is_reg(from) => text(reg_name(*i, from, c)),
        (V::Bool(b), Kind::Text) => text(if *b { "true" } else { "false" }),
        (V::Array(items), Kind::Text) if element(from).is_some_and(is_reg) => {
            let elem = element(from).unwrap_or(TEXT);
            let items = items.iter().map(|i| cast(i, elem, TEXT, c)).collect::<Res<_>>()?;
            show(&V::Array(Rc::new(items)), from).map_or(V::Null, text)
        }
        (v, Kind::Text) => show(v, from).map_or(V::Null, text),
        (V::Bool(b), Kind::Int) => V::Int((*b).into()),
        (V::Int(i), Kind::Bool) => V::Bool(*i != 0),
        (V::Int(i), Kind::Int) => {
            let fits = match to {
                INT2 => i16::try_from(*i).is_ok(),
                INT4 => i32::try_from(*i).is_ok(),
                INT8 => true,
                _ => u32::try_from(*i).is_ok(),
            };
            if !fits {
                return Err(overflow());
            }
            V::Int(*i)
        }
        (V::Int(i), Kind::Float) => V::Float(*i as f64),
        (V::Float(f), Kind::Float) => V::Float(*f),
        (V::Float(f), Kind::Int) if f.abs() < 9e18 => cast(&V::Int(f.round_ties_even() as i64), INT8, to, c)?,
        (V::Float(_), Kind::Int) => return Err(overflow()),
        (V::Bool(b), Kind::Bool) => V::Bool(*b),
        _ => return fail("42846", format!("cannot convert {} to {}", show_type(from.into(), -1), show_type(to.into(), -1))),
    })
}

/// What a function without arguments returns that is the same during the whole connection.
pub fn constant(name: &str, c: &Context) -> Option<(V, u32)> {
    let (_, v) = c.constants.iter().find(|(n, _)| *n == name)?;
    Some(match v {
        Value::Utf8(s) if name == "version" => (text(s), TEXT),
        Value::Utf8(s) => (text(s), NAME),
        Value::Int64(i) => (V::Int(*i), INT4),
        Value::Bool(b) => (V::Bool(*b), BOOL),
        Value::Float64(f) => (V::Float(*f), FLOAT8),
        Value::Null => (V::Null, TEXT),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        // As PostgreSQL 16 shows them.
        for (n, want) in [(0, "0 bytes"), (10239, "10239 bytes"), (10240, "10 kB"), (10751, "10 kB"), (10752, "11 kB"), (-10752, "-11 kB"),
            (10 << 20, "10 MB"), ((10 << 20) - 1, "10 MB"), ((10 << 20) - 600, "10239 kB"), (123_456_789, "118 MB"), (i64::MAX, "8388608 TB")] {
            assert_eq!(pretty(n), want, "{n}");
        }
    }

    #[test]
    fn like_with_escapes() {
        for (t, p, want) in [("pg_x", "pg/_%", true), ("pgax", "pg/_%", false), ("abcabd", "%abd", true), ("", "%", true), ("", "", true), ("a", "", false),
            ("é1", "__", true), ("aXbXc", "a%b%c", true), ("ab", "a", false)] {
            assert_eq!(like(t, p, "/", false), want, "{t} {p}");
        }
        assert!(like("ABC", "a%", "\\", true) && !like("ABC", "a%", "\\", false));
    }
}
