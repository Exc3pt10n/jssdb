//! What a project contains, and reading it from its files.

use crate::area::SHARED;
use crate::lights::Light;
use crate::mqtt::Key;
use crate::rest::{self, Ask, Form, Pages, Request};
use crate::stream::About;
use crate::period::Period;
use crate::source::SHEET;
use crate::allowed::{Domain, Span};
use crate::calendar::{Derived, Part};
use crate::yaml::{self, Node, Value};
use jssdb_types::{DataType, Meaning};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};

/// Something wrong in a file of the project, for people and for an assistant that corrects it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Problem {
    /// Relative to the project, with `/`.
    pub file: String,
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.file, self.line, self.message)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Type {
    pub ty: DataType,
    pub meaning: Meaning,
}

impl Type {
    pub const TEXT: Type = Type { ty: DataType::Utf8, meaning: Meaning::Plain };
    pub const INTEGER: Type = Type { ty: DataType::Int64, meaning: Meaning::Plain };
    pub const FLOAT: Type = Type { ty: DataType::Float64, meaning: Meaning::Plain };
    pub const BOOL: Type = Type { ty: DataType::Bool, meaning: Meaning::Plain };
    pub const DATE: Type = Type { ty: DataType::Int64, meaning: Meaning::Date };
    const NAMES: &str = "text, ganzzahl, gleitkomma, dezimal(Stellen,Nachkommastellen), datum, zeitpunkt oder ja_nein";

    pub fn decimal(scale: u8) -> Type {
        Type { ty: DataType::Int64, meaning: Meaning::Decimal(scale) }
    }
    pub fn parse(s: &str) -> Option<Type> {
        Some(match s {
            "text" => Type::TEXT,
            "ganzzahl" => Type::INTEGER,
            "gleitkomma" => Type::FLOAT,
            "ja_nein" => Type::BOOL,
            "datum" => Type::DATE,
            "zeitpunkt" => Type { ty: DataType::Int64, meaning: Meaning::Timestamp },
            s => {
                let (digits, scale) = s.strip_prefix("dezimal(")?.strip_suffix(')')?.split_once(',')?;
                let meaning = Meaning::decimal(digits.trim().parse().ok()?, scale.trim().parse().ok()?)?;
                Type { ty: DataType::Int64, meaning }
            }
        })
    }
    pub fn name(self) -> String {
        match (self.ty, self.meaning) {
            (_, Meaning::Date) => "datum".into(),
            (_, Meaning::Timestamp) => "zeitpunkt".into(),
            (_, Meaning::Decimal(scale)) => format!("dezimal({},{scale})", 15.max(scale)),
            (DataType::Int64, _) => "ganzzahl".into(),
            (DataType::Float64, _) => "gleitkomma".into(),
            (DataType::Bool, _) => "ja_nein".into(),
            (DataType::Utf8, _) => "text".into(),
        }
    }
    pub fn of(f: &jssdb_types::Field) -> Type {
        Type { ty: f.ty, meaning: f.meaning }
    }
    pub fn field(self, name: &str, nullable: bool) -> jssdb_types::Field {
        jssdb_types::Field::new(name, self.ty, nullable).meaning(self.meaning)
    }
    pub fn is_number(self) -> bool {
        matches!(self.meaning, Meaning::Plain | Meaning::Decimal(_)) && matches!(self.ty, DataType::Int64 | DataType::Float64)
    }
}

/// `Merkmal`: something that values are told apart by, described once for all tables.
#[derive(Clone, Debug, PartialEq)]
pub struct Trait {
    pub ty: Type,
    pub label: String,
    /// `beschreibung`: what it means, and what else people call it. Empty without one.
    pub about: String,
    /// The table that knows more about each value: `Stammdaten`.
    pub master: Option<(String, usize)>,
    /// The column of that table that is shown next to a value.
    pub text: Option<(String, usize)>,
    /// The values it may have. `None` allows all.
    pub allowed: Option<Domain>,
    /// `zeit`: it follows from another one.
    pub derived: Option<Derived>,
    /// `attribut`: it is a column of the `Stammdaten` of another one, under its own name.
    pub attribute: Option<Attribute>,
    /// `nennt`: it keeps the name that a file has for a value of this other one, which is `NOT_KNOWN`
    /// if its `Stammdaten` lack the name.
    pub names: Option<(String, usize)>,
    pub line: usize,
}

/// The key of everything whose name leads to no key, where keys are numbers.
pub const NOT_KNOWN: i64 = -1;

/// Such as the country of the supplier, beside that of the customer.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    /// The `Merkmal` that it says something about.
    pub of: (String, usize),
    /// The column of the `Stammdaten` of `of`. The `Merkmal` of that name says what the values are.
    pub field: (String, usize),
}

/// Columns side by side, such as months, that become rows one below the other.
#[derive(Clone, Debug, PartialEq)]
pub struct Turn {
    /// The field that says which column it was.
    pub field: String,
    /// The field with what stood there.
    pub value: String,
    /// Headings and what each says in `field`.
    pub columns: Vec<(String, jssdb_types::Value)>,
}

/// A source that `Rohdaten` come from, instead of a file in the project.
#[derive(Clone, Debug, PartialEq)]
pub struct Origin {
    pub source: String,
    /// The file with the query for the source, and the query. Empty for files in the cloud.
    pub sql: (String, String),
    /// Load only rows that are new by this column, one of the `felder`. Otherwise the table is a
    /// copy of what the query yields.
    pub since: Option<Since>,
    /// It is a stream of messages, and has no query.
    pub topic: Option<Topic>,
    /// `aenderungen_von`: a table of the source that is followed through its log. There is no query either.
    pub log: Option<String>,
    /// `abruf`: what to ask a REST service for. It has a topic too, named like the path.
    pub request: Option<Request>,
}

/// `thema` of a stream, or `entitaet` or `abruf` of a service.
#[derive(Clone, Debug, PartialEq)]
pub struct Topic {
    pub name: String,
    /// `zeilen_aus`: the list in a message whose entries are the rows.
    pub list: Option<String>,
    /// Rows of a service that also tells what has changed since.
    pub service: bool,
}

impl Origin {
    /// Whether it tells what happened one after the other, so that several rows can be about the same thing.
    pub fn is_stream(&self) -> bool {
        self.topic.is_some() || self.log.is_some()
    }

    /// What the model calls the part of the source.
    pub fn word(&self) -> &'static str {
        match &self.topic {
            _ if self.request.is_some() => "abruf",
            Some(t) if t.service => "entitaet",
            Some(_) => "thema",
            None => "abfrage",
        }
    }

    pub fn title(&self, topic: &Topic) -> String {
        let what = match self.word() {
            "abruf" => "Abruf",
            "entitaet" => "Entität",
            _ => "Thema",
        };
        format!("{what} '{}'", topic.name)
    }

    /// Whether it can be asked for what is new, without looking at everything.
    pub fn is_quick(&self) -> bool {
        // Each question to a service makes work for the system behind it.
        self.since.is_some() && self.request.is_none() || self.log.is_some() || self.topic.as_ref().is_some_and(|t| !t.service)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Since {
    pub field: String,
    /// How far to go back behind the last known value: in numbers, days or minutes.
    pub overlap: u32,
}

/// How a new value of a `Bestand` meets the old one with the same key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Update {
    Overwrite,
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fold {
    Average,
    Max,
    Min,
    /// The value of the last day, for example.
    Last,
    Sum,
    /// How many different values a `Merkmal` has where there is a figure at all.
    Distinct,
}

/// `zusammenfassen`: how a `Kennzahl` becomes one value for several rows, other than by a sum.
#[derive(Clone, Debug, PartialEq)]
pub struct Total {
    pub fold: Fold,
    /// The `Merkmal` that it goes over, such as the day. Everything else is summed before.
    pub over: Option<(String, usize)>,
}

impl Total {
    /// Whether all rows simply add up.
    pub fn is_sum(&self) -> bool {
        self.fold == Fold::Sum && self.over.is_none()
    }
}

/// A column of a delivered file, or a `Kennzahl`.
#[derive(Clone, Debug, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: Type,
    pub line: usize,
    /// The heading in the file; only for `Rohdaten`.
    pub heading: String,
    /// The value is what the `*` in the name of the file stands for; only for `Rohdaten`.
    pub from_name: bool,
    /// Which `*` it is, counted from 0. Only names in the cloud can have several.
    pub star: usize,
    /// `aus_nachricht`: something about the message instead of a part of it; only for streams.
    pub message: Option<About>,
    /// What people read instead of the name; empty without one.
    pub label: String,
    /// As that of a `Merkmal`.
    pub about: String,
    pub update: Update,
    pub unit: Option<String>,
    /// The `Merkmal` that says the unit, if rows have different ones.
    pub unit_of: Option<(String, usize)>,
    pub total: Option<Total>,
    /// How many decimal places people see. The value itself keeps all of them.
    pub places: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `rohdaten`: every delivery as it came.
    Raw,
    /// `bestand`: one row per key.
    State,
    /// `bewegungen`: all rows, without a key.
    Movements,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Table {
    pub kind: Kind,
    pub about: String,
    pub line: usize,
    /// `Rohdaten`: the file and how it is written.
    pub format: crate::csv::Format,
    pub file: String,
    pub part: crate::source::Part,
    pub turn: Option<Turn>,
    /// `Rohdaten` from a database, a stream or the cloud. Only for the cloud there is a `file`, which is there and not
    /// in the project.
    pub origin: Option<Origin>,
    /// Columns of the file, or the `Kennzahlen`.
    pub fields: Vec<Field>,
    /// Names of `Merkmale`: the key, or all of them for `Bewegungen`.
    pub key: Vec<(String, usize)>,
    /// More `Merkmale` that depend on the key.
    pub attributes: Vec<(String, usize)>,
    /// `Rohdaten` from files: every delivery has everything, so the last one replaces those before it.
    pub whole: bool,
    /// `Rohdaten`: rows with wrong values are set aside instead of stopping the run.
    pub sort_out: bool,
    /// Without a change for longer than this its data are too old.
    pub max_age: Option<MaxAge>,
    /// What must hold for each row.
    pub rules: Vec<Rule>,
    /// The file with the query that fills the table, and the query.
    pub sql: (String, String),
    /// Rows count only from one day to another.
    pub valid: Option<Validity>,
    /// `Bestand`: the column of the query by which the last of several rows with one key counts.
    pub order: Option<(String, usize)>,
    /// `Bestand`: the column of the query that says that a key is gone.
    pub deleted: Option<(String, usize)>,
}

/// The columns with the first and the last day on which a row counts. No last day means forever.
#[derive(Clone, Debug, PartialEq)]
pub struct Validity {
    pub from: (String, usize),
    pub to: (String, usize),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    pub name: String,
    /// An SQL condition on the columns of the table. Rows for which it is false break the rule.
    pub condition: String,
    /// Report broken rows and go on, instead of stopping the run.
    pub warn: bool,
    pub line: usize,
}

/// `Sicht`: tables one below the other, or a query over them. Stores nothing.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    pub tables: Vec<(String, usize)>,
    pub query: Option<ViewQuery>,
    pub line: usize,
}

/// A view that is computed whenever somebody looks, from the rows that count on that day.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewQuery {
    /// The file with the query, and the query.
    pub sql: (String, String),
    pub traits: Vec<(String, usize)>,
    pub measures: Vec<Field>,
}

/// How far apart the days of a course are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Month,
    Quarter,
    Year,
}

/// `Verlauf`: the same report for several days, which stand in the columns.
#[derive(Clone, Debug, PartialEq)]
pub struct Course {
    pub pace: Pace,
    pub count: u32,
    pub line: usize,
}

impl Course {
    /// What the columns are called, in place of a `Merkmal`.
    pub const DAY: &str = "stichtag";
    pub const MAX: u32 = 120;

    /// The last day of each month, quarter or year before `day`, and `day` itself.
    pub fn days(&self, day: i64) -> Vec<i64> {
        let months = match self.pace { Pace::Month => 1, Pace::Quarter => 3, Pace::Year => 12 };
        let mut out = vec![day];
        let mut at = day;
        while out.len() < self.count as usize {
            // The day before the period that `at` is in.
            let text = jssdb_types::time::format_date(at);
            let mut parts = text.rsplitn(3, '-').skip(1);
            let month: u32 = parts.next().and_then(|m| m.parse().ok()).unwrap_or(1);
            let first = (month - 1) / months * months + 1;
            let Some(start) = parts.next().and_then(|y| jssdb_types::time::parse_date(&format!("{y}-{first:02}-01"))) else { break };
            at = start - 1;
            out.push(at);
        }
        out.reverse();
        out
    }
}

/// Part of a hierarchy, with its line in the file.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A value of the `Merkmal`, as somebody wrote it.
    Value(String, usize),
    Node { name: String, label: String, items: Vec<Item>, line: usize },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Items(Vec<Item>),
    /// A `Bestand` with the columns `knoten` and `eltern`.
    Table((String, usize)),
}

/// `Hierarchie`: nodes above the values of a `Merkmal`, in any depth.
#[derive(Clone, Debug, PartialEq)]
pub struct Hierarchy {
    pub of: (String, usize),
    pub label: String,
    pub source: Source,
    pub line: usize,
}

/// `Struktur`: lines in an order of their own, each with its rows or a formula.
#[derive(Clone, Debug, PartialEq)]
pub struct Structure {
    pub label: String,
    /// The rows that it is about. The others are left out.
    pub scope: Vec<(String, usize, Limit)>,
    /// The `Merkmal` whose values stand below each line.
    pub detail: Option<(String, usize)>,
    pub lines: Vec<Line>,
    pub line: usize,
}

/// A line of a structure.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub name: String,
    pub label: String,
    pub what: Selected,
    pub look: crate::structure::Look,
    /// In the file.
    pub at: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Selected {
    /// All conditions of one of these must hold. `reversed` turns the sign.
    Rows { any: Vec<Vec<(String, usize, Limit)>>, reversed: bool },
    /// From the lines above.
    Computed(crate::formula::Expr),
}

/// `Kurse`: a table that says how much one unit is in another.
#[derive(Clone, Debug, PartialEq)]
pub struct Rates {
    /// The `Merkmal` with the units.
    pub of: (String, usize),
    pub table: (String, usize),
    /// Columns of the table: one unit of `from` is `factor` units of `to`.
    pub from: (String, usize),
    pub to: (String, usize),
    pub factor: (String, usize),
    /// Since when a rate holds, until the next one.
    pub since: Option<(String, usize)>,
    /// Which rates of the table count, each time one value of a key.
    pub only: Vec<(String, usize, Limit)>,
    pub line: usize,
}

impl Rates {
    /// Other keys of the table, such as a material. A row needs the rate with the same values.
    pub fn same<'a>(&'a self, p: &'a Project) -> Vec<&'a str> {
        let own = |k: &str| k == self.from.0 || k == self.to.0 || self.since.as_ref().is_some_and(|s| s.0 == k) || self.only.iter().any(|o| o.0 == k);
        p.tables.get(&self.table.0).into_iter().flat_map(|t| &t.key).map(|(k, _)| k.as_str()).filter(|k| !own(k)).collect()
    }
}

/// What a report converts its `Kennzahlen` to.
#[derive(Clone, Debug, PartialEq)]
pub struct Convert {
    pub rates: (String, usize),
    /// The first one, unless a reader chooses another.
    pub to: Vec<(String, usize)>,
    /// The `Merkmal` with the time of the rate.
    pub at: Option<(String, usize)>,
    /// Other rates for what is planned.
    pub plan: Option<(String, usize)>,
}

/// A planning, its line, and the versions of it that a report shows.
pub type Beside = (String, usize, Vec<(String, usize)>);

/// How the sums of a report are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Chart {
    Lines,
    Columns,
    Bars,
}

