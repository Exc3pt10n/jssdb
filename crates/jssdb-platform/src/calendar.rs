//! `Merkmale` that follow from another one: the year of a month, the month of a day.

use crate::allowed::{Domain, Span};
use jssdb_types::time::civil;
use jssdb_types::{Meaning, Value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    /// 2027
    Year,
    /// 20271
    Quarter,
    /// 202701
    Month,
    /// 1 to 4
    QuarterOfYear,
    /// 1 to 12
    MonthOfYear,
}

impl Part {
    pub const NAMES: [(&str, Part); 5] = [
        ("jahr", Part::Year),
        ("quartal", Part::Quarter),
        ("monat", Part::Month),
        ("kalenderquartal", Part::QuarterOfYear),
        ("kalendermonat", Part::MonthOfYear),
    ];

    /// The values it can have, unless the model says more.
    pub fn allowed(self) -> Domain {
        let range = |from, to| Domain::Range(Span { from: Some(Value::Int64(from)), to: Some(Value::Int64(to)) });
        match self {
            Part::Year => range(1000, 9999),
            Part::Quarter => Domain::Quarters,
            Part::Month => Domain::Months,
            Part::QuarterOfYear => range(1, 4),
            Part::MonthOfYear => range(1, 12),
        }
    }

    /// SQL for the part of `column`, a day if `days`, or else a month like 202701.
    pub fn sql(self, column: &str, days: bool) -> String {
        let (year, month) = if days {
            (format!("EXTRACT(YEAR FROM {column})"), format!("EXTRACT(MONTH FROM {column})"))
        } else {
            (format!("({column} / 100)"), format!("({column} - {column} / 100 * 100)"))
        };
        match self {
            Part::Year => year,
            Part::Quarter => format!("{year} * 10 + ({month} + 2) / 3"),
            Part::Month => format!("{year} * 100 + {month}"),
            Part::QuarterOfYear => format!("({month} + 2) / 3"),
            Part::MonthOfYear => month,
        }
    }

    /// The same for one value, with the meaning of its type.
    pub fn of(self, v: &Value, meaning: Meaning) -> Option<Value> {
        let Value::Int64(v) = v else { return None };
        let (year, month) = match meaning {
            Meaning::Date => (civil(*v).0, civil(*v).1),
            Meaning::Timestamp => {
                let day = civil(v.div_euclid(86_400_000_000));
                (day.0, day.1)
            }
            _ => (v / 100, v % 100),
        };
        Some(Value::Int64(match self {
            Part::Year => year,
            Part::Quarter => year * 10 + (month + 2) / 3,
            Part::Month => year * 100 + month,
            Part::QuarterOfYear => (month + 2) / 3,
            Part::MonthOfYear => month,
        }))
    }
}

/// `zeit: {aus: monat, teil: jahr}`. A financial year would be one more entry here.
#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    pub of: (String, usize),
    pub part: Part,
}
