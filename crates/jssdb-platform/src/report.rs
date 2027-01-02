//! Runs a report: rows and columns of `Merkmale`, with sums of `Kennzahlen`.

use crate::access::{LISTED, Reach, list_table};
use crate::check::{limit_sql, running, texts, view_sql};
use crate::database::{ident, query};
use crate::convert::{UNIT, decimals};
use crate::formula;
use crate::lights::{Colour, Light};
use crate::hierarchy::{self, Tree};
use crate::model::{Chart, Convert, Course, How, Limit, NOT_KNOWN, Project, Report, Sort, Type};
use crate::planning::{Key, planned_by, planned_with_unit};
use crate::structure::{Across, DEVIATION, Filled, Look, Origin, Rows, Spot, with_needs};
use crate::total::{Figure, Totals, Unit};
use jssdb_execution::QueryResult;
use jssdb_storage::Database;
use jssdb_types::{Field, Meaning, Value};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// `Merkmale` and `Kennzahlen` of a line.
pub type Line = (Vec<Value>, Vec<Value>);

/// The result, laid out as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Pivot {
    /// The `Merkmale` of the rows.
    pub rows: Vec<Field>,
    /// The `Merkmal` of the columns with its values. Without one, a single value that is NULL.
    pub column: Option<Field>,
    pub across: Vec<Value>,
    pub measures: Vec<Field>,
    /// Values of the `Merkmale`, then the `Kennzahlen` for each value of `across` in turn. A sum
    /// has only the outer `Merkmale` that it is for.
    pub lines: Vec<Line>,
    /// Texts for the values of `rows` and at the end of `column`.
    texts: Vec<HashMap<String, String>>,
    /// The place of a hierarchy among `rows`. Its keys are texts, ready to be shown.
    pub hierarchy: Option<usize>,
    /// For each line its depth in the hierarchy, and whether it is a node. Empty without one.
    pub places: Vec<(usize, bool)>,
    /// For a `Kennzahl` with different units the one of each line and value across.
    units: Vec<(String, Vec<Vec<Unit>>, Field)>,
    /// For each line and value across how it shows what is not computed by a formula of the report. Empty without a structure.
    looks: Vec<Vec<Option<Look>>>,
    formulas: Vec<String>,
    /// For each `Kennzahl` the decimal places that the model wants to be seen.
    decimals: Vec<Option<u8>>,
    /// The `Kennzahlen` computed with decimal places that the model names.
    exact: Vec<String>,
    /// The line with all that `hoechstens` leaves out, if it is one like the others.
    pub rest: Option<usize>,
    /// Whether the lines come from a structure.
    pub structure: bool,
    /// For each `Kennzahl` its limits.
    lights: Vec<Option<Light>>,
    /// Whether amounts of different units are converted to the one that the model names first, for which limits are meant.
    usual_unit: bool,
    /// What stands behind the lines of a hierarchy or structure, and for each line which of these.
    origins: Vec<Origin>,
    from: Vec<Option<usize>>,
    /// With `rest` the values of the first `Merkmal` that have a line of their own, each with what this line says.
    firsts: Vec<(Value, Value)>,
    /// What the line with everything else says there, whatever other `Merkmale` the report has.
    rest_of: Option<Value>,
}

/// Today in UTC, in days since 1970-01-01.
pub fn today() -> i64 {
    crate::runs::now().div_euclid(86_400_000_000)
}

/// More would fit neither a screen nor a reader.
const MAX_ACROSS: usize = 500;

/// What a reader chooses for one look at a report. Everything else stays as the model says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub rows: Option<Vec<String>>,
    /// `Some(None)` means no columns.
    pub column: Option<Option<String>>,
    /// Hold together with the filters of the model.
    pub filters: Vec<(String, Limit)>,
    /// `Some(None)` means the order of the `Merkmale`.
    pub sort: Option<Option<Sort>>,
    /// One of the units that the model names for converting, or an empty text for those of the rows.
    pub unit: Option<String>,
    /// Another day, if the report leaves it open.
    pub day: Option<i64>,
}

/// The report with what a reader chose. They get only `Merkmale` that the model names for it,
/// because its other ones could show more than the report is meant to.
pub fn chosen(p: &Project, name: &str, choice: &Choice) -> Result<Report, String> {
    let mut r = find(p, name)?.clone();
    let known: Vec<String> = r.rows.iter().chain(&r.column).chain(&r.more).map(|t| t.0.clone()).collect();
    if let Some(day) = choice.day {
        if !r.any_day {
            return Err("der Stichtag dieses Berichts steht fest".into());
        }
        r.day = Some(day);
    }
    if choice.rows.iter().flatten().any(|t| t == Course::DAY) && r.course.is_some() {
        return Err("die Stichtage eines Verlaufs können nur in den Spalten stehen".into());
    }
    let allowed = |t: &String| known.contains(t).then_some(()).ok_or_else(|| format!("nach '{t}' lässt sich dieser Bericht nicht aufteilen"));
    if let Some(rows) = &choice.rows {
        rows.iter().try_for_each(allowed)?;
        r.rows = rows.iter().map(|t| (t.clone(), 0)).collect();
    }
    if let Some(column) = &choice.column {
        column.iter().try_for_each(allowed)?;
        r.column = column.clone().map(|t| (t, 0));
    }
    if let Some(unit) = &choice.unit {
        let all = r.convert.take().ok_or("dieser Bericht rechnet nichts um")?;
        let usual = all.to.first().is_some_and(|t| t.0 == *unit);
        if !usual {
            // Limits are meant for the unit that the model names first.
            let foreign: Vec<String> = r.lights.iter().map(|l| l.0.clone()).filter(|n| r.has_unit(p, n)).collect();
            r.lights.retain(|l| !foreign.contains(&l.0));
            r.other_unit = true;
        }
        if !unit.is_empty() {
            let to: Vec<_> = all.to.iter().filter(|t| t.0 == *unit).cloned().collect();
            if to.is_empty() {
                return Err(format!("in '{unit}' lässt sich dieser Bericht nicht umrechnen"));
            }
            r.convert = Some(Convert { to, ..all });
        }
    }
    if r.column.as_ref().is_none_or(|c| c.0 != Course::DAY) {
        r.course = None;
    }
    if r.rows.is_empty() {
        return Err("ein Bericht braucht mindestens ein Merkmal in den Zeilen".into());
    }
    let shown: Vec<_> = r.rows.iter().chain(&r.column).map(|(t, _)| t.as_str()).collect();
    for (i, t) in shown.iter().enumerate() {
        if shown[..i].iter().any(|o| p.base(o) == p.base(t)) {
            return Err(format!("'{}' kann nur einmal im Bericht stehen", p.base(t)));
        }
    }
    if r.rows.iter().filter(|(t, _)| p.arranges(t)).count() > 1 {
        return Err("in den Zeilen kann nur eine Hierarchie oder Struktur stehen".into());
    }
    if r.column.as_ref().is_some_and(|c| p.hierarchies.contains_key(&c.0)) {
        return Err("eine Hierarchie kann nicht in den Spalten stehen".into());
    }
    if p.structure(&r).is_none() {
        // There is no line of which it could be a part.
        r.computed.retain(|c| !matches!(c.how, How::Share { .. }));
    }
    if let Some(sort) = &choice.sort {
        r.sort.clone_from(sort);
    }
    if r.rows.iter().any(|(t, _)| p.arranges(t)) {
        // Whoever puts a hierarchy into the rows wants its order.
        r.sort = None;
    }
    // Nor does the order by a column stay when other ones take its place.
    let columns = r.column.as_ref().and_then(|c| p.structures.get(&c.0));
    if r.sort.as_ref().is_some_and(|s| match (columns, &s.across) {
        (Some(all), Some(a)) => all.lines.iter().all(|l| l.name != *a),
        (columns, across) => columns.is_some() || across.is_some(),
    }) {
        r.sort = None;
    }
    sortable(p, &r)?;
    let day = r.day.unwrap_or_else(today);
    for (t, limit) in &choice.filters {
        if !known.iter().any(|k| k == t || p.base(k) == t) {
            return Err(format!("nach '{t}' lässt sich dieser Bericht nicht filtern"));
        }
        if !p.hierarchies.contains_key(t) {
            limit_sql(p, t, limit, day).map_err(|e| e.1)?;
        }
        r.filters.push((t.clone(), 0, limit.clone()));
    }
    Ok(r)
}