impl Chart {
    pub const ALL: [(&'static str, Chart); 3] = [("linien", Chart::Lines), ("saeulen", Chart::Columns), ("balken", Chart::Bars)];

    pub fn name(self) -> &'static str {
        Chart::ALL.iter().find(|(_, c)| *c == self).map_or("", |(n, _)| n)
    }
}

/// What a tile shows of its report.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Show {
    /// The chart of the report, or its table.
    Usual,
    Chart(Chart),
    Table,
    /// Only the sums of everything.
    Total,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub report: (String, usize),
    /// In place of the title of the report.
    pub title: Option<String>,
    pub show: Show,
    /// As wide as the page.
    pub wide: bool,
    /// Hold for this tile, beside those of its report.
    pub filters: Vec<(String, usize, Limit)>,
}

impl Tile {
    /// The chart that it draws of its report `r`, if any.
    pub fn chart(&self, r: &Report) -> Option<Chart> {
        match self.show {
            Show::Chart(c) => Some(c),
            Show::Usual => r.chart,
            Show::Table | Show::Total => None,
        }
    }
}

/// Several reports on one page.
#[derive(Clone, Debug, PartialEq)]
pub struct Overview {
    pub title: String,
    pub tiles: Vec<Tile>,
    /// `Merkmale` by which readers filter all tiles at once.
    pub filters: Vec<(String, usize)>,
    /// Whether readers choose the day of all tiles.
    pub any_day: bool,
    pub line: usize,
}

/// Rows in the order of a `Kennzahl`.
#[derive(Clone, Debug, PartialEq)]
pub struct Sort {
    /// As in the heading of a column, so also `menge plan`.
    pub by: String,
    /// The one that counts of a structure in the columns.
    pub across: Option<String>,
    pub descending: bool,
    /// How many values of the first `Merkmal` are shown. The others become one row.
    pub most: Option<usize>,
    pub line: usize,
}

impl Sort {
    /// More would not be a selection.
    pub const MAX: usize = 1000;
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub title: String,
    pub about: String,
    /// More `Merkmale` that readers may put into rows or columns.
    pub more: Vec<(String, usize)>,
    /// Which rows count, by `Merkmal`. All conditions must hold.
    pub filters: Vec<(String, usize, Limit)>,
    pub chart: Option<Chart>,
    /// The `Kennzahlen` that charts show, or all.
    pub drawn: Vec<(String, usize)>,
    /// Behind the `Kennzahlen`. Each may use those before it.
    pub computed: Vec<Computed>,
    pub view: (String, usize),
    pub rows: Vec<(String, usize)>,
    pub column: Option<(String, usize)>,
    pub measures: Vec<(String, usize)>,
    /// Sums for each value of the outer `Merkmale`, and one of everything.
    pub subtotals: bool,
    pub sort: Option<Sort>,
    /// The day for which rows and `Stammdaten` that change over time are looked up, or today.
    pub day: Option<i64>,
    /// Whether readers can choose another day.
    pub any_day: bool,
    /// Several days across, while `column` is `Course::DAY`.
    pub course: Option<Course>,
    /// Plannings with the versions whose values stand beside their `Kennzahl`.
    pub plans: Vec<Beside>,
    /// Whether `ist` minus plan stands beside each of them.
    pub deviation: bool,
    pub convert: Option<Convert>,
    /// Whether a reader has chosen another unit than the first one of `convert`.
    pub other_unit: bool,
    /// Limits for `Kennzahlen` and computed figures.
    pub lights: Vec<(String, Light)>,
    /// `Merkmale` of the single rows that readers see behind a number. Without any they see none.
    pub documents: Vec<(String, usize)>,
    pub line: usize,
}

/// Who can approve a version that was submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Anybody,
    /// Not the person who submitted it.
    FourEyes,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Planning {
    pub title: String,
    pub view: (String, usize),
    pub traits: Vec<(String, usize)>,
    pub measure: (String, usize),
    /// Those that can be written. `ist` always exists and never can.
    pub versions: Vec<(String, usize)>,
    /// Versions that hold only what differs from another one, which stands before them.
    pub scenarios: Vec<(String, String)>,
    /// Which values of `Merkmale` it is about. All others are neither shown nor planned.
    pub filters: Vec<(String, usize, Limit)>,
    /// Whether versions are submitted and approved.
    pub approval: Option<Approval>,
    /// Nodes above the values of one of the `Merkmale`, each with its sum.
    pub hierarchy: Option<(String, usize)>,
    /// Lines of a structure instead, with their sums and what is computed from these. Its `umfang`
    /// is part of `filters`.
    pub structure: Option<(String, usize)>,
    /// The values of the last `Merkmal` that the form shows.
    pub shown: Option<(Span, usize)>,
    /// Those that can be planned, if not all that are shown.
    pub open: Option<(Span, usize)>,
    /// `Merkmale` of before over which entries may be added up.
    pub dropped: Vec<(String, usize)>,
    /// What entries from before a `Merkmal` was there get for it.
    pub earlier: Vec<(String, usize, jssdb_types::Value)>,
    /// Nobody sees it or enters anything. What was entered stays, also in the reports that show it.
    pub off: bool,
    /// Whether values can be foreseen from `ist`, and for which series.
    pub foresight: Option<crate::outlook::Foresight>,
    pub line: usize,
}

/// A `Kennzahl` that a report computes from the sums it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    pub name: String,
    pub label: String,
    pub unit: Option<String>,
    /// Decimal places, for formulas.
    pub places: u8,
    /// Whether the model names them, so that people want to see them.
    pub exact: bool,
    pub how: How,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum How {
    Formula(crate::formula::Expr),
    /// The sum of a `Kennzahl` up to here.
    Running(String),
    /// A `Kennzahl` in percent of what it is in a line of the structure.
    Share { of: String, line: String },
}

/// Which values of a `Merkmal` count.
#[derive(Clone, Debug, PartialEq)]
pub enum Limit {
    /// These, written as in a delivery. `NOTHING` stands for rows without a value.
    Values(Vec<(String, usize)>),
    /// All but these, so also what comes later. Rows without a value count unless `NOTHING` is one of them.
    Except(Vec<(String, usize)>),
    /// From one to another, both included.
    Range(Option<(String, usize)>, Option<(String, usize)>),
    /// `zeitraum`: a range that moves with the key date.
    Period(Period),
}

impl Limit {
    /// As the page sends it.
    pub fn sent(&self) -> Vec<(&'static str, String)> {
        let end = |name, end: &Option<(String, usize)>| end.as_ref().map(|e| (name, e.0.clone()));
        match self {
            Limit::Values(all) => all.iter().map(|v| ("wert", v.0.clone())).collect(),
            Limit::Except(all) => all.iter().map(|v| ("ausser", v.0.clone())).collect(),
            Limit::Range(from, to) => end("von", from).into_iter().chain(end("bis", to)).collect(),
            Limit::Period(p) => {
                let number = |name, n: i64, usual| (n != usual).then(|| (name, n.to_string()));
                let so_far = p.so_far.then(|| ("bis", Period::DAY.to_string()));
                std::iter::once(("zeitraum", p.of.0.clone())).chain(so_far).chain(number("vor", p.back, 0)).chain(number("letzte", p.count, 1)).collect()
            }
        }
    }

    pub const NOTHING: &str = "(leer)";

    /// Whether it lets a value of a `Merkmal` through, the same as `limit_sql` says. `None` stands
    /// for none.
    pub fn has(&self, v: Option<&jssdb_types::Value>, ty: Type) -> bool {
        let meant = |(text, _): &(String, usize)| crate::access::value(text, ty);
        let named = |all: &[(String, usize)]| all.iter().any(|one| if one.0 == Limit::NOTHING { v.is_none() } else { v.is_some() && meant(one).as_ref() == v });
        match self {
            Limit::Values(all) => named(all),
            Limit::Except(all) => !named(all),
            Limit::Range(from, to) => {
                let Some(v) = v else { return false };
                let meets = |end: &Option<(String, usize)>, not| end.as_ref().is_none_or(|e| meant(e).is_some_and(|e| crate::report::compare(v, &e) != not));
                meets(from, std::cmp::Ordering::Less) && meets(to, std::cmp::Ordering::Greater)
            }
            // `check` allows it in reports only, which leave this to SQL.
            Limit::Period(_) => false,
        }
    }
}

/// Something that computes new values for a planning: a query and what the user types for it.
#[derive(Clone, Debug, PartialEq)]
pub struct Function {
    pub planning: (String, usize),
    pub label: String,
    pub inputs: Vec<Input>,
    /// The file with the query, and the query.
    pub sql: (String, String),
    pub line: usize,
}

/// Stands as `:name` in the query of a function.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub name: String,
    pub label: String,
    pub ty: Type,
    /// What the field shows before anybody types: the text of the model, and its value.
    pub default: Option<(String, jssdb_types::Value)>,
}

/// The reports or plannings of a role.
#[derive(Clone, Debug, PartialEq)]
pub enum Selection {
    All(usize),
    /// What remains of all of them, for an area or because of `werte`.
    Every(usize, Vec<String>),
    These(Vec<(String, usize)>),
}

impl Selection {
    /// What is written in a file for all of them.
    pub const ALL: &str = "alle";

    pub fn has(&self, name: &str) -> bool {
        match self {
            Selection::All(_) => true,
            Selection::Every(_, names) => names.iter().any(|n| n == name),
            Selection::These(names) => names.iter().any(|(n, _)| n == name),
        }
    }
}

/// A `Merkmal` or a hierarchy with the values or nodes that are allowed.
type Allowed = (String, Grant);

#[derive(Clone, Debug, PartialEq)]
pub enum Grant {
    These(Vec<(String, usize)>),
    /// Each user gets those that stand beside their name in a table.
    Table((String, usize)),
}

impl Grant {
    /// The column of the table with the names of the users.
    pub const USER: &str = "nutzer";
}

/// `Rolle`: what its members may see and do.
#[derive(Clone, Debug, PartialEq)]
pub struct Role {
    pub reports: Selection,
    /// To see and to change.
    pub plannings: Selection,
    /// Plannings to see only.
    pub views: Selection,
    /// `Kennzahlen` that they do not see anywhere, nor what is computed from them.
    pub hidden: Vec<(String, usize)>,
    /// Only rows with one of these values, for each of the `Merkmale`. All rows if empty.
    pub values: Vec<Allowed>,
    /// To load data and to read what went wrong with it.
    pub load: bool,
    /// To lock and unlock the plannings that they see completely.
    pub lock: bool,
    /// Whether they may approve plannings.
    pub approve: bool,
    /// Whether they may fetch test data, in which everything is protected as the model says.
    pub test_data: bool,
    /// The `Rohdaten` for which they may send files.
    pub uploads: Selection,
    /// What `alle` leaves out because it lacks a `Merkmal` of `values`: what it is, its name, the `Merkmal` and the line.
    pub left_out: Vec<(&'static str, String, String, usize)>,
    pub line: usize,
}

/// How long a table may stay as it is.
#[derive(Clone, Debug, PartialEq)]
pub struct MaxAge {
    pub minutes: u32,
    /// As it is written in the model.
    pub text: String,
}

impl MaxAge {
    /// Whether it is over for a table that `last` has changed.
    pub fn is_over(&self, last: &crate::steps::Step, now: i64) -> bool {
        last.end() + i64::from(self.minutes) * 60_000_000 < now
    }

    fn read(text: String) -> Option<MaxAge> {
        let (n, unit) = text.split_once(' ')?;
        let factor = match unit.trim() {
            "Minute" | "Minuten" => 1,
            "Stunde" | "Stunden" => 60,
            "Tag" | "Tage" => 1440,
            _ => return None,
        };
        let minutes = n.parse::<u32>().ok()?.checked_mul(factor).filter(|m| (5..=525_600).contains(m))?;
        Some(MaxAge { minutes, text })
    }
}

/// When runs start by themselves while the platform is running, see `start.rs`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Schedule {
    /// Hour and minute on the clock of the computer.
    pub daily: Vec<(i8, i8)>,
    /// On which days of the week `daily` holds, Monday is 1. Empty: on all.
    pub weekdays: Vec<i8>,
    /// On which days of the month instead, `LAST_DAY` for the last one.
    pub month_days: Vec<i8>,
    /// Minutes from one run to the next.
    pub every: Option<u32>,
    /// Seconds from the end of one look for new rows to the next, with the line that says so.
    pub quick: Option<(u32, usize)>,
    /// New files start a run, with the line that says so.
    pub file: Option<(Arrival, usize)>,
    /// Areas that have to be loaded anew before this one starts by itself.
    pub after: Vec<(String, usize)>,
    /// What happens after a failure.
    pub again: Option<Again>,
    pub line: usize,
}

/// In `Schedule::month_days`.
pub const LAST_DAY: i8 = 0;
/// The days of the week, Monday first.
pub const WEEKDAYS: [&str; 7] = ["mo", "di", "mi", "do", "fr", "sa", "so"];

#[derive(Clone, Debug, PartialEq)]
pub enum Arrival {
    /// A new or changed file of any table.
    Any,
    /// This file, which whoever delivers the others writes last.
    Mark(String),
}

/// Runs that start by themselves and fail are tried so many times more, so many minutes after the last failure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Again {
    pub most: u32,
    pub minutes: u32,
}

impl Schedule {
    /// Whether anything starts a run besides the end of another one.
    pub fn has_trigger(&self) -> bool {
        !self.daily.is_empty() || self.every.is_some() || self.file.is_some()
    }

    /// Whether it starts runs that load more than new rows.
    pub fn starts_runs(&self) -> bool {
        self.has_trigger() || !self.after.is_empty()
    }
}

/// What happens to a column before it leaves the server as test data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Guard {
    /// Something else in its place, the same for equal values in all tables.
    Replace,
    /// A number of about the same size, in a scale that nobody is told.
    Blur,
    /// Only the year of a day remains.
    Year,
    Empty,
    /// As it is.
    Open,
}

