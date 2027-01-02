use crate::lexer::{Tok, Token};
use crate::{Res, semantic, syntax, too_large, unsupported};
use jssdb_jqir::{AggFunc, ArithOp, CallFn, CmpOp, DatePart, FrameFunc, FrameUnit, MAX_DEPTH, MAX_PAD, MAX_REGEXES, Share, TextFn, WindowFunc};
use crate::types::{Step, Type, Unit};
use jssdb_types::zone::Zone;
use jssdb_types::{Meaning, Value, View, decimal, long, time::MICROS_PER_DAY};
use crate::params::{Inferred, Params};
use crate::Environment;
use jssdb_storage::ONE_ROW;
use std::rc::Rc;



/// More than any sensible statement needs, so that short names for long windows cannot keep the parser busy.
const MAX_REREAD: usize = 1 << 20;

/// Each makes the plans of a MERGE deeper.
const MAX_WHENS: usize = 16;

/// For everything that people try instead.
pub const BETWEEN_TIMES: &str = "for the time between two points in time write EXTRACT(EPOCH FROM later - earlier), which gives seconds, \
                                 or DATE_DIFF('hour', earlier, later), which counts how many hours have begun in between";

/// What to write instead of a function that does not exist. Assistants that write SQL read this, too.
fn instead_of(function: &str) -> Option<&'static str> {
    Some(match function {
        "first" | "last" | "arbitrary" => "ARG_MIN(x, y) and ARG_MAX(x, y) take the x with the smallest and the largest y, ANY_VALUE(x) any",
        "quantile" | "percentile" | "approx_quantile" | "percentile_approx" | "approx_percentile" => {
            "write QUANTILE_CONT(x, 0.9) to interpolate between two values, or QUANTILE_DISC(x, 0.9) to take one of them"
        }
        "approx_count_distinct" | "count_distinct" | "uniq" | "uniqexact" => "write COUNT(DISTINCT x)",
        "topk" | "approx_top_k" | "most_common" => "MODE(x) gives the most frequent value; for more of them, group by x and number the groups with ROW_NUMBER() OVER (ORDER BY COUNT(*) DESC)",
        "array_agg" | "list" => "STRING_AGG(x, ', ' ORDER BY x) joins the values to a text",
        "decode" => "write CASE x WHEN 1 THEN 'one' ELSE 'other' END",
        "mid" => "write SUBSTRING(s, 1, 3) with the first position and the length",
        "regexp_matches" | "regexp_like" => "write s LIKE '%text%', or CONTAINS(s, 'text')",
        "dayofweek" | "weekday" | "dow" => "EXTRACT(ISODOW FROM t) is 1 on Mondays and 7 on Sundays, EXTRACT(DOW FROM t) 0 on Sundays",
        "getdate" | "sysdate" | "curdate" | "systimestamp" | "getutcdate" => "CURRENT_DATE is today and NOW() the point in time, both in UTC",
        "log2" => "write LN(x) / LN(2)",
        "strftime" | "to_char" | "date_format" | "format" => "write CAST(t AS VARCHAR), which gives 2027-01-31, and SUBSTRING of that",
        _ => return None,
    })
}

/// Words that cannot be used as identifiers without quotes.
const RESERVED: [&str; 38] = [
    "SELECT", "FROM", "WHERE", "GROUP", "HAVING", "ORDER", "BY", "LIMIT", "AS", "ON", "JOIN",
    "INNER", "AND", "OR", "NOT", "IN", "IS", "NULL", "BETWEEN", "TRUE", "FALSE", "CAST", "ASC",
    "DESC", "CASE", "WHEN", "THEN", "ELSE", "END", "LIKE", "CROSS", "INTERVAL", "UNION", "ALL",
    "INTERSECT", "EXCEPT", "WINDOW", "QUALIFY",
];
/// Also reserved: they start or join constructs that are not implemented.
const UNSUPPORTED: [&str; 28] = [
    "LEFT", "RIGHT", "FULL", "OUTER", "NATURAL", "ASOF", "SEMI", "ANTI", "POSITIONAL",
    "LATERAL", "USING", "DISTINCT", "ANY", "SOME", "OFFSET",
    "FETCH", "WITH", "OVER", "FILTER", "ILIKE", "SIMILAR",
    "GLOB", "EXISTS", "VALUES", "COLLATE", "TABLESAMPLE", "ISNULL", "NOTNULL",
];

/// Sets of keys, by their places.
pub type Sets = Vec<Vec<usize>>;

#[derive(Clone, Debug, Default)]
pub struct Select {
    pub distinct: bool,
    /// DISTINCT ON: of the rows that are equal in these, only the first stays.
    pub on: Vec<Ast>,
    pub items: Vec<Item>,
    pub from: Vec<Source>,
    pub filter: Option<Ast>,
    pub group: Vec<Ast>,
    /// With ROLLUP, CUBE or GROUPING SETS: each time the rows are grouped by these keys, and the others are NULL.
    pub sets: Option<Sets>,
    pub having: Option<Ast>,
    /// What rows have to fulfil once the window functions are computed.
    pub qualify: Option<Box<Ast>>,
    pub order: Vec<Order>,
    pub limit: Option<u64>,
    pub offset: u64,
}

impl Select {
    /// `SELECT * FROM input`.
    pub fn all_of(input: Input, pos: usize) -> Select {
        let from = Source { input, name: None, columns: vec![], pos, on: None, join: Join::Inner, using: vec![], apart: true };
        let items = vec![Item::Star { table: None, pos }];
        Select { items, from: vec![from], ..Select::default() }
    }
    /// What is computed last: DISTINCT ON and ORDER BY.
    pub fn last(&self) -> impl Iterator<Item = &Ast> {
        self.on.iter().chain(self.order.iter().map(|o| &o.ast))
    }
}

#[derive(Clone, Debug)]
pub enum Item {
    /// `*` or `table.*`.
    Star { table: Option<String>, pos: usize },
    Expr { ast: Ast, alias: Option<String>, name: String },
}

#[derive(Clone, Debug)]
pub struct Source {
    pub input: Input,
    /// Alias, or else the table name.
    pub name: Option<String>,
    /// New names for the first columns.
    pub columns: Vec<String>,
    pub pos: usize,
    pub on: Option<Ast>,
    pub join: Join,
    /// Columns that it has in common with the sources it is joined to. `on` says that they are equal.
    pub using: Vec<(usize, String)>,
    /// It is not joined to those before it, but stands behind a comma or first.
    pub apart: bool,
}

/// In place of a table in the conditions that USING stands for: the sources before the joined one, and itself.
/// No statement can write these.
pub const BEFORE: &str = "\0before";
pub const HERE: &str = "\0here";

/// How a source is joined to those before it. All but `Inner` have a condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Inner,
    Left,
    Right,
    Full,
}

#[derive(Clone, Debug)]
pub enum Input {
    Table(String),
    /// In parentheses, or defined by WITH and then shared by all who use it.
    Subquery(Rc<Select>),
    /// The rows of all parts. Repeated rows of the first `distinct` parts together are dropped.
    Union { parts: Vec<Select>, distinct: usize },
    /// The rows of the first part that are in every other one, or in none if `except`. Each once, or
    /// with `all` as often as in the part that has it least, or as it is left over.
    Compared { parts: Vec<Select>, except: bool, all: bool },
    Pivot(Rc<Pivot>),
    Unpivot(Rc<Unpivot>),
    /// Defined by WITH RECURSIVE.
    Recursive(Rc<Recursive>),
    /// In the second part of such a definition, with its number: the rows that the last round added.
    Working(usize),
}

/// `source PIVOT (aggregates FOR column IN (values))`.
#[derive(Clone, Debug)]
pub struct Pivot {
    pub source: Source,
    /// The rows are grouped by these, or else by all columns but `used`.
    pub group: Option<Vec<Ast>>,
    pub used: Vec<String>,
    /// Each aggregate for each value.
    pub items: Vec<Item>,
}

/// `source UNPIVOT (value FOR name IN (columns))`: for each of the columns a row with its name and its value.
#[derive(Clone, Debug)]
pub struct Unpivot {
    pub source: Source,
    /// Each with the text that stands for it.
    pub columns: Vec<(usize, String, String)>,
    pub name: String,
    pub value: String,
    /// Also rows where the value is NULL.
    pub nulls: bool,
}

/// `first UNION [ALL] step`, where `step` reads what is being defined.
#[derive(Clone, Debug)]
pub struct Recursive {
    /// Different for each definition of a statement.
    pub number: usize,
    /// New names for the first columns.
    pub columns: Vec<String>,
    pub distinct: bool,
    pub first: Select,
    pub step: Select,
}

#[derive(Clone, Debug)]
pub struct Order {
    pub ast: Ast,
    pub descending: bool,
    pub nulls_first: bool,
}

#[derive(Clone, Debug)]
pub struct Ast {
    pub kind: Kind,
    pub pos: usize,
    pub has_aggregate: bool,
    pub has_subquery: bool,
    pub has_window: bool,
    height: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Func {
    Plain(AggFunc),
    Avg,
    /// COUNT or SUM of the different values.
    Distinct(AggFunc),
    AvgDistinct,
    /// The first argument where the second is largest or smallest. Rows with a NULL in either do not count.
    ArgMax,
    ArgMin,
    /// The most frequent value.
    Mode,
    /// The value below which this share of all values lies.
    Quantile(Share),
    /// The variance: of a sample, so divided by one less than the number of values, and its square root.
    Spread { sample: bool, root: bool },
    /// The texts of the first argument, one after the other, sorted by the others if there are some.
    Collect { distinct: bool, order: Directions },
    /// GROUPING: for each argument, the first being the highest bit, whether the row is not grouped by it.
    Grouping,
}

/// A function that is no aggregate, apart from those with a kind of their own.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Function {
    /// With operands of the types in `CallFn::inputs`.
    Call(CallFn),
    Abs,
    Sign,
    /// The rest of a division, with the sign of the first operand.
    Mod,
    /// To an integer: down, up or towards 0.
    Floor,
    Ceil,
    Trunc,
    /// Of the values that are not NULL.
    Greatest,
    Least,
    Contains,
    StartsWith,
    EndsWith,
    AddMonths,
    LastDay,
    Calendar(Calendar),
}

/// Numbers that follow from the days on which years, months and weeks begin.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Calendar {
    Quarter,
    /// The week with the first Thursday of a year is its first, and weeks begin on Mondays.
    Week,
    /// The year that this week belongs to.
    WeekYear,
    /// 1 to 7 from Monday on.
    Weekday,
    /// 0 to 6 from Sunday on.
    FromSunday,
    YearDay,
}

impl Calendar {
    fn parse(s: &str) -> Option<Calendar> {
        Some(match s.to_ascii_lowercase().as_str() {
            "quarter" => Calendar::Quarter,
            "week" | "weekofyear" => Calendar::Week,
            "isoyear" => Calendar::WeekYear,
            "isodow" => Calendar::Weekday,
            "dow" => Calendar::FromSunday,
            "doy" | "dayofyear" => Calendar::YearDay,
            _ => return None,
        })
    }
}

/// Bit i is for the key i of an order.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Directions {
    pub descending: u16,
    pub nulls_first: u16,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Column { table: Option<String>, name: String },
    Literal(Value),
    /// A value as it is stored, of this type.
    Value(Value, Type),
    /// What a column gets by itself. Only as a whole value in `VALUES` or `SET`.
    Default,
    /// A parameter without a value, whose type is to be found out.
    Param(usize, Inferred),
    Neg(Box<Ast>),
    Arith(ArithOp, Box<Ast>, Box<Ast>),
    Compare(CmpOp, Box<Ast>, Box<Ast>),
    /// Flat, so that long chains stay shallow.
    And(Vec<Ast>),
    Or(Vec<Ast>),
    Not(Box<Ast>),
    IsNull(Box<Ast>),
    /// Operand, low, high.
    Between(Box<[Ast; 3]>),
    In(Box<Ast>, Vec<Ast>),
    InSelect(Box<Ast>, Box<Select>),
    Exists(Box<Select>),
    /// A subquery as a value.
    Scalar(Box<Select>),
    Cast(Box<Ast>, Type),
    TryCast(Box<Ast>, Type),
    /// To so many decimal places.
    Round(Box<Ast>, u8),
    Sqrt(Box<Ast>),
    Func(Function, Vec<Ast>),
    /// The current time, or day: microseconds or days since 1970.
    Now(i64, Type),
    /// The new value of a column of this type.
    Stored(Box<Ast>, Type),
    /// The operand, if any, pairs of condition and result, and the default.
    Case(Option<Box<Ast>>, Vec<(Ast, Ast)>, Option<Box<Ast>>),
    /// The first value that is not NULL.
    Coalesce(Vec<Ast>),
    /// The texts one after the other. If true, NULL as soon as one is NULL, else without those.
    Concat(Vec<Ast>, bool),
    /// NULL if both are equal, else the first.
    NullIf(Box<[Ast; 2]>),
    Text(TextFn, Box<Ast>),
    /// A date or timestamp plus months, days and microseconds.
    Shift { from: Box<Ast>, months: i64, days: i64, micros: i64 },
    Extract(Unit, Box<Ast>),
    DatePart(DatePart, Box<Ast>),
    /// `DATE_TRUNC` to a day or more.
    Begin(DatePart, Box<Ast>),
    /// `AT TIME ZONE`.
    Zone(Zone, Box<Ast>),
    Trunc(Unit, Box<Ast>),
    /// How many units begin after the first and up to the second.
    DateDiff(Step, Box<[Ast; 2]>),
    /// Seconds since 1970, or between two points in time if it is their difference.
    Epoch(Box<Ast>),
    /// Without an argument it is COUNT(*).
    Aggregate(Func, Vec<Ast>),
    Window(Box<Window>),
}

/// `func(arg) OVER (PARTITION BY ... ORDER BY ... frame)`.
#[derive(Clone, Debug)]
pub struct Window {
    pub func: WindowCall,
    pub arg: Option<Ast>,
    /// What LAG and LEAD yield where there is no such row.
    pub default: Option<Ast>,
    pub over: Over,
}

