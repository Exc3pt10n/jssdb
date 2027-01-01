//! Parts of time that move with the key date: this month, the year so far, the year before.

use crate::allowed::Domain;
use crate::calendar::{Derived, Part};
use crate::model::{Limit, Project};
use jssdb_types::time::{add_months, format_date, format_timestamp, start_of_months, start_of_week};
use jssdb_types::{Meaning, Value};

/// `{zeitraum: jahr, bis: stichtag, vor: 1}` or `{zeitraum: monat, letzte: 12}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Period {
    /// One of `Unit::NAMES`, or a `Merkmal` that says when its year begins.
    pub of: (String, usize),
    /// Whether it ends with the key date.
    pub so_far: bool,
    /// How many periods ago.
    pub back: i64,
    /// How many of them, the last one being that of the key date.
    pub count: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Unit {
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

impl Unit {
    const NAMES: [(&str, Unit); 5] = [("tag", Unit::Day), ("woche", Unit::Week), ("monat", Unit::Month), ("quartal", Unit::Quarter), ("jahr", Unit::Year)];

    fn months(self) -> i64 {
        match self { Unit::Year => 12, Unit::Quarter => 3, _ => 1 }
    }

    /// The same day some periods later. `None` outside of all years that have four digits.
    fn later(self, day: i64, count: i64) -> Option<i64> {
        match self {
            Unit::Day => day.checked_add(count),
            Unit::Week => day.checked_add(count.checked_mul(7)?),
            _ => add_months(day, count.checked_mul(self.months())?),
        }
    }

    /// The first day of the period of `day`, if a year begins with the month `begins`.
    fn start(self, day: i64, begins: i64) -> Option<i64> {
        match self {
            Unit::Day => Some(day),
            Unit::Week => Some(start_of_week(day)),
            _ => add_months(start_of_months(add_months(day, 1 - begins)?, self.months()), begins - 1),
        }
    }
}

/// How finely a `Merkmal` tells times apart, the month in which its year begins, and how to compute it.
fn grain<'a>(p: &'a Project, name: &str) -> Option<(Unit, i64, Option<&'a Derived>)> {
    let t = p.traits.get(name)?;
    if let Some(d) = &t.derived {
        let unit = match d.part {
            Part::Year => Unit::Year,
            Part::Quarter => Unit::Quarter,
            Part::Month => Unit::Month,
            Part::Day => Unit::Day,
            _ => return None,
        };
        return Some((unit, d.begins, Some(d)));
    }
    // Whatever other parts of a time follow from is one.
    let source = || p.traits.values().any(|o| o.derived.as_ref().is_some_and(|d| d.of.0 == name));
    match (t.ty.meaning, &t.allowed) {
        (Meaning::Date | Meaning::Timestamp, _) => Some((Unit::Day, 1, None)),
        (_, Some(Domain::Months)) => Some((Unit::Month, 1, None)),
        (_, Some(Domain::Quarters)) => Some((Unit::Quarter, 1, None)),
        _ if t.ty == crate::model::Type::INTEGER && source() => Some((Unit::Month, 1, None)),
        _ => None,
    }
}

/// The same month, quarter or year one year earlier. `None` for anything else.
pub fn year_before(p: &Project, name: &str, v: &Value) -> Option<Value> {
    let step = match grain(p, name)?.0 {
        Unit::Year => 1,
        Unit::Quarter => 10,
        Unit::Month => 100,
        Unit::Week | Unit::Day => return None,
    };
    if let Value::Int64(v) = v { v.checked_sub(step).map(Value::Int64) } else { None }
}

/// The months or quarters that stand in the columns of a planning, numbered one after the other.
#[derive(Clone, Debug)]
pub struct Steps {
    unit: Unit,
    derived: Derived,
}

impl Steps {
    pub fn of(p: &Project, name: &str) -> Option<Steps> {
        let (unit, begins, derived) = grain(p, name)?;
        let part = match unit {
            Unit::Month => Part::Month,
            Unit::Quarter => Part::Quarter,
            _ => return None,
        };
        let by_end = derived.is_some_and(|d| d.by_end && begins > 1);
        Some(Steps { unit, derived: Derived { of: (String::new(), 0), part, begins, by_end } })
    }

    /// How many make a year.
    pub fn cycle(&self) -> i64 {
        12 / self.unit.months()
    }

    fn base(&self) -> i64 {
        if self.unit == Unit::Month { 100 } else { 10 }
    }

    /// `None` for NULL and for what is no month, such as 202713.
    pub fn number(&self, v: &Value) -> Option<i64> {
        let Value::Int64(v) = *v else { return None };
        let (year, part) = (v.div_euclid(self.base()), v.rem_euclid(self.base()));
        ((1..=9999).contains(&year) && (1..=self.cycle()).contains(&part)).then(|| year * self.cycle() + part - 1)
    }

    pub fn value(&self, number: i64) -> Value {
        Value::Int64(number.div_euclid(self.cycle()) * self.base() + number.rem_euclid(self.cycle()) + 1)
    }

