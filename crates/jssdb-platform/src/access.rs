//! What somebody may see and do. Rights come from the roles of the model; whatever no role
//! grants is refused.

use crate::check::{Attributes, master_sql, rows_on, view_sql};
use crate::csv::{self, Format};
use crate::database::{ident, query};
use crate::hierarchy::Tree;
use crate::model::{Grant, Limit, Project, Report, Role, Selection, Type};
use crate::report::{compare, today};
use jssdb_storage::{Database, Table};
use jssdb_types::{DataType, Meaning, Value};

/// The role that may do everything. It exists in every project.
pub const EVERYTHING: &str = "alles";

impl Project {
    /// Fails if one of the roles does not exist.
    pub fn known_roles(&self, roles: &[String]) -> Result<(), String> {
        let Some(r) = roles.iter().find(|r| *r != EVERYTHING && !self.roles.contains_key(*r)) else { return Ok(()) };
        let known: Vec<_> = self.roles.keys().map(String::as_str).chain([EVERYTHING]).collect();
        Err(format!("die Rolle '{r}' gibt es nicht. Vorhanden sind: {}", known.join(", ")))
    }
}

impl Role {
    fn hides(&self, measure: &str) -> bool {
        self.hidden.iter().any(|(h, _)| h == measure)
    }
}

impl Project {
    /// Whether a role hides what a planning is about.
    pub fn hides_plan(&self, r: &Role, planning: &str) -> bool {
        self.plannings.get(planning).is_some_and(|plan| r.hides(&plan.measure.0))
    }

    /// Whether a role alone lets people see something of a planning.
    pub fn role_sees(&self, r: &Role, planning: &str) -> bool {
        (r.plannings.has(planning) || r.views.has(planning)) && !self.hides_plan(r, planning)
    }

    /// Whether a role alone lets people change something in a planning.
    pub fn role_changes(&self, r: &Role, planning: &str) -> bool {
        r.plannings.has(planning) && !self.hides_plan(r, planning)
    }
}

/// The rows somebody may see: those that meet all conditions of at least one role.
#[derive(Clone, Debug, PartialEq)]
pub enum Reach {
    Nothing,
    All,
    /// For each role the `Merkmale` it is limited by, with the values it allows.
    Some(Vec<Limits>),
}

