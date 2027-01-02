//! Typed in-memory columnar storage. Tables change by `Table::append` and `Table::remove`.
#![forbid(unsafe_code)]

mod append;
mod changed;
mod chunks;
mod coded;
mod csv;
mod dictionary;
mod gather;
mod handles;
mod narrow;
mod numbers;
#[doc(hidden)]
pub mod parallel;
mod parts;
mod piece;
mod scratch;
mod reuse;
mod select;
mod spool;
mod stored;
mod textzones;
pub use chunks::{Chunk, Plain};
pub use coded::Making;
pub use jssdb_buffer::{Buffer, Text};
#[doc(hidden)]
pub use csv::{read_csv_as_with, read_csv_with};
pub use csv::{CsvOptions, load_csv, read_csv, read_csv_as, read_csv_in};
pub use gather::each_column;
pub use dictionary::{Dictionary, EncodingReport};
#[doc(hidden)]
pub use handles::Handles;
pub use narrow::{Codes, Decimals, Narrow, NarrowReport};
#[doc(hidden)]
pub use reuse::{Reuse, spare_bytes, spare_codes, spare_floats, spare_integers, spare_shorts};
pub use scratch::Scratch;
pub use spool::{Coder, Part, Room, Spool};
pub use stored::{LoadError, Rows, Source, Streamed, remove_more};
#[doc(hidden)]
pub use stored::push;

use chunks::View;
use jssdb_jqir::Catalog;
use jssdb_types::{DataType, Error, Field, Result, Rules, Schema, Value, cmp_f64};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::AtomicU64;
use stored::{Held, Values};

/// Bit `i % 64` of word `i / 64` describes row `i`; unused high bits are zero.
pub type Bits = Vec<u64>;

#[inline]
pub fn get_bit(bits: &[u64], i: usize) -> bool {
    bits[i / 64] >> (i % 64) & 1 == 1
}

#[derive(Clone, Debug)]
pub enum ColumnData {
    Bool(Bits),
    Int64(Buffer<i64>),
    Float64(Buffer<f64>),
    /// Row `i` is `bytes[offsets[i]..offsets[i + 1]]`.
    Utf8 { offsets: Buffer<usize>, bytes: Text },
    /// Also logical utf8. Row `i` is entry `codes[i]`; NULL rows hold code 0.
    Dictionary { codes: Buffer<u32>, dictionary: Dictionary },
    /// Also logical i64, see `Column::narrow`.
    NarrowInt64(Narrow),
    /// Also logical f64.
    NarrowFloat64(Decimals),
}

impl ColumnData {
    fn view(&self) -> View<'_> {
        match self {
            ColumnData::Bool(b) => View::Bool(b),
            ColumnData::Int64(d) => View::Int64(d),
            ColumnData::Float64(d) => View::Float64(d),
            ColumnData::Utf8 { offsets, bytes } => View::Utf8 { offsets, bytes },
            ColumnData::Dictionary { codes, dictionary } => View::Dictionary { codes, dictionary },
            ColumnData::NarrowInt64(n) => View::NarrowInt64(n),
            ColumnData::NarrowFloat64(d) => View::NarrowFloat64(d),
        }
    }

    fn data_type(&self) -> DataType {
        match self {
            ColumnData::Bool(_) => DataType::Bool,
            ColumnData::Int64(_) | ColumnData::NarrowInt64(_) => DataType::Int64,
            ColumnData::Float64(_) | ColumnData::NarrowFloat64(_) => DataType::Float64,
            ColumnData::Utf8 { .. } | ColumnData::Dictionary { .. } => DataType::Utf8,
        }
    }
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

/// Smallest and largest non-null value of a run of rows. Of equal values the first wins.
fn bounds<T: Copy>(
    rows: Range<usize>,
    validity: Option<&[u64]>,
    get: impl Fn(usize) -> T,
    cmp: impl Fn(T, T) -> Ordering,
) -> Option<(T, T)> {
    rows.filter(|r| validity.is_none_or(|v| get_bit(v, *r))).map(get).fold(None, |acc, x| {
        let (lo, hi) = acc.unwrap_or((x, x));
        Some((if cmp(x, lo).is_lt() { x } else { lo }, if cmp(x, hi).is_gt() { x } else { hi }))
    })
}

