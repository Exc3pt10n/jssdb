//! Forecasts and outliers for a planning: what `ist` was until the last whole month or quarter, and
//! what may come next for each series of it. The mathematics are in `forecast`.

use crate::access::Reach;
use crate::build::checksum;
use crate::check::view_sql;
use crate::database::{ident, query};
use crate::export::{measure_label, trait_label};
use crate::forecast::{Forecast, Method, Test, forecast, outliers};
use crate::functions;
use crate::http::{list, text};
use crate::model::{Planning, Project};
use crate::period::Steps;
use crate::planning::{self, Actual, Done, Key, PlanUnits, Refused};
use crate::report::{show_measure, show_with, today};
use crate::structure::{Form, conditions};
use jssdb_persist::Store;
use jssdb_storage::Database;
use jssdb_types::time::format_date;
use jssdb_types::{Field, Meaning, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Nobody can say much about more years.
const MOST_YEARS: i64 = 3;
/// The page shows no more series and outliers. All forecasts can be taken over nevertheless.
const MOST_SHOWN: usize = 200;
const MOST_OUTLIERS: usize = 50;
/// A month can end on a weekend or a holiday.
const DAYS_OFF: i64 = 3;

/// `prognose` of a planning.
#[derive(Clone, Debug, PartialEq)]
pub struct Foresight {
    /// The `Merkmale` that make a series. All but the time if nothing is said.
    pub per: Option<Vec<(String, usize)>>,
    pub line: usize,
}

impl Foresight {
    /// Where the `Merkmale` of a series stand in the planning.
    fn places(&self, plan: &Planning) -> Vec<usize> {
        let rows = plan.traits.len().saturating_sub(1);
        match &self.per {
            None => (0..rows).collect(),
            Some(per) => per.iter().filter_map(|(t, _)| plan.traits[..rows].iter().position(|(o, _)| o == t)).collect(),
        }
    }
}

/// The first and last day with a value, for each month or quarter of `ist` by its number.
pub type Booked = BTreeMap<i64, (i64, i64)>;

/// When something was booked, if a day of the view tells the month of `sums`, or one of the tables that
/// the month was computed from.
pub fn booked(p: &Project, plan: &Planning, sums: &BTreeMap<Key, i64>, db: &Database) -> Booked {
    let Some((time, steps)) = plan.traits.last().and_then(|(t, _)| Some((t, Steps::of(p, t)?))) else { return Booked::new() };
    let is_day = |t: &str| p.traits.get(t).is_some_and(|t| matches!(t.ty.meaning, Meaning::Date | Meaning::Timestamp));
    let known = p.view_columns(&plan.view.0).traits;
    let mut days: Vec<&String> = known.iter().filter(|t| is_day(t) && p.traits[*t].derived.is_none()).collect();
    // The one that the month follows from comes first.
    let source = p.traits[time].derived.as_ref().map(|d| &d.of.0);
    days.sort_by_key(|t| Some(*t) != source);
    days.into_iter().find_map(|d| booked_by(p, plan, (time, &steps), d, db)).unwrap_or_else(|| {
        let known: BTreeSet<i64> = sums.keys().filter_map(|k| steps.number(k.0.last()?)).collect();
        booked_before(p, plan, &steps, &known, db)
    })
}

/// The tables that a planned `Kennzahl` comes from, over all steps.
fn sources(p: &Project, plan: &Planning) -> BTreeSet<String> {
    let view = &p.views[&plan.view.0];
    let has = |t: &String| view.query.is_some() || p.tables.get(t).is_some_and(|t| t.fields.iter().any(|f| f.name == plan.measure.0));
    let mut out: BTreeSet<String> = view.tables.iter().map(|t| t.0.clone()).filter(has).collect();
    let order = p.order().unwrap_or_default();
    if let Some(q) = &view.query {
        out.extend(p.tables.keys().filter(|t| q.sql.1.contains(t.as_str())).cloned());
    }
    // Each table stands behind those it reads.
    for (name, reads) in order.into_iter().rev() {
        if out.contains(name) {
            out.extend(reads);
        }
    }
    out
}

/// The day of these tables whose months are those of `ist`, as far as possible.
fn booked_before(p: &Project, plan: &Planning, steps: &Steps, known: &BTreeSet<i64>, db: &Database) -> Booked {
    let mut best: Option<(usize, Booked)> = None;
    for name in sources(p, plan) {
        let (Some(t), Some(stored)) = (p.tables.get(&name), db.table(&name)) else { continue };
        let own = crate::check::columns(t);
        for f in stored.schema().fields.iter().filter(|f| own.contains(&f.name) && matches!(f.meaning, Meaning::Date | Meaning::Timestamp)) {
            let scale = if f.meaning == Meaning::Timestamp { crate::calendar::DAY } else { 1 };
            let d = ident(&f.name);
            let sql = format!("SELECT MIN({d}) AS erster, MAX({d}) AS letzter FROM {} WHERE {d} IS NOT NULL GROUP BY EXTRACT(YEAR FROM {d}), EXTRACT(MONTH FROM {d})", ident(&name));
            let Ok(r) = query(&sql, db) else { continue };
            let mut out = Booked::new();
            for row in r.rows {
                let [Value::Int64(first), Value::Int64(last)] = row[..] else { continue };
                let (first, last) = (first.div_euclid(scale), last.div_euclid(scale));
                let both = out.entry(steps.of_day(first)).or_insert((first, last));
                *both = (both.0.min(first), both.1.max(last));
            }
            let others = out.keys().filter(|k| !known.contains(k)).count() + known.iter().filter(|k| !out.contains_key(k)).count();
            // Another day, such as that of the payment, has values in the months after the last one.
            let ends = out.last_key_value().map(|l| l.0) == known.last();
            if ends && others * 10 <= known.len() && best.as_ref().is_none_or(|b| others < b.0) {
                best = Some((others, out));
            }
        }
    }
    best.map_or_else(Booked::new, |b| b.1)
}

/// The same by one `Merkmal`, unless it says something else than the month, such as the day of a delivery.
fn booked_by(p: &Project, plan: &Planning, (time, steps): (&str, &Steps), day: &str, db: &Database) -> Option<Booked> {
    let needed: Vec<_> = [time, day].into_iter().chain(plan.filters.iter().map(|f| f.0.as_str())).collect();
    let limits: String = conditions(p, &plan.filters, today()).ok()?.into_iter().map(|c| format!(" AND {c}")).collect();
    let (t, d) = (ident(time), ident(day));
    let sql = format!("SELECT {t}, MIN({d}) AS erster, MAX({d}) AS letzter FROM {} AS sicht WHERE {} IS NOT NULL AND {d} IS NOT NULL{limits} GROUP BY {t}",
        view_sql(p, &plan.view.0, &needed, today(), &Reach::All), ident(&plan.measure.0));
    let scale = if p.traits[day].ty.meaning == Meaning::Timestamp { crate::calendar::DAY } else { 1 };
    let (mut out, mut wrong) = (Booked::new(), 0);
    for row in query(&sql, db).ok()?.rows {
        let (Some(at), Value::Int64(first), Value::Int64(last)) = (steps.number(&row[0]), &row[1], &row[2]) else { continue };
        let (first, last) = (first.div_euclid(scale), last.div_euclid(scale));
        if steps.of_day(first) == at && steps.of_day(last) == at {
            out.insert(at, (first, last));
        } else {
            wrong += 1;
        }
    }
    (wrong * 10 <= out.len() && !out.is_empty()).then_some(out)
}

/// One series with its future.
#[derive(Clone, Debug)]
pub struct Series {
    /// The values of `places` and the unit, if units differ.
    pub key: Vec<Value>,
    unit: String,
    /// The number of the first value, and all until the last whole month.
    start: i64,
    history: Vec<i64>,
    pub forecast: Forecast,
    /// For each target: the value, and from where to where 80 of 100 values lie.
    pub values: Vec<i64>,
    pub range: Option<Vec<(i64, i64)>>,
    /// The `Merkmale` but the time of each row in it, with its sum over the last year.
    members: Vec<(Vec<Value>, i64)>,
    /// Whether the form shows it with the opposite sign.
    turned: bool,
}

/// A value of `ist` that nobody would have expected.
#[derive(Clone, Debug, PartialEq)]
pub struct Strange {
    pub key: Vec<Value>,
    unit: String,
    pub at: i64,
    pub value: i64,
    pub usual: i64,
    turned: bool,
}

/// Which value of a forecast to plan with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wanted {
    Middle,
    Low,
    High,
}