impl Guard {
    pub const ALL: [(&'static str, Guard); 5] =
        [("ersetzen", Guard::Replace), ("verfaelschen", Guard::Blur), ("jahr", Guard::Year), ("leer", Guard::Empty), ("offen", Guard::Open)];

    /// Whether it makes sense for a type.
    pub fn suits(self, ty: Type) -> bool {
        match self {
            Guard::Replace => ty == Type::TEXT || ty == Type::INTEGER,
            Guard::Blur => ty.is_number(),
            Guard::Year => ty == Type::TEXT || ty == Type::INTEGER || matches!(ty.meaning, Meaning::Date | Meaning::Timestamp),
            Guard::Empty | Guard::Open => true,
        }
    }
}

/// `testdaten.yaml`: how data are protected that leave the server for development, and how many.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TestRules {
    /// Rows for each table.
    pub most: Option<usize>,
    /// Percent of the values of a `Merkmal` or column whose rows come along.
    pub share: Vec<(String, u32, usize)>,
    /// By `Merkmal` or column, in all `Rohdaten`.
    pub fields: Vec<(String, Guard, usize)>,
    pub tables: Vec<TestTable>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TestTable {
    pub name: String,
    pub line: usize,
    /// It comes without rows.
    pub without: bool,
    pub fields: Vec<(String, Guard, usize)>,
}

impl TestRules {
    pub const FILE: &str = "testdaten.yaml";
    pub const MOST: usize = 1_000_000;
}

/// Columns of the table that keeps what was planned, besides the `Merkmale`.
pub struct Journal;

impl Planning {
    /// How many of the `Merkmale` make a row. The last one runs across, unless it is the only one.
    pub fn down(&self) -> usize {
        self.traits.len().saturating_sub(1).max(1).min(self.traits.len())
    }

    /// Whether the form shows the column of these values.
    pub fn shows(&self, key: &[jssdb_types::Value]) -> bool {
        self.shown.as_ref().is_none_or(|(s, _)| key.last().is_some_and(|v| s.has(v)))
    }

    /// The values of the last `Merkmal` that can be planned. `None` stands for all.
    pub fn open(&self) -> Option<&Span> {
        self.open.as_ref().or(self.shown.as_ref()).map(|(s, _)| s)
    }

    /// Everything that one can write to.
    pub fn writable(&self) -> impl Iterator<Item = &str> {
        self.versions.iter().map(|(v, _)| v.as_str()).chain(self.scenarios.iter().map(|(s, _)| s.as_str()))
    }

    /// The versions whose differences add up to this one.
    pub fn layers<'a>(&'a self, version: &'a str) -> Vec<&'a str> {
        let mut out = vec![version];
        // A base always stands before what builds on it.
        for (name, base) in self.scenarios.iter().rev() {
            if out.last() == Some(&name.as_str()) {
                out.push(base);
            }
        }
        out
    }
}

impl Journal {
    pub const VERSION: &str = "version";
    pub const DIFFERENCE: &str = "differenz";
    pub const USER: &str = "nutzer";
    pub const TIME: &str = "zeit";

    pub fn table(planning: &str) -> String {
        format!("{planning}_journal")
    }
}

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub root: PathBuf,
    pub traits: BTreeMap<String, Trait>,
    pub tables: BTreeMap<String, Table>,
    pub views: BTreeMap<String, View>,
    pub hierarchies: BTreeMap<String, Hierarchy>,
    pub structures: BTreeMap<String, Structure>,
    pub rates: BTreeMap<String, Rates>,
    pub reports: BTreeMap<String, Report>,
    pub overviews: BTreeMap<String, Overview>,
    pub plannings: BTreeMap<String, Planning>,
    pub functions: BTreeMap<String, Function>,
    pub roles: BTreeMap<String, Role>,
    /// For runs of the whole project.
    pub schedule: Option<Schedule>,
    /// The same for what belongs to no area.
    pub shared_schedule: Option<Schedule>,
    pub test_data: TestRules,
    /// The colours of the pages, one of `COLOURS`.
    pub colours: Option<&'static str>,
    pub areas: BTreeMap<String, Area>,
    /// The area of each part that has one, by folder and name, with the line that says so.
    pub belongs: Belongs,
    /// Files with data that take part before they are in their place, with where they are.
    pub brought: BTreeMap<String, PathBuf>,
}

pub type Belongs = BTreeMap<(String, String), (String, usize)>;

/// A subject with tables and reports of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct Area {
    pub label: String,
    pub about: String,
    /// What other areas may use.
    pub released: Vec<(String, usize)>,
    /// When its own sources are loaded, besides the runs of the whole project.
    pub schedule: Option<Schedule>,
    pub line: usize,
}

impl Project {
    /// Whether this stands for a tree or for lines of its own in place of a `Merkmal`.
    pub fn arranges(&self, name: &str) -> bool {
        self.hierarchies.contains_key(name) || self.structures.contains_key(name)
    }

    /// The structure in the rows of a report, with its place.
    pub fn structure(&self, r: &Report) -> Option<(usize, &Structure)> {
        r.rows.iter().enumerate().find_map(|(i, (t, _))| Some((i, self.structures.get(t)?)))
    }

    /// The `Merkmal` that a hierarchy is about, or the name itself.
    pub fn base<'a>(&'a self, name: &'a str) -> &'a str {
        self.hierarchies.get(name).map_or(name, |h| &h.of.0)
    }

    /// The topics that tables read.
    pub fn streams(&self) -> BTreeSet<Key> {
        let of = |(name, t): (&String, &Table)| {
            let o = t.origin.as_ref()?;
            Some(Key { table: name.clone(), source: o.source.clone(), topic: o.topic.as_ref()?.name.clone() })
        };
        self.tables.iter().filter_map(of).collect()
    }

    /// The `Kennzahlen` of a view, as each of its tables describes them.
    pub fn view_measures(&self, view: &str) -> Vec<&Field> {
        let Some(v) = self.views.get(view) else { return Vec::new() };
        let of_tables = v.tables.iter().filter_map(|(t, _)| self.tables.get(t)).flat_map(|t| &t.fields);
        of_tables.chain(v.query.iter().flat_map(|q| &q.measures)).collect()
    }

    /// Whether two `Kennzahlen` of a view come from the same rows, so that a value of one says that the
    /// other one was looked for, too.
    pub fn together(&self, view: &str, a: &str, b: &str) -> bool {
        let both = |fields: &[Field]| [a, b].iter().all(|n| fields.iter().any(|f| f.name == *n));
        let Some(v) = self.views.get(view) else { return false };
        v.tables.iter().filter_map(|(t, _)| self.tables.get(t)).any(|t| both(&t.fields)) || v.query.iter().any(|q| both(&q.measures))
    }

    /// The `Merkmal` whose values and `Stammdaten` this one shares because of `attribut`, or the name itself.
    pub fn refers<'a>(&'a self, name: &'a str) -> &'a str {
        let next = |n: &&'a str| self.traits.get(*n)?.attribute.as_ref().map(|a| a.field.0.as_str());
        // Files can go round in a circle.
        std::iter::successors(Some(name), next).take(10).last().unwrap_or(name)
    }
}

/// Lower-case ASCII letters, digits and underscores, starting with a letter.
pub fn is_name(s: &str) -> bool {
    s.len() <= 60
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The candidate that is closest to `name`, if it may be a slip of the pen.
pub fn similar<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let distance = |other: &str| {
        let other: Vec<char> = other.chars().collect();
        let mut row: Vec<usize> = (0..=other.len()).collect();
        for (i, a) in name.chars().enumerate() {
            let mut before = row[0];
            row[0] = i + 1;
            for (j, b) in other.iter().enumerate() {
                let new = (before + usize::from(a != *b)).min(row[j] + 1).min(row[j + 1] + 1);
                before = std::mem::replace(&mut row[j + 1], new);
            }
        }
        row[other.len()]
    };
    let best = candidates.into_iter().map(|c| (distance(c), c)).min()?;
    (best.0 <= 2.max(name.chars().count() / 4)).then_some(best.1)
}

/// The end of a sentence that names something unknown: `", meinst du 'x'?"` or `"."`.
pub fn hint<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> String {
    let all: Vec<&str> = candidates.into_iter().collect();
    let other = || all.iter().copied().find(|c| crate::meaning::same_sense(name, c));
    similar(name, all.iter().copied()).or_else(other).map_or(".".into(), |s| format!(", meinst du '{s}'?"))
}

/// One YAML file being read. Collects problems instead of stopping at the first.
struct Reader<'a> {
    file: String,
    entries: Vec<(String, Node)>,
    line: usize,
    problems: &'a mut Vec<Problem>,
}

