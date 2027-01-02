//! Computed `Kennzahlen` of reports. Formulas work on the sums that a report shows, because a
//! percentage of sums is something else than a sum of percentages.

use crate::model::{Computed, How, Type};
use crate::structure::{Filled, Look};
use crate::total::Units;
use jssdb_types::{Field, Meaning, Value};

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Number(f64),
    /// A `Kennzahl`, or `menge.plan` for what a version plans of it.
    Name(String),
    Negative(Box<Expr>),
    Two(char, Box<Expr>, Box<Expr>),
}

/// Deeper formulas are mistakes, and could use up the stack.
const MAX_DEPTH: usize = 50;

struct Parser<'a> {
    rest: &'a str,
    depth: usize,
}

pub fn parse(text: &str) -> Result<Expr, String> {
    if text.len() > 1000 {
        return Err("die Formel ist länger als 1000 Zeichen".into());
    }
    let mut p = Parser { rest: text.trim_start(), depth: 0 };
    let e = p.sum()?;
    if p.rest.is_empty() { Ok(e) } else { Err(p.unexpected()) }
}

impl Parser<'_> {
    fn unexpected(&self) -> String {
        match self.rest.chars().next() {
            None => "die Formel ist unvollständig".into(),
            Some(c) => format!("'{c}' passt nicht in die Formel. Erlaubt sind Kennzahlen, Zahlen, + - * / und Klammern"),
        }
    }

    fn skip(&mut self, bytes: usize) {
        self.rest = self.rest[bytes..].trim_start();
    }

    fn sum(&mut self) -> Result<Expr, String> {
        let mut e = self.product()?;
        while let Some(c @ ('+' | '-')) = self.rest.chars().next() {
            self.skip(1);
            e = Expr::Two(c, Box::new(e), Box::new(self.product()?));
        }
        Ok(e)
    }

    fn product(&mut self) -> Result<Expr, String> {
        let mut e = self.one()?;
        while let Some(c @ ('*' | '/')) = self.rest.chars().next() {
            self.skip(1);
            e = Expr::Two(c, Box::new(e), Box::new(self.one()?));
        }
        Ok(e)
    }

    fn one(&mut self) -> Result<Expr, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("die Formel ist zu tief verschachtelt".into());
        }
        let c = self.rest.chars().next().unwrap_or(' ');
        let until = |ok: fn(char) -> bool| self.rest.find(|c| !ok(c)).unwrap_or(self.rest.len());
        let e = match c {
            '-' => {
                self.skip(1);
                Expr::Negative(Box::new(self.one()?))
            }
            '(' => {
                self.skip(1);
                let e = self.sum()?;
                if !self.rest.starts_with(')') {
                    return Err(if self.rest.is_empty() { "eine Klammer ist nicht geschlossen".into() } else { self.unexpected() });
                }
                self.skip(1);
                e
            }
            '0'..='9' => {
                let end = until(|c| c.is_ascii_digit() || c == '.');
                let n = self.rest[..end].parse().map_err(|_| format!("'{}' ist keine Zahl", &self.rest[..end]))?;
                self.skip(end);
                Expr::Number(n)
            }
            'a'..='z' => {
                let end = until(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '.');
                let name = self.rest[..end].to_string();
                self.skip(end);
                Expr::Name(name)
            }
            _ => return Err(self.unexpected()),
        };
        self.depth -= 1;
        Ok(e)
    }
}

impl Expr {
    pub fn names(&self) -> Vec<&str> {
        match self {
            Expr::Number(_) => Vec::new(),
            Expr::Name(n) => vec![n],
            Expr::Negative(e) => e.names(),
            Expr::Two(_, a, b) => [a.names(), b.names()].concat(),
        }
    }