impl Wanted {
    pub fn parse(s: &str) -> Option<Wanted> {
        [("mitte", Wanted::Middle), ("unten", Wanted::Low), ("oben", Wanted::High)].into_iter().find(|(n, _)| *n == s).map(|(_, w)| w)
    }
}

pub struct Outlook {
    steps: Steps,
    places: Vec<usize>,
    /// The last month or quarter that counts, and why not a later one.
    pub last: i64,
    pub note: String,
    /// Others that one can choose as the last one, the latest first.
    choices: Vec<i64>,
    pub targets: Vec<i64>,
    /// Those that can be planned but are over, so that they get no forecast.
    over: Vec<i64>,
    /// The largest first.
    pub series: Vec<Series>,
    /// Series without a forecast, because they are too short or have ended.
    pub without: usize,
    /// The latest first.
    pub strange: Vec<Strange>,
}

struct Group {
    sums: BTreeMap<i64, i64>,
    members: BTreeMap<Key, BTreeMap<i64, i64>>,
}

fn whole(v: f64) -> Result<i64, String> {
    // Above this, not every whole number can be told from the next one.
    #[allow(clippy::cast_possible_truncation, reason = "checked")]
    if v.abs() < 9e15 { Ok(v.round() as i64) } else { Err("ein Wert der Prognose ist zu groß".into()) }
}

