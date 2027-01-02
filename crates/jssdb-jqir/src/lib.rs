//! JQIR: the typed, versioned, validated logical query IR of JSSDB.
//! Logical plans say nothing about physical representation or algorithms.
#![forbid(unsafe_code)]

mod binary;
mod call;
mod longfn;
mod text;
mod textfn;
mod validate;

pub use binary::{decode, encode};
pub use call::{CallFn, CallResult, MAX_TEXT, Operand};
pub use text::{parse, print};
pub use longfn::{LongFn, LongResult};
pub use textfn::{Like, MAX_PAD, MAX_REGEXES, Replace, Slots, TextFn, lower, pad, substring, upper};
pub use validate::{ValidatedPlan, expr_field, node_schema, node_width, validate};

use jssdb_types::zone::Zone;
use jssdb_types::{DataType, Meaning, Reading, Rounding, Rules, Schema, Value, View};

pub const JQIR_VERSION: u32 = 1;
/// Hard limits applied to untrusted input before anything is executed.
pub const MAX_TEXT_BYTES: usize = 1 << 20;
pub const MAX_DEPTH: usize = 64;
pub const MAX_NODES: usize = 10_000;

/// Resolves table names to logical schemas.
pub trait Catalog {
    fn table_schema(&self, name: &str) -> Option<&Schema>;
    /// The view of this name. Only what makes plans needs to know: a plan reads the tables behind it. No table has the same name.
    fn view(&self, _name: &str) -> Option<&View> {
        None
    }
    /// What a table demands of its rows, if anything.
    fn rules(&self, _table: &str) -> Option<&Rules> {
        None
    }
    /// No sum over some of the rows of an i64 column is larger, whatever its sign. `None` if
    /// unknown. It must hold for the very table that the plan runs on.
    fn largest_sum(&self, _table: &str, _column: usize) -> Option<u128> {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Plan {
    /// Schema dependencies: table name and expected schema fingerprint.
    pub tables: Vec<(String, u64)>,
    /// Computed one after the other, before `root`.
    pub recursions: Vec<Recursion>,
    pub root: Node,
}

/// A table that a plan computes by itself. Whatever comes after it can scan it. Every column can be NULL.
#[derive(Clone, Debug, PartialEq)]
pub struct Recursion {
    pub name: String,
    /// Whether repeated rows are dropped.
    pub distinct: bool,
    pub first: Node,
    /// Runs again and again until it adds nothing. A scan of `name` in it yields the rows that the
    /// run before added, at first those of `first`.
    pub step: Node,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Scan { table: String, columns: Vec<usize> },
    Filter { predicate: Expr, input: Box<Node> },
    Project { exprs: Vec<(String, Expr)>, input: Box<Node> },
    Aggregate { keys: Vec<(String, Expr)>, aggs: Vec<Aggregate>, input: Box<Node> },
    /// Two rows match if all key pairs are equal and the condition holds. Keys compare with
    /// `eq` semantics, so NULL keys never match. The condition refers to the left columns
    /// and then the right ones, and is evaluated for all rows with equal keys. An inner
    /// join has none, since a filter above does the same.
    Join { kind: JoinKind, on: Vec<(usize, usize)>, condition: Option<Expr>, left: Box<Node>, right: Box<Node> },
    /// The rows of all inputs, repeated ones included. The columns have equal types and get
    /// the names of the first input.
    Union { inputs: Vec<Node> },
    /// The input columns and one more for each function, which sees the rows with equal
    /// `partition` columns, sorted by `order` and then like by `Sort`.
    Window { partition: Vec<usize>, order: Vec<SortKey>, funcs: Vec<Windowed>, input: Box<Node> },
    Sort { keys: Vec<SortKey>, input: Box<Node> },
    /// Drop `skip` rows, then keep `count`. Only valid directly above `Sort`;
    /// otherwise the result is not determined.
    Limit { count: u64, skip: u64, input: Box<Node> },
}

impl Node {
    /// Call `f` for each table that is read, with the positions of the columns.
    pub fn each_scan<'a>(&'a self, f: &mut dyn FnMut(&'a str, &'a [usize])) {
        match self {
            Node::Scan { table, columns } => f(table, columns),
            Node::Join { left, right, .. } => [left, right].into_iter().for_each(|n| n.each_scan(f)),
            Node::Union { inputs } => inputs.iter().for_each(|n| n.each_scan(f)),
            Node::Filter { input, .. } | Node::Project { input, .. } | Node::Aggregate { input, .. }
            | Node::Window { input, .. } | Node::Sort { input, .. } | Node::Limit { input, .. } => input.each_scan(f),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Aggregate {
    pub name: String,
    pub func: AggFunc,
    /// `None` only for COUNT(*).
    pub arg: Option<Expr>,
    /// Only for `ArgMin` and `ArgMax`: what is least or greatest.
    pub by: Option<Expr>,
}

impl Aggregate {
    /// What it computes with.
    pub fn args(&self) -> impl Iterator<Item = &Expr> {
        self.arg.iter().chain(&self.by)
    }

    /// The same of other expressions.
    pub fn map(&self, mut f: impl FnMut(&Expr) -> Expr) -> Aggregate {
        Aggregate { name: self.name.clone(), func: self.func, arg: self.arg.as_ref().map(&mut f), by: self.by.as_ref().map(f) }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Windowed {
    pub name: String,
    pub func: WindowFunc,
    /// A column of the input. `None` for functions without an argument and for COUNT(*).
    pub arg: Option<usize>,
}

/// Peers are rows of a partition with equal `order` columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowFunc {
    RowNumber,
    /// One more than the number of rows before the first peer.
    Rank,
    /// One more than the number of different peers before.
    DenseRank,
    /// The value so many rows before, or NULL.
    Lag(u64),
    Lead(u64),
    /// From the start of the partition to the last peer.
    Aggregate(AggFunc),
    /// From the start of the partition to this row.
    Running(AggFunc),
    /// Over the rows of a frame.
    Framed(FrameFunc, Frame),
    /// In the first row of the partition all its texts, one after the other without NULLs; NULL in the
    /// other rows and if there is none.
    Collect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFunc {
    Aggregate(AggFunc),
    /// The value in the first row of the frame or, if true, in the first one where it is not NULL.
    First(bool),
    Last(bool),
    /// The value in the row with this number, counted from 1.
    Nth(u64),
}

/// Some rows of the partition, one after the other, relative to each row. Can be empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub unit: FrameUnit,
    pub from: Edge,
    /// Included.
    pub to: Edge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// The first row of the partition.
    First,
    /// So many units behind the row, or before it if negative. 0 is the row, and except with `Rows` all its peers.
    Near(i64),
    /// The last row of the partition.
    Last,
}

impl WindowFunc {
    /// Whether the result depends on the order among peers.
    pub fn is_positional(self) -> bool {
        match self {
            WindowFunc::Rank | WindowFunc::DenseRank | WindowFunc::Aggregate(_) => false,
            WindowFunc::Framed(FrameFunc::Aggregate(_), f) => f.unit == FrameUnit::Rows,
            _ => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortKey {
    pub column: usize,
    pub descending: bool,
    pub nulls_first: bool,
}

#[derive(Clone, Debug)]
pub enum Expr {
    Column(usize),
    /// The type is explicit so that typed NULLs are representable.
    Literal(DataType, Value),
    Arith(ArithOp, Box<Expr>, Box<Expr>),
    Compare(CmpOp, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    IsNull(Box<Expr>),
    /// i64 -> f64, rounding to nearest even.
    ToF64(Box<Expr>),
    /// The second if the first is true, the third if it is false or NULL. The one
    /// not chosen cannot raise an error.
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Text(TextFn, Box<Expr>),
    /// The i64 are days since 1970-01-01. Cannot fail.
    DatePart(DatePart, Box<Expr>),
    /// Between timestamps in UTC and what clocks in a place show then. Cannot fail.
    Zone(ZoneFn, Box<Expr>),
    /// With decimals of more than 18 digits.
    Long(LongFn, Vec<Expr>),
    Call(CallFn, Vec<Expr>),
    /// One text after the other, NULL if one of them is. Cannot fail, except for want of memory.
    Concat(Box<Expr>, Box<Expr>),
    /// As `jssdb_types::to_text`. Only an i64 has another meaning than `Plain`. Cannot fail.
    ToText(Meaning, Box<Expr>),
    /// As `Reading::read`. Fails if it is strict.
    FromText(Reading, Box<Expr>),
    /// As `Rounding::apply`.
    Round(Rounding, Box<Expr>),
}

/// Two expressions are only equal if they are written alike. As values, 0.0 and -0.0 are equal, but
/// not what comes of dividing by them.
impl PartialEq for Expr {
    fn eq(&self, other: &Expr) -> bool {
        use Expr::*;
        match (self, other) {
            (Literal(t, Value::Float64(a)), Literal(u, Value::Float64(b))) => t == u && a.to_bits() == b.to_bits(),
            (Literal(t, a), Literal(u, b)) => t == u && a == b,
            (Column(a), Column(b)) => a == b,
            (Arith(o, a, b), Arith(p, c, d)) => o == p && a == c && b == d,
            (Compare(o, a, b), Compare(p, c, d)) => o == p && a == c && b == d,
            (And(a, b), And(c, d)) | (Or(a, b), Or(c, d)) | (Concat(a, b), Concat(c, d)) => a == c && b == d,
            (Not(a), Not(b)) | (IsNull(a), IsNull(b)) | (ToF64(a), ToF64(b)) => a == b,
            (If(a, b, c), If(d, e, f)) => a == d && b == e && c == f,
            (Text(f, a), Text(g, b)) => f == g && a == b,
            (DatePart(p, a), DatePart(q, b)) => p == q && a == b,
            (Zone(z, a), Zone(y, b)) => z == y && a == b,
            (Long(f, a), Long(g, b)) => f == g && a == b,
            (Call(f, a), Call(g, b)) => f == g && a == b,
            (ToText(m, a), ToText(n, b)) => m == n && a == b,
            (FromText(r, a), FromText(q, b)) => r == q && a == b,
            (Round(m, a), Round(n, b)) => m == n && a == b,
            // Every kind is above, so these are different ones.
            (
                Column(_) | Literal(..) | Arith(..) | Compare(..) | And(..) | Or(..) | Not(_) | IsNull(_) | ToF64(_) | If(..)
                | Text(..) | DatePart(..) | Zone(..) | Long(..) | Call(..) | Concat(..) | ToText(..) | FromText(..) | Round(..),
                _,
            ) => false,
        }
    }
}

macro_rules! named_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$n:meta])* $v:ident = $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$n])* $v),+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];
            pub fn name(self) -> &'static str { match self { $($name::$v => $s),+ } }
            pub fn parse(s: &str) -> Option<Self> {
                match s { $($s => Some($name::$v),)+ _ => None }
            }
        }
    };
}

