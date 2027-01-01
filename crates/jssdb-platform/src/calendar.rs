//! `Merkmale` that follow from another one: the year of a month, the month of a day.

use crate::allowed::{Domain, Span};
use crate::model::{Project, Trait, Type};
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
    /// 2027-01-31
    Day,
    /// 1 to 7, from Monday
    Weekday,
    /// 0 to 23
    Hour,
}

impl Part {
    pub const NAMES: [(&str, Part); 8] = [
        ("jahr", Part::Year),
        ("quartal", Part::Quarter),
        ("monat", Part::Month),
        ("kalenderquartal", Part::QuarterOfYear),
        ("kalendermonat", Part::MonthOfYear),
        ("tag", Part::Day),
        ("wochentag", Part::Weekday),
        ("stunde", Part::Hour),
    ];

    /// The values it can have, unless the model says more.
    pub fn allowed(self) -> Option<Domain> {
        let range = |from, to| Some(Domain::Range(Span { from: Some(Value::Int64(from)), to: Some(Value::Int64(to)) }));
        match self {
            Part::Year => range(1000, 9999),
            Part::Quarter => Some(Domain::Quarters),
            Part::Month => Some(Domain::Months),
            Part::QuarterOfYear => range(1, 4),
            Part::MonthOfYear => range(1, 12),
            Part::Day => None,
            Part::Weekday => range(1, 7),
            Part::Hour => range(0, 23),
        }
    }

    /// What the values are called, from 1 on, for those that are more than a number.
    pub fn names(self) -> &'static [&'static str] {
        match self {
            Part::Weekday => &["Montag", "Dienstag", "Mittwoch", "Donnerstag", "Freitag", "Samstag", "Sonntag"],
            Part::MonthOfYear => &["Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember"],
            _ => &[],
        }
    }

    pub fn ty(self) -> Type {
        if self == Part::Day { Type::DATE } else { Type::INTEGER }
    }

    /// Whether it depends on the month in which a year begins.
    pub fn of_year(self) -> bool {
        matches!(self, Part::Year | Part::Quarter | Part::QuarterOfYear | Part::MonthOfYear)
    }
}

/// `zeit: {aus: monat, teil: jahr, beginnt: 4}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Derived {
    pub of: (String, usize),
    pub part: Part,
    /// The month in which a year begins, 1 to 12.
    pub begins: i64,
    /// Whether a year is named after the one in which it ends.
    pub by_end: bool,
}

impl Project {
    /// The `Merkmal` from which a part of the time follows that the model does not have yet, with the name of the part.
    pub fn follows_from(&self, part: &str) -> Option<(&'static str, &str)> {
        let (name, part) = Part::NAMES.into_iter().find(|(n, _)| *n == part || part.strip_prefix(n).is_some_and(|rest| ["e", "s"].contains(&rest)))?;
        if self.traits.contains_key(name) || self.hierarchies.contains_key(name) || self.tables.values().any(|t| t.fields.iter().any(|f| f.name == name)) {
            return None;
        }
        let stored = |n: &str| self.tables.values().filter(|t| t.key.iter().chain(&t.attributes).any(|k| k.0 == n)).count();
        let can = |n: &str, t: &Trait| match part {
            Part::Day | Part::Hour => t.ty.meaning == Meaning::Timestamp,
            Part::Weekday | Part::Month => self.is_day(n),
            _ => self.is_day(n) || t.derived.as_ref().map_or(t.allowed == Some(Domain::Months), |d| d.part == Part::Month),
        };
        // What most tables have helps most reports, and a month rather than one of many days.
        let all = self.traits.iter().filter(|(n, t)| can(n, t)).map(|(n, t)| ((stored(n), !self.is_day(n), t.derived.is_none()), n));
        let ((stored, ..), of) = all.max_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(a.1)))?;
        (stored > 0).then_some((name, of.as_str()))
    }
}

/// In microseconds.
pub const DAY: i64 = 86_400_000_000;
/// A Monday before all dates that matter, as a text and in days since 1970.
const MONDAY: (&str, i64) = ("1600-01-03", -135_138);