fn plus(to: &mut i64, v: i64) -> Result<(), String> {
    *to = to.checked_add(v).ok_or("eine Summe wird zu groß")?;
    Ok(())
}

/// The sums of `ist` within `gate` by series, and the first and last number with a value.
fn grouped<'a>(sums: impl Iterator<Item = (&'a Key, &'a i64)>, steps: &Steps, places: &[usize], units: Option<&PlanUnits>) -> Result<BTreeMap<(Key, String), Group>, String> {
    let mut groups: BTreeMap<(Key, String), Group> = BTreeMap::new();
    for (Key(key), v) in sums {
        let Some((at, row)) = key.split_last().and_then(|(t, row)| Some((steps.number(t)?, row))) else { continue };
        let unit = units.map_or(String::new(), |u| u.of(key));
        let name = (Key(places.iter().map(|i| row[*i].clone()).collect()), unit);
        let g = groups.entry(name).or_insert_with(|| Group { sums: BTreeMap::new(), members: BTreeMap::new() });
        plus(g.sums.entry(at).or_default(), *v)?;
        plus(g.members.entry(Key(row.to_vec())).or_default().entry(at).or_default(), *v)?;
    }
    Ok(groups)
}

/// The first and last whole month or quarter of `ist`, and why it is not a later one.
fn whole_span(steps: &Steps, known: (i64, i64), booked: &Booked, day: i64) -> (i64, i64, String) {
    let (mut first, mut last) = known;
    let now = steps.of_day(day);
    let mut note = String::new();
    if last >= now {
        note = format!("{} läuft noch und zählt deshalb nicht mit.", steps.show(now));
        last = now - 1;
    }
    // How many days of it have nothing at the end, and at the beginning.
    let gap = |at: i64, end: bool| {
        let ((first, last), (from, to)) = (booked.get(&at)?, steps.days(at)?);
        Some(if end { to - last } else { first - from })
    };
    let most = |mut others: std::ops::RangeInclusive<i64>, end| others.try_fold(DAYS_OFF, |m, at| Some(gap(at, end).map_or(m, |g| m.max(g)))).unwrap_or(DAYS_OFF);
    let cycle = steps.cycle();
    if let Some(g) = gap(last, true) && last > first && g > most(last - cycle..=last - 1, true) {
        let until = booked.get(&last).map_or(String::new(), |b| format_date(b.1));
        note = format!("{} hat nur Werte bis {until} und zählt deshalb nicht mit.", steps.show(last));
        last -= 1;
    }
    if let Some(g) = gap(first, false) && first < last && g > most(first + 1..=first + cycle, false) {
        first += 1;
    }
    (first, last, note)
}

/// What is planned on, and how it is shown.
pub struct Source<'a> {
    pub p: &'a Project,
    pub name: &'a str,
    pub actual: &'a Actual,
    pub db: &'a Database,
}

