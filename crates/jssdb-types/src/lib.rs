//! Logical types, values and scalar semantics shared by every JSSDB backend.
//! The normative description of these semantics is `docs/jqir.md`.
#![forbid(unsafe_code)]

mod cancel;
pub mod decimal;
pub mod long;
mod exact_sum;
mod moments;
pub mod time;
pub mod zone;
pub use cancel::Cancel;
pub use exact_sum::{BinnedSum, ExactSum};
pub use moments::{Moments, WideMoments};

use std::borrow::Cow;
use std::cmp::Ordering;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataType {
    Bool,
    Int64,
    Float64,
    Utf8,
}

impl DataType {
    pub fn name(self) -> &'static str {
        match self {
            DataType::Bool => "bool",
            DataType::Int64 => "i64",
            DataType::Float64 => "f64",
            DataType::Utf8 => "utf8",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "bool" => DataType::Bool,
            "i64" => DataType::Int64,
            "f64" => DataType::Float64,
            "utf8" => DataType::Utf8,
            _ => return None,
        })
    }
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A single logical value. `Null` is untyped here; plans carry the type.
#[derive(Clone, Debug)]
pub enum Value {
    Null,
    Bool(bool),
    Int64(i64),
    Float64(f64),
    Utf8(String),
}

impl Value {
    pub fn data_type(&self) -> Option<DataType> {
        Some(match self {
            Value::Null => return None,
            Value::Bool(_) => DataType::Bool,
            Value::Int64(_) => DataType::Int64,
            Value::Float64(_) => DataType::Float64,
            Value::Utf8(_) => DataType::Utf8,
        })
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Semantic order of two values of one type; `Null` sorts last.
    pub fn semantic_cmp(&self, other: &Value) -> Ordering {
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Null, _) => Ordering::Greater,
            (_, Value::Null) => Ordering::Less,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Int64(a), Value::Int64(b)) => a.cmp(b),
            (Value::Float64(a), Value::Float64(b)) => cmp_f64(*a, *b),
            (Value::Utf8(a), Value::Utf8(b)) => a.as_bytes().cmp(b.as_bytes()),
            _ => unreachable!("validated plans never compare different types"),
        }
    }

    /// Refines `semantic_cmp` by ordering -0.0 before +0.0. Used only to break
    /// sort ties, so that LIMIT cannot depend on physical row order.
    pub fn tiebreak_cmp(&self, other: &Value) -> Ordering {
        self.semantic_cmp(other).then_with(|| match (self, other) {
            (Value::Float64(a), Value::Float64(b)) if *a == 0.0 && *b == 0.0 => a.total_cmp(b),
            _ => Ordering::Equal,
        })
    }
}

/// Semantic equality: NULL equals NULL, NaN equals NaN, -0.0 equals +0.0.
/// This is result/grouping equality, not the three-valued `=` operator.
impl PartialEq for Value {
    fn eq(&self, other: &Value) -> bool {
        match (self.data_type(), other.data_type()) {
            (Some(a), Some(b)) if a != b => false,
            _ => self.semantic_cmp(other) == Ordering::Equal,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("NULL"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Int64(v) => write!(f, "{v}"),
            Value::Float64(v) => write!(f, "{v:?}"),
            Value::Utf8(s) => f.write_str(s),
        }
    }
}

/// Total order over f64: -inf < ... < -0 == +0 < ... < +inf < NaN, NaN == NaN.
#[inline]
pub fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
}

/// Collapse all NaNs to one payload and -0.0 to +0.0.
#[inline]
pub fn canonical_f64(v: f64) -> f64 {
    if v.is_nan() { f64::NAN } else { v + 0.0 }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub ty: DataType,
    pub nullable: bool,
    pub meaning: Meaning,
}

/// What the integers of an i64 column, or the texts of a long decimal, stand for. Plans ignore it: only what reads
/// and shows values, and the SQL frontend, need to know.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Meaning {
    #[default]
    Plain,
    /// Days since 1970-01-01.
    Date,
    /// Microseconds since 1970-01-01 00:00:00, without a time zone.
    Timestamp,
    /// Microseconds since 1970-01-01 00:00:00 UTC: a point in time, whatever clocks showed.
    Instant,
    /// A decimal number times ten to the power of this scale, at most `decimal::MAX_SCALE`.
    Decimal(u8),
    /// The same with up to 38 digits. Only for texts, which `long` explains.
    Long(u8),
}