named_enum!(
    /// Which rows a join yields.
    JoinKind {
        /// Every matching pair: the left columns, then the right ones.
        Inner = "join",
        /// These, and left rows without a match with NULL in all right columns.
        Left = "left-join",
        /// Left rows with a match, once each and without right columns.
        Semi = "semi-join",
        /// Left rows without a match.
        Anti = "anti-join",
    }
);
named_enum!(
    /// What the distance to an edge of a frame counts.
    FrameUnit {
        Rows = "rows",
        /// The difference in the only `order` column, an i64, in the direction of the order. A NULL is as far from
        /// all values as the ends of the partition, and at any distance from other NULLs.
        Range = "range",
        /// Groups of peers.
        Groups = "groups",
    }
);
named_enum!(ArithOp { Add = "add", Sub = "sub", Mul = "mul", Div = "div" });
named_enum!(CmpOp { Eq = "eq", Ne = "ne", Lt = "lt", Le = "le", Gt = "gt", Ge = "ge" });
named_enum!(DatePart {
    Year = "year",
    Month = "month",
    Day = "day",
    /// These give a day again.
    WeekStart = "week-start",
    MonthStart = "month-start",
    QuarterStart = "quarter-start",
    YearStart = "year-start",
});

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
    /// Of i64 or f64: how far the values are from their mean, squared and added up. Computed exactly and rounded once to an f64.
    Squares,
    /// Of i64 or f64: a value or what lies between two at some place of the sorted values.
    Quantile(Share),
    /// Of texts that stand for decimals with more than 18 digits, and gives such a text. Only the whole sum can overflow.
    LongSum,
    /// The value in the row with the least or greatest `by`, and of several ones the least value. Rows with a NULL in one of the two do not count.
    ArgMin,
    ArgMax,
}

