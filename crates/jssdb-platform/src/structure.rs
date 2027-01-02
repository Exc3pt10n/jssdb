//! Lines that people define themselves, such as those of a profit and loss statement: each selects
//! rows by their `Merkmale`, or is computed from the lines above it, in an order of its own.
//!
//! The view gets a column that says for each row which lines select it, one bit for each. So one
//! query is enough, and lines are put together as the nodes of a hierarchy are.

use crate::check::{Attributes, limit_sql};
use crate::database::ident;
use crate::formula::{Expr, number};
use crate::hierarchy::REST;
use crate::lights::Light;
use crate::model::{Limit, Line as Row, Planning, Project, Selected, Structure, Type};
use crate::planning::{Cell, CellUnit, FormLine, Key, NodeLine, Place};
use crate::report::{Line, compare, show_with, today};
use crate::total::{Totals, Unit, Units};
use jssdb_storage::Database;
use jssdb_types::{Field, Meaning, Value};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Stands between a `Kennzahl` and the version that it is compared with.
pub const DEVIATION: &str = " Abweichung zu ";
/// As many bits fit into the column.
pub const MAX_LINES: usize = 60;

impl Structure {
    /// The conditions of all lines and of `umfang`.
    pub fn limits(&self) -> impl Iterator<Item = &(String, usize, Limit)> {
        let lines = self.lines.iter().flat_map(|l| if let Selected::Rows { any, .. } = &l.what { &any[..] } else { &[] });
        lines.flatten().chain(&self.scope)
    }

    /// Each `Merkmal` or hierarchy that is named, with its line in the file.
    pub fn conditions(&self) -> impl Iterator<Item = (&String, usize)> {
        self.limits().map(|l| (&l.0, l.1)).chain(self.detail.iter().map(|d| (&d.0, d.1)))
    }