    pub fn show(&self, number: i64) -> String {
        if let Value::Int64(v) = self.value(number) { v.to_string() } else { String::new() }
    }

    pub fn parse(&self, text: &str) -> Option<i64> {
        self.number(&Value::Int64(text.trim().parse().ok()?))
    }

    pub fn of_day(&self, day: i64) -> i64 {
        self.derived.value(&Value::Int64(day), Meaning::Date).and_then(|v| self.number(&v)).unwrap_or(0)
    }

    /// Its first and last day.
    pub fn days(&self, number: i64) -> Option<(i64, i64)> {
        let (year, part) = (number.div_euclid(self.cycle()) - i64::from(self.derived.by_end), number.rem_euclid(self.cycle()));
        // From January 1970 on, where the days begin.
        let first = add_months(0, (year - 1970) * 12 + part * self.unit.months() + self.derived.begins - 1)?;
        Some((first, add_months(first, self.unit.months())? - 1))
    }
}

impl Period {
    /// `vor` or `letzte`.
    pub fn number(text: &str, least: i64) -> Option<i64> {
        text.parse().ok().filter(|n| (least..=1000).contains(n))
    }

    /// Those that readers choose from for a `Merkmal`, with what the page calls them.
    pub fn offered(p: &Project, name: &str, day: i64) -> Vec<(String, Limit)> {
        let mut out = Vec::new();
        let mut add = |of: &str, label: String, so_far, back, count| {
            let period = Period { of: (of.into(), 0), so_far, back, count };
            if period.limit(p, name, day).is_ok() {
                out.push((label, Limit::Period(period)));
            }
        };
        add("tag", "Dieser Tag".into(), false, 0, 1);
        add("tag", "Letzte 7 Tage".into(), false, 0, 7);
        add("monat", "Dieser Monat".into(), false, 0, 1);
        add("monat", "Voriger Monat".into(), false, 1, 1);
        add("monat", "Letzte 12 Monate".into(), false, 0, 12);
        add("quartal", "Dieses Quartal".into(), false, 0, 1);
        // A Merkmal called `jahr` can be a financial year itself. It comes with its own name.
        let own = |n: &str| matches!(grain(p, n), Some((Unit::Year, begins, _)) if begins > 1);
        let years = (!own("jahr")).then(|| ("jahr", "Jahr".to_string())).into_iter();
        for (of, label) in years.chain(p.traits.iter().filter(|(n, _)| own(n)).map(|(n, t)| (n.as_str(), t.label.clone()))) {
            add(of, format!("{label} bis zum Stichtag"), true, 0, 1);
            add(of, format!("{label} davor bis zum selben Tag"), true, 1, 1);
            add(of, format!("{label} ganz"), false, 0, 1);
            add(of, format!("{label} davor ganz"), false, 1, 1);
        }
        out
    }

    /// The word for the key date behind `bis`.
    pub const DAY: &str = "stichtag";

    fn unit(&self, p: &Project) -> Result<(Unit, i64), String> {
        if let Some((unit, begins, _)) = grain(p, &self.of.0) {
            return Ok((unit, begins));
        }
        Unit::NAMES.iter().find(|(n, _)| *n == self.of.0).map(|(_, u)| (*u, 1)).ok_or_else(|| {
            format!("'zeitraum' ist tag, woche, monat, quartal oder jahr, oder ein Merkmal mit 'zeit' wie ein Geschäftsjahr, nicht '{}'", self.of.0)
        })
    }

    /// The first and the last day of it.
    fn days(&self, (unit, begins): (Unit, i64), day: i64) -> Option<(i64, i64)> {
        let day = unit.later(day, -self.back)?;
        let start = unit.start(day, begins)?;
        let last = if self.so_far { day } else { unit.later(start, 1)? - 1 };
        Some((unit.later(start, 1 - self.count)?, last))
    }

    /// From which value to which a `Merkmal` goes in it, or the line of what is wrong.
    pub fn limit(&self, p: &Project, name: &str, day: i64) -> Result<Limit, (usize, String)> {
        let wrong = |m: String| (self.of.1, m);
        let (unit, begins) = self.unit(p).map_err(wrong)?;
        let Some((own, own_begins, derived)) = grain(p, name) else {
            return Err(wrong(format!("'zeitraum' passt nur zu Tagen, Monaten, Quartalen und Jahren. Ist '{name}' ein Monat wie 202701, dann schreib in sein Merkmal: erlaubt: monate")));
        };
        // Whole values that reach beyond the period would bring in more than it says.
        let apart = |months: i64| own >= Unit::Quarter && (own_begins - begins) % months != 0;
        if own > unit || (self.so_far && own == unit && unit != Unit::Day) || (unit == Unit::Week && own != Unit::Day) || apart(own.months()) {
            let what = if self.so_far { format!("{} bis zum Stichtag", self.of.0) } else { self.of.0.clone() };
            return Err(wrong(format!("'{name}' ist zu grob für den Zeitraum '{what}'. Nimm ein Merkmal mit kürzeren Abschnitten, etwa den Monat oder den Tag")));
        }
        let (from, to) = self.days((unit, begins), day).ok_or_else(|| wrong("dieser Zeitraum liegt außerhalb der Jahre 1 bis 9999".into()))?;
        let timestamp = derived.is_none() && p.traits[name].ty.meaning == Meaning::Timestamp;
        let shown = |day: i64, last: bool| {
            let number = |v: Option<Value>| if let Some(Value::Int64(v)) = v { v } else { 0 };
            let of = |part| Derived { of: (String::new(), 0), part, begins: 1, by_end: false }.value(&Value::Int64(day), Meaning::Date);
            match (derived, own) {
                _ if timestamp => format_timestamp((day + i64::from(last)) * crate::calendar::DAY - i64::from(last)),
                (_, Unit::Day) => format_date(day),
                (Some(d), _) => number(d.value(&Value::Int64(day), Meaning::Date)).to_string(),
                (None, Unit::Quarter) => number(of(Part::Quarter)).to_string(),
                (None, _) => number(of(Part::Month)).to_string(),
            }
        };
        let end = |day, last| Some((shown(day, last), self.of.1));
        Ok(Limit::Range(end(from, false), end(to, true)))
    }