fn find<'a>(p: &'a Project, name: &str) -> Result<&'a Report, String> {
    p.reports.get(name).ok_or_else(|| {
        let names: Vec<_> = p.reports.keys().map(String::as_str).collect();
        format!("den Bericht '{name}' gibt es nicht. Vorhanden sind: {}", names.join(", "))
    })
}

/// More would not help anybody to choose.
const MAX_CHOICES: usize = 1000;

/// The values of a `Merkmal` that a report has, as one writes and as one reads them, and whether
/// there are more.
pub fn values(p: &Project, name: &str, of: &str, day: Option<i64>, reach: &Reach, db: &Database) -> Result<(Vec<(String, String)>, bool), String> {
    let choice = Choice { rows: Some(vec![of.into()]), column: Some(None), day, ..Choice::default() };
    let r = Report { subtotals: false, sort: None, computed: Vec::new(), ..chosen(p, name, &choice)? };
    if p.hierarchies.contains_key(of) {
        return nodes(p, r, of, reach, db);
    }
    if p.arranges(of) {
        return Err("filtern lässt sich nur nach Merkmalen".into());
    }
    let found = run(p, &r, reach, db)?;
    let field = &found.rows[0];
    let one = |(keys, _): &Line| {
        let value = if keys[0] == Value::Null { Limit::NOTHING.into() } else { field.show(&keys[0]) };
        (value, show_with(field, &keys[0], &found.texts[0]))
    };
    Ok((found.lines.iter().take(MAX_CHOICES).map(one).collect(), found.lines.len() > MAX_CHOICES))
}

/// The nodes and values of a hierarchy that a report has, one below the other.
fn nodes(p: &Project, mut r: Report, of: &str, reach: &Reach, db: &Database) -> Result<(Vec<(String, String)>, bool), String> {
    let day = r.day.unwrap_or_else(today);
    r.rows = vec![(p.base(of).into(), 0)];
    let found = run(p, &r, reach, db)?;
    let field = &found.rows[0];
    let present: Vec<Value> = found.lines.iter().map(|l| l.0[0].clone()).collect();
    let mut out: Vec<(String, String)> = Vec::new();
    for s in Tree::read(p, of, day, db)?.steps(&present) {
        let (name, shown) = match s.node {
            // No node of the tree, so nothing to filter by.
            Some((name, _)) if name == hierarchy::REST => break,
            Some(node) => node,
            None => (field.show(&s.values[0]), show_with(field, &s.values[0], &found.texts[0])),
        };
        // What is booked on a node itself is below it, too.
        if !out.iter().any(|(n, _)| *n == name) {
            out.push((name, format!("{}{shown}", "\u{a0}\u{a0}\u{a0}".repeat(s.level))));
        }
    }
    let more = out.len() > MAX_CHOICES;
    out.truncate(MAX_CHOICES);
    Ok((out, more))
}

pub fn report(p: &Project, name: &str, reach: &Reach, db: &Database) -> Result<Pivot, String> {
    run(p, find(p, name)?, reach, db)
}

/// The report as text. The sums of everything follow, to be compared with the source, and
/// what a chart of it would leave out: whoever builds it cannot always look at the page.
pub fn as_text(p: &Project, name: &str, day: Option<i64>, reach: &Reach, db: &Database) -> Result<String, String> {
    let r = &chosen(p, name, &Choice { day, ..Choice::default() })?;
    let shown = run(p, r, reach, db)?;
    let mut out = shown.to_text();
    let summed = shown.lines.last().is_none_or(|(keys, _)| keys.is_empty()) && r.column.is_none();
    // A figure that runs along the columns has no sum, and days are not added up.
    let own = r.rows.iter().chain(&r.column).any(|(t, _)| p.structures.contains_key(t));
    if !summed && !own && r.course.is_none() && let Ok(total) = run(p, &r.total(), reach, db)
        && total.lines.last().is_some_and(|(keys, _)| keys.is_empty())
    {
        let sums = total.measures.iter().enumerate().map(|(i, f)| (&f.name, total.cell(total.lines.len() - 1, i)));
        let sums: Vec<_> = sums.filter(|(_, v)| !v.is_empty()).map(|(name, v)| format!("{name} {v}")).collect();
        if !sums.is_empty() {
            out.push_str(&format!("Gesamt: {}\n", sums.join(", ")));
        }
    }
    if r.column.is_none() {
        return Ok(out);
    }
    let tiles = p.overviews.values().flat_map(|o| &o.tiles).filter(|t| t.report.0 == name);
    let mut charts: Vec<_> = tiles.filter_map(|t| t.chart(r)).chain(r.chart).collect();
    charts.sort_by_key(|c| c.name());
    charts.dedup();
    for c in charts {
        let upper = |i: usize| shown.places.get(i).is_none_or(|(level, _)| *level == 0);
        let rows = shown.lines.iter().enumerate().filter(|(i, (keys, _))| keys.len() == shown.rows.len() && upper(*i)).count();
        let series = if c == Chart::Bars { shown.across.len() } else { rows };
        if series > MAX_SERIES {
            out.push_str(&format!(
                "Hinweis: Als '{}' zeigt das Diagramm nur die {MAX_SERIES} größten von {series} Reihen. Lesbarer ist ein eigener Bericht ohne 'spalten'\n", c.name()));
        }
    }
    Ok(out)
}

/// As many as `chart.js` draws.
const MAX_SERIES: usize = 8;

impl Report {
    /// Whether a figure is an amount in the unit of its rows. A ratio says its own unit, such as percent.
    pub fn has_unit(&self, p: &Project, name: &str) -> bool {
        match self.computed.iter().find(|c| c.name == name) {
            Some(c) => c.unit.is_none() && formula::names(c).iter().any(|n| *n != name && self.has_unit(p, n.split('.').next().unwrap_or(n))),
            None => p.figure(&self.view.0, name).is_some_and(|f| f.unit.is_some()),
        }
    }

    /// How a `Kennzahl` is converted, if it is.
    fn converts(&self, p: &Project, f: &Figure) -> Option<&Convert> {
        let of = |c: &&Convert| p.rates.get(&c.rates.0).is_some_and(|r| f.unit.as_ref() == Some(&r.of.0));
        self.convert.as_ref().filter(of)
    }

    /// The report without some `Kennzahlen` and all that is computed from them or sorted by them.
    /// `None` if none is left.
    pub fn without(&self, p: &Project, hidden: &[&str]) -> Option<Report> {
        let (r, _) = self.parted(p, hidden);
        // A formula of numbers alone has no rows to stand in.
        (!r.measures.is_empty() || r.computed.iter().any(|c| !formula::names(c).is_empty())).then_some(r)
    }

    /// What is left without the `hidden` ones, and the names of all that had to go.
    pub fn parted(&self, p: &Project, hidden: &[&str]) -> (Report, Vec<String>) {
        let mut r = self.clone();
        let mut gone: Vec<String> = hidden.iter().map(|h| h.to_string()).collect();
        // The name before a space or a point is that of the `Kennzahl`, behind it is a version.
        let is_gone = |gone: &[String], n: &str| gone.iter().any(|g| n == g || n.strip_prefix(g.as_str()).is_some_and(|rest| rest.starts_with([' ', '.'])));
        r.measures.retain(|(m, _)| !is_gone(&gone, m));
        // Each uses only those before it.
        r.computed.retain(|c| {
            let keep = !is_gone(&gone, &c.name) && !formula::names(c).iter().any(|n| is_gone(&gone, n));
            if !keep {
                gone.push(c.name.clone());
            }
            keep
        });
        r.plans.retain(|(plan, _, _)| p.plannings.get(plan).is_none_or(|plan| !is_gone(&gone, &plan.measure.0)));
        r.drawn.retain(|(m, _)| !is_gone(&gone, m));
        r.lights.retain(|(m, _)| !is_gone(&gone, m));
        r.sort = r.sort.filter(|s| !is_gone(&gone, &s.by));
        (r, gone)
    }

