use jssdb_types::{DataType, Meaning};
use std::fmt;

/// Types as SQL sees them. Plans know only the integers behind dates and times.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Type {
    Bool,
    Int64,
    Float64,
    Utf8,
    Date,
    Timestamp,
    /// A point in time.
    Instant,
    /// With this scale.
    Decimal(u8),
    /// The same with more than 18 digits. Plans know a text, see `jssdb_types::long`.
    Long(u8),
}

impl Type {
    pub fn of(ty: DataType, meaning: Meaning) -> Type {
        match (ty, meaning) {
            (DataType::Bool, _) => Type::Bool,
            (DataType::Int64, Meaning::Plain) => Type::Int64,
            (DataType::Int64, Meaning::Date) => Type::Date,
            (DataType::Int64, Meaning::Timestamp) => Type::Timestamp,
            (DataType::Int64, Meaning::Instant) => Type::Instant,
            (DataType::Int64, Meaning::Decimal(scale)) => Type::Decimal(scale),
            (DataType::Float64, _) => Type::Float64,
            (DataType::Int64, Meaning::Long(_)) => unreachable!("only texts are long decimals"),
            (DataType::Utf8, Meaning::Long(scale)) => Type::Long(scale),
            (DataType::Utf8, _) => Type::Utf8,
        }
    }
    /// The type of a literal such as `DATE '2013-07-14'`.
    pub fn typed_literal(prefix: &str) -> Option<Type> {
        match prefix.to_ascii_uppercase().as_str() {
            "DATE" => Some(Type::Date),
            "TIMESTAMP" => Some(Type::Timestamp),
            "TIMESTAMPTZ" => Some(Type::Instant),
            _ => None,
        }
    }
    /// The type in the plan.
    pub fn data(self) -> DataType {
        match self {
            Type::Bool => DataType::Bool,
            Type::Int64 | Type::Date | Type::Timestamp | Type::Instant | Type::Decimal(_) => DataType::Int64,
            Type::Float64 => DataType::Float64,
            Type::Utf8 | Type::Long(_) => DataType::Utf8,
        }
    }
    pub fn meaning(self) -> Meaning {
        match self {
            Type::Date => Meaning::Date,
            Type::Timestamp => Meaning::Timestamp,
            Type::Instant => Meaning::Instant,
            Type::Decimal(scale) => Meaning::Decimal(scale),
            Type::Long(scale) => Meaning::Long(scale),
            _ => Meaning::Plain,
        }
    }
}

impl From<DataType> for Type {
    fn from(ty: DataType) -> Type {
        Type::of(ty, Meaning::Plain)
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.meaning().type_name(self.data()))
    }
}

/// A unit of time with a fixed length.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Unit {
    Second,
    Minute,
    Hour,
    Day,
}

/// The unit of DATE_DIFF.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Time(Unit),
    Week,
    Month,
    Quarter,
    Year,
}

impl Step {
    /// Also in the plural.
    pub fn parse(s: &str) -> Option<Step> {
        let s = s.to_ascii_lowercase();
        let one = s.strip_suffix('s').unwrap_or(&s);
        Some(match one {
            "week" => Step::Week,
            "month" => Step::Month,
            "quarter" => Step::Quarter,
            "year" => Step::Year,
            _ => Step::Time(Unit::parse(one)?),
        })
    }
}

impl Unit {
    pub fn parse(s: &str) -> Option<Unit> {
        Some(match s.to_ascii_lowercase().as_str() {
            "second" => Unit::Second,
            "minute" => Unit::Minute,
            "hour" => Unit::Hour,
            "day" => Unit::Day,
            _ => return None,
        })
    }
    pub fn micros(self) -> i64 {
        let seconds = match self {
            Unit::Second => 1,
            Unit::Minute => 60,
            Unit::Hour => 3_600,
            Unit::Day => 86_400,
        };
        seconds * jssdb_types::time::MICROS_PER_SECOND
    }
}

/// Read a date and time as a PostgreSQL format such as `YYYY-MM-DD HH24:MI:SS.US` describes it, and write it as
/// `YYYY-MM-DD HH:MM:SS.ffffff`. Every field has its full width, and everything between the fields is the same in both.
pub fn parse_format(text: &str, format: &str) -> Result<String, String> {
    const FIELDS: [(&str, usize); 8] =
        [("YYYY", 4), ("MM", 2), ("DD", 2), ("HH24", 2), ("MI", 2), ("SS", 2), ("US", 6), ("MS", 3)];
    let mut found: [Option<&str>; 8] = [None; 8];
    let (mut t, mut f) = (text, format);
    let wrong = || format!("'{}' in the format '{}'", crate::parser::clip(text), crate::parser::clip(format));
    while let Some(c) = f.chars().next() {
        let field = FIELDS.iter().position(|(name, _)| f.get(..name.len()).is_some_and(|p| p.eq_ignore_ascii_case(name)));
        let Some(i) = field else {
            if c.is_alphanumeric() {
                return Err(format!("the format '{}'", crate::parser::clip(format)));
            }
            (t, f) = (t.strip_prefix(c).ok_or_else(wrong)?, &f[c.len_utf8()..]);
            continue;
        };
        let (name, width) = FIELDS[i];
        let digits = t.get(..width).filter(|d| d.bytes().all(|b| b.is_ascii_digit())).ok_or_else(wrong)?;
        if found[i].replace(digits).is_some() {
            return Err(format!("the format '{}'", crate::parser::clip(format)));
        }
        (t, f) = (&t[width..], &f[name.len()..]);
    }
    let [Some(y), month, day, hour, minute, second, micros, millis] = found else {
        return Err(format!("the format '{}' without a year", crate::parser::clip(format)));
    };
    if !t.is_empty() || (micros.is_some() && millis.is_some()) {
        return Err(wrong());
    }
    let (first, zero) = (|x: Option<&str>| x.unwrap_or("01").to_string(), |x: Option<&str>| x.unwrap_or("00").to_string());
    let part = micros.or(millis).unwrap_or("0");
    Ok(format!("{y}-{}-{} {}:{}:{}.{part}", first(month), first(day), zero(hour), zero(minute), zero(second)))
}