impl Reader<'_> {
    fn problem(&mut self, line: usize, message: impl Into<String>) {
        self.problems.push(Problem { file: self.file.clone(), line, message: message.into() });
    }

    /// Report all keys that nobody asks for.
    fn only(&mut self, known: &[&str]) {
        for (key, line) in self.entries.iter().map(|(k, n)| (k.clone(), n.line)).collect::<Vec<_>>() {
            if !known.contains(&key.as_str()) {
                let hint = hint(&key, known.iter().copied());
                self.problem(line, format!("unbekannte Angabe '{key}'{hint} Erlaubt sind: {}", known.join(", ")));
            }
        }
    }

    fn get(&self, key: &str) -> Option<Node> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, n)| n.clone())
    }

    /// When the runs of an area start, if it says anything about that.
    fn area_times(&mut self) -> Option<Schedule> {
        if !AREA_TIMES.iter().any(|k| self.get(k).is_some()) {
            return None;
        }
        let mut s = self.times();
        s.after = self.list("nach");
        if !s.starts_runs() {
            self.problem(s.line, "nichts startet einen Lauf. Dafür braucht es 'taeglich', 'alle_minuten', 'bei_datei' oder 'nach'");
        }
        Some(s)
    }

    /// What schedules of the whole project and of areas have in common.
    fn times(&mut self) -> Schedule {
        let mut s = Schedule { line: self.line, ..Schedule::default() };
        for (text, line) in self.list("taeglich") {
            let time = text.split_once(':').and_then(|(h, m)| Some((h.parse().ok()?, m.parse().ok()?)));
            match time {
                Some((h @ 0..=23, m @ 0..=59)) => s.daily.push((h, m)),
                _ => self.problem(line, format!("'{text}' ist keine Uhrzeit wie \"06:30\"")),
            }
        }
        if let Some((text, line)) = self.text("alle_minuten") {
            s.every = text.parse().ok().filter(|m| (1..=10_080).contains(m));
            if s.every.is_none() {
                self.problem(line, "'alle_minuten' muss eine Zahl von 1 bis 10080 sein");
            }
        }
        for (text, line) in self.list("wochentage") {
            match WEEKDAYS.iter().position(|d| *d == text.to_lowercase()) {
                Some(d) => s.weekdays.push(d as i8 + 1),
                None => self.problem(line, format!("'{text}' ist kein Wochentag. Erlaubt sind: {}", WEEKDAYS.join(", "))),
            }
        }
        for (text, line) in self.list("monatstage") {
            match text.parse() {
                Ok(d @ 1..=28) => s.month_days.push(d),
                _ if text == "letzter" => s.month_days.push(LAST_DAY),
                _ => self.problem(line, format!("'{text}' gibt es nicht in jedem Monat. Erlaubt sind 1 bis 28 und letzter")),
            }
        }
        let days: Vec<usize> = ["wochentage", "monatstage"].iter().filter_map(|k| self.get(k)).map(|n| n.line).collect();
        if let Some(line) = days.first().filter(|_| self.get("taeglich").is_none()) {
            self.problem(*line, "'wochentage' und 'monatstage' gelten für die Uhrzeiten in 'taeglich', und das fehlt");
        } else if let [_, line] = days[..] {
            self.problem(line, "nimm entweder 'wochentage' oder 'monatstage'");
        }
        if let Some((text, line)) = self.text("bei_datei") {
            s.file = match text.as_str() {
                "ja" => Some(Arrival::Any),
                "nein" => None,
                _ if text.contains('*') => {
                    self.problem(line, "'bei_datei' ist ja oder eine einzelne Datei ohne *, etwa daten/fertig.txt");
                    None
                }
                _ => inside(self, text, line).map(Arrival::Mark),
            }.map(|a| (a, line));
        }
        if let Some(Node { line, value }) = self.get("wiederholen") {
            let entries = match value {
                Value::Map(entries) => entries,
                _ => Vec::new(),
            };
            let mut r = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            r.only(&["hoechstens", "nach_minuten"]);
            let mut number = |key: &str, most: u32| r.text(key)?.0.parse().ok().filter(|n| (1..=most).contains(n));
            s.again = number("hoechstens", 10).zip(number("nach_minuten", 60)).map(|(most, minutes)| Again { most, minutes });
            if s.again.is_none() {
                self.problem(line, "'wiederholen' muss so aussehen: {hoechstens: 3, nach_minuten: 5}, mit höchstens 10 Versuchen und 60 Minuten");
            }
        }
        s
    }

    /// What something means, in the words of people.
    fn about(&mut self) -> String {
        self.text("beschreibung").map_or(String::new(), |t| t.0)
    }

    /// A map, or nothing if the key is missing.
    fn entries_of(&mut self, key: &str, with: &str) -> Vec<(String, Node)> {
        match self.get(key) {
            None => Vec::new(),
            Some(Node { value: Value::Map(entries), .. }) => entries,
            Some(n) => {
                self.problem(n.line, format!("'{key}' muss {with} enthalten"));
                Vec::new()
            }
        }
    }

    /// Columns with what happens to them in test data.
    fn guards(&mut self, key: &str) -> Vec<(String, Guard, usize)> {
        let mut out = Vec::new();
        for (name, node) in self.entries_of(key, "Felder mit ihrer Behandlung, etwa ort: offen") {
            let known = Guard::ALL.map(|g| g.0);
            match &node.value {
                Value::Text(t) if known.contains(&t.as_str()) => out.extend(Guard::ALL.iter().find(|g| g.0 == t).map(|g| (name, g.1, node.line))),
                _ => self.problem(node.line, format!("'{name}' braucht eines davon: {}", known.join(", "))),
            }
        }
        out
    }

    /// The keys within a map.
    fn names(&self, key: &str) -> Vec<String> {
        match self.get(key).map(|n| n.value) {
            Some(Value::Map(entries)) => entries.into_iter().map(|(k, _)| k).collect(),
            _ => Vec::new(),
        }
    }

    fn text(&mut self, key: &str) -> Option<(String, usize)> {
        let node = self.get(key)?;
        match node.value {
            Value::Text(t) if !t.is_empty() => Some((t, node.line)),
            Value::Text(_) => {
                self.problem(node.line, format!("'{key}' ist leer. Schreib etwas hinein oder lass die Angabe weg"));
                None
            }
            _ => {
                self.problem(node.line, format!("'{key}' muss ein Text sein"));
                None
            }
        }
    }

    fn required(&mut self, key: &str) -> Option<(String, usize)> {
        if self.get(key).is_none() {
            self.problem(self.line, format!("die Angabe '{key}' fehlt"));
        }
        self.text(key)
    }

    /// Nodes with a list of values or with more nodes: `{Obst: [A, B], Rest: {Brot: [C]}}`. A list
    /// can contain nodes too.
    fn items(&mut self, node: Node) -> Vec<Item> {
        let mut out = Vec::new();
        match node.value {
            Value::Text(t) if !t.is_empty() => out.push(Item::Value(t, node.line)),
            Value::Text(_) => self.problem(node.line, "hier fehlen Werte oder Knoten, etwa [A, B]"),
            Value::List(all) => all.into_iter().for_each(|n| out.extend(self.items(n))),
            Value::Map(all) => {
                for (name, n) in all {
                    let line = n.line;
                    out.push(Item::Node { label: name.clone(), name, items: self.items(n), line });
                }
            }
        }
        out
    }

    /// `plan: {absatzplanung: [plan, forecast]}`.
    fn plans(&mut self) -> Vec<Beside> {
        let Some(node) = self.get("plan") else { return Vec::new() };
        let wrong = "'plan' muss so aussehen: {absatzplanung: [plan, forecast]}";
        let Value::Map(entries) = node.value else {
            self.problem(node.line, wrong);
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let items = match node.value {
                Value::List(items) => items,
                value => vec![Node { line: node.line, value }],
            };
            let mut versions = Vec::new();
            for n in items {
                match n.value {
                    Value::Text(v) => versions.push((v, n.line)),
                    _ => self.problem(n.line, wrong),
                }
            }
            out.push((name, node.line, versions));
        }
        out
    }

    /// `filter: {region: [Nord, West], monat: {von: 202601, bis: 202612}}`.
    fn filters(&mut self) -> Vec<(String, usize, Limit)> {
        self.get("filter").map_or(Vec::new(), |node| self.conditions("filter", node))
    }

    fn conditions(&mut self, key: &str, node: Node) -> Vec<(String, usize, Limit)> {
        let Value::Map(entries) = node.value else {
            self.problem(node.line, format!("'{key}' muss so aussehen: {{region: [Nord, West], monat: {{von: 202601, bis: 202612}}}}"));
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            let limit = if let Value::Map(entries) = node.value {
                let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
                inner.only(&["von", "bis", "zeitraum", "vor", "letzte", "ausser"]);
                if inner.get("ausser").is_some() {
                    if inner.entries.len() > 1 {
                        inner.problem(line, "'ausser' steht allein, etwa {ausser: [Nord, West]}");
                    }
                    Limit::Except(inner.required_list("ausser"))
                } else {
                    inner.period().map_or_else(|| Limit::Range(inner.text("von"), inner.text("bis")), Limit::Period)
                }
            } else {
                let entries = vec![(name.clone(), node)];
                let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
                Limit::Values(inner.required_list(&name))
            };
            out.push((name, line, limit));
        }
        out
    }

    /// `{zeitraum: jahr, bis: stichtag, vor: 1}`.
    fn period(&mut self) -> Option<Period> {
        let of = self.text("zeitraum");
        for key in ["vor", "letzte"] {
            if let Some(n) = self.get(key).filter(|_| of.is_none()) {
                self.problem(n.line, format!("'{key}' braucht 'zeitraum', etwa {{zeitraum: monat, {key}: 12}}"));
            }
        }
        let of = of?;
        let mut number = |key: &str, least: i64| {
            let Some((text, line)) = self.text(key) else { return least };
            Period::number(&text, least).unwrap_or_else(|| {
                self.problem(line, format!("'{key}' ist eine Zahl von {least} bis 1000"));
                least
            })
        };
        let (back, count) = (number("vor", 0), number("letzte", 1));
        if let Some(n) = self.get("von") {
            self.problem(n.line, "'von' und 'zeitraum' gehen nicht zusammen. Der Zeitraum sagt selbst, wo er anfängt");
        }
        let so_far = self.one_of("bis", &[(Period::DAY, true)]).unwrap_or(false);
        Some(Period { of, so_far, back, count })
    }

    /// The lines of a structure.
    fn structure_lines(&mut self) -> Vec<Line> {
        let Some(node) = self.get("zeilen") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'zeilen' muss so aussehen: {umsatz: {auswahl: {konto: {von: 4000, bis: 4999}}}, ergebnis: {formel: umsatz - kosten}}");
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            if !is_name(&name) {
                self.problem(line, name_rule(&name));
            }
            let Value::Map(entries) = node.value else {
                self.problem(line, format!("'{name}' braucht 'auswahl' oder 'formel'"));
                continue;
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["auswahl", "formel", "vorzeichen", "bezeichnung", "nachkommastellen", "einheit", "ampel"]);
            let turned = inner.get("vorzeichen").map(|n| n.line);
            let reversed = inner.one_of("vorzeichen", &[("umgekehrt", true), ("normal", false)]).unwrap_or(false);
            let what = match (inner.get("auswahl"), inner.text("formel")) {
                (Some(node), None) => {
                    let all = match node.value {
                        Value::List(all) => all,
                        value => vec![Node { line: node.line, value }],
                    };
                    let any: Vec<_> = all.into_iter().map(|n| inner.conditions("auswahl", n)).collect();
                    // Without a condition it would be all rows, which nobody means by an empty list.
                    if any.is_empty() || any.iter().any(Vec::is_empty) {
                        inner.problem(line, format!("die Auswahl von '{name}' ist leer"));
                        continue;
                    }
                    Selected::Rows { any, reversed }
                }
                (None, Some((text, line))) => match crate::formula::parse(&text) {
                    Ok(e) => Selected::Computed(e),
                    Err(m) => {
                        inner.problem(line, m);
                        continue;
                    }
                },
                _ => {
                    inner.problem(line, format!("'{name}' braucht entweder 'auswahl' oder 'formel'"));
                    continue;
                }
            };
            let computed = matches!(what, Selected::Computed(_));
            if let Some(line) = turned.filter(|_| computed) {
                inner.problem(line, "'vorzeichen' gehört zu einer 'auswahl'. In einer Formel reicht ein Minus");
            }
            let places = inner.text("nachkommastellen").and_then(|(t, line)| {
                let n = t.parse().ok().filter(|n| *n <= 6);
                if n.is_none() || !computed {
                    inner.problem(line, "'nachkommastellen' ist eine Zahl von 0 bis 6 und gehört zu einer 'formel'");
                }
                n
            });
            let unit = inner.text("einheit");
            if let Some((_, line)) = unit.as_ref().filter(|_| !computed) {
                inner.problem(*line, "'einheit' gehört zu einer 'formel'. Die Zahlen einer Auswahl haben die ihrer Kennzahl");
            }
            let label = inner.text("bezeichnung").map_or(name.clone(), |t| t.0);
            let light = inner.get("ampel").and_then(|n| inner.light("ampel", n, false)).map(Box::new);
            out.push(Line { name, label, what, look: crate::structure::Look { places, unit: unit.map(|u| u.0), light }, at: line });
        }
        out
    }

    fn computed(&mut self) -> Vec<Computed> {
        let Some(node) = self.get("berechnet") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'berechnet' muss so aussehen: {marge: umsatz - kosten, menge_kumuliert: {kumuliert: menge}}");
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            if !is_name(&name) {
                self.problem(line, name_rule(&name));
            }
            let entries = match node.value {
                Value::Map(m) => m,
                value => vec![("formel".to_string(), Node { line, value })],
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["formel", "kumuliert", "anteil", "an", "nachkommastellen", "bezeichnung", "einheit"]);
            let share = (inner.text("anteil"), inner.text("an"));
            let how = match (inner.text("formel"), inner.text("kumuliert"), share) {
                (Some((text, line)), None, (None, None)) => match crate::formula::parse(&text) {
                    Ok(e) => How::Formula(e),
                    Err(m) => {
                        inner.problem(line, m);
                        continue;
                    }
                },
                (None, Some((of, _)), (None, None)) => How::Running(of),
                (None, None, (Some((of, _)), Some((line, _)))) => How::Share { of, line },
                _ => {
                    inner.problem(line, format!("'{name}' braucht 'formel', 'kumuliert' oder 'anteil' mit 'an'"));
                    continue;
                }
            };
            let exact = inner.get("nachkommastellen").is_some();
            let places = inner.text("nachkommastellen").map_or(Some(2), |(t, line)| {
                let n = t.parse().ok().filter(|n| *n <= 6);
                if n.is_none() || matches!(how, How::Running(_)) {
                    inner.problem(line, "'nachkommastellen' ist eine Zahl von 0 bis 6 und gehört zu einer 'formel'");
                }
                n
            });
            let label = inner.text("bezeichnung").map_or(name.clone(), |t| t.0);
            let unit = inner.text("einheit").map(|t| t.0).or_else(|| matches!(how, How::Share { .. }).then(|| "%".into()));
            out.push(Computed { name, label, unit, places: places.unwrap_or(2), exact, how, line });
        }
        out
    }

    /// `ampeln: {marge: {gruen_ab: 20, gelb_ab: 10}}`.
    fn lights(&mut self) -> Vec<(String, Light)> {
        let all = self.entries_of("ampeln", "Kennzahlen mit ihren Grenzen, etwa marge: {gruen_ab: 20, gelb_ab: 10}");
        all.into_iter().filter_map(|(name, node)| {
            let light = self.light(&name, node, true)?;
            Some((name, light))
        }).collect()
    }

    fn light(&mut self, name: &str, node: Node, sums: bool) -> Option<Light> {
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, format!("'{name}' braucht Grenzen, etwa {{gruen_ab: 20, gelb_ab: 10}}"));
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        let limits = ["gruen_ab", "gruen_bis", "gelb_ab", "gelb_bis"];
        inner.only(&[&limits[..], if sums { &["summen"] } else { &[] }].concat());
        let mut failed = false;
        let found = limits.map(|key| {
            let (text, line) = inner.text(key)?;
            let number = text.parse::<f64>().ok().filter(|n| n.is_finite() && text.chars().all(|c| c.is_ascii_digit() || "-.".contains(c)));
            if number.is_none() {
                failed = true;
                inner.problem(line, format!("'{text}' ist keine Zahl wie 20 oder -0.5"));
            }
            number.map(|n| (n, text))
        });
        let sums = if sums { inner.one_of("summen", &[("ja", true), ("nein", false)]) } else { None };
        if failed {
            return None;
        }
        Light::new(found, sums, line).map_err(|m| inner.problem(line, m)).ok()
    }

    /// `diagramm: linien` or `diagramm: {art: linien, kennzahlen: [menge]}`.
    fn chart(&mut self) -> (Option<Chart>, Vec<(String, usize)>) {
        let Some(node) = self.get("diagramm") else { return (None, Vec::new()) };
        let line = node.line;
        let entries = match node.value {
            Value::Map(m) => m,
            value => vec![("art".to_string(), Node { line, value })],
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["art", "kennzahlen"]);
        inner.required("art");
        (inner.one_of("art", &Chart::ALL), inner.list("kennzahlen"))
    }

    /// `sortierung: umsatz` or `sortierung: {nach: umsatz, richtung: absteigend, hoechstens: 10}`.
    fn sort(&mut self) -> Option<Sort> {
        let node = self.get("sortierung")?;
        let line = node.line;
        let entries = match node.value {
            Value::Map(m) => m,
            value => vec![("nach".to_string(), Node { line, value })],
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["nach", "spalte", "richtung", "hoechstens"]);
        let by = inner.required("nach");
        let across = inner.text("spalte").map(|t| t.0);
        let descending = inner.one_of("richtung", &[("absteigend", true), ("aufsteigend", false)]).unwrap_or(true);
        let most = inner.text("hoechstens").and_then(|(text, line)| {
            let most = text.parse().ok().filter(|n| (1..=Sort::MAX).contains(n));
            if most.is_none() {
                inner.problem(line, format!("'hoechstens' muss eine ganze Zahl von 1 bis {} sein", Sort::MAX));
            }
            most
        });
        by.map(|(by, line)| Sort { by, across, descending, most, line })
    }

    /// `gilt: {von: gueltig_ab, bis: gueltig_bis}`.
    fn validity(&mut self) -> Option<Validity> {
        let node = self.get("gilt")?;
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, "'gilt' muss so aussehen: {von: gueltig_ab, bis: gueltig_bis}");
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["von", "bis"]);
        let (from, to) = (inner.required("von"), inner.required("bis"));
        Some(Validity { from: from?, to: to? })
    }

    /// `verlauf: {schritt: monat, anzahl: 12}`.
    fn course(&mut self) -> Option<Course> {
        let node = self.get("verlauf")?;
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, "'verlauf' muss so aussehen: {schritt: monat, anzahl: 12}");
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["schritt", "anzahl"]);
        inner.required("schritt");
        let pace = inner.one_of("schritt", &[("monat", Pace::Month), ("quartal", Pace::Quarter), ("jahr", Pace::Year)])?;
        let (count, line) = inner.required("anzahl")?;
        let Some(count) = count.parse().ok().filter(|n| (2..=Course::MAX).contains(n)) else {
            inner.problem(line, format!("'anzahl' muss eine Zahl von 2 bis {} sein", Course::MAX));
            return None;
        };
        Some(Course { pace, count, line: inner.line })
    }

    /// `kacheln: [absatz_bericht, {bericht: kosten, als: zahl, breite: ganz}]`.
    fn tiles(&mut self) -> Vec<Tile> {
        let node = self.get("kacheln");
        let line = node.as_ref().map_or(self.line, |n| n.line);
        let items = match node.map(|n| n.value) {
            Some(Value::List(items)) if !items.is_empty() => items,
            _ => {
                self.problem(line, "'kacheln' muss eine Liste sein, etwa [bericht_a, {bericht: bericht_b, als: zahl}]");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for item in items {
            let line = item.line;
            let entries = match item.value {
                Value::Map(m) => m,
                value => vec![("bericht".to_string(), Node { line, value })],
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["bericht", "als", "breite", "titel", "filter"]);
            let mut choices = vec![("tabelle", Show::Table), ("zahl", Show::Total)];
            choices.extend(Chart::ALL.map(|(n, c)| (n, Show::Chart(c))));
            let show = inner.one_of("als", &choices).unwrap_or(Show::Usual);
            let wide = inner.one_of("breite", &[("ganz", true), ("halb", false)]).unwrap_or(false);
            let title = inner.text("titel").map(|t| t.0);
            let filters = inner.filters();
            if let Some(report) = inner.required("bericht") {
                out.push(Tile { report, title, show, wide, filters });
            }
        }
        out
    }

    /// The title, or the name that the file gives for `key`.
    fn title(&mut self, key: &str) -> String {
        self.text("titel").or_else(|| self.text(key)).map_or(String::new(), |t| t.0)
    }

    /// `szenarien: {optimistisch: plan}`. Each one names a version or a scenario above it.
    fn scenarios(&mut self, versions: &[(String, usize)]) -> Vec<(String, String)> {
        let Some(node) = self.get("szenarien") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'szenarien' muss so aussehen: {optimistisch: plan}");
            return Vec::new();
        };
        let mut out: Vec<(String, String)> = Vec::new();
        for (name, node) in entries {
            let known = |n: &str| versions.iter().any(|(v, _)| v == n) || out.iter().any(|(s, _)| s == n);
            match node.value {
                _ if name == "ist" || known(&name) => self.problem(node.line, format!("die Version '{name}' gibt es schon")),
                _ if !is_name(&name) => self.problem(node.line, name_rule(&name)),
                Value::Text(base) if known(&base) => out.push((name, base)),
                _ => self.problem(node.line, format!("'{name}' braucht eine Version, auf der es aufbaut: eine aus 'versionen' oder ein Szenario darüber")),
            }
        }
        out
    }

    /// A list of different texts, or a single text. Empty if missing.
    fn list(&mut self, key: &str) -> Vec<(String, usize)> {
        let Some(node) = self.get(key) else { return Vec::new() };
        let items = match node.value {
            Value::List(items) => items,
            Value::Text(_) => vec![node],
            Value::Map(_) => {
                self.problem(node.line, format!("'{key}' muss eine Liste sein, etwa [a, b]"));
                return Vec::new();
            }
        };
        let mut out: Vec<(String, usize)> = Vec::new();
        for item in items {
            match item.value {
                Value::Text(t) if out.iter().any(|(o, _)| *o == t) => {
                    self.problem(item.line, format!("'{t}' steht in '{key}' doppelt"));
                }
                Value::Text(t) => out.push((t, item.line)),
                _ => self.problem(item.line, format!("'{key}' darf nur Namen enthalten")),
            }
        }
        out
    }

    fn required_list(&mut self, key: &str) -> Vec<(String, usize)> {
        let list = self.list(key);
        if list.is_empty() {
            let line = self.get(key).map_or(self.line, |n| n.line);
            self.problem(line, format!("'{key}' fehlt oder ist leer"));
        }
        list
    }

    fn one_of<T: Copy>(&mut self, key: &str, choices: &[(&str, T)]) -> Option<T> {
        let (text, line) = self.text(key)?;
        let found = choices.iter().find(|(n, _)| *n == text).map(|(_, t)| *t);
        if found.is_none() {
            let names: Vec<_> = choices.iter().map(|(n, _)| *n).collect();
            self.problem(line, format!("'{key}' kann nicht '{text}' sein. Erlaubt sind: {}", names.join(", ")));
        }
        found
    }

    /// `prognose: ja` or `{je: [produkt]}`.
    fn foresight(&mut self) -> Option<crate::outlook::Foresight> {
        let Node { value, line } = self.get("prognose")?;
        let per = if let Value::Map(entries) = value {
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["je"]);
            Some(inner.required_list("je"))
        } else {
            self.one_of("prognose", &[("ja", true), ("nein", false)]).filter(|yes| *yes)?;
            None
        };
        Some(crate::outlook::Foresight { per, line })
    }

    /// `einheit: kg` or `{merkmal: einheit}`.
    fn unit(&mut self) -> (Option<String>, Option<(String, usize)>) {
        let Some(Node { value: Value::Map(entries), line }) = self.get("einheit") else { return (self.text("einheit").map(|t| t.0), None) };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["merkmal"]);
        (None, inner.required("merkmal"))
    }

    /// `umrechnung: {kurse: wechselkurse, in: EUR, zum: datum}`, or `in: [EUR, USD]`.
    fn convert(&mut self) -> Option<Convert> {
        let node = self.get("umrechnung")?;
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'umrechnung' muss so aussehen: {kurse: wechselkurse, in: EUR, zum: datum}");
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line: node.line, problems: self.problems };
        inner.only(&["kurse", "in", "zum", "plankurse"]);
        let plan = inner.text("plankurse");
        let (rates, to, at) = (inner.required("kurse"), inner.required_list("in"), inner.text("zum"));
        rates.filter(|_| !to.is_empty()).map(|rates| Convert { rates, to, at, plan })
    }

    /// `zusammenfassen: maximum` or `{letzter: stichtag}`.
    fn total(&mut self) -> Option<Total> {
        const NAMES: [(&str, Option<Fold>); 6] = [
            ("summe", None), ("durchschnitt", Some(Fold::Average)), ("maximum", Some(Fold::Max)), ("minimum", Some(Fold::Min)), ("letzter", Some(Fold::Last)),
            ("verschiedene", Some(Fold::Distinct)),
        ];
        let node = self.get("zusammenfassen")?;
        let line = node.line;
        let (name, over) = match node.value {
            Value::Text(name) => (name, None),
            Value::Map(mut one) if one.len() == 1 && matches!(one[0].1.value, Value::Text(_)) => {
                let (name, of) = one.remove(0);
                let Value::Text(t) = of.value else { return None };
                (name, Some((t, of.line)))
            }
            _ => {
                self.problem(line, "'zusammenfassen' ist summe, durchschnitt, maximum oder minimum, oder nennt dazu ein Merkmal, etwa {letzter: stichtag} oder {verschiedene: person}");
                return None;
            }
        };
        let Some((_, fold)) = NAMES.iter().find(|n| n.0 == name) else {
            let names: Vec<_> = NAMES.iter().map(|n| n.0).collect();
            self.problem(line, format!("'zusammenfassen' kann nicht '{name}' sein. Erlaubt sind: {}", names.join(", ")));
            return None;
        };
        if *fold == Some(Fold::Last) && over.is_none() {
            self.problem(line, "'letzter' braucht ein Merkmal, etwa {letzter: stichtag}");
        }
        if *fold == Some(Fold::Distinct) && over.is_none() {
            self.problem(line, "'verschiedene' braucht das Merkmal, dessen Werte gezählt werden, etwa {verschiedene: person}");
        }
        if fold.is_none() && over.is_some() {
            self.problem(line, "eine Summe geht immer über alles und nennt kein Merkmal");
        }
        Some(Total { fold: (*fold)?, over })
    }

    fn ty(&mut self, key: &str) -> Option<Type> {
        let (text, line) = self.required(key)?;
        let ty = Type::parse(&text);
        if ty.is_none() {
            self.problem(line, format!("unbekannter Typ '{text}'. Erlaubt sind: {}", Type::NAMES));
        }
        ty
    }

    /// `name: typ` or `name: {typ: ..., ...}` for each column of a file or each `Kennzahl`.
    fn fields(&mut self, key: &str, known: &[&str]) -> Vec<Field> {
        let Some(node) = self.get(key) else {
            self.problem(self.line, format!("die Angabe '{key}' fehlt"));
            return Vec::new();
        };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, format!("'{key}' muss Namen mit Angaben enthalten, etwa menge: {{typ: ganzzahl}}"));
            return Vec::new();
        };
        let mut fields = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            if !is_name(&name) {
                self.problem(line, name_rule(&name));
            }
            let entries = match node.value {
                Value::Map(m) => m,
                value => vec![("typ".to_string(), Node { line, value })],
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(known);
            let ty = inner.ty("typ");
            let number = inner.text("aus_dateiname").and_then(|(t, line)| {
                let n = match t.as_str() {
                    "ja" => Some(1),
                    "nein" => Some(0),
                    t => t.parse().ok().filter(|n| *n > 0),
                };
                if n.is_none() {
                    inner.problem(line, "'aus_dateiname' muss ja oder nein sein, oder bei mehreren * in 'datei' die Nummer des *, etwa 2");
                }
                n
            });
            let (from_name, star) = number.map_or((false, 0), |n: usize| (n > 0, n.saturating_sub(1)));
            if let Some(n) = inner.get("spalte").filter(|_| from_name) {
                inner.problem(n.line, "'spalte' und 'aus_dateiname' gehen nicht zusammen");
            }
            let from_sheet = inner.one_of("aus_blatt", &[("ja", true), ("nein", false)]).unwrap_or(false);
            if let Some(n) = inner.get("spalte").filter(|_| from_sheet) {
                inner.problem(n.line, "'spalte' und 'aus_blatt' gehen nicht zusammen");
            }
            if from_name && from_sheet {
                inner.problem(line, "'aus_dateiname' und 'aus_blatt' gehen nicht zusammen");
            }
            let message = inner.text("aus_nachricht").and_then(|(text, line)| {
                let about = About::parse(&text);
                if about.is_none() {
                    inner.problem(line, format!("'aus_nachricht' muss {} sein", About::NAMES));
                } else if let (Some(a), Some(ty)) = (&about, ty) && !a.fits(ty) {
                    let wanted = match a {
                        About::Number => "ganzzahl",
                        About::Time => "zeitpunkt",
                        About::Gone => "ja_nein",
                        _ => "text",
                    };
                    inner.problem(line, format!("'{name}' ist mit 'aus_nachricht: {text}' vom Typ {wanted}, nicht {}", ty.name()));
                }
                about
            });
            if let Some(n) = inner.get("spalte").filter(|_| message.is_some()) {
                inner.problem(n.line, "'spalte' und 'aus_nachricht' gehen nicht zusammen");
            }
            let heading = inner.text("spalte").map_or(name.clone(), |t| t.0);
            let heading = if from_sheet { SHEET.into() } else { heading };
            let (unit, unit_of) = inner.unit();
            let total = inner.total();
            let places = inner.text("nachkommastellen").and_then(|(t, line)| {
                let n = t.parse().ok().filter(|n| *n <= 6);
                if n.is_none() {
                    inner.problem(line, "'nachkommastellen' ist eine Zahl von 0 bis 6");
                }
                n
            });
            let label = inner.text("bezeichnung").map_or(String::new(), |t| t.0);
            let about = inner.about();
            let update = inner.one_of("aktualisieren", &[("ueberschreiben", Update::Overwrite), ("addieren", Update::Add)]);
            let update = update.unwrap_or(Update::Overwrite);
            if let Some(ty) = ty {
                fields.push(Field { name, ty, line, heading, label, about, from_name, star, message, update, unit, unit_of, total, places });
            }
        }
        fields
    }

    /// `eingaben: {prozent: "dezimal(5,2)"}` or with `typ`, `vorgabe` and `bezeichnung`.
    fn inputs(&mut self) -> Vec<Input> {
        let Some(node) = self.get("eingaben") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'eingaben' muss Namen mit Angaben enthalten, etwa prozent: {typ: \"dezimal(5,2)\", vorgabe: 5}");
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            if !is_name(&name) {
                self.problem(line, name_rule(&name));
            }
            let entries = match node.value {
                Value::Map(m) => m,
                value => vec![("typ".to_string(), Node { line, value })],
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["typ", "vorgabe", "bezeichnung"]);
            let label = inner.text("bezeichnung").map_or(name.clone(), |t| t.0);
            let Some(ty) = inner.ty("typ") else { continue };
            let default = inner.text("vorgabe").and_then(|(text, line)| {
                let value = crate::access::value(&text, ty);
                if value.is_none() {
                    inner.problem(line, format!("'{text}' ist kein Wert vom Typ {}", ty.name()));
                }
                Some((text, value?))
            });
            out.push(Input { name, label, ty, default });
        }
        out
    }

    /// `{von: 202701, bis: 202712}`, where one of both can be missing.
    /// `bisher: {kanal: LADEN}`.
    fn earlier(&mut self, own: &[(String, usize)], known: &BTreeMap<String, Trait>) -> Vec<(String, usize, jssdb_types::Value)> {
        let Some(node) = self.get("bisher") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'bisher' muss so aussehen: {kanal: LADEN}");
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name, node) in entries {
            let (line, Value::Text(text)) = (node.line, node.value) else {
                self.problem(node.line, format!("'bisher' braucht für '{name}' genau einen Wert"));
                continue;
            };
            if !own.iter().any(|(t, _)| *t == name) {
                self.problem(line, format!("'{name}' aus 'bisher' steht nicht in 'merkmale'"));
            } else if let Some(t) = known.get(&name) {
                match crate::access::value(&text, t.ty) {
                    Some(v) => out.push((name, line, v)),
                    None => self.problem(line, format!("'{text}' ist kein Wert vom Typ {} für '{name}'", t.ty.name())),
                }
            }
        }
        out
    }

    fn span(&mut self, key: &str, node: Node, of: &str, ty: Type) -> Option<Span> {
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, format!("'{key}' muss Grenzen enthalten, etwa {{von: 202701, bis: 202712}}"));
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["von", "bis"]);
        let mut end = |name| {
            let (text, line) = inner.text(name)?;
            let v = crate::access::value(&text, ty);
            if v.is_none() {
                inner.problem(line, format!("'{text}' ist kein Wert vom Typ {} für '{of}'", ty.name()));
            }
            v
        };
        let span = Span { from: end("von"), to: end("bis") };
        match (&span.from, &span.to) {
            (None, None) => inner.problem(line, format!("'{key}' braucht 'von' oder 'bis'")),
            (Some(a), Some(b)) if crate::report::compare(a, b).is_gt() => inner.problem(line, format!("in '{key}' liegt 'von' hinter 'bis'")),
            _ => return Some(span),
        }
        None
    }

    /// `zeit: {aus: monat, teil: jahr}`.
    fn derived(&mut self) -> Option<Derived> {
        let node = self.get("zeit")?;
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, "'zeit' muss so aussehen: {aus: monat, teil: jahr}");
            return None;
        };
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["aus", "teil", "beginnt", "benannt_nach"]);
        let of = inner.required("aus");
        let part = if inner.get("teil").is_some() { inner.one_of("teil", &Part::NAMES) } else { inner.required("teil").and(None) };
        let begins = inner.text("beginnt").map(|(text, line)| {
            let month = text.parse::<i64>().ok().filter(|m| (1..=12).contains(m));
            if month.is_none() {
                inner.problem(line, "'beginnt' ist der Monat, in dem das Jahr anfängt, von 1 bis 12");
            } else if part.is_some_and(|p| !p.of_year()) {
                inner.problem(line, "'beginnt' passt nur zu jahr, quartal, kalenderquartal und kalendermonat");
            }
            month.unwrap_or(1)
        });
        let by_end = inner.one_of("benannt_nach", &[("anfang", false), ("ende", true)]);
        if let Some(n) = inner.get("benannt_nach").filter(|_| begins.is_none()) {
            inner.problem(n.line, "'benannt_nach' braucht 'beginnt'");
        }
        let begins = begins.unwrap_or(1);
        Some(Derived { of: of?, part: part?, begins, by_end: by_end == Some(true) && begins > 1 })
    }

    /// `attribut: {von: lieferant, feld: land}`.
    fn attribute(&mut self) -> Option<Attribute> {
        let node = self.get("attribut")?;
        let line = node.line;
        let Value::Map(entries) = node.value else {
            self.problem(line, "'attribut' muss so aussehen: {von: lieferant, feld: land}");
            return None;
        };
        for other in ["typ", "stammdaten", "text", "zeit"] {
            if let Some(n) = self.get(other) {
                self.problem(n.line, format!("'{other}' und 'attribut' gehen nicht zusammen. Was für die Werte gilt, steht bei dem Merkmal, das 'feld' nennt"));
            }
        }
        let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
        inner.only(&["von", "feld"]);
        let (of, field) = (inner.required("von"), inner.required("feld"));
        Some(Attribute { of: of?, field: field? })
    }

    /// `erlaubt: monate`, `stammdaten`, a list of values or `{von: ..., bis: ...}`.
    fn allowed(&mut self, ty: Type, master: bool) -> Option<Domain> {
        let node = self.get("erlaubt")?;
        let line = node.line;
        match &node.value {
            Value::Map(_) => self.span("erlaubt", node, "erlaubt", ty).map(Domain::Range),
            Value::List(_) => {
                let mut values = Vec::new();
                for (text, line) in self.required_list("erlaubt") {
                    match crate::access::value(&text, ty) {
                        Some(v) => values.push(v),
                        None => self.problem(line, format!("'{text}' ist kein Wert vom Typ {}", ty.name())),
                    }
                }
                Some(Domain::Values(values))
            }
            Value::Text(t) if t == "monate" => {
                if ty != Type::INTEGER {
                    self.problem(line, "'monate' heißt Zahlen wie 202701 und braucht 'typ: ganzzahl'");
                }
                Some(Domain::Months)
            }
            Value::Text(t) if t == "stammdaten" => {
                if !master {
                    self.problem(line, "'erlaubt: stammdaten' braucht die Angabe 'stammdaten' mit einer Tabelle");
                }
                Some(Domain::Master)
            }
            Value::Text(_) => {
                self.problem(line, "'erlaubt' ist monate, stammdaten, eine Liste wie [Nord, Süd] oder {von: 2020, bis: 2040}");
                None
            }
        }
    }

    /// `merkmal: [wert, ...]`. `None` if it cannot be read, because a role without limits would
    /// allow more than one with them.
    fn role_values(&mut self) -> Option<Vec<Allowed>> {
        let Some(node) = self.get("werte") else { return Some(Vec::new()) };
        let entries = match node.value {
            Value::Map(entries) if !entries.is_empty() => entries,
            _ => {
                self.problem(node.line, "'werte' muss Merkmale mit Werten enthalten, etwa region: [Nord, West]");
                return None;
            }
        };
        let mut inner = Reader { file: self.file.clone(), entries, line: node.line, problems: self.problems };
        let names: Vec<_> = inner.entries.iter().map(|(n, _)| n.clone()).collect();
        let mut out = Vec::new();
        for n in names {
            let grant = match inner.get(&n) {
                Some(Node { line, value: Value::Map(entries) }) => {
                    let mut of = Reader { file: self.file.clone(), entries, line, problems: inner.problems };
                    of.only(&["aus"]);
                    Grant::Table(of.required("aus")?)
                }
                _ => Grant::These(inner.required_list(&n)),
            };
            out.push((n, grant));
        }
        Some(out)
    }

    /// `name: bedingung` or `name: {bedingung: ..., bei_verstoss: ...}`.
    fn rules(&mut self) -> Vec<Rule> {
        let Some(node) = self.get("regeln") else { return Vec::new() };
        let Value::Map(entries) = node.value else {
            self.problem(node.line, "'regeln' muss Namen mit Bedingungen enthalten, etwa menge_positiv: menge >= 0");
            return Vec::new();
        };
        let mut rules = Vec::new();
        for (name, node) in entries {
            let line = node.line;
            if !is_name(&name) {
                self.problem(line, name_rule(&name));
            }
            let entries = match node.value {
                Value::Map(m) => m,
                value => vec![("bedingung".to_string(), Node { line, value })],
            };
            let mut inner = Reader { file: self.file.clone(), entries, line, problems: self.problems };
            inner.only(&["bedingung", "bei_verstoss"]);
            let warn = inner.one_of("bei_verstoss", &[("abbrechen", false), ("warnen", true)]).unwrap_or(false);
            if let Some((condition, line)) = inner.required("bedingung") {
                rules.push(Rule { name, condition, warn, line });
            }
        }
        rules
    }
}