    /// The same report with nothing across, and a last line that has the sum of everything.
    pub fn total(&self) -> Report {
        Report { column: None, course: None, subtotals: true, sort: None, ..self.clone() }
    }

    /// The same for a tile. A structure stays in the columns, because its sums say more than the one of everything.
    pub fn figures(&self, p: &Project) -> Report {
        Report { column: self.column.clone().filter(|c| p.structures.contains_key(&c.0)), ..self.total() }
    }
}

/// Whether the rows of a report can have the order that it asks for.
pub fn sortable(p: &Project, r: &Report) -> Result<(), String> {
    let Some(sort) = &r.sort else { return Ok(()) };
    match (r.column.as_ref().and_then(|c| p.structures.get_key_value(&c.0)), &sort.across) {
        (Some((name, s)), across) if across.as_ref().is_none_or(|a| s.lines.iter().all(|l| l.name != *a)) => {
            let all = s.lines.iter().map(|l| l.name.as_str()).collect::<Vec<_>>().join(", ");
            return Err(match across {
                // Its lines are no parts of a whole, so a sum over them means nothing.
                None => format!("mit der Struktur '{name}' in den Spalten braucht 'sortierung' eine 'spalte', nämlich eine von: {all}"),
                Some(a) => format!("die Struktur '{name}' hat keine Spalte '{a}', nur: {all}"),
            });
        }
        (None, Some(_)) => return Err("'spalte' in 'sortierung' gehört zu einer Struktur in den Spalten".into()),
        _ => {}
    }
    if r.rows.iter().any(|(t, _)| p.arranges(t)) {
        return Err("mit einer Hierarchie oder Struktur in den Zeilen lässt sich ein Bericht nicht sortieren".into());
    }
    let mut names: Vec<String> = Vec::new();
    for (m, _) in &r.measures {
        names.push(m.clone());
        for (plan, _, versions) in &r.plans {
            for (v, _) in versions.iter().filter(|_| p.plannings.get(plan).is_some_and(|p| p.measure.0 == *m)) {
                names.push(format!("{m} {v}"));
                if r.deviation {
                    names.push(format!("{m}{DEVIATION}{v}"));
                }
            }
        }
    }
    let mut running: Vec<&str> = Vec::new();
    for c in &r.computed {
        if matches!(c.how, How::Running(_)) || formula::names(c).iter().any(|n| running.contains(n)) {
            running.push(&c.name);
        } else {
            names.push(c.name.clone());
        }
    }
    if running.contains(&sort.by.as_str()) {
        return Err(format!("nach '{}' lässt sich nicht sortieren, weil eine laufende Summe selbst von der Reihenfolge abhängt", sort.by));
    }
    if !names.contains(&sort.by) {
        return Err(format!("nach '{}' lässt sich nicht sortieren, nur nach: {}", sort.by, names.join(", ")));
    }
    Ok(())
}