/// As `bounds`, but several times faster. Two passes over ten million numbers would cost more than copying them.
fn float_bounds(values: &[f64]) -> Option<(f64, f64)> {
    let slow = || bounds(0..values.len(), None, |r| values[r], cmp_f64);
    let (mut lo, mut hi, mut nan) = ([f64::INFINITY; 8], [f64::NEG_INFINITY; 8], false);
    let (blocks, rest) = values.as_chunks::<8>();
    // Eight independent lanes, so that the compiler can use vector instructions.
    let mut add = |block: &[f64; 8]| {
        for i in 0..8 {
            let x = block[i];
            lo[i] = if x < lo[i] { x } else { lo[i] };
            hi[i] = if x > hi[i] { x } else { hi[i] };
            nan |= x.is_nan();
        }
    };
    blocks.iter().for_each(&mut add);
    if !rest.is_empty() {
        add(&std::array::from_fn(|i| rest[i % rest.len()]));
    }
    if nan || values.is_empty() {
        return slow();
    }
    // 0.0 and -0.0 are the only equal values that differ, and the first of them counts.
    let first = |x: f64| if x == 0.0 { values.iter().copied().find(|v| *v == 0.0).unwrap_or(x) } else { x };
    Some((first(lo.into_iter().fold(f64::INFINITY, f64::min)), first(hi.into_iter().fold(f64::NEG_INFINITY, f64::max))))
}

fn int_bounds(values: &[i64]) -> Option<(i64, i64)> {
    let first = *values.first()?;
    Some(values.iter().fold((first, first), |(lo, hi), v| (lo.min(*v), hi.max(*v))))
}

/// The bounds of all rows from those of successive runs.
fn merge<T: Copy>(zones: &[Option<(T, T)>], cmp: impl Fn(T, T) -> Ordering) -> Option<(T, T)> {
    zones.iter().flatten().copied().reduce(|(lo, hi), (a, b)| {
        (if cmp(a, lo).is_lt() { a } else { lo }, if cmp(b, hi).is_gt() { b } else { hi })
    })
}

/// Zone entries from zone `first` on.
/// `values` lends or decodes some of the `len` values.
fn zones<'a, T: Copy + 'a>(
    values: impl Fn(Range<usize>) -> Cow<'a, [T]>,
    len: usize,
    validity: Option<&[u64]>,
    first: usize,
    cmp: impl Fn(T, T) -> Ordering,
    whole: impl Fn(&[T]) -> Option<(T, T)>,
) -> Vec<Option<(T, T)>> {
    let zone = |z| {
        let rows = z * ZONE_ROWS..len.min((z + 1) * ZONE_ROWS);
        let values = values(rows.clone());
        match validity {
            None => whole(&values),
            _ => bounds(rows.clone(), validity, |r| values[r - rows.start], &cmp),
        }
    };
    (first..len.div_ceil(ZONE_ROWS)).map(zone).collect()
}

/// The values of a column, which may still be in a file, see `Column::load`. Clones share them.
#[derive(Clone)]
pub struct Column {
    ty: DataType,
    len: usize,
    identity: Arc<u64>,
    held: Held,
}