    /// `None` where there is nothing: a missing value adds nothing, but nothing can be multiplied
    /// or divided with it, nor divided by 0.
    pub fn value(&self, of: &impl Fn(&str) -> Option<f64>) -> Option<f64> {
        match self {
            Expr::Number(n) => Some(*n),
            Expr::Name(n) => of(n),
            Expr::Negative(e) => e.value(of).map(|v| -v),
            Expr::Two(op, a, b) => match (op, a.value(of), b.value(of)) {
                (_, None, None) => None,
                ('+', a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
                ('-', a, b) => Some(a.unwrap_or(0.0) - b.unwrap_or(0.0)),
                ('*', Some(a), Some(b)) => Some(a * b),
                ('/', Some(a), Some(b)) if b != 0.0 => Some(a / b),
                _ => None,
            },
        }
    }
}

/// How the `Kennzahl` that a formula names is called in a result.
pub fn column(name: &str) -> String {
    name.replacen('.', " ", 1)
}

/// The `Kennzahlen` that a computed one is made of.
pub fn names(c: &Computed) -> Vec<&str> {
    match &c.how {
        How::Formula(e) => e.names(),
        How::Running(n) | How::Share { of: n, .. } => vec![n],
    }
}

/// Where the values of a line stand, for running sums.
pub struct Layout<'a> {
    /// Whether there are columns to run across. Otherwise sums run down the last `Merkmal` of the rows.
    pub across: bool,
    /// How many `Merkmale` a full line has.
    pub rows: usize,
    /// In order, the first of all lines that differ only in the last `Merkmal`.
    pub starts: &'a [usize],
    /// Keys and cells; every line has `fields.len()` cells for each value across.
    pub lines: &'a mut [(Vec<Value>, Vec<Value>)],
    pub fields: &'a mut Vec<Field>,
    /// The structure in the rows, and for each line and value across how it shows its number.
    pub filled: Option<&'a Filled<'a>>,
    pub looks: &'a [Vec<Option<Look>>],
    pub units: &'a Units,
    /// Columns that are computed by formulas, not from the rows.
    pub formulas: Vec<String>,
    /// The formula whose values are to be compared, so they are not rounded to its decimal places.
    pub exact: Option<&'a str>,
}

/// A number with its decimal places.
pub fn number(v: &Value, meaning: Meaning) -> Option<f64> {
    match (v, meaning) {
        (Value::Int64(v), Meaning::Decimal(s)) => Some(*v as f64 / 10f64.powi(s.into())),
        (Value::Int64(v), _) => Some(*v as f64),
        (Value::Float64(v), _) => Some(*v),
        _ => None,
    }
}