    /// The `Merkmale` that decide on the lines of a row.
    pub fn needs(&self) -> Vec<&str> {
        let mut out: Vec<&str> = self.conditions().map(|(name, _)| name.as_str()).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Formulas that count rows twice because two of the lines that they add select the same ones, with
    /// their line in the file. `jahr - monat` is no such case, it takes away a part of the year.
    pub fn doubled(&self, p: &Project) -> Vec<(usize, String)> {
        let mut sums: Vec<Option<Sum>> = Vec::new();
        let (mut known, mut out) = (BTreeSet::new(), Vec::new());
        for (i, l) in self.lines.iter().enumerate() {
            let e = match &l.what {
                // A turned sign counts like a minus.
                Selected::Rows { reversed, .. } => {
                    sums.push(Some(Sum { lines: BTreeMap::from([(i, if *reversed { -1.0 } else { 1.0 })]), rest: 0.0 }));
                    continue;
                }
                Selected::Computed(e) => e,
            };
            let of = |n: &str| sums[self.lines[..i].iter().position(|l| l.name == n)?].clone();
            let mut found = Vec::new();
            sums_in(e, &of, &mut found);
            for sum in found {
                let all: Vec<_> = sum.lines.iter().filter(|(_, by)| **by != 0.0).collect();
                for (n, (a, by)) in all.iter().enumerate() {
                    for (b, _) in all[n + 1..].iter().filter(|(_, other)| (**other > 0.0) == (**by > 0.0)) {
                        let (one, two) = (&self.lines[**a], &self.lines[**b]);
                        if let (Selected::Rows { any: x, .. }, Selected::Rows { any: y, .. }) = (&one.what, &two.what)
                            && let Some(both) = x.iter().find_map(|x| y.iter().find_map(|y| overlap(p, x, y)))
                            && known.insert((**a, **b))
                        {
                            out.push((l.at, format!("{both} steht in '{}' und in '{}', und '{}' zählt beide zusammen, also doppelt", one.name, two.name, l.name)));
                        }
                    }
                }
            }
            sums.push(linear(e, &of));
        }
        out
    }

    /// SQL for the number whose bits are the lines that select a row on a day.
    fn sql(&self, p: &Project, day: i64) -> Result<String, String> {
        let mut sum = vec!["0".to_string()];
        for (i, l) in self.lines.iter().enumerate() {
            let Selected::Rows { any, .. } = &l.what else { continue };
            let one = |all: &Vec<_>| Ok::<_, String>(format!("({})", conditions(p, all, day)?.join(" AND ")));
            let any = any.iter().map(one).collect::<Result<Vec<_>, _>>()?;
            sum.push(format!("CASE WHEN {} THEN {} ELSE 0 END", any.join(" OR "), 1i64 << i));
        }
        Ok(sum.join(" + "))
    }
}

/// How often each line that selects rows counts in a formula, beside a number.
#[derive(Clone)]
struct Sum {
    lines: BTreeMap<usize, f64>,
    rest: f64,
}

/// `None` for what is more than a sum, such as a ratio.
fn linear(e: &Expr, of: &impl Fn(&str) -> Option<Sum>) -> Option<Sum> {
    let times = |mut s: Sum, by: f64| {
        s.lines.values_mut().for_each(|v| *v *= by);
        s.rest *= by;
        s
    };
    Some(match e {
        Expr::Number(n) => Sum { lines: BTreeMap::new(), rest: *n },
        Expr::Name(n) => of(n)?,
        Expr::Negative(e) => times(linear(e, of)?, -1.0),
        Expr::Two(op, a, b) => {
            let (mut a, b) = (linear(a, of)?, linear(b, of)?);
            match op {
                '+' | '-' => {
                    let b = if *op == '-' { times(b, -1.0) } else { b };
                    b.lines.into_iter().for_each(|(l, by)| *a.lines.entry(l).or_default() += by);
                    a.rest += b.rest;
                    a
                }
                '*' if a.lines.is_empty() => times(b, a.rest),
                '*' if b.lines.is_empty() => times(a, b.rest),
                '/' if b.lines.is_empty() && b.rest != 0.0 => times(a, 1.0 / b.rest),
                _ => return None,
            }
        }
    })
}

/// The largest parts of a formula that are sums.
fn sums_in(e: &Expr, of: &impl Fn(&str) -> Option<Sum>, out: &mut Vec<Sum>) {
    match (linear(e, of), e) {
        (Some(s), _) => out.push(s),
        (None, Expr::Negative(e)) => sums_in(e, of, out),
        (None, Expr::Two(_, a, b)) => [a, b].into_iter().for_each(|e| sums_in(e, of, out)),
        _ => {}
    }
}

/// What two selections have in common, such as `konto 4900`, as far as the model says it: they must
/// share a `Merkmal`, and nothing that both name may tell them apart.
fn overlap(p: &Project, a: &[(String, usize, Limit)], b: &[(String, usize, Limit)]) -> Option<String> {
    let shared = a.iter().flat_map(|x| b.iter().filter(move |y| x.0 == y.0).map(move |y| (x, y)));
    let mut out = None;
    for ((name, _, x), (_, _, y)) in shared {
        let both = common(p, name, x, y)?;
        out.get_or_insert_with(|| format!("{} {both}", p.traits[name].label));
    }
    out
}

/// A value or range that both let through.
fn common(p: &Project, name: &str, a: &Limit, b: &Limit) -> Option<String> {
    let ty = p.traits.get(name)?.ty;
    let fixed = |l: &Limit| if let Limit::Period(period) = l { period.limit(p, name, today()).ok() } else { Some(l.clone()) };
    let value = |text: &str| crate::access::value(text, ty);
    match (fixed(a)?, fixed(b)?) {
        (Limit::Values(all), other) | (other, Limit::Values(all)) => {
            all.into_iter().map(|v| v.0).find(|v| if v == Limit::NOTHING { other.has(None, ty) } else { value(v).is_some_and(|v| other.has(Some(&v), ty)) })
        }
        (Limit::Range(Some(a), Some(b)), other @ Limit::Except(_)) | (other @ Limit::Except(_), Limit::Range(Some(a), Some(b))) if a.0 == b.0 => {
            value(&a.0).filter(|v| other.has(Some(v), ty)).map(|_| a.0)
        }
        // There is nearly always something that they do not name.
        (Limit::Except(all), _) | (_, Limit::Except(all)) => Some(format!("außer {}", all.into_iter().map(|v| v.0).collect::<Vec<_>>().join(", "))),
        (Limit::Range(a, b), Limit::Range(c, d)) => {
            // Both begin at the later beginning and end at the earlier end.
            let ends = |x: Option<(String, usize)>, y: Option<(String, usize)>, other| match (x, y) {
                (Some(x), Some(y)) => Some(if compare(&value(&x.0)?, &value(&y.0)?) == other { y.0 } else { x.0 }),
                (x, y) => x.or(y).map(|e| e.0),
            };
            let (from, to) = (ends(a, c, Ordering::Less), ends(b, d, Ordering::Greater));
            match (from, to) {
                (Some(from), Some(to)) => match compare(&value(&from)?, &value(&to)?) {
                    Ordering::Less => Some(format!("{from} bis {to}")),
                    Ordering::Equal => Some(from),
                    Ordering::Greater => None,
                },
                (Some(from), None) => Some(format!("ab {from}")),
                (None, to) => to.map(|to| format!("bis {to}")),
            }
        }
        _ => None,
    }
}

/// SQL for conditions that must all hold.
pub fn conditions(p: &Project, all: &[(String, usize, Limit)], day: i64) -> Result<Vec<String>, String> {
    all.iter().map(|(of, _, limit)| limit_sql(p, of, limit, day).map_err(|e| e.1)).collect()
}

/// The names of `needed` with what structures among them need.
pub fn with_needs<'a>(p: &'a Project, needed: &[&'a str]) -> Vec<&'a str> {
    needed.iter().flat_map(|n| std::iter::once(*n).chain(p.structures.get(*n).map(Structure::needs).unwrap_or_default())).collect()
}

/// `rows`, SQL in parentheses, with a column for each structure in `needed`.
pub fn with_columns(p: &Project, rows: String, needed: &[&str], day: i64) -> String {
    let mut found: Vec<&str> = needed.iter().copied().filter(|n| p.structures.contains_key(*n)).collect();
    found.dedup();
    found.into_iter().fold(rows, |rows, n| match p.structures[n].sql(p, day) {
        Ok(sql) => format!("(SELECT *, {sql} AS {} FROM {rows} AS ohne_struktur)", ident(n)),
        // The model was checked. The query says which column is missing.
        Err(_) => rows,
    })
}

/// How a line shows its numbers, if not like the others.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub places: Option<u8>,
    pub unit: Option<String>,
    pub light: Option<Box<Light>>,
}

/// Where a line of a report belongs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Counts the times that the structure stands in the report, once for each value before it.
    block: usize,
    /// `None` for what no line selects.
    line: Option<usize>,
    /// Whether it is a single value within a line.
    detail: bool,
}

