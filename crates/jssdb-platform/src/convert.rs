//! Converts `Kennzahlen` from the units of their rows to one unit, with a table of rates. Each row
//! is converted and rounded by itself, so that sums agree however a report is laid out.

use crate::access::literal;
use crate::database::ident;
use crate::structure::conditions;
use crate::model::{Convert, Project, Type};
use jssdb_types::{Meaning, Value};

/// The column with the unit after converting. A row without a rate keeps its value and its unit,
/// so nothing gets lost: beside others it makes the sum a `*`.
pub const UNIT: &str = "jssdb_einheit";

impl Convert {
    /// The `Merkmale` that decide on the rate of a row.
    pub fn needs<'a>(&'a self, p: &'a Project) -> Vec<&'a str> {
        let Some(rates) = p.rates.get(&self.rates.0) else { return Vec::new() };
        rates.same(p).into_iter().chain([rates.of.0.as_str()]).chain(self.at.as_ref().filter(|_| rates.since.is_some()).map(|a| a.0.as_str())).collect()
    }

    /// The same for what is planned, which can have rates of its own.
    pub fn planned(&self) -> Convert {
        Convert { rates: self.plan.clone().unwrap_or_else(|| self.rates.clone()), ..self.clone() }
    }

    /// The rows of `base`, SQL in parentheses, with the `columns` as they are and `UNIT`. `values`
    /// are the numbers, with the decimal places of those that are converted. `day` counts for rates
    /// that change over time, if the report does not say which `Merkmal` does.
    pub fn sql(&self, p: &Project, base: &str, columns: &[&str], values: &[(&str, Option<u8>)], day: i64) -> Result<String, String> {
        let rates = p.rates.get(&self.rates.0).ok_or_else(|| format!("die Kurse '{}' gibt es nicht", self.rates.0))?;
        let ty = p.traits.get(&rates.of.0).map_or(Type::TEXT, |t| t.ty);
        let to = crate::access::value(&self.to[0].0, ty).ok_or("die Einheit, in die umgerechnet wird, ist kein Wert ihres Merkmals")?;
        let to = literal(&to, ty);
        let (from, factor, unit) = (ident(&rates.from.0), ident(&rates.factor.0), format!("basis.{}", ident(&rates.of.0)));
        let same = rates.same(p);
        let keys: Vec<_> = std::iter::once(from.clone()).chain(same.iter().map(|s| ident(s))).collect();
        let mut on = vec![format!("kurse.{from} = {unit}")];
        on.extend(same.iter().map(|s| format!("kurse.{0} = basis.{0}", ident(s))));
        let mut read = keys.clone();
        read.push(format!("{factor} AS jssdb_kurs"));
        if let Some((since, _)) = &rates.since {
            let since = ident(since);
            read.push(format!("{since} AS jssdb_ab"));
            read.push(format!("LEAD({since}) OVER (PARTITION BY {} ORDER BY {since}) AS jssdb_bis", keys.join(", ")));
            let at = self.at.as_ref().map_or_else(|| literal(&Value::Int64(day), Type::DATE), |(at, _)| format!("basis.{}", ident(at)));
            on.push(format!("kurse.jssdb_ab <= {at} AND (kurse.jssdb_bis IS NULL OR {at} < kurse.jssdb_bis)"));
        }
        let only: String = conditions(p, &rates.only, day)?.iter().map(|c| format!(" AND {c}")).collect();
        let table = format!("(SELECT {} FROM {} WHERE {} = {to} AND {factor} IS NOT NULL{only})", read.join(", "), ident(&rates.table.0), ident(&rates.to.0));
        let mut out: Vec<String> = Vec::new();
        for c in columns {
            let column = format!("basis.{0} AS {0}", ident(c));
            if !out.contains(&column) {
                out.push(column);
            }
        }
        for (name, places) in values {
            let name = ident(name);
            out.push(match places {
                None => format!("basis.{name} AS {name}"),
                Some(s) => format!(
                    "CASE WHEN {unit} = {to} OR kurse.jssdb_kurs IS NULL THEN CAST(basis.{name} AS DECIMAL(18,{s})) \
                     ELSE CAST(ROUND(basis.{name} * kurse.jssdb_kurs, {s}) AS DECIMAL(18,{s})) END AS {name}"),
            });
        }
        out.push(format!("CASE WHEN kurse.jssdb_kurs IS NULL THEN {unit} ELSE {to} END AS {UNIT}"));
        Ok(format!("(SELECT {} FROM {base} AS basis LEFT JOIN {table} AS kurse ON {})", out.join(", "), on.join(" AND ")))
    }
}

/// The decimal places of a number that can be converted.
pub fn decimals(ty: Type) -> Option<u8> {
    match ty.meaning {
        Meaning::Decimal(s) => Some(s),
        Meaning::Plain if ty == Type::INTEGER => Some(0),
        _ => None,
    }
}