impl<'a> Source<'a> {
    fn plan(&self) -> Result<(&'a Planning, &'a Foresight, Steps), String> {
        let plan = self.p.plannings.get(self.name).ok_or_else(|| format!("die Planung '{}' gibt es nicht", self.name))?;
        let f = plan.foresight.as_ref().ok_or_else(|| format!("die Planung '{0}' hat keine Prognose. Dafür braucht planungen/{0}.yaml die Angabe 'prognose: ja'", self.name))?;
        let steps = plan.traits.last().and_then(|(t, _)| Steps::of(self.p, t)).ok_or("eine Prognose braucht Monate oder Quartale in den Spalten")?;
        Ok((plan, f, steps))
    }

    /// The forecast for what can be planned after the last whole month, computed from what is within
    /// `reach`. `until` names another last month.
    pub fn outlook(&self, until: Option<&str>, reach: &Reach, day: i64) -> Result<Outlook, String> {
        let (plan, foresight, steps) = self.plan()?;
        let gate = planning::gate(self.p, plan, reach, self.db)?;
        let (units, form) = (PlanUnits::read(self.p, plan, self.db)?, Form::read(self.p, plan, self.db)?);
        let places = foresight.places(plan);
        let groups = grouped(self.actual.sums.iter().filter(|(k, _)| gate.admits(&k.0)), &steps, &places, units.as_ref())?;
        let numbers = || groups.values().flat_map(|g| g.sums.keys().copied());
        let known = numbers().min().zip(numbers().max()).ok_or("es gibt noch keine Ist-Werte, aus denen sich etwas vorhersagen ließe")?;
        let (first, mut last, mut note) = whole_span(&steps, known, &self.actual.booked, day);
        if let Some(until) = until {
            let chosen = steps.parse(until).filter(|n| (known.0..=known.1).contains(n));
            last = chosen.ok_or_else(|| format!("'{until}' ist kein Zeitraum mit Ist-Werten. Möglich ist {} bis {}", steps.show(known.0), steps.show(known.1)))?;
            note = String::new();
        }
        let cycle = steps.cycle();
        let choices = (known.0..=known.1).rev().take(usize::try_from(cycle).unwrap_or(0)).collect();

        let end = |v: Option<&Value>| v.and_then(|v| steps.number(v));
        let (from, to) = plan.open().map_or((None, None), |s| (end(s.from.as_ref()), end(s.to.as_ref())));
        let start = from.unwrap_or(last + 1).max(last + 1);
        let to = to.unwrap_or(start + cycle - 1);
        if to < start {
            return Err(format!("für alles, was sich planen lässt, gibt es schon Ist-Werte bis {}", steps.show(last)));
        }
        if to - last > MOST_YEARS * cycle {
            return Err(format!("die Ist-Werte reichen nur bis {}, geplant wird bis {}. Weiter als {MOST_YEARS} Jahre voraus wäre eine Prognose geraten", steps.show(last), steps.show(to)));
        }
        let mut out = Outlook {
            targets: (start..=to).collect(),
            over: from.map_or(Vec::new(), |f| (f..=last).collect()),
            steps, places, last, note, choices, series: Vec::new(), without: 0, strange: Vec::new(),
        };
        for ((Key(key), unit), g) in groups {
            let history = match history(&g.sums, first, last) {
                Some(h) => h,
                None => {
                    out.without += 1;
                    continue;
                }
            };
            let example = |g: &Group| g.members.keys().next().map(|k| k.0.iter().cloned().chain([out.steps.value(last)]).collect::<Vec<_>>());
            let turned = form.as_ref().is_some_and(|f| example(&g).is_some_and(|k| f.turned(&k)));
            out.strange.extend(strange(&history, cycle, last)?.into_iter().map(|(at, value, usual)| Strange { key: key.clone(), unit: unit.clone(), at, value, usual, turned }));
            match future(&history, cycle, (last, start, to))? {
                Some((forecast, values, range)) => {
                    let of_year = |m: BTreeMap<i64, i64>| m.range(last - cycle + 1..=last).try_fold(0i64, |s, (_, v)| s.checked_add(*v)).ok_or("eine Summe wird zu groß");
                    let members = g.members.into_iter().map(|(k, m)| Ok((k.0, of_year(m)?))).collect::<Result<_, String>>()?;
                    let start = last + 1 - i64::try_from(history.len()).unwrap_or(0);
                    out.series.push(Series { key, unit, start, history, forecast, values, range, members, turned });
                }
                None => out.without += 1,
            }
        }
        let size = |s: &Series| s.values.iter().map(|v| i128::from(*v).abs()).sum::<i128>();
        // Equal ones stay in the order of their keys.
        out.series.sort_by_key(|s| std::cmp::Reverse(size(s)));
        out.strange.sort_by_key(|s| std::cmp::Reverse((s.at, (i128::from(s.value) - i128::from(s.usual)).abs())));
        let nearer = out.nearer();
        out.note = [out.note.as_str(), &nearer].iter().filter(|t| !t.is_empty()).copied().collect::<Vec<_>>().join(" ");
        Ok(out)
    }
}