impl Meaning {
    /// The name of `ty` with this meaning.
    pub fn type_name(self, ty: DataType) -> Cow<'static, str> {
        match self {
            Meaning::Plain => ty.name().into(),
            Meaning::Date => "date".into(),
            Meaning::Timestamp => "timestamp".into(),
            Meaning::Instant => "timestamptz".into(),
            Meaning::Decimal(scale) => format!("decimal({},{scale})", decimal::MAX_SCALE).into(),
            Meaning::Long(scale) => format!("decimal({},{scale})", long::MAX_DIGITS).into(),
        }
    }
    /// The inverse of `type_name`. A decimal may also be declared with fewer digits, but
    /// that is not enforced: values are only limited to the i64 range.
    pub fn parse_type(s: &str) -> Option<(DataType, Meaning)> {
        if let Some(inner) = s.strip_prefix("decimal(").and_then(|s| s.strip_suffix(')')) {
            let (digits, scale) = inner.split_once(',')?;
            let (digits, scale) = (digits.trim().parse().ok()?, scale.trim().parse().ok()?);
            return Meaning::any_decimal(digits, scale);
        }
        match s {
            "date" => Some((DataType::Int64, Meaning::Date)),
            "timestamp" => Some((DataType::Int64, Meaning::Timestamp)),
            "timestamptz" => Some((DataType::Int64, Meaning::Instant)),
            s => DataType::parse(s).map(|t| (t, Meaning::Plain)),
        }
    }
    /// `DECIMAL(digits, scale)`, if there is such a type. More than 18 digits are kept in another way.
    pub fn any_decimal(digits: u8, scale: u8) -> Option<(DataType, Meaning)> {
        let long = (1..=long::MAX_DIGITS).contains(&digits) && scale <= digits;
        let short = Meaning::decimal(digits, scale).map(|m| (DataType::Int64, m));
        short.or(long.then_some((DataType::Utf8, Meaning::Long(scale))))
    }
    /// `DECIMAL(digits, scale)` with at most 18 digits.
    pub fn decimal(digits: u8, scale: u8) -> Option<Meaning> {
        ((1..=decimal::MAX_SCALE).contains(&digits) && scale <= digits).then_some(Meaning::Decimal(scale))
    }
    /// Read a value as `Field::show` writes it. `None` if it is malformed.
    pub fn parse_int(self, s: &str) -> Option<i64> {
        match self {
            Meaning::Plain => s.parse().ok(),
            Meaning::Date => time::parse_date(s),
            Meaning::Timestamp => time::parse_timestamp(s),
            Meaning::Instant => time::parse_instant(s),
            Meaning::Decimal(scale) => decimal::parse(s, scale),
            // Not made of an i64.
            Meaning::Long(_) => None,
        }
    }
}

/// A value of type `ty` with this meaning as text, as `CAST(x AS VARCHAR)` gives it. Equal values give equal texts.
pub fn to_text(meaning: Meaning, v: &Value) -> Value {
    Value::Utf8(match (meaning, v) {
        (_, Value::Null) => return Value::Null,
        (Meaning::Date, Value::Int64(d)) => time::format_date(*d),
        (Meaning::Timestamp, Value::Int64(t)) => time::format_timestamp(*t),
        (Meaning::Instant, Value::Int64(t)) => time::format_instant(*t),
        (Meaning::Decimal(scale), Value::Int64(v)) => decimal::format(*v, scale),
        (Meaning::Long(scale), Value::Utf8(s)) => long::show(s, scale),
        (_, Value::Float64(x)) => f64_text(*x),
        (_, v) => v.to_string(),
    })
}

/// How a text becomes another type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reading {
    /// Text only for a decimal with more than 18 digits.
    pub ty: DataType,
    /// Other than `Plain` only for i64 and such decimals.
    pub meaning: Meaning,
    /// A text that is no such value is an error, otherwise NULL.
    pub strict: bool,
}