/// In place of a day: readers choose it, and begin with today.
const CHOOSE: &str = "waehlbar";

fn name_rule(name: &str) -> String {
    format!("der Name '{name}' darf nur aus Kleinbuchstaben ohne Umlaute, Ziffern und _ bestehen und muss mit einem Buchstaben beginnen")
}

/// Folder and leading key of each kind of file.
pub const TRAITS: (&str, &str) = ("merkmale", "merkmal");
pub const TABLES: (&str, &str) = ("tabellen", "tabelle");
pub const VIEWS: (&str, &str) = ("sichten", "sicht");
pub const HIERARCHIES: (&str, &str) = ("hierarchien", "hierarchie");
pub const STRUCTURES: (&str, &str) = ("strukturen", "struktur");
pub const RATES: (&str, &str) = ("kurse", "kurse");
pub const REPORTS: (&str, &str) = ("berichte", "bericht");
pub const OVERVIEWS: (&str, &str) = ("uebersichten", "uebersicht");
pub const PLANNINGS: (&str, &str) = ("planungen", "planung");
pub const FUNCTIONS: (&str, &str) = ("funktionen", "funktion");
pub const ROLES: (&str, &str) = ("rollen", "rolle");
pub const AREAS: (&str, &str) = ("bereiche", "bereich");