/// Lines in the order of a `Kennzahl`. Each value of an outer `Merkmal` stands where its sum
/// belongs. What `most` leaves out becomes one line whose first key is a text, the last one.
fn sorted(r: &Report, sort: &Sort, fields: &[Field], lines: Vec<Line>, columns: Option<(&Across, &[Value])>, totals: &Totals) -> Result<(Vec<Line>, bool), String> {
    let (rows, count) = (r.rows.len(), fields.len());
    // The figures of each group. Computed ones do not add up, so they are computed for the group.
    // Several days are no sum, so the last one decides about the order.
    let from = |cells: &[Value]| if r.course.is_some() { cells.len() - count } else { 0 };
    // The columns of a structure stay, since formulas compare them.
    let once = if columns.is_some() { lines.clone() } else { lines.iter().map(|(k, cells)| Ok((k.clone(), totals.sum(cells[from(cells)..].chunks(count))?))).collect::<Result<_, String>>()? };
    let mut groups = Arranged { rows, totals, subtotals: true, tree: None, lines: Vec::new(), places: Vec::new(), starts: Vec::new(), blocks: 0, origins: Vec::new() };
    groups.add(once, 0, Place::default())?;
    let mut fields = fields.to_vec();
    let mut units = totals.finish(&mut groups.lines, columns.map(|c| c.1), &mut fields)?;
    let mut looks = Vec::new();
    if let Some((c, _)) = columns {
        looks.resize(groups.lines.len(), c.looks(None));
        c.turn(&mut groups.lines)?;
        c.compute(&mut groups.lines, &fields, &mut units, &looks)?;
    }
    let mut layout = formula::Layout { across: columns.is_some(), rows, starts: &groups.starts, lines: &mut groups.lines, fields: &mut fields, filled: None, looks: &looks, units: &units, formulas: Vec::new(), exact: Some(&sort.by) };
    // Others may be made of the one that counts, and need it as it is shown. They don't matter here.
    let needed = r.computed.iter().position(|c| c.name == sort.by).map_or(r.computed.len(), |i| i + 1);
    r.computed[..needed].iter().try_for_each(|c| layout.add(c))?;
    let at = fields.iter().position(|f| f.name == sort.by).ok_or_else(|| format!("'{}' fehlt", sort.by))?;
    let at = at + columns.zip(sort.across.as_ref()).and_then(|((c, _), name)| c.position(name)).unwrap_or(0) * fields.len();
    // One map for each length, because keys compare only what both have.
    let mut figures = vec![BTreeMap::new(); rows + 1];
    for (k, mut cells) in groups.lines {
        figures[k.len()].insert(Key(k), cells.swap_remove(at));
    }
    let mut lines: Vec<(Vec<Value>, Line)> = lines.into_iter().map(|l| {
        let of = |n: usize| figures[n].get(&Key(l.0[..n].to_vec())).cloned().unwrap_or(Value::Null);
        ((1..=rows).map(of).collect(), l)
    }).collect();
    lines.sort_by(|(a, (ka, _)), (b, (kb, _))| {
        let one = |i: usize| {
            let (x, y) = (&a[i], &b[i]);
            let order = if sort.descending && *x != Value::Null && *y != Value::Null { compare(y, x) } else { compare(x, y) };
            order.then_with(|| compare(&ka[i], &kb[i]))
        };
        (0..rows).map(one).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut lines: Vec<Line> = lines.into_iter().map(|l| l.1).collect();
    let Some(most) = sort.most else { return Ok((lines, false)) };
    let starts: Vec<usize> = (0..lines.len()).filter(|&i| i == 0 || lines[i - 1].0[0] != lines[i].0[0]).collect();
    let Some(&first) = starts.get(most) else { return Ok((lines, false)) };
    let rest = lines.split_off(first);
    let mut key = vec![Value::Null; rows];
    key[0] = Value::Utf8(format!("Übrige ({})", starts.len() - most));
    lines.push((key, totals.sum(rest.iter().map(|l| &l.1[..]))?));
    Ok((lines, true))
}

/// Which `Kennzahlen` a chart shows: for each a number that those have in common which can share
/// an axis, or `None`. What is computed has its own axis, because a price is no amount.
pub fn axes(r: &Report, measures: &[Field]) -> Vec<Option<usize>> {
    let mut seen: Vec<&str> = Vec::new();
    measures.iter().map(|f| {
        let own = f.name.split(' ').next().unwrap_or(&f.name);
        let drawn = r.drawn.is_empty() || r.drawn.iter().any(|(n, _)| n == own);
        // A plan belongs beside what it plans. A deviation is far smaller than both.
        let axis = if f.name.contains(DEVIATION) { f.name.as_str() } else { own };
        drawn.then(|| seen.iter().position(|s| *s == axis).unwrap_or_else(|| {
            seen.push(axis);
            seen.len() - 1
        }))
    }).collect()
}

/// Only the rows within `reach` are read, so that no sum contains more.
pub fn run(p: &Project, given: &Report, reach: &Reach, db: &Database) -> Result<Pivot, String> {
    let mut inner = given.clone();
    // The structure, its place, and whether single values stand below its lines.
    let structure = p.structure(given).map(|(at, s)| {
        inner.filters.extend(s.scope.iter().cloned());
        // Not if they stand in the report anyway.
        let detail = s.detail.iter().find(|(d, _)| !given.rows.iter().chain(&given.column).any(|(t, _)| p.base(t) == d));
        detail.iter().for_each(|d| inner.rows.insert(at + 1, (*d).clone()));
        (at, s, detail.is_some())
    });
    let columns = given.column.as_ref().and_then(|c| p.structures.get(&c.0));
    inner.filters.extend(columns.iter().flat_map(|s| s.scope.iter().cloned()));
    let r = &inner;
    // A course has no Merkmal in the columns, but one query for each day.
    let column = r.column.iter().filter(|_| r.course.is_none());
    let traits: Vec<_> = r.rows.iter().chain(column.clone()).map(|(t, _)| ident(p.base(t))).collect();
    // What only formulas need is read too, and taken out at the end.
    let stored = p.view_columns(&r.view.0).measures;
    let mut hidden: Vec<&str> = Vec::new();
    for c in &r.computed {
        running(p, r, c)?;
        for n in formula::names(c).into_iter().map(|n| n.split('.').next().unwrap_or(n)) {
            if stored.iter().any(|m| m == n) && !hidden.contains(&n) && !r.measures.iter().any(|(m, _)| m == n) {
                hidden.push(n);
            }
        }
    }
    let measures: Vec<&str> = r.measures.iter().map(|(m, _)| m.as_str()).chain(hidden.iter().copied()).collect();
    let mut special: Vec<Figure> = measures.iter().filter_map(|m| p.figure(&r.view.0, m)).collect();
    let converted = |f: &Figure| r.converts(p, f).is_some();
    // Of what does not add up, the query only says whether there is a value.
    let sums = measures.iter().map(|m| {
        let sum = if special.iter().any(|s| s.name == *m) { "MAX" } else { "SUM" };
        format!("{sum}({0}) AS {0}", ident(m))
    });
    let select: Vec<_> = traits.iter().cloned().chain(sums).collect();
    let (select, by) = (select.join(", "), traits.join(", "));
    let day = r.day.unwrap_or_else(today);
    let days = r.course.as_ref().map(|c| c.days(day));
    let needed: Vec<_> = r.rows.iter().chain(column).map(|(t, _)| p.base(t)).collect();
    let more: Vec<_> = r.filters.iter().map(|f| p.base(&f.0)).collect();
    let mut db = reach.with_lists(p, db)?;
    let (lists, limits) = filtered(p, &r.filters, day, &mut db)?;
    // A period is another one on each day of a course.
    let within = |day| limits.iter().try_fold(lists.clone(), |all, (t, l)| Ok::<_, String>(format!("{all} AND {}", limit_sql(p, t, l, day).map_err(|e| e.1)?)));
    let db = &db;
    let over = special.iter().flat_map(|s| s.total.over.as_ref().map(|o| &o.0).into_iter().chain(&s.unit)).cloned().collect::<Vec<_>>();
    let read: Vec<_> = needed.iter().chain(&more).copied().chain(over.iter().map(String::as_str)).collect();
    let read = with_needs(p, &read);
    let value = |m: &str| {
        let convert = special.iter().any(|f| f.name == m && converted(f));
        p.measure(&r.view.0, m).filter(|_| convert).and_then(|f| decimals(f.ty))
    };
    let values: Vec<_> = measures.iter().map(|m| (*m, value(m))).collect();
    for f in &mut special {
        if r.converts(p, f).is_some() {
            f.unit = Some(UNIT.into());
        }
    }
    // Nodes and what is left out are other sums than those over the last `Merkmale`.
    let plain = r.sort.is_none() && columns.is_none() && !r.rows.iter().any(|(t, _)| p.arranges(t));
    let prefixes: Vec<usize> = if r.subtotals { (0..=r.rows.len()).collect() } else { vec![r.rows.len()] };
    let on = |day| {
        let from = match &r.convert {
            None => view_sql(p, &r.view.0, &read, day, reach),
            Some(c) => {
                let read: Vec<_> = read.iter().copied().chain(c.needs(p)).collect();
                c.sql(p, &view_sql(p, &r.view.0, &read, day, reach), &read, &values, day)?
            }
        };
        let from = format!("{from} AS sicht WHERE {}", within(day)?);
        let mut result = query(&format!("SELECT {select} FROM {from} GROUP BY {by} ORDER BY {by}"), db)?;
        let totals = Totals::read(&traits, r.rows.len(), plain.then_some(&prefixes), &special, &mut result.rows, &result.schema.fields, &from, db)?;
        Ok((result, totals))
    };
    let (mut result, mut totals) = match &days {
        None => on(day)?,
        Some(days) => several(days, r.rows.len(), on)?,
    };
    let (by, traits) = (needed, r.rows.len() + usize::from(r.column.is_some()));
    // A view of several tables also has rows that say nothing about these Kennzahlen.
    result.rows.retain(|l| l[traits..].iter().any(|v| *v != Value::Null));
    if !r.plans.is_empty() {
        beside(p, r, &by, (&within(day)?, &more), (day, reach), &mut result, &mut totals, db)?;
    }

    let (mut rows, mut all) = (r.rows.len(), traits);
    let fields = &result.schema.fields;
    let mut across: Vec<Value> = Vec::new();
    if let Some(days) = days {
        // Also those without any rows, so that all are equally far apart.
        across.extend(days.into_iter().map(Value::Int64));
    } else if r.column.is_some() {
        let mut order: Vec<Value> = result.rows.iter().map(|l| l[rows].clone()).collect();
        order.sort_by(compare);
        order.dedup();
        across = order;
        if across.len() > MAX_ACROSS {
            return Err(format!("'{}' hat {} Werte, zu viele für Spalten. Nimm es in die Zeilen", fields[rows].name, across.len()));
        }
    } else {
        across.push(Value::Null);
    }
    totals.columns(&fields[all..], |a, b| p.together(&r.view.0, a, b));
    let count = fields.len() - all;
    let mut lines: Vec<Line> = Vec::new();
    for l in &result.rows {
        if lines.last().is_none_or(|(k, _)| k[..] != l[..rows]) {
            lines.push((l[..rows].to_vec(), vec![Value::Null; across.len() * count]));
        }
        let at = if all > rows { across.iter().position(|a| *a == l[rows]).unwrap_or(0) } else { 0 };
        if let Some((_, cells)) = lines.last_mut() {
            cells[at * count..][..count].clone_from_slice(&l[all..]);
        }
    }
    let mut texts: Vec<_> = by.iter().map(|t| texts(p, t, day, db)).collect::<Result<_, _>>()?;
    texts.resize_with(all, HashMap::new);
    // Further inside, a row stands only for some of the names.
    if r.course.is_none() && rows > 0 && lines.iter().any(|l| l.0[0] == Value::Int64(NOT_KNOWN))
        && let Some(beside) = p.view_columns(&r.view.0).traits.iter().find(|t| p.traits.get(*t).and_then(|t| t.names.as_ref()).is_some_and(|n| n.0 == by[0]))
        && !by.contains(&beside.as_str())
    {
        let read: Vec<_> = read.iter().copied().chain([beside.as_str()]).collect();
        let (from, name) = (view_sql(p, &r.view.0, &read, day, reach), ident(beside));
        let names = query(&format!("SELECT {name} FROM {from} AS sicht WHERE {} AND {} = {NOT_KNOWN} AND {name} IS NOT NULL GROUP BY {name} ORDER BY {name}", within(day)?, ident(by[0])), db)?;
        let shown: Vec<String> = names.rows.iter().take(3).map(|n| show(&names.schema.fields[0], &n[0])).collect();
        let more = names.rows.len() - shown.len();
        if let Some(text) = texts[0].get_mut(&NOT_KNOWN.to_string()).filter(|t| *t == "unbekannt" && !shown.is_empty()) {
            let _ = write!(text, ": {}{}", shown.join(", "), if more > 0 { format!(" und {more} weitere") } else { String::new() });
        }
    }
    let mut fields = fields.clone();
    let structure = structure.map(|(at, s, detail)| {
        let detail = detail.then(|| (fields.remove(at + 1), texts.remove(at + 1)));
        if detail.is_some() {
            (rows, all) = (rows - 1, all - 1);
        }
        (at, Rows::read(s, at, detail, &mut lines))
    });
    let columns = match columns {
        None => None,
        Some(s) => {
            (fields[rows], texts[rows]) = (Type::TEXT.field(&fields[rows].name, true), HashMap::new());
            let read = Across::read(s, &mut across, &mut lines, &totals)?;
            // Rows that have something only outside of all these columns.
            lines.retain(|l| l.1.iter().any(|v| *v != Value::Null));
            Some(read)
        }
    };
    let r = given;
    let mut rest_of = None;
    let mut firsts: Vec<(Value, Value)> = Vec::new();
    if let Some(sort) = &r.sort {
        sortable(p, r)?;
        let rest;
        (lines, rest) = sorted(r, sort, &fields[all..], lines, columns.as_ref().map(|c| (c, &across[..])), &totals)?;
        if rest {
            // Its name is no value of the `Merkmal`, so all of them are texts from here on.
            let count = lines.len() - 1;
            for (k, _) in &mut lines[..count] {
                let shown = Value::Utf8(show_with(&fields[0], &k[0], &texts[0]));
                let value = std::mem::replace(&mut k[0], shown);
                if firsts.last().is_none_or(|f| f.0 != value) {
                    firsts.push((value, k[0].clone()));
                }
            }
            fields[0] = Type::TEXT.field(&fields[0].name, true);
            texts[0] = HashMap::new();
            rest_of = lines.last().map(|l| l.0[0].clone());
        }
    }
    let hierarchy = r.rows.iter().position(|(t, _)| p.hierarchies.contains_key(t));
    let tree = match hierarchy {
        Some(at) => Some((at, Shape::Tree(Tree::read(p, &r.rows[at].0, day, db)?, &fields[at], &texts[at]))),
        None => None,
    };
    let of = structure.as_ref().map(|(at, s)| (*at, s.of));
    let tree = tree.or(structure.map(|(at, s)| (at, Shape::Structure(s))));
    let mut out = Arranged { rows, totals: &totals, subtotals: r.subtotals, tree, lines: Vec::new(), places: Vec::new(), starts: Vec::new(), blocks: 0, origins: Vec::new() };
    out.add(lines, 0, Place::default())?;
    let Arranged { mut lines, places, starts, origins, .. } = out;
    if let Some(rest) = &rest_of && rows > 1 {
        // One line is enough for what is left out.
        if r.subtotals {
            lines.retain(|(k, _)| k.len() < 2 || k[0] != *rest);
        } else if let Some((k, _)) = lines.last_mut() {
            k.truncate(1);
        }
    }
    let hierarchy = hierarchy.or(of.map(|o| o.0));
    if let Some(at) = hierarchy {
        fields[at] = Type::TEXT.field(&r.rows[at].0, true);
        texts[at] = HashMap::new();
    }
    let mut measures = fields[all..].to_vec();
    let mut units = totals.finish(&mut lines, r.column.as_ref().map(|_| &across[..]), &mut measures)?;
    let filled = of.map(|(at, s)| Filled::new(s, at, places.iter().filter_map(|p| p.spot).collect(), &lines));
    if let Some(c) = &columns {
        c.turn(&mut lines)?;
    }
    if let Some(f) = &filled {
        f.turn(&mut lines)?;
        f.compute(0, &mut lines, &measures, &mut units)?;
    }
    let mut looks = Vec::new();
    if filled.is_some() || columns.is_some() {
        looks.extend((0..lines.len()).map(|n| {
            let own = filled.as_ref().and_then(|f| f.look(n));
            columns.as_ref().map_or_else(|| vec![own.clone(); across.len()], |c| c.looks(own.clone()))
        }));
    }
    if let Some(c) = &columns {
        c.compute(&mut lines, &measures, &mut units, &looks)?;
    }
    let mut layout = formula::Layout { across: r.column.is_some(), rows, starts: &starts, lines: &mut lines, fields: &mut measures, filled: filled.as_ref(), looks: &looks, units: &units, formulas: Vec::new(), exact: None };
    for c in &r.computed {
        layout.add(c)?;
        if let (How::Running(_), Some(f)) = (&c.how, &filled) {
            // A ratio up to here is that of the sums up to here.
            f.compute(layout.fields.len() - 1, layout.lines, layout.fields, &mut Vec::new())?;
        }
    }
    hidden.iter().for_each(|m| layout.remove(m));
    let formulas = layout.formulas;
    let decimals = measures.iter().map(|f| {
        // Behind the name may stand which plan it is.
        let own = f.name.split(' ').next().unwrap_or(&f.name);
        p.view_measures(&r.view.0).into_iter().filter(|m| m.name == own && !formulas.contains(&f.name)).find_map(|m| m.places)
    }).collect();
    let rest = rest_of.as_ref().and_then(|rest| lines.iter().rposition(|(k, _)| k.len() == rows && k[0] == *rest));
    let lights = measures.iter().map(|f| r.lights.iter().find(|l| l.0 == f.name).map(|l| l.1.clone())).collect();
    Ok(Pivot {
        lights,
        usual_unit: r.convert.is_some() && !r.other_unit,
        from: places.iter().map(|p| p.origin).collect(),
        origins,
        firsts,
        rest_of,
        rest,
        exact: r.computed.iter().filter(|c| c.exact).map(|c| c.name.clone()).collect(),
        texts,
        rows: fields[..rows].to_vec(),
        column: r.column.as_ref().map(|_| fields[rows].clone()),
        across,
        measures,
        lines,
        hierarchy,
        places: hierarchy.map_or(Vec::new(), |_| places.iter().map(|p| (p.level, p.node)).collect()),
        looks,
        formulas,
        decimals,
        structure: of.is_some(),
        units: units.into_iter().map(|(of, all)| {
            // Behind the name may stand which plan it is.
            let ty = p.figure(&r.view.0, of.split(' ').next().unwrap_or(&of)).and_then(|f| p.traits.get(&f.unit?)).map_or(Type::TEXT, |t| t.ty);
            (of, all, ty.field("einheit", true))
        }).collect(),
    })
}

/// SQL, and the filters that are not in it with their `Merkmal`.
type Filtered<'a> = (String, Vec<(&'a String, &'a Limit)>);

/// Conditions for the filters of a report: SQL for those by nodes of a hierarchy, whose values become tables in `db`, and
/// all others.
pub fn filtered<'a>(p: &Project, filters: &'a [(String, usize, Limit)], day: i64, db: &mut Database) -> Result<Filtered<'a>, String> {
    let mut lists = String::from("1 = 1");
    let mut limits = Vec::new();
    for (i, (t, _, limit)) in filters.iter().enumerate() {
        if p.hierarchies.contains_key(t) {
            let (Limit::Values(names) | Limit::Except(names)) = limit else { return Err(format!("nach '{t}' filtert man mit Knoten")) };
            let names: Vec<_> = names.iter().map(|n| n.0.clone()).collect();
            let values = Tree::read(p, t, day, db)?.values_of(&names);
            let ty = p.traits.get(p.base(t)).map_or(Type::TEXT, |t| t.ty);
            db.insert(format!("jssdb_filter_{i}"), list_table(&values, ty)?);
            let column = ident(p.base(t));
            lists.push_str(&if matches!(limit, Limit::Except(_)) {
                // Also true without a value, unlike NOT IN.
                format!(" AND NOT EXISTS (SELECT {LISTED} FROM jssdb_filter_{i} WHERE {LISTED} = {column})")
            } else {
                format!(" AND {column} IN (SELECT {LISTED} FROM jssdb_filter_{i})")
            });
            continue;
        }
        limits.push((t, limit));
    }
    Ok((lists, limits))
}