impl Reading {
    /// The value written in `s`, spaces around it aside. A decimal with too many places is rounded, a half away
    /// from zero. NULL if `s` is no such value and the reading is not strict.
    pub fn read(self, s: &str) -> Result<Value> {
        let t = s.trim_matches(' ');
        let found = match (self.ty, self.meaning) {
            (DataType::Bool, _) => match t.to_ascii_lowercase().as_str() {
                "true" | "t" | "1" => Some(Value::Bool(true)),
                "false" | "f" | "0" => Some(Value::Bool(false)),
                _ => None,
            },
            // Digits beyond the range must not become infinite, only the word may.
            (DataType::Float64, _) => {
                t.parse().ok().filter(|x: &f64| x.is_finite() || !t.contains(|c: char| c.is_ascii_digit())).map(Value::Float64)
            }
            (DataType::Int64, Meaning::Decimal(scale)) => decimal::parse_rounded(t, scale).map(Value::Int64),
            (DataType::Int64, m) => m.parse_int(t).map(Value::Int64),
            (DataType::Utf8, Meaning::Long(scale)) => long::parse_rounded(t, scale).map(|v| Value::Utf8(long::encode(v))),
            (DataType::Utf8, _) => unreachable!("validated type"),
        };
        match found {
            Some(v) => Ok(v),
            None if self.strict => {
                let short: String = s.chars().take(40).collect();
                let more = if short.len() < s.len() { "..." } else { "" };
                Err(Error::Unreadable(format!("'{short}{more}' is no {}", self.meaning.type_name(self.ty))))
            }
            None => Ok(Value::Null),
        }
    }
}

/// How an f64 loses decimal places, with the results of DuckDB, or its square root.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rounding {
    /// To an f64 with so many places, at most `decimal::MAX_SCALE`. What counts is the exact value,
    /// and that of 2.675 is a little less. A half is rounded away from zero. Never fails.
    Places(u8),
    /// To a decimal with so many places: times a power of ten, then a half away from zero.
    Decimal(u8),
    /// To an i64, a half to the even one.
    Whole,
    /// The square root, NaN for negative numbers. Never fails.
    Root,
}

impl Rounding {
    pub fn output(self) -> DataType {
        if matches!(self, Rounding::Places(_) | Rounding::Root) { DataType::Float64 } else { DataType::Int64 }
    }
    pub fn can_fail(self) -> bool {
        self.output() == DataType::Int64
    }
    /// Fails if the result is no i64.
    pub fn apply(self, x: f64) -> Result<Value> {
        let whole = match self {
            Rounding::Places(places) => return Ok(Value::Float64(to_places(x, places))),
            Rounding::Root => return Ok(Value::Float64(x.sqrt())),
            Rounding::Decimal(places) => (x * decimal::power(places) as f64).round(),
            Rounding::Whole => x.round_ties_even(),
        };
        // 2^63 is the first f64 that is too large.
        let limit = -(i64::MIN as f64);
        if whole >= -limit && whole < limit { Ok(Value::Int64(whole as i64)) } else { Err(Error::Overflow) }
    }
}

fn to_places(x: f64, places: u8) -> f64 {
    let power = decimal::power(places) as f64;
    let scaled = x.abs() * power;
    // From here on an f64 has no places left. Also NaN and infinity.
    if scaled.is_nan() || scaled >= (1u64 << 52) as f64 {
        return x;
    }
    // What the product lacks to be exact.
    let lost = x.abs().mul_add(power, -scaled);
    let down = scaled.floor();
    let up = (scaled - down - 0.5) + lost >= 0.0;
    ((down + f64::from(u8::from(up))) / power).copysign(x)
}

/// The shortest digits that read back as `x`, with exponents as in `1e+20` and `1e-05`.
pub fn f64_text(x: f64) -> String {
    let s = match canonical_f64(x) {
        x if x.is_nan() => return "nan".into(),
        x => format!("{x:?}"),
    };
    match s.split_once('e') {
        Some((digits, e)) => {
            let (sign, e) = e.strip_prefix('-').map_or(('+', e), |e| ('-', e));
            format!("{digits}e{sign}{e:0>2}")
        }
        None => s,
    }
}

