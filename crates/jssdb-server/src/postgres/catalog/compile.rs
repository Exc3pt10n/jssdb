//! Finds out what the names in a query of system tables stand for, and the types of its columns and parameters.

use super::Context;
use super::parse::{Body, Call, Expr, From, Item, Order, Query, Select, at_offset, no_such};
use super::run::{cast, constant};
use super::tables::{self, Definition};
use super::types::*;
use crate::postgres::wire::{Problem, Res, fail};
use std::cmp::Ordering;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Cmp {
    fn of(op: &str) -> Option<Cmp> {
        Some(match op {
            "=" => Cmp::Eq,
            "<>" | "!=" => Cmp::Ne,
            "<" => Cmp::Lt,
            "<=" => Cmp::Le,
            ">" => Cmp::Gt,
            ">=" => Cmp::Ge,
            _ => return None,
        })
    }
    pub fn holds(self, o: Ordering) -> bool {
        match self {
            Cmp::Eq => o.is_eq(),
            Cmp::Ne => o.is_ne(),
            Cmp::Lt => o.is_lt(),
            Cmp::Le => o.is_le(),
            Cmp::Gt => o.is_gt(),
            Cmp::Ge => o.is_ge(),
        }
    }
}

/// An expression that can be computed.
pub enum E {
    Const(V),
    Param(usize),
    /// How many queries further out, and the position in the row there.
    Col(usize, usize),
    /// Results of aggregates, windows and functions that return several rows, by their number in the SELECT.
    Agg(usize),
    Win(usize),
    Set(usize),
    /// A part of a record.
    Member(Box<E>, usize),
    /// Array, position and that of the first element.
    Index(Box<E>, Box<E>, i64),
    /// With the types of the arguments.
    Call(&'static str, Vec<E>, Vec<u32>),
    Cast(Box<E>, u32, u32),
    And(Vec<E>),
    Or(Vec<E>),
    Not(Box<E>),
    Minus(Box<E>),
    /// The last tells whether equal values have equal keys.
    Compare(Cmp, Box<E>, Box<E>, bool),
    Arith(&'static str, Box<E>, Box<E>),
    /// Without regard to case, text and pattern.
    Regex(bool, Box<E>, Box<E>),
    Like(bool, Box<E>, Box<E>, Box<E>),
    IsNull(Box<E>),
    IsBool(Box<E>, bool),
    Same(Box<E>, Box<E>),
    In(Box<E>, Vec<E>),
    /// With all or any of the elements of an array.
    Each(Cmp, Box<E>, bool, Box<E>),
    EachRow(Cmp, Box<E>, bool, Rc<Plan>),
    /// With an operand, it is compared with the first of each pair.
    Case(Option<Box<E>>, Vec<(E, E)>, Box<E>),
    Between(Box<E>, Box<E>, Box<E>),
    Query(Rc<Plan>),
    Exists(Rc<Plan>),
    Array(Vec<E>),
    ArrayQuery(Rc<Plan>),
}

pub struct Plan {
    /// Joined by UNION; whether by UNION ALL with what is before it.
    pub parts: Vec<(Part, bool)>,
    /// What the client gets. Behind it the rows can have more, to sort by.
    pub columns: Vec<(String, u32)>,
    pub order: Vec<Sort>,
    /// Only the first of all rows that are equal in these columns counts.
    pub first_of: Vec<usize>,
    pub limit: Option<E>,
    pub offset: Option<E>,
    /// Whether it needs a row of a query around it.
    pub correlated: bool,
}

pub struct Sort {
    pub column: usize,
    pub descending: bool,
    pub nulls_first: bool,
}

pub enum Part {
    Select(Box<Sel>),
    Values(Vec<Vec<E>>),
    Plan(Rc<Plan>),
    /// WITH RECURSIVE: the first rows, and what is repeated with the rows that it returned last until there are no
    /// more. Those rows are known by a number.
    Recursive(Rc<Plan>, Rc<Plan>, usize),
}

#[derive(Default)]
pub struct Sel {
    pub distinct: bool,
    pub steps: Vec<Step>,
    /// Conditions that depend on no table.
    pub first: Vec<E>,
    pub items: Vec<E>,
    /// Whether there are groups at all.
    pub grouped: bool,
    pub group: Vec<E>,
    pub having: Option<E>,
    pub aggs: Vec<Agg>,
    pub wins: Vec<Window>,
    pub sets: Vec<(&'static str, Vec<E>)>,
}

/// PARTITION BY and ORDER BY of a `row_number()`.
type Window = (Vec<E>, Vec<(E, Sort)>);

pub struct Agg {
    pub name: &'static str,
    pub args: Vec<E>,
    pub distinct: bool,
    pub order: Vec<(E, Sort)>,
    pub filter: Option<E>,
    pub float: bool,
}

/// Joins one more table to the rows so far.
pub struct Step {
    pub source: Source,
    /// Where its columns begin, and how many there are.
    pub start: usize,
    pub width: usize,
    /// For LEFT JOIN, what must hold for a match.
    pub outer: Option<Vec<E>>,
    /// What must hold for the rows after this step.
    pub filters: Vec<E>,
    /// Pairs that must be equal for a match: from the rows so far, and a column of this table.
    pub keys: Vec<(E, usize)>,
}

pub enum Source {
    Table(&'static Definition),
    /// And how many queries further out its surroundings are, which is not 0 for one that is defined by WITH.
    Plan(Rc<Plan>, usize),
    /// The last rows of a recursive query.
    Last(usize),
    /// With a number behind each row or without.
    Set(&'static str, Vec<E>, bool),
    /// A single row with this value.
    One(E),
}

struct Relation {
    schema: Option<String>,
    name: String,
    start: usize,
    columns: Vec<(String, u32)>,
    /// The number of a system table that is no view.
    oid: Option<u32>,
}

/// The tables of one SELECT.
#[derive(Default)]
struct Scope {
    relations: Vec<Relation>,
    width: usize,
    /// One more than the last column that was used since this was set to 0.
    used: usize,
    correlated: bool,
    /// Whether aggregates, windows and sets are allowed where the compiler is.
    results: bool,
    aggs: Vec<Agg>,
    wins: Vec<Window>,
    sets: Vec<(&'static str, Vec<E>)>,
}

/// What WITH has defined.
struct Defined {
    name: String,
    columns: Vec<(String, u32)>,
    /// How many queries there are around it.
    depth: usize,
    /// Inside of a recursive query, its number stands for it.
    plan: Result<Rc<Plan>, usize>,
    used: bool,
}

pub struct Compiler<'a> {
    context: &'a Context<'a>,
    scopes: Vec<Scope>,
    with: Vec<Defined>,
    recursive: usize,
    /// The types of the parameters as far as they are known.
    params: Vec<u32>,
}

/// Any type. A text whose type is open stays a text.
const ANY: u32 = 0;
const ANY_ARRAY: u32 = 2277;
const NAMES: u32 = 1003;
const TEXTS: u32 = 1009;
const EXPANDED: u32 = 2287;
/// Stands for the records of `aclexplode`. No type has this number.
const ACL: u32 = 1;
const ACL_FIELDS: [(&str, u32); 4] = [("grantor", OID), ("grantee", OID), ("privilege_type", TEXT), ("is_grantable", BOOL)];

/// Functions with the type of the result, those of the arguments and how many of them are needed. The last one can be repeated
/// if the number is followed by `true`.
#[rustfmt::skip]
const FUNCTIONS: &[(&str, u32, &[u32], usize, bool)] = &[
    ("abs", INT8, &[INT8], 1, false),
    ("array_length", INT4, &[ANY_ARRAY, INT4], 2, false),
    ("array_lower", INT4, &[ANY_ARRAY, INT4], 2, false),
    ("array_position", INT4, &[ANY_ARRAY, ANY], 2, false),
    ("array_to_string", TEXT, &[ANY_ARRAY, TEXT, TEXT], 2, false),
    ("array_upper", INT4, &[ANY_ARRAY, INT4], 2, false),
    ("btrim", TEXT, &[TEXT, TEXT], 1, false),
    ("cardinality", INT4, &[ANY_ARRAY], 1, false),
    ("char_length", INT4, &[TEXT], 1, false),
    ("col_description", TEXT, &[OID, INT4], 2, false),
    ("concat", TEXT, &[ANY], 1, true),
    ("concat_ws", TEXT, &[TEXT, ANY], 1, true),
    ("current_schemas", NAMES, &[BOOL], 1, false),
    ("current_setting", TEXT, &[TEXT, BOOL], 1, false),
    ("format_type", TEXT, &[OID, INT4], 2, false),
    ("has_any_column_privilege", BOOL, &[ANY], 2, true),
    ("has_column_privilege", BOOL, &[ANY], 3, true),
    ("has_database_privilege", BOOL, &[ANY], 2, true),
    ("has_function_privilege", BOOL, &[ANY], 2, true),
    ("has_schema_privilege", BOOL, &[ANY], 2, true),
    ("has_table_privilege", BOOL, &[ANY], 2, true),
    ("inet_server_addr", TEXT, &[], 0, false),
    ("inet_server_port", INT4, &[], 0, false),
    ("json_build_object", JSON, &[ANY], 0, true),
    ("left", TEXT, &[TEXT, INT4], 2, false),
    ("length", INT4, &[TEXT], 1, false),
    ("lower", TEXT, &[TEXT], 1, false),
    ("ltrim", TEXT, &[TEXT, TEXT], 1, false),
    ("obj_description", TEXT, &[OID, NAME], 1, false),
    ("pg_collation_is_visible", BOOL, &[OID], 1, false),
    ("pg_database_size", INT8, &[ANY], 1, false),
    ("pg_encoding_to_char", NAME, &[INT4], 1, false),
    ("pg_function_is_visible", BOOL, &[OID], 1, false),
    ("pg_get_constraintdef", TEXT, &[OID, BOOL], 1, false),
    ("pg_get_expr", TEXT, &[TEXT, OID, BOOL], 2, false),
    ("pg_get_function_arguments", TEXT, &[OID], 1, false),
    ("pg_get_function_identity_arguments", TEXT, &[OID], 1, false),
    ("pg_get_function_result", TEXT, &[OID], 1, false),
    ("pg_get_functiondef", TEXT, &[OID], 1, false),
    ("pg_get_indexdef", TEXT, &[OID, INT4, BOOL], 1, false),
    ("pg_get_partkeydef", TEXT, &[OID], 1, false),
    ("pg_get_ruledef", TEXT, &[OID, BOOL], 1, false),
    ("pg_get_serial_sequence", TEXT, &[TEXT, TEXT], 2, false),
    ("pg_get_statisticsobjdef_columns", TEXT, &[OID], 1, false),
    ("pg_get_triggerdef", TEXT, &[OID, BOOL], 1, false),
    ("pg_get_userbyid", NAME, &[OID], 1, false),
    ("pg_get_viewdef", TEXT, &[ANY, ANY], 1, false),
    ("pg_has_role", BOOL, &[ANY], 2, true),
    ("pg_indexes_size", INT8, &[REGCLASS], 1, false),
    ("pg_is_other_temp_schema", BOOL, &[OID], 1, false),
    ("pg_is_wal_replay_paused", BOOL, &[], 0, false),
    ("pg_my_temp_schema", OID, &[], 0, false),
    ("pg_relation_is_publishable", BOOL, &[REGCLASS], 1, false),
    ("pg_relation_size", INT8, &[REGCLASS, TEXT], 1, false),
    ("pg_size_pretty", TEXT, &[INT8], 1, false),
    ("pg_table_is_visible", BOOL, &[OID], 1, false),
    ("pg_table_size", INT8, &[REGCLASS], 1, false),
    ("pg_tablespace_location", TEXT, &[OID], 1, false),
    ("pg_total_relation_size", INT8, &[REGCLASS], 1, false),
    ("pg_type_is_visible", BOOL, &[OID], 1, false),
    ("position", INT4, &[TEXT, TEXT], 2, false),
    ("quote_ident", TEXT, &[TEXT], 1, false),
    ("replace", TEXT, &[TEXT, TEXT, TEXT], 3, false),
    ("right", TEXT, &[TEXT, INT4], 2, false),
    ("rtrim", TEXT, &[TEXT, TEXT], 1, false),
    ("set_config", TEXT, &[TEXT, TEXT, BOOL], 3, false),
    ("shobj_description", TEXT, &[OID, NAME], 2, false),
    ("split_part", TEXT, &[TEXT, TEXT, INT4], 3, false),
    ("string_to_array", TEXTS, &[TEXT, TEXT, TEXT], 2, false),
    ("strpos", INT4, &[TEXT, TEXT], 2, false),
    ("substr", TEXT, &[TEXT, INT4, INT4], 2, false),
    ("substring", TEXT, &[TEXT, INT4, INT4], 2, false),
    ("substring_match", TEXT, &[TEXT, TEXT], 2, false),
    ("to_regclass", REGCLASS, &[TEXT], 1, false),
    ("to_regnamespace", REGNAMESPACE, &[TEXT], 1, false),
    ("to_regtype", REGTYPE, &[TEXT], 1, false),
    ("upper", TEXT, &[TEXT], 1, false),
];

/// Those of `FUNCTIONS` that JSSDB's own frontend has as well, so that they tell nothing about where a query belongs.
const EVERYWHERE: [&str; 8] = ["abs", "concat", "length", "lower", "replace", "substr", "substring", "upper"];
const SETS: [&str; 5] = ["_pg_expandarray", "aclexplode", "generate_series", "generate_subscripts", "unnest"];
const AGGREGATES: [&str; 9] = ["array_agg", "bool_and", "bool_or", "count", "every", "max", "min", "string_agg", "sum"];

/// Whether a query without tables is one for here because it has this name in it.
pub fn is_system_name(name: &str) -> bool {
    matches!(name, "pg_catalog" | "information_schema" | "current_schemas" | "generate_series" | "pg_show_all_settings" | "unnest")
        || by_name(name).is_some_and(|t| is_reg(t.oid))
        || FUNCTIONS.iter().any(|f| f.0 == name && !EVERYWHERE.contains(&name))
}

fn unsupported<T>(what: &str, at: usize) -> Res<T> {
    Err(at_offset(Problem::unsupported(format!("{what} in a query of system tables")), at))
}

fn sort(o: &Order, column: usize) -> Sort {
    Sort { column, descending: o.descending, nulls_first: o.nulls_first }
}

/// One more than the largest column of its own row that `e` uses, or `None` if a subquery makes that hard to tell.
fn width_of(e: &E) -> Option<usize> {
    let all = |v: Vec<&E>| v.into_iter().try_fold(0, |m, e| Some(m.max(width_of(e)?)));
    match e {
        E::Col(0, i) => Some(i + 1),
        E::Const(_) | E::Param(_) | E::Col(..) => Some(0),
        E::Cast(a, ..) | E::Minus(a) => width_of(a),
        E::Call(_, args, _) => all(args.iter().collect()),
        E::Arith(_, a, b) => all(vec![a, b]),
        _ => None,
    }
}

/// The name of a column without an alias, as PostgreSQL finds it, and whether it is more than a stopgap.
fn name_of(e: &Expr) -> (String, bool) {
    match e {
        Expr::Column(names, _) => (names.last().cloned().unwrap_or_default(), true),
        Expr::Member(_, name) => (name.clone(), true),
        Expr::Call(c) => (c.name.clone(), true),
        Expr::Index(e, _) => name_of(e),
        Expr::Cast(e, ty, _) => match name_of(e) {
            (name, true) => (name, true),
            _ => (ty.trim_start_matches('_').into(), false),
        },
        Expr::Case(_, _, otherwise) => match otherwise.as_ref().map(|e| name_of(e)) {
            Some((name, true)) => (name, true),
            _ => ("case".into(), false),
        },
        Expr::Exists(_) => ("exists".into(), true),
        Expr::Array(_) | Expr::ArrayQuery(_) => ("array".into(), true),
        Expr::Query(q) => match &q.parts[0].0 {
            Body::Select(s) => match s.items.first() {
                Some(Item::Expr(_, Some(name))) => (name.clone(), true),
                Some(Item::Expr(e, None)) => name_of(e),
                _ => ("?column?".into(), false),
            },
            _ => ("?column?".into(), false),
        },
        _ => ("?column?".into(), false),
    }
}

impl<'a> Compiler<'a> {
    /// `declared` has 0 for types that the client leaves open.
    pub fn new(context: &'a Context<'a>, declared: &[u32]) -> Compiler<'a> {
        let params = declared.iter().map(|o| if *o == 0 { UNKNOWN } else { *o }).collect();
        Compiler { context, scopes: vec![], with: vec![], recursive: 0, params }
    }

    /// The plan and the types of the parameters.
    pub fn compile(mut self, q: &Query) -> Res<(Rc<Plan>, Vec<u32>)> {
        let plan = self.query(q)?;
        let params = self.params.iter().map(|p| if *p == UNKNOWN { TEXT } else { *p }).collect();
        Ok((plan, params))
    }

    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("inside of a query")
    }

    fn query(&mut self, q: &Query) -> Res<Rc<Plan>> {
        let known = self.with.len();
        for (name, names, inner) in &q.with {
            let depth = self.scopes.len();
            let plan = if q.recursive && inner.parts.len() > 1 { self.recursive(name, names, inner)? } else { self.query(inner)? };
            let columns = rename(plan.columns.clone(), names)?;
            self.with.push(Defined { name: name.clone(), columns, depth, plan: Ok(plan), used: false });
        }
        let plan = self.parts(q);
        self.with.truncate(known);
        plan.map(Rc::new)
    }

    fn recursive(&mut self, name: &str, names: &[String], q: &Query) -> Res<Rc<Plan>> {
        if !q.with.is_empty() || !q.order.is_empty() || q.limit.is_some() || q.offset.is_some() {
            return Err(Problem::unsupported("WITH, ORDER BY and LIMIT for the whole of a recursive query of system tables"));
        }
        let (last, first) = q.parts.split_last().expect("at least two");
        let part = |parts: &[(Body, bool)]| Query { with: vec![], recursive: false, parts: parts.to_vec(), order: vec![], limit: None, offset: None };
        let first = self.query(&part(first))?;
        self.recursive += 1;
        let number = self.recursive;
        let columns = rename(first.columns.clone(), names)?;
        self.with.push(Defined { name: name.into(), columns, depth: self.scopes.len(), plan: Err(number), used: false });
        let next = self.query(&part(std::slice::from_ref(last)));
        let used = self.with.pop().is_some_and(|d| d.used);
        let next = next?;
        let mut columns = first.columns.clone();
        if next.columns.len() != columns.len() {
            return fail("42601", "all parts of a UNION need the same number of columns");
        }
        for (a, b) in columns.iter_mut().zip(&next.columns) {
            a.1 = common(a.1, b.1)?;
        }
        // Whether the second part needs a query around it or only its own last rows is not told apart.
        let correlated = !self.scopes.is_empty();
        self.scopes.iter_mut().for_each(|s| s.correlated = true);
        let parts = if used { vec![(Part::Recursive(first, next, number), last.1)] } else { vec![(Part::Plan(first), true), (Part::Plan(next), last.1)] };
        Ok(Rc::new(Plan { parts, columns, order: vec![], first_of: vec![], limit: None, offset: None, correlated }))
    }

    fn parts(&mut self, q: &Query) -> Res<Plan> {
        let mut plan = Plan { parts: vec![], columns: vec![], order: vec![], first_of: vec![], limit: None, offset: None, correlated: false };
        // Only a single SELECT can be sorted by what is not in its result.
        let alone = q.parts.len() == 1;
        for (body, all) in &q.parts {
            let (part, columns) = match body {
                Body::Query(q) => {
                    let p = self.query(q)?;
                    plan.correlated |= p.correlated;
                    let columns = p.columns.clone();
                    (Part::Plan(p), columns)
                }
                Body::Select(s) => {
                    if !alone && !s.distinct_on.is_empty() {
                        return Err(Problem::unsupported("DISTINCT ON in a UNION in a query of system tables"));
                    }
                    self.scopes.push(Scope::default());
                    let r = self.select(s, if alone { &q.order } else { &[] }, &mut plan.order, &mut plan.first_of);
                    plan.correlated |= self.scopes.pop().is_some_and(|s| s.correlated);
                    let (sel, columns) = r?;
                    (Part::Select(Box::new(sel)), columns)
                }
                Body::Values(rows) => {
                    self.scopes.push(Scope::default());
                    let r = self.values(rows);
                    plan.correlated |= self.scopes.pop().is_some_and(|s| s.correlated);
                    r?
                }
            };
            if plan.parts.is_empty() {
                plan.columns = columns;
            } else {
                if columns.len() != plan.columns.len() {
                    return fail("42601", "all parts of a UNION need the same number of columns");
                }
                for (a, b) in plan.columns.iter_mut().zip(columns) {
                    a.1 = common(a.1, b.1)?;
                }
            }
            plan.parts.push((part, *all));
        }
        if !matches!(q.parts[..], [(Body::Select(_), _)]) {
            for o in &q.order {
                let column = output(&o.by, &plan.columns)?;
                let column = column.ok_or_else(|| Problem::unsupported("sorting a UNION by anything but its columns"))?;
                plan.order.push(sort(o, column));
            }
        }
        self.scopes.push(Scope::default());
        let mut count = |e: &Option<Expr>| e.as_ref().map(|e| {
            let (e, ty) = self.expr(e)?;
            self.to(e, ty, INT8)
        }).transpose();
        let counts = count(&q.limit).and_then(|l| Ok((l, count(&q.offset)?)));
        self.scopes.pop();
        (plan.limit, plan.offset) = counts?;
        Ok(plan)
    }

    fn values(&mut self, rows: &[Vec<Expr>]) -> Res<(Part, Vec<(String, u32)>)> {
        let mut types = vec![UNKNOWN; rows[0].len()];
        let mut out = vec![];
        for row in rows {
            if row.len() != types.len() {
                return fail("42601", "all rows of VALUES need the same length");
            }
            let mut compiled = vec![];
            for (e, ty) in row.iter().zip(&mut types) {
                let (e, t) = self.expr(e)?;
                *ty = common(*ty, t)?;
                compiled.push(e);
            }
            out.push(compiled);
        }
        Ok((Part::Values(out), types.into_iter().enumerate().map(|(i, t)| (format!("column{}", i + 1), t)).collect()))
    }

    fn select(&mut self, s: &Select, order: &[Order], sorts: &mut Vec<Sort>, first_of: &mut Vec<usize>) -> Res<(Sel, Vec<(String, u32)>)> {
        let mut sel = Sel { distinct: s.distinct, ..Sel::default() };
        let mut filters = vec![];
        for f in &s.from {
            self.from(f, &mut sel.steps, &mut filters)?;
        }
        if let Some(f) = &s.filter {
            self.conditions(f, &mut filters)?;
        }
        place(filters, &mut sel);
        let mut columns: Vec<(String, u32)> = vec![];
        self.scope().results = true;
        for item in &s.items {
            match item {
                Item::Star(of) => {
                    let mut found = false;
                    for r in &self.scope().relations {
                        if of.as_ref().is_none_or(|n| *n == r.name) {
                            found = true;
                            for (i, c) in r.columns.iter().enumerate() {
                                sel.items.push(E::Col(0, r.start + i));
                                columns.push(c.clone());
                            }
                        }
                    }
                    if !found {
                        return fail("42P01", format!("unknown table '{}'", of.as_deref().unwrap_or("*")));
                    }
                }
                Item::Expr(e, name) => {
                    let (c, ty) = self.expr(e)?;
                    sel.items.push(c);
                    columns.push((name.clone().unwrap_or_else(|| name_of(e).0), ty));
                }
            }
        }
        for e in &s.distinct_on {
            first_of.push(match output(e, &columns)? {
                Some(i) => i,
                None => {
                    let (e, _) = self.expr(e)?;
                    sel.items.push(e);
                    sel.items.len() - 1
                }
            });
        }
        for o in order {
            // An alias goes before a column of a table.
            let column = match output(&o.by, &columns)? {
                Some(i) => i,
                None => {
                    let (e, _) = self.expr(&o.by)?;
                    sel.items.push(e);
                    sel.items.len() - 1
                }
            };
            sorts.push(sort(o, column));
        }
        if let Some(h) = &s.having {
            sel.having = Some(self.condition(h)?);
        }
        self.scope().results = false;
        for g in &s.group {
            // Here a column of a table goes before an alias. That other columns are used outside of aggregates is
            // not found out; they come from any row of the group.
            let number = matches!(g, Expr::Num(_));
            let e = if number { None } else { self.expr(g).ok().map(|(e, _)| e) };
            let e = match (e, output(g, &columns)?) {
                (Some(e), _) => e,
                (None, Some(i)) => match s.items.get(i) {
                    Some(Item::Expr(e, _)) if columns.len() == s.items.len() => self.expr(e)?.0,
                    _ => return Err(Problem::unsupported("GROUP BY with a number together with *")),
                },
                (None, None) => self.expr(g)?.0,
            };
            sel.group.push(e);
        }
        let scope = self.scope();
        (sel.aggs, sel.wins, sel.sets) = (std::mem::take(&mut scope.aggs), std::mem::take(&mut scope.wins), std::mem::take(&mut scope.sets));
        sel.grouped = !sel.group.is_empty() || !sel.aggs.is_empty() || sel.having.is_some();
        Ok((sel, columns))
    }

    /// Adds the parts of a condition that are joined by AND, each with the number of columns that it needs.
    fn conditions(&mut self, e: &Expr, out: &mut Vec<(E, usize)>) -> Res<()> {
        if let Expr::And(all) = e {
            return all.iter().try_for_each(|e| self.conditions(e, out));
        }
        let before = std::mem::take(&mut self.scope().used);
        let c = self.condition(e)?;
        let used = std::mem::replace(&mut self.scope().used, before);
        out.push((c, used));
        Ok(())
    }

    fn condition(&mut self, e: &Expr) -> Res<E> {
        let (e, ty) = self.expr(e)?;
        self.boolean(e, ty)
    }

    fn boolean(&mut self, e: E, ty: u32) -> Res<E> {
        match ty {
            BOOL => Ok(e),
            UNKNOWN => self.to(e, UNKNOWN, BOOL),
            _ => fail("42804", format!("a condition must be boolean, not {}", show_type(ty.into(), -1))),
        }
    }

    fn from(&mut self, f: &From, steps: &mut Vec<Step>, filters: &mut Vec<(E, usize)>) -> Res<()> {
        let mut oid = None;
        let (source, schema, name, columns, alias) = match f {
            From::Join { left, right, outer, on } => {
                self.from(left, steps, filters)?;
                if *outer && matches!(**right, From::Join { .. }) {
                    self.bracket(right, steps)?;
                } else {
                    self.from(right, steps, filters)?;
                }
                let mut conditions = vec![];
                if let Some(on) = on {
                    self.conditions(on, &mut conditions)?;
                }
                if *outer {
                    let step = steps.last_mut().expect("the right side was added");
                    let on: Vec<E> = conditions.into_iter().map(|(e, _)| e).collect();
                    let (keys, on) = keys(on, step.start);
                    step.keys = keys;
                    step.outer = Some(on);
                } else {
                    filters.extend(conditions);
                }
                return Ok(());
            }
            From::Table { schema, name, alias, at } => {
                let with = self.with.iter_mut().rev().find(|d| d.name == *name).filter(|_| schema.is_none());
                if let Some(d) = with {
                    d.used = true;
                    let (source, needs) = match &d.plan {
                        Ok(p) => (Source::Plan(p.clone(), self.scopes.len() - d.depth), p.correlated),
                        Err(number) => (Source::Last(*number), true),
                    };
                    if needs {
                        self.scopes[d.depth..].iter_mut().for_each(|s| s.correlated = true);
                    }
                    (source, None, name.clone(), d.columns.clone(), alias)
                } else {
                    let Some(def) = tables::find(schema.as_deref(), name) else {
                        let known = schema.as_deref().is_none_or(|s| s == "public") && self.context.db.table(name).is_some();
                        if known {
                            return Err(at_offset(Problem::unsupported("system tables together with other tables"), *at));
                        }
                        return Err(no_such("table", name, "42P01", *at));
                    };
                    let columns = def.columns.iter().map(|(n, t)| (n.to_string(), *t)).collect();
                    oid = (def.kind == "r").then_some(def.oid);
                    (Source::Table(def), Some(def.schema.to_string()), name.clone(), columns, alias)
                }
            }
            From::Query { query, lateral, alias } => {
                let hidden = if *lateral { vec![] } else { std::mem::take(&mut self.scope().relations) };
                let plan = self.query(query);
                if !lateral {
                    self.scope().relations = hidden;
                }
                let plan = plan?;
                let columns = plan.columns.clone();
                (Source::Plan(plan, 0), None, String::new(), columns, alias)
            }
            From::Call { call, ordinality, alias } => {
                if let Some(name) = SETS.iter().find(|n| **n == call.name) {
                    let (args, ty) = self.set(call)?;
                    let mut columns = match ty {
                        ACL => ACL_FIELDS.map(|(n, t)| (n.into(), t)).to_vec(),
                        RECORD => vec![("x".into(), INT2), ("n".into(), INT4)],
                        // `unnest(...) x` names the column as well.
                        _ => vec![(alias.as_ref().map_or(call.name.clone(), |a| a.0.clone()), ty)],
                    };
                    if *ordinality {
                        columns.push(("ordinality".into(), INT8));
                    }
                    (Source::Set(name, args, *ordinality), None, call.name.clone(), columns, alias)
                } else {
                    if *ordinality {
                        return unsupported("WITH ORDINALITY for a function with a single row", call.at);
                    }
                    let (e, ty) = self.call(call)?;
                    let column = alias.as_ref().map_or(call.name.clone(), |a| a.0.clone());
                    (Source::One(e), None, call.name.clone(), vec![(column, ty)], alias)
                }
            }
        };
        let name = alias.as_ref().map_or(name, |a| a.0.clone());
        let columns = rename(columns, alias.as_ref().map_or(&[], |a| &a.1))?;
        let scope = self.scope();
        let (start, width) = (scope.width, columns.len());
        // A table with an alias is only known by that.
        let schema = schema.filter(|_| alias.is_none());
        scope.relations.push(Relation { schema, name, start, columns, oid });
        scope.width += width;
        steps.push(Step { source, start, width, outer: None, filters: vec![], keys: vec![] });
        Ok(())
    }

    /// `a LEFT JOIN (b JOIN c ON ...)`: what is in the brackets is computed for itself, but its tables keep their names.
    fn bracket(&mut self, f: &From, steps: &mut Vec<Step>) -> Res<()> {
        let hidden = std::mem::take(&mut self.scope().relations);
        self.scopes.push(Scope::default());
        let mut sel = Sel::default();
        let mut filters = vec![];
        let done = self.from(f, &mut sel.steps, &mut filters);
        let inner = self.scopes.pop().expect("pushed above");
        self.scope().relations = hidden;
        done?;
        place(filters, &mut sel);
        sel.items = (0..inner.width).map(|i| E::Col(0, i)).collect();
        let columns = inner.relations.iter().flat_map(|r| r.columns.iter().cloned()).collect();
        let parts = vec![(Part::Select(Box::new(sel)), true)];
        let plan = Plan { parts, columns, order: vec![], first_of: vec![], limit: None, offset: None, correlated: inner.correlated };
        let scope = self.scope();
        let start = scope.width;
        scope.relations.extend(inner.relations.into_iter().map(|r| Relation { start: r.start + start, ..r }));
        scope.width += inner.width;
        steps.push(Step { source: Source::Plan(Rc::new(plan), 0), start, width: inner.width, outer: None, filters: vec![], keys: vec![] });
        Ok(())
    }

    /// `t.tableoid`, the number of the table that a row is from.
    fn table_number(&mut self, table: &str) -> Option<(E, u32)> {
        let levels = self.scopes.len();
        let (up, start, oid) = (0..levels).find_map(|up| {
            let r = self.scopes[levels - 1 - up].relations.iter().find(|r| r.name == table)?;
            Some((up, r.start, r.oid?))
        })?;
        self.scopes[levels - up..].iter_mut().for_each(|s| s.correlated = true);
        let scope = &mut self.scopes[levels - 1 - up];
        scope.used = scope.used.max(start + 1);
        // The first column of these tables is only NULL where a LEFT JOIN has found nothing.
        let missing = E::IsNull(Box::new(E::Col(up, start)));
        Some((E::Case(None, vec![(missing, E::Const(V::Null))], Box::new(E::Const(V::Int(oid.into())))), OID))
    }

    fn column(&mut self, names: &[String], at: usize) -> Res<(E, u32)> {
        let (name, of) = names.split_last().expect("at least one name");
        let levels = self.scopes.len();
        for up in 0..levels {
            let mut found = None;
            for r in &self.scopes[levels - 1 - up].relations {
                let fits = match of {
                    [] => true,
                    [t] => *t == r.name,
                    [.., s, t] => *t == r.name && r.schema.as_ref() == Some(s),
                };
                if let Some(i) = r.columns.iter().position(|(n, _)| fits && n == name) {
                    if found.is_some() {
                        return Err(at_offset(Problem::new("42702", format!("column '{name}' is in more than one table")), at));
                    }
                    found = Some((r.start + i, r.columns[i].1));
                }
            }
            if let Some((i, ty)) = found {
                self.scopes[levels - up..].iter_mut().for_each(|s| s.correlated = true);
                let scope = &mut self.scopes[levels - 1 - up];
                scope.used = scope.used.max(i + 1);
                return Ok((E::Col(up, i), ty));
            }
        }
        if let ([.., table], "tableoid") = (of, name.as_str())
            && let Some(found) = self.table_number(table)
        {
            return Ok(found);
        }
        if of.is_empty()
            && ["current_user", "session_user", "user", "current_role", "current_catalog", "current_schema"].contains(&name.as_str())
        {
            return self.constant(name, at);
        }
        Err(no_such("column", &names.join("."), "42703", at))
    }

    fn constant(&mut self, name: &str, at: usize) -> Res<(E, u32)> {
        let Some((v, ty)) = constant(name, self.context) else { return Err(no_such("function", name, "42883", at)) };
        Ok((E::Const(v), ty))
    }

    /// Converts a text whose type is still open.
    fn to(&mut self, e: E, from: u32, to: u32) -> Res<E> {
        if from != UNKNOWN || to == UNKNOWN || to == ANY {
            return Ok(e);
        }
        Ok(match e {
            E::Param(i) => {
                if self.params[i] == UNKNOWN {
                    self.params[i] = to;
                    return Ok(E::Param(i));
                }
                // It was given another type since.
                E::Cast(Box::new(E::Param(i)), self.params[i], to)
            }
            E::Const(v) => E::Const(cast(&v, UNKNOWN, to, self.context)?),
            e => E::Cast(Box::new(e), UNKNOWN, to),
        })
    }

    /// Makes both sides of an operator comparable. Also tells whether equal values have equal keys.
    fn pair(&mut self, (a, ta): (E, u32), (b, tb): (E, u32), at: usize) -> Res<(Box<E>, Box<E>, bool)> {
        let (a, b) = (self.to(a, ta, tb)?, self.to(b, tb, ta)?);
        let (ka, kb) = (if ta == UNKNOWN { kind(tb) } else { kind(ta) }, if tb == UNKNOWN { kind(ta) } else { kind(tb) });
        let numbers = |k| matches!(k, Kind::Int | Kind::Float);
        if ka != kb && !(numbers(ka) && numbers(kb)) {
            let m = format!("cannot compare {} with {}", show_type(ta.into(), -1), show_type(tb.into(), -1));
            return Err(at_offset(Problem::new("42883", m), at));
        }
        Ok((Box::new(a), Box::new(b), ka == kb && matches!(ka, Kind::Int | Kind::Text)))
    }

    fn text(&mut self, e: &Expr) -> Res<Box<E>> {
        let (e, ty) = self.expr(e)?;
        if !matches!(kind(ty), Kind::Text) {
            return fail("42883", format!("expected a text, found {}", show_type(ty.into(), -1)));
        }
        self.to(e, ty, TEXT).map(Box::new)
    }

    fn expr(&mut self, e: &Expr) -> Res<(E, u32)> {
        Ok(match e {
            Expr::Null => (E::Const(V::Null), UNKNOWN),
            Expr::Bool(b) => (E::Const(V::Bool(*b)), BOOL),
            Expr::Str(s) => (E::Const(text(s)), UNKNOWN),
            Expr::Num(n) => match n.parse::<i64>() {
                Ok(i) => (E::Const(V::Int(i)), if i32::try_from(i).is_ok() { INT4 } else { INT8 }),
                Err(_) => (E::Const(V::Float(n.parse().map_err(|_| Problem::new("42601", format!("'{n}' is no number")))?)), NUMERIC),
            },
            Expr::Param(n) => {
                if self.params.len() < *n {
                    self.params.resize(*n, UNKNOWN);
                }
                (E::Param(n - 1), self.params[n - 1])
            }
            Expr::Column(names, at) => self.column(names, *at)?,
            Expr::Member(e, name) => {
                let (e, ty) = self.expr(e)?;
                match name.as_str() {
                    n if ty == ACL => match ACL_FIELDS.iter().position(|(f, _)| *f == n) {
                        Some(i) => (E::Member(Box::new(e), i), ACL_FIELDS[i].1),
                        None => return fail("42703", format!("unknown column '{name}'")),
                    },
                    "x" if ty == RECORD => (E::Member(Box::new(e), 0), INT2),
                    "n" if ty == RECORD => (E::Member(Box::new(e), 1), INT4),
                    _ => return fail("42703", format!("unknown column '{name}'")),
                }
            }
            Expr::Index(a, i) => {
                let (a, ty) = self.expr(a)?;
                let (i, ti) = self.expr(i)?;
                let Some(elem) = element(ty) else { return fail("42804", format!("{} is no array", show_type(ty.into(), -1))) };
                let first = i64::from(!matches!(ty, INT2VECTOR | OIDVECTOR));
                (E::Index(Box::new(a), Box::new(self.to(i, ti, INT4)?), first), elem)
            }
            Expr::Call(c) => self.call(c)?,
            Expr::Cast(e, name, at) => {
                let Some(to) = by_name(name).map(|t| t.oid) else { return Err(no_such("type", name, "42704", *at)) };
                let (e, from) = self.expr(e)?;
                let e = match from {
                    UNKNOWN => self.to(e, from, to).map_err(|p| at_offset(p, *at))?,
                    _ if from == to => e,
                    _ => E::Cast(Box::new(e), from, to),
                };
                (e, to)
            }
            Expr::And(all) => (E::And(all.iter().map(|e| self.condition(e)).collect::<Res<_>>()?), BOOL),
            Expr::Or(all) => (E::Or(all.iter().map(|e| self.condition(e)).collect::<Res<_>>()?), BOOL),
            Expr::Not(e) => (E::Not(Box::new(self.condition(e)?)), BOOL),
            Expr::Minus(e) => {
                let (e, ty) = self.expr(e)?;
                (E::Minus(Box::new(self.to(e, ty, INT4)?)), if ty == UNKNOWN { INT4 } else { ty })
            }
            Expr::Binary(op, a, b, at) => {
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                self.binary(op, a, b, *at)?
            }
            Expr::Like(op, a, p, escape) => (E::Like(*op == "~~*", self.text(a)?, self.text(p)?, self.text(escape)?), BOOL),
            Expr::IsNull(e) => (E::IsNull(Box::new(self.expr(e)?.0)), BOOL),
            Expr::IsBool(e, b) => (E::IsBool(Box::new(self.condition(e)?), *b), BOOL),
            Expr::Same(a, b) => {
                let (a, b) = (self.expr(a)?, self.expr(b)?);
                let (a, b, _) = self.pair(a, b, 0)?;
                (E::Same(a, b), BOOL)
            }
            Expr::Between(e, low, high) => {
                let (e, ty) = self.expr(e)?;
                let (low, high) = (self.expr(low)?, self.expr(high)?);
                let found = [ty, low.1, high.1].into_iter().find(|t| *t != UNKNOWN).unwrap_or(TEXT);
                let e = self.to(e, ty, found)?;
                let (_, low, _) = self.pair((E::Const(V::Null), found), low, 0)?;
                let (_, high, _) = self.pair((E::Const(V::Null), found), high, 0)?;
                (E::Between(Box::new(e), low, high), BOOL)
            }
            Expr::In(e, list) => {
                let (e, mut ty) = self.expr(e)?;
                let items = list.iter().map(|i| self.expr(i)).collect::<Res<Vec<_>>>()?;
                let mut found = ty;
                for (_, t) in &items {
                    found = if found == UNKNOWN { *t } else { found };
                }
                let e = self.to(e, ty, found)?;
                ty = found;
                let items = items.into_iter().map(|i| Ok(*self.pair((E::Const(V::Null), ty), i, 0)?.1)).collect::<Res<_>>()?;
                (E::In(Box::new(e), items), BOOL)
            }
            Expr::Each(op, e, all, right, at) => {
                let Some(cmp) = Cmp::of(op) else { return unsupported(&format!("{op} with ANY or ALL"), *at) };
                let (e, ty) = self.expr(e)?;
                if let Expr::Query(q) = &**right {
                    let plan = self.query(q)?;
                    let [(_, column)] = plan.columns[..] else { return Err(at_offset(Problem::new("42601", "the subquery needs one column"), *at)) };
                    let (e, _, _) = self.pair((e, ty), (E::Const(V::Null), column), *at)?;
                    return Ok((E::EachRow(cmp, e, *all, plan), BOOL));
                }
                let (array, array_ty) = self.expr(right)?;
                let wanted = by_oid(if ty == UNKNOWN { TEXT } else { ty }).map_or(TEXTS, |t| t.array);
                let array = self.to(array, array_ty, wanted)?;
                let Some(elem) = element(if array_ty == UNKNOWN { wanted } else { array_ty }) else {
                    return Err(at_offset(Problem::new("42809", "ANY and ALL need an array or a query"), *at));
                };
                let (e, _, _) = self.pair((e, ty), (E::Const(V::Null), elem), *at)?;
                (E::Each(cmp, e, *all, Box::new(array)), BOOL)
            }
            Expr::Case(operand, whens, otherwise) => {
                let operand = match operand {
                    None => None,
                    Some(o) => {
                        let (o, t) = self.expr(o)?;
                        Some((self.to(o, t, TEXT)?, if t == UNKNOWN { TEXT } else { t }))
                    }
                };
                let mut compiled = vec![];
                let mut ty = UNKNOWN;
                for (when, then) in whens {
                    let when = match &operand {
                        None => self.condition(when)?,
                        Some((_, t)) => {
                            let when = self.expr(when)?;
                            *self.pair((E::Const(V::Null), *t), when, 0)?.1
                        }
                    };
                    let (then, t) = self.expr(then)?;
                    ty = common(ty, t)?;
                    compiled.push((when, then, t));
                }
                let (last, t) = otherwise.as_ref().map_or(Ok((E::Const(V::Null), UNKNOWN)), |e| self.expr(e))?;
                ty = common(ty, t)?;
                let last = self.to(last, t, ty)?;
                let whens = compiled.into_iter().map(|(w, e, t)| Ok((w, self.to(e, t, ty)?))).collect::<Res<_>>()?;
                (E::Case(operand.map(|(o, _)| Box::new(o)), whens, Box::new(last)), ty)
            }
            Expr::Query(q) => {
                let plan = self.query(q)?;
                let [(_, ty)] = plan.columns[..] else { return fail("42601", "a subquery as a value needs one column") };
                (E::Query(plan), ty)
            }
            Expr::Exists(q) => (E::Exists(self.query(q)?), BOOL),
            Expr::ArrayQuery(q) => {
                let plan = self.query(q)?;
                let [(_, ty)] = plan.columns[..] else { return fail("42601", "ARRAY(SELECT ...) needs one column") };
                (E::ArrayQuery(plan), array_of(ty))
            }
            Expr::Array(items) => {
                let items = items.iter().map(|i| self.expr(i)).collect::<Res<Vec<_>>>()?;
                let ty = items.iter().try_fold(UNKNOWN, |ty, (_, t)| common(ty, *t))?;
                let items = items.into_iter().map(|(e, t)| self.to(e, t, ty)).collect::<Res<_>>()?;
                (E::Array(items), array_of(ty))
            }
        })
    }

    fn binary(&mut self, op: &'static str, a: (E, u32), b: (E, u32), at: usize) -> Res<(E, u32)> {
        if let Some(cmp) = Cmp::of(op) {
            let (a, b, hash) = self.pair(a, b, at)?;
            return Ok((E::Compare(cmp, a, b, hash), BOOL));
        }
        let (ta, tb) = (a.1, b.1);
        let wrong = || {
            let m = format!("unknown operator: {} {op} {}", show_type(ta.into(), -1), show_type(tb.into(), -1));
            Err(at_offset(Problem::new("42883", m), at))
        };
        let texts = |t| kind(t) == Kind::Text;
        match op {
            "~" | "~*" | "!~" | "!~*" => {
                if !texts(ta) || !texts(tb) {
                    return wrong();
                }
                let e = E::Regex(op.ends_with('*'), Box::new(self.to(a.0, ta, TEXT)?), Box::new(self.to(b.0, tb, TEXT)?));
                Ok((if op.starts_with('!') { E::Not(Box::new(e)) } else { e }, BOOL))
            }
            "||" => {
                if kind(ta) == Kind::Array || kind(tb) == Kind::Array {
                    let ty = if kind(ta) == Kind::Array { ta } else { tb };
                    if (ta != ty && ta != UNKNOWN) || (tb != ty && tb != UNKNOWN) {
                        return wrong();
                    }
                    return Ok((E::Call("array_cat", vec![self.to(a.0, ta, ty)?, self.to(b.0, tb, ty)?], vec![ty, ty]), ty));
                }
                if !texts(ta) && !texts(tb) {
                    return wrong();
                }
                Ok((E::Call("||", vec![self.to(a.0, ta, TEXT)?, self.to(b.0, tb, TEXT)?], vec![ta, tb]), TEXT))
            }
            _ => {
                let number = |t| matches!(kind(t), Kind::Int | Kind::Float) || t == UNKNOWN;
                if !number(ta) || !number(tb) || (matches!(op, "&" | "|") && (kind(ta) == Kind::Float || kind(tb) == Kind::Float)) {
                    return wrong();
                }
                let (a, b) = (self.to(a.0, ta, if tb == UNKNOWN { INT4 } else { tb })?, self.to(b.0, tb, if ta == UNKNOWN { INT4 } else { ta })?);
                let ty = match common(ta, tb)? { UNKNOWN => INT4, ty => ty };
                Ok((E::Arith(op, Box::new(a), Box::new(b)), ty))
            }
        }
    }

    /// The arguments of a function that returns several rows, and their type.
    fn set(&mut self, c: &Call) -> Res<(Vec<E>, u32)> {
        let results = std::mem::replace(&mut self.scope().results, false);
        let args = c.args.iter().map(|a| self.expr(a)).collect::<Res<Vec<_>>>();
        self.scope().results = results;
        let args = args?;
        let types: Vec<u32> = args.iter().map(|a| a.1).collect();
        let array = types.first().is_some_and(|t| element(*t).is_some());
        let ty = match (c.name.as_str(), types.len()) {
            ("unnest", 1) if array => element(types[0]).expect("checked"),
            ("_pg_expandarray", 1) if array => RECORD,
            ("aclexplode", 1) if types[0] == UNKNOWN || element(types[0]).is_some() => ACL,
            ("generate_subscripts", 2) if array => INT4,
            ("generate_series", 2 | 3) => types.iter().try_fold(INT4, |t, a| common(t, *a))?,
            _ => return Err(at_offset(Problem::new("42883", format!("wrong arguments for {}", c.name)), c.at)),
        };
        let args = args.into_iter().map(|(e, t)| self.to(e, t, INT4)).collect::<Res<Vec<_>>>()?;
        if c.name == "generate_subscripts" {
            let first = if matches!(types[0], INT2VECTOR | OIDVECTOR) { 0 } else { 1 };
            return Ok((args.into_iter().take(1).chain([E::Const(V::Int(first))]).collect(), ty));
        }
        Ok((args, ty))
    }

    fn sorts(&mut self, order: &[Order]) -> Res<Vec<(E, Sort)>> {
        order.iter().map(|o| Ok((self.expr(&o.by)?.0, sort(o, 0)))).collect()
    }

    fn call(&mut self, c: &Call) -> Res<(E, u32)> {
        let name = c.name.as_str();
        if let Some(schema) = c.schema.as_deref().filter(|s| !matches!(*s, "pg_catalog" | "information_schema")) {
            return Err(no_such("function", &format!("{schema}.{name}"), "42883", c.at));
        }
        let misplaced = |what: &str| Err(at_offset(Problem::new("42803", format!("{name} is {what}, which is not allowed here")), c.at));
        if let Some((partition, order)) = &c.over {
            if name != "row_number" {
                return unsupported(&format!("{name} with OVER"), c.at);
            }
            if !std::mem::replace(&mut self.scope().results, false) {
                return misplaced("a window function");
            }
            let partition = partition.iter().map(|e| Ok(self.expr(e)?.0)).collect::<Res<_>>()?;
            let order = self.sorts(order)?;
            let scope = self.scope();
            scope.results = true;
            scope.wins.push((partition, order));
            return Ok((E::Win(scope.wins.len() - 1), INT8));
        }
        if let Some(name) = AGGREGATES.iter().find(|a| **a == name) {
            if !std::mem::replace(&mut self.scope().results, false) {
                return misplaced("an aggregate");
            }
            let args = c.args.iter().map(|a| self.expr(a)).collect::<Res<Vec<_>>>()?;
            let order = self.sorts(&c.order)?;
            let filter = c.filter.as_ref().map(|f| self.condition(f)).transpose()?;
            let first = args.first().map_or(UNKNOWN, |a| a.1);
            let wanted = if *name == "string_agg" { 2 } else { usize::from(!c.star) };
            if args.len() != wanted || (c.star && *name != "count") {
                return Err(at_offset(Problem::new("42883", format!("wrong arguments for {name}")), c.at));
            }
            let (arg, ty) = match *name {
                "count" => (first, INT8),
                "array_agg" => (TEXT, array_of(first)),
                "string_agg" => (TEXT, TEXT),
                "bool_and" | "bool_or" | "every" => (BOOL, BOOL),
                "sum" if kind(first) == Kind::Float => (first, first),
                "sum" => (INT8, INT8),
                _ => (TEXT, if matches!(first, UNKNOWN | NAME) { TEXT } else { first }),
            };
            if matches!((*name, kind(first)), ("sum", Kind::Text | Kind::Bool | Kind::Array)) && first != UNKNOWN || (ty == BOOL && *name != "min" && *name != "max" && first != BOOL && first != UNKNOWN) {
                return Err(at_offset(Problem::new("42883", format!("wrong arguments for {name}")), c.at));
            }
            let args = args.into_iter().map(|(e, t)| self.to(e, t, arg)).collect::<Res<_>>()?;
            let scope = self.scope();
            scope.results = true;
            scope.aggs.push(Agg { name, args, distinct: c.distinct, order, filter, float: kind(ty) == Kind::Float });
            return Ok((E::Agg(scope.aggs.len() - 1), ty));
        }
        if c.star || c.distinct || !c.order.is_empty() || c.filter.is_some() {
            return Err(at_offset(Problem::new("42809", format!("{name} is no aggregate")), c.at));
        }
        if let Some(name) = SETS.iter().find(|s| **s == name) {
            if !self.scope().results {
                return misplaced("a function that returns several rows");
            }
            let (args, ty) = self.set(c)?;
            let sets = &mut self.scope().sets;
            sets.push((name, args));
            return Ok((E::Set(sets.len() - 1), ty));
        }
        if c.args.is_empty() && constant(name, self.context).is_some() {
            return self.constant(name, c.at);
        }
        if let ("row_to_json", [Expr::Column(names, _)]) = (name, &c.args[..])
            && let [table] = &names[..]
            && let Some(r) = self.scope().relations.iter().find(|r| r.name == *table)
        {
            let end = r.start + r.columns.len();
            let pairs = r.columns.iter().enumerate().flat_map(|(i, (n, t))| [(E::Const(text(n)), TEXT), (E::Col(0, r.start + i), *t)]);
            let (args, types) = pairs.unzip();
            let scope = self.scope();
            scope.used = scope.used.max(end);
            return Ok((E::Call("row_to_json", args, types), JSON));
        }
        let args = c.args.iter().map(|a| self.expr(a)).collect::<Res<Vec<_>>>()?;
        let mut types: Vec<u32> = args.iter().map(|a| a.1).collect();
        if let Some(name) = ["coalesce", "nullif", "greatest", "least"].iter().find(|n| **n == name) {
            if args.is_empty() || (*name == "nullif" && args.len() != 2) {
                return Err(at_offset(Problem::new("42883", format!("wrong arguments for {name}")), c.at));
            }
            let ty = types.iter().try_fold(UNKNOWN, |ty, t| common(ty, *t)).map_err(|p| at_offset(p, c.at))?;
            let args = args.into_iter().map(|(e, t)| self.to(e, t, ty)).collect::<Res<_>>()?;
            return Ok((E::Call(name, args, types), ty));
        }
        // `substring(text FROM 'pattern')`
        let name = match (name, &args[..]) {
            ("substring", [_, (e, t)]) if kind(*t) == Kind::Text && !matches!(e, E::Const(V::Text(s)) if s.parse::<i32>().is_ok()) => "substring_match",
            _ => name,
        };
        let Some((name, ty, wanted, needed, repeated)) = FUNCTIONS.iter().find(|f| f.0 == name).copied() else {
            return Err(no_such("function", name, "42883", c.at));
        };
        let wrong = || Err(at_offset(Problem::new("42883", format!("wrong arguments for {name}")), c.at));
        if args.len() < needed || (args.len() > wanted.len() && !repeated) {
            return wrong();
        }
        let mut compiled = vec![];
        for (i, (e, t)) in args.into_iter().enumerate() {
            let want = wanted[i.min(wanted.len() - 1)];
            let fits = match want {
                _ if t == UNKNOWN => want != ANY_ARRAY || matches!(e, E::Const(V::Null)),
                ANY => true,
                ANY_ARRAY => kind(t) == Kind::Array,
                _ => kind(t) == kind(want),
            };
            if !fits {
                return wrong();
            }
            types[i] = if t == UNKNOWN && want != ANY { want } else { t };
            compiled.push(if want == ANY_ARRAY { e } else { self.to(e, t, want).map_err(|p| at_offset(p, c.at))? });
        }
        Ok((E::Call(name, compiled, types), ty))
    }
}

fn array_of(ty: u32) -> u32 {
    if ty == RECORD {
        return EXPANDED;
    }
    by_oid(ty).map(|t| t.array).filter(|a| *a != 0 && ty != UNKNOWN).unwrap_or(TEXTS)
}

/// The type of what is either of one or of the other type.
fn common(a: u32, b: u32) -> Res<u32> {
    let numbers = [INT2, INT4, INT8, NUMERIC, FLOAT4, FLOAT8];
    let rank = |t| numbers.iter().position(|n| *n == t);
    Ok(match (a, b) {
        (UNKNOWN, t) | (t, UNKNOWN) => t,
        _ if a == b => a,
        _ => match (rank(a), rank(b)) {
            (Some(i), Some(j)) => numbers[i.max(j)],
            // Numbers that stand for something win over plain ones.
            (Some(_), None) if kind(b) == Kind::Int => b,
            _ if kind(a) == Kind::Text && kind(b) == Kind::Text => if a == b { a } else { TEXT },
            _ if kind(a) == kind(b) => a,
            _ => return fail("42804", format!("{} and {} do not fit together", show_type(a.into(), -1), show_type(b.into(), -1))),
        },
    })
}

/// The column of the result that `e` names, by its number or its name.
fn output(e: &Expr, columns: &[(String, u32)]) -> Res<Option<usize>> {
    Ok(match e {
        Expr::Num(n) => match n.parse::<usize>() {
            Ok(i) if (1..=columns.len()).contains(&i) => Some(i - 1),
            _ => return fail("42P10", format!("there is no column number {n} in the result")),
        },
        Expr::Column(names, _) if names.len() == 1 => columns.iter().position(|(n, _)| *n == names[0]),
        _ => None,
    })
}

fn rename(mut columns: Vec<(String, u32)>, names: &[String]) -> Res<Vec<(String, u32)>> {
    if names.len() > columns.len() {
        return fail("42P10", "more names than columns");
    }
    columns.iter_mut().zip(names).for_each(|(c, n)| c.0.clone_from(n));
    Ok(columns)
}

/// Takes out the comparisons that find the rows of the table that begins at `start` by a key.
fn keys(conditions: Vec<E>, start: usize) -> (Vec<(E, usize)>, Vec<E>) {
    let (mut keys, mut rest) = (vec![], vec![]);
    for c in conditions {
        match c {
            E::Compare(Cmp::Eq, a, b, true) => match (*a, *b) {
                (e, E::Col(0, i)) | (E::Col(0, i), e) if i >= start && width_of(&e).is_some_and(|w| w <= start) => keys.push((e, i - start)),
                (a, b) => rest.push(E::Compare(Cmp::Eq, Box::new(a), Box::new(b), true)),
            },
            c => rest.push(c),
        }
    }
    (keys, rest)
}

/// Each condition is checked as soon as all tables that it needs are there. That is right also after a LEFT JOIN,
/// because later steps change nothing about earlier columns.
fn place(filters: Vec<(E, usize)>, sel: &mut Sel) {
    for (e, used) in filters {
        match sel.steps.iter_mut().find(|s| s.start + s.width >= used) {
            Some(step) if used > 0 => step.filters.push(e),
            _ => sel.first.push(e),
        }
    }
    for step in &mut sel.steps {
        if step.outer.is_none() {
            (step.keys, step.filters) = keys(std::mem::take(&mut step.filters), step.start);
        }
    }
}