/// A number no other column of this process has or will have.
fn fresh_identity() -> Arc<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    Arc::new(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

impl Column {
    /// Build a column, checking each value's type. NULL slots hold a zero value.
    pub fn from_values(ty: DataType, values: impl IntoIterator<Item = Value>) -> Result<Column> {
        let mut data = Plain::empty(ty);
        let (mut validity, mut len, mut nulls) = (Bits::new(), 0usize, false);
        for v in values {
            if len % 64 == 0 {
                validity.push(0);
                if let Plain::Bool(b) = &mut data {
                    b.push(0);
                }
            }
            if v.data_type().is_some_and(|t| t != ty) {
                return Err(Error::Storage(format!("value {v} at row {len} is not {ty}")));
            }
            validity[len / 64] |= u64::from(!v.is_null()) << (len % 64);
            match (&mut data, &v) {
                (Plain::Bool(b), v) => {
                    b[len / 64] |= u64::from(matches!(v, Value::Bool(true))) << (len % 64);
                }
                (Plain::Int64(d), Value::Int64(x)) => d.push(*x),
                (Plain::Int64(d), _) => d.push(0),
                (Plain::Float64(d), Value::Float64(x)) => d.push(*x),
                (Plain::Float64(d), _) => d.push(0.0),
                (Plain::Utf8 { offsets, bytes }, v) => {
                    if let Value::Utf8(s) = v {
                        bytes.push_str(s);
                    }
                    offsets.push(bytes.len());
                }
            }
            len += 1;
            nulls |= v.is_null();
        }
        Ok(Column::assemble(data.into(), nulls.then_some(validity), len))
    }

    /// Derive statistics and zones from well-formed values.
    fn assemble(data: ColumnData, validity: Option<Bits>, len: usize) -> Column {
        Column::assemble_with(data, validity, len, Zones::None)
    }

    /// `known` are the first zones, if the caller has them.
    fn assemble_with(data: ColumnData, validity: Option<Bits>, len: usize, known: Zones) -> Column {
        let live = validity.as_deref();
        let zones = match (&data, known) {
            (ColumnData::Int64(_) | ColumnData::NarrowInt64(_), known) => {
                let values = |r| data.integers(r).expect("integers");
                let mut z = if let Zones::Int64(z) = known { z } else { vec![] };
                z.extend(zones(values, len, live, z.len(), |a, b| a.cmp(&b), int_bounds));
                Zones::Int64(z)
            }
            (ColumnData::Float64(_) | ColumnData::NarrowFloat64(_), known) => {
                let values = |r| data.floats(r).expect("floats");
                let mut z = if let Zones::Float64(z) = known { z } else { vec![] };
                z.extend(zones(values, len, live, z.len(), cmp_f64, float_bounds));
                Zones::Float64(z)
            }
            _ => Zones::None,
        };
        let pair = |lo, hi| (Some(lo), Some(hi));
        let (min, max) = match (&data, &zones) {
            (_, Zones::Int64(z)) => merge(z, |a, b| a.cmp(&b)).map_or((None, None), |(a, b)| pair(Value::Int64(a), Value::Int64(b))),
            (_, Zones::Float64(z)) => merge(z, cmp_f64).map_or((None, None), |(a, b)| pair(Value::Float64(a), Value::Float64(b))),
            (ColumnData::Bool(b), _) => bounds(0..len, live, |r| get_bit(b, r), |a, b| a.cmp(&b))
                .map_or((None, None), |(a, b)| pair(Value::Bool(a), Value::Bool(b))),
            (ColumnData::Utf8 { offsets, bytes }, _) => {
                bounds(0..len, live, |r| &bytes[offsets[r]..offsets[r + 1]], |a, b| a.cmp(b))
                    .map_or((None, None), |(a, b)| pair(Value::Utf8(a.into()), Value::Utf8(b.into())))
            }
            (ColumnData::Dictionary { codes, dictionary: d }, _) => {
                bounds(0..len, live, |r| codes[r], |a, b| a.cmp(&b)).map_or((None, None), |(a, b)| {
                    pair(Value::Utf8(d.get(a).into()), Value::Utf8(d.get(b).into()))
                })
            }
            (_, Zones::None) => unreachable!("numbers have zones"),
        };
        let valid = live.map_or(len, |v| v.iter().map(|w| w.count_ones() as usize).sum());
        let stats = ColumnStats { null_count: len - valid, min, max };
        Column::own(Values { data, validity, len, stats, zones, coded: Default::default() })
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
        self.ty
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
            ColumnData::NarrowInt64(n) => Value::Int64(n.get(row)),
            ColumnData::NarrowFloat64(d) => Value::Float64(d.get(row)),
            ColumnData::Utf8 { offsets, bytes } => {
                Value::Utf8(bytes[offsets[row]..offsets[row + 1]].to_string())
            }
            ColumnData::Dictionary { codes, dictionary } => {
                Value::Utf8(dictionary.get(codes[row]).to_string())
            }
        }
    }
    /// Bytes that the values take in memory, without those of `coded`. As long as they are not loaded, those that they
    /// take in the file.
    pub fn heap_bytes(&self) -> usize {
        self.stored_bytes().unwrap_or_else(|| self.values_bytes())
    }
}