impl Field {
    pub fn new(name: impl Into<String>, ty: DataType, nullable: bool) -> Self {
        Field { name: name.into(), ty, nullable, meaning: Meaning::Plain }
    }
    /// Panics if a type gets a meaning that it cannot have.
    pub fn meaning(self, meaning: Meaning) -> Self {
        let long = matches!(meaning, Meaning::Long(_));
        let fits = meaning == Meaning::Plain || self.ty == if long { DataType::Utf8 } else { DataType::Int64 };
        assert!(fits, "a {} has no such meaning", self.ty);
        Field { meaning, ..self }
    }
    pub fn type_name(&self) -> Cow<'static, str> {
        self.meaning.type_name(self.ty)
    }
    /// How to show a value of this column.
    pub fn show(&self, v: &Value) -> String {
        match (self.meaning, v) {
            (Meaning::Date, Value::Int64(d)) => time::format_date(*d),
            (Meaning::Timestamp, Value::Int64(t)) => time::format_timestamp(*t),
            (Meaning::Instant, Value::Int64(t)) => time::format_instant(*t),
            (Meaning::Decimal(scale), Value::Int64(v)) => decimal::format(*v, scale),
            (Meaning::Long(scale), Value::Utf8(s)) => long::show(s, scale),
            _ => v.to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Schema {
    pub fields: Vec<Field>,
}

impl Schema {
    pub fn new(fields: Vec<Field>) -> Self {
        Schema { fields }
    }
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|f| f.name == name)
    }
    /// FNV-1a over a length-prefixed encoding. Detects accidental schema drift
    /// between plan and table. It is not a cryptographic commitment.
    pub fn fingerprint(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        let mut eat = |bytes: &[u8]| {
            for b in bytes {
                h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        for f in &self.fields {
            eat(&(f.name.len() as u64).to_le_bytes());
            eat(f.name.as_bytes());
            eat(&[f.ty as u8, u8::from(f.nullable)]);
            if f.meaning != Meaning::Plain {
                eat(f.type_name().as_bytes());
            }
        }
        h
    }
}

/// What a table demands of its rows besides types and NOT NULL, and what it puts where nothing is given. Columns go by name.
/// Every name of a check, key or foreign key is there once.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    /// The value of a column that gets none. Others get NULL.
    pub defaults: Vec<(String, Value)>,
    pub checks: Vec<Check>,
    pub keys: Vec<Key>,
    pub foreign: Vec<Foreign>,
}

/// A condition that must not be false for any row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: String,
    /// On the columns of the table, without its name.
    pub sql: String,
}

/// Columns whose values together are there only once. A row with a NULL in one of them is not counted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub name: String,
    pub columns: Vec<String>,
    pub primary: bool,
}

/// Columns whose values together must be those of a row in another table, or NULL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Foreign {
    pub name: String,
    pub columns: Vec<String>,
    pub table: String,
    /// The columns of a key there, in the order of `columns`.
    pub to: Vec<String>,
}

impl Rules {
    pub fn is_empty(&self) -> bool {
        self.defaults.is_empty() && !self.has_constraints()
    }
    pub fn has_constraints(&self) -> bool {
        !(self.checks.is_empty() && self.keys.is_empty() && self.foreign.is_empty())
    }
    pub fn default_of(&self, column: &str) -> Option<&Value> {
        self.defaults.iter().find(|(c, _)| c == column).map(|(_, v)| v)
    }
    /// The names of all constraints.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        let (checks, keys) = (self.checks.iter().map(|c| &*c.name), self.keys.iter().map(|k| &*k.name));
        checks.chain(keys).chain(self.foreign.iter().map(|f| &*f.name))
    }
}

/// A query with a name, which can be read like a table. It is stored as text and compiled anew wherever it is used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    /// One `SELECT`.
    pub sql: String,
    /// New names for its first columns.
    pub columns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Malformed serialized input.
    Parse(String),
    /// Well-formed but ill-typed or inconsistent plan.
    Validation(String),
    /// Bad table construction or data loading.
    Storage(String),
    /// Data-dependent errors, which are part of query semantics.
    Overflow,
    DivisionByZero,
    /// A text that is not the number or date it was to be read as.
    Unreadable(String),
    /// The statement is fine, but what the database holds does not allow it.
    Refused(String),
    /// A configured resource limit was hit.
    ResourceLimit(String),
    /// The caller stopped the query.
    Cancelled,
    /// The query ran past its deadline.
    DeadlineExceeded,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Parse(m) => write!(f, "parse error: {m}"),
            Error::Validation(m) => write!(f, "invalid plan: {m}"),
            Error::Storage(m) => write!(f, "storage error: {m}"),
            Error::Overflow => f.write_str("integer overflow"),
            Error::DivisionByZero => f.write_str("integer division by zero"),
            Error::Unreadable(m) | Error::Refused(m) => f.write_str(m),
            Error::ResourceLimit(m) => write!(f, "resource limit exceeded: {m}"),
            Error::Cancelled => f.write_str("the query was cancelled"),
            Error::DeadlineExceeded => f.write_str("the query exceeded its time limit"),
        }
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;