/// All values from the first one that is not 0, with 0 where there is none.
fn history(sums: &BTreeMap<i64, i64>, first: i64, last: i64) -> Option<Vec<i64>> {
    let (start, _) = sums.range(first..).find(|(at, v)| **v != 0 && **at <= last)?;
    Some((*start..=last).map(|at| sums.get(&at).copied().unwrap_or(0)).collect())
}

#[allow(clippy::cast_precision_loss, reason = "a forecast has no 16 digits")]
fn numbers(history: &[i64]) -> Vec<f64> {
    history.iter().map(|v| *v as f64).collect()
}

fn years(cycle: i64) -> usize {
    usize::try_from(cycle).unwrap_or(1)
}

/// Outliers of the last two years: the number, the value and the usual one.
fn strange(history: &[i64], cycle: i64, last: i64) -> Result<Vec<(i64, i64, i64)>, String> {
    let back = |at: usize| i64::try_from(history.len() - 1 - at).unwrap_or(0);
    let found = outliers(&numbers(history), years(cycle)).into_iter().filter(|o| back(o.at) < 2 * cycle);
    found.map(|o| Ok((last - back(o.at), history[o.at], whole(o.usual)?))).collect()
}

type Future = (Forecast, Vec<i64>, Option<Vec<(i64, i64)>>);

fn future(history: &[i64], cycle: i64, (last, start, to): (i64, i64, i64)) -> Result<Option<Future>, String> {
    let (skipped, ahead) = (usize::try_from(start - last - 1).unwrap_or(0), usize::try_from(to - last).unwrap_or(0));
    let Some(f) = forecast(&numbers(history), years(cycle), ahead) else { return Ok(None) };
    let positive = history.iter().all(|v| *v >= 0);
    let values = f.values[skipped..].iter().map(|v| whole(*v)).collect::<Result<Vec<_>, _>>()?;
    let range = f.spread.as_ref().map(|s| {
        let one = |(v, s): (&f64, &f64)| Ok((whole(if positive { (v - s).max(0.0) } else { v - s })?, whole(v + s)?));
        f.values[skipped..].iter().zip(&s[skipped..]).map(one).collect::<Result<Vec<_>, String>>()
    }).transpose()?;
    Ok(Some((f, values, range)))
}

impl Series {
    fn wanted(&self, at: usize, wanted: Wanted) -> i64 {
        match (wanted, &self.range) {
            (Wanted::Low, Some(r)) if self.turned => r[at].1,
            (Wanted::High, Some(r)) if self.turned => r[at].0,
            (Wanted::Low, Some(r)) => r[at].0,
            (Wanted::High, Some(r)) => r[at].1,
            _ => self.values[at],
        }
    }

    /// A value for each row of the series, which add up to `total`.
    fn shares(&self, total: i64) -> Vec<i64> {
        let weights: Vec<i64> = self.members.iter().map(|m| m.1).collect();
        // Deductions beside revenue say nothing about proportions, but something was there.
        let sizes: Vec<i64> = weights.iter().map(|w| w.saturating_abs()).collect();
        [weights, sizes, vec![1; self.members.len()]].iter().find_map(|w| planning::split(total, w)).unwrap_or_default()
    }
}

impl Outlook {
    /// Tells two forecasts apart. What is taken over must be what was shown.
    pub fn print(&self) -> String {
        let all: Vec<_> = self.series.iter().map(|s| (&s.key, &s.unit, &s.values, &s.range, &s.members)).collect();
        checksum(format!("{} {:?} {:?} {all:?}", self.last, self.targets, self.over).as_bytes())
    }

