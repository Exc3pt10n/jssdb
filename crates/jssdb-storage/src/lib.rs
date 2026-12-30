//! Typed in-memory columnar storage. Columns are immutable once built.
#![forbid(unsafe_code)]

mod csv;
mod dictionary;
pub use csv::load_csv;
pub use dictionary::{Dictionary, EncodingReport};

use jssdb_jqir::Catalog;
use jssdb_types::{DataType, Error, Field, Result, Schema, Value, cmp_f64};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Bit `i % 64` of word `i / 64` describes row `i`; unused high bits are zero.
pub type Bits = Vec<u64>;

#[inline]
pub fn get_bit(bits: &[u64], i: usize) -> bool {
    bits[i / 64] >> (i % 64) & 1 == 1
}

#[derive(Clone, Debug)]
pub enum ColumnData {
    Bool(Bits),
    Int64(Vec<i64>),
    Float64(Vec<f64>),
    /// Row `i` is `bytes[offsets[i]..offsets[i + 1]]`.
    Utf8 { offsets: Vec<usize>, bytes: String },
    /// Also logical utf8. Row `i` is entry `codes[i]`; NULL rows hold code 0.
    Dictionary { codes: Vec<u32>, dictionary: Dictionary },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnStats {
    pub null_count: usize,
    /// Semantic minimum and maximum of the non-null values.
    pub min: Option<Value>,
    pub max: Option<Value>,
}

/// Rows summarised by one zone-map entry.
pub const ZONE_ROWS: usize = 65_536;

/// Smallest and largest non-null value of each run of `ZONE_ROWS` rows; `None`
/// if a zone holds only NULLs. Bounds use semantic order, so NaN is largest.
#[derive(Clone, Debug)]
pub enum Zones {
    Int64(Vec<Option<(i64, i64)>>),
    Float64(Vec<Option<(f64, f64)>>),
    /// Not tracked for this type.
    None,
}

fn zones<T: Copy>(
    values: &[T],
    validity: Option<&[u64]>,
    cmp: impl Fn(T, T) -> std::cmp::Ordering,
) -> Vec<Option<(T, T)>> {
    let zone = |(z, vals): (usize, &[T])| {
        let live = |i: &usize| validity.is_none_or(|v| get_bit(v, z * ZONE_ROWS + i));
        (0..vals.len()).filter(live).fold(None, |acc, i| {
            let x = vals[i];
            let (lo, hi) = acc.unwrap_or((x, x));
            Some((if cmp(x, lo).is_lt() { x } else { lo }, if cmp(x, hi).is_gt() { x } else { hi }))
        })
    };
    values.chunks(ZONE_ROWS).enumerate().map(zone).collect()
}

#[derive(Clone, Debug)]
pub struct Column {
    data: ColumnData,
    /// Set bits are non-null. Absent when the column holds no NULL.
    validity: Option<Bits>,
    len: usize,
    stats: ColumnStats,
    zones: Zones,
    identity: Arc<u64>,
}

/// A number no other column of this process has or will have.
fn fresh_identity() -> Arc<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    Arc::new(NEXT.fetch_add(1, Ordering::Relaxed))
}