impl AggFunc {
    /// Those that are window functions, too. Their place here is their tag in the binary form.
    pub const ALL: &[AggFunc] = &[AggFunc::Count, AggFunc::Sum, AggFunc::Min, AggFunc::Max];

    pub fn name(self) -> &'static str {
        match self {
            AggFunc::Count => "count",
            AggFunc::Sum => "sum",
            AggFunc::Min => "min",
            AggFunc::Max => "max",
            AggFunc::Squares => "squares",
            AggFunc::Quantile(s) if s.between => "quantile-between",
            AggFunc::Quantile(_) => "quantile",
            AggFunc::LongSum => "long-sum",
            AggFunc::ArgMin => "arg-min",
            AggFunc::ArgMax => "arg-max",
        }
    }
    /// One of `ALL`.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|f| f.name() == s)
    }
    /// Stands for it in the binary form. Quantiles have a share besides.
    pub fn tag(self) -> u8 {
        match self {
            AggFunc::Count => 0,
            AggFunc::Sum => 1,
            AggFunc::Min => 2,
            AggFunc::Max => 3,
            AggFunc::Squares => 4,
            AggFunc::Quantile(Share { between: false, .. }) => 5,
            AggFunc::Quantile(_) => 6,
            AggFunc::LongSum => 7,
            AggFunc::ArgMin => 8,
            AggFunc::ArgMax => 9,
        }
    }
}

