//! Which type a Parquet column gets in JSSDB.

use crate::decode::{Unit, Values};
use jssdb_types::{DataType, Meaning};
use parquet::basic::{ConvertedType, LogicalType, TimeUnit, Type as Physical};
use parquet::schema::types::Type;

/// A type to load a column as although the file calls it something else.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadAs {
    /// From bytes or JSON.
    Utf8,
    /// From integers that count days since 1970-01-01.
    Date,
    /// From points in time, whose UTC time is taken.
    Timestamp,
    /// From integers that count seconds, milliseconds or microseconds since 1970-01-01.
    TimestampS,
    TimestampMs,
    TimestampUs,
}

impl ReadAs {
    pub fn parse(s: &str) -> Option<ReadAs> {
        Some(match s {
            "utf8" => ReadAs::Utf8,
            "date" => ReadAs::Date,
            "timestamp" => ReadAs::Timestamp,
            "timestamp_s" => ReadAs::TimestampS,
            "timestamp_ms" => ReadAs::TimestampMs,
            "timestamp_us" => ReadAs::TimestampUs,
            _ => return None,
        })
    }
}

/// What the file says a column contains.
enum Content {
    Bool,
    Integer { signed: bool },
    Float,
    Text,
    Json,
    Bytes,
    Date,
    /// `utc` if the values are points in time and not what a clock showed somewhere.
    Timestamp { unit: Unit, utc: bool },
    /// The deprecated INT96, for which writers disagree about the time zone.
    OldTimestamp,
    Decimal { digits: i32, scale: i32 },
    Other(&'static str),
}

/// The type, and how to get its values. An error says what the column is instead.
pub(crate) fn of(ty: &Type, wanted: Option<ReadAs>, bytes_as_utf8: bool) -> Result<(DataType, Meaning, Values), String> {
    let content = content(ty);
    let int = |meaning, values| Ok((DataType::Int64, meaning, values));
    let text = Ok((DataType::Utf8, Meaning::Plain, Values::Text));
    let timestamp = |unit| int(Meaning::Timestamp, Values::Timestamp(unit));
    let Some(wanted) = wanted else {
        return match content {
            Content::Bool => Ok((DataType::Bool, Meaning::Plain, Values::Bool)),
            Content::Integer { signed } => int(Meaning::Plain, Values::Integer { signed }),
            Content::Float => Ok((DataType::Float64, Meaning::Plain, Values::Float)),
            Content::Text => text,
            Content::Bytes if bytes_as_utf8 => text,
            Content::Bytes => Err("binary, can be read as utf8".into()),
            Content::Json => Err("json, can be read as utf8".into()),
            Content::Date => int(Meaning::Date, Values::Date),
            Content::Timestamp { unit, utc: false } => timestamp(unit),
            Content::Timestamp { unit, utc: true } => int(Meaning::Instant, Values::Timestamp(unit)),
            Content::OldTimestamp => {
                Err("INT96, a timestamp in an unknown time zone, can be read as timestamp, which is then as stored".into())
            }
            Content::Decimal { digits, scale } => {
                let small = |n: i32| u8::try_from(n).ok();
                match small(digits).zip(small(scale)).and_then(|(d, s)| Meaning::any_decimal(d, s)) {
                    Some((DataType::Int64, m)) => int(m, Values::Decimal),
                    Some((ty, m)) => Ok((ty, m, Values::Long)),
                    None => Err(format!("decimal({digits},{scale}), more than 38 digits are not supported")),
                }
            }
            Content::Other(what) => Err(format!("{what}, not supported")),
        };
    };
    match (wanted, content) {
        (ReadAs::Utf8, Content::Bytes | Content::Json | Content::Text) => text,
        (ReadAs::Date, Content::Integer { signed: true }) => int(Meaning::Date, Values::Date),
        (ReadAs::Date, Content::Integer { signed: false }) => int(Meaning::Date, Values::UnsignedDate),
        (ReadAs::Timestamp, Content::Timestamp { unit, .. }) => timestamp(unit),
        (ReadAs::Timestamp, Content::OldTimestamp) => int(Meaning::Timestamp, Values::OldTimestamp),
        (ReadAs::TimestampS, Content::Integer { signed: true }) => timestamp(Unit::Seconds),
        (ReadAs::TimestampMs, Content::Integer { signed: true }) => timestamp(Unit::Millis),
        (ReadAs::TimestampUs, Content::Integer { signed: true }) => timestamp(Unit::Micros),
        _ => Err("not of a type that can be read as the wanted one".into()),
    }
}

fn content(ty: &Type) -> Content {
    let info = ty.get_basic_info();
    if ty.is_group() || (info.has_repetition() && info.repetition() == parquet::basic::Repetition::REPEATED) {
        return Content::Other("nested values");
    }
    let Type::PrimitiveType { physical_type, precision, scale, .. } = ty else { unreachable!("not a group") };
    let integers = matches!(physical_type, Physical::INT32 | Physical::INT64);
    let bytes = *physical_type == Physical::BYTE_ARRAY;
    let long = *physical_type == Physical::INT64;
    // An annotation that does not fit the stored values does not count as understood.
    let only = |ok: bool, c: Content| if ok { c } else { Content::Other("an invalid type") };
    let decimal = |digits, scale| {
        let ok = integers || bytes || *physical_type == Physical::FIXED_LEN_BYTE_ARRAY;
        only(ok, Content::Decimal { digits, scale })
    };
    match info.logical_type_ref() {
        Some(LogicalType::String | LogicalType::Enum) => return only(bytes, Content::Text),
        Some(LogicalType::Json) => return only(bytes, Content::Json),
        Some(LogicalType::Integer(i)) => return only(integers, Content::Integer { signed: i.is_signed }),
        Some(LogicalType::Date) => return only(*physical_type == Physical::INT32, Content::Date),
        Some(LogicalType::Decimal(d)) => return decimal(d.precision, d.scale),
        Some(LogicalType::Timestamp(t)) => {
            let unit = match t.unit {
                TimeUnit::MILLIS => Unit::Millis,
                TimeUnit::MICROS => Unit::Micros,
                TimeUnit::NANOS => Unit::Nanos,
            };
            return only(long, Content::Timestamp { unit, utc: t.is_adjusted_to_u_t_c });
        }
        Some(LogicalType::Time(_)) => return Content::Other("times of day"),
        Some(LogicalType::Uuid) => return Content::Other("uuid"),
        Some(LogicalType::Float16) => return Content::Other("floats of 16 bits"),
        Some(_) => return Content::Other("a special type"),
        None => {}
    }
    // Files from before 2018 have only these.
    match info.converted_type() {
        ConvertedType::NONE => {}
        ConvertedType::UTF8 | ConvertedType::ENUM => return only(bytes, Content::Text),
        ConvertedType::JSON => return only(bytes, Content::Json),
        ConvertedType::DATE => return only(*physical_type == Physical::INT32, Content::Date),
        ConvertedType::DECIMAL => return decimal(*precision, *scale),
        // Defined as points in time.
        ConvertedType::TIMESTAMP_MILLIS => return only(long, Content::Timestamp { unit: Unit::Millis, utc: true }),
        ConvertedType::TIMESTAMP_MICROS => return only(long, Content::Timestamp { unit: Unit::Micros, utc: true }),
        ConvertedType::INT_8 | ConvertedType::INT_16 | ConvertedType::INT_32 | ConvertedType::INT_64 => {
            return only(integers, Content::Integer { signed: true });
        }
        ConvertedType::UINT_8 | ConvertedType::UINT_16 | ConvertedType::UINT_32 | ConvertedType::UINT_64 => {
            return only(integers, Content::Integer { signed: false });
        }
        ConvertedType::TIME_MILLIS | ConvertedType::TIME_MICROS => return Content::Other("times of day"),
        ConvertedType::INTERVAL => return Content::Other("intervals"),
        _ => return Content::Other("a special type"),
    }
    match physical_type {
        Physical::BOOLEAN => Content::Bool,
        Physical::INT32 | Physical::INT64 => Content::Integer { signed: true },
        Physical::INT96 => Content::OldTimestamp,
        Physical::FLOAT | Physical::DOUBLE => Content::Float,
        Physical::BYTE_ARRAY => Content::Bytes,
        Physical::FIXED_LEN_BYTE_ARRAY => Content::Other("binary of fixed length"),
    }
}