/// Which rows of the view stand behind a line of a hierarchy or structure.
#[derive(Clone, Debug, PartialEq)]
pub enum Origin {
    /// Those with these values of the `Merkmal`.
    Values(Vec<Value>),
    /// Those that a line of the structure selects, or none of them, perhaps only with one value of `einzeln`.
    Line(Option<usize>, Option<Value>),
    /// It is computed from other lines.
    Formula,
}

/// A line of the structure with the numbers of what it selects.
pub struct Step {
    pub label: String,
    pub level: usize,
    pub strong: bool,
    pub values: Vec<Value>,
    pub computed: bool,
    pub spot: Spot,
}

/// A structure with what stands in a result.
pub struct Rows<'a> {
    pub of: &'a Structure,
    /// The bits and, if single values are shown, one of these. Keys of lines are places in here.
    found: Vec<(i64, Value)>,
    detail: Option<(Field, HashMap<String, String>)>,
}

impl<'a> Rows<'a> {
    /// Put one key in place of the bits at `at` and the single value behind them, if there is one.
    pub fn read(of: &'a Structure, at: usize, detail: Option<(Field, HashMap<String, String>)>, lines: &mut [Line]) -> Rows<'a> {
        let mut places: BTreeMap<Key, i64> = BTreeMap::new();
        let mut found = Vec::new();
        for (keys, _) in lines {
            let bits = if let Value::Int64(bits) = keys[at] { bits } else { 0 };
            let value = if detail.is_some() { keys.remove(at + 1) } else { Value::Null };
            keys[at] = Value::Int64(*places.entry(Key(vec![Value::Int64(bits), value.clone()])).or_insert_with(|| {
                found.push((bits, value));
                found.len() as i64 - 1
            }));
        }
        Rows { of, found, detail }
    }

    /// The single value that a key stands for, if single values are shown.
    fn value(&self, key: &Value) -> Option<Value> {
        let Value::Int64(at) = key else { return None };
        self.detail.as_ref().map(|_| self.found[*at as usize].1.clone())
    }

    /// Which rows a step stands for.
    pub fn origin(&self, s: &Step) -> Origin {
        if s.computed {
            return Origin::Formula;
        }
        Origin::Line(s.spot.line, s.values.first().filter(|_| s.spot.detail).and_then(|k| self.value(k)))
    }

    /// All lines in their order, whether or not anything is in them. Last what no line selects.
    pub fn steps(&self, present: &[Value], block: usize) -> Vec<Step> {
        let mut out = Vec::new();
        let have: Vec<_> = present.iter().filter_map(|v| if let Value::Int64(i) = v { Some((v, &self.found[*i as usize])) } else { None }).collect();
        let mut add = |label: &str, line: Option<usize>, strong: bool, inside: &dyn Fn(i64) -> bool| {
            let mut inside: Vec<_> = have.iter().filter(|(_, (bits, _))| inside(*bits)).collect();
            let values = inside.iter().map(|i| i.0.clone()).collect();
            let spot = Spot { block, line, detail: false };
            out.push(Step { label: label.into(), level: 0, strong, values, computed: false, spot });
            let Some((field, texts)) = &self.detail else { return };
            inside.sort_by(|a, b| compare(&a.1.1, &b.1.1));
            for same in inside.chunk_by(|a, b| a.1.1 == b.1.1) {
                let values = same.iter().map(|i| i.0.clone()).collect();
                out.push(Step { label: show_with(field, &same[0].1.1, texts), level: 1, strong: false, values, computed: false, spot: Spot { detail: true, ..spot } });
            }
        };
        let mut computed = Vec::new();
        for (i, l) in self.of.lines.iter().enumerate() {
            if let Selected::Rows { .. } = l.what {
                add(&l.label, Some(i), false, &|bits| bits >> i & 1 == 1);
            } else {
                computed.push((i, l));
            }
        }
        if have.iter().any(|h| h.1.0 == 0) {
            add(REST, None, true, &|bits| bits == 0);
        }
        for (i, l) in computed {
            let before = out.iter().position(|s: &Step| s.spot.line.is_none_or(|of| of > i)).unwrap_or(out.len());
            out.insert(before, Step { label: l.label.clone(), level: 0, strong: l.look.unit.is_none(), values: present.to_vec(), computed: true, spot: Spot { block, line: Some(i), detail: false } });
        }
        out
    }
}

/// The lines of a result by where they belong, to compute some from others.
pub struct Filled<'a> {
    of: &'a Structure,
    spots: Vec<Spot>,
    /// By the keys behind the structure, and how many there are, since a sum has fewer.
    places: BTreeMap<(usize, usize, usize, Key), usize>,
    /// How many keys stand up to the structure, itself included.
    keys: usize,
}

