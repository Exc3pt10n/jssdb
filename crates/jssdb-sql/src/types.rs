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
}

impl Type {
    pub fn of(ty: DataType, meaning: Meaning) -> Type {
        match (ty, meaning) {
            (DataType::Bool, _) => Type::Bool,
            (DataType::Int64, Meaning::Plain) => Type::Int64,
            (DataType::Int64, Meaning::Date) => Type::Date,
            (DataType::Int64, Meaning::Timestamp) => Type::Timestamp,
            (DataType::Float64, _) => Type::Float64,
            (DataType::Utf8, _) => Type::Utf8,
        }
    }
    /// The type of a literal such as `DATE '2013-07-14'`.
    pub fn typed_literal(prefix: &str) -> Option<Type> {
        match prefix.to_ascii_uppercase().as_str() {
            "DATE" => Some(Type::Date),
            "TIMESTAMP" => Some(Type::Timestamp),
            _ => None,
        }
    }
    /// The type in the plan.
    pub fn data(self) -> DataType {
        match self {
            Type::Bool => DataType::Bool,
            Type::Int64 | Type::Date | Type::Timestamp => DataType::Int64,
            Type::Float64 => DataType::Float64,
            Type::Utf8 => DataType::Utf8,
        }
    }
    pub fn meaning(self) -> Meaning {
        match self {
            Type::Date => Meaning::Date,
            Type::Timestamp => Meaning::Timestamp,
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
        f.write_str(self.meaning().type_name(self.data()))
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