impl Derived {
    /// SQL for the part of `column`, whose type has this meaning: a day, a time, or else a month like 202701.
    pub fn sql(&self, column: &str, meaning: Meaning) -> String {
        match self.part {
            Part::Day => return format!("CAST({column} AS DATE)"),
            Part::Hour => return format!("EXTRACT(HOUR FROM {column})"),
            Part::Weekday => {
                let days = format!("(CAST({column} AS DATE) - DATE '{}')", MONDAY.0);
                return format!("({days} - {days} / 7 * 7 + 1)");
            }
            _ => {}
        }
        let (mut year, mut month) = match meaning {
            Meaning::Date | Meaning::Timestamp => (format!("EXTRACT(YEAR FROM {column})"), format!("EXTRACT(MONTH FROM {column})")),
            _ => (format!("({column} / 100)"), format!("({column} - {column} / 100 * 100)")),
        };
        if self.begins > 1 {
            let months = format!("({year} * 12 + {month} - {})", self.begins);
            year = format!("({months} / 12 + {})", i64::from(self.by_end));
            month = format!("({months} - {months} / 12 * 12 + 1)");
        }
        match self.part {
            Part::Quarter => format!("({year} * 10 + ({month} + 2) / 3)"),
            Part::Month => format!("({year} * 100 + {month})"),
            Part::QuarterOfYear => format!("(({month} + 2) / 3)"),
            Part::MonthOfYear => month,
            _ => year,
        }
    }

    /// The same for one value.
    pub fn value(&self, v: &Value, meaning: Meaning) -> Option<Value> {
        let Value::Int64(v) = *v else { return None };
        let days = if meaning == Meaning::Timestamp { v.div_euclid(DAY) } else { v };
        let (mut year, mut month) = match meaning {
            Meaning::Date | Meaning::Timestamp => (civil(days).0, civil(days).1),
            _ => (v / 100, v % 100),
        };
        if self.begins > 1 {
            let months = year * 12 + month - self.begins;
            (year, month) = (months / 12 + i64::from(self.by_end), months % 12 + 1);
        }
        Some(Value::Int64(match self.part {
            Part::Year => year,
            Part::Quarter => year * 10 + (month + 2) / 3,
            Part::Month => year * 100 + month,
            Part::QuarterOfYear => (month + 2) / 3,
            Part::MonthOfYear => month,
            Part::Day => days,
            Part::Weekday => (days - MONDAY.1) % 7 + 1,
            Part::Hour => v.rem_euclid(DAY) / (DAY / 24),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::time::{parse_date, parse_timestamp};

    #[test]
    fn a_year_can_begin_in_april() {
        let of = |part, begins, by_end, month| {
            let d = Derived { of: ("monat".into(), 1), part, begins, by_end };
            let Some(Value::Int64(v)) = d.value(&Value::Int64(month), Meaning::Plain) else { panic!() };
            v
        };
        assert_eq!([202703, 202704, 202803].map(|m| of(Part::Year, 4, false, m)), [2026, 2027, 2027]);
        assert_eq!([202703, 202704, 202803].map(|m| of(Part::Year, 4, true, m)), [2027, 2028, 2028]);
        assert_eq!([202703, 202704, 202712].map(|m| of(Part::Quarter, 4, false, m)), [20264, 20271, 20273]);
        assert_eq!([202703, 202704, 202712].map(|m| of(Part::MonthOfYear, 4, false, m)), [12, 1, 9]);
        assert_eq!([202701, 202712].map(|m| of(Part::Year, 1, false, m)), [2027, 2027]);
    }

    #[test]
    fn parts_of_a_day() {
        let of = |part, v: Option<i64>, meaning| Derived { of: ("zeit".into(), 1), part, begins: 1, by_end: false }.value(&Value::Int64(v.unwrap()), meaning).unwrap();
        assert_eq!(parse_date(MONDAY.0), Some(MONDAY.1));
        // The first of January 2027 is a Friday, the last day before 1970 was a Wednesday.
        assert_eq!(of(Part::Weekday, parse_date("2027-01-01"), Meaning::Date), Value::Int64(5));
        assert_eq!(of(Part::Weekday, parse_timestamp("1969-12-31 23:30:00"), Meaning::Timestamp), Value::Int64(3));
        assert_eq!(of(Part::Hour, parse_timestamp("1969-12-31 23:30:00"), Meaning::Timestamp), Value::Int64(23));
        assert_eq!(of(Part::Day, parse_timestamp("1969-12-31 23:30:00"), Meaning::Timestamp), Value::Int64(-1));
    }
}
