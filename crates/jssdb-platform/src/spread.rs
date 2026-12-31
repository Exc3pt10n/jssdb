//! What a sum goes by when it is spread over a time whose values are not all there.
//!
//! If only January has values, a sum for the year must not end up there. So `ist` and the plan
//! count only if they have something for every month to fill. Otherwise the year before says how
//! much belongs where, or nothing does, and whoever enters the sum is asked first.

use crate::model::{Planning, Project};
use crate::period::year_before;
use crate::planning::Key;
use jssdb_types::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Basis {
    Plan,
    Actual,
    /// `ist` of the year before.
    YearBefore,
    /// The plan of the year before.
    PlanBefore,
    Equal,
}

impl Basis {
    pub const ALL: [Basis; 5] = [Basis::Plan, Basis::Actual, Basis::YearBefore, Basis::PlanBefore, Basis::Equal];

    /// Its name in a request.
    pub fn name(self) -> &'static str {
        match self {
            Basis::Plan => "plan",
            Basis::Actual => "ist",
            Basis::YearBefore => "vorjahr",
            Basis::PlanBefore => "vorjahr_plan",
            Basis::Equal => "gleich",
        }
    }

    /// Goes on behind "Verteilt".
    pub fn how(self) -> &'static str {
        match self {
            Basis::Plan => "wie der bisherige Plan",
            Basis::Actual => "wie das Ist",
            Basis::YearBefore => "wie das Ist im Vorjahr",
            Basis::PlanBefore => "wie der Plan im Vorjahr",
            Basis::Equal => "gleichmäßig",
        }
    }
}

/// What must be decided before a sum can be spread.
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    /// Why it is asked.
    pub why: String,
    /// What there is to go by, and which of them is proposed.
    pub offered: Vec<Basis>,
    pub proposed: Basis,
}

/// The cells of the months to fill, each with what the first four of `Basis::ALL` have there.
pub(crate) struct Grid {
    pub cells: BTreeMap<Key, [i64; 4]>,
    /// Which of them say something about every month.
    whole: [bool; 4],
    /// What the plan and `ist` lack.
    lacks: [Option<String>; 2],
}

fn listed(all: &[String]) -> String {
    match all {
        [first, second, third, _, rest @ ..] => format!("{first}, {second}, {third} und {} weitere", rest.len() + 1),
        _ => all.join(", "),
    }
}