impl<'a> Filled<'a> {
    pub fn new(of: &'a Structure, at: usize, spots: Vec<Spot>, lines: &[Line]) -> Filled<'a> {
        let mut places = BTreeMap::new();
        for (n, (s, (keys, _))) in spots.iter().zip(lines).enumerate() {
            if let (Some(line), false) = (s.line, s.detail) {
                places.insert((s.block, line, keys.len(), Key(keys[at + 1..].to_vec())), n);
            }
        }
        Filled { of, spots, places, keys: at + 1 }
    }

    /// How the line `n` shows its numbers. The limits of a light are for the line, not for the single values in it.
    pub fn look(&self, n: usize) -> Option<Look> {
        let light = |l: &Look| l.light.clone().filter(|_| !self.spots[n].detail);
        self.line(n).map(|l| Look { light: light(&l.look), ..l.look.clone() }).filter(|l| l.places.is_some() || l.unit.is_some() || l.light.is_some())
    }

    fn line(&self, n: usize) -> Option<&'a Row> {
        self.spots[n].line.map(|l| &self.of.lines[l])
    }

    /// Turn the signs of the lines that ask for it.
    pub fn turn(&self, lines: &mut [Line]) -> Result<(), String> {
        for (n, (_, cells)) in lines.iter_mut().enumerate() {
            if !self.line(n).is_some_and(|l| matches!(l.what, Selected::Rows { reversed: true, .. })) {
                continue;
            }
            cells.iter_mut().try_for_each(negate)?;
        }
        Ok(())
    }