impl Column {
    /// Build a column, checking each value's type. NULL slots hold a zero value.
    pub fn from_values(ty: DataType, values: impl IntoIterator<Item = Value>) -> Result<Column> {
        let mut data = match ty {
            DataType::Bool => ColumnData::Bool(vec![]),
            DataType::Int64 => ColumnData::Int64(vec![]),
            DataType::Float64 => ColumnData::Float64(vec![]),
            DataType::Utf8 => ColumnData::Utf8 { offsets: vec![0], bytes: String::new() },
        };
        let (mut validity, mut len, mut stats) = (Bits::new(), 0usize, ColumnStats::default());
        for v in values {
            if len % 64 == 0 {
                validity.push(0);
                if let ColumnData::Bool(b) = &mut data {
                    b.push(0);
                }
            }
            if v.data_type().is_some_and(|t| t != ty) {
                return Err(Error::Storage(format!("value {v} at row {len} is not {ty}")));
            }
            validity[len / 64] |= u64::from(!v.is_null()) << (len % 64);
            match (&mut data, &v) {
                (ColumnData::Bool(b), v) => {
                    b[len / 64] |= u64::from(matches!(v, Value::Bool(true))) << (len % 64);
                }
                (ColumnData::Int64(d), Value::Int64(x)) => d.push(*x),
                (ColumnData::Int64(d), _) => d.push(0),
                (ColumnData::Float64(d), Value::Float64(x)) => d.push(*x),
                (ColumnData::Float64(d), _) => d.push(0.0),
                (ColumnData::Utf8 { offsets, bytes }, v) => {
                    if let Value::Utf8(s) = v {
                        bytes.push_str(s);
                    }
                    offsets.push(bytes.len());
                }
                (ColumnData::Dictionary { .. }, _) => unreachable!("built plain"),
            }
            len += 1;
            if v.is_null() {
                stats.null_count += 1;
            } else {
                if stats.min.as_ref().is_none_or(|m| v.semantic_cmp(m).is_lt()) {
                    stats.min = Some(v.clone());
                }
                if stats.max.as_ref().is_none_or(|m| v.semantic_cmp(m).is_gt()) {
                    stats.max = Some(v);
                }
            }
        }
        let validity = (stats.null_count > 0).then_some(validity);
        let zones = match &data {
            ColumnData::Int64(d) => Zones::Int64(zones(d, validity.as_deref(), |a, b| a.cmp(&b))),
            ColumnData::Float64(d) => Zones::Float64(zones(d, validity.as_deref(), cmp_f64)),
            _ => Zones::None,
        };
        Ok(Column { data, validity, len, stats, zones, identity: fresh_identity() })
    }

    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn data(&self) -> &ColumnData {
        &self.data
    }
    pub fn validity(&self) -> Option<&[u64]> {
        self.validity.as_deref()
    }
    /// Names this column's immutable contents, for caches of derived data. Only clones
    /// share it. A `Weak` to it tells when the last of them is gone.
    pub fn identity(&self) -> &Arc<u64> {
        &self.identity
    }
    pub fn zones(&self) -> &Zones {
        &self.zones
    }
    pub fn stats(&self) -> &ColumnStats {
        &self.stats
    }
    pub fn data_type(&self) -> DataType {
        match self.data {
            ColumnData::Bool(_) => DataType::Bool,
            ColumnData::Int64(_) => DataType::Int64,
            ColumnData::Float64(_) => DataType::Float64,
            ColumnData::Utf8 { .. } | ColumnData::Dictionary { .. } => DataType::Utf8,
        }
    }
    pub fn get(&self, row: usize) -> Value {
        assert!(row < self.len);
        if self.validity.as_ref().is_some_and(|v| !get_bit(v, row)) {
            return Value::Null;
        }
        match &self.data {
            ColumnData::Bool(b) => Value::Bool(get_bit(b, row)),
            ColumnData::Int64(d) => Value::Int64(d[row]),
            ColumnData::Float64(d) => Value::Float64(d[row]),
            ColumnData::Utf8 { offsets, bytes } => {
                Value::Utf8(bytes[offsets[row]..offsets[row + 1]].to_string())
            }
            ColumnData::Dictionary { codes, dictionary } => {
                Value::Utf8(dictionary.get(codes[row]).to_string())
            }
        }
    }
    pub fn heap_bytes(&self) -> usize {
        let v = self.validity.as_ref().map_or(0, |v| v.len() * 8);
        v + match &self.data {
            ColumnData::Bool(b) => b.len() * 8,
            ColumnData::Int64(d) => d.len() * 8,
            ColumnData::Float64(d) => d.len() * 8,
            ColumnData::Utf8 { offsets, bytes } => offsets.len() * 8 + bytes.len(),
            ColumnData::Dictionary { codes, dictionary } => codes.len() * 4 + dictionary.heap_bytes(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Table {
    schema: Schema,
    columns: Vec<Column>,
    rows: usize,
}

impl Table {
    pub fn new(schema: Schema, columns: Vec<Column>) -> Result<Table> {
        let bad = |m: String| Err(Error::Storage(m));
        if schema.fields.len() != columns.len() || columns.is_empty() {
            return bad(format!("{} fields, {} columns", schema.fields.len(), columns.len()));
        }
        let rows = columns[0].len();
        for (i, (f, c)) in schema.fields.iter().zip(&columns).enumerate() {
            if f.ty != c.data_type() {
                return bad(format!("column '{}' is {}, expected {}", f.name, c.data_type(), f.ty));
            }
            if c.len() != rows {
                return bad(format!("column '{}' has {} rows, expected {rows}", f.name, c.len()));
            }
            if !f.nullable && c.stats.null_count > 0 {
                return bad(format!("NULL in non-nullable column '{}'", f.name));
            }
            if schema.index_of(&f.name) != Some(i) {
                return bad(format!("duplicate column '{}'", f.name));
            }
        }
        Ok(Table { schema, columns, rows })
    }

    pub fn from_rows(fields: Vec<Field>, rows: &[Vec<Value>]) -> Result<Table> {
        if let Some(r) = rows.iter().find(|r| r.len() != fields.len()) {
            return Err(Error::Storage(format!("row has {} values, expected {}", r.len(), fields.len())));
        }
        let columns = fields
            .iter()
            .enumerate()
            .map(|(i, f)| Column::from_values(f.ty, rows.iter().map(|r| r[i].clone())))
            .collect::<Result<_>>()?;
        Table::new(Schema::new(fields), columns)
    }

    pub fn schema(&self) -> &Schema {
        &self.schema
    }
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }
    pub fn rows(&self) -> usize {
        self.rows
    }
}

#[derive(Default)]
pub struct Database {
    tables: BTreeMap<String, Table>,
}

impl Database {
    pub fn insert(&mut self, name: impl Into<String>, table: Table) {
        self.tables.insert(name.into(), table);
    }
    pub fn table(&self, name: &str) -> Option<&Table> {
        self.tables.get(name)
    }
}

impl Catalog for Database {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        self.tables.get(name).map(|t| &t.schema)
    }
}