impl Values {
    pub(crate) fn values_bytes(&self) -> usize {
        let v = self.validity.as_ref().map_or(0, |v| v.len() * 8);
        v + match &self.data {
            ColumnData::Bool(b) => b.len() * 8,
            ColumnData::Int64(d) => d.len() * 8,
            ColumnData::Float64(d) => d.len() * 8,
            ColumnData::NarrowInt64(n) => n.heap_bytes(),
            ColumnData::NarrowFloat64(d) => d.numbers.heap_bytes(),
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
    /// Nothing here looks at them, except that they stay with the table. None if there are none.
    rules: Option<Arc<Rules>>,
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
            if !f.nullable && c.has_nulls()? {
                return bad(format!("NULL in non-nullable column '{}'", f.name));
            }
            if schema.index_of(&f.name) != Some(i) {
                return bad(format!("duplicate column '{}'", f.name));
            }
        }
        Ok(Table { schema, columns, rows, rules: None })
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
    pub fn rules(&self) -> Option<&Arc<Rules>> {
        self.rules.as_ref()
    }
    /// Whether this holds the very same columns as `other`, whatever they are called, and as little or much may be NULL.
    /// What is equal without that is not found.
    pub fn has_columns_of(&self, other: &Table) -> bool {
        let mut pairs = self.columns.iter().zip(&self.schema.fields).zip(other.columns.iter().zip(&other.schema.fields));
        self.columns.len() == other.columns.len()
            && pairs.all(|((a, f), (b, g))| Arc::ptr_eq(&a.identity, &b.identity) && f.nullable == g.nullable)
    }
    pub fn with_rules(self, rules: impl Into<Arc<Rules>>) -> Table {
        let rules = Some(rules.into()).filter(|r| !r.is_empty());
        Table { rules, ..self }
    }
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }
    pub fn rows(&self) -> usize {
        self.rows
    }
}

/// The table that a SELECT without FROM reads. Every database has it, but does not list it. Nothing else can have this name:
/// neither a statement nor an argument of a program can contain such a character. A table can well be called "".
pub const ONE_ROW: &str = "\0one row";

fn one_row() -> &'static Table {
    static ONE: OnceLock<Table> = OnceLock::new();
    ONE.get_or_init(|| {
        let field = Field::new("x", DataType::Int64, false);
        Table::from_rows(vec![field], &[vec![Value::Int64(0)]]).expect("one integer")
    })
}

/// What a name in a database can stand for.
#[derive(Clone, Debug)]
pub enum Object {
    Table(Table),
    View(jssdb_types::View),
}

impl From<Table> for Object {
    fn from(t: Table) -> Object {
        Object::Table(t)
    }
}

impl Object {
    /// 0 for a view.
    pub fn rows(&self) -> usize {
        if let Object::Table(t) = self { t.rows } else { 0 }
    }
}

/// Clones share their tables until one of them changes, so a clone is a cheap snapshot.
#[derive(Clone, Debug)]
pub struct Database {
    tables: BTreeMap<String, Arc<Table>>,
    /// None has the name of a table.
    views: BTreeMap<String, Arc<jssdb_types::View>>,
    /// See `set_room`.
    room: usize,
    /// See `set_scratch`.
    scratch: Option<Arc<Path>>,
}

impl Default for Database {
    fn default() -> Self {
        Database { tables: BTreeMap::new(), views: BTreeMap::new(), room: usize::MAX, scratch: None }
    }
}