/// The rights of one person.
#[derive(Clone, Debug)]
pub enum Rights<'a> {
    Everything,
    /// Other than those of these roles there are none. Each has the values that it allows.
    Roles(Vec<(&'a Role, Limits)>),
}

/// `Merkmale` with the values that are allowed.
pub type Limits = Vec<(String, Vec<Value>)>;

impl<'a> Rights<'a> {
    /// Of a user with these roles. One that the model does not have grants nothing. Hierarchies and
    /// tables that say who may see what are read as they are today.
    pub fn of(p: &'a Project, roles: &[String], user: &str, db: &Database) -> Rights<'a> {
        if roles.iter().any(|r| r == EVERYTHING) {
            return Rights::Everything;
        }
        Rights::Roles(roles.iter().filter_map(|r| p.roles.get(r)).map(|r| (r, limits(p, r, user, db))).collect())
    }

    /// Whether they may load data and read what went wrong with it.
    pub fn load(&self) -> bool {
        match self {
            Rights::Everything => true,
            Rights::Roles(roles) => roles.iter().any(|r| r.0.load),
        }
    }

    /// Whether they may fetch test data.
    pub fn test_data(&self) -> bool {
        match self {
            Rights::Everything => true,
            Rights::Roles(roles) => roles.iter().any(|r| r.0.test_data && r.0.hidden.is_empty() && r.0.values.is_empty()),
        }
    }

    /// Whether they may send files for this table.
    pub fn upload(&self, table: &str) -> bool {
        match self {
            Rights::Everything => true,
            Rights::Roles(roles) => roles.iter().any(|r| r.0.uploads.has(table)),
        }
    }

    /// Whether they may lock a planning. A lock holds for everybody, so they must see all of it.
    pub fn lock(&self, p: &Project, name: &str) -> bool {
        self.whole(p, name, |r| r.lock)
    }

    /// Whether they may approve a planning. That needs a view of all of it, too.
    pub fn approve(&self, p: &Project, name: &str) -> bool {
        self.whole(p, name, |r| r.approve)
    }

    fn whole(&self, p: &Project, name: &str, right: impl Fn(&Role) -> bool) -> bool {
        let may = match self {
            Rights::Everything => true,
            Rights::Roles(roles) => roles.iter().any(|(r, _)| right(r) && (r.plannings.has(name) || r.views.has(name))),
        };
        may && self.planning(p, name) == Reach::All
    }

    /// What they may see of a report, which is nothing if all its `Kennzahlen` are hidden from them.
    pub fn report(&self, p: &Project, name: &str) -> Reach {
        self.open(p, name).map_or(Reach::Nothing, |o| o.1)
    }

    /// A report with the `Kennzahlen` they may see, and its rows. `None` if nothing is left.
    pub fn open(&self, p: &Project, name: &str) -> Option<(Report, Reach)> {
        let report = p.reports.get(name)?;
        let reach = self.reach(|r| r.reports.has(name));
        if reach == Reach::Nothing {
            return None;
        }
        let hidden = self.hidden(p, report, name);
        Some((report.without(p, &hidden.iter().map(String::as_str).collect::<Vec<_>>())?, reach))
    }

    /// The `Kennzahlen` that are hidden in a report. The rows of all roles are in one sum, so a
    /// role shows one that another role hides only if it shows all the rows of that one, too.
    pub fn hidden(&self, p: &Project, report: &Report, name: &str) -> Vec<String> {
        let Rights::Roles(roles) = self else { return Vec::new() };
        // What a role hides includes what is computed from it, so no other role hides that in vain.
        let roles: Vec<_> = roles.iter().filter(|r| r.0.reports.has(name)).map(|(r, limits)| {
            let names: Vec<&str> = r.hidden.iter().map(|h| h.0.as_str()).collect();
            (r, limits, report.parted(p, &names).1)
        }).collect();
        let shows = |m: &String, of: &Limits| roles.iter().any(|(by, limits, gone)| !gone.contains(m) && (by.values.is_empty() || *limits == of));
        let all = roles.iter().flat_map(|(_, limits, gone)| gone.iter().map(move |m| (*limits, m)));
        all.filter(|(limits, m)| !shows(m, limits)).map(|(_, m)| m.clone()).collect()
    }

    /// What they may see of a planning. One that is turned off is closed to everybody.
    pub fn planning(&self, p: &Project, name: &str) -> Reach {
        if p.plannings.get(name).is_some_and(|plan| plan.off) {
            return Reach::Nothing;
        }
        self.reach(|r| p.role_sees(r, name))
    }

    /// What they may change in a planning. They see at least that.
    pub fn change(&self, p: &Project, name: &str) -> Reach {
        if p.plannings.get(name).is_some_and(|plan| plan.off) {
            return Reach::Nothing;
        }
        self.reach(|r| p.role_changes(r, name))
    }

    fn reach(&self, grants: impl Fn(&Role) -> bool) -> Reach {
        let Rights::Roles(roles) = self else { return Reach::All };
        let mut some = Vec::new();
        for (r, limits) in roles.iter().filter(|r| grants(r.0)) {
            if r.values.is_empty() {
                return Reach::All;
            }
            some.push(limits.clone());
        }
        if some.is_empty() { Reach::Nothing } else { Reach::Some(some) }
    }
}

impl Project {
    /// A `Merkmal` by which a role is limited and which a report lacks, or a plan in it.
    fn open_in_report(&self, r: &Role, report: &Report) -> Option<String> {
        let plans = report.plans.iter().filter_map(|(plan, _, _)| self.plannings.get(plan)).map(|plan| self.plan_traits(plan));
        let all: Vec<_> = plans.chain([self.view_columns(&report.view.0).traits]).collect();
        r.values.iter().map(|(t, _)| self.base(t)).find(|t| all.iter().any(|known| !known.iter().any(|k| k == t))).map(String::from)
    }
}

/// `alle` in a role with `werte` means all that have these `Merkmale`. Otherwise the first report
/// about something else would make the model invalid, or show what nobody can limit.
pub fn limit_roles(p: &mut Project) {
    let mut roles = std::mem::take(&mut p.roles);
    for r in roles.values_mut().filter(|r| !r.values.is_empty()) {
        // What is wrong with their names is said elsewhere.
        if r.values.iter().any(|(t, _)| !p.traits.contains_key(p.base(t))) {
            continue;
        }
        let mut left_out = Vec::new();
        let mut keep = |s: &Selection, what: &'static str, all: Vec<(&String, Option<String>)>| {
            let line = match s {
                Selection::All(line) | Selection::Every(line, _) => *line,
                Selection::These(_) => return s.clone(),
            };
            let (fits, open): (Vec<_>, Vec<_>) = all.into_iter().filter(|(n, _)| s.has(n)).partition(|(_, lacks)| lacks.is_none());
            left_out.extend(open.into_iter().filter_map(|(n, lacks)| Some((what, n.clone(), lacks?, line))));
            Selection::Every(line, fits.into_iter().map(|(n, _)| n.clone()).collect())
        };
        let reports = keep(&r.reports, "berichte", p.reports.iter().map(|(n, report)| (n, p.open_in_report(r, report))).collect());
        let plannings = || p.plannings.iter().map(|(n, plan)| {
            let known = p.plan_traits(plan);
            (n, r.values.iter().map(|(t, _)| p.base(t)).find(|t| !known.iter().any(|k| k == t)).map(String::from))
        }).collect::<Vec<_>>();
        let (change, see) = (keep(&r.plannings, "planungen", plannings()), keep(&r.views, "planungen", plannings()));
        (r.reports, r.plannings, r.views, r.left_out) = (reports, change, see, left_out);
    }
    p.roles = roles;
}

/// The values that a role allows. What cannot be read allows nothing.
fn limits(p: &Project, r: &Role, user: &str, db: &Database) -> Limits {
    let limit = |(name, grant): &(String, Grant)| {
        let of = p.base(name).to_string();
        let names = match grant {
            Grant::These(names) => names.iter().map(|(n, _)| n.clone()).collect(),
            Grant::Table((table, _)) => assigned(p, table, &of, user, db).unwrap_or_default(),
        };
        let mut values = match p.traits.get(&of).map(|t| t.ty) {
            Some(_) if p.hierarchies.contains_key(name) => Tree::read(p, name, today(), db).map_or(Vec::new(), |t| t.values_of(&names)),
            Some(ty) => names.iter().filter_map(|n| value(n, ty)).collect(),
            None => Vec::new(),
        };
        // Long lists are joined, so a value that stands there twice would double its rows.
        values.sort_by(compare);
        values.dedup();
        (of, values)
    };
    r.values.iter().map(limit).collect()
}

/// What stands beside the name of a user in a table today.
pub fn assigned(p: &Project, table: &str, of: &str, user: &str, db: &Database) -> Result<Vec<String>, String> {
    let rows = match p.tables.get(table) {
        // With a day as the rest of the key a row holds until the next one, as in `Stammdaten`.
        Some(t) => match &t.key[..] {
            [(user, _), (since, _)] if user == Grant::USER && p.traits.get(since).is_some_and(|t| t.ty == Type::DATE) => {
                let of = [of.to_string()];
                format!("{} AS wer", master_sql(table, user, (Some(since), t.valid.as_ref()), &of, &of, today()))
            }
            _ => rows_on(table, t, today()),
        },
        None if p.views.contains_key(table) => format!("{} AS wer", view_sql(p, table, &[], today(), &Reach::All)),
        None => return Err("die Tabelle fehlt".into()),
    };
    if user.is_empty() {
        return Ok(Vec::new());
    }
    let r = query(&format!("SELECT {}, {} FROM {rows}", ident(Grant::USER), ident(of)), db)?;
    let same = |v: &Value| matches!(v, Value::Utf8(n) if n.to_lowercase() == user.to_lowercase());
    Ok(r.rows.iter().filter(|l| same(&l[0]) && l[1] != Value::Null).map(|l| r.schema.fields[1].show(&l[1])).collect())
}

/// Lists with more values than this are joined, because the size of a condition is limited.
pub const LONG: usize = 200;

/// The column of such a table, called so that it does not get in the way of a `wert` in the project.
pub const LISTED: &str = "jssdb_wert";

/// A table with the column `LISTED`, for a long list of values.
pub fn list_table(values: &[Value], ty: Type) -> Result<Table, String> {
    let rows: Vec<Vec<Value>> = values.iter().map(|v| vec![v.clone()]).collect();
    Table::from_rows(vec![ty.field(LISTED, false)], &rows).map_err(|e| e.to_string())
}

/// A value as a role writes it.
pub fn value(text: &str, ty: Type) -> Option<Value> {
    csv::value(text, ty, &Format::default()).filter(|v| *v != Value::Null)
}

impl Reach {
    /// All `Merkmale` that the rows are limited by.
    pub fn traits(&self) -> Vec<&str> {
        let Reach::Some(roles) = self else { return Vec::new() };
        let mut names: Vec<_> = roles.iter().flatten().map(|(n, _)| n.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// Lists that are too long for a condition, with the names of the tables in which `condition` and
    /// `joins` expect them, and the `Merkmal` of each.
    fn long(&self) -> Vec<(String, &str, &[Value])> {
        let Reach::Some(roles) = self else { return Vec::new() };
        let all = roles.iter().enumerate().flat_map(|(i, r)| r.iter().enumerate().map(move |(j, l)| (i, j, l)));
        let long = all.filter(|(_, _, l)| l.1.len() > LONG);
        long.map(|(i, j, l)| (format!("jssdb_erlaubt_{i}_{j}"), l.0.as_str(), &l.1[..])).collect()
    }

    /// The database with the tables that long lists need.
    pub fn with_lists(&self, p: &Project, db: &Database) -> Result<Database, String> {
        let mut db = db.clone();
        for (name, of, values) in self.long() {
            db.insert(&name, list_table(values, p.traits.get(of).map_or(Type::TEXT, |t| t.ty))?);
        }
        Ok(db)
    }

    /// What `condition` needs behind a table called `to`.
    pub fn joins(&self, to: &str) -> String {
        self.long().iter().map(|(name, of, _)| format!(" LEFT JOIN {name} ON {name}.{LISTED} = {to}.{}", ident(of))).collect()
    }

    /// An SQL condition. It is never true for a row without a value.
    pub fn condition(&self, p: &Project) -> String {
        let roles = match self {
            Reach::Nothing => return "1 = 0".into(),
            Reach::All => return "1 = 1".into(),
            Reach::Some(roles) => roles,
        };
        let one = |(i, j, (name, values)): (usize, usize, &(String, Vec<Value>))| {
            if values.len() > LONG {
                return format!("jssdb_erlaubt_{i}_{j}.{LISTED} IS NOT NULL");
            }
            let ty = p.traits.get(name).map_or(Type::TEXT, |t| t.ty);
            let equal: Vec<_> = values.iter().map(|v| format!("{} = {}", ident(name), literal(v, ty))).collect();
            if equal.is_empty() { "1 = 0".into() } else { format!("({})", equal.join(" OR ")) }
        };
        let role = |(i, r): (usize, &Limits)| format!("({})", r.iter().enumerate().map(|(j, l)| one((i, j, l))).collect::<Vec<_>>().join(" AND "));
        roles.iter().enumerate().map(role).collect::<Vec<_>>().join(" OR ")
    }
}

/// A value in SQL.
pub fn literal(v: &Value, ty: Type) -> String {
    let text = ty.field("wert", false).show(v);
    match (ty.ty, ty.meaning) {
        (_, Meaning::Date) => format!("DATE '{text}'"),
        (_, Meaning::Timestamp) => format!("TIMESTAMP '{text}'"),
        (_, Meaning::Decimal(s)) => format!("CAST('{text}' AS DECIMAL(18,{s}))"),
        // With a point or an exponent, or it would be an integer.
        (DataType::Float64, _) if let Value::Float64(v) = v => format!("{v:?}"),
        (DataType::Utf8, _) => format!("'{}'", text.replace('\'', "''")),
        _ => text,
    }
}

/// Tells for the `Merkmale` of a planning whether they belong to it, and whether somebody may see
/// and change their value.
pub struct Gate<'a> {
    reach: &'a Reach,
    filters: Vec<(&'a str, Type, &'a Limit)>,
    attributes: Option<Attributes>,
}

impl<'a> Gate<'a> {
    pub fn new(reach: &'a Reach, filters: &'a [(String, usize, Limit)], p: &Project, traits: &[&str], day: i64, db: &Database) -> Result<Gate<'a>, String> {
        let needed = matches!(reach, Reach::Some(_)) || !filters.is_empty();
        let attributes = if needed { Some(Attributes::read(p, traits, day, db)?) } else { None };
        let filters = filters.iter().map(|(t, _, l)| (t.as_str(), p.traits.get(t).map_or(Type::TEXT, |t| t.ty), l)).collect();
        Ok(Gate { reach, filters, attributes })
    }

    /// Whether the planning is about these values, whoever asks.
    pub fn holds(&self, key: &[Value]) -> bool {
        let Some(a) = self.attributes.as_ref().filter(|_| !self.filters.is_empty()) else { return true };
        let known = a.of(key);
        self.filters.iter().all(|(t, ty, l)| l.has(known.get(t), *ty))
    }

    /// `key` has a value for each of the `Merkmale` that the gate was made for.
    pub fn admits(&self, key: &[Value]) -> bool {
        if !self.holds(key) {
            return false;
        }
        let (roles, attributes) = match (self.reach, &self.attributes) {
            (Reach::All, _) => return true,
            (Reach::Some(roles), Some(a)) => (roles, a),
            _ => return false,
        };
        let known = attributes.of(key);
        let meets = |(name, values): &(String, Vec<Value>)| known.get(name.as_str()).is_some_and(|v| values.contains(v));
        roles.iter().any(|r| r.iter().all(meets))
    }
}