/// The place `part / whole` of the way from the first to the last of some sorted values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Share {
    pub part: i64,
    pub whole: i64,
    /// Whether to interpolate between two values. Otherwise it is the first value with at least this share of them up to it.
    pub between: bool,
}

impl Share {
    /// From 0 to 1, in parts that are not too small to compute with.
    pub fn is_valid(self) -> bool {
        (1..=1_000_000_000).contains(&self.whole) && (0..=self.whole).contains(&self.part)
    }

    /// Which of `count` sorted values it is, counted from 0, and how many of `whole` parts of the way to the next one remain.
    pub fn place(self, count: usize) -> (usize, i64) {
        let (part, whole) = (self.part as u128, self.whole as u128);
        if self.between {
            let steps = (count.max(1) - 1) as u128 * part;
            return ((steps / whole) as usize, (steps % whole) as i64);
        }
        (((count as u128 * part).div_ceil(whole) as usize).max(1) - 1, 0)
    }

    /// The value behind `low`, where so many parts of the way to `high` remain.
    pub fn between(self, low: f64, high: f64, rest: i64) -> f64 {
        // Two infinities have no difference.
        if rest == 0 || low == high { low } else { low + (high - low) * (rest as f64 / self.whole as f64) }
    }
}


/// A time zone and the direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ZoneFn {
    pub zone: Zone,
    /// From what clocks there show to UTC. Otherwise from UTC.
    pub to_utc: bool,
}

impl ZoneFn {
    pub fn of(self, micros: i64) -> i64 {
        if self.to_utc { self.zone.to_utc(micros) } else { self.zone.from_utc(micros) }
    }
}