impl Database {
    /// Where queries that run out of memory write temporary files. By default, and if that fails, they
    /// use the directory of the system for such files.
    pub fn set_scratch(&mut self, dir: &Path) {
        self.scratch = Some(dir.into());
    }
    pub fn scratch(&self) -> Option<&Path> {
        self.scratch.as_deref()
    }
    /// Also takes the place of a view.
    pub fn insert(&mut self, name: impl Into<String>, table: Table) {
        let name = name.into();
        self.views.remove(&name);
        self.tables.insert(name, Arc::new(table));
    }
    /// Create a table or view, or exchange whatever has the name. With `None` nothing has it any more.
    pub fn put(&mut self, name: &str, object: Option<Object>) {
        self.tables.remove(name);
        self.views.remove(name);
        match object {
            Some(Object::Table(t)) => drop(self.tables.insert(name.into(), Arc::new(t))),
            Some(Object::View(v)) => drop(self.views.insert(name.into(), Arc::new(v))),
            None => {}
        }
    }
    /// A copy of the table or view of this name, which shares the memory of the table.
    pub fn object(&self, name: &str) -> Option<Object> {
        let view = || self.views.get(name).map(|v| Object::View((**v).clone()));
        self.tables.get(name).map(|t| Object::Table((**t).clone())).or_else(view)
    }
    /// All views in name order.
    pub fn views(&self) -> impl Iterator<Item = (&str, &jssdb_types::View)> {
        self.views.iter().map(|(n, v)| (n.as_str(), &**v))
    }
    pub fn table(&self, name: &str) -> Option<&Table> {
        if name == ONE_ROW { Some(one_row()) } else { self.tables.get(name).map(|t| &**t) }
    }
    /// Makes a clone of the table first if a clone of the database shares it.
    pub fn table_mut(&mut self, name: &str) -> Option<&mut Table> {
        self.tables.get_mut(name).map(Arc::make_mut)
    }
    pub fn remove(&mut self, name: &str) -> Option<Table> {
        self.tables.remove(name).map(Arc::unwrap_or_clone)
    }
    /// Take the rows at `removed` out of a table and add those of `added` at its end, or change
    /// nothing and fail. Clones of the database keep the old version. Adding rows costs little even
    /// then, see `Table::append`.
    pub fn replace_rows(&mut self, name: &str, removed: &[Range<usize>], added: &Table) -> Result<()> {
        let table = self.tables.get(name).ok_or_else(|| Error::Storage(format!("no table '{name}'")))?;
        table.check_remove(removed)?;
        table.check_append(added)?;
        if !self.is_too_large(added) {
            added.load()?;
        }
        let table = self.tables.get_mut(name).expect("just found");
        if removed.is_empty() && added.rows == 0 {
            return Ok(());
        }
        let table = Arc::make_mut(table);
        table.remove(removed)?;
        table.append(added)
    }
    /// All tables in name order.
    pub fn tables(&self) -> impl Iterator<Item = (&str, &Table)> {
        self.tables.iter().map(|(n, t)| (n.as_str(), &**t))
    }
}

impl Catalog for Database {
    fn table_schema(&self, name: &str) -> Option<&Schema> {
        self.table(name).map(|t| &t.schema)
    }
    fn rules(&self, table: &str) -> Option<&Rules> {
        self.tables.get(table)?.rules.as_deref()
    }
    fn view(&self, name: &str) -> Option<&jssdb_types::View> {
        self.views.get(name).map(|v| &**v)
    }
    fn largest_sum(&self, table: &str, column: usize) -> Option<u128> {
        let t = self.tables.get(table)?;
        // Whoever wants to run the query has loaded it.
        let c = t.columns.get(column).filter(|c| c.is_loaded())?;
        match (&c.stats().min, &c.stats().max) {
            (Some(Value::Int64(lo)), Some(Value::Int64(hi))) => {
                Some(t.rows as u128 * u128::from(lo.unsigned_abs().max(hi.unsigned_abs())))
            }
            _ => None,
        }
    }
}