/// The rows of a query for each of the days, with the day behind the first `rows` columns.
fn several(days: &[i64], rows: usize, on: impl Fn(i64) -> Result<(QueryResult, Totals), String> + Sync) -> Result<(QueryResult, Totals), String> {
    let mut out: Option<(QueryResult, Totals)> = None;
    // Most of such a query runs on one core, so several of them side by side take little longer than one.
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
    let next = AtomicUsize::new(0);
    let work = || std::iter::from_fn(|| days.get(next.fetch_add(1, Ordering::Relaxed)).map(|day| (*day, on(*day)))).collect::<Vec<_>>();
    let mut found: Vec<_> = std::thread::scope(|s| {
        let others: Vec<_> = (1..cores.min(days.len())).map(|_| s.spawn(work)).collect();
        let own = work();
        own.into_iter().chain(others.into_iter().flat_map(|t| t.join().unwrap_or_else(|e| std::panic::resume_unwind(e)))).collect()
    });
    found.sort_by_key(|f| f.0);
    for (day, one) in found {
        let (mut found, totals) = one?;
        let (all, known) = out.get_or_insert_with(|| {
            let mut schema = found.schema.clone();
            schema.fields.insert(rows, Type::DATE.field(Course::DAY, false));
            (QueryResult { schema, rows: Vec::new(), ordered: true }, Totals::default())
        });
        known.append(totals, day, &mut found.rows);
        found.rows.iter_mut().for_each(|l| l.insert(rows, Value::Int64(day)));
        all.rows.append(&mut found.rows);
    }
    let (mut out, totals) = out.ok_or("ein Verlauf braucht Tage")?;
    out.rows.sort_by(|a, b| (0..=rows).map(|i| compare(&a[i], &b[i])).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal));
    Ok((out, totals))
}