impl Grid {
    /// `sums` are those of the plan and of `ist` that the user may see, also of columns that the form
    /// leaves out. `within` tells whether the sum goes over a row, and `open` whether a cell can be
    /// changed. `None` if `columns` are no months, quarters or years.
    pub fn new(p: &Project, plan: &Planning, columns: &[Value], sums: [&BTreeMap<&Key, i64>; 2], within: impl Fn(&[Value]) -> bool, open: impl Fn(&[Value]) -> bool) -> Option<Grid> {
        let name = &plan.traits.last()?.0;
        // Planning for two years goes by the one before both.
        let before = |v: &Value| {
            let mut v = year_before(p, name, v)?;
            while columns.contains(&v) {
                v = year_before(p, name, &v)?;
            }
            Some(v)
        };
        let past: Vec<Value> = columns.iter().map(before).collect::<Option<_>>()?;
        let at = |row: &[Value], column: &Value| Key(row.iter().chain([column]).cloned().collect());
        // Rows with nothing but zeros are left over from entries that were taken back.
        let used = |key: &Key| sums.iter().any(|s| s.get(key).is_some_and(|v| *v != 0));
        let keys = || sums.iter().flat_map(|s| s.keys()).filter(|k| used(k));
        let shown = |k: &Key| k.0.last().is_some_and(|c| plan.shows(std::slice::from_ref(c)) || past.contains(c));
        let rows: BTreeSet<Key> = keys().filter(|k| shown(k)).filter_map(|k| k.0.split_last()).map(|(_, r)| Key(r.to_vec())).collect();
        let mut cells = BTreeMap::new();
        for row in &rows {
            for (column, past) in columns.iter().zip(&past) {
                let (key, past) = (at(&row.0, column), at(&row.0, past));
                if within(&key.0) && open(&key.0) {
                    let of = |i: usize, key: &Key| sums[i].get(key).copied().unwrap_or(0);
                    let found = [of(0, &key), of(1, &key), of(1, &past), of(0, &past)];
                    cells.insert(key, found);
                }
            }
        }
        // The columns, and the rows, where one of the four has a value.
        let columns_of = |i: usize| cells.iter().filter(|c| c.1[i] != 0).filter_map(|(k, _)| k.0.last()).cloned().map(|v| Key(vec![v])).collect::<BTreeSet<_>>();
        let row = |k: &Key| Key(k.0[..k.0.len() - 1].to_vec());
        let rows_of = |i: usize| cells.iter().filter(|c| c.1[i] != 0).map(|(k, _)| row(k)).collect::<BTreeSet<_>>();
        let has: Vec<_> = (0..4).map(columns_of).collect();
        let any_before = !has[2].is_empty() || !has[3].is_empty();
        let everywhere = |i: usize, c: &Value| sums[i].iter().any(|(k, v)| *v != 0 && k.0.last() == Some(c));
        let lacks = |i: usize| {
            // A month without values lacks nothing if it had none in the year before either, although others had.
            let usual = |c: &Key, past: &Value| any_before && !has[2].contains(c) && !has[3].contains(c) && (everywhere(0, past) || everywhere(1, past));
            let months: Vec<String> = columns.iter().map(|c| Key(vec![c.clone()])).zip(&past)
                .filter(|(c, past)| !has[i].contains(c) && !usual(c, past)).map(|(c, _)| c.0[0].to_string()).collect();
            if !months.is_empty() {
                return Some(format!("{} {}", if months.len() == 1 { "fehlt" } else { "fehlen" }, listed(&months)));
            }
            // A row that somebody has set to 0 is meant to be empty.
            let known: BTreeSet<Key> = sums[i].keys().filter(|k| cells.contains_key(k)).map(|k| row(k)).collect();
            let rows: Vec<String> = rows_of(2).difference(&known).map(|r| r.0.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")).collect();
            (!rows.is_empty()).then(|| format!("{} {}, mit Werten im Vorjahr", if rows.len() == 1 { "fehlt" } else { "fehlen" }, listed(&rows)))
        };
        // In the year before it is enough that others had values in that month: then it was loaded or planned.
        let covers = |mine: usize, i: usize| !has[mine].is_empty() && past.iter().all(|c| everywhere(i, c));
        let lacks = [lacks(0), lacks(1)];
        let whole = [lacks[0].is_none(), lacks[1].is_none(), covers(2, 1), covers(3, 0)];
        Some(Grid { cells, whole, lacks })
    }

    pub fn weights(&self, basis: Basis) -> Vec<i64> {
        match Basis::ALL.iter().position(|b| *b == basis) {
            Some(i @ 0..4) => self.cells.values().map(|c| c[i]).collect(),
            _ => vec![1; self.cells.len()],
        }
    }

    /// What to go by without asking. `Ok(None)` leaves it to what the other rows and columns say.
    /// `says` tells whether a sum can be split in these proportions.
    pub fn choose(&self, says: impl Fn(&[i64]) -> bool) -> Result<Option<Basis>, Question> {
        let offered: Vec<Basis> = Basis::ALL.into_iter().filter(|b| says(&self.weights(*b))).collect();
        let whole = |b: &&Basis| Basis::ALL.iter().position(|a| a == *b).is_some_and(|i| self.whole.get(i) == Some(&true));
        let proposed = offered.iter().find(whole).copied();
        // What would have been taken if nobody looked for gaps.
        let gap = match offered.first() {
            Some(Basis::Plan) => ("Der bisherige Plan ist lückenhaft", &self.lacks[0]),
            Some(Basis::Actual) => ("Die Ist-Werte sind lückenhaft", &self.lacks[1]),
            _ => return Ok(proposed),
        };
        match gap {
            (what, Some(lacks)) => Err(Question { why: format!("{what}: Es {lacks}."), proposed: proposed.or(offered.last().copied()).unwrap_or(Basis::Equal), offered }),
            _ => Ok(proposed),
        }
    }
}