    /// A financial year of the model that somebody may have meant by `jahr` or `quartal`.
    pub fn financial<'a>(&self, p: &'a Project) -> Option<&'a str> {
        let (unit, begins) = self.unit(p).ok()?;
        let years: Vec<_> = p.traits.keys().filter_map(|n| Some((n.as_str(), grain(p, n)?))).filter(|(_, g)| g.2.is_some() && g.0 == unit).collect();
        let other = unit >= Unit::Quarter && begins == 1 && years.iter().all(|(_, g)| g.1 != 1);
        years.first().filter(|_| other).map(|(n, _)| *n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jssdb_types::time::parse_date;

    fn days(unit: Unit, begins: i64, (so_far, back, count): (bool, i64, i64), day: &str) -> String {
        let period = Period { of: (String::new(), 0), so_far, back, count };
        let (from, to) = period.days((unit, begins), parse_date(day).unwrap()).unwrap();
        format!("{} {}", format_date(from), format_date(to))
    }

    #[test]
    fn steps_are_numbered_and_know_their_days() {
        let steps = |part, begins, by_end| {
            let unit = if part == Part::Month { Unit::Month } else { Unit::Quarter };
            Steps { unit, derived: Derived { of: (String::new(), 0), part, begins, by_end } }
        };
        let named = [(steps(Part::Month, 1, false), "202712", "202801", "2028-01-01 2028-01-31"), (steps(Part::Quarter, 1, false), "20274", "20281", "2028-01-01 2028-03-31"),
            (steps(Part::Quarter, 4, false), "20274", "20281", "2028-04-01 2028-06-30"), (steps(Part::Quarter, 4, true), "20274", "20281", "2027-04-01 2027-06-30")];
        for (s, a, b, days) in named {
            let n = s.parse(a).unwrap();
            assert_eq!((s.show(n), s.show(n + 1)), (a.to_string(), b.to_string()));
            let (first, last) = s.days(n + 1).unwrap();
            assert_eq!(format!("{} {}", format_date(first), format_date(last)), days);
            assert_eq!([first - 1, first, last, last + 1].map(|d| s.of_day(d) - n), [0, 1, 1, 2]);
        }
        let month = steps(Part::Month, 1, false);
        assert_eq!((month.parse("202713"), month.parse("2027"), month.number(&Value::Null)), (None, None, None));
    }

    #[test]
    fn periods_follow_the_key_date() {
        let (whole, so_far) = ((false, 0, 1), (true, 0, 1));
        assert_eq!(days(Unit::Month, 1, whole, "2028-02-10"), "2028-02-01 2028-02-29");
        assert_eq!(days(Unit::Year, 1, so_far, "2027-05-31"), "2027-01-01 2027-05-31");
        assert_eq!(days(Unit::Year, 1, (true, 1, 1), "2028-02-29"), "2027-01-01 2027-02-28");
        assert_eq!(days(Unit::Month, 1, (false, 0, 12), "2027-03-31"), "2026-04-01 2027-03-31");
        assert_eq!(days(Unit::Month, 1, (false, 1, 12), "2027-03-31"), "2026-03-01 2027-02-28");
        assert_eq!(days(Unit::Week, 1, whole, "2027-01-01"), "2026-12-28 2027-01-03");
        assert_eq!(days(Unit::Day, 1, (false, 0, 7), "2027-01-01"), "2026-12-26 2027-01-01");
        // A year from April.
        assert_eq!(days(Unit::Year, 4, whole, "2027-03-31"), "2026-04-01 2027-03-31");
        assert_eq!(days(Unit::Year, 4, so_far, "2027-04-01"), "2027-04-01 2027-04-01");
        assert_eq!(days(Unit::Year, 4, (false, 1, 1), "2027-04-01"), "2026-04-01 2027-03-31");
        assert_eq!(days(Unit::Quarter, 2, whole, "2027-01-31"), "2026-11-01 2027-01-31");
    }
}