/// Put what is planned behind the `Kennzahl` that it is for. Lines that only a plan has are added.
#[allow(clippy::too_many_arguments)]
fn beside(p: &Project, r: &Report, needed: &[&str], within: (&str, &[&str]), on: (i64, &Reach), to: &mut QueryResult, totals: &mut Totals, db: &Database) -> Result<(), String> {
    let all = needed.len();
    let actual: BTreeMap<Key, Vec<Value>> = to.rows.drain(..).map(|mut l| {
        let sums = l.split_off(all);
        (Key(l), sums)
    }).collect();
    let mut plans = Vec::new();
    for (name, _, versions) in &r.plans {
        for (v, _) in versions {
            let of = &p.plannings[name].measure.0;
            let figure = p.figure(&r.view.0, of);
            let convert = figure.as_ref().and_then(|f| r.converts(p, f)).map(Convert::planned);
            let sums = match figure.and_then(|f| f.unit) {
                Some(unit) => planned_with_unit(p, name, v, (needed, if convert.is_some() { UNIT } else { &unit }, convert.as_ref()), within, on, db)?,
                None => planned_by(p, name, v, needed, within, on, db)?.into_iter().map(|(k, v)| (k, (v, Unit::Nothing))).collect(),
            };
            plans.push((of, v, sums));
        }
    }
    let mut keys: BTreeSet<&Key> = actual.keys().collect();
    plans.iter().for_each(|(_, _, sums)| keys.extend(sums.keys()));
    let of = |f: &Field| plans.iter().filter(|(of, _, _)| **of == f.name).collect::<Vec<_>>();
    let measures = to.schema.fields.split_off(all);
    for f in &measures {
        let named = |name| Field { name, ..f.clone() };
        to.schema.fields.push(f.clone());
        for (_, v, _) in of(f) {
            to.schema.fields.push(named(format!("{} {v}", f.name)));
            if r.deviation {
                to.schema.fields.push(named(format!("{}{DEVIATION}{v}", f.name)));
            }
        }
    }
    let whole = |v: &Value| if let Value::Int64(v) = v { *v } else { 0 };
    // With units, the cells become numbers of lines, as those of `ist` are.
    let mut with_units: BTreeMap<String, BTreeMap<usize, (Vec<Value>, Unit)>> = BTreeMap::new();
    let count = keys.len();
    for (n, key) in keys.into_iter().enumerate() {
        let mut line = key.0.clone();
        for (i, f) in measures.iter().enumerate() {
            let is = actual.get(key).map_or(Value::Null, |l| l[i].clone());
            line.push(is.clone());
            let has_unit = p.figure(&r.view.0, &f.name).is_some_and(|f| f.unit.is_some());
            for (_, version, sums) in of(f) {
                let plan = sums.get(key).map_or(Value::Null, |v| Value::Int64(v.0));
                if has_unit {
                    let mut cell = |name: String, all: Vec<Value>, unit: Unit| {
                        let all: Vec<_> = all.into_iter().filter(|v| *v != Value::Null).collect();
                        line.push(if all.is_empty() { Value::Null } else { Value::Int64(n as i64) });
                        with_units.entry(name).or_default().insert(n, (all, unit));
                    };
                    let unit = sums.get(key).map_or(Unit::Nothing, |s| s.1.clone());
                    cell(format!("{} {version}", f.name), vec![plan.clone()], unit.clone());
                    if r.deviation {
                        let (is, of) = totals.one(&f.name, key, r.rows.len(), &is);
                        let less = if let Value::Int64(v) = plan { Value::Int64(v.checked_neg().ok_or("eine Abweichung wird zu groß")?) } else { Value::Null };
                        cell(format!("{}{DEVIATION}{version}", f.name), vec![is, less], of.with(unit));
                    }
                    continue;
                }
                line.push(plan.clone());
                // What is missing counts as 0, so that deviations add up like everything else.
                if r.deviation {
                    let nothing = is == Value::Null && plan == Value::Null;
                    let difference = whole(&is).checked_sub(whole(&plan)).ok_or("eine Abweichung wird zu groß")?;
                    line.push(if nothing { Value::Null } else { Value::Int64(difference) });
                }
            }
        }
        to.rows.push(line);
    }
    for (name, values) in with_units {
        totals.beside(name, count, values);
    }
    Ok(())
}

/// Lines with sums between them.
struct Arranged<'a> {
    rows: usize,
    totals: &'a Totals,
    /// Behind each group of lines that agree in the outer `Merkmale` their sum, and one at the end.
    subtotals: bool,
    /// A hierarchy in place of a `Merkmal`, with the field and the texts of that.
    tree: Option<(usize, Shape<'a>)>,
    lines: Vec<Line>,
    places: Vec<Place>,
    /// Where lines begin that differ only in the last `Merkmal`. Their keys do not tell, because a
    /// node and a value can have the same name.
    starts: Vec<usize>,
    /// How often the structure stands in the lines so far.
    blocks: usize,
    origins: Vec<Origin>,
}

/// Where a line stands in a hierarchy or structure.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    level: usize,
    node: bool,
    spot: Option<Spot>,
    /// Which of the `origins` it is.
    origin: Option<usize>,
}

/// What stands in the rows in place of a `Merkmal`.
enum Shape<'a> {
    Tree(Tree, &'a Field, &'a HashMap<String, String>),
    Structure(Rows<'a>),
}

impl Shape<'_> {
    /// The lines for some values: what they are called, where they stand, the values that belong to
    /// them, and where they come from.
    fn steps(&self, present: &[Value], block: usize) -> Vec<(String, Place, Vec<Value>, Origin)> {
        match self {
            Shape::Tree(tree, field, texts) => tree.steps(present).into_iter().map(|s| {
                let node = s.node.is_some();
                let name = s.node.map_or_else(|| show_with(field, &s.values[0], texts), |n| n.1);
                (name, Place { level: s.level, node, ..Place::default() }, s.values.clone(), Origin::Values(s.values))
            }).collect(),
            Shape::Structure(rows) => rows.steps(present, block).into_iter().map(|s| {
                let origin = rows.origin(&s);
                (s.label, Place { level: s.level, node: s.strong, spot: Some(s.spot), origin: None }, s.values, origin)
            }).collect(),
        }
    }
}