    /// The line of the structure with the same other keys as line `n`.
    fn beside(&self, n: usize, line: usize, keys: &[Value]) -> Option<usize> {
        self.places.get(&(self.spots[n].block, line, keys.len(), Key(keys[self.keys..].to_vec()))).copied()
    }

    /// The type of a cell of a `Kennzahl`: a line can have decimal places of its own.
    fn field(&self, n: usize, f: &Field) -> Field {
        match self.line(n).and_then(|l| l.look.places) {
            Some(s) => crate::model::Type::decimal(s).field(&f.name, true),
            None => f.clone(),
        }
    }

    /// Compute the lines that are made of others, for the columns from `first` on.
    pub fn compute(&self, first: usize, lines: &mut [Line], fields: &[Field], units: &mut Units) -> Result<(), String> {
        for n in 0..lines.len() {
            let Some(Row { name, what: Selected::Computed(e), look, .. }) = self.line(n) else { continue };
            let used: Vec<(&str, Option<usize>)> = e.names().into_iter().map(|m| {
                (m, self.of.lines.iter().position(|l| l.name == m).and_then(|l| self.beside(n, l, &lines[n].0)))
            }).collect();
            for c in (0..lines[n].1.len()).filter(|c| c % fields.len() >= first) {
                let f = &fields[c % fields.len()];
                let mut v = evaluate(e, look, fields, c % fields.len(), &|i, of| {
                    let from = used.iter().find(|u| u.0 == of)?.1?;
                    number(&lines[from].1[c - c % fields.len() + i], self.field(from, &fields[i]).meaning)
                });
                if let Some((_, all)) = units.iter_mut().find(|u| u.0 == f.name) {
                    let of = |i: usize| all[i][c / fields.len()].clone();
                    let unit = used.iter().filter_map(|u| u.1).map(of).fold(Unit::Nothing, Unit::with);
                    if unit == Unit::Several {
                        v = None;
                    }
                    // A ratio has no unit but the one that the model says.
                    all[n][c / fields.len()] = if look.unit.is_some() && unit != Unit::Several { Unit::Nothing } else { unit };
                }
                lines[n].1[c] = match v {
                    None => Value::Null,
                    Some(v) if f.ty == jssdb_types::DataType::Float64 && look.places.is_none() => Value::Float64(v),
                    Some(v) => rounded(v, &self.field(n, f)).ok_or_else(|| format!("ein Wert der Zeile '{name}' ist zu groß"))?,
                };
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    /// For each line and value across what a `Kennzahl` is in percent of that in the line `of`.
    pub fn share(&self, i: usize, of: &str, places: u8, lines: &[Line], fields: &[Field], units: &Units, looks: &[Vec<Option<Look>>]) -> Result<Vec<Vec<Value>>, String> {
        let at = self.of.lines.iter().position(|l| l.name == of).ok_or_else(|| format!("die Zeile '{of}' gibt es nicht"))?;
        let ty = crate::model::Type::decimal(places).field("", true);
        let unit = |n: usize, a: usize| units.iter().find(|u| u.0 == fields[i].name).map_or(Unit::Nothing, |u| u.1[n][a].clone());
        (0..lines.len()).map(|n| {
            let whole = self.beside(n, at, &lines[n].0);
            (0..lines[n].1.len() / fields.len()).map(|a| {
                let look = |n: usize| looks[n][a].as_ref();
                let value = |n: usize| number(&lines[n].1[a * fields.len() + i], look(n).and_then(|l| l.places).map_or(fields[i].meaning, Meaning::Decimal));
                // Neither a percentage of a percentage nor one of dollars in euros says anything.
                let own = look(n).is_some_and(|l| l.unit.is_some());
                let Some(whole) = whole.filter(|w| !own && (value(n).is_none() || unit(*w, a) == unit(n, a))) else { return Ok(Value::Null) };
                match (value(n), value(whole)) {
                    (Some(v), Some(w)) if w != 0.0 => rounded(100.0 * v / w, &ty).ok_or_else(|| "ein Anteil ist zu groß".to_string()),
                    _ => Ok(Value::Null),
                }
            }).collect()
        }).collect()
    }
}

/// A formula for the column `i`. `value` tells what a line has in a column.
fn evaluate(e: &Expr, look: &Look, fields: &[Field], i: usize, value: &dyn Fn(usize, &str) -> Option<f64>) -> Option<f64> {
    let at = |i: usize| e.value(&|of: &str| value(i, of));
    // How far two ratios are apart is not the ratio of how far their parts are.
    let pair = fields[i].name.split_once(DEVIATION).and_then(|(of, version)| {
        let place = |name: &str| fields.iter().position(|f| f.name == name);
        Some((at(place(of)?), at(place(&format!("{of} {version}"))?)))
    });
    match pair {
        None => at(i),
        Some((Some(is), Some(plan))) => Some(is - plan),
        Some(_) if look.unit.is_some() => None,
        Some((is, plan)) => is.or(plan.map(|p| -p)),
    }
}

/// A structure in the columns.
pub struct Across<'a> {
    of: &'a Structure,
}

impl<'a> Across<'a> {
    /// Put the lines of the structure in place of the bits in `across`. What none selects is left out.
    pub fn read(of: &'a Structure, across: &mut Vec<Value>, lines: &mut [Line], totals: &Totals) -> Result<Across<'a>, String> {
        let count = lines.first().map_or(0, |l| l.1.len() / across.len().max(1));
        let bits: Vec<i64> = across.iter().map(|a| if let Value::Int64(b) = a { *b } else { 0 }).collect();
        for (_, cells) in lines {
            let old = std::mem::take(cells);
            for (i, l) in of.lines.iter().enumerate() {
                let inside = old.chunks(count).zip(&bits).filter(|(_, b)| matches!(l.what, Selected::Rows { .. }) && **b >> i & 1 == 1);
                let sum = totals.sum(inside.map(|c| c.0))?;
                cells.extend(if sum.is_empty() { vec![Value::Null; count] } else { sum });
            }
        }
        *across = of.lines.iter().map(|l| Value::Utf8(l.label.clone())).collect();
        Ok(Across { of })
    }

    pub fn position(&self, name: &str) -> Option<usize> {
        self.of.lines.iter().position(|l| l.name == name)
    }

    /// How a cell shows its number: as its column says, or else its line.
    pub fn looks(&self, row: Option<Look>) -> Vec<Option<Look>> {
        self.of.lines.iter().map(|l| {
            let own = &l.look;
            // Whatever a column computes with a unit of its own, such as a change in percent, is no amount.
            if own.unit.is_some() {
                return Some(own.clone());
            }
            let mut look = row.clone().or_else(|| (own.places.is_some() || own.light.is_some()).then(|| own.clone()))?;
            look.light = look.light.or_else(|| own.light.clone());
            Some(look)
        }).collect()
    }

    /// Turn the signs of the columns that ask for it. This comes before all formulas, as in the lines.
    pub fn turn(&self, lines: &mut [Line]) -> Result<(), String> {
        for (_, cells) in lines {
            let count = cells.len() / self.of.lines.len();
            let turned = self.of.lines.iter().zip(cells.chunks_mut(count)).filter(|(l, _)| matches!(l.what, Selected::Rows { reversed: true, .. }));
            turned.flat_map(|(_, c)| c).try_for_each(negate)?;
        }
        Ok(())
    }

    /// Compute the columns that are made of others. `looks` are those of the lines.
    pub fn compute(&self, lines: &mut [Line], fields: &[Field], units: &mut Units, looks: &[Vec<Option<Look>>]) -> Result<(), String> {
        let count = fields.len();
        for (n, (_, cells)) in lines.iter_mut().enumerate() {
            for (k, l) in self.of.lines.iter().enumerate() {
                let Selected::Computed(e) = &l.what else { continue };
                let used: Vec<(&str, usize)> = e.names().into_iter().filter_map(|m| Some((m, self.of.lines.iter().position(|l| l.name == m)?))).collect();
                let field = |k: usize, i: usize| looks[n][k].as_ref().and_then(|l| l.places).map_or(fields[i].clone(), |s| crate::model::Type::decimal(s).field("", true));
                for i in 0..count {
                    let mut v = evaluate(e, &l.look, fields, i, &|i, of| {
                        let from = used.iter().find(|u| u.0 == of)?.1;
                        number(&cells[from * count + i], field(from, i).meaning)
                    });
                    if let Some((_, all)) = units.iter_mut().find(|u| u.0 == fields[i].name) {
                        let unit = used.iter().map(|u| all[n][u.1].clone()).fold(Unit::Nothing, Unit::with);
                        if unit == Unit::Several {
                            v = None;
                        }
                        all[n][k] = if l.look.unit.is_some() && unit != Unit::Several { Unit::Nothing } else { unit };
                    }
                    let to = field(k, i);
                    cells[k * count + i] = match v {
                        None => Value::Null,
                        Some(v) if to.ty == jssdb_types::DataType::Float64 => Value::Float64(v),
                        Some(v) => rounded(v, &to).ok_or_else(|| format!("ein Wert der Spalte '{}' ist zu groß", l.name))?,
                    };
                }
            }
        }
        Ok(())
    }
}

/// The lines of a structure over the rows of a planning form.
pub struct Form<'a> {
    p: &'a Project,
    of: &'a Structure,
    /// The place of `einzeln` in the rows.
    pub at: usize,
    rows: usize,
    attributes: Attributes,
}

impl<'a> Form<'a> {
    /// `None` if the planning has no structure.
    pub fn read(p: &'a Project, plan: &Planning, db: &Database) -> Result<Option<Form<'a>>, String> {
        let Some((name, _)) = &plan.structure else { return Ok(None) };
        let of = p.structures.get(name).ok_or_else(|| format!("die Struktur '{name}' gibt es nicht"))?;
        let traits: Vec<_> = plan.traits[..plan.down()].iter().map(|(t, _)| t.as_str()).collect();
        let at = of.detail.as_ref().and_then(|(d, _)| traits.iter().position(|t| t == d)).ok_or("die Struktur passt nicht zu den Zeilen")?;
        Ok(Some(Form { p, of, at, rows: traits.len(), attributes: Attributes::read(p, &traits, today(), db)? }))
    }

    /// One bit for each line that selects a row. `key` may have more values than the row.
    fn bits(&self, key: &[Value]) -> i64 {
        let known = self.attributes.of(&key[..self.rows]);
        let meets = |(t, _, limit): &(String, usize, Limit)| limit.has(known.get(t.as_str()), self.p.traits.get(t).map_or(Type::TEXT, |t| t.ty));
        let selects = |l: &Row| matches!(&l.what, Selected::Rows { any, .. } if any.iter().any(|all| all.iter().all(meets)));
        self.of.lines.iter().enumerate().filter(|(_, l)| selects(l)).map(|(i, _)| 1 << i).sum()
    }

    fn turns(&self, line: usize) -> bool {
        matches!(self.of.lines[line].what, Selected::Rows { reversed: true, .. })
    }

    /// Whether the numbers of a row have the opposite sign in the form, as the first line says that
    /// selects it.
    pub fn turned(&self, key: &[Value]) -> bool {
        let bits = self.bits(key);
        bits != 0 && self.turns(bits.trailing_zeros() as usize)
    }

    /// Which rows a line sums, and whether its sign is turned. `None` if there is no such line or
    /// it is computed.
    pub fn line(&self, name: &str) -> Option<(impl Fn(&[Value]) -> bool + use<'_, 'a>, bool)> {
        let line = self.of.lines.iter().position(|l| l.name == name && matches!(l.what, Selected::Rows { .. }));
        if line.is_none() && name != REST {
            return None;
        }
        let holds = move |key: &[Value]| line.map_or(self.bits(key) == 0, |i| self.bits(key) >> i & 1 == 1);
        Some((holds, line.is_some_and(|i| self.turns(i))))
    }

    /// The lines of the form in their order, below each value of the `Merkmale` before `einzeln`.
    /// The signs of `lines` are turned as they are shown.
    pub fn places(&self, lines: &mut [FormLine], measure: &Field) -> Result<Vec<Place>, String> {
        let mut out = Vec::new();
        let mut from = 0;
        let bits: Vec<_> = lines.iter().map(|l| self.bits(&l.0)).collect();
        while from < lines.len() {
            let before = lines[from].0[..self.at].to_vec();
            let count = lines[from..].iter().take_while(|l| l.0[..self.at] == before[..]).count();
            let group = from..from + count;
            let mut nodes: Vec<Option<NodeLine>> = Vec::new();
            let mut inside: Vec<Vec<usize>> = Vec::new();
            let node = |label: &str, name: &str, look: Option<Look>| NodeLine {
                before: before.clone(), name: name.into(), label: label.into(), level: 0,
                cells: vec![Cell::default(); lines[from].1.len()], total: Cell::default(), look, computed: false,
            };
            let rest = (0..1).filter(|_| group.clone().any(|i| bits[i] == 0)).map(|_| None);
            for line in (0..self.of.lines.len()).map(Some).chain(rest) {
                let Some(Row { label, name, what: Selected::Rows { reversed, .. }, .. }) = line.map(|i| &self.of.lines[i]) else {
                    if line.is_some() {
                        nodes.push(None);
                        inside.push(Vec::new());
                        continue;
                    }
                    let mut sum = node(REST, REST, None);
                    let all: Vec<_> = group.clone().filter(|i| bits[*i] == 0).collect();
                    all.iter().try_for_each(|i| sum.add(&lines[*i]))?;
                    nodes.push(Some(sum));
                    inside.push(all);
                    continue;
                };
                let mut sum = node(label, name, None);
                let all: Vec<_> = group.clone().filter(|i| bits[*i] >> line.unwrap_or(0) & 1 == 1).collect();
                all.iter().try_for_each(|i| sum.add(&lines[*i]))?;
                if *reversed {
                    sum.cells.iter_mut().chain([&mut sum.total]).try_for_each(Cell::turn)?;
                }
                nodes.push(Some(sum));
                inside.push(all);
            }
            for (i, l) in self.of.lines.iter().enumerate() {
                let Selected::Computed(e) = &l.what else { continue };
                let used: Vec<(&str, &NodeLine)> = e.names().into_iter().filter_map(|n| {
                    Some((n, nodes.get(self.of.lines.iter().position(|l| l.name == n)?)?.as_ref()?))
                }).collect();
                let to = l.look.places.map_or(measure.clone(), |s| Type::decimal(s).field("", true));
                let one = |cell: &dyn Fn(&NodeLine) -> Cell| {
                    let all = used.iter().map(|u| cell(u.1));
                    let unit = all.fold(CellUnit::Same, |unit, c| match (unit, c.unit) {
                        (a, CellUnit::Same) => a,
                        (CellUnit::Same, b) => b,
                        (a, b) if a == b => a,
                        _ => CellUnit::Several,
                    });
                    let value = |plan: bool| {
                        let v = e.value(&|n: &str| {
                            let of = used.iter().find(|u| u.0 == n)?.1;
                            let c = cell(of);
                            let meaning = of.look.as_ref().and_then(|l| l.places).map_or(measure.meaning, Meaning::Decimal);
                            number(&Value::Int64(if plan { c.plan } else { c.actual }?), meaning)
                        });
                        v.filter(|_| unit != CellUnit::Several).map(|v| match rounded(v, &to) {
                            Some(Value::Int64(v)) => Ok(v),
                            _ => Err(format!("ein Wert der Zeile '{}' ist zu groß", l.name)),
                        }).transpose()
                    };
                    Ok::<_, String>(Cell { actual: value(false)?, plan: value(true)?, draft: false, fixed: true, unit })
                };
                let mut sum = node(&l.label, &l.name, Some(l.look.clone()));
                sum.computed = true;
                sum.cells = (0..sum.cells.len()).map(|c| one(&|n| n.cells[c])).collect::<Result<_, _>>()?;
                sum.total = one(&|n| n.total)?;
                nodes[i] = Some(sum);
            }
            for (node, all) in nodes.into_iter().zip(inside) {
                out.extend(node.map(Place::Node));
                out.extend(all.into_iter().map(|i| Place::Line(i, 1)));
            }
            from += count;
        }
        for (line, bits) in lines.iter_mut().zip(bits) {
            if bits != 0 && self.turns(bits.trailing_zeros() as usize) {
                line.1.iter_mut().chain([&mut line.2]).try_for_each(Cell::turn)?;
            }
        }
        Ok(out)
    }
}

fn negate(v: &mut Value) -> Result<(), String> {
    match v {
        Value::Int64(v) => *v = v.checked_neg().ok_or("ein Wert ist zu groß")?,
        Value::Float64(v) => *v = -*v,
        _ => {}
    }
    Ok(())
}

fn rounded(v: f64, to: &Field) -> Option<Value> {
    crate::functions::rounded(&Value::Float64(v), &Field::new("", jssdb_types::DataType::Float64, true), to).map(Value::Int64)
}