    /// The new values of a planning. With `over` the months that are over get `ist`.
    fn cells(&self, wanted: Wanted, over: Option<&Actual>) -> BTreeMap<Key, i64> {
        let mut out = BTreeMap::new();
        for s in &self.series {
            for (i, at) in self.targets.iter().enumerate() {
                let time = self.steps.value(*at);
                for ((row, _), v) in s.members.iter().zip(s.shares(s.wanted(i, wanted))) {
                    out.insert(Key(row.iter().cloned().chain([time.clone()]).collect()), v);
                }
            }
        }
        if let Some(actual) = over {
            let is_over = |k: &Key| k.0.last().and_then(|t| self.steps.number(t)).is_some_and(|n| self.over.contains(&n));
            out.extend(actual.sums.iter().filter(|(k, _)| is_over(k)).map(|(k, v)| (k.clone(), *v)));
        }
        out
    }

    /// A short history tests only the near future, where the error is smaller.
    fn nearer(&self) -> String {
        let ahead = self.targets.last().map_or(0, |t| usize::try_from(t - self.last).unwrap_or(0)).min(years(self.steps.cycle()));
        let tested: Vec<usize> = self.series.iter().filter_map(|s| s.forecast.test).map(|t| t.ahead).filter(|n| *n < ahead).collect();
        let Some(least) = tested.iter().min() else { return String::new() };
        format!("Bei {} von {} Reihen reicht der Test wegen der kurzen Geschichte nur bis zu {least} von {ahead} Zeiträumen voraus. Der Fehler danach ist meist größer als angegeben.", tested.len(), self.series.len())
    }

    /// How far all series together were from known values.
    fn test(&self) -> Option<Test> {
        let tests = self.series.iter().filter_map(|s| s.forecast.test);
        tests.reduce(|a, b| Test { error: a.error + b.error, last_year: a.last_year + b.last_year, size: a.size + b.size, count: a.count + b.count, ahead: a.ahead.min(b.ahead) })
    }
}

/// Take a forecast over into a version, all or nothing. `seen` is the print of the one that was shown.
#[allow(clippy::too_many_arguments, reason = "all of it is known to the caller already")]
pub fn apply(p: &Project, (name, version): (&str, &str), o: &Outlook, (wanted, over): (Wanted, bool), actual: &Actual, change: &Reach, user: &str, store: &mut Store) -> Result<Done, Refused> {
    let plan = planning::planning(p, name, version)?;
    if o.series.is_empty() {
        return Err(Refused::Wrong("es gibt keine Reihe mit einer Prognose".into()));
    }
    let (_, planned) = planning::planned(name, plan, version, store.database())?;
    let gate = planning::gate(p, plan, change, store.database())?;
    let mut done = planning::set(p, (name, version), &o.cells(wanted, over.then_some(actual)), (&planned, actual), (&gate, false), user, store)?;
    done.message.insert_str(0, "Prognose übernommen, ");
    Ok(done)
}

fn percent(part: f64, of: f64) -> String {
    if of > 0.0 { format!("{:.1} %", 100.0 * part / of).replace('.', ",") } else { String::new() }
}

/// What people read about the method of a series.
fn method(m: Method) -> &'static str {
    match m {
        Method::LastYear => "Vorjahr",
        Method::Change => "Vorjahr mit halber Veränderung",
        Method::Level { seasonal: false } => "Niveau",
        Method::Level { seasonal: true } => "Niveau und Jahreszeit",
        Method::Trend { seasonal: false } => "Trend",
        Method::Trend { seasonal: true } => "Trend und Jahreszeit",
    }
}

/// How people read the keys and values of an outlook.
struct Shown<'a> {
    o: &'a Outlook,
    traits: Vec<(Field, &'a std::collections::HashMap<String, String>)>,
    measure: Field,
}

impl<'a> Shown<'a> {
    fn new(s: &Source<'a>, o: &'a Outlook) -> Result<Shown<'a>, String> {
        let (plan, ..) = s.plan()?;
        let mut fields = functions::fields(s.p, plan).ok_or("das Modell ist nicht gültig")?;
        let measure = fields.pop().ok_or("die Kennzahl fehlt")?;
        let traits = o.places.iter().map(|i| (fields[*i].clone(), &s.actual.texts[*i])).collect();
        Ok(Shown { o, traits, measure })
    }

    fn key(&self, key: &[Value], unit: &str) -> Vec<String> {
        let mut out: Vec<String> = self.traits.iter().zip(key).map(|((f, t), v)| show_with(f, v, t)).collect();
        if !unit.is_empty() {
            out.push(unit.into());
        }
        out
    }

    fn number(&self, v: i64, turned: bool) -> String {
        show_measure(&self.measure, &Value::Int64(if turned { v.saturating_neg() } else { v }))
    }

    /// Names of the columns that make a series.
    fn headings(&self, p: &Project) -> Vec<String> {
        let unit = self.o.series.iter().map(|s| &s.unit).chain(self.o.strange.iter().map(|s| &s.unit)).any(|u| !u.is_empty());
        self.traits.iter().map(|(f, _)| trait_label(p, &f.name).to_string()).chain(unit.then(|| "Einheit".into())).collect()
    }
}

