//! What somebody may see and do. Rights come from the roles of the model; whatever no role
//! grants is refused.

use crate::check::Attributes;
use crate::csv::{self, Format};
use crate::database::ident;
use crate::hierarchy::values_below;
use crate::model::{Project, Report, Role, Source, Type};
use jssdb_storage::Database;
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

    /// `werte` without the places where they stand in the file.
    fn limits(&self) -> Vec<(&str, Vec<&str>)> {
        self.values.iter().map(|(t, values)| (t.as_str(), values.iter().map(|v| v.0.as_str()).collect())).collect()
    }
}

impl Project {
    /// Whether a role hides what a planning is about.
    pub fn hides_plan(&self, r: &Role, planning: &str) -> bool {
        self.plannings.get(planning).is_some_and(|plan| r.hides(&plan.measure.0))
    }
}

/// The rows somebody may see: those that meet all conditions of at least one role.
#[derive(Clone, Debug, PartialEq)]
pub enum Reach {
    Nothing,
    All,
    /// For each role the `Merkmale` it is limited by, with the values it allows.
    Some(Vec<Vec<(String, Vec<Value>)>>),
}

/// The rights of one person.
#[derive(Clone, Debug)]
pub enum Rights<'a> {
    Everything,
    /// Other than those of these roles there are none.
    Roles(Vec<&'a Role>),
}

impl<'a> Rights<'a> {
    /// Of somebody with these roles. One that the model does not have grants nothing.
    pub fn of(p: &'a Project, roles: &[String]) -> Rights<'a> {
        if roles.iter().any(|r| r == EVERYTHING) {
            return Rights::Everything;
        }
        Rights::Roles(roles.iter().filter_map(|r| p.roles.get(r)).collect())
    }

    /// Whether they may load data and read what went wrong with it.
    pub fn load(&self) -> bool {
        match self {
            Rights::Everything => true,
            Rights::Roles(roles) => roles.iter().any(|r| r.load),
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
            Rights::Roles(roles) => roles.iter().any(|r| right(r) && (r.plannings.has(name) || r.views.has(name))),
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
        let reach = self.reach(p, |r| r.reports.has(name));
        if reach == Reach::Nothing {
            return None;
        }
        Some((report.without(p, &self.hidden(name))?, reach))
    }

    /// The `Kennzahlen` that are hidden in a report. The rows of all roles are in one sum, so a
    /// role shows one that another role hides only if it shows all the rows of that one, too.
    fn hidden(&self, report: &str) -> Vec<&'a str> {
        let Rights::Roles(roles) = self else { return Vec::new() };
        let roles: Vec<&'a Role> = roles.iter().copied().filter(|r| r.reports.has(report)).collect();
        let shows = |by: &Role, m: &str, of: &Role| !by.hides(m) && (by.values.is_empty() || by.limits() == of.limits());
        let all = roles.iter().flat_map(|r| r.hidden.iter().map(move |h| (*r, h.0.as_str())));
        all.filter(|(r, m)| !roles.iter().any(|by| shows(by, m, r))).map(|(_, m)| m).collect()
    }

    /// What they may see of a planning.
    pub fn planning(&self, p: &Project, name: &str) -> Reach {
        self.reach(p, |r| (r.plannings.has(name) || r.views.has(name)) && !p.hides_plan(r, name))
    }

    /// What they may change in a planning. They see at least that.
    pub fn change(&self, p: &Project, name: &str) -> Reach {
        self.reach(p, |r| r.plannings.has(name) && !p.hides_plan(r, name))
    }

    fn reach(&self, p: &Project, grants: impl Fn(&Role) -> bool) -> Reach {
        let Rights::Roles(roles) = self else { return Reach::All };
        let mut some = Vec::new();
        for r in roles.iter().filter(|r| grants(r)) {
            if r.values.is_empty() {
                return Reach::All;
            }
            // A value that cannot be read allows nothing.
            let limit = |(name, values): &(String, Vec<(String, usize)>)| {
                let ty = p.traits.get(p.base(name)).map(|t| t.ty);
                if let Some(h) = p.hierarchies.get(name) {
                    let values = match (&h.source, ty) {
                        (Source::Items(items), Some(ty)) => values_below(items, values, ty),
                        _ => Vec::new(),
                    };
                    return (h.of.0.clone(), values);
                }
                let values = values.iter().filter_map(|(v, _)| value(v, ty?)).collect();
                (name.clone(), values)
            };
            some.push(r.values.iter().map(limit).collect());
        }
        if some.is_empty() { Reach::Nothing } else { Reach::Some(some) }
    }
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

    /// An SQL condition. It is never true for a row without a value.
    pub fn condition(&self, p: &Project) -> String {
        let roles = match self {
            Reach::Nothing => return "1 = 0".into(),
            Reach::All => return "1 = 1".into(),
            Reach::Some(roles) => roles,
        };
        let one = |(name, values): &(String, Vec<Value>)| {
            let ty = p.traits.get(name).map_or(Type::TEXT, |t| t.ty);
            let equal: Vec<_> = values.iter().map(|v| format!("{} = {}", ident(name), literal(v, ty))).collect();
            if equal.is_empty() { "1 = 0".into() } else { format!("({})", equal.join(" OR ")) }
        };
        let role = |r: &Vec<_>| format!("({})", r.iter().map(one).collect::<Vec<_>>().join(" AND "));
        roles.iter().map(role).collect::<Vec<_>>().join(" OR ")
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

/// Tells for the `Merkmale` of a planning whether somebody may see and change their value.
pub struct Gate<'a> {
    reach: &'a Reach,
    attributes: Option<Attributes>,
}

impl<'a> Gate<'a> {
    pub fn new(reach: &'a Reach, p: &Project, traits: &[&str], day: i64, db: &Database) -> Result<Gate<'a>, String> {
        let needed = matches!(reach, Reach::Some(_));
        let attributes = if needed { Some(Attributes::read(p, traits, day, db)?) } else { None };
        Ok(Gate { reach, attributes })
    }

    /// `key` has a value for each of the `Merkmale` that the gate was made for.
    pub fn admits(&self, key: &[Value]) -> bool {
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