impl Layout<'_> {
    /// Put a computed `Kennzahl` behind the others.
    pub fn add(&mut self, c: &Computed) -> Result<(), String> {
        let count = self.fields.len();
        let at = |name: &str| {
            let name = column(name);
            self.fields.iter().position(|f| f.name == name).ok_or_else(|| format!("'{}' braucht '{name}', das der Bericht nicht hat", c.name))
        };
        let (field, new): (Field, Vec<Vec<Value>>) = match &c.how {
            How::Formula(e) => {
                let places: Vec<_> = e.names().into_iter().map(|n| Ok((n, at(n)?))).collect::<Result<_, String>>()?;
                let exact = self.exact == Some(c.name.as_str());
                let ty = if exact { Type::FLOAT } else { Type::decimal(c.places) };
                let one = |cells: &[Value], own: Option<u8>| {
                    let of = |name: &str| {
                        let i = places.iter().find(|p| p.0 == name)?.1;
                        // What a formula computed has its own decimal places in every line.
                        let own = own.filter(|_| !self.formulas.contains(&self.fields[i].name));
                        number(&cells[i], own.map_or(self.fields[i].meaning, Meaning::Decimal))
                    };
                    let Some(v) = e.value(&of) else { return Ok(Value::Null) };
                    if exact {
                        // The last digits are noise, and equal values must stay equal.
                        return Ok(Value::Float64(format!("{v:.12e}").parse().unwrap_or(v)));
                    }
                    let field = Field::new("", jssdb_types::DataType::Float64, true);
                    let v = crate::functions::rounded(&Value::Float64(v), &field, &ty.field("", true));
                    v.map(Value::Int64).ok_or_else(|| format!("ein Wert von '{}' ist zu groß", c.name))
                };
                let new = self.lines.iter().enumerate().map(|(n, l)| l.1.chunks(count).enumerate().map(|(a, c)| one(c, self.looks.get(n).and_then(|l| l[a].as_ref()?.places))).collect()).collect::<Result<_, String>>()?;
                self.formulas.push(c.name.clone());
                (ty.field(&c.name, true), new)
            }
            How::Share { of, line } => {
                let filled = self.filled.ok_or_else(|| format!("'{}' braucht eine Struktur in den Zeilen", c.name))?;
                let new = filled.share(at(of)?, line, c.places, self.lines, self.fields, self.units, self.looks)?;
                self.formulas.push(c.name.clone());
                (Type::decimal(c.places).field(&c.name, true), new)
            }
            How::Running(name) => {
                let i = at(name)?;
                let next = |sum: &mut Value, v: &Value| {
                    *sum = crate::report::add(sum, v).ok_or_else(|| format!("ein Wert von '{}' ist zu groß", c.name))?;
                    Ok::<_, String>(sum.clone())
                };
                let mut new = Vec::new();
                let mut run = Value::Null;
                for (at, (keys, cells)) in self.lines.iter().enumerate() {
                    if self.across {
                        let mut sum = Value::Null;
                        new.push(cells.chunks(count).map(|c| next(&mut sum, &c[i])).collect::<Result<_, _>>()?);
                    } else if keys.len() < self.rows {
                        // A sum over all of them is where the running one ended.
                        new.push(vec![cells[i].clone()]);
                    } else {
                        if self.starts.binary_search(&at).is_ok() {
                            run = Value::Null;
                        }
                        new.push(vec![next(&mut run, &cells[i])?]);
                    }
                }
                (Field { name: c.name.clone(), ..self.fields[i].clone() }, new)
            }
        };
        for (line, new) in self.lines.iter_mut().zip(new) {
            let old = std::mem::take(&mut line.1);
            line.1 = old.chunks(count).zip(new).flat_map(|(cells, v)| cells.iter().cloned().chain([v])).collect();
        }
        self.fields.push(field);
        Ok(())
    }

    /// Take out what only formulas needed.
    pub fn remove(&mut self, name: &str) {
        let count = self.fields.len();
        let gone: Vec<bool> = self.fields.iter().map(|f| f.name.split(' ').next() == Some(name)).collect();
        for (_, cells) in self.lines.iter_mut() {
            let mut i = 0;
            cells.retain(|_| {
                i += 1;
                !gone[(i - 1) % count]
            });
        }
        let mut gone = gone.into_iter();
        self.fields.retain(|_| !gone.next().unwrap_or(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_follow_the_usual_order() {
        let of = |n: &str| match n {
            "a" => Some(10.0),
            "b.plan" => Some(4.0),
            "null" => Some(0.0),
            _ => None,
        };
        let value = |s: &str| parse(s).unwrap().value(&of);
        for (s, want) in [
            ("a - b.plan - 1", Some(5.0)), ("a / b.plan / 2", Some(1.25)), ("1 + a * -2", Some(-19.0)), (" 100*(a-b.plan) / a ", Some(60.0)),
            ("-a", Some(-10.0)), ("a / null", None), ("a + x", Some(10.0)), ("x - a", Some(-10.0)), ("a * x", None), ("x + x", None), ("1.5 * a", Some(15.0)),
        ] {
            assert_eq!(value(s), want, "{s}");
        }
        for (s, message) in [("a +", "unvollständig"), ("(a", "nicht geschlossen"), ("a b", "'b' passt nicht"), ("a % 2", "'%'"), ("1.2.3", "keine Zahl"), ("", "unvollständig"), ("a,5", "','")] {
            assert!(parse(s).unwrap_err().contains(message), "{s}");
        }
        assert!(parse(&"(".repeat(900)).unwrap_err().contains("zu tief"));
        assert!(parse(&"-".repeat(900)).unwrap_err().contains("zu tief"));
        assert!(parse(&"a+".repeat(10_000)).unwrap_err().contains("länger"));
        assert_eq!(parse("a+b.plan/2").unwrap().names(), ["a", "b.plan"]);
    }
}