fn without(n: usize) -> String {
    match n {
        0 => String::new(),
        1 => "Eine Reihe bleibt ohne Prognose, weil sie weniger als drei Werte hat oder seit einem Jahr keine mehr.".into(),
        n => format!("{n} Reihen bleiben ohne Prognose, weil sie weniger als drei Werte haben oder seit einem Jahr keine mehr."),
    }
}

/// For the page.
pub fn as_json(s: &Source, o: &Outlook) -> Result<String, String> {
    let shown = Shown::new(s, o)?;
    let (plan, ..) = s.plan()?;
    let steps = &o.steps;
    let back = 2 * steps.cycle();
    let times = |all: &[i64]| list(all.iter().map(|n| text(&steps.show(*n))));
    let tested = |t: Option<Test>| t.map_or("null".into(), |t| list([text(&percent(t.error, t.size)), text(&percent(t.last_year, t.size))]));
    let series = |r: &Series| {
        let number = |v: i64| text(&shown.number(v, r.turned));
        // Empty before the series began.
        let known = (o.last - back + 1..=o.last).map(|at| usize::try_from(at - r.start).ok().and_then(|i| r.history.get(i)).map_or("\"\"".into(), |v| number(*v)));
        let sum = r.values.iter().try_fold(0i64, |s, v| s.checked_add(*v)).map_or(String::new(), |v| shown.number(v, r.turned));
        let end = |w: Wanted| if r.range.is_some() { list((0..r.values.len()).map(|i| number(r.wanted(i, w)))) } else { "null".into() };
        list([list(shown.key(&r.key, &r.unit).iter().map(|k| text(k))), text(method(r.forecast.method)), tested(r.forecast.test), text(&sum), list(known),
            list(r.values.iter().map(|v| number(*v))), end(Wanted::Low), end(Wanted::High)])
    };
    let strange = |r: &Strange| list([list(shown.key(&r.key, &r.unit).iter().map(|k| text(k))), text(&steps.show(r.at)), text(&shown.number(r.value, r.turned)), text(&shown.number(r.usual, r.turned))]);
    Ok(format!(
        "{{\"stand\":{},\"bis\":{},\"hinweis\":{},\"moeglich\":{},\"kennzahl\":{},\"merkmale\":{},\"bisher\":{},\"kommend\":{},\"vergangen\":{},\"test\":{},\"reihen\":{},\"anzahl\":{},\"ohne\":{},\"auffaellig\":{},\"auffaellige\":{}}}",
        text(&o.print()), text(&steps.show(o.last)), text(&o.note), times(&o.choices), text(&measure_label(s.p, &plan.view.0, &[], &plan.measure.0)),
        list(shown.headings(s.p).iter().map(|h| text(h))), times(&(o.last - back + 1..=o.last).collect::<Vec<_>>()), times(&o.targets), times(&o.over),
        tested(o.test()), list(o.series.iter().take(MOST_SHOWN).map(series)), o.series.len(), text(&without(o.without)),
        list(o.strange.iter().take(MOST_OUTLIERS).map(strange)), o.strange.len()))
}