/// What stands behind OVER.
#[derive(Clone, Debug, Default)]
pub struct Over {
    pub partition: Vec<Ast>,
    pub order: Vec<Order>,
    /// `None` is up to the last peer.
    pub frame: Option<Frame>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub pos: usize,
    pub unit: FrameUnit,
    pub from: Edge,
    pub to: Edge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Edge {
    /// The first row of the partition.
    First,
    /// The row itself, and except with ROWS its peers.
    Current,
    Before(Distance),
    After(Distance),
    /// The last row of the partition.
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Distance {
    /// An integer divided by this power of 10.
    Number(i64, u8),
    Micros(i64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WindowCall {
    /// A function that is no aggregate and has no frame.
    Own(WindowFunc),
    /// The number of one of so many parts of about the same size.
    Ntile(i64),
    PercentRank,
    CumeDist,
    /// Over the rows of the frame.
    Aggregate(Func),
    Framed(FrameFunc),
}

impl Kind {
    /// Not those inside a subquery.
    pub fn children(&self) -> Vec<&Ast> {
        match self {
            Kind::Column { .. } | Kind::Literal(_) | Kind::Value(..) | Kind::Now(..) | Kind::Default | Kind::Param(..) | Kind::Exists(_) | Kind::Scalar(_) => vec![],
            Kind::Neg(a) | Kind::Not(a) | Kind::IsNull(a) | Kind::Cast(a, _) | Kind::TryCast(a, _) | Kind::Stored(a, _) | Kind::Epoch(a) | Kind::Round(a, _) | Kind::Sqrt(a) | Kind::Text(_, a)
            | Kind::Extract(_, a) | Kind::DatePart(_, a) | Kind::Begin(_, a) | Kind::Zone(_, a) | Kind::Trunc(_, a) | Kind::Shift { from: a, .. }
            | Kind::InSelect(a, _) => vec![a],
            Kind::Arith(_, a, b) | Kind::Compare(_, a, b) => vec![a, b],
            Kind::And(v) | Kind::Or(v) | Kind::Coalesce(v) | Kind::Concat(v, _) | Kind::Aggregate(_, v) | Kind::Func(_, v) => v.iter().collect(),
            Kind::Between(v) => v.iter().collect(),
            Kind::NullIf(v) | Kind::DateDiff(_, v) => v.iter().collect(),
            Kind::Case(x, whens, other) => {
                let whens = whens.iter().flat_map(|(a, b)| [a, b]);
                x.iter().chain(other).map(|a| &**a).chain(whens).collect()
            }
            Kind::In(a, v) => std::iter::once(&**a).chain(v).collect(),
            Kind::Window(w) => w.arg.iter().chain(&w.default).chain(&w.over.partition).chain(w.over.order.iter().map(|o| &o.ast)).collect(),
        }
    }
}

impl Ast {
    /// Without operands.
    pub fn leaf(pos: usize, kind: Kind) -> Ast {
        Ast { kind, pos, has_aggregate: false, has_subquery: false, has_window: false, height: 1 }
    }
    /// An expression that is not in the text like that.
    pub fn of(pos: usize, kind: Kind) -> Ast {
        let children = kind.children();
        let any = |f: fn(&Ast) -> bool| children.iter().any(|c| f(c));
        let (has_aggregate, has_subquery, has_window) = (any(|c| c.has_aggregate), any(|c| c.has_subquery), any(|c| c.has_window));
        let has_subquery = has_subquery || matches!(kind, Kind::InSelect(..) | Kind::Exists(_) | Kind::Scalar(_));
        let own = if let Kind::Case(_, whens, _) = &kind { whens.len() } else { 1 };
        let height = own + children.iter().map(|c| c.height).max().unwrap_or(0);
        Ast { kind, pos, has_aggregate, has_subquery, has_window, height }
    }
    /// `CAST(self AS ty)`.
    pub fn cast(self, ty: Type) -> Ast {
        self.within(|a| Kind::Cast(a, ty))
    }
    /// As the new value of a column of type `ty`.
    pub fn stored(self, ty: Type) -> Ast {
        self.within(|a| Kind::Stored(a, ty))
    }
    fn within(self, kind: impl FnOnce(Box<Ast>) -> Kind) -> Ast {
        let Ast { pos, has_aggregate, has_subquery, has_window, height, .. } = self;
        Ast { pos, has_aggregate, has_subquery, has_window, height: height + 1, kind: kind(self.into()) }
    }
}

/// The place of the first part that stands for the current time.
pub fn clock_in(a: &Ast) -> Option<usize> {
    if let Kind::Now(..) = a.kind { Some(a.pos) } else { a.kind.children().into_iter().find_map(clock_in) }
}

pub fn for_each_column(a: &Ast, f: &mut dyn FnMut(Option<&str>, &str)) {
    if let Kind::Column { table, name } = &a.kind {
        f(table.as_deref(), name);
    }
    a.kind.children().into_iter().for_each(|c| for_each_column(c, f));
}

/// `DELETE FROM table` if `set` is empty, else `UPDATE table`.
#[derive(Debug)]
pub struct Edit {
    pub table: String,
    pub alias: Option<String>,
    pub pos: usize,
    pub set: Set,
    /// After USING or FROM.
    pub from: Vec<Source>,
    pub filter: Option<Ast>,
}

/// Position and name of a column, and its new value.
pub type Set = Vec<(usize, String, Ast)>;

/// `MERGE INTO table USING source ON on WHEN ...`.
#[derive(Debug)]
pub struct Merge {
    pub table: String,
    pub alias: Option<String>,
    pub pos: usize,
    pub source: Source,
    pub on: Ast,
    pub whens: Vec<When>,
}

/// For the rows of a kind, the first of these whose condition is true.
#[derive(Debug)]
pub struct When {
    pub pos: usize,
    pub kind: Matched,
    pub condition: Option<Ast>,
    pub then: Then,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matched {
    /// A row of the table together with one of the source.
    Both,
    /// A row of the source without one in the table.
    Source,
    /// A row of the table without one in the source.
    Table,
}

#[derive(Debug)]
pub enum Then {
    Nothing,
    Delete,
    Update(Set),
    /// Position and name of each column that gets a value, or all in their order, and the values.
    Insert(Option<Vec<(usize, String)>>, Vec<Ast>),
}

#[derive(Debug)]
pub struct Insert {
    pub table: String,
    pub pos: usize,
    /// Position and name of each column that gets a value; `None` means all in their order.
    pub columns: Option<Vec<(usize, String)>>,
    pub from: InsertFrom,
}

#[derive(Debug)]
pub enum InsertFrom {
    /// Each row with its position.
    Values(Vec<(usize, Vec<Ast>)>),
    /// A query and its position.
    Select(usize, Box<Select>),
}

/// `CREATE` or `DROP` of a table or view.
#[derive(Debug)]
pub struct Define {
    pub name: String,
    pub pos: usize,
    pub action: Action,
}

#[derive(Debug)]
pub enum Action {
    Drop { kind: Of, if_exists: bool, cascade: bool },
    Create(IfExists, Content),
    /// The query is the text from the position on.
    View(IfExists, usize, View),
    /// Each step with its position.
    Alter { if_exists: bool, steps: Vec<(usize, AlterStep)> },
}

/// One change of a table by `ALTER TABLE`.
#[derive(Debug)]
pub enum AlterStep {
    Add { if_not_exists: bool, column: ColumnDef },
    AddConstraint(Constraint),
    DropConstraint { if_exists: bool, name: String, cascade: bool },
    /// NULL if there is no value any more.
    Default(String, Option<Ast>),
    Drop { if_exists: bool, name: String, cascade: bool },
    Rename(String, String),
    /// The text of an expression for the new values.
    Type(String, Type, Option<String>),
    Nullable(String, bool),
    RenameTable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    Table,
    View,
}

impl Of {
    pub fn word(self) -> &'static str {
        if self == Of::Table { "table" } else { "view" }
    }
}

/// What `CREATE` does if there is such a table or view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IfExists {
    Fail,
    /// `IF NOT EXISTS`
    Keep,
    /// `OR REPLACE`
    Replace,
}

#[derive(Debug)]
pub enum Content {
    /// The columns and what concerns the whole table.
    Columns(Vec<ColumnDef>, Vec<Constraint>),
    Select(Box<Select>),
    File(File),
}

#[derive(Debug)]
pub struct ColumnDef {
    pub pos: usize,
    pub name: String,
    pub ty: Type,
    pub nullable: bool,
    pub default: Option<Ast>,
    pub constraints: Vec<Constraint>,
}

#[derive(Debug)]
pub struct Constraint {
    pub pos: usize,
    pub name: Option<String>,
    pub demand: Demand,
}

/// Columns have their positions.
#[derive(Debug)]
pub enum Demand {
    /// If true, the primary key.
    Key(Vec<(usize, String)>, bool),
    /// The text of a condition and its position.
    Check(usize, String),
    /// The other columns are left out if they are its primary key.
    Foreign { columns: Vec<(usize, String)>, table: (usize, String), to: Vec<(usize, String)> },
}

/// `COPY table FROM file`.
#[derive(Debug)]
pub struct Copy {
    pub table: String,
    pub pos: usize,
    pub file: File,
}

/// A file to load, and what the statement says about it.
#[derive(Clone, Debug, PartialEq)]
pub struct File {
    pub path: String,
    /// `None`: to be found out from the file.
    pub format: Option<Format>,
    /// For CSV, an ASCII character.
    pub delimiter: Option<u8>,
    /// For CSV, whether the first record has the names of the columns.
    pub header: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Parquet,
}

#[derive(Debug)]
pub enum Statement {
    Select(Select),
    Edit(Edit),
    Merge(Merge),
    Insert(Insert),
    Define(Define),
    Copy(Copy),
    Begin { read_only: bool },
    Commit,
    Rollback,
}

impl Input {
    /// Not the single row of a SELECT without FROM.
    pub fn is_named(&self) -> bool {
        !matches!(self, Input::Table(t) if t == ONE_ROW)
    }
}

/// `name [(columns)] AS (SELECT ...)`.
struct Definition {
    name: String,
    columns: Vec<String>,
    /// `None` within the recursive definition of this number, which is not complete yet.
    select: Result<Rc<Select>, usize>,
    /// How deeply the definition nests.
    height: usize,
}

struct Parser<'a> {
    sql: &'a str,
    env: &'a Environment<'a>,
    params: Params<'a>,
    tokens: Vec<Token>,
    at: usize,
    depth: usize,
    /// The largest depth so far.
    deepest: usize,
    regexes: usize,
    /// What WITH has defined for the current position, the innermost last.
    definitions: Vec<Definition>,
    /// For each definition after WITH RECURSIVE, how often it reads itself.
    recursions: Vec<usize>,
    /// The number of the first of them.
    first_recursion: usize,
    /// The names that the WINDOW of the current SELECT defines, and where the parentheses begin.
    windows: Vec<(String, usize)>,
    /// How many tokens were read again because of such names, or for each value of a PIVOT.
    reread: usize,
    /// In PIVOT: the rows that the aggregates are to see.
    only: Option<Ast>,
}

const MAX_SETS: usize = 256;
const MAX_PIVOTED: usize = 1_000;

fn few_sets(pos: usize, n: usize) -> Res<()> {
    if n > MAX_SETS { too_large(pos, format!("more than {MAX_SETS} sets to group by")) } else { Ok(()) }
}

/// All of the parts, then all but the last one, and so on down to none.
fn rollup(parts: &[Vec<usize>]) -> Vec<Vec<usize>> {
    (0..=parts.len()).rev().map(|n| parts[..n].concat()).collect()
}

/// Every choice of the parts.
fn cube(pos: usize, parts: &[Vec<usize>]) -> Res<Vec<Vec<usize>>> {
    few_sets(pos, 1usize.checked_shl(parts.len() as u32).unwrap_or(usize::MAX))?;
    let chosen = |bits: usize| parts.iter().enumerate().filter(|(i, _)| bits >> (parts.len() - 1 - i) & 1 == 1).flat_map(|(_, p)| p).copied().collect();
    Ok((0..1usize << parts.len()).rev().map(chosen).collect())
}

/// A SELECT that stands alone, such as that of a view, and how deeply it nests. Its recursive definitions get
/// numbers from `first_recursion` on, so that they are not taken for those of another text.
pub fn parse_select(sql: &str, tokens: Vec<Token>, first_recursion: usize) -> Res<(Select, usize)> {
    let env = Environment::default();
    let mut p = Parser::new(sql, tokens, &env, Params::Known(&[]));
    p.first_recursion = first_recursion;
    let s = p.select()?;
    if *p.tok() != Tok::End {
        return p.unexpected("end of query");
    }
    Ok((s, p.deepest))
}

/// A condition by itself.
pub fn parse_check(sql: &str) -> Res<Ast> {
    let env = Environment::default();
    let mut p = Parser::new(sql, crate::lexer::lex(sql)?, &env, Params::Known(&[]));
    p.expr()
}

pub fn parse(sql: &str, tokens: Vec<Token>, env: &Environment, params: Params) -> Res<Statement> {
    let mut p = Parser::new(sql, tokens, env, params);
    let s = if p.word("DELETE") {
        p.need_word("FROM")?;
        Statement::Edit(p.edit(false)?)
    } else if p.word("UPDATE") {
        Statement::Edit(p.edit(true)?)
    } else if p.word("MERGE") {
        p.need_word("INTO")?;
        Statement::Merge(p.merge()?)
    } else if p.word("INSERT") {
        p.need_word("INTO")?;
        Statement::Insert(p.insert()?)
    } else if p.word("CREATE") {
        Statement::Define(p.create()?)
    } else if p.word("COPY") {
        Statement::Copy(p.copy()?)
    } else if p.word("DROP") {
        Statement::Define(p.drop()?)
    } else if p.word("ALTER") {
        Statement::Define(p.alter()?)
    } else if p.word("BEGIN") {
        let _ = p.word("TRANSACTION") || p.word("WORK");
        Statement::Begin { read_only: p.modes()? }
    } else if p.word("START") {
        p.need_word("TRANSACTION")?;
        Statement::Begin { read_only: p.modes()? }
    } else if p.word("COMMIT") || p.word("END") {
        let _ = p.word("TRANSACTION") || p.word("WORK");
        Statement::Commit
    } else if p.word("ROLLBACK") {
        let _ = p.word("TRANSACTION") || p.word("WORK");
        if p.is_word("TO") {
            return unsupported(p.pos(), "savepoints");
        }
        Statement::Rollback
    } else if p.is_word("SAVEPOINT") {
        return unsupported(p.pos(), "savepoints");
    } else {
        Statement::Select(p.select()?)
    };
    p.sym(";");
    if *p.tok() != Tok::End {
        return p.unexpected("end of query");
    }
    Ok(s)
}

impl<'a> Parser<'a> {
    fn new(sql: &'a str, tokens: Vec<Token>, env: &'a Environment<'a>, params: Params<'a>) -> Parser<'a> {
        Parser { sql, env, params, tokens, at: 0, depth: 0, deepest: 0, regexes: 0, definitions: vec![], recursions: vec![], first_recursion: 0, windows: vec![], reread: 0, only: None }
    }
}

impl Parser<'_> {
    fn tok(&self) -> &Tok {
        &self.tokens[self.at].tok
    }
    fn pos(&self) -> usize {
        self.tokens[self.at].pos
    }
    /// The `End` token is never passed.
    fn advance(&mut self) {
        self.at = (self.at + 1).min(self.tokens.len() - 1);
    }
    fn next_is(&self, t: &Tok) -> bool {
        self.tokens.get(self.at + 1).is_some_and(|n| n.tok == *t)
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.tok(), Tok::Word(x) if x.eq_ignore_ascii_case(w))
    }
    fn word(&mut self, w: &str) -> bool {
        let hit = self.is_word(w);
        if hit {
            self.advance();
        }
        hit
    }
    fn is_sym(&self, s: &str) -> bool {
        matches!(self.tok(), Tok::Sym(x) if *x == s)
    }
    fn sym(&mut self, s: &str) -> bool {
        let hit = self.is_sym(s);
        if hit {
            self.advance();
        }
        hit
    }
    /// The modes of a transaction. Returns whether it only reads.
    fn modes(&mut self) -> Res<bool> {
        let mut read_only = false;
        loop {
            if self.word("READ") {
                read_only = self.word("ONLY");
                if !read_only {
                    self.need_word("WRITE")?;
                }
            } else if self.word("ISOLATION") {
                self.need_word("LEVEL")?;
                // All levels but this one are weaker than what a transaction has anyway.
                if self.is_word("SERIALIZABLE") {
                    return unsupported(self.pos(), "ISOLATION LEVEL SERIALIZABLE; the strictest one is REPEATABLE READ");
                }
                if self.word("REPEATABLE") {
                    self.need_word("READ")?;
                } else {
                    self.need_word("READ")?;
                    if !self.word("UNCOMMITTED") {
                        self.need_word("COMMITTED")?;
                    }
                }
            } else {
                return Ok(read_only);
            }
            self.sym(",");
        }
    }
    fn need_word(&mut self, w: &str) -> Res<()> {
        if self.word(w) { Ok(()) } else { self.unexpected(w) }
    }
    fn need_sym(&mut self, s: &str) -> Res<()> {
        if self.sym(s) { Ok(()) } else { self.unexpected(&format!("'{s}'")) }
    }

    fn unexpected<T>(&self, expected: &str) -> Res<T> {
        let found = match self.tok() {
            Tok::Word(w) => {
                let upper = w.to_ascii_uppercase();
                if UNSUPPORTED.contains(&upper.as_str()) {
                    return unsupported(self.pos(), upper);
                }
                format!("'{}'", clip(w))
            }
            Tok::Quoted(w) => format!("identifier \"{}\"", clip(w)),
            Tok::Number(n) => format!("number {}", clip(n)),
            Tok::Str(_) => "a string".into(),
            Tok::Param(n) => format!("parameter ${}", n + 1),
            Tok::Sym(s) => format!("'{s}'"),
            Tok::End => "end of query".into(),
        };
        syntax(self.pos(), format!("expected {expected}, found {found}"))
    }

    /// An identifier, or `None` at a reserved word or any other token.
    fn try_ident(&mut self) -> Option<String> {
        let name = match self.tok() {
            Tok::Quoted(s) => s.clone(),
            Tok::Word(w) => {
                let upper = w.to_ascii_uppercase();
                if RESERVED.contains(&upper.as_str()) || UNSUPPORTED.contains(&upper.as_str()) {
                    return None;
                }
                w.clone()
            }
            _ => return None,
        };
        self.advance();
        Some(name)
    }
    fn ident(&mut self, what: &str) -> Res<String> {
        match self.try_ident() {
            Some(n) => Ok(n),
            None => self.unexpected(what),
        }
    }
    /// The name of a table, which may have `public.` before it: all tables are in that schema.
    fn table(&mut self, what: &str) -> Res<String> {
        let pos = self.pos();
        let name = self.ident(what)?;
        if !self.is_sym(".") {
            return Ok(name);
        }
        if name != "public" {
            return unsupported(pos, "schema-qualified table names, except for the schema public");
        }
        self.advance();
        let name = self.ident(what)?;
        if self.is_sym(".") {
            return unsupported(pos, "names with more than two parts");
        }
        Ok(name)
    }
    /// `[AS] name`.
    fn alias(&mut self) -> Res<Option<String>> {
        if self.word("AS") { self.ident("an alias").map(Some) } else { Ok(self.try_ident()) }
    }

    fn nested<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.depth >= MAX_DEPTH {
            return too_large(self.pos(), format!("nested deeper than {MAX_DEPTH} levels"));
        }
        self.depth += 1;
        self.deepest = self.deepest.max(self.depth);
        let r = f(self);
        self.depth -= 1;
        r
    }

    /// What follows `DELETE FROM` or `UPDATE`.
    fn edit(&mut self, update: bool) -> Res<Edit> {
        let pos = self.pos();
        let table = self.table("a table name")?;
        // Neither is reserved, but none of them is meant as an alias here.
        let alias = if self.is_word("SET") || self.is_word("RETURNING") { None } else { self.alias()? };
        let set = if update { self.set()? } else { vec![] };
        let mut from = Vec::new();
        if self.word(if update { "FROM" } else { "USING" }) {
            from.push(self.source()?);
            // The table stands before them, as if behind a comma.
            self.more_sources(&mut from, true)?;
        }
        if let Some(w) = ["FROM", "RETURNING", "ORDER", "LIMIT"].into_iter().find(|w| self.is_word(w)) {
            return unsupported(self.pos(), format!("{w} in {}", if update { "UPDATE" } else { "DELETE" }));
        }
        let filter = if self.word("WHERE") { Some(self.expr()?) } else { None };
        if self.is_word("RETURNING") {
            return unsupported(self.pos(), "RETURNING");
        }
        Ok(Edit { table, alias, pos, set, from, filter })
    }

    /// `SET column = value, ...`
    fn set(&mut self) -> Res<Set> {
        self.need_word("SET")?;
        let mut set = Vec::new();
        loop {
            let at = self.pos();
            if self.is_sym("*") {
                return unsupported(at, "SET *; name the columns");
            }
            let name = self.ident("a column name")?;
            self.need_sym("=")?;
            set.push((at, name, self.value()?));
            if !self.sym(",") {
                return Ok(set);
            }
        }
    }

    /// What follows `MERGE INTO`.
    fn merge(&mut self) -> Res<Merge> {
        let pos = self.pos();
        let table = self.table("a table name")?;
        let alias = self.alias()?;
        self.need_word("USING")?;
        let source = self.source()?;
        self.need_word("ON")?;
        let on = self.expr()?;
        let mut whens: Vec<When> = Vec::new();
        while self.is_word("WHEN") || whens.is_empty() {
            let pos = self.pos();
            self.need_word("WHEN")?;
            let not = self.word("NOT");
            self.need_word("MATCHED")?;
            let mut kind = if not { Matched::Source } else { Matched::Both };
            if not && self.word("BY") {
                if self.word("SOURCE") {
                    kind = Matched::Table;
                } else {
                    self.need_word("TARGET")?;
                }
            }
            let condition = if self.word("AND") { Some(self.expr()?) } else { None };
            if whens.iter().any(|w| w.kind == kind && w.condition.is_none()) {
                return semantic(pos, "this WHEN is never reached, because one before it has no condition");
            }
            if whens.len() == MAX_WHENS {
                return too_large(pos, format!("more than {MAX_WHENS} times WHEN"));
            }
            self.need_word("THEN")?;
            let at = self.pos();
            let then = if self.word("DO") {
                self.need_word("NOTHING")?;
                Then::Nothing
            } else if self.word("DELETE") {
                Then::Delete
            } else if self.word("UPDATE") {
                Then::Update(self.set()?)
            } else {
                self.need_word("INSERT")?;
                let columns = if self.is_sym("(") { Some(self.insert_columns()?) } else { None };
                if !self.is_word("VALUES") {
                    return unsupported(self.pos(), "INSERT in MERGE without VALUES (...)");
                }
                self.advance();
                Then::Insert(columns, self.row()?.1)
            };
            if matches!(then, Then::Insert(..)) != (kind == Matched::Source) && !matches!(then, Then::Nothing) {
                let m = "a row that is not in the table can only be inserted, and one that is there only be updated or deleted";
                return semantic(at, m);
            }
            whens.push(When { pos, kind, condition, then });
        }
        if self.is_word("RETURNING") {
            return unsupported(self.pos(), "RETURNING");
        }
        Ok(Merge { table, alias, pos, source, on, whens })
    }

    /// `(name, ...)` after the table of an INSERT.
    fn insert_columns(&mut self) -> Res<Vec<(usize, String)>> {
        self.need_sym("(")?;
        let mut names = Vec::new();
        loop {
            names.push((self.pos(), self.ident("a column name")?));
            if !self.sym(",") {
                break;
            }
        }
        self.need_sym(")")?;
        Ok(names)
    }

    /// What follows `INSERT INTO`.
    fn insert(&mut self) -> Res<Insert> {
        let pos = self.pos();
        let table = self.table("a table name")?;
        // A parenthesis may also begin a query.
        let next = self.tokens.get(self.at + 1).map(|t| &t.tok);
        let query = match next {
            Some(Tok::Word(w)) => ["SELECT", "WITH"].iter().any(|s| w.eq_ignore_ascii_case(s)),
            Some(t) => *t == Tok::Sym("("),
            None => false,
        };
        let columns = if !query && self.is_sym("(") { Some(self.insert_columns()?) } else { None };
        if self.is_word("DEFAULT") {
            return unsupported(self.pos(), "DEFAULT VALUES");
        }
        let at = self.pos();
        let from = if self.word("VALUES") {
            let mut rows = vec![self.row()?];
            while self.sym(",") {
                rows.push(self.row()?);
            }
            InsertFrom::Values(rows)
        } else if self.at_select() || matches!(self.tok(), Tok::Sym("(")) {
            InsertFrom::Select(at, self.select()?.into())
        } else {
            return self.unexpected("VALUES or SELECT");
        };
        if let Some(w) = ["ON", "RETURNING"].into_iter().find(|w| self.is_word(w)) {
            return unsupported(self.pos(), format!("{w} in INSERT"));
        }
        Ok(Insert { table, pos, columns, from })
    }

    /// The name of a table or view to create or drop.
    fn defined_name(&mut self, kind: Of) -> Res<(usize, String)> {
        let pos = self.pos();
        let table = self.ident(if kind == Of::Table { "a table name" } else { "a name for the view" })?;
        if self.is_sym(".") {
            return unsupported(pos, "schema-qualified table names");
        }
        Ok((pos, table))
    }

    /// What follows `CREATE`.
    fn create(&mut self) -> Res<Define> {
        let start = self.pos();
        let mut exists = IfExists::Fail;
        if self.word("OR") {
            self.need_word("REPLACE")?;
            exists = IfExists::Replace;
        }
        let kind = self.kind("CREATE")?;
        if self.word("IF") {
            self.need_word("NOT")?;
            self.need_word("EXISTS")?;
            if exists == IfExists::Replace {
                return syntax(start, "OR REPLACE and IF NOT EXISTS exclude each other");
            }
            exists = IfExists::Keep;
        }
        let (pos, name) = self.defined_name(kind)?;
        if kind == Of::View {
            return self.view(pos, name, exists);
        }
        let content = if self.word("AS") {
            if self.word("FROM") {
                let file = self.file()?;
                return Ok(Define { name, pos, action: Action::Create(exists, Content::File(file)) });
            }
            if !self.at_select() && !self.is_sym("(") {
                return self.unexpected("SELECT");
            }
            Content::Select(self.select()?.into())
        } else {
            self.need_sym("(")?;
            let (mut columns, mut constraints) = (Vec::new(), Vec::new());
            loop {
                match self.constraint(None)? {
                    Some(c) => constraints.push(c),
                    None => columns.push(self.column()?),
                }
                if !self.sym(",") {
                    break;
                }
            }
            let end = self.pos();
            self.need_sym(")")?;
            if columns.is_empty() {
                return syntax(end, "a table needs at least one column");
            }
            if self.is_word("AS") {
                return unsupported(self.pos(), "both columns and AS in CREATE TABLE");
            }
            Content::Columns(columns, constraints)
        };
        Ok(Define { name, pos, action: Action::Create(exists, content) })
    }

    /// What follows `CREATE VIEW name`.
    fn view(&mut self, pos: usize, name: String, exists: IfExists) -> Res<Define> {
        let columns = self.column_names()?;
        self.need_word("AS")?;
        if !self.at_select() && !self.is_sym("(") {
            return self.unexpected("SELECT");
        }
        let at = self.pos();
        self.select()?;
        if self.is_word("WITH") {
            return unsupported(self.pos(), "WITH CHECK OPTION or WITH NO DATA in CREATE VIEW");
        }
        let sql = self.sql[at..self.tokens[self.at - 1].end].into();
        Ok(Define { name, pos, action: Action::View(exists, at, View { sql, columns }) })
    }

    /// What follows `COPY`.
    fn copy(&mut self) -> Res<Copy> {
        if self.is_sym("(") {
            return unsupported(self.pos(), "COPY of a query");
        }
        let (pos, table) = self.defined_name(Of::Table)?;
        if self.is_sym("(") {
            return unsupported(self.pos(), "a list of columns in COPY; the file names them");
        }
        if self.is_word("TO") {
            return unsupported(self.pos(), "COPY ... TO");
        }
        self.need_word("FROM")?;
        if self.is_word("STDIN") || self.is_word("PROGRAM") {
            return unsupported(self.pos(), "COPY from anything but a file");
        }
        Ok(Copy { table, pos, file: self.file()? })
    }

    /// `'path' [[WITH] (option, ...)]`.
    fn file(&mut self) -> Res<File> {
        let Tok::Str(path) = self.tok().clone() else { return self.unexpected("the name of a file in single quotes") };
        self.advance();
        let mut file = File { path, format: None, delimiter: None, header: None };
        let with = self.word("WITH");
        if !self.is_sym("(") && !with {
            return Ok(file);
        }
        self.need_sym("(")?;
        loop {
            let pos = self.pos();
            let twice = if self.word("FORMAT") {
                let name = match self.tok() {
                    Tok::Word(w) | Tok::Str(w) => w.to_ascii_uppercase(),
                    _ => return self.unexpected("CSV or PARQUET"),
                };
                let format = match name.as_str() {
                    "CSV" => Format::Csv,
                    "PARQUET" => Format::Parquet,
                    _ => return unsupported(self.pos(), format!("format '{}'", clip(&name))),
                };
                self.advance();
                file.format.replace(format).is_some()
            } else if self.word("HEADER") {
                let header = !self.word("FALSE");
                let _ = header && self.word("TRUE");
                file.header.replace(header).is_some()
            } else if self.word("DELIMITER") {
                let Tok::Str(s) = self.tok() else { return self.unexpected("a character in single quotes") };
                let &[c] = s.as_bytes() else {
                    return unsupported(self.pos(), "a DELIMITER that is not one ASCII character");
                };
                if matches!(c, b'"' | b'\n' | b'\r') {
                    return unsupported(self.pos(), "a quote or line break as DELIMITER");
                }
                self.advance();
                file.delimiter.replace(c).is_some()
            } else if let Tok::Word(w) = self.tok() {
                return unsupported(pos, format!("option '{}'; there are FORMAT, HEADER and DELIMITER", clip(w)));
            } else {
                return self.unexpected("an option");
            };
            if twice {
                return syntax(pos, "an option is given twice");
            }
            if !self.sym(",") {
                break;
            }
        }
        self.need_sym(")")?;
        if file.format == Some(Format::Parquet) && (file.header.is_some() || file.delimiter.is_some()) {
            return syntax(self.pos(), "HEADER and DELIMITER are for CSV files");
        }
        Ok(file)
    }

    /// A name, a type and then, in any order, NULL or NOT NULL, a default and constraints.
    fn column(&mut self) -> Res<ColumnDef> {
        let pos = self.pos();
        if self.is_word("CONSTRAINT") {
            return self.unexpected("a column name");
        }
        let name = self.ident("a column name")?;
        let ty = self.data_type()?;
        if self.is_sym("(") {
            return unsupported(self.pos(), "a length for this type");
        }
        let (mut nullable, mut default, mut constraints) = (None, None, Vec::new());
        loop {
            let at = self.pos();
            let null = if self.word("NOT") {
                self.need_word("NULL")?;
                false
            } else if self.word("NULL") {
                true
            } else if self.word("DEFAULT") {
                // Without comparisons, because NOT NULL may follow.
                if default.replace(self.sum()?).is_some() {
                    return syntax(at, "DEFAULT is given twice");
                }
                continue;
            } else if let Some(c) = self.constraint(Some((pos, &name)))? {
                constraints.push(c);
                continue;
            } else {
                break;
            };
            if nullable.replace(null).is_some() {
                return syntax(at, "NULL or NOT NULL is given twice");
            }
        }
        if let Some(w) = ["GENERATED", "COLLATE"].into_iter().find(|w| self.is_word(w)) {
            return unsupported(self.pos(), format!("{w} in the definition of a column"));
        }
        if nullable == Some(true) && constraints.iter().any(|c| matches!(c.demand, Demand::Key(_, true))) {
            return syntax(pos, "a primary key cannot be NULL");
        }
        Ok(ColumnDef { pos, name, ty, nullable: nullable.unwrap_or(true), default, constraints })
    }

    fn next_is_word(&self, w: &str) -> bool {
        matches!(self.tokens.get(self.at + 1).map(|t| &t.tok), Some(Tok::Word(x)) if x.eq_ignore_ascii_case(w))
    }

    /// A constraint behind the definition of a `column`, or one of the whole table. `None` if there is none here. All their words
    /// can also be names of columns.
    fn constraint(&mut self, column: Option<(usize, &str)>) -> Res<Option<Constraint>> {
        let pos = self.pos();
        let named = self.is_word("CONSTRAINT");
        let begins = named
            || (self.is_word("PRIMARY") || self.is_word("FOREIGN") && column.is_none()) && self.next_is_word("KEY")
            || self.is_word("CHECK") && self.next_is(&Tok::Sym("("))
            || self.is_word("UNIQUE") && (column.is_some() || self.next_is(&Tok::Sym("(")))
            || self.is_word("REFERENCES") && column.is_some();
        if !begins {
            return Ok(None);
        }
        let name = if self.word("CONSTRAINT") { Some(self.ident("a name for the constraint")?) } else { None };
        let of = |p: &mut Self| match column {
            Some((at, name)) => Ok(vec![(at, name.to_string())]),
            None => p.key_columns(),
        };
        let demand = if self.word("PRIMARY") {
            self.need_word("KEY")?;
            Demand::Key(of(self)?, true)
        } else if self.word("UNIQUE") {
            if self.is_word("NULLS") {
                return unsupported(self.pos(), "UNIQUE NULLS NOT DISTINCT");
            }
            Demand::Key(of(self)?, false)
        } else if self.word("CHECK") {
            self.need_sym("(")?;
            let at = self.pos();
            let a = self.expr()?;
            if a.has_subquery || a.has_window || a.has_aggregate {
                return unsupported(at, "subqueries, aggregates and window functions in CHECK");
            }
            let sql = self.sql[at..self.tokens[self.at - 1].end].to_string();
            self.need_sym(")")?;
            Demand::Check(at, sql)
        } else if column.is_some() && self.is_word("REFERENCES") || column.is_none() && self.word("FOREIGN") {
            let columns = match column {
                Some(_) => of(self)?,
                None => {
                    self.need_word("KEY")?;
                    of(self)?
                }
            };
            self.need_word("REFERENCES")?;
            let table = self.defined_name(Of::Table)?;
            let to = if self.is_sym("(") { self.key_columns()? } else { vec![] };
            self.reference_options()?;
            Demand::Foreign { columns, table, to }
        } else {
            return self.unexpected("PRIMARY KEY, UNIQUE, CHECK or a foreign key");
        };
        if let Some(w) = ["DEFERRABLE", "INITIALLY", "INCLUDE", "USING"].into_iter().find(|w| self.is_word(w)) {
            return unsupported(self.pos(), format!("{w} in a constraint"));
        }
        if self.is_word("NOT") && (self.next_is_word("VALID") || self.next_is_word("DEFERRABLE")) {
            return unsupported(self.pos(), "NOT VALID and NOT DEFERRABLE in a constraint");
        }
        Ok(Some(Constraint { pos, name, demand }))
    }

    /// `(column, ...)`, each with its position.
    fn key_columns(&mut self) -> Res<Vec<(usize, String)>> {
        self.need_sym("(")?;
        let mut columns = Vec::new();
        loop {
            columns.push((self.pos(), self.ident("a column name")?));
            if !self.sym(",") {
                break;
            }
        }
        self.need_sym(")")?;
        Ok(columns)
    }

    /// What may stand behind `REFERENCES`, which is only what happens anyway.
    fn reference_options(&mut self) -> Res<()> {
        loop {
            let pos = self.pos();
            if self.word("MATCH") {
                if !self.word("SIMPLE") {
                    return unsupported(pos, "MATCH FULL");
                }
            } else if self.is_word("ON") && (self.next_is_word("DELETE") || self.next_is_word("UPDATE")) {
                self.advance();
                self.advance();
                if self.word("NO") {
                    self.need_word("ACTION")?;
                } else if !self.word("RESTRICT") {
                    return unsupported(pos, "ON DELETE and ON UPDATE with CASCADE, SET NULL or SET DEFAULT; such a statement fails as long as rows refer to others");
                }
            } else {
                return Ok(());
            }
        }
    }

    fn kind(&mut self, statement: &str) -> Res<Of> {
        let known = ["TEMP", "TEMPORARY", "INDEX", "UNIQUE", "SCHEMA", "DATABASE", "SEQUENCE", "TYPE", "MATERIALIZED"];
        if let Some(w) = known.into_iter().find(|w| self.is_word(w)) {
            return unsupported(self.pos(), format!("{statement} {w}"));
        }
        if self.word("VIEW") {
            return Ok(Of::View);
        }
        self.need_word("TABLE")?;
        Ok(Of::Table)
    }

    /// What follows `DROP`.
    fn drop(&mut self) -> Res<Define> {
        let kind = self.kind("DROP")?;
        let if_exists = self.if_exists()?;
        let (pos, name) = self.defined_name(kind)?;
        if self.is_sym(",") {
            return unsupported(self.pos(), "several names in one DROP");
        }
        let cascade = self.cascade();
        Ok(Define { name, pos, action: Action::Drop { kind, if_exists, cascade } })
    }

    /// What follows `ALTER`.
    fn alter(&mut self) -> Res<Define> {
        let at = self.pos();
        if self.kind("ALTER")? == Of::View {
            return unsupported(at, "ALTER VIEW; write CREATE OR REPLACE VIEW");
        }
        let if_exists = self.if_exists()?;
        let (pos, name) = self.defined_name(Of::Table)?;
        let mut steps = vec![(self.pos(), self.alter_step()?)];
        while self.sym(",") {
            steps.push((self.pos(), self.alter_step()?));
        }
        Ok(Define { name, pos, action: Action::Alter { if_exists, steps } })
    }

    fn if_exists(&mut self) -> Res<bool> {
        let hit = self.word("IF");
        if hit {
            self.need_word("EXISTS")?;
        }
        Ok(hit)
    }

    /// `CASCADE`, or `RESTRICT`, which means the same as nothing.
    fn cascade(&mut self) -> bool {
        let cascade = self.word("CASCADE");
        if !cascade {
            self.word("RESTRICT");
        }
        cascade
    }

    fn alter_step(&mut self) -> Res<AlterStep> {
        const COLUMN: &str = "a column name";
        if self.word("ADD") {
            if let Some(c) = self.constraint(None)? {
                return Ok(AlterStep::AddConstraint(c));
            }
            let _ = self.word("COLUMN");
            let if_not_exists = self.word("IF");
            if if_not_exists {
                self.need_word("NOT")?;
                self.need_word("EXISTS")?;
            }
            return Ok(AlterStep::Add { if_not_exists, column: self.column()? });
        }
        if self.word("DROP") {
            if self.word("CONSTRAINT") {
                let if_exists = self.if_exists()?;
                let name = self.ident("the name of a constraint")?;
                return Ok(AlterStep::DropConstraint { if_exists, name, cascade: self.cascade() });
            }
            let _ = self.word("COLUMN");
            let if_exists = self.if_exists()?;
            let name = self.ident(COLUMN)?;
            return Ok(AlterStep::Drop { if_exists, name, cascade: self.cascade() });
        }
        if self.word("RENAME") {
            if self.word("TO") {
                return Ok(AlterStep::RenameTable(self.defined_name(Of::Table)?.1));
            }
            let _ = self.word("COLUMN");
            let name = self.ident(COLUMN)?;
            self.need_word("TO")?;
            return Ok(AlterStep::Rename(name, self.ident(COLUMN)?));
        }
        if !self.word("ALTER") {
            return self.unexpected("ADD, ALTER, DROP or RENAME");
        }
        let _ = self.word("COLUMN");
        let name = self.ident(COLUMN)?;
        let (set, drop) = (self.word("SET"), self.word("DROP"));
        if (set || drop) && self.word("NOT") {
            self.need_word("NULL")?;
            return Ok(AlterStep::Nullable(name, drop));
        }
        if (set || drop) && self.word("DEFAULT") {
            return Ok(AlterStep::Default(name, if set { Some(self.expr()?) } else { None }));
        }
        if drop {
            return self.unexpected("NOT NULL or DEFAULT");
        }
        if set {
            self.need_word("DATA")?;
        }
        self.need_word("TYPE")?;
        let ty = self.data_type()?;
        if self.is_sym("(") {
            return unsupported(self.pos(), "a length for this type");
        }
        let using = if self.word("USING") {
            let at = self.pos();
            self.expr()?;
            Some(self.sql[at..self.tokens[self.at - 1].end].to_string())
        } else {
            None
        };
        Ok(AlterStep::Type(name, ty, using))
    }

    /// `DEFAULT` or an expression.
    fn value(&mut self) -> Res<Ast> {
        let ends = match self.tokens.get(self.at + 1).map(|t| &t.tok) {
            Some(Tok::Word(w)) => ["FROM", "WHERE", "WHEN", "RETURNING"].iter().any(|e| w.eq_ignore_ascii_case(e)),
            Some(Tok::Sym(s)) => [",", ")", ";"].contains(s),
            next => next.is_none_or(|t| *t == Tok::End),
        };
        if !ends || !self.is_word("DEFAULT") {
            return self.expr();
        }
        let value = Ast::leaf(self.pos(), Kind::Default);
        self.advance();
        Ok(value)
    }

    /// `(value, ...)`.
    fn row(&mut self) -> Res<(usize, Vec<Ast>)> {
        let pos = self.pos();
        self.need_sym("(")?;
        let mut values = Vec::new();
        loop {
            values.push(self.value()?);
            if !self.sym(",") {
                break;
            }
        }
        self.need_sym(")")?;
        Ok((pos, values))
    }

    fn at_select(&self) -> bool {
        self.is_word("SELECT") || self.is_word("WITH")
    }

    fn select(&mut self) -> Res<Select> {
        let outer = self.definitions.len();
        if self.word("WITH") {
            // As a name of its own, `recursive` stands before AS or a list of columns.
            let recursive = self.is_word("RECURSIVE") && matches!(self.tokens.get(self.at + 1).map(|t| &t.tok), Some(Tok::Word(w) | Tok::Quoted(w)) if !w.eq_ignore_ascii_case("AS"));
            if recursive {
                self.at += 1;
            }
            self.definition(outer, recursive)?;
            while self.sym(",") {
                self.definition(outer, recursive)?;
            }
        }
        let windows = std::mem::take(&mut self.windows);
        let s = self.union();
        self.windows = windows;
        self.definitions.truncate(outer);
        s
    }

    fn definition(&mut self, first: usize, recursive: bool) -> Res<()> {
        let pos = self.pos();
        let name = self.ident("a name")?;
        if self.definitions[first..].iter().any(|d| d.name == name) {
            return semantic(pos, format!("WITH defines '{}' twice", clip(&name)));
        }
        let columns = self.column_names()?;
        self.need_word("AS")?;
        self.need_sym("(")?;
        // Its depth counts where it is used.
        let before = std::mem::replace(&mut self.deepest, self.depth);
        let number = self.first_recursion + self.recursions.len();
        if recursive {
            self.recursions.push(0);
            self.definitions.push(Definition { name: name.clone(), columns: columns.clone(), select: Err(number), height: 0 });
        }
        let mut select = self.nested(Self::select)?;
        let height = std::mem::replace(&mut self.deepest, before) - self.depth;
        self.need_sym(")")?;
        if recursive {
            self.definitions.pop();
            if self.recursions[number - self.first_recursion] > 0 {
                select = self.recursive(pos, number, &columns, select)?;
            }
        }
        self.definitions.push(Definition { name, columns, select: Ok(select.into()), height });
        Ok(())
    }

    /// A definition that reads itself.
    fn recursive(&self, pos: usize, number: usize, columns: &[String], select: Select) -> Res<Select> {
        let reads = |s: &Select| s.from.iter().filter(|f| matches!(f.input, Input::Working(n) if n == number)).count();
        let plain = select.order.is_empty() && select.limit.is_none() && select.offset == 0;
        let Some(Source { input: Input::Union { mut parts, distinct }, .. }) = select.from.into_iter().next().filter(|_| plain) else {
            return unsupported(pos, "a recursive definition that is not SELECT ... UNION [ALL] SELECT ... without ORDER BY and LIMIT");
        };
        let step = parts.pop().expect("two or more parts");
        if self.recursions[number - self.first_recursion] != 1 || reads(&step) != 1 {
            return unsupported(pos, "a recursive definition that reads itself anywhere but once in FROM of its last part");
        }
        if step.from.iter().any(|f| f.join != Join::Inner) {
            return unsupported(pos, "an outer join in the recursive part of a definition");
        }
        let grouped = |a: &Ast| a.has_aggregate || a.has_window;
        let items = |i: &Item| matches!(i, Item::Expr { ast, .. } if grouped(ast));
        if !step.on.is_empty() || !step.group.is_empty() || step.sets.is_some() || step.having.is_some() || step.qualify.is_some() || step.items.iter().any(items) || !step.order.is_empty() || step.limit.is_some() || step.offset > 0 {
            return unsupported(pos, "grouping, window functions, DISTINCT ON, ORDER BY or LIMIT in the recursive part of a definition");
        }
        let (all, before) = (parts.len() + 1, distinct.min(parts.len()));
        let first = if parts.len() == 1 { parts.remove(0) } else { Select::all_of(Input::Union { parts, distinct: before }, pos) };
        let r = Recursive { number, columns: columns.to_vec(), distinct: distinct == all, first, step };
        Ok(Select::all_of(Input::Recursive(r.into()), pos))
    }

    /// `(name, ...)`, if there is one.
    fn column_names(&mut self) -> Res<Vec<String>> {
        let mut columns = Vec::new();
        if self.sym("(") {
            columns.push(self.ident("a column name")?);
            while self.sym(",") {
                columns.push(self.ident("a column name")?);
            }
            self.need_sym(")")?;
        }
        Ok(columns)
    }

    /// What follows a word that joins queries: whether repeated rows stay.
    fn all(&mut self) -> bool {
        let all = self.word("ALL");
        if !all {
            self.word("DISTINCT");
        }
        all
    }

    /// `first INTERSECT [ALL] part ...` or `first EXCEPT [ALL] part ...`, as long as the same words follow.
    fn compared(&mut self, first: Select, pos: usize, except: bool) -> Res<Select> {
        let word = if except { "EXCEPT" } else { "INTERSECT" };
        let part = |p: &mut Self| if except { p.intersection() } else { p.part() };
        self.need_word(word)?;
        let all = self.all();
        let mut parts = vec![first, part(self)?.0];
        while self.is_word(word) && all == matches!(self.tokens.get(self.at + 1).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("ALL")) {
            self.advance();
            self.all();
            parts.push(part(self)?.0);
        }
        Ok(Select::all_of(Input::Compared { parts, except, all }, pos))
    }

    /// Parts joined by INTERSECT, which binds tighter than UNION and EXCEPT, and whether it is one in parentheses.
    fn intersection(&mut self) -> Res<(Select, bool)> {
        let pos = self.pos();
        let before = std::mem::replace(&mut self.deepest, self.depth);
        let (mut s, mut enclosed) = self.part()?;
        while self.is_word("INTERSECT") {
            s = self.compared(s, pos, false)?;
            self.deeper()?;
            enclosed = false;
        }
        self.deepest = self.deepest.max(before);
        Ok((s, enclosed))
    }

    /// Put one more query around all that was read since `deepest` was set to `depth`. That
    /// nests them without recursion in the parser.
    fn deeper(&mut self) -> Res<()> {
        self.deepest += 1;
        if self.deepest > MAX_DEPTH { too_large(self.pos(), format!("nested deeper than {MAX_DEPTH} levels")) } else { Ok(()) }
    }

    /// Parts joined by UNION, INTERSECT and EXCEPT, and what applies to all of them.
    fn union(&mut self) -> Res<Select> {
        let pos = self.pos();
        let outside = std::mem::replace(&mut self.deepest, self.depth);
        let (first, mut enclosed) = self.intersection()?;
        let (mut parts, mut distinct) = (vec![first], 0);
        loop {
            if self.word("UNION") {
                let all = self.all();
                parts.push(self.intersection()?.0);
                // It drops what earlier ones have kept.
                distinct = if all { distinct } else { parts.len() };
            } else if self.is_word("EXCEPT") {
                let before = if parts.len() > 1 { Select::all_of(Input::Union { parts, distinct }, pos) } else { parts.remove(0) };
                (parts, distinct) = (vec![self.compared(before, pos, true)?], 0);
                self.deeper()?;
                enclosed = false;
            } else {
                break;
            }
        }
        self.deepest = self.deepest.max(outside);
        let tail = ["ORDER", "LIMIT", "OFFSET"].into_iter().any(|w| self.is_word(w));
        let mut s = if parts.len() > 1 {
            Select::all_of(Input::Union { parts, distinct }, pos)
        } else {
            let one = parts.remove(0);
            // In parentheses it may have an order and a limit of its own.
            if enclosed && tail { Select::all_of(Input::Subquery(one.into()), pos) } else { one }
        };
        if self.word("ORDER") {
            self.need_word("BY")?;
            s.order.push(self.order()?);
            while self.sym(",") {
                s.order.push(self.order()?);
            }
        }
        if self.word("LIMIT") {
            s.limit = self.row_count("LIMIT")?;
        }
        if self.word("OFFSET") {
            s.offset = self.row_count("OFFSET")?.unwrap_or(0);
        }
        Ok(s)
    }

    /// A SELECT without ORDER BY and LIMIT, or any query in parentheses, and which of them it is.
    fn part(&mut self) -> Res<(Select, bool)> {
        if !self.sym("(") {
            return Ok((self.body()?, false));
        }
        let s = self.nested(Self::select)?;
        self.need_sym(")")?;
        Ok((s, true))
    }

    fn body(&mut self) -> Res<Select> {
        // What PIVOT restricts does not include subqueries.
        let only = self.only.take();
        let s = self.plain_body();
        self.only = only;
        s
    }

    fn plain_body(&mut self) -> Res<Select> {
        if self.is_word("PIVOT") || self.is_word("UNPIVOT") {
            return unsupported(self.pos(), "PIVOT and UNPIVOT as statements of their own; write SELECT * FROM t PIVOT (SUM(x) FOR y IN ('a', 'b'))");
        }
        self.need_word("SELECT")?;
        self.windows = self.named_windows();
        let mut distinct = self.word("DISTINCT");
        let mut on = Vec::new();
        if distinct && self.word("ON") {
            distinct = false;
            self.need_sym("(")?;
            on.push(self.expr()?);
            while self.sym(",") {
                on.push(self.expr()?);
            }
            self.need_sym(")")?;
        } else if !distinct {
            self.word("ALL");
        }
        let mut items = vec![self.item()?];
        while self.sym(",") {
            items.push(self.item()?);
        }
        let at = self.pos();
        let mut from = Vec::new();
        if !self.is_word("FROM") {
            if let Some(Item::Star { pos, .. }) = items.iter().find(|i| matches!(i, Item::Star { .. })) {
                return syntax(*pos, "SELECT * needs FROM");
            }
            let input = Input::Table(ONE_ROW.into());
            from.push(Source { input, name: None, columns: vec![], pos: at, on: None, join: Join::Inner, using: vec![], apart: true });
        } else {
            self.advance();
            from.push(self.source()?);
        }
        if from[0].input.is_named() {
            self.more_sources(&mut from, false)?;
        }
        let filter = if self.word("WHERE") { Some(self.expr()?) } else { None };
        let (mut group, mut sets) = (Vec::new(), None);
        if self.word("GROUP") {
            self.need_word("BY")?;
            (group, sets) = self.groups()?;
        }
        let having = if self.word("HAVING") { Some(self.expr()?) } else { None };
        if self.word("WINDOW") {
            self.define_windows()?;
        }
        let qualify = if self.word("QUALIFY") { Some(self.expr()?.into()) } else { None };
        Ok(Select { distinct, on, items, from, filter, group, sets, having, qualify, ..Select::default() })
    }

    /// What stands behind GROUP BY: all keys, and the sets of them to group by if there are several.
    fn groups(&mut self) -> Res<(Vec<Ast>, Option<Sets>)> {
        let pos = self.pos();
        let (mut keys, mut sets) = (Vec::new(), vec![vec![]]);
        let mut plain = true;
        loop {
            let (each, simple) = self.group_element(&mut keys)?;
            plain &= simple;
            // Every set of one element together with every one of the others.
            let pairs = || sets.iter().flat_map(|a: &Vec<usize>| each.iter().map(move |b| [&a[..], b].concat()));
            few_sets(pos, sets.len() * each.len())?;
            sets = pairs().collect();
            if !self.sym(",") {
                break;
            }
        }
        if self.is_word("WITH") && (self.next_is_word("ROLLUP") || self.next_is_word("CUBE")) {
            if !plain {
                return syntax(self.pos(), "WITH ROLLUP and WITH CUBE need plain keys before them");
            }
            self.advance();
            let parts: Vec<_> = (0..keys.len()).map(|i| vec![i]).collect();
            sets = if self.word("ROLLUP") { rollup(&parts) } else { cube(self.pos(), &parts)? };
            self.word("CUBE");
            plain = false;
        }
        Ok(if plain && !keys.is_empty() { (keys, None) } else { (keys, Some(sets)) })
    }

    /// One element of GROUP BY as sets of keys, and whether it is only keys.
    fn group_element(&mut self, keys: &mut Vec<Ast>) -> Res<(Vec<Vec<usize>>, bool)> {
        let pos = self.pos();
        let named = |p: &Self, w: &str| p.is_word(w) && p.next_is(&Tok::Sym("("));
        for all in [false, true] {
            if named(self, if all { "CUBE" } else { "ROLLUP" }) {
                self.at += 2;
                let mut parts = vec![self.key_list(keys)?];
                while self.sym(",") {
                    parts.push(self.key_list(keys)?);
                }
                self.need_sym(")")?;
                return Ok((if all { cube(pos, &parts)? } else { rollup(&parts) }, false));
            }
        }
        if self.is_word("GROUPING") && self.next_is_word("SETS") {
            self.at += 2;
            self.need_sym("(")?;
            let mut sets = self.nested(|p| p.group_element(keys))?.0;
            while self.sym(",") {
                sets.extend(self.nested(|p| p.group_element(keys))?.0);
                few_sets(pos, sets.len())?;
            }
            self.need_sym(")")?;
            return Ok((sets, false));
        }
        Ok((vec![self.key_list(keys)?], true))
    }

    /// A key, or several or none in parentheses.
    fn key_list(&mut self, keys: &mut Vec<Ast>) -> Res<Vec<usize>> {
        let first = keys.len();
        if self.lists() {
            self.advance();
            if !self.is_sym(")") {
                keys.push(self.expr()?);
                while self.sym(",") {
                    keys.push(self.expr()?);
                }
            }
            self.need_sym(")")?;
        } else {
            keys.push(self.expr()?);
        }
        Ok((first..keys.len()).collect())
    }

    /// Whether parentheses begin here that have nothing or a comma in them, and no expression.
    fn lists(&self) -> bool {
        if !self.is_sym("(") {
            return false;
        }
        if self.next_is(&Tok::Sym(")")) {
            return true;
        }
        let mut depth = 0;
        for t in &self.tokens[self.at..] {
            match t.tok {
                Tok::Sym("(") => depth += 1,
                Tok::Sym(")") if depth == 1 => return false,
                Tok::Sym(")") => depth -= 1,
                Tok::Sym(",") if depth == 1 => return true,
                _ => {}
            }
        }
        false
    }

    /// Joins behind the first source. `comma`: whether there is one before.
    fn more_sources(&mut self, from: &mut Vec<Source>, mut comma: bool) -> Res<()> {
        loop {
            if self.sym(",") {
                from.push(self.source()?);
                comma = true;
                continue;
            }
            if self.word("CROSS") {
                self.need_word("JOIN")?;
                from.push(Source { apart: false, ..self.source()? });
                continue;
            }
            let at = self.pos();
            let outer = [("LEFT", Join::Left), ("RIGHT", Join::Right), ("FULL", Join::Full)];
            let outer = outer.into_iter().find(|(w, _)| self.word(w)).map(|(_, j)| j);
            if comma && matches!(outer, Some(Join::Right | Join::Full)) {
                // It would only concern the tables behind the comma.
                return unsupported(at, "RIGHT or FULL JOIN behind a comma; write CROSS JOIN or a subquery");
            }
            if outer.is_some() {
                self.word("OUTER");
                self.need_word("JOIN")?;
            } else if self.word("INNER") {
                self.need_word("JOIN")?;
            } else if !self.word("JOIN") {
                return Ok(());
            }
            let mut s = Source { apart: false, ..self.source()? };
            if self.word("USING") {
                let pos = self.pos();
                self.need_sym("(")?;
                let mut equal = Vec::new();
                loop {
                    let at = self.pos();
                    let name = self.ident("a column name")?;
                    if s.using.iter().any(|(_, n)| *n == name) {
                        return semantic(at, format!("column '{}' is named twice", clip(&name)));
                    }
                    let side = |p: &Self, side: &str| p.node(at, Kind::Column { table: Some(side.into()), name: name.clone() });
                    equal.push(self.node(at, Kind::Compare(CmpOp::Eq, side(self, BEFORE)?.into(), side(self, HERE)?.into()))?);
                    s.using.push((at, name));
                    if !self.sym(",") {
                        break;
                    }
                }
                self.need_sym(")")?;
                s.on = Some(if equal.len() == 1 { equal.remove(0) } else { self.node(pos, Kind::And(equal))? });
            } else {
                self.need_word("ON")?;
                s.on = Some(self.expr()?);
            }
            s.join = outer.unwrap_or(Join::Inner);
            from.push(s);
        }
    }

    fn item(&mut self) -> Res<Item> {
        let pos = self.pos();
        if self.sym("*") {
            return Ok(Item::Star { table: None, pos });
        }
        if let [Tok::Word(t) | Tok::Quoted(t), Tok::Sym("."), Tok::Sym("*")] =
            [0, 1, 2].map(|i| self.tokens.get(self.at + i).map_or(&Tok::End, |t| &t.tok))
        {
            let table = Some(t.clone());
            self.at += 3;
            return Ok(Item::Star { table, pos });
        }
        let first = self.at;
        let ast = self.expr()?;
        let end = self.tokens[self.at - 1].end;
        let alias = self.alias()?;
        let name = match (&alias, &ast.kind) {
            (Some(a), _) => a.clone(),
            (None, Kind::Column { name, .. }) => name.clone(),
            _ if self.env.postgres => self.postgres_name(first, &ast.kind),
            // The expression as written.
            _ => self.sql[pos..end].to_string(),
        };
        Ok(Item::Expr { ast, alias, name })
    }

    /// What PostgreSQL calls a column without an alias. Programs look for `count` and the like.
    fn postgres_name(&self, first: usize, kind: &Kind) -> String {
        match kind {
            Kind::Column { name, .. } => return name.clone(),
            Kind::Case(..) => return "case".into(),
            Kind::Cast(x, _) if !matches!(x.kind, Kind::Literal(_)) => return self.postgres_name(first, &x.kind),
            _ => {}
        }
        let tok = |i: usize| self.tokens.get(first + i).map(|t| &t.tok);
        let qualified = tok(1) == Some(&Tok::Sym("."));
        match (tok(if qualified { 2 } else { 0 }), tok(if qualified { 3 } else { 1 })) {
            (Some(Tok::Word(w)), Some(Tok::Sym("("))) if !matches!(kind, Kind::Arith(..) | Kind::Compare(..) | Kind::Concat(_, true)) => w.to_ascii_lowercase(),
            (Some(Tok::Word(w)), _) if self.at == first + 1 && self.env.constant(w).is_some() => w.to_ascii_lowercase(),
            _ => "?column?".into(),
        }
    }

    fn source(&mut self) -> Res<Source> {
        let mut s = self.plain_source()?;
        while self.pivots() {
            let pos = self.pos();
            let input = if self.word("UNPIVOT") { Input::Unpivot(self.unpivot(s)?.into()) } else { Input::Pivot(self.pivot(s)?.into()) };
            self.deeper()?;
            let name = if self.pivots() { None } else { self.alias()? };
            let columns = if name.is_some() { self.column_names()? } else { vec![] };
            s = Source { input, name, columns, pos, on: None, join: Join::Inner, using: vec![], apart: true };
        }
        Ok(s)
    }

    /// Neither word is reserved.
    fn pivots(&self) -> bool {
        (self.is_word("PIVOT") || self.is_word("UNPIVOT")) && (self.next_is(&Tok::Sym("(")) || self.next_is_word("INCLUDE") || self.next_is_word("EXCLUDE"))
    }

    fn pivot(&mut self, source: Source) -> Res<Pivot> {
        self.need_word("PIVOT")?;
        self.need_sym("(")?;
        let first = self.at;
        let (mut used, mut aggregates) = (Vec::new(), 0);
        loop {
            let at = self.pos();
            let (ast, ..) = self.pivot_item()?;
            if !ast.has_aggregate || ast.has_window {
                return semantic(at, "PIVOT needs aggregates such as SUM(x) before FOR");
            }
            for_each_column(&ast, &mut |_, n| used.push(n.to_string()));
            aggregates += 1;
            if !self.sym(",") {
                break;
            }
        }
        let end = self.at;
        self.need_word("FOR")?;
        // The conditions and names of all combinations.
        let mut all: Vec<(Vec<Ast>, String)> = vec![(vec![], String::new())];
        loop {
            let pos = self.pos();
            let column = self.pivot_column()?;
            if let Kind::Column { name, .. } = &column.kind {
                used.push(name.clone());
            }
            if !self.is_word("IN") || !self.next_is(&Tok::Sym("(")) || matches!(self.tokens.get(self.at + 2).map(|t| &t.tok), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("SELECT")) {
                return unsupported(self.pos(), "PIVOT without the values in the text, because the columns of a result are settled before data is read; write FOR y IN ('a', 'b')");
            }
            self.at += 2;
            let mut values = Vec::new();
            loop {
                values.push(self.pivot_value(pos, &column)?);
                if !self.sym(",") {
                    break;
                }
            }
            self.need_sym(")")?;
            if all.len() * values.len() * aggregates > MAX_PIVOTED {
                return too_large(pos, format!("PIVOT with more than {MAX_PIVOTED} columns"));
            }
            let join = |(c, n): &(Vec<Ast>, String), (ast, name): &(Ast, String)| {
                ([&c[..], std::slice::from_ref(ast)].concat(), if c.is_empty() { name.clone() } else { format!("{n}_{name}") })
            };
            all = all.iter().flat_map(|a| values.iter().map(move |v| join(a, v))).collect();
            if !self.word("FOR") && (self.is_sym(")") || self.is_word("GROUP")) {
                break;
            }
        }
        let mut group = None;
        if self.word("GROUP") {
            self.need_word("BY")?;
            let mut by = vec![self.pivot_column()?];
            while self.sym(",") {
                by.push(self.pivot_column()?);
            }
            group = Some(by);
        }
        let behind = self.at;
        self.reread += (end - first) * all.len();
        if self.reread > MAX_REREAD {
            return too_large(source.pos, "PIVOT with too many values for such long aggregates");
        }
        let mut items = Vec::new();
        for (mut conditions, value) in all {
            let pos = conditions[0].pos;
            self.only = Some(if conditions.len() == 1 { conditions.remove(0) } else { self.node(pos, Kind::And(conditions))? });
            self.at = first;
            for i in 0..aggregates {
                if i > 0 {
                    self.need_sym(",")?;
                }
                let (ast, alias, text) = self.pivot_item()?;
                let name = match alias.or((aggregates > 1).then_some(text)) {
                    Some(name) => format!("{value}_{name}"),
                    None => value.clone(),
                };
                items.push(Item::Expr { ast, alias: Some(name.clone()), name });
            }
        }
        self.only = None;
        self.at = behind;
        self.need_sym(")")?;
        Ok(Pivot { source, group, used, items })
    }

    /// An expression over aggregates, its alias and how it is written.
    fn pivot_item(&mut self) -> Res<(Ast, Option<String>, String)> {
        let pos = self.pos();
        let ast = self.expr()?;
        let text = self.sql[pos..self.tokens[self.at - 1].end].to_string();
        let alias = if self.is_word("FOR") { None } else { self.alias()? };
        Ok((ast, alias, text))
    }

    fn pivot_column(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let mut name = self.ident("a column name")?;
        let mut table = None;
        if self.sym(".") {
            table = Some(std::mem::replace(&mut name, self.ident("a column name")?));
        }
        self.node(pos, Kind::Column { table, name })
    }

    /// The condition for one of the values, and what its column is called.
    fn pivot_value(&mut self, pos: usize, column: &Ast) -> Res<(Ast, String)> {
        let at = self.pos();
        let value = self.expr()?;
        let mut constant = !value.has_aggregate && !value.has_subquery && !value.has_window;
        for_each_column(&value, &mut |_, _| constant = false);
        if !constant {
            return unsupported(at, "a value in PIVOT that is no constant");
        }
        let last = &self.tokens[self.at - 1];
        let written = match &last.tok {
            // Also of DATE '2027-01-31'.
            Tok::Str(s) => s.clone(),
            _ => self.sql[at..last.end].to_string(),
        };
        let name = self.alias()?.unwrap_or(written);
        let same = if let Kind::Literal(Value::Null) = value.kind { Kind::IsNull(column.clone().into()) } else { Kind::Compare(CmpOp::Eq, column.clone().into(), value.into()) };
        Ok((self.node(pos, same)?, name))
    }

    fn unpivot(&mut self, source: Source) -> Res<Unpivot> {
        let nulls = self.word("INCLUDE");
        if nulls || self.word("EXCLUDE") {
            self.need_word("NULLS")?;
        }
        self.need_sym("(")?;
        let value = self.ident("a name for the values")?;
        self.need_word("FOR")?;
        let name = self.ident("a name for the column of names")?;
        self.need_word("IN")?;
        self.need_sym("(")?;
        let mut columns: Vec<(usize, String, String)> = Vec::new();
        loop {
            let at = self.pos();
            let column = self.ident("a column name")?;
            self.word("AS");
            let label = match self.tok().clone() {
                Tok::Str(s) => {
                    self.advance();
                    Some(s)
                }
                _ => self.try_ident(),
            };
            if columns.iter().any(|c| c.1 == column) {
                return semantic(at, format!("column '{}' is named twice", clip(&column)));
            }
            columns.push((at, column.clone(), label.unwrap_or(column)));
            if !self.sym(",") {
                break;
            }
        }
        self.need_sym(")")?;
        self.need_sym(")")?;
        Ok(Unpivot { source, columns, name, value, nulls })
    }

    fn plain_source(&mut self) -> Res<Source> {
        let pos = self.pos();
        let mut columns = Vec::new();
        let (input, default) = if self.sym("(") {
            let s = self.nested(Self::select)?;
            self.need_sym(")")?;
            (Input::Subquery(s.into()), None)
        } else {
            let qualified = self.next_is(&Tok::Sym("."));
            let t = self.table("a table name or subquery")?;
            if self.is_sym("(") {
                return unsupported(pos, "table functions");
            }
            match self.definitions.iter().rfind(|d| d.name == t && !qualified) {
                Some(d) => {
                    let deepest = self.depth + d.height;
                    if deepest > MAX_DEPTH {
                        return too_large(pos, format!("nested deeper than {MAX_DEPTH} levels"));
                    }
                    self.deepest = self.deepest.max(deepest);
                    columns.clone_from(&d.columns);
                    let input = match &d.select {
                        Ok(s) => Input::Subquery(s.clone()),
                        Err(number) => {
                            self.recursions[*number - self.first_recursion] += 1;
                            Input::Working(*number)
                        }
                    };
                    (input, Some(t))
                }
                None => (Input::Table(t.clone()), Some(t)),
            }
        };
        let name = if self.pivots() { default } else { self.alias()?.or(default) };
        if name.is_some() && !self.pivots() {
            // New names for the first columns, the others keep theirs.
            for (i, c) in self.column_names()?.into_iter().enumerate() {
                if i < columns.len() { columns[i] = c } else { columns.push(c) }
            }
        }
        Ok(Source { input, name, columns, pos, on: None, join: Join::Inner, using: vec![], apart: true })
    }

    fn order(&mut self) -> Res<Order> {
        let ast = self.expr()?;
        let descending = self.word("DESC");
        if !descending {
            self.word("ASC");
        }
        let mut nulls_first = false;
        if self.word("NULLS") {
            nulls_first = self.word("FIRST");
            if !nulls_first {
                self.need_word("LAST")?;
            }
        }
        Ok(Order { ast, descending, nulls_first })
    }

    /// After LIMIT or OFFSET. NULL stands for none.
    fn row_count(&mut self, what: &str) -> Res<Option<u64>> {
        let pos = self.pos();
        let Tok::Param(n) = *self.tok() else { return self.count(what).map(Some) };
        self.advance();
        match self.params.constant(n, Type::Int64).map_err(|m| semantic_at(pos, m))? {
            Value::Null => Ok(None),
            Value::Int64(n) => match u64::try_from(n) {
                Ok(n) => Ok(Some(n)),
                Err(_) => semantic(pos, format!("{what} must not be negative")),
            },
            _ => semantic(pos, format!("{what} needs an integer")),
        }
    }

    fn count(&mut self, what: &str) -> Res<u64> {
        let pos = self.pos();
        let Tok::Number(n) = self.tok() else { return self.unexpected("an integer") };
        let Ok(n) = n.parse::<i64>() else {
            return syntax(pos, format!("{what} needs an integer in the i64 range"));
        };
        self.advance();
        Ok(n as u64)
    }

    fn node(&self, pos: usize, kind: Kind) -> Res<Ast> {
        let children = kind.children();
        // Each WHEN nests one level deeper in the plan.
        let own = match &kind {
            Kind::Case(_, whens, _) => whens.len(),
            Kind::Coalesce(v) => v.len(),
            Kind::Func(Function::Greatest | Function::Least, v) => v.len() + 1,
            _ => 1,
        };
        let height = own + children.iter().map(|c| c.height).max().unwrap_or(0);
        let nested_aggregate = children.iter().any(|c| c.has_aggregate);
        let aggregate = matches!(kind, Kind::Aggregate(..));
        if aggregate && nested_aggregate {
            return semantic(pos, "aggregate inside an aggregate");
        }
        let nested_window = children.iter().any(|c| c.has_window);
        let window = matches!(kind, Kind::Window(..));
        if (aggregate || window) && nested_window {
            return semantic(pos, "window function inside an aggregate or window function");
        }
        // Chains such as a + b + c grow the tree without recursion in the parser.
        if height > MAX_DEPTH {
            return too_large(pos, format!("expression nested deeper than {MAX_DEPTH} levels"));
        }
        let has_subquery = children.iter().any(|c| c.has_subquery)
            || matches!(kind, Kind::InSelect(..) | Kind::Exists(_) | Kind::Scalar(_));
        Ok(Ast { has_aggregate: aggregate || nested_aggregate, has_subquery, has_window: window || nested_window, kind, pos, height })
    }

    fn expr(&mut self) -> Res<Ast> {
        self.nested(|p| {
            let pos = p.pos();
            let first = p.conjunction()?;
            if !p.is_word("OR") {
                return Ok(first);
            }
            let mut all = vec![first];
            while p.word("OR") {
                all.push(p.conjunction()?);
            }
            p.node(pos, Kind::Or(all))
        })
    }

    fn conjunction(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let first = self.negation()?;
        if !self.is_word("AND") {
            return Ok(first);
        }
        let mut all = vec![first];
        while self.word("AND") {
            all.push(self.negation()?);
        }
        self.node(pos, Kind::And(all))
    }

    fn negation(&mut self) -> Res<Ast> {
        let pos = self.pos();
        if self.word("NOT") {
            let a = self.nested(Self::negation)?;
            return self.node(pos, Kind::Not(a.into()));
        }
        let mut a = self.comparison()?;
        while self.word("IS") {
            let not = self.word("NOT");
            let (yes, no) = (self.word("TRUE"), self.word("FALSE"));
            if yes || no {
                // Never NULL, as CASE takes ELSE for it.
                let when = if yes { a } else { self.node(pos, Kind::Not(a.into()))? };
                let of = |p: &mut Self, b| p.node(pos, Kind::Literal(Value::Bool(b)));
                let (then, other) = (of(self, true)?, of(self, false)?);
                a = self.node(pos, Kind::Case(None, vec![(when, then)], Some(other.into())))?;
            } else if matches!(self.tok(), Tok::Word(w) if !w.eq_ignore_ascii_case("NULL")) {
                return unsupported(pos, "IS other than IS [NOT] NULL, TRUE or FALSE");
            } else {
                self.need_word("NULL")?;
                a = self.node(pos, Kind::IsNull(a.into()))?;
            }
            if not {
                a = self.node(pos, Kind::Not(a.into()))?;
            }
        }
        Ok(a)
    }

    fn comparison(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let a = self.range()?;
        let Some(op) = self.comparison_op() else { return Ok(a) };
        let b = self.range()?;
        let end = self.pos();
        if self.comparison_op().is_some() {
            return syntax(end, "chained comparison; use AND or parentheses");
        }
        self.node(pos, Kind::Compare(op, a.into(), b.into()))
    }

    fn comparison_op(&mut self) -> Option<CmpOp> {
        let op = match self.tok() {
            Tok::Sym("=") => CmpOp::Eq,
            Tok::Sym("<>" | "!=") => CmpOp::Ne,
            Tok::Sym("<") => CmpOp::Lt,
            Tok::Sym("<=") => CmpOp::Le,
            Tok::Sym(">") => CmpOp::Gt,
            Tok::Sym(">=") => CmpOp::Ge,
            _ => return None,
        };
        self.advance();
        Some(op)
    }

    /// `x [NOT] BETWEEN a AND b`, `x [NOT] IN (...)` and `x [NOT] LIKE pattern`.
    fn range(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let x = self.joined()?;
        let not = self.word("NOT");
        let a = if self.word("BETWEEN") {
            let low = self.joined()?;
            self.need_word("AND")?;
            let high = self.joined()?;
            self.node(pos, Kind::Between([x, low, high].into()))?
        } else if self.word("IN") {
            self.need_sym("(")?;
            let kind = if self.at_select() {
                Kind::InSelect(x.into(), self.nested(Self::select)?.into())
            } else {
                let mut list = vec![self.list_item()?];
                while self.sym(",") {
                    list.push(self.list_item()?);
                }
                Kind::In(x.into(), list)
            };
            self.need_sym(")")?;
            self.node(pos, kind)?
        } else if self.is_word("LIKE") || self.is_word("ILIKE") {
            let any_case = self.is_word("ILIKE");
            self.advance();
            let at = self.pos();
            let pattern = self.string("LIKE with anything but a string literal")?;
            if self.is_word("ESCAPE") {
                return unsupported(self.pos(), "ESCAPE");
            }
            match pattern {
                Some(p) if any_case => {
                    let x = self.node(pos, Kind::Text(TextFn::Lower, x.into()))?;
                    self.node(pos, Kind::Text(TextFn::like(&jssdb_jqir::lower(&p)), x.into()))?
                }
                Some(p) => self.node(pos, Kind::Text(TextFn::like(&p), x.into()))?,
                None => self.node(at, Kind::Literal(Value::Null))?.cast(Type::Bool),
            }
        } else if not {
            return self.unexpected("BETWEEN, IN or LIKE");
        } else {
            return Ok(x);
        };
        if not { self.node(pos, Kind::Not(a.into())) } else { Ok(a) }
    }

    /// A string literal or a parameter with a text, `None` if that is NULL.
    fn string(&mut self, otherwise: &str) -> Res<Option<String>> {
        let at = self.pos();
        if let Tok::Param(n) = *self.tok() {
            self.advance();
            return match self.params.constant(n, Type::Utf8).map_err(|m| semantic_at(at, m))? {
                Value::Utf8(s) => Ok(Some(s)),
                Value::Null => Ok(None),
                _ => unsupported(at, otherwise),
            };
        }
        match self.joined()?.kind {
            Kind::Literal(Value::Utf8(s)) => Ok(Some(s)),
            _ => unsupported(at, otherwise),
        }
    }

    fn list_item(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let a = self.joined()?;
        let constant = match &a.kind {
            Kind::Cast(x, _) => matches!(x.kind, Kind::Literal(_)),
            k => matches!(k, Kind::Literal(_) | Kind::Param(..)),
        };
        if !constant {
            return unsupported(pos, "IN with anything but literals");
        }
        Ok(a)
    }

    /// `a || b`, which binds weaker than `+`, as in PostgreSQL and DuckDB.
    fn joined(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let mut parts = vec![self.sum()?];
        while self.sym("||") {
            parts.push(self.sum()?);
        }
        if parts.len() > 1 { self.node(pos, Kind::Concat(parts, true)) } else { Ok(parts.remove(0)) }
    }

    fn sum(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let mut a = self.product()?;
        loop {
            let op = if self.sym("+") {
                ArithOp::Add
            } else if self.sym("-") {
                ArithOp::Sub
            } else {
                return Ok(a);
            };
            if self.is_word("INTERVAL") {
                a = self.interval(pos, a, if op == ArithOp::Add { 1 } else { -1 })?;
                continue;
            }
            let b = self.product()?;
            a = self.node(pos, Kind::Arith(op, a.into(), b.into()))?;
        }
    }

    /// `INTERVAL '3' MONTH` or `INTERVAL 3 MONTH` after `from +` or `from -`.
    fn interval(&mut self, pos: usize, from: Ast, sign: i64) -> Res<Ast> {
        let (at, n, unit) = self.time()?;
        let n = sign * i64::from(n);
        let (months, days, micros) = match Step::parse(&unit) {
            Some(Step::Year) => (12 * n, 0, 0),
            Some(Step::Quarter) => (3 * n, 0, 0),
            Some(Step::Month) => (n, 0, 0),
            Some(Step::Week) => (0, 7 * n, 0),
            Some(Step::Time(Unit::Day)) => (0, n, 0),
            // At most 2^31 hours, which are fewer than 2^63 microseconds.
            Some(Step::Time(u)) => (0, 0, n * u.micros()),
            None => return unsupported(at, format!("INTERVAL in '{}'", clip(&unit))),
        };
        self.node(pos, Kind::Shift { from: from.into(), months, days, micros })
    }

    /// The position of the unit, how many, and the unit in capitals.
    fn time(&mut self) -> Res<(usize, i32, String)> {
        self.need_word("INTERVAL")?;
        let at = self.pos();
        let n = match self.tok() {
            Tok::Number(n) | Tok::Str(n) => n.trim().parse::<i32>().ok(),
            _ => return self.unexpected("a number"),
        };
        let Some(n) = n else { return unsupported(at, "INTERVAL with anything but a whole number and a unit") };
        self.advance();
        let at = self.pos();
        let unit = self.ident("a unit of time")?.to_ascii_uppercase();
        // The number of digits, as in INTERVAL '90' DAY (3).
        if self.sym("(") {
            self.count("INTERVAL")?;
            self.need_sym(")")?;
        }
        Ok((at, n, unit))
    }

    fn product(&mut self) -> Res<Ast> {
        let pos = self.pos();
        let mut a = self.unary()?;
        loop {
            let op = if self.sym("*") {
                ArithOp::Mul
            } else if self.sym("/") {
                ArithOp::Div
            } else if self.sym("%") {
                let b = self.unary()?;
                a = self.node(pos, Kind::Func(Function::Mod, vec![a, b]))?;
                continue;
            } else {
                return Ok(a);
            };
            let b = self.unary()?;
            a = self.node(pos, Kind::Arith(op, a.into(), b.into()))?;
        }
    }

    fn unary(&mut self) -> Res<Ast> {
        let pos = self.pos();
        if self.sym("+") {
            return match self.tok() {
                Tok::Number(_) => self.number(pos, false),
                _ => unsupported(pos, "unary plus before anything but a number"),
            };
        }
        if self.sym("-") {
            // The sign belongs to the literal, which makes i64::MIN expressible.
            if matches!(self.tok(), Tok::Number(_)) {
                let n = self.number(pos, true)?;
                return self.casts(pos, n);
            }
            let a = self.nested(Self::unary)?;
            return self.node(pos, Kind::Neg(a.into()));
        }
        let a = self.primary()?;
        self.casts(pos, a)
    }

    /// `a::type` and `a AT TIME ZONE 'name'`, any number of times.
    fn casts(&mut self, pos: usize, mut a: Ast) -> Res<Ast> {
        loop {
            if self.sym("::") {
                let ty = self.cast_type(&a)?;
                a = self.node(pos, Kind::Cast(a.into(), ty))?;
            } else if self.words(&["AT", "TIME", "ZONE"]) {
                let zone = self.zone()?;
                a = self.node(pos, Kind::Zone(zone, a.into()))?;
            } else {
                return Ok(a);
            }
        }
    }

    /// Skip these words if they come next, all of them.
    fn words(&mut self, words: &[&str]) -> bool {
        let next = self.tokens.iter().skip(self.at).map(|t| &t.tok);
        let hit = next.zip(words).filter(|(t, w)| matches!(t, Tok::Word(x) if x.eq_ignore_ascii_case(w))).count() == words.len();
        if hit {
            self.at += words.len();
        }
        hit
    }

    fn zone(&mut self) -> Res<Zone> {
        let pos = self.pos();
        let Tok::Str(name) = self.tok().clone() else {
            return unsupported(pos, "a time zone that is no text literal such as 'Europe/Berlin'");
        };
        self.advance();
        match Zone::find(&name) {
            Some(z) => Ok(z),
            None => semantic(pos, format!("unknown time zone '{}'; write a name such as 'Europe/Berlin' or 'UTC'", clip(&name))),
        }
    }

    fn number(&mut self, pos: usize, negative: bool) -> Res<Ast> {
        let Tok::Number(n) = self.tok() else { return self.unexpected("a number") };
        let text = if negative { format!("-{n}") } else { n.clone() };
        let v = if n.bytes().all(|b| b.is_ascii_digit()) {
            match text.parse() {
                Ok(v) => Value::Int64(v),
                Err(_) if long::parse(&text, 0).is_some() => return self.long(pos, text, 0),
                Err(_) => return semantic(pos, "integer literal with more than 38 digits"),
            }
        } else {
            match text.parse::<f64>() {
                Ok(v) if v.is_finite() => {
                    // Digits that an f64 would lose make it a decimal. So do those that it happens to hold, but a short decimal
                    // does not: 5000000000000000000000.00 must mean the same beside a long one as 5000000000000000000000.01.
                    let places = text.split_once('.').map_or(0, |(_, p)| p.trim_end_matches('0').len());
                    if let Ok(places) = u8::try_from(places)
                        && let Some(exact) = (places <= long::MAX_DIGITS).then(|| long::parse(&text, places)).flatten()
                        && (long::parse(&v.to_string(), places) != Some(exact) || i64::try_from(exact).is_err() || places > decimal::MAX_SCALE)
                    {
                        return self.long(pos, text, places);
                    }
                    Value::Float64(v)
                }
                _ => return semantic(pos, "number outside the f64 range"),
            }
        };
        self.advance();
        self.node(pos, Kind::Literal(v))
    }

    /// A literal with more digits than an i64 or f64 holds.
    fn long(&mut self, pos: usize, text: String, places: u8) -> Res<Ast> {
        self.advance();
        let text = self.node(pos, Kind::Literal(Value::Utf8(text)))?;
        self.node(pos, Kind::Cast(text.into(), Type::Long(places)))
    }

    fn primary(&mut self) -> Res<Ast> {
        let pos = self.pos();
        if matches!(self.tok(), Tok::Number(_)) {
            return self.number(pos, false);
        }
        if let Tok::Str(s) = self.tok() {
            let v = Value::Utf8(s.clone());
            self.advance();
            return self.node(pos, Kind::Literal(v));
        }
        if let Tok::Param(n) = *self.tok() {
            self.advance();
            return self.params.ast(n, pos).or_else(|m| semantic(pos, m));
        }
        if self.sym("(") {
            if self.at_select() {
                let s = self.nested(Self::select)?;
                self.need_sym(")")?;
                return self.node(pos, Kind::Scalar(s.into()));
            }
            let a = self.expr()?;
            self.need_sym(")")?;
            return Ok(a);
        }
        for (w, v) in [("NULL", Value::Null), ("TRUE", Value::Bool(true)), ("FALSE", Value::Bool(false))] {
            if self.word(w) {
                return self.node(pos, Kind::Literal(v));
            }
        }
        if self.word("CAST") {
            self.need_sym("(")?;
            let a = self.expr()?;
            self.need_word("AS")?;
            let ty = self.cast_type(&a)?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Cast(a.into(), ty));
        }
        if matches!(self.tokens.get(self.at + 1), Some(t) if t.tok == Tok::Sym("(")) && self.word("TRY_CAST") {
            self.need_sym("(")?;
            let a = self.expr()?;
            self.need_word("AS")?;
            let ty = self.cast_type(&a)?;
            self.need_sym(")")?;
            return self.node(pos, Kind::TryCast(a.into(), ty));
        }
        if self.word("CASE") {
            return self.nested(|p| p.case(pos));
        }
        if self.is_word("EXISTS") && self.next_is(&Tok::Sym("(")) {
            self.at += 2;
            let s = self.nested(Self::select)?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Exists(s.into()));
        }
        if let Some(v) = self.constant() {
            return self.node(pos, Kind::Literal(v));
        }
        for (w, ty) in [("CURRENT_DATE", Type::Date), ("CURRENT_TIMESTAMP", Type::Instant), ("LOCALTIMESTAMP", Type::Timestamp)] {
            if self.is_word(w) && !self.next_is(&Tok::Sym(".")) && !self.next_is(&Tok::Sym("(")) {
                self.advance();
                return self.now(pos, ty);
            }
        }
        if matches!(self.tok(), Tok::Word(_)) && self.next_is(&Tok::Sym("(")) {
            // Before `ident`, so that e.g. LEFT(x, 1) is reported as a function.
            let Tok::Word(w) = self.tok().clone() else { unreachable!("matched above") };
            if !RESERVED.contains(&w.to_ascii_uppercase().as_str()) {
                self.at += 2;
                return self.call(pos, &w);
            }
        }
        if self.words(&["TIMESTAMP", "WITH", "TIME", "ZONE"]) {
            let Tok::Str(_) = self.tok() else { return self.unexpected("a text literal") };
            let text = self.primary()?;
            return self.node(pos, Kind::Cast(text.into(), Type::Instant));
        }
        let first = self.ident("an expression")?;
        if matches!(self.tok(), Tok::Str(_)) {
            if let Some(ty) = Type::typed_literal(&first) {
                let text = self.primary()?;
                return self.node(pos, Kind::Cast(text.into(), ty));
            }
            return unsupported(pos, format!("prefixed or typed literal '{}'", clip(&first)));
        }
        let kind = if self.sym(".") {
            let name = self.ident("a column name")?;
            if first == "public" && self.sym(".") {
                Kind::Column { table: Some(name), name: self.ident("a column name")? }
            } else if self.is_sym(".") {
                return unsupported(pos, "names with more than two parts");
            } else {
                Kind::Column { table: Some(first), name }
            }
        } else {
            Kind::Column { table: None, name: first }
        };
        self.node(pos, kind)
    }

    /// `current_user`, `name()` or `pg_catalog.name()`, if the caller has given it a value.
    fn constant(&mut self) -> Option<Value> {
        let tok = |i: usize| self.tokens.get(self.at + i).map(|t| &t.tok);
        let qualified = matches!(tok(0), Some(Tok::Word(w)) if w.eq_ignore_ascii_case("pg_catalog")) && tok(1) == Some(&Tok::Sym("."));
        let at = if qualified { 2 } else { 0 };
        let Some(Tok::Word(w)) = tok(at) else { return None };
        let value = self.env.constant(w)?.clone();
        let call = tok(at + 1) == Some(&Tok::Sym("("));
        // `version` and the like are functions, so without brackets they are columns.
        if !call && !["current_user", "session_user", "user", "current_role", "current_catalog", "current_schema"].iter().any(|n| w.eq_ignore_ascii_case(n)) {
            return None;
        }
        if call && tok(at + 2) != Some(&Tok::Sym(")")) || !call && matches!(tok(at + 1), Some(Tok::Sym("."))) {
            return None;
        }
        self.at += at + if call { 3 } else { 1 };
        Some(value)
    }

    fn now(&self, pos: usize, ty: Type) -> Res<Ast> {
        let micros = crate::clock::now();
        self.node(pos, Kind::Now(if ty == Type::Date { micros.div_euclid(MICROS_PER_DAY) } else { micros }, ty))
    }

    /// After `CASE`.
    fn case(&mut self, pos: usize) -> Res<Ast> {
        let operand = if self.is_word("WHEN") { None } else { Some(self.expr()?.into()) };
        let mut whens = Vec::new();
        while self.word("WHEN") {
            let condition = self.expr()?;
            self.need_word("THEN")?;
            whens.push((condition, self.expr()?));
        }
        if whens.is_empty() {
            return self.unexpected("WHEN");
        }
        let other = if self.word("ELSE") { Some(self.expr()?.into()) } else { None };
        self.need_word("END")?;
        self.node(pos, Kind::Case(operand, whens, other))
    }

    /// The remaining arguments `, 'pattern', 'replacement'` of REGEXP_REPLACE.
    fn regex(&mut self) -> Res<TextFn> {
        let mut at = self.pos();
        let mut literal = |p: &mut Self| -> Res<String> {
            p.need_sym(",")?;
            at = p.pos();
            match p.expr()?.kind {
                Kind::Literal(Value::Utf8(s)) => Ok(s),
                _ => unsupported(at, "REGEXP_REPLACE with a pattern or replacement that is no string literal"),
            }
        };
        let (pattern, with) = (literal(self)?, literal(self)?);
        if matches!(self.tok(), Tok::Sym(",")) {
            return unsupported(self.pos(), "options of REGEXP_REPLACE");
        }
        self.regexes += 1;
        if self.regexes > MAX_REGEXES {
            return too_large(at, format!("more than {MAX_REGEXES} regular expressions"));
        }
        TextFn::replace(&pattern, &with).or_else(|e| semantic(at, e.to_string()))
    }

    /// The operands of `name(`, up to the closing bracket.
    fn operands(&mut self, name: &str, pos: usize, count: std::ops::RangeInclusive<usize>) -> Res<Vec<Ast>> {
        let mut all = Vec::new();
        if !self.is_sym(")") {
            all.push(self.expr()?);
            while self.sym(",") {
                all.push(self.expr()?);
            }
        }
        self.need_sym(")")?;
        if !count.contains(&all.len()) {
            let (least, most) = (*count.start(), *count.end());
            let wanted = match most {
                usize::MAX => format!("at least {least}"),
                _ if least == most => least.to_string(),
                _ => format!("{least} to {most}"),
            };
            return semantic(pos, format!("{} needs {wanted} operands, found {}", clip(name), all.len()));
        }
        Ok(all)
    }

    /// Functions of values that need no syntax of their own, once `name(` has been read.
    fn plain_function(&mut self, pos: usize, name: &str, lower: &str) -> Res<Option<Ast>> {
        use CallFn::{Exp, Left, Length, Ln, Log10, Position, Power, Replace, Right, Split};
        use Function::{Call, Calendar as Part};
        let (function, count) = match lower {
            "abs" => (Function::Abs, 1..=1),
            "sign" => (Function::Sign, 1..=1),
            "mod" => (Function::Mod, 2..=2),
            "floor" => (Function::Floor, 1..=1),
            "ceil" | "ceiling" => (Function::Ceil, 1..=1),
            "trunc" => (Function::Trunc, 1..=1),
            "exp" => (Call(Exp), 1..=1),
            "ln" => (Call(Ln), 1..=1),
            "log" | "log10" => (Call(Log10), 1..=1),
            "power" | "pow" => (Call(Power), 2..=2),
            "greatest" => (Function::Greatest, 1..=usize::MAX),
            "least" => (Function::Least, 1..=usize::MAX),
            "length" | "len" | "char_length" | "character_length" => (Call(Length), 1..=1),
            "left" => (Call(Left), 2..=2),
            "right" => (Call(Right), 2..=2),
            "replace" => (Call(Replace), 3..=3),
            "split_part" => (Call(Split), 3..=3),
            "strpos" | "instr" => (Call(Position), 2..=2),
            "contains" => (Function::Contains, 2..=2),
            "starts_with" => (Function::StartsWith, 2..=2),
            "ends_with" => (Function::EndsWith, 2..=2),
            "add_months" => (Function::AddMonths, 2..=2),
            "last_day" => (Function::LastDay, 1..=1),
            "quarter" | "week" | "weekofyear" | "isoyear" | "isodow" | "dayofyear" => (Part(Calendar::parse(lower).expect("listed there")), 1..=1),
            // With the operands the other way round.
            "charindex" | "locate" => {
                let mut both = self.operands(name, pos, 2..=2)?;
                both.reverse();
                return self.node(pos, Kind::Func(Call(Position), both)).map(Some);
            }
            "ifnull" | "nvl" | "isnull" => {
                let both = self.operands(name, pos, 2..=2)?;
                return self.node(pos, Kind::Coalesce(both)).map(Some);
            }
            "if" | "iif" => {
                let [condition, yes, no] = self.operands(name, pos, 3..=3)?.try_into().expect("three operands");
                return self.node(pos, Kind::Case(None, vec![(condition, yes)], Some(no.into()))).map(Some);
            }
            "year" | "month" | "day" | "hour" | "minute" | "second" => {
                let x = self.expr()?;
                self.need_sym(")")?;
                return self.time_part(pos, pos, lower, x).map(Some);
            }
            "now" | "today" => {
                self.operands(name, pos, 0..=0)?;
                return self.now(pos, if lower == "today" { Type::Date } else { Type::Instant }).map(Some);
            }
            "current_date" | "current_timestamp" => {
                self.operands(name, pos, 0..=0)?;
                return self.now(pos, if lower == "current_date" { Type::Date } else { Type::Instant }).map(Some);
            }
            _ => return Ok(None),
        };
        let operands = self.operands(name, pos, count)?;
        self.node(pos, Kind::Func(function, operands)).map(Some)
    }

    /// `EXTRACT(unit FROM x)`.
    fn time_part(&mut self, pos: usize, at: usize, unit: &str, x: Ast) -> Res<Ast> {
        let part = match unit.to_ascii_lowercase().as_str() {
            "year" => Some(DatePart::Year),
            "month" => Some(DatePart::Month),
            "day" => Some(DatePart::Day),
            _ => None,
        };
        if let Some(p) = part {
            return self.node(pos, Kind::DatePart(p, x.into()));
        }
        if unit.eq_ignore_ascii_case("epoch") {
            return self.node(pos, Kind::Epoch(x.into()));
        }
        if let Some(c) = Calendar::parse(unit) {
            return self.node(pos, Kind::Func(Function::Calendar(c), vec![x]));
        }
        match Unit::parse(unit) {
            Some(u) => self.node(pos, Kind::Extract(u, x.into())),
            _ => unsupported(at, format!("EXTRACT of '{}'", clip(unit))),
        }
    }

    /// After `name(`: `TRIM(s)`, `TRIM(s, 'x')` and `TRIM(LEADING 'x' FROM s)`.
    fn trim(&mut self, pos: usize, lower: &str) -> Res<Ast> {
        let mut function = match lower {
            "ltrim" => CallFn::TrimLeft,
            "rtrim" => CallFn::TrimRight,
            _ => CallFn::Trim,
        };
        let mut sides = false;
        if lower == "trim" && !matches!(self.tokens.get(self.at + 1).map(|t| &t.tok), Some(Tok::Sym(")" | "," | "." | "||"))) {
            for (w, f) in [("BOTH", CallFn::Trim), ("LEADING", CallFn::TrimLeft), ("TRAILING", CallFn::TrimRight)] {
                if self.word(w) {
                    (function, sides) = (f, true);
                    break;
                }
            }
        }
        let blank = |p: &Self| p.node(pos, Kind::Literal(Value::Utf8(" ".into())));
        let (text, chars) = if (sides || lower == "trim") && self.word("FROM") {
            (self.expr()?, blank(self)?)
        } else {
            let first = self.expr()?;
            if lower == "trim" && self.word("FROM") {
                (self.expr()?, first)
            } else if !sides && self.sym(",") {
                (first, self.expr()?)
            } else {
                (first, blank(self)?)
            }
        };
        self.need_sym(")")?;
        self.node(pos, Kind::Func(Function::Call(function), vec![text, chars]))
    }

    /// After `CONCAT_WS(`: the texts that are not NULL, with the separator between them.
    fn concat_ws(&mut self, pos: usize) -> Res<Ast> {
        let separator = match self.expr()?.kind {
            Kind::Literal(Value::Utf8(s)) => s,
            _ => return unsupported(pos, "CONCAT_WS with a separator that is no string literal"),
        };
        let mut parts = Vec::new();
        while self.sym(",") {
            let x = self.expr()?;
            let before = self.node(pos, Kind::Literal(Value::Utf8(separator.clone())))?;
            parts.push(self.node(pos, Kind::Concat(vec![before, x], true))?);
        }
        self.need_sym(")")?;
        if parts.is_empty() {
            return semantic(pos, "CONCAT_WS needs a separator and at least one text");
        }
        let all = self.node(pos, Kind::Concat(parts, false))?;
        let skip = separator.chars().count() as u64;
        self.node(pos, Kind::Text(TextFn::Substring { skip, take: u64::MAX }, all.into()))
    }

    /// The unit of time that is an operand, with or without quotes.
    fn unit(&mut self, name: &str) -> Res<String> {
        let at = self.pos();
        if let (Tok::Word(w), true) = (self.tok().clone(), self.next_is(&Tok::Sym(","))) {
            self.at += 1;
            return Ok(w);
        }
        match self.expr()?.kind {
            Kind::Literal(Value::Utf8(s)) => Ok(s),
            _ => unsupported(at, format!("{} with a unit that is no string literal", clip(name))),
        }
    }

    /// After `name(`.
    fn call(&mut self, pos: usize, name: &str) -> Res<Ast> {
        let lower = name.to_ascii_lowercase();
        if let "strlen" | "regexp_replace" | "lower" | "upper" = lower.as_str() {
            let arg = self.expr()?;
            let f = match lower.as_str() {
                "strlen" => TextFn::ByteLength,
                "lower" => TextFn::Lower,
                "upper" => TextFn::Upper,
                _ => self.regex()?,
            };
            self.need_sym(")")?;
            return self.node(pos, Kind::Text(f, arg.into()));
        }
        if let "substring" | "substr" = lower.as_str() {
            let arg = self.expr()?;
            let words = self.word("FROM");
            if !words {
                self.need_sym(",")?;
            }
            let from = self.expr()?;
            let more = if words { self.word("FOR") } else { self.sym(",") };
            let take = if more { self.expr()? } else { self.node(pos, Kind::Literal(Value::Int64(i64::MAX)))? };
            self.need_sym(")")?;
            let number = |a: &Ast| if let Kind::Literal(Value::Int64(n)) = a.kind { Some(n) } else { None };
            return match (number(&from), number(&take)) {
                // Some systems count from the end then, others from before the beginning.
                (Some(..=0), _) => unsupported(from.pos, "SUBSTRING from before the first character; RIGHT(s, 3) gives the last three"),
                (_, Some(..0)) => semantic(take.pos, "SUBSTRING with a negative length"),
                (Some(from), Some(take)) => {
                    let take = if more { take.unsigned_abs() } else { u64::MAX };
                    self.node(pos, Kind::Text(TextFn::Substring { skip: from.unsigned_abs() - 1, take }, arg.into()))
                }
                _ => self.node(pos, Kind::Func(Function::Call(CallFn::Part), vec![arg, from, take])),
            };
        }
        if let "coalesce" | "concat" = lower.as_str() {
            let mut values = vec![self.expr()?];
            while self.sym(",") {
                values.push(self.expr()?);
            }
            self.need_sym(")")?;
            return self.node(pos, if lower == "concat" { Kind::Concat(values, false) } else { Kind::Coalesce(values) });
        }
        if let Some(f) = self.plain_function(pos, name, &lower)? {
            return Ok(f);
        }
        if let "trim" | "ltrim" | "rtrim" | "btrim" = lower.as_str() {
            return self.trim(pos, &lower);
        }
        if lower == "concat_ws" {
            return self.concat_ws(pos);
        }
        if lower == "position" {
            // IN belongs to the function here.
            let find = self.joined()?;
            self.need_word("IN")?;
            let text = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Func(Function::Call(CallFn::Position), vec![text, find]));
        }
        if let "date_part" | "datepart" = lower.as_str() {
            let at = self.pos();
            let unit = self.unit(name)?;
            self.need_sym(",")?;
            let x = self.expr()?;
            self.need_sym(")")?;
            return self.time_part(pos, at, &unit, x);
        }
        if let "date_add" | "date_sub" = lower.as_str() {
            let from = self.expr()?;
            self.need_sym(",")?;
            if !self.is_word("INTERVAL") {
                return unsupported(self.pos(), format!("{} without INTERVAL; write {name}(d, INTERVAL 3 MONTH), or DATE_DIFF('day', beginning, end) for the time between", clip(name)));
            }
            let moved = self.interval(pos, from, if lower == "date_add" { 1 } else { -1 })?;
            self.need_sym(")")?;
            return Ok(moved);
        }
        if lower == "nullif" {
            let a = self.expr()?;
            self.need_sym(",")?;
            let b = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::NullIf([a, b].into()));
        }
        if lower == "sqrt" {
            let x = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Sqrt(x.into()));
        }
        if lower == "round" {
            let x = self.expr()?;
            let at = self.pos();
            let places = match self.sym(",") {
                false => 0,
                true if matches!(self.tok(), Tok::Number(_)) => self.count("ROUND")?,
                true => return unsupported(at, "ROUND to a number of places that is no non-negative integer literal"),
            };
            self.need_sym(")")?;
            let Some(places) = u8::try_from(places).ok().filter(|p| *p <= 18) else {
                return unsupported(at, "ROUND to more than 18 places");
            };
            return self.node(pos, Kind::Round(x.into(), places));
        }
        if lower == "extract" {
            let at = self.pos();
            let unit = self.ident("a unit of time")?;
            self.need_word("FROM")?;
            let x = self.expr()?;
            self.need_sym(")")?;
            return self.time_part(pos, at, &unit, x);
        }
        // What `AT TIME ZONE` is called inside PostgreSQL.
        if lower == "timezone" {
            let zone = self.zone()?;
            self.need_sym(",")?;
            let x = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Zone(zone, x.into()));
        }
        if lower == "epoch" {
            let x = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::Epoch(x.into()));
        }
        if let "date_diff" | "datediff" = lower.as_str() {
            let at = self.pos();
            // Some systems write the unit without quotes.
            let unit = match self.tok().clone() {
                Tok::Word(w) if Step::parse(&w).is_some() && self.tokens.get(self.at + 1).is_some_and(|t| t.tok == Tok::Sym(",")) => {
                    self.at += 1;
                    w
                }
                _ => match self.expr()?.kind {
                    Kind::Literal(Value::Utf8(s)) => s,
                    _ => return unsupported(at, format!("{} without a unit; write DATE_DIFF('day', beginning, end)", clip(name))),
                },
            };
            let Some(step) = Step::parse(&unit) else {
                return unsupported(at, format!("DATE_DIFF in '{}'; there are second, minute, hour, day, week, month, quarter and year", clip(&unit)));
            };
            self.need_sym(",")?;
            let from = self.expr()?;
            self.need_sym(",")?;
            let to = self.expr()?;
            self.need_sym(")")?;
            return self.node(pos, Kind::DateDiff(step, [from, to].into()));
        }
        if let "lpad" | "rpad" = lower.as_str() {
            let arg = self.expr()?;
            self.need_sym(",")?;
            let at = self.pos();
            if !matches!(self.tok(), Tok::Number(_)) {
                return unsupported(at, format!("{} to a length that is no non-negative integer literal", clip(name)));
            }
            let to = self.count(name)?;
            if to > MAX_PAD {
                return unsupported(at, format!("{} to more than {MAX_PAD} characters", clip(name)));
            }
            let with = match self.sym(",") {
                false => " ".to_string(),
                true => match self.expr()?.kind {
                    Kind::Literal(Value::Utf8(s)) if !s.is_empty() => s,
                    _ => return unsupported(at, format!("{} with anything but a string literal that is not empty", clip(name))),
                },
            };
            self.need_sym(")")?;
            // Mostly numbers get zeros in front.
            let text = self.node(pos, Kind::Cast(arg.into(), Type::Utf8))?;
            return self.node(pos, Kind::Text(TextFn::Pad { left: lower == "lpad", to, with: with.into() }, text.into()));
        }
        if let "julianday" | "timestampdiff" | "age" | "datesub" | "to_seconds" | "time_to_sec" | "seconds_between" | "hours_between" | "days_between" | "unix_timestamp" =
            lower.as_str()
        {
            return unsupported(pos, format!("function '{name}'; {BETWEEN_TIMES}"));
        }
        if lower == "date_trunc" {
            let at = self.pos();
            let unit = match self.expr()?.kind {
                Kind::Literal(Value::Utf8(s)) => s,
                _ => return unsupported(at, "DATE_TRUNC with a unit that is no string literal"),
            };
            self.need_sym(",")?;
            let x = self.expr()?;
            self.need_sym(")")?;
            let start = match unit.to_ascii_lowercase().as_str() {
                "week" => Some(DatePart::WeekStart),
                "month" => Some(DatePart::MonthStart),
                "quarter" => Some(DatePart::QuarterStart),
                "year" => Some(DatePart::YearStart),
                _ => None,
            };
            if let Some(p) = start {
                return self.node(pos, Kind::Begin(p, x.into()));
            }
            return match Unit::parse(&unit) {
                Some(u) => self.node(pos, Kind::Trunc(u, x.into())),
                None => unsupported(at, format!("DATE_TRUNC to '{}'", clip(&unit))),
            };
        }
        if let "to_timestamp" | "to_date" = lower.as_str() {
            let at = self.pos();
            let text = self.expr()?.kind;
            self.need_sym(",")?;
            let format = self.expr()?.kind;
            self.need_sym(")")?;
            let (Kind::Literal(Value::Utf8(text)), Kind::Literal(Value::Utf8(format))) = (text, format) else {
                return unsupported(at, format!("{} of anything but string literals", clip(name)));
            };
            let ty = if lower == "to_date" { Type::Date } else { Type::Timestamp };
            let v = match crate::types::parse_format(&text, &format) {
                Ok(t) if ty == Type::Date => t.get(..10).unwrap_or(&t).to_string(),
                Ok(t) => t,
                Err(m) => return unsupported(at, m),
            };
            let text = self.node(pos, Kind::Literal(Value::Utf8(v)))?;
            return self.node(pos, Kind::Cast(text.into(), ty));
        }
        if let Some(call) = self.own_window(pos, name, &lower)? {
            return Ok(call);
        }
        self.aggregate(pos, name, &lower)
    }

    /// A function that only exists with OVER, once `name(` has been read.
    fn own_window(&mut self, pos: usize, name: &str, lower: &str) -> Res<Option<Ast>> {
        use WindowCall::{Framed, Own};
        let mut func = match lower {
            "row_number" => Own(WindowFunc::RowNumber),
            "rank" => Own(WindowFunc::Rank),
            "dense_rank" => Own(WindowFunc::DenseRank),
            "percent_rank" => WindowCall::PercentRank,
            "cume_dist" => WindowCall::CumeDist,
            "ntile" => WindowCall::Ntile(1),
            "lag" => Own(WindowFunc::Lag(1)),
            "lead" => Own(WindowFunc::Lead(1)),
            "first_value" => Framed(FrameFunc::First(false)),
            "last_value" => Framed(FrameFunc::Last(false)),
            "nth_value" => Framed(FrameFunc::Nth(1)),
            _ => return Ok(None),
        };
        let (mut arg, mut default) = (None, None);
        match &mut func {
            Own(WindowFunc::Lag(n) | WindowFunc::Lead(n)) => {
                arg = Some(self.expr()?);
                if self.sym(",") {
                    *n = self.count(name)?;
                    if self.sym(",") {
                        default = Some(self.expr()?);
                    }
                }
            }
            Framed(f) => {
                arg = Some(self.expr()?);
                if let FrameFunc::Nth(n) = f {
                    self.need_sym(",")?;
                    *n = self.positive(name)?;
                }
            }
            WindowCall::Ntile(n) => *n = self.positive(name)? as i64,
            _ => {}
        }
        let mut skip = self.ignores_nulls(name, func)?;
        self.need_sym(")")?;
        skip |= self.ignores_nulls(name, func)?;
        if let (true, Framed(FrameFunc::First(s) | FrameFunc::Last(s))) = (skip, &mut func) {
            *s = true;
        }
        if !self.word("OVER") {
            return syntax(pos, format!("{} needs OVER (...)", clip(name)));
        }
        let over = self.over()?;
        self.node(pos, Kind::Window(Window { func, arg, default, over }.into())).map(Some)
    }

    fn positive(&mut self, name: &str) -> Res<u64> {
        let pos = self.pos();
        match self.count(name)? {
            0 => semantic(pos, format!("{} needs a number from 1", clip(name))),
            n => Ok(n),
        }
    }

    /// `IGNORE NULLS`, or `RESPECT NULLS`, which is the default.
    fn ignores_nulls(&mut self, name: &str, func: WindowCall) -> Res<bool> {
        let pos = self.pos();
        let ignore = self.word("IGNORE");
        if ignore || self.word("RESPECT") {
            self.need_word("NULLS")?;
        }
        if ignore && !matches!(func, WindowCall::Framed(FrameFunc::First(_) | FrameFunc::Last(_))) {
            return unsupported(pos, format!("IGNORE NULLS in {}; only FIRST_VALUE and LAST_VALUE have it", clip(name)));
        }
        Ok(ignore)
    }

    /// `name(` has been read.
    fn aggregate(&mut self, pos: usize, name: &str, lower: &str) -> Res<Ast> {
        use AggFunc::{Count, Max, Min, Sum};
        let func = match lower {
            "avg" | "mean" => Func::Avg,
            // Any value will do, and this one is the same in every run.
            "any_value" => Func::Plain(Min),
            "bool_and" | "every" => Func::Plain(Min),
            "bool_or" => Func::Plain(Max),
            "count_if" | "countif" => Func::Plain(Count),
            "arg_max" | "argmax" | "max_by" => Func::ArgMax,
            "arg_min" | "argmin" | "min_by" => Func::ArgMin,
            "mode" => Func::Mode,
            "stddev" | "stddev_samp" | "std" | "stdev" => Func::Spread { sample: true, root: true },
            "stddev_pop" => Func::Spread { sample: false, root: true },
            "variance" | "var_samp" => Func::Spread { sample: true, root: false },
            "var_pop" => Func::Spread { sample: false, root: false },
            "grouping" | "grouping_id" => {
                let args = self.operands(name, pos, 1..=62)?;
                return self.node(pos, Kind::Aggregate(Func::Grouping, args));
            }
            "string_agg" | "group_concat" | "listagg" => Func::Collect { distinct: false, order: Directions::default() },
            "median" => Func::Quantile(Share { part: 1, whole: 2, between: true }),
            "quantile_cont" | "percentile_cont" => Func::Quantile(Share { part: 0, whole: 1, between: true }),
            "quantile_disc" | "percentile_disc" => Func::Quantile(Share { part: 0, whole: 1, between: false }),
            n => match AggFunc::parse(n) {
                Some(f) => Func::Plain(f),
                None => {
                    let instead = instead_of(n).map_or(String::new(), |w| format!("; {w}"));
                    return unsupported(pos, format!("function '{}'{instead}", clip(name)));
                }
            },
        };
        let (mut func, at) = (func, self.pos());
        if self.word("DISTINCT") {
            func = match func {
                Func::Plain(f @ (Count | Sum)) if lower != "count_if" && lower != "countif" => Func::Distinct(f),
                Func::Avg => Func::AvgDistinct,
                Func::Plain(Min | Max) => func,
                Func::Collect { order, .. } => Func::Collect { distinct: true, order },
                _ => return unsupported(at, format!("DISTINCT in {}", clip(name))),
            };
        }
        let mut args = Vec::new();
        if matches!(lower, "mode" | "percentile_cont" | "percentile_disc") && (lower != "mode" || self.is_sym(")")) {
            // The value stands behind: `mode() WITHIN GROUP (ORDER BY x)`.
            if let Func::Quantile(share) = &mut func {
                (share.part, share.whole) = self.share(name)?;
            }
            self.need_sym(")")?;
            if !self.word("WITHIN") {
                let m = format!("{} needs WITHIN GROUP (ORDER BY value)", clip(name));
                return syntax(pos, if lower == "mode" { "mode() needs an argument, or WITHIN GROUP (ORDER BY value)".into() } else { m });
            }
            self.need_word("GROUP")?;
            self.need_sym("(")?;
            self.need_word("ORDER")?;
            self.need_word("BY")?;
            let order = self.order()?;
            if order.descending {
                match &mut func {
                    Func::Quantile(s) if s.between => s.part = s.whole - s.part,
                    _ => return unsupported(order.ast.pos, format!("DESC in {}", clip(name))),
                }
            }
            args.push(order.ast);
        } else if self.is_sym("*") && !matches!(func, Func::Distinct(_)) {
            if func != Func::Plain(Count) || lower != "count" {
                return syntax(pos, format!("{}(*) is only valid for COUNT", clip(name)));
            }
            self.advance();
        } else {
            args.push(self.expr()?);
            if matches!(func, Func::ArgMax | Func::ArgMin) {
                self.need_sym(",")?;
                args.push(self.expr()?);
            }
            if let (Func::Quantile(share), true) = (&mut func, lower != "median") {
                self.need_sym(",")?;
                (share.part, share.whole) = self.share(name)?;
            }
        }
        let mut skip = 0;
        if let Func::Collect { distinct, .. } = func {
            let separator = if self.sym(",") { self.separator(name)? } else { ",".into() };
            skip = separator.chars().count() as u64;
            let before = self.node(pos, Kind::Literal(Value::Utf8(separator)))?;
            args = vec![self.node(pos, Kind::Concat(vec![before, args.remove(0)], true))?];
            let within = self.is_sym(")") && matches!(self.tokens.get(self.at + 1), Some(t) if matches!(&t.tok, Tok::Word(w) if w.eq_ignore_ascii_case("WITHIN")));
            if within {
                self.need_sym(")")?;
                self.need_word("WITHIN")?;
                self.need_word("GROUP")?;
                self.need_sym("(")?;
            }
            let mut order = Directions::default();
            if within || self.is_word("ORDER") {
                self.need_word("ORDER")?;
                self.need_word("BY")?;
                loop {
                    let at = self.pos();
                    let (o, bit) = (self.order()?, args.len() - 1);
                    if bit == 16 {
                        return too_large(at, format!("{} with more than 16 keys to sort by", clip(name)));
                    }
                    order.descending |= u16::from(o.descending) << bit;
                    order.nulls_first |= u16::from(o.nulls_first) << bit;
                    args.push(o.ast);
                    if !self.sym(",") {
                        break;
                    }
                }
            }
            func = Func::Collect { distinct, order };
        }
        if self.is_word("ORDER") {
            return unsupported(self.pos(), format!("ORDER BY in {}; ARG_MIN(x, y) takes the x with the smallest y", clip(name)));
        }
        self.need_sym(")")?;
        if let "bool_and" | "every" | "bool_or" = lower {
            // What is no boolean is refused there.
            let not = self.node(pos, Kind::Not(args.remove(0).into()))?;
            args.push(self.node(pos, Kind::Not(not.into()))?);
        }
        if let "count_if" | "countif" = lower {
            let one = self.node(pos, Kind::Literal(Value::Int64(1)))?;
            args = vec![self.node(pos, Kind::Case(None, vec![(args.remove(0), one)], None))?];
        }
        let mut when = self.only.clone();
        if self.word("FILTER") {
            self.need_sym("(")?;
            self.need_word("WHERE")?;
            let own = self.expr()?;
            self.need_sym(")")?;
            when = Some(if let Some(w) = when { self.node(pos, Kind::And(vec![w, own]))? } else { own });
        }
        if let Some(when) = when {
            // Aggregates pass over NULL.
            let then = if args.is_empty() { self.node(pos, Kind::Literal(Value::Int64(1)))? } else { args.remove(0) };
            args.insert(0, self.node(pos, Kind::Case(None, vec![(when, then)], None))?);
        }
        if self.word("OVER") {
            return match func {
                Func::Plain(_) | Func::Avg => {
                    let (func, over) = (WindowCall::Aggregate(func), self.over()?);
                    self.node(pos, Kind::Window(Window { func, arg: args.pop(), default: None, over }.into()))
                }
                Func::Distinct(_) | Func::AvgDistinct => unsupported(pos, "DISTINCT in a window function; group in a subquery and join it"),
                _ => unsupported(pos, format!("{} as a window function; group in a subquery and join it", clip(name))),
            };
        }
        let all = self.node(pos, Kind::Aggregate(func, args))?;
        // Each text has the separator in front, and so has all of them.
        if skip == 0 { Ok(all) } else { self.node(pos, Kind::Text(TextFn::Substring { skip, take: u64::MAX }, all.into())) }
    }

    fn separator(&mut self, name: &str) -> Res<String> {
        let Tok::Str(s) = self.tok().clone() else {
            return unsupported(self.pos(), format!("{} with a separator that is no constant text", clip(name)));
        };
        self.advance();
        Ok(s)
    }

    /// A number from 0 to 1 as a fraction.
    fn share(&mut self, name: &str) -> Res<(i64, i64)> {
        let pos = self.pos();
        let Tok::Number(n) = self.tok() else {
            return unsupported(pos, format!("{} with a share that is no literal from 0 to 1", clip(name)));
        };
        let (whole, places) = n.split_once('.').unwrap_or((n, ""));
        let places = places.trim_end_matches('0');
        let digits = format!("{}{places}", if whole.is_empty() { "0" } else { whole });
        let power = 10i64.pow(places.len().min(7) as u32);
        let Some(part) = digits.parse::<i64>().ok().filter(|p| places.len() <= 6 && *p <= power) else {
            return unsupported(pos, format!("{} with a share that is not from 0 to 1 or has more than 6 decimal places", clip(name)));
        };
        self.advance();
        Ok((part, power))
    }

    /// What WINDOW defines further on in this SELECT, whose functions come first and are read first.
    fn named_windows(&self) -> Vec<(String, usize)> {
        let tok = |i: usize| self.tokens.get(i).map_or(&Tok::End, |t| &t.tok);
        // The index behind the parentheses that open at `i`.
        let behind = |mut i: usize| {
            let mut depth = 0usize;
            loop {
                match tok(i) {
                    Tok::Sym("(") => depth += 1,
                    Tok::Sym(")") => depth = depth.saturating_sub(1),
                    Tok::End => return i,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    return i;
                }
            }
        };
        let is = |i: usize, w: &str| matches!(tok(i), Tok::Word(x) if x.eq_ignore_ascii_case(w));
        let mut i = self.at;
        while !is(i, "WINDOW") {
            if matches!(tok(i), Tok::End | Tok::Sym(")" | ";")) || ["UNION", "INTERSECT", "EXCEPT"].iter().any(|w| is(i, w)) {
                return vec![];
            }
            i = behind(i);
        }
        let mut found = Vec::new();
        loop {
            // Whatever is wrong here is reported when WINDOW is read.
            let (Tok::Word(name) | Tok::Quoted(name)) = tok(i + 1) else { return found };
            if !is(i + 2, "AS") || tok(i + 3) != &Tok::Sym("(") {
                return found;
            }
            found.push((name.clone(), i + 3));
            i = behind(i + 3);
            if tok(i) != &Tok::Sym(",") {
                return found;
            }
        }
    }

    /// `name AS (...), ...` after WINDOW. Each can build on those before it.
    fn define_windows(&mut self) -> Res<()> {
        let all = std::mem::take(&mut self.windows);
        loop {
            let pos = self.pos();
            let name = self.ident("the name of a window")?;
            if self.windows.iter().any(|w| w.0 == name) {
                return semantic(pos, format!("window '{}' is defined twice", clip(&name)));
            }
            self.need_word("AS")?;
            self.nested(Self::over_parentheses)?;
            let Some((_, at)) = all.get(self.windows.len()) else { return self.unexpected("the end of WINDOW") };
            self.windows.push((name, *at));
            if !self.sym(",") {
                return Ok(());
            }
        }
    }

    /// After `OVER`.
    fn over(&mut self) -> Res<Over> {
        if self.is_sym("(") {
            return self.nested(Self::over_parentheses);
        }
        let pos = self.pos();
        let name = self.ident("'(' or the name of a window")?;
        self.named_window(pos, &name)
    }

    /// Reads again what defines a window, because each use needs the expressions for itself.
    fn named_window(&mut self, pos: usize, name: &str) -> Res<Over> {
        let Some(i) = self.windows.iter().position(|w| w.0 == name) else {
            return semantic(pos, format!("unknown window '{}'", clip(name)));
        };
        let later = self.windows.split_off(i);
        let back = std::mem::replace(&mut self.at, later[0].1);
        let over = self.nested(Self::over_parentheses)?;
        self.reread += self.at - later[0].1;
        if self.reread > MAX_REREAD {
            return too_large(pos, "the definitions of windows together are used too often");
        }
        self.at = back;
        self.windows.extend(later);
        Ok(over)
    }

    fn over_parentheses(&mut self) -> Res<Over> {
        self.need_sym("(")?;
        let pos = self.pos();
        let words = ["PARTITION", "ROWS", "RANGE", "GROUPS", "EXCLUDE"];
        let named = !words.iter().any(|w| self.is_word(w));
        let base = if named { self.try_ident() } else { None };
        let mut over = match &base {
            Some(name) => self.named_window(pos, name)?,
            None => Over::default(),
        };
        if over.frame.is_some() {
            return semantic(pos, "a window with a frame cannot be extended; write OVER name without parentheses");
        }
        let at = self.pos();
        if self.word("PARTITION") {
            if base.is_some() {
                return semantic(at, "PARTITION BY in a window that extends another");
            }
            self.need_word("BY")?;
            over.partition.push(self.expr()?);
            while self.sym(",") {
                over.partition.push(self.expr()?);
            }
        }
        let at = self.pos();
        if self.word("ORDER") {
            if !over.order.is_empty() {
                return semantic(at, "ORDER BY in a window that extends one with ORDER BY");
            }
            self.need_word("BY")?;
            over.order.push(self.order()?);
            while self.sym(",") {
                over.order.push(self.order()?);
            }
        }
        over.frame = self.frame()?;
        if let Some(f) = over.frame {
            let far = [f.from, f.to].iter().any(|e| matches!(e, Edge::Before(_) | Edge::After(_)));
            if f.unit == FrameUnit::Groups && over.order.is_empty() {
                return semantic(f.pos, "GROUPS needs ORDER BY in the window");
            }
            if f.unit == FrameUnit::Range && far && over.order.len() != 1 {
                return semantic(f.pos, "RANGE with a distance needs exactly one expression in the ORDER BY of the window");
            }
        }
        self.need_sym(")")?;
        Ok(over)
    }

    /// `ROWS BETWEEN 2 PRECEDING AND CURRENT ROW` and the like, if there is one.
    fn frame(&mut self) -> Res<Option<Frame>> {
        let pos = self.pos();
        let units = [("ROWS", FrameUnit::Rows), ("RANGE", FrameUnit::Range), ("GROUPS", FrameUnit::Groups)];
        let Some((_, unit)) = units.into_iter().find(|u| self.word(u.0)) else { return Ok(None) };
        let between = self.word("BETWEEN");
        let from = self.edge(unit)?;
        let to = if between {
            self.need_word("AND")?;
            self.edge(unit)?
        } else {
            Edge::Current
        };
        let after = match (from, to) {
            (Edge::Last, _) | (_, Edge::First) => true,
            (Edge::After(_), to) => matches!(to, Edge::Current | Edge::Before(_)),
            (Edge::Current, to) => matches!(to, Edge::Before(_)),
            _ => false,
        };
        if after {
            return semantic(pos, "the frame of a window ends before it begins");
        }
        if self.word("EXCLUDE") {
            // The default.
            if !(self.word("NO") && self.word("OTHERS")) {
                return unsupported(pos, "EXCLUDE in a window");
            }
        }
        Ok(Some(Frame { pos, unit, from, to }))
    }

    fn edge(&mut self, unit: FrameUnit) -> Res<Edge> {
        if self.word("CURRENT") {
            self.need_word("ROW")?;
            return Ok(Edge::Current);
        }
        let pos = self.pos();
        let far = if self.word("UNBOUNDED") {
            None
        } else if self.is_word("INTERVAL") {
            let (at, n, name) = self.time()?;
            let seconds = match name.as_str() {
                "DAY" | "DAYS" => 86400,
                "HOUR" | "HOURS" => 3600,
                "MINUTE" | "MINUTES" => 60,
                "SECOND" | "SECONDS" => 1,
                _ => return unsupported(at, format!("INTERVAL in '{}' in the frame of a window; write days, hours, minutes or seconds", clip(&name))),
            };
            Some(Distance::Micros(i64::from(n) * seconds * 1_000_000))
        } else if let Tok::Number(n) = self.tok() {
            let (whole, places) = n.split_once('.').unwrap_or((n, ""));
            let places = places.trim_end_matches('0');
            let Ok(value) = format!("{whole}{places}").parse::<i64>() else {
                return unsupported(pos, format!("a frame with the distance {}", clip(n)));
            };
            let scale = places.len() as u8;
            self.advance();
            Some(Distance::Number(value, scale))
        } else {
            return self.unexpected("UNBOUNDED, CURRENT ROW or a number");
        };
        if unit != FrameUnit::Range && !matches!(far, None | Some(Distance::Number(_, 0))) {
            return semantic(pos, "ROWS and GROUPS need a whole number");
        }
        if matches!(far, Some(Distance::Number(n, _) | Distance::Micros(n)) if n < 0) {
            return semantic(pos, "the distance in a frame must not be negative");
        }
        let before = self.word("PRECEDING");
        if !before {
            self.need_word("FOLLOWING")?;
        }
        Ok(match far {
            None if before => Edge::First,
            None => Edge::Last,
            Some(d) if before => Edge::Before(d),
            Some(d) => Edge::After(d),
        })
    }

    /// The type after `CAST(a AS` or `a::`. Drivers write smaller integers behind their parameters. For single values
    /// the range is checked here. `INTEGER` is accepted for all others too. The result has 64 bits like all integers.
    fn cast_type(&mut self, a: &Ast) -> Res<Type> {
        let pos = self.pos();
        let Tok::Word(name) = self.tok() else { return self.data_type() };
        let name = name.to_ascii_uppercase();
        let range = match name.as_str() {
            "INT" | "INTEGER" | "INT4" => i32::MIN as i64..=i32::MAX as i64,
            "SMALLINT" | "INT2" => i16::MIN as i64..=i16::MAX as i64,
            _ => return self.data_type(),
        };
        let mut value = &a.kind;
        while let Kind::Cast(x, Type::Int64) = value {
            value = &x.kind;
        }
        match value {
            Kind::Param(..) | Kind::Literal(Value::Null) => {}
            Kind::Literal(Value::Int64(v)) if range.contains(v) => {}
            Kind::Literal(Value::Int64(v)) => return semantic(pos, format!("{v} is out of range for {name}")),
            // The same as BIGINT for all other values.
            _ if name.starts_with("INT") && name != "INT2" => {}
            _ => return self.data_type(),
        }
        self.at += 1;
        Ok(Type::Int64)
    }

    fn data_type(&mut self) -> Res<Type> {
        let pos = self.pos();
        let name = self.ident("a type name")?;
        Ok(match name.to_ascii_uppercase().as_str() {
            "DOUBLE" => {
                self.word("PRECISION");
                Type::Float64
            }
            "FLOAT8" => Type::Float64,
            "BIGINT" | "INT8" => Type::Int64,
            "BOOLEAN" | "BOOL" => Type::Bool,
            "DATE" => Type::Date,
            "TIMESTAMP" if self.words(&["WITH", "TIME", "ZONE"]) => Type::Instant,
            "TIMESTAMP" => {
                self.words(&["WITHOUT", "TIME", "ZONE"]);
                Type::Timestamp
            }
            "TIMESTAMPTZ" => Type::Instant,
            "VARCHAR" | "TEXT" => Type::Utf8,
            "DECIMAL" | "NUMERIC" => {
                if !self.sym("(") {
                    return unsupported(pos, "DECIMAL without digits and decimal places");
                }
                let digits = self.count("DECIMAL")?;
                let places = if self.sym(",") { self.count("DECIMAL")? } else { 0 };
                self.need_sym(")")?;
                let small = |n| u8::try_from(n).ok();
                match small(digits).zip(small(places)).and_then(|(d, p)| Meaning::any_decimal(d, p)) {
                    Some((ty, m)) => Type::of(ty, m),
                    None => return unsupported(pos, "DECIMAL with more than 38 digits, or fewer digits than decimal places"),
                }
            }
            "INT" | "INTEGER" | "SMALLINT" | "TINYINT" => {
                return unsupported(pos, format!("type '{name}'; all integers have 64 bits, so write BIGINT"));
            }
            "REAL" | "FLOAT" => return unsupported(pos, format!("type '{name}'; write DOUBLE")),
            _ => return unsupported(pos, format!("type '{}'", clip(&name))),
        })
    }
}

fn semantic_at(at: usize, m: String) -> crate::Failure {
    (at, crate::ErrorKind::Semantic, m)
}

/// Keeps error messages short whatever the input.
pub fn clip(s: &str) -> String {
    match s.char_indices().nth(60) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}