impl Arranged<'_> {
    /// Lines in order that agree in the first `depth` `Merkmale`.
    fn add(&mut self, lines: Vec<Line>, depth: usize, place: Place) -> Result<(), String> {
        if depth == self.rows || lines.is_empty() {
            self.places.extend(lines.iter().map(|_| place));
            self.lines.extend(lines);
            return Ok(());
        }
        if depth + 1 == self.rows {
            self.starts.push(self.lines.len());
        }
        // Lines of a structure can count twice or be computed, so a sum over all of them means nothing.
        let within = matches!(&self.tree, Some((at, Shape::Structure(_))) if depth <= *at);
        let total = if self.subtotals && !within { Some((lines[0].0[..depth].to_vec(), self.totals.sum(lines.iter().map(|l| &l.1[..]))?)) } else { None };
        let mut groups: Vec<Vec<Line>> = Vec::new();
        for l in lines {
            match groups.last_mut() {
                Some(g) if g[0].0[depth] == l.0[depth] => g.push(l),
                _ => groups.push(vec![l]),
            }
        }
        match self.tree.as_ref().filter(|t| t.0 == depth) {
            None => groups.into_iter().try_for_each(|g| self.add(g, depth + 1, place))?,
            Some((_, shape)) => {
                let present: Vec<Value> = groups.iter().map(|g| g[0].0[depth].clone()).collect();
                let mut open = Vec::new();
                self.blocks += 1;
                for (name, place, values, origin) in shape.steps(&present, self.blocks) {
                    let (place, computed) = (Place { origin: Some(self.origins.len()), ..place }, origin == Origin::Formula);
                    self.origins.push(origin);
                    // Lines that agree in everything else become one.
                    let mut below: BTreeMap<Key, Vec<&Vec<Value>>> = BTreeMap::new();
                    for v in &values {
                        let group = present.iter().position(|p| p == v).map(|i| &groups[i]);
                        for (key, cells) in group.into_iter().flatten() {
                            let mut key = key.clone();
                            key[depth] = Value::Utf8(name.clone());
                            below.entry(Key(key)).or_default().push(cells);
                        }
                    }
                    let (first, cells) = &groups[0][0];
                    let mut lines = below.into_iter().map(|(k, all)| {
                        let sums = if computed { vec![Value::Null; cells.len()] } else { self.totals.sum(all.into_iter().map(|c| &c[..]))? };
                        Ok((k.0, sums))
                    }).collect::<Result<Vec<_>, String>>()?;
                    if lines.is_empty() && depth + 1 == self.rows {
                        // A statement always has all its lines.
                        let mut key = first.clone();
                        key[depth] = Value::Utf8(name);
                        lines.push((key, vec![Value::Null; cells.len()]));
                    }
                    open.push((lines, place));
                }
                open.into_iter().try_for_each(|(lines, place)| self.add(lines, depth + 1, place))?;
            }
        }
        if let Some(total) = total {
            self.places.push(place);
            self.lines.push(total);
        }
        Ok(())
    }
}

/// NULL counts as nothing. `None` on overflow.
pub fn add(a: &Value, b: &Value) -> Option<Value> {
    Some(match (a, b) {
        (Value::Null, v) | (v, Value::Null) => v.clone(),
        (Value::Int64(a), Value::Int64(b)) => Value::Int64(a.checked_add(*b)?),
        (Value::Float64(a), Value::Float64(b)) => Value::Float64(a + b),
        _ => return None,
    })
}

/// A value of a `Merkmal` for people, with its text if it has one.
pub fn show_with(f: &Field, v: &Value, texts: &HashMap<String, String>) -> String {
    if *v == Value::Null {
        return "(leer)".into();
    }
    match texts.get(&f.show(v)) {
        Some(t) => format!("{} {t}", show(f, v)),
        None => show(f, v),
    }
}

/// NULL last. A column holds values of one type.
pub fn compare(a: &Value, b: &Value) -> std::cmp::Ordering {
    match (a, b) {
        (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
        (Value::Utf8(a), Value::Utf8(b)) => a.cmp(b),
        (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
        (Value::Float64(a), Value::Float64(b)) => a.total_cmp(b),
        (a, b) => (*a == Value::Null).cmp(&(*b == Value::Null)),
    }
}

/// A value as a German reader expects it.
pub fn show(f: &Field, v: &Value) -> String {
    let text = f.show(v);
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "ja" } else { "nein" }.into(),
        Value::Int64(_) if matches!(f.meaning, jssdb_types::Meaning::Decimal(_)) => german(&text),
        Value::Utf8(_) if matches!(f.meaning, jssdb_types::Meaning::Long(_)) => german(&text),
        Value::Float64(_) => text.replace('.', ","),
        _ => text,
    }
}

/// A `Kennzahl`, with separators of thousands and all its digits.
pub fn show_measure(f: &Field, v: &Value) -> String {
    match v {
        Value::Int64(_) => german(&f.show(v)),
        _ => show(f, v),
    }
}

/// How many decimal places people see of a floating point number: two, or three digits that say something
/// if it is smaller than 1. `None` for one that only an exponent shows well.
fn digits_seen(v: f64, wanted: Option<u8>) -> Option<usize> {
    let size = v.abs();
    match wanted {
        _ if !v.is_finite() || size >= 1e15 => None,
        Some(n) => Some(n.into()),
        None if size == 0.0 || size >= 1.0 => Some(2),
        None if size < 1e-6 => None,
        None => Some((2.0 - size.log10().floor()) as usize),
    }
}

/// A number with the decimal places that people see. A decimal gets no more than it has.
fn show_rounded(f: &Field, v: &Value, wanted: Option<u8>) -> String {
    let shown = match (v, f.meaning, wanted) {
        (Value::Float64(v), ..) if let Some(n) = digits_seen(*v, wanted) => format!("{v:.n$}"),
        (Value::Int64(v), Meaning::Decimal(has), Some(n)) if n < has => {
            let step = 10i128.pow(u32::from(has - n));
            let v = i128::from(*v);
            let rounded = (v.abs() + step / 2) / step * v.signum();
            jssdb_types::decimal::format(rounded as i64, n)
        }
        _ => return show_measure(f, v),
    };
    // Nobody reads -0,00 as anything but a mistake.
    let nothing = !shown.contains(|c: char| c.is_ascii_digit() && c != '0');
    german(if nothing { shown.trim_start_matches('-') } else { &shown })
}

/// A number with a point as Germans write it.
pub fn german(number: &str) -> String {
    let (sign, digits) = number.strip_prefix('-').map_or(("", number), |d| ("-", d));
    let (whole, part) = digits.split_once('.').map_or((digits, String::new()), |(w, p)| (w, format!(",{p}")));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push('.');
        }
        out.push(c);
    }
    format!("{sign}{out}{part}")
}

impl Pivot {
    /// Rows as they are, without sums and columns.
    pub fn of_rows(rows: Vec<Field>, measures: Vec<Field>, lines: Vec<Line>, texts: Vec<HashMap<String, String>>, units: Vec<(String, Vec<Vec<Unit>>, Field)>) -> Pivot {
        let count = measures.len();
        Pivot {
            rows, column: None, across: vec![Value::Null], measures, lines, texts, hierarchy: None, places: Vec::new(), units, looks: Vec::new(), formulas: Vec::new(),
            decimals: vec![None; count], exact: Vec::new(), rest: None, structure: false, lights: vec![None; count], usual_unit: false, origins: Vec::new(),
            from: Vec::new(), firsts: Vec::new(), rest_of: None,
        }
    }