impl Project {
    /// Read all files. The problems found may leave parts of the project out.
    pub fn read(root: &Path) -> std::io::Result<(Project, Vec<Problem>)> {
        if !root.is_dir() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "diesen Ordner gibt es nicht"));
        }
        let mut p = Project { root: root.into(), ..Project::default() };
        let mut problems = Vec::new();
        let mut belongs = Belongs::new();
        p.areas = each(root, AREAS, (&mut problems, &mut Belongs::new()), |r| {
            r.only(&[&["bereich", "bezeichnung", "beschreibung", "freigabe"], AREA_TIMES].concat());
            let label = r.text("bezeichnung").map(|t| t.0);
            let schedule = r.area_times();
            Some(Area { label: label.unwrap_or_default(), about: r.about(), released: r.list("freigabe"), schedule, line: r.line })
        })?;
        for (name, a) in p.areas.iter_mut().filter(|(_, a)| a.label.is_empty()) {
            a.label.clone_from(name);
        }
        p.traits = each(root, TRAITS, (&mut problems, &mut belongs), |r| {
            r.only(&["merkmal", "typ", "bezeichnung", "beschreibung", "stammdaten", "text", "erlaubt", "zeit", "attribut", "nennt"]);
            let time = r.get("zeit").map(|n| n.line);
            let (derived, attribute) = (r.derived(), r.attribute());
            let implied = derived.as_ref().map_or(Type::INTEGER, |d| d.part.ty());
            let ty = if (time.is_some() || r.get("attribut").is_some()) && r.get("typ").is_none() { implied } else { r.ty("typ")? };
            if ty == Type::FLOAT {
                r.problem(r.line, "ein Merkmal kann keine Gleitkommazahl sein, weil sich solche Werte nicht sicher vergleichen lassen");
            }
            let label = r.text("bezeichnung").map(|t| t.0);
            let (master, text) = (r.text("stammdaten"), r.text("text"));
            if let (None, Some((_, line))) = (&master, &text) {
                r.problem(*line, "'text' nennt eine Spalte der Stammdaten, aber 'stammdaten' fehlt");
            }
            let mut allowed = r.allowed(ty, master.is_some());
            if let Some(line) = time {
                if ty != implied {
                    r.problem(line, format!("dieser Teil der Zeit hat den Typ {0}. Schreib 'typ: {0}' oder lass die Angabe weg", implied.name()));
                }
                if master.is_some() {
                    r.problem(line, "'zeit' und 'stammdaten' gehen nicht zusammen");
                }
            }
            allowed = allowed.or_else(|| derived.as_ref().and_then(|d| d.part.allowed()));
            Some(Trait { ty, label: label.unwrap_or_default(), about: r.about(), master, text, allowed, derived, attribute, names: r.text("nennt"), line: r.line })
        })?;
        let own: Vec<_> = p.traits.iter().filter(|(_, t)| t.attribute.is_some()).filter_map(|(n, _)| {
            let of = p.traits.get(p.refers(n))?;
            Some((n.clone(), of.ty, of.master.clone(), of.text.clone()))
        }).collect();
        for (name, ty, master, text) in own {
            if let Some(t) = p.traits.get_mut(&name) {
                (t.ty, t.master, t.text) = (ty, master, text);
            }
        }
        for (name, t) in &mut p.traits {
            if t.label.is_empty() {
                t.label.clone_from(name);
            }
        }
        p.tables = each(root, TABLES, (&mut problems, &mut belongs), |r| read_table(root, r))?;
        p.views = each(root, VIEWS, (&mut problems, &mut belongs), |r| {
            r.only(&["sicht", "vereint", "aus", "merkmale", "kennzahlen"]);
            if r.get("aus").is_none() {
                for key in ["merkmale", "kennzahlen"] {
                    if let Some(n) = r.get(key) {
                        r.problem(n.line, format!("'{key}' gehört zu einer Sicht mit 'aus'. Mit 'vereint' kommt alles aus den Tabellen"));
                    }
                }
                return Some(View { tables: r.required_list("vereint"), query: None, line: r.line });
            }
            if let Some(n) = r.get("vereint") {
                r.problem(n.line, "eine Sicht hat entweder 'vereint' oder 'aus'");
            }
            let traits = r.required_list("merkmale");
            // One that only says who may see what has none.
            let measures = if r.get("kennzahlen").is_some() { r.fields("kennzahlen", &["typ", "einheit", "bezeichnung", "beschreibung", "zusammenfassen", "nachkommastellen"]) } else { Vec::new() };
            Some(View { tables: Vec::new(), query: Some(ViewQuery { sql: read_sql(root, r, "aus")?, traits, measures }), line: r.line })
        })?;
        p.hierarchies = each(root, HIERARCHIES, (&mut problems, &mut belongs), |r| {
            r.only(&["hierarchie", "merkmal", "bezeichnung", "baum", "tabelle"]);
            let source = match (r.get("baum"), r.text("tabelle")) {
                (Some(n), None) => Source::Items(r.items(n)),
                (None, Some(t)) => Source::Table(t),
                _ => {
                    r.problem(r.line, "eine Hierarchie braucht entweder 'baum' oder 'tabelle'");
                    return None;
                }
            };
            let label = r.text("bezeichnung").map(|t| t.0);
            Some(Hierarchy { of: r.required("merkmal")?, label: label.unwrap_or_default(), source, line: r.line })
        })?;
        for (name, h) in &mut p.hierarchies {
            if h.label.is_empty() {
                h.label.clone_from(name);
            }
        }
        p.structures = each(root, STRUCTURES, (&mut problems, &mut belongs), |r| {
            r.only(&["struktur", "bezeichnung", "umfang", "einzeln", "zeilen"]);
            let scope = r.get("umfang").map_or(Vec::new(), |n| r.conditions("umfang", n));
            let label = r.text("bezeichnung").or(r.text("struktur")).map_or(String::new(), |t| t.0);
            let lines = r.structure_lines();
            if lines.is_empty() && r.get("zeilen").is_none() {
                r.problem(r.line, "'zeilen' fehlt");
            }
            Some(Structure { label, scope, detail: r.text("einzeln"), lines, line: r.line })
        })?;
        p.rates = each(root, RATES, (&mut problems, &mut belongs), |r| {
            r.only(&["kurse", "merkmal", "tabelle", "von", "nach", "faktor", "ab", "filter"]);
            let [of, table, from, to, factor] = ["merkmal", "tabelle", "von", "nach", "faktor"].map(|k| r.required(k));
            Some(Rates { of: of?, table: table?, from: from?, to: to?, factor: factor?, since: r.text("ab"), only: r.filters(), line: r.line })
        })?;
        p.reports = each(root, REPORTS, (&mut problems, &mut belongs), |r| {
            r.only(&["bericht", "beschreibung", "sicht", "zeilen", "spalten", "kennzahlen", "zwischensummen", "stichtag", "verlauf", "plan", "abweichung", "titel", "aufriss", "filter", "berechnet", "diagramm", "sortierung", "umrechnung", "ampeln", "belege"]);
            let mut column = r.list("spalten");
            if let Some((_, line)) = column.get(1) {
                r.problem(*line, "'spalten' kann nur ein Merkmal enthalten");
            }
            let (rows, measures) = (r.required_list("zeilen"), r.required_list("kennzahlen"));
            column.truncate(1);
            let subtotals = r.one_of("zwischensummen", &[("ja", true), ("nein", false)]).unwrap_or(false);
            let course = r.course();
            if let Some(c) = &course {
                if let Some((_, line)) = column.pop() {
                    r.problem(line, "'spalten' und 'verlauf' gehen nicht zusammen, denn ein Verlauf hat die Tage in den Spalten");
                }
                column.push((Course::DAY.into(), c.line));
            }
            let any_day = r.get("stichtag").is_some_and(|n| n.value == Value::Text(CHOOSE.into()));
            let day = r.text("stichtag").filter(|_| !any_day).and_then(|(text, line)| {
                let day = jssdb_types::time::parse_date(&text);
                if day.is_none() {
                    r.problem(line, "'stichtag' muss ein Datum wie 2027-01-31 sein, oder waehlbar");
                }
                day
            });
            let plans = r.plans();
            let deviation = r.one_of("abweichung", &[("ja", true), ("nein", false)]).unwrap_or(false);
            if let Some(n) = r.get("abweichung").filter(|_| deviation && plans.is_empty()) {
                r.problem(n.line, "'abweichung' braucht 'plan'");
            }
            let (title, more, filters) = (r.title("bericht"), r.list("aufriss"), r.filters());
            let computed = r.computed();
            let (chart, drawn) = r.chart();
            let (convert, lights, documents) = (r.convert(), r.lights(), r.list("belege"));
            Some(Report { title, about: r.about(), chart, drawn, more, filters, computed, view: r.required("sicht")?, rows, column: column.pop(), measures, subtotals, sort: r.sort(), day, any_day, course, plans, deviation, convert, other_unit: false, lights, documents, line: r.line })
        })?;
        p.overviews = each(root, OVERVIEWS, (&mut problems, &mut belongs), |r| {
            r.only(&["uebersicht", "titel", "kacheln", "filter", "stichtag"]);
            let any_day = r.one_of("stichtag", &[(CHOOSE, true)]).unwrap_or(false);
            Some(Overview { title: r.title("uebersicht"), tiles: r.tiles(), filters: r.list("filter"), any_day, line: r.line })
        })?;
        p.plannings = each(root, PLANNINGS, (&mut problems, &mut belongs), |r| {
            r.only(&["planung", "basis", "merkmale", "kennzahl", "versionen", "szenarien", "hierarchie", "struktur", "filter", "zeigen", "planen", "titel", "freigabe", "entfallen", "bisher", "prognose", "aktiv"]);
            let (traits, versions) = (r.required_list("merkmale"), r.required_list("versionen"));
            for (v, line) in &versions {
                if v == "ist" {
                    r.problem(*line, "die Version 'ist' gibt es immer, sie steht nicht in 'versionen'");
                } else if !is_name(v) {
                    r.problem(*line, name_rule(v));
                }
            }
            let scenarios = r.scenarios(&versions);
            let approval = r.one_of("freigabe", &[("ja", Some(Approval::Anybody)), ("vier_augen", Some(Approval::FourEyes)), ("nein", None)]).flatten();
            let (view, measure) = (r.required("basis"), r.required("kennzahl"));
            let last = traits.last().filter(|_| traits.len() > 1).and_then(|(t, _)| Some((t, p.traits.get(t)?.ty)));
            let mut span = |key: &str| {
                let node = r.get(key)?;
                let Some((of, ty)) = last else {
                    if traits.len() == 1 {
                        r.problem(node.line, format!("'{key}' begrenzt die Spalten, aber mit nur einem Merkmal gibt es keine"));
                    }
                    return None;
                };
                Some((r.span(key, node.clone(), of, ty)?, node.line))
            };
            let (shown, open) = (span("zeigen"), span("planen"));
            let dropped = r.list("entfallen");
            for (t, line) in dropped.iter().filter(|(t, _)| traits.iter().any(|(o, _)| o == t)) {
                r.problem(*line, format!("'{t}' steht auch in 'merkmale', kann also nicht entfallen"));
            }
            let (earlier, foresight) = (r.earlier(&traits, &p.traits), r.foresight());
            let off = r.one_of("aktiv", &[("ja", false), ("nein", true)]).unwrap_or(false);
            let (structure, mut filters) = (r.text("struktur"), r.filters());
            if let Some((s, line)) = structure.as_ref().and_then(|(s, line)| Some((p.structures.get(s)?, line))) {
                filters.extend(s.scope.iter().map(|(t, _, l)| (t.clone(), *line, l.clone())));
            }
            if let (Some((shown, _)), Some((open, line))) = (&shown, &open) {
                let ends = |s: &Span, o: &Span| match (&o.from, &o.to) {
                    (Some(a), Some(b)) => s.has(a) && s.has(b),
                    (Some(a), None) => s.has(a) && s.to.is_none(),
                    (None, Some(b)) => s.has(b) && s.from.is_none(),
                    (None, None) => true,
                };
                if !ends(shown, open) {
                    r.problem(*line, "'planen' muss innerhalb von 'zeigen' liegen, sonst wäre nicht zu sehen, was geplant wird");
                }
            }
            Some(Planning { title: r.title("planung"), filters, structure, shown, open, dropped, earlier, foresight, off, view: view?, traits, measure: measure?, versions, scenarios, approval, hierarchy: r.text("hierarchie"), line: r.line })
        })?;
        p.functions = each(root, FUNCTIONS, (&mut problems, &mut belongs), |r| {
            r.only(&["funktion", "planung", "bezeichnung", "eingaben", "aus"]);
            let (planning, label) = (r.required("planung"), r.text("bezeichnung").map(|t| t.0));
            let (inputs, sql) = (r.inputs(), read_sql(root, r, "aus"));
            Some(Function { planning: planning?, label: label.unwrap_or_default(), inputs, sql: sql?, line: r.line })
        })?;
        for (name, f) in &mut p.functions {
            if f.label.is_empty() {
                f.label.clone_from(name);
            }
        }
        p.roles = each(root, ROLES, (&mut problems, &mut belongs), |r| {
            r.only(&["rolle", "berichte", "planungen", "ansehen", "verborgen", "werte", "laden", "sperren", "freigeben", "testdaten", "hochladen"]);
            let mut selection = |key| match r.list(key) {
                names if names.len() == 1 && names[0].0 == Selection::ALL => Selection::All(names[0].1),
                names => Selection::These(names),
            };
            let (reports, plannings, views) = (selection("berichte"), selection("planungen"), selection("ansehen"));
            let uploads = selection("hochladen");
            let hidden = r.list("verborgen");
            let load = r.one_of("laden", &[("ja", true), ("nein", false)]).unwrap_or(false);
            let lock = r.one_of("sperren", &[("ja", true), ("nein", false)]).unwrap_or(false);
            let approve = r.one_of("freigeben", &[("ja", true), ("nein", false)]).unwrap_or(false);
            let test_data = r.one_of("testdaten", &[("ja", true), ("nein", false)]).unwrap_or(false);
            Some(Role { reports, plannings, views, hidden, values: r.role_values()?, load, lock, approve, test_data, uploads, left_out: Vec::new(), line: r.line })
        })?;
        (p.schedule, p.shared_schedule) = read_schedule(root, &mut problems)?;
        p.test_data = read_test_rules(root, &mut problems)?;
        p.colours = alone(root, LOOKS, &mut problems, |r| {
            r.only(&["farben"]);
            r.required("farben")?;
            r.one_of("farben", &COLOURS.map(|c| (c, c)))
        })?.flatten();
        p.belongs = belongs;
        crate::area::limit_roles(&mut p);
        crate::access::limit_roles(&mut p);
        Ok((p, problems))
    }
}