impl DatePart {
    pub fn of(self, days: i64) -> i64 {
        use jssdb_types::time::{civil, start_of_months, start_of_week};
        match self {
            DatePart::Year => civil(days).0,
            DatePart::Month => civil(days).1,
            DatePart::Day => civil(days).2,
            DatePart::WeekStart => start_of_week(days),
            DatePart::MonthStart => start_of_months(days, 1),
            DatePart::QuarterStart => start_of_months(days, 3),
            DatePart::YearStart => start_of_months(days, 12),
        }
    }

    /// `of` for many days, which is faster together.
    #[inline(always)]
    pub fn of_all(self, days: &[i64]) -> Vec<i64> {
        use jssdb_types::time::civil_all;
        match self {
            DatePart::Year => civil_all(days, |y, _, _| y),
            DatePart::Month => civil_all(days, |_, m, _| m),
            DatePart::Day => civil_all(days, |_, _, d| d),
            _ => days.iter().map(|d| self.of(*d)).collect(),
        }
    }
}

impl CmpOp {
    #[inline]
    pub fn matches(self, o: std::cmp::Ordering) -> bool {
        match self {
            CmpOp::Eq => o.is_eq(),
            CmpOp::Ne => o.is_ne(),
            CmpOp::Lt => o.is_lt(),
            CmpOp::Le => o.is_le(),
            CmpOp::Gt => o.is_gt(),
            CmpOp::Ge => o.is_ge(),
        }
    }
    /// The operator with its operands swapped.
    pub fn flip(self) -> Self {
        match self {
            CmpOp::Lt => CmpOp::Gt,
            CmpOp::Le => CmpOp::Ge,
            CmpOp::Gt => CmpOp::Lt,
            CmpOp::Ge => CmpOp::Le,
            o => o,
        }
    }
}