    /// What stands behind a line of a hierarchy or structure.
    pub fn origin(&self, line: usize) -> Option<&Origin> {
        self.from.get(line).copied().flatten().map(|at| &self.origins[at])
    }

    /// The values that have a line of their own beside `rest`, each with what that line says.
    pub fn firsts(&self) -> &[(Value, Value)] {
        &self.firsts
    }

    /// The first key of the line with everything that has none of its own.
    pub fn rest_key(&self) -> Option<&Value> {
        self.rest_of.as_ref()
    }

    /// The headings of all columns, with other names for the `Merkmale` of the rows and the `Kennzahlen`.
    pub fn headings(&self, name: impl Fn(&Field) -> String) -> Vec<String> {
        let mut head: Vec<String> = self.rows.iter().map(&name).collect();
        for a in &self.across {
            for m in &self.measures {
                head.push(match &self.column {
                    None => name(m),
                    Some(_) if self.measures.len() == 1 => self.over(a),
                    Some(_) => format!("{} {}", self.over(a), name(m)),
                });
            }
        }
        head
    }

    /// The text that belongs to a value of a `Merkmal` of the rows.
    pub fn text_of(&self, row: usize, v: &Value) -> Option<&str> {
        self.texts[row].get(&self.rows[row].show(v)).map(String::as_str)
    }

    /// One text for each `Merkmal` of the rows. A sum says so in the first one that it lacks.
    pub fn head(&self, keys: &[Value]) -> Vec<String> {
        let cell = |(i, f): (usize, &Field)| match keys.get(i) {
            Some(v) => show_with(f, v, &self.texts[i]),
            None if i == keys.len() => "Summe".into(),
            None => String::new(),
        };
        self.rows.iter().enumerate().map(cell).collect()
    }

    /// The heading for a value of `across`.
    pub fn over(&self, v: &Value) -> String {
        self.column.as_ref().map_or(String::new(), |c| show_with(c, v, &self.texts[self.rows.len()]))
    }

    /// The unit of a cell, if units differ within the report. `Err` is what stands
    /// there instead of a sum of several ones.
    pub fn unit(&self, line: usize, cell: usize) -> Result<Option<String>, &'static str> {
        let count = self.measures.len();
        let look = self.looks.get(line).and_then(|l| l[cell / count].as_ref()?.unit.as_ref()).filter(|_| !self.formulas.contains(&self.measures[cell % count].name));
        let Some((_, all, field)) = self.units.iter().find(|u| u.0 == self.measures[cell % count].name) else {
            return Ok(look.filter(|_| self.lines[line].1[cell] != Value::Null).cloned());
        };
        match &all[line][cell / count] {
            Unit::One(Value::Null) => Ok(Some(Unit::UNKNOWN.into())),
            Unit::One(v) => Ok(Some(field.show(v))),
            Unit::Nothing => Ok(look.filter(|_| self.lines[line].1[cell] != Value::Null).cloned()),
            Unit::Several => Err("*"),
        }
    }

    /// The type of a cell, if its line has decimal places of its own.
    pub fn field(&self, line: usize, cell: usize) -> Option<Field> {
        let f = &self.measures[cell % self.measures.len()];
        let places = self.looks.get(line)?[cell / self.measures.len()].as_ref()?.places?;
        (!self.formulas.contains(&f.name)).then(|| Type::decimal(places).field(&f.name, true))
    }

    /// Whether the model says how many decimal places people see of a cell.
    pub fn is_exact(&self, line: usize, cell: usize) -> bool {
        let at = cell % self.measures.len();
        self.field(line, cell).is_some() || self.decimals[at].is_some() || self.exact.contains(&self.measures[at].name)
    }

    /// The decimal places that people see, if they are not those of the type.
    pub fn decimals(&self, line: usize, cell: usize) -> Option<usize> {
        let wanted = self.decimals[cell % self.measures.len()].filter(|_| self.field(line, cell).is_none());
        match self.lines[line].1[cell] {
            Value::Float64(v) => digits_seen(v, wanted),
            _ => wanted.map(usize::from),
        }
    }

    /// The number of a cell as people see it, so that a light never contradicts what stands beside it.
    fn seen(&self, line: usize, cell: usize) -> Option<f64> {
        let (at, own) = (cell % self.measures.len(), self.field(line, cell));
        let wanted = if own.is_some() { None } else { self.decimals[at] };
        show_rounded(own.as_ref().unwrap_or(&self.measures[at]), &self.lines[line].1[cell], wanted).replace('.', "").replace(',', ".").parse().ok()
    }

    /// Whether a cell is good or bad, if the model names limits for it.
    pub fn light(&self, line: usize, cell: usize) -> Option<Colour> {
        let count = self.measures.len();
        let f = &self.measures[cell % count];
        let formula = self.formulas.contains(&f.name);
        let look = self.looks.get(line).and_then(|l| l[cell / count].as_ref());
        let light = match &self.lights[cell % count] {
            // Amounts of different lines have no limits in common. Each can have its own.
            _ if !formula && !self.looks.is_empty() => look?.light.as_deref().filter(|_| !f.name.contains(' '))?,
            own => {
                let light = own.as_ref()?;
                // What is much for a shop is little for all of them together, but a ratio stays one.
                let sum = self.lines[line].0.len() < self.rows.len() || self.places.get(line).is_some_and(|p| p.1) || self.rest == Some(line);
                if sum && !light.sums.unwrap_or(formula) {
                    return None;
                }
                light
            }
        };
        if !self.usual_unit && self.units.iter().any(|u| u.0 == f.name) && look.is_none_or(|l| l.unit.is_none()) {
            return None;
        }
        self.unit(line, cell).ok()?;
        self.seen(line, cell).map(|v| light.of(v))
    }

    /// Whether any cell has a light.
    pub fn has_lights(&self) -> bool {
        self.lights.iter().any(Option::is_some) || self.looks.iter().flatten().flatten().any(|l| l.light.is_some())
    }

    /// A cell as people read it: with its unit, or `*` instead of a sum of different units.
    pub fn cell(&self, line: usize, cell: usize) -> String {
        let at = cell % self.measures.len();
        let own = self.field(line, cell);
        // A line with decimal places of its own keeps them.
        let wanted = if own.is_some() { None } else { self.decimals[at] };
        let shown = show_rounded(own.as_ref().unwrap_or(&self.measures[at]), &self.lines[line].1[cell], wanted);
        match self.unit(line, cell) {
            Ok(None) => shown,
            Ok(Some(unit)) => format!("{shown} {unit}"),
            Err(instead) => instead.into(),
        }
    }

    /// As a table of characters.
    pub fn to_text(&self) -> String {
        let mut table = vec![self.headings(|f| f.name.clone())];
        for (i, (keys, cells)) in self.lines.iter().enumerate() {
            let mut head = self.head(keys);
            if let (Some(at), Some((level, _))) = (self.hierarchy.filter(|at| *at < keys.len()), self.places.get(i)) {
                head[at].insert_str(0, &"  ".repeat(*level));
            }
            table.push(head.into_iter().chain((0..cells.len()).map(|c| {
                let light = self.light(i, c).map_or(String::new(), |l| format!(" ({})", l.label()));
                self.cell(i, c) + &light
            })).collect());
        }
        let width = |i: usize| table.iter().map(|l: &Vec<String>| l[i].chars().count()).max().unwrap_or(0);
        let widths: Vec<_> = (0..table[0].len()).map(width).collect();
        let mut out = String::new();
        for l in &table {
            let cell = |(i, (c, w)): (usize, (&String, &usize))| if i < self.rows.len() { format!("{c:<w$}") } else { format!("{c:>w$}") };
            let line: Vec<_> = l.iter().zip(&widths).enumerate().map(cell).collect();
            out.push_str(line.join("  ").trim_end());
            out.push('\n');
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_are_german() {
        for (n, want) in [("0", "0"), ("-123", "-123"), ("1234", "1.234"), ("-1234567.50", "-1.234.567,50")] {
            assert_eq!(super::german(n), want);
        }
    }
}