/// A file of the model beside its folders.
fn alone<T>(root: &Path, file: &str, problems: &mut Vec<Problem>, f: impl FnOnce(&mut Reader) -> T) -> std::io::Result<Option<T>> {
    let text = match std::fs::read_to_string(root.join(file)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        text => text?,
    };
    let (line, entries) = match yaml::parse(text.trim_start_matches('\u{feff}')) {
        Ok(Node { line, value: Value::Map(entries) }) => (line, entries),
        Ok(n) => (n.line, Vec::new()),
        Err((line, message)) => {
            problems.push(Problem { file: file.into(), line, message });
            return Ok(None);
        }
    };
    Ok(Some(f(&mut Reader { file: file.into(), entries, line, problems })))
}

/// How the pages of this project look.
pub const LOOKS: &str = "aussehen.yaml";
/// Each has its colours in `app.css`. The first one holds without a choice.
pub const COLOURS: [&str; 5] = ["blau", "gruen", "violett", "orange", "kontrast"];

pub const SCHEDULE: &str = "zeitplan.yaml";

/// What an area may say about its runs.
const AREA_TIMES: &[&str] = &["taeglich", "wochentage", "monatstage", "alle_minuten", "bei_datei", "nach", "wiederholen"];

/// The schedule of the whole project, and that of what belongs to no area.
fn read_schedule(root: &Path, problems: &mut Vec<Problem>) -> std::io::Result<(Option<Schedule>, Option<Schedule>)> {
    let both = alone(root, SCHEDULE, problems, |r| {
        r.only(&["taeglich", "wochentage", "monatstage", "alle_minuten", "alle_sekunden", "bei_datei", "wiederholen", SHARED]);
        let shared = r.get(SHARED).map(|n| n.line);
        let entries = r.entries_of(SHARED, "Ladezeiten, etwa {taeglich: [\"04:00\"]}");
        let shared = shared.and_then(|line| {
            let mut r = Reader { file: r.file.clone(), entries, line, problems: r.problems };
            r.only(AREA_TIMES);
            r.area_times()
        });
        let mut s = r.times();
        if let Some((text, line)) = r.text("alle_sekunden") {
            s.quick = text.parse().ok().filter(|m| (5..=3600).contains(m)).map(|n| (n, line));
            if s.quick.is_none() {
                r.problem(line, "'alle_sekunden' muss eine Zahl von 5 bis 3600 sein");
            }
        }
        if r.entries.is_empty() {
            r.problem(r.line, "die Datei braucht 'taeglich', 'alle_minuten', 'bei_datei' oder 'alle_sekunden'");
        } else if s.again.is_some() && !s.has_trigger() {
            r.problem(r.line, "'wiederholen' gilt für Läufe nach 'taeglich', 'alle_minuten' oder 'bei_datei', und davon ist nichts angegeben");
        }
        (Some(s).filter(|s| s.has_trigger() || s.quick.is_some()), shared)
    })?;
    Ok(both.unwrap_or_default())
}

fn read_test_rules(root: &Path, problems: &mut Vec<Problem>) -> std::io::Result<TestRules> {
    let rules = alone(root, TestRules::FILE, problems, |r| {
        r.only(&["hoechstens", "auswahl", "felder", "tabellen"]);
        let mut rules = TestRules::default();
        if let Some((text, line)) = r.text("hoechstens") {
            rules.most = text.parse().ok().filter(|n| (1..=TestRules::MOST).contains(n));
            if rules.most.is_none() {
                r.problem(line, format!("'hoechstens' ist die größte Zahl von Zeilen je Tabelle, von 1 bis {}", TestRules::MOST));
            }
        }
        for (name, node) in r.entries_of("auswahl", "Merkmale mit Prozenten, etwa kunde: 10") {
            match &node.value {
                Value::Text(t) if t.parse().is_ok_and(|n: u32| (1..=100).contains(&n)) => rules.share.push((name, t.parse().unwrap_or(100), node.line)),
                _ => r.problem(node.line, format!("'{name}' braucht eine ganze Zahl von 1 bis 100: So viel Prozent der Werte kommen mit")),
            }
        }
        rules.fields = r.guards("felder");
        for (name, node) in r.entries_of("tabellen", "Rohdaten mit ihren Feldern, etwa kunden_roh: {ort: offen}") {
            let line = node.line;
            let mut t = TestTable { name, line, without: false, fields: Vec::new() };
            match node.value {
                Value::Text(what) if what == "leer" => t.without = true,
                Value::Map(_) => {
                    let entries = vec![(t.name.clone(), node)];
                    t.fields = Reader { file: r.file.clone(), entries, line, problems: r.problems }.guards(&t.name);
                }
                _ => r.problem(line, format!("'{}' braucht Felder, etwa {{ort: offen}}, oder 'leer': Dann kommt keine Zeile mit", t.name)),
            }
            rules.tables.push(t);
        }
        rules
    })?;
    Ok(rules.unwrap_or_default())
}

fn read_table(root: &Path, r: &mut Reader) -> Option<Table> {
    r.required("art")?;
    let kind = r.one_of("art", &[("rohdaten", Kind::Raw), ("bestand", Kind::State), ("bewegungen", Kind::Movements)])?;
    let mut t = Table {
        kind,
        about: r.about(),
        line: r.line,
        format: Default::default(),
        file: String::new(),
        part: Default::default(),
        turn: None,
        origin: None,
        fields: Vec::new(),
        key: Vec::new(),
        attributes: Vec::new(),
        whole: false,
        sort_out: false,
        max_age: None,
        rules: Vec::new(),
        sql: Default::default(),
        valid: None,
        order: None,
        deleted: None,
    };
    if kind == Kind::Raw {
        let from_cloud = r.get("quelle").is_some() && r.get("datei").is_some() && ["abfrage", "thema", "entitaet", "aenderungen_von", "abruf"].iter().all(|k| r.get(k).is_none());
        let from_database = r.get("quelle").is_some() && !from_cloud;
        let from_stream = from_database && ["thema", "entitaet", "abruf"].iter().any(|k| r.get(k).is_some());
        let from_log = from_database && r.get("aenderungen_von").is_some();
        if from_log {
            r.only(&["tabelle", "beschreibung", "art", "quelle", "aenderungen_von", "felder", "falsche_zeilen", "hoechstens_alt"]);
        } else if from_database && r.get("abruf").is_some() {
            r.only(&["tabelle", "beschreibung", "art", "quelle", "abruf", "sende", "graphql", "kopfzeilen", "eintraege", "zeilen_aus", "seiten", "neu_ab", "ueberlappung", "felder", "falsche_zeilen", "hoechstens_alt"]);
        } else if from_stream {
            r.only(&["tabelle", "beschreibung", "art", "quelle", if r.get("entitaet").is_some() { "entitaet" } else { "thema" }, "zeilen_aus", "felder", "falsche_zeilen", "hoechstens_alt"]);
        } else if from_database {
            r.only(&["tabelle", "beschreibung", "art", "quelle", "abfrage", "aenderungen_von", "neu_ab", "ueberlappung", "felder", "falsche_zeilen", "hoechstens_alt"]);
        } else {
            r.only(&["tabelle", "beschreibung", "art", "datei", "quelle", "trennzeichen", "dezimalzeichen", "datumsformat", "zeichensatz", "felder", "falsche_zeilen", "blatt", "kopfzeile", "spalten_zu_zeilen", "lieferung", "hoechstens_alt"]);
        }
        if let Some((s, line)) = r.text("trennzeichen") {
            match s.chars().collect::<Vec<_>>()[..] {
                [c] if c.is_ascii() && !matches!(c, '"' | '\n' | '\r') => t.format.separator = c,
                _ => r.problem(line, "'trennzeichen' muss ein einzelnes Zeichen sein, etwa \";\""),
            }
        }
        if let Some(c) = r.one_of("dezimalzeichen", &[(",", ','), (".", '.')]) {
            t.format.decimal = c;
        }
        let mut dates = crate::csv::DateFormat::ALL.map(|d| (d.name(), d)).to_vec();
        // The default reads both.
        dates.push(("JJJJMMTT", crate::csv::DateFormat::Iso));
        t.format.date = r.one_of("datumsformat", &dates).unwrap_or(t.format.date);
        t.format.latin = r.one_of("zeichensatz", &[("utf-8", false), ("windows-1252", true)]).unwrap_or(false);
        t.whole = r.one_of("lieferung", &[("ergaenzend", false), ("vollstaendig", true)]).unwrap_or(false);
        if let Some((text, line)) = r.text("hoechstens_alt") {
            t.max_age = MaxAge::read(text);
            if t.max_age.is_none() {
                r.problem(line, "'hoechstens_alt' muss so aussehen: 30 Minuten, 26 Stunden oder 7 Tage, mindestens 5 Minuten und höchstens 365 Tage");
            }
        }
        t.sort_out = r.one_of("falsche_zeilen", &[("abbrechen", false), ("aussortieren", true)])
            // Nobody can take back a message, so a wrong one would stop all runs from then on.
            .unwrap_or(from_stream || from_log);
        let known: &[&str] = if from_stream || from_log { &["typ", "spalte", "beschreibung", "aus_nachricht"] } else if from_database { &["typ", "spalte", "beschreibung"] } else { &["typ", "spalte", "beschreibung", "aus_dateiname", "aus_blatt"] };
        t.fields = r.fields("felder", known);
        for f in &t.fields {
            if [crate::build::DELIVERY, crate::build::CHECKSUM].contains(&f.name.as_str()) {
                r.problem(f.line, format!("den Namen '{}' vergibt die Plattform selbst", f.name));
            }
        }
        for f in t.fields.iter().filter(|f| f.message.as_ref().is_some_and(|m| if from_log { !m.is_logged() } else { *m == About::Gone })) {
            r.problem(f.line, format!("'{}': 'aus_nachricht' gibt es hier so nicht. Bei 'aenderungen_von' gehen nummer, zeit und geloescht, und geloescht nur dort", f.name));
        }
        if from_database {
            t.origin = Some(read_origin(root, r, &t)?);
            return Some(t);
        }
        let mut sheets = r.list("blatt").into_iter().map(|s| s.0);
        (t.part.sheet, t.part.more) = (sheets.next(), sheets.collect());
        t.part.told = !t.part.more.is_empty() || t.fields.iter().any(|f| f.heading == SHEET);
        if let Some((text, line)) = r.text("kopfzeile") {
            match text.parse() {
                Ok(n) if n > 0 => t.part.header = n,
                _ => r.problem(line, "'kopfzeile' muss die Nummer der Zeile mit den Überschriften sein"),
            }
        }
        t.turn = read_turn(r, &t.fields);
        if from_cloud {
            let (source, line) = r.required("quelle")?;
            check_source(r, &source, line);
            t.origin = Some(Origin { source, sql: Default::default(), since: None, topic: None, log: None, request: None });
        }
        let (file, line) = r.required("datei")?;
        t.file = if from_cloud { file } else { inside(r, file, line)? };
        let stars = t.file.matches('*').count();
        if from_cloud {
            if t.file.split('/').any(|p| p.is_empty() || p.matches('*').count() > 1) || t.file.contains("://") {
                r.problem(line, "'datei' ist mit 'quelle' ein Pfad unterhalb ihrer Adresse, etwa umsatz/*.csv oder umsatz/jahr=*/*.parquet. Jeder Teil darf ein * enthalten");
            }
            for f in t.fields.iter().filter(|f| f.from_name && f.star >= stars.max(1)) {
                r.problem(f.line, format!("'{}' kommt aus dem {}. * in 'datei', dort stehen aber nur {stars}", f.name, f.star + 1));
            }
        } else if let Some(f) = t.fields.iter().find(|f| f.star > 0) {
            r.problem(f.line, "mehrere * gibt es nur in 'datei' einer Quelle in der Cloud. Hier muss es 'aus_dateiname: ja' heißen");
        } else if stars > 1 || stars == 1 && !t.file.rsplit('/').next().unwrap_or("").contains('*') {
            r.problem(line, "'datei' darf ein einziges * enthalten, und nur im Namen der Datei, etwa daten/absatz_*.csv");
        }
        if let Some(f) = t.fields.iter().find(|f| f.from_name && stars == 0) {
            r.problem(f.line, format!("'{}' kommt aus dem Namen der Datei, aber in 'datei' steht kein *", f.name));
        }
        use crate::source::Kind::{Csv, Excel};
        let kind = crate::source::kind(&t.file);
        let mut only = |keys: &[&str], fits: bool, whose: &str| {
            for (key, line) in r.entries.iter().map(|(k, n)| (k.clone(), n.line)).collect::<Vec<_>>() {
                if !fits && keys.contains(&key.as_str()) {
                    r.problem(line, format!("'{key}' gibt es nur für {whose}"));
                }
            }
        };
        only(&["trennzeichen", "dezimalzeichen", "datumsformat", "zeichensatz"], kind == Csv, "CSV-Dateien");
        only(&["blatt"], kind == Excel, "Excel-Dateien");
        if let Some(f) = t.fields.iter().find(|f| f.heading == SHEET && kind != Excel) {
            r.problem(f.line, "'aus_blatt' gibt es nur für Excel-Dateien");
        }
        return Some(t);
    }
    if kind == Kind::State {
        r.only(&["tabelle", "beschreibung", "art", "schluessel", "felder", "kennzahlen", "regeln", "aus", "gilt", "reihenfolge", "geloescht"]);
        t.key = r.required_list("schluessel");
        t.order = r.text("reihenfolge");
        t.deleted = r.text("geloescht");
        t.attributes = r.list("felder");
        // Master data often has none.
        if r.get("kennzahlen").is_some() {
            t.fields = r.fields("kennzahlen", &["typ", "aktualisieren", "einheit", "bezeichnung", "beschreibung", "zusammenfassen", "nachkommastellen"]);
        }
    } else {
        r.only(&["tabelle", "beschreibung", "art", "merkmale", "kennzahlen", "regeln", "aus", "gilt"]);
        t.key = r.required_list("merkmale");
        t.fields = r.fields("kennzahlen", &["typ", "einheit", "bezeichnung", "beschreibung", "zusammenfassen", "nachkommastellen"]);
    }
    t.rules = r.rules();
    t.valid = r.validity();
    for f in &t.fields {
        if !f.ty.is_number() {
            r.problem(f.line, format!("die Kennzahl '{}' muss eine Zahl sein, nicht {}", f.name, f.ty.name()));
        }
    }
    t.sql = read_sql(root, r, "aus")?;
    Some(t)
}

fn read_turn(r: &mut Reader, fields: &[Field]) -> Option<Turn> {
    const EXAMPLE: &str = "'spalten_zu_zeilen' muss so aussehen: {feld: monat, wert: betrag, spalten: {Jan: 1, Feb: 2}}";
    let node = r.get("spalten_zu_zeilen")?;
    let Value::Map(entries) = node.value else {
        r.problem(node.line, EXAMPLE);
        return None;
    };
    let mut inner = Reader { file: r.file.clone(), entries, line: node.line, problems: r.problems };
    inner.only(&["feld", "wert", "spalten"]);
    let (field, value) = (inner.required("feld")?, inner.required("wert")?);
    let mut known = |(name, line): &(String, usize)| {
        let found = fields.iter().find(|f| f.name == *name);
        if found.is_none() {
            let hint = hint(name, fields.iter().map(|f| f.name.as_str()));
            inner.problem(*line, format!("'{name}' steht nicht in 'felder'{hint}"));
        }
        found.map(|f| f.ty)
    };
    let (ty, _) = (known(&field)?, known(&value)?);
    if field.0 == value.0 {
        inner.problem(value.1, "'feld' und 'wert' müssen zwei verschiedene Felder sein");
    }
    let Some(Node { value: Value::Map(columns), .. }) = inner.get("spalten") else {
        inner.problem(node.line, EXAMPLE);
        return None;
    };
    let mut out = Vec::new();
    for (heading, node) in columns {
        let v = match &node.value {
            Value::Text(t) => crate::csv::value(t, ty, &Default::default()),
            _ => None,
        };
        match v {
            Some(v) => out.push((heading, v)),
            None => inner.problem(node.line, format!("was \"{heading}\" bedeutet, muss ein Wert vom Typ {} für '{}' sein", ty.name(), field.0)),
        }
    }
    Some(Turn { field: field.0, value: value.0, columns: out })
}