/// For the command line and assistants.
pub fn as_text(s: &Source, until: Option<&str>, reach: &Reach) -> Result<String, String> {
    let o = s.outlook(until, reach, today())?;
    let (shown, (plan, ..)) = (Shown::new(s, &o)?, s.plan()?);
    let steps = &o.steps;
    let span = |all: &[i64]| all.first().zip(all.last()).map_or(String::new(), |(a, b)| format!("{} bis {}", steps.show(*a), steps.show(*b)));
    let mut out = format!("Prognose für {}, {}: {}\n", plan.title, measure_label(s.p, &plan.view.0, &[], &plan.measure.0), span(&o.targets));
    let mut line = |t: &str| if !t.is_empty() { out.push_str(t); out.push('\n') };
    line(format!("Grundlage sind Ist-Werte bis {}. {}", steps.show(o.last), o.note).trim_end());
    if let Some(t) = o.test() {
        line(&format!("Im Test an bekannten Werten lag die Prognose um {} daneben, der Vorjahreswert um {}.", percent(t.error, t.size), percent(t.last_year, t.size)));
    }
    line(&without(o.without));
    let headings = shown.headings(s.p);
    let columns: Vec<String> = headings.iter().cloned().chain(["Verfahren", "Fehler im Test", "Fehler Vorjahr", "Summe", "je Zeitraum etwa"].map(String::from)).collect();
    line(&format!("\n{}", columns.join(" | ")));
    for r in o.series.iter().take(MOST_SHOWN) {
        let (error, before) = r.forecast.test.map_or(("ungeprüft".into(), String::new()), |t| (percent(t.error, t.size), percent(t.last_year, t.size)));
        let sum = r.values.iter().try_fold(0i64, |s, v| s.checked_add(*v)).map_or(String::new(), |v| shown.number(v, r.turned));
        let wide = r.range.as_ref().map_or(String::new(), |all| {
            let half = all.iter().zip(&r.values).map(|((_, high), v)| i128::from(*high) - i128::from(*v)).sum::<i128>() / i128::try_from(all.len().max(1)).unwrap_or(1);
            format!("± {}", shown.number(i64::try_from(half).unwrap_or(i64::MAX), false))
        });
        line(&shown.key(&r.key, &r.unit).into_iter().chain([method(r.forecast.method).into(), error, before, sum, wide]).collect::<Vec<_>>().join(" | "));
    }
    if o.series.len() > MOST_SHOWN {
        line(&format!("… und {} weitere Reihen", o.series.len() - MOST_SHOWN));
    }
    if o.strange.is_empty() {
        line("\nKeine auffälligen Werte in den letzten zwei Jahren.");
        return Ok(out);
    }
    line(&format!("\nAuffällige Werte in den letzten zwei Jahren: {}", o.strange.len()));
    line(&headings.iter().map(String::as_str).chain(["Zeitraum", "Ist", "üblich wären etwa"]).collect::<Vec<_>>().join(" | "));
    for r in o.strange.iter().take(MOST_OUTLIERS) {
        let more = [steps.show(r.at), shown.number(r.value, r.turned), shown.number(r.usual, r.turned)];
        line(&shown.key(&r.key, &r.unit).into_iter().chain(more).collect::<Vec<_>>().join(" | "));
    }
    Ok(out)
}

/// What a run says about outliers in the last whole month that were not there before it. It does not
/// name them, because not everybody who loads data may see them.
pub fn news(p: &Project, name: &str, before: &Database, after: &Database) -> Result<Option<String>, String> {
    let plan = &p.plannings[name];
    let Some(foresight) = &plan.foresight else { return Ok(None) };
    let Some(steps) = plan.traits.last().and_then(|(t, _)| Steps::of(p, t)) else { return Ok(None) };
    let found = |db: &Database| {
        let a = planning::read_actual(p, plan, db)?;
        let units = PlanUnits::read(p, plan, db)?;
        let groups = grouped(a.sums.iter(), &steps, &foresight.places(plan), units.as_ref())?;
        let numbers = || groups.values().flat_map(|g| g.sums.keys().copied());
        let Some(known) = numbers().min().zip(numbers().max()) else { return Ok((0, Vec::new())) };
        let (first, last, _) = whole_span(&steps, known, &a.booked, today());
        let mut out = Vec::new();
        for (key, g) in groups {
            let Some(h) = history(&g.sums, first, last) else { continue };
            out.extend(strange(&h, steps.cycle(), last)?.into_iter().filter(|s| s.0 == last).map(|s| (key.clone(), s.0, s.1)));
        }
        Ok::<_, String>((last, out))
    };
    let (last, mut new) = found(after)?;
    if new.is_empty() {
        return Ok(None);
    }
    // Before the first run there is nothing, and after a change of the model it may not be readable.
    let old = found(before).map_or(Vec::new(), |f| f.1);
    new.retain(|n| !old.contains(n));
    Ok((!new.is_empty()).then(|| {
        let many = if new.len() == 1 { "ein auffälliger Wert".into() } else { format!("{} auffällige Werte", new.len()) };
        format!("Planung '{}': {many} in {}. Welche, steht dort unter Prognose", plan.title, steps.show(last))
    }))
}