/// Terse constructors for building plans in Rust.
pub mod build {
    use super::*;
    pub fn col(i: usize) -> Expr { Expr::Column(i) }
    pub fn int(v: i64) -> Expr { Expr::Literal(DataType::Int64, Value::Int64(v)) }
    pub fn float(v: f64) -> Expr { Expr::Literal(DataType::Float64, Value::Float64(v)) }
    pub fn boolean(v: bool) -> Expr { Expr::Literal(DataType::Bool, Value::Bool(v)) }
    pub fn text(v: &str) -> Expr { Expr::Literal(DataType::Utf8, Value::Utf8(v.into())) }
    pub fn null(t: DataType) -> Expr { Expr::Literal(t, Value::Null) }
    pub fn arith(op: ArithOp, a: Expr, b: Expr) -> Expr { Expr::Arith(op, a.into(), b.into()) }
    pub fn cmp(op: CmpOp, a: Expr, b: Expr) -> Expr { Expr::Compare(op, a.into(), b.into()) }
    pub fn and(a: Expr, b: Expr) -> Expr { Expr::And(a.into(), b.into()) }
    pub fn or(a: Expr, b: Expr) -> Expr { Expr::Or(a.into(), b.into()) }
    pub fn not(a: Expr) -> Expr { Expr::Not(a.into()) }
    pub fn is_null(a: Expr) -> Expr { Expr::IsNull(a.into()) }
    pub fn to_f64(a: Expr) -> Expr { Expr::ToF64(a.into()) }
    pub fn if_else(c: Expr, a: Expr, b: Expr) -> Expr { Expr::If(c.into(), a.into(), b.into()) }
    pub fn concat(a: Expr, b: Expr) -> Expr { Expr::Concat(a.into(), b.into()) }
    pub fn to_text(m: Meaning, a: Expr) -> Expr { Expr::ToText(m, a.into()) }
    pub fn from_text(r: Reading, a: Expr) -> Expr { Expr::FromText(r, a.into()) }
    pub fn round(r: Rounding, a: Expr) -> Expr { Expr::Round(r, a.into()) }
    pub fn long(f: LongFn, args: Vec<Expr>) -> Expr { Expr::Long(f, args) }
    pub fn call(f: CallFn, args: Vec<Expr>) -> Expr { Expr::Call(f, args) }
    pub fn zone(z: ZoneFn, a: Expr) -> Expr { Expr::Zone(z, a.into()) }
    pub fn date_part(p: DatePart, a: Expr) -> Expr { Expr::DatePart(p, a.into()) }
    pub fn text_fn(f: TextFn, a: Expr) -> Expr { Expr::Text(f, a.into()) }
    pub fn scan(table: &str, columns: &[usize]) -> Node {
        Node::Scan { table: table.into(), columns: columns.to_vec() }
    }
    pub fn agg(name: &str, func: AggFunc, arg: Option<Expr>) -> Aggregate {
        Aggregate { name: name.into(), func, arg, by: None }
    }
    /// The value of `arg` where `by` is greatest, or else least.
    pub fn arg_best(name: &str, greatest: bool, arg: Expr, by: Expr) -> Aggregate {
        let func = if greatest { AggFunc::ArgMax } else { AggFunc::ArgMin };
        Aggregate { name: name.into(), func, arg: Some(arg), by: Some(by) }
    }
    impl Node {
        pub fn filter(self, predicate: Expr) -> Node {
            Node::Filter { predicate, input: self.into() }
        }
        pub fn project(self, exprs: Vec<(&str, Expr)>) -> Node {
            let exprs = exprs.into_iter().map(|(n, e)| (n.to_string(), e)).collect();
            Node::Project { exprs, input: self.into() }
        }
        pub fn aggregate(self, keys: Vec<(&str, Expr)>, aggs: Vec<Aggregate>) -> Node {
            let keys = keys.into_iter().map(|(n, e)| (n.to_string(), e)).collect();
            Node::Aggregate { keys, aggs, input: self.into() }
        }
        pub fn join(self, right: Node, on: &[(usize, usize)]) -> Node {
            self.join_as(JoinKind::Inner, right, on, None)
        }
        pub fn join_as(self, kind: JoinKind, right: Node, on: &[(usize, usize)], condition: Option<Expr>) -> Node {
            Node::Join { kind, on: on.to_vec(), condition, left: self.into(), right: right.into() }
        }
        pub fn union(self, other: Node) -> Node {
            Node::Union { inputs: vec![self, other] }
        }
        pub fn window(self, partition: &[usize], order: Vec<SortKey>, funcs: Vec<Windowed>) -> Node {
            Node::Window { partition: partition.to_vec(), order, funcs, input: self.into() }
        }
        pub fn sort(self, keys: Vec<SortKey>) -> Node {
            Node::Sort { keys, input: self.into() }
        }
        pub fn limit(self, count: u64) -> Node {
            self.slice(0, count)
        }
        /// `count` rows after the first `skip`.
        pub fn slice(self, skip: u64, count: u64) -> Node {
            Node::Limit { count, skip, input: self.into() }
        }
        /// Attach the schema fingerprints of every referenced table.
        pub fn into_plan(self, catalog: &dyn Catalog) -> Plan {
            fn tables(n: &Node, out: &mut Vec<String>) {
                match n {
                    Node::Scan { table, .. } => {
                        if !out.contains(table) { out.push(table.clone()) }
                    }
                    Node::Join { left, right, .. } => {
                        tables(left, out);
                        tables(right, out);
                    }
                    Node::Union { inputs } => inputs.iter().for_each(|n| tables(n, out)),
                    Node::Filter { input, .. } | Node::Project { input, .. }
                    | Node::Aggregate { input, .. } | Node::Window { input, .. } | Node::Sort { input, .. }
                    | Node::Limit { input, .. } => tables(input, out),
                }
            }
            let mut names = Vec::new();
            tables(&self, &mut names);
            let tables = names
                .into_iter()
                .map(|n| { let fp = catalog.table_schema(&n).map_or(0, Schema::fingerprint); (n, fp) })
                .collect();
            Plan { tables, recursions: vec![], root: self }
        }
    }
}