/// The file that `key` names, and the SQL in it.
fn read_sql(root: &Path, r: &mut Reader, key: &str) -> Option<(String, String)> {
    let (file, line) = r.required(key)?;
    let file = inside(r, file, line)?;
    match std::fs::read_to_string(root.join(&file)) {
        Ok(sql) => Some((file, sql)),
        Err(e) => {
            r.problem(line, format!("{file} ist nicht lesbar: {e}"));
            None
        }
    }
}

fn check_source(r: &mut Reader, source: &str, line: usize) {
    if !is_name(source) {
        // Not quoted, because somebody may have put an address with a password here.
        r.problem(line, "'quelle' ist nur ein Name aus Kleinbuchstaben, Ziffern und _. Adresse und Passwort gehören nicht in das Modell, \
                         sondern werden eingerichtet mit: jssdb app quelle PROJEKT NAME ADRESSE");
    }
}

fn read_origin(root: &Path, r: &mut Reader, t: &Table) -> Option<Origin> {
    let (source, line) = r.required("quelle")?;
    check_source(r, &source, line);
    if let Some((name, line)) = r.text("aenderungen_von") {
        if name.trim().is_empty() {
            r.problem(line, "'aenderungen_von' ist leer. Dort steht der Name der Tabelle in der Quelle, etwa verkauf.auftrag");
        }
        return Some(Origin { source, sql: Default::default(), since: None, topic: None, log: Some(name), request: None });
    }
    if r.get("abruf").is_some() {
        return read_request(r, t, source);
    }
    let service = r.get("entitaet").is_some();
    let key = if service { "entitaet" } else { "thema" };
    if let Some((name, line)) = r.text(key) {
        if name.trim().is_empty() {
            r.problem(line, format!("'{key}' ist leer"));
        }
        let topic = Some(Topic { name, list: r.text("zeilen_aus").map(|t| t.0), service });
        return Some(Origin { source, sql: Default::default(), since: None, topic, log: None, request: None });
    }
    let mut since = None;
    if let Some((name, line)) = r.text("neu_ab") {
        // Of a column whose type is wrong there is a message already.
        if let Some(f) = t.fields.iter().find(|f| f.name == name) {
            if f.ty.ty != DataType::Int64 || matches!(f.ty.meaning, Meaning::Decimal(_)) {
                r.problem(line, format!("'neu_ab' braucht eine Spalte vom Typ ganzzahl, datum oder zeitpunkt, '{name}' ist {}", f.ty.name()));
            }
        } else if !r.names("felder").contains(&name) {
            let hint = hint(&name, t.fields.iter().map(|f| f.name.as_str()));
            r.problem(line, format!("'neu_ab' muss eine Spalte aus 'felder' nennen, '{name}' steht dort nicht{hint}"));
        }
        if t.sort_out {
            let line = r.get("falsche_zeilen").map_or(line, |n| n.line);
            r.problem(line, "mit 'neu_ab' lassen sich falsche Zeilen nicht aussortieren. Lass sie in der Abfrage weg");
        }
        since = Some(Since { field: name, overlap: 0 });
    }
    if let Some((text, line)) = r.text("ueberlappung") {
        match (text.parse(), &mut since) {
            (_, None) => r.problem(line, "'ueberlappung' braucht 'neu_ab'"),
            (Ok(n), Some(s)) => s.overlap = n,
            _ => r.problem(line, "'ueberlappung' muss eine ganze Zahl sein: Nummern, Tage oder Minuten, je nach Typ von 'neu_ab'"),
        }
    }
    Some(Origin { source, sql: read_sql(root, r, "abfrage")?, since, topic: None, log: None, request: None })
}

/// What a table takes from a REST service.
fn read_request(r: &mut Reader, t: &Table, source: String) -> Option<Origin> {
    let (path, line) = r.required("abruf")?;
    if let Some(why) = rest::check_path(&path) {
        r.problem(line, why);
    }
    let (sent, query) = (r.text("sende"), r.text("graphql"));
    if let (Some(_), Some((_, line))) = (&sent, &query) {
        r.problem(*line, "'sende' und 'graphql' gehen nicht zusammen");
    }
    let graphql = query.is_some();
    let body = match (sent, query) {
        (Some((text, line)), _) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) if v.is_object() || v.is_array() => Some(v),
            Ok(_) => {
                r.problem(line, "'sende' muss ein Objekt in JSON sein, etwa '{\"limit\": 100}'");
                None
            }
            Err(e) => {
                r.problem(line, format!("'sende' ist kein JSON: {e}. Schreib es in einfache Anführungszeichen oder hinter 'sende: |' in eigene Zeilen"));
                None
            }
        },
        (None, Some((text, _))) => Some(serde_json::json!({"query": text, "variables": {}})),
        (None, None) => None,
    };
    let mut heads = Vec::new();
    match r.get("kopfzeilen").map(|n| (n.value, n.line)) {
        None => {}
        Some((Value::Map(entries), _)) => for (name, node) in entries {
            let Value::Text(value) = node.value else {
                r.problem(node.line, format!("'{name}' braucht einen Wert"));
                continue;
            };
            if let Some(why) = rest::check_head(&name, &value) {
                r.problem(node.line, why);
            }
            heads.push((name, value));
        },
        Some((_, line)) => r.problem(line, "'kopfzeilen' muss so aussehen: {Accept-Language: de}"),
    }
    let keyed = t.fields.iter().any(|f| f.message == Some(About::Key));
    let entries = r.text("eintraege").map(|e| e.0);
    if let Some(f) = t.fields.iter().find(|f| f.message == Some(About::Key)).filter(|_| entries.is_none()) {
        r.problem(f.line, "'aus_nachricht: schluessel' ist hier der Name eines Eintrags. Nenne mit 'eintraege' das Objekt, in dem sie stehen");
    }
    let pages = read_pages(r);
    let named = match &pages {
        Some(Pages::Mark { parameter, .. } | Pages::Last { parameter, .. } | Pages::Number { parameter, .. } | Pages::Offset(parameter)) => Some(parameter),
        _ => None,
    };
    if let (Some(n), true) = (r.get("seiten"), named.is_some_and(|p| rest::is_method(p))) {
        r.problem(n.line, rest::METHOD);
    }
    let (since, ask) = read_news(r, t).unzip();
    if since.is_none() && let Some(n) = r.get("ueberlappung") {
        r.problem(n.line, "'ueberlappung' braucht 'neu_ab'");
    }
    let topic = Some(Topic { name: path.clone(), list: r.text("zeilen_aus").map(|t| t.0), service: true });
    Some(Origin { source, sql: Default::default(), since, topic, log: None, request: Some(Request { path, body, graphql, heads, entries, keyed, pages, since: ask }) })
}

/// The entries of a map that belongs to `key`, or a message with an example.
fn part<'a>(r: &'a mut Reader, key: &str, known: &[&str], example: &str) -> Option<Reader<'a>> {
    let node = r.get(key)?;
    let Value::Map(entries) = node.value else {
        r.problem(node.line, format!("'{key}' muss so aussehen: {example}"));
        return None;
    };
    let mut inner = Reader { file: r.file.clone(), entries, line: node.line, problems: r.problems };
    inner.only(known);
    Some(inner)
}

fn read_pages(r: &mut Reader) -> Option<Pages> {
    const WAYS: &str = "{verweis: kopfzeile}, {verweis: PFAD}, {merker: PFAD, parameter: NAME}, {letzte: PFAD, parameter: NAME}, {nummer: NAME} oder {versatz: NAME}";
    let mut r = part(r, "seiten", &["verweis", "merker", "letzte", "parameter", "solange", "nummer", "ab", "versatz"], WAYS)?;
    let ways: Vec<_> = ["verweis", "merker", "letzte", "nummer", "versatz"].into_iter().filter(|w| r.get(w).is_some()).collect();
    let line = r.line;
    let [way] = ways[..] else {
        r.problem(line, format!("'seiten' braucht genau eines davon: {WAYS}"));
        return None;
    };
    let fits: &[&str] = match way {
        "merker" | "letzte" => &["parameter", "solange"],
        "nummer" => &["ab"],
        _ => &[],
    };
    for key in ["parameter", "solange", "ab"].into_iter().filter(|k| !fits.contains(k)) {
        if let Some(n) = r.get(key) {
            r.problem(n.line, format!("'{key}' gehört nicht zu '{way}'"));
        }
    }
    let value = r.required(way)?.0;
    let more = r.text("solange").map(|t| t.0);
    Some(match way {
        "verweis" if value == "kopfzeile" => Pages::Header,
        "verweis" => Pages::Address(value),
        "merker" => Pages::Mark { at: value, parameter: r.required("parameter")?.0, more },
        "letzte" => Pages::Last { field: value, parameter: r.required("parameter")?.0, more },
        "versatz" => Pages::Offset(value),
        _ => {
            let first = r.text("ab").map_or(Some(1), |(t, line)| {
                let n = t.parse().ok();
                if n.is_none() {
                    r.problem(line, "'ab' ist die Nummer der ersten Seite, 0 oder 1");
                }
                n
            })?;
            Pages::Number { parameter: value, first }
        }
    })
}

fn read_news(r: &mut Reader, t: &Table) -> Option<(Since, Ask)> {
    const EXAMPLE: &str = "{feld: geaendert_am, parameter: updated_since}";
    let overlap = match r.text("ueberlappung").map(|(t, line)| (t.parse(), line)) {
        None => 0,
        Some((Ok(n), _)) => n,
        Some((Err(_), line)) => {
            r.problem(line, "'ueberlappung' muss eine ganze Zahl sein: Nummern, Tage oder Minuten, je nach Typ des Feldes in 'neu_ab'");
            0
        }
    };
    let mut r = part(r, "neu_ab", &["feld", "parameter", "wert", "form", "beginn"], EXAMPLE)?;
    let (name, line) = r.required("feld")?;
    let (parameter, at) = r.required("parameter")?;
    if rest::is_method(&parameter) {
        r.problem(at, rest::METHOD);
    }
    let Some(f) = t.fields.iter().find(|f| f.name == name) else {
        let hint = hint(&name, t.fields.iter().map(|f| f.name.as_str()));
        r.problem(line, format!("'neu_ab' muss ein Feld aus 'felder' nennen, '{name}' steht dort nicht{hint}"));
        return None;
    };
    if f.ty.ty != DataType::Int64 || matches!(f.ty.meaning, Meaning::Decimal(_)) || f.message.is_some() {
        r.problem(line, format!("'neu_ab' braucht ein Feld aus dem Eintrag vom Typ ganzzahl, datum oder zeitpunkt, das ist '{name}' nicht"));
    }
    let form = r.one_of("form", &Form::NAMES);
    if f.ty == Type::INTEGER && let Some(n) = r.get("form") {
        r.problem(n.line, format!("'form' gibt es nur für Zeiten. Ist '{name}' eine Zeit in Sekunden seit 1970, dann nimm den Typ zeitpunkt"));
    }
    let value = r.text("wert").map_or(rest::PLACE.to_string(), |(v, line)| {
        if !v.contains(rest::PLACE) {
            r.problem(line, format!("in 'wert' muss {} stehen, etwa \"updated >= {}\"", rest::PLACE, rest::PLACE));
        }
        v
    });
    let start = r.text("beginn").map(|b| b.0);
    let ask = Ask { heading: f.heading.clone(), ty: f.ty, parameter, value, form, start };
    Some((Since { field: name, overlap }, ask))
}

/// A path that stays inside the project, also on Windows.
fn inside(r: &mut Reader, file: String, line: usize) -> Option<String> {
    let file = file.replace('\\', "/");
    let parts_ok = file.split('/').all(|p| !matches!(p, "" | "." | "..") && !p.contains(':'));
    if !parts_ok {
        r.problem(line, format!("'{file}' muss ein Pfad innerhalb des Projekts sein, etwa daten/absatz.csv"));
    }
    // Otherwise a report could show hashed passwords.
    let first = file.split('/').next().unwrap_or("").trim_end_matches(['.', ' ']).to_ascii_lowercase();
    if ["zugang", "datenbank"].contains(&first.as_str()) {
        r.problem(line, format!("der Ordner '{first}' gehört der Plattform"));
        return None;
    }
    parts_ok.then_some(file)
}

/// Read every YAML file of a folder. A missing folder is an empty one.
fn each<T>(
    root: &Path,
    (folder, key): (&str, &str),
    (problems, belongs): (&mut Vec<Problem>, &mut Belongs),
    mut read: impl FnMut(&mut Reader) -> Option<T>,
) -> std::io::Result<BTreeMap<String, T>> {
    let mut found = BTreeMap::new();
    let dir = root.join(folder);
    if !dir.is_dir() {
        return Ok(found);
    }
    let mut paths = std::fs::read_dir(dir)?.map(|e| e.map(|e| e.path())).collect::<Result<Vec<_>, _>>()?;
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let file = format!("{folder}/{name}");
        let Some(stem) = name.strip_suffix(".yaml") else {
            if name.ends_with(".yml") {
                problems.push(Problem { file, line: 1, message: "die Endung muss .yaml sein".into() });
            }
            continue;
        };
        let mut fail = |line, message| problems.push(Problem { file: file.clone(), line, message });
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                fail(1, format!("nicht lesbar: {e}"));
                continue;
            }
        };
        let node = match yaml::parse(text.trim_start_matches('\u{feff}')) {
            Ok(n) => n,
            Err((line, m)) => {
                fail(line, m);
                continue;
            }
        };
        let Value::Map(entries) = node.value else {
            fail(node.line, format!("die Datei muss mit '{key}: {stem}' beginnen"));
            continue;
        };
        // Every part can have one, so their readers need not know about it.
        let (own, entries): (Vec<_>, Vec<_>) = entries.into_iter().partition(|(k, _)| k == AREAS.1 && key != AREAS.1);
        let mut r = Reader { file, entries: own, line: node.line, problems };
        if let Some((area, line)) = r.text(AREAS.1).filter(|(a, _)| a != crate::area::SHARED) {
            belongs.insert((folder.into(), stem.into()), (area, line));
        }
        r.entries = entries;
        if let Some((n, line)) = r.required(key) {
            if !is_name(&n) {
                r.problem(line, name_rule(&n));
            } else if n != stem {
                r.problem(line, format!("'{n}' muss so heißen wie die Datei, also '{stem}'"));
            }
        }
        if let Some(t) = read(&mut r) {
            found.insert(stem.into(), t);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slips_are_recognized() {
        assert_eq!(similar("schlussel", ["schluessel", "art"]), Some("schluessel"));
        assert_eq!(similar("xyzabc", ["schluessel", "art"]), None);
        assert_eq!(similar("a", []), None);
    }

    #[test]
    fn types_have_one_name() {
        for n in ["text", "ganzzahl", "gleitkomma", "ja_nein", "datum", "zeitpunkt", "dezimal(15,2)", "dezimal(18,18)"] {
            assert_eq!(Type::parse(n).unwrap().name(), n);
        }
        for n in ["", "Text", "dezimal", "dezimal(19,2)", "dezimal(2,3)"] {
            assert_eq!(Type::parse(n), None, "{n}");
        }
    }
}
