//! Reads from any database that has an ODBC driver on this computer. No driver is part of JSSDB:
//! many may not be passed on, so whoever needs one installs it from its maker.
//!
//! This crate exists to keep the unsafe code for that in one small place.
#![deny(unsafe_op_in_unsafe_fn)]

mod api;

use api::{Api, DBC, ENV, Handle, NO_DATA, NTS, NULL_DATA, Ret, STMT, SUCCESS, WITH_INFO, api};
use std::ffi::c_void;
use std::ptr::{null, null_mut};

#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    /// Five characters that say what kind of error it is. Empty if there is no driver manager.
    pub state: String,
    pub text: String,
}

type Done<T> = Result<T, Error>;

/// Numbers for `SQL...` types in [`Column::kind`].
pub mod kind {
    pub const BIT: i16 = -7;
    pub const TINYINT: i16 = -6;
    pub const BIGINT: i16 = -5;
    pub const NUMERIC: i16 = 2;
    pub const DECIMAL: i16 = 3;
    pub const INTEGER: i16 = 4;
    pub const SMALLINT: i16 = 5;
    pub const FLOAT: i16 = 6;
    pub const REAL: i16 = 7;
    pub const DOUBLE: i16 = 8;
    pub const DATE: i16 = 91;
    pub const TIMESTAMP: i16 = 93;
    pub const BINARY: i16 = -2;
    pub const VARBINARY: i16 = -3;
    pub const LONGVARBINARY: i16 = -4;
    /// Db2 has numbers of its own.
    pub const GRAPHIC: i16 = -95;
    pub const BLOB: i16 = -98;
    /// As many digits as each value needs.
    pub const DECFLOAT: i16 = -360;
    /// Db2 puts a byte order mark before the text.
    pub const XML: i16 = -370;
    /// `datetimeoffset` of SQL Server, which arrives as text with the distance to UTC.
    pub const WITH_OFFSET: i16 = -155;
}

/// A column of a result.
#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub kind: i16,
    /// Characters or digits, 0 if unknown.
    pub size: usize,
    /// Digits behind the point.
    pub digits: i16,
}

/// A row. Numbers have a point, dates look like `2027-01-31` and times like `2027-01-31 12:00:00.5`.
/// Bytes are written as `00FF`.
pub type Row = Vec<Option<String>>;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn narrow(units: &[u16]) -> String {
    String::from_utf16_lossy(units)
}

/// A handle that is freed after all that were made from it.
struct Owned {
    api: &'static Api,
    kind: i16,
    raw: Handle,
}

impl Owned {
    fn new(api: &'static Api, kind: i16, parent: Option<&Owned>) -> Done<Owned> {
        let mut raw = null_mut();
        // SAFETY: the parent is alive, and `raw` takes one handle.
        let r = unsafe { (api.alloc_handle)(kind, parent.map_or(null_mut(), |p| p.raw), &mut raw) };
        match parent {
            _ if good(r) => Ok(Owned { api, kind, raw }),
            Some(p) => Err(p.error()),
            None => Err(Error { state: String::new(), text: "no ODBC environment".into() }),
        }
    }

    fn check(&self, r: Ret) -> Done<()> {
        if good(r) { Ok(()) } else { Err(self.error()) }
    }

    /// What the last call on this handle has to say.
    fn error(&self) -> Error {
        let mut out = Error { state: String::new(), text: String::new() };
        for i in 1..=8 {
            let (mut state, mut native, mut len, mut text) = ([0u16; 6], 0, 0, [0u16; 2048]);
            // SAFETY: the buffers are as long as is said.
            let r = unsafe {
                (self.api.get_diag_rec)(self.kind, self.raw, i, state.as_mut_ptr(), &mut native, text.as_mut_ptr(), text.len() as i16, &mut len)
            };
            if !good(r) {
                break;
            }
            let message = narrow(&text[..(len.max(0) as usize).min(text.len() - 1)]);
            // Oracle says it is longer than it is.
            let message = message.split('\0').next().unwrap_or_default();
            if out.text.is_empty() {
                out.state = narrow(&state[..5]);
            }
            if !out.text.contains(message.trim()) {
                out.text += if out.text.is_empty() { "" } else { ". " };
                out.text += message.trim();
            }
        }
        if out.text.is_empty() {
            out = Error { state: "HY000".into(), text: "unknown error".into() };
        }
        out
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is alive, and nothing uses it any more.
        unsafe { (self.api.free_handle)(self.kind, self.raw) };
    }
}

fn good(r: Ret) -> bool {
    r == SUCCESS || r == WITH_INFO
}

fn environment() -> Done<Owned> {
    let api = api().map_err(|text| Error { state: String::new(), text })?;
    let env = Owned::new(api, ENV, None)?;
    const VERSION: i32 = 200;
    // SAFETY: this attribute takes a number in place of the pointer.
    env.check(unsafe { (api.set_env_attr)(env.raw, VERSION, 3 as *mut c_void, 0) })?;
    Ok(env)
}

/// Have the driver of Oracle hand over all characters. Without this it takes `A` for `Ä` in rows with long
/// texts. To be called first of all: it changes the environment, so it does nothing once other threads run.
pub fn prepare() {
    const LANG: &str = "NLS_LANG";
    let alone = cfg!(windows) || std::fs::read_dir("/proc/self/task").is_ok_and(|t| t.count() == 1);
    if alone && std::env::var_os(LANG).is_none() {
        // SAFETY: nobody else can read the environment now. On Windows that would do no harm.
        unsafe { std::env::set_var(LANG, ".AL32UTF8") };
    }
}

/// The names of the drivers that are installed.
pub fn drivers() -> Done<Vec<String>> {
    let env = environment()?;
    let mut out = Vec::new();
    loop {
        let (mut name, mut len, mut about, mut about_len) = ([0u16; 512], 0i16, [0u16; 4096], 0i16);
        let direction = if out.is_empty() { 2 } else { 1 };
        // SAFETY: the buffers are as long as is said.
        let r = unsafe {
            (env.api.drivers)(env.raw, direction, name.as_mut_ptr(), name.len() as i16, &mut len, about.as_mut_ptr(), about.len() as i16, &mut about_len)
        };
        if !good(r) {
            return Ok(out);
        }
        out.push(narrow(&name[..(len.max(0) as usize).min(name.len())]));
    }
}

/// Fields are dropped in this order.
pub struct Connection {
    dbc: Connected,
    _env: Owned,
}

struct Connected(Owned);

impl Drop for Connected {
    fn drop(&mut self) {
        // SAFETY: the handle is connected, and all statements are gone, because they borrow it.
        unsafe {
            (self.0.api.end_tran)(DBC, self.0.raw, 1);
            (self.0.api.disconnect)(self.0.raw);
        }
    }
}

impl Connection {
    /// Connect with a text such as `Driver={HDBODBC};ServerNode=db:30015;UID=reader;PWD=...`.
    pub fn new(text: &str, login_seconds: usize) -> Done<Connection> {
        let env = environment()?;
        let dbc = Owned::new(env.api, DBC, Some(&env))?;
        let set = |attribute: i32, value: usize| {
            // SAFETY: these attributes take a number in place of the pointer. A driver may refuse them.
            unsafe { (dbc.api.set_connect_attr)(dbc.raw, attribute, value as *mut c_void, 0) }
        };
        const LOGIN_TIMEOUT: i32 = 103;
        const ACCESS_MODE: i32 = 101;
        set(LOGIN_TIMEOUT, login_seconds);
        let text = wide(text);
        let mut len = 0;
        // SAFETY: the text ends in 0, and nobody asks for the completed one.
        let r = unsafe { (dbc.api.driver_connect)(dbc.raw, null_mut(), text.as_ptr(), NTS as i16, null_mut(), 0, &mut len, 0) };
        dbc.check(r)?;
        let c = Connection { dbc: Connected(dbc), _env: env };
        // The driver of Oracle would begin a transaction of its own before the next statement, which
        // fails after `SET TRANSACTION READ ONLY`. That of Db2 would read what others have not committed.
        if !["Oracle", "DB2"].iter().any(|p| c.product().starts_with(p)) {
            let dbc = &c.dbc.0;
            // Not before: some drivers forget it, others refuse the connection.
            // SAFETY: as above.
            unsafe { (dbc.api.set_connect_attr)(dbc.raw, ACCESS_MODE, std::ptr::without_provenance_mut(1), 0) };
        }
        Ok(c)
    }

    /// Everything that follows is one transaction, which is never committed. Databases without
    /// transactions ignore it.
    pub fn begin(&self) {
        const AUTOCOMMIT: i32 = 102;
        let dbc = &self.dbc.0;
        // SAFETY: this attribute takes a number in place of the pointer.
        unsafe { (dbc.api.set_connect_attr)(dbc.raw, AUTOCOMMIT, null_mut(), 0) };
    }

    /// The name of the database product.
    pub fn product(&self) -> String {
        self.info(17)
    }

    /// What stands around names with special characters. A blank if there is nothing.
    pub fn quote(&self) -> String {
        self.info(29)
    }

    fn info(&self, what: u16) -> String {
        let dbc = &self.dbc.0;
        let (mut text, mut bytes) = ([0u16; 256], 0i16);
        // SAFETY: the buffer is as long as is said, in bytes.
        let r = unsafe { (dbc.api.get_info)(dbc.raw, what, text.as_mut_ptr().cast(), size_of_val(&text) as i16, &mut bytes) };
        if good(r) { narrow(&text[..(bytes.max(0) as usize / 2).min(text.len())]).trim_end_matches('\0').into() } else { String::new() }
    }

    fn statement(&self) -> Done<Statement<'_>> {
        Ok(Statement { stmt: Owned::new(self.dbc.0.api, STMT, Some(&self.dbc.0))?, _of: self })
    }

    /// Run a statement without a result.
    pub fn execute(&self, sql: &str) -> Done<()> {
        self.statement()?.run(sql)
    }

    /// Run a query, for at most so many seconds. A driver may ignore both limits.
    pub fn query(&self, sql: &str, seconds: usize, most_rows: usize) -> Done<Statement<'_>> {
        let s = self.statement()?;
        const QUERY_TIMEOUT: i32 = 0;
        const MAX_ROWS: i32 = 1;
        s.set(QUERY_TIMEOUT, seconds as *mut c_void);
        if most_rows > 0 {
            s.set(MAX_ROWS, most_rows as *mut c_void);
        }
        s.run(sql)?;
        Ok(s)
    }

    /// Tables and views: catalog, schema, name, kind.
    pub fn tables(&self) -> Done<Vec<Row>> {
        let s = self.statement()?;
        let kinds = wide("TABLE,VIEW");
        // SAFETY: a missing text is a null pointer, and the other one ends in 0.
        let r = unsafe { (s.stmt.api.tables)(s.stmt.raw, null(), 0, null(), 0, null(), 0, kinds.as_ptr(), NTS as i16) };
        s.stmt.check(r)?;
        s.all()
    }

    /// The columns of all tables whose names fit, `_` and `%` being wildcards. From the third on:
    /// table, column, type, name of the type, size, length, digits.
    pub fn columns(&self, catalog: Option<&str>, schema: Option<&str>, table: &str) -> Done<Vec<Row>> {
        let s = self.statement()?;
        let (c, h, t) = (catalog.map(wide), schema.map(wide), wide(table));
        let (c, h) = (pointer(&c), pointer(&h));
        // SAFETY: the texts live until the call returns.
        let r = unsafe { (s.stmt.api.columns)(s.stmt.raw, c.0, c.1, h.0, h.1, t.as_ptr(), NTS as i16, null(), 0) };
        s.stmt.check(r)?;
        s.all()
    }

    /// The columns of the primary key, by name in the fourth place.
    pub fn primary_key(&self, catalog: Option<&str>, schema: Option<&str>, table: &str) -> Done<Vec<Row>> {
        let s = self.statement()?;
        let (c, h, t) = (catalog.map(wide), schema.map(wide), wide(table));
        let (c, h) = (pointer(&c), pointer(&h));
        // SAFETY: the texts live until the call returns.
        let r = unsafe { (s.stmt.api.primary_keys)(s.stmt.raw, c.0, c.1, h.0, h.1, t.as_ptr(), NTS as i16) };
        s.stmt.check(r)?;
        s.all()
    }
}

fn pointer(text: &Option<Vec<u16>>) -> (*const u16, i16) {
    text.as_ref().map_or((null(), 0), |t| (t.as_ptr(), NTS as i16))
}

/// A query that runs.
pub struct Statement<'a> {
    stmt: Owned,
    _of: &'a Connection,
}

/// The form in which a value is fetched.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    Text,
    /// Made into text here, because the driver of MariaDB hands over the bytes as if they were one.
    Bytes,
    Bit,
    /// Of four bytes, but fetched as eight: the driver of MariaDB 3.1 loses some of them otherwise.
    Real,
    Double,
    Date,
    Timestamp,
}

impl Form {
    fn of(c: &Column) -> Form {
        match c.kind {
            kind::BIT => Form::Bit,
            kind::REAL => Form::Real,
            kind::FLOAT | kind::DOUBLE => Form::Double,
            kind::DATE => Form::Date,
            kind::TIMESTAMP => Form::Timestamp,
            kind::BINARY | kind::VARBINARY | kind::LONGVARBINARY | kind::BLOB => Form::Bytes,
            _ => Form::Text,
        }
    }

    fn number(self) -> i16 {
        match self {
            Form::Text => -8,
            Form::Bytes => -2,
            Form::Bit => -7,
            Form::Real | Form::Double => 8,
            Form::Date => 91,
            Form::Timestamp => 93,
        }
    }

    /// Whether values differ in length.
    fn varies(self) -> bool {
        matches!(self, Form::Text | Form::Bytes)
    }

    /// Bytes of the 0 that a driver puts behind a value.
    fn end(self) -> usize {
        if self == Form::Text { 2 } else { 0 }
    }

    /// Bytes for a value, which are 0 if values differ in length.
    fn bytes(self) -> usize {
        match self {
            Form::Text | Form::Bytes => 0,
            Form::Bit => 1,
            Form::Real | Form::Double => 8,
            Form::Date => 6,
            Form::Timestamp => 16,
        }
    }

    /// The value as text. A date with a month 0, which some databases know, stays recognizable.
    fn show(self, b: &[u8]) -> String {
        let short = |i: usize| u16::from_ne_bytes([b[i], b[i + 1]]);
        let date = || format!("{:04}-{:02}-{:02}", short(0) as i16, short(2), short(4));
        let four = |i: usize| [b[i], b[i + 1], b[i + 2], b[i + 3]];
        let double = || f64::from_ne_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
        match self {
            Form::Text => {
                let units: Vec<u16> = b.as_chunks().0.iter().map(|c| u16::from_ne_bytes(*c)).collect();
                narrow(&units)
            }
            Form::Bytes => b.iter().map(|b| format!("{b:02X}")).collect(),
            // Oracle writes the digit as a character.
            Form::Bit => if b[0] == 1 || b[0] == b'1' { "true" } else { "false" }.into(),
            Form::Real => (double() as f32).to_string(),
            Form::Double => double().to_string(),
            Form::Date => date(),
            Form::Timestamp => {
                let mut text = format!("{} {:02}:{:02}:{:02}", date(), short(6), short(8), short(10));
                // Billionths of a second; six digits are kept here.
                let micros = u32::from_ne_bytes(four(12)) / 1000;
                if micros > 0 {
                    text += format!(".{micros:06}").trim_end_matches('0');
                }
                text
            }
        }
    }
}

/// Longer texts are fetched one by one.
const LONG: usize = 4000;
/// Room for rows that are fetched together.
const BLOCK: usize = 4 << 20;

impl Statement<'_> {
    /// Set an attribute that a driver may refuse.
    fn set(&self, attribute: i32, value: *mut c_void) {
        // SAFETY: the callers pass what the attribute takes: a number, or a pointer that stays valid.
        unsafe { (self.stmt.api.set_stmt_attr)(self.stmt.raw, attribute, value, 0) };
    }

    fn run(&self, sql: &str) -> Done<()> {
        let sql = wide(sql);
        // SAFETY: the text ends in 0.
        let r = unsafe { (self.stmt.api.exec_direct)(self.stmt.raw, sql.as_ptr(), NTS as i32) };
        // No rows is no error.
        if r == NO_DATA { Ok(()) } else { self.stmt.check(r) }
    }

    pub fn describe(&self) -> Done<Vec<Column>> {
        let mut count = 0;
        // SAFETY: `count` takes the number.
        self.stmt.check(unsafe { (self.stmt.api.num_result_cols)(self.stmt.raw, &mut count) })?;
        let one = |i: u16| {
            let (mut name, mut len, mut kind, mut size, mut digits, mut nullable) = ([0u16; 1024], 0i16, 0i16, 0usize, 0i16, 0i16);
            // SAFETY: the buffer is as long as is said.
            let r = unsafe {
                (self.stmt.api.describe_col)(
                    self.stmt.raw, i, name.as_mut_ptr(), name.len() as i16, &mut len, &mut kind, &mut size, &mut digits, &mut nullable)
            };
            self.stmt.check(r)?;
            Ok(Column { name: narrow(&name[..(len.max(0) as usize).min(name.len() - 1)]), kind, size, digits })
        };
        (1..=count.max(0) as u16).map(one).collect()
    }

    fn all(self) -> Done<Vec<Row>> {
        let mut out = Vec::new();
        self.read(usize::MAX, &mut |r| out.push(r))?;
        Ok(out)
    }

    /// Hand over at most so many rows.
    pub fn read(self, most: usize, row: &mut dyn FnMut(Row)) -> Done<()> {
        let columns = self.describe()?;
        let forms: Vec<Form> = columns.iter().map(Form::of).collect();
        let long = |(c, f): (&Column, &Form)| f.varies() && (c.size == 0 || c.size > LONG);
        if columns.iter().zip(&forms).any(long) { self.one_by_one(&forms, most, row) } else { self.in_blocks(&columns, &forms, most, row) }
    }

    fn in_blocks(&self, columns: &[Column], forms: &[Form], most: usize, row: &mut dyn FnMut(Row)) -> Done<()> {
        // A character can take two units. Signs, points and zones need some more than the digits.
        let widths: Vec<usize> = columns.iter().zip(forms).map(|(c, f)| match f {
            Form::Text => 2 * (2 * c.size + 1).max(80),
            Form::Bytes => c.size.max(80),
            _ => f.bytes(),
        }).collect();
        let count = (BLOCK / widths.iter().sum::<usize>().max(1)).clamp(1, 1000);
        let mut fetched = Box::new(0usize);
        let mut status = vec![0u16; count];
        // Eights keep numbers where the processor wants them.
        let mut buffers: Vec<Vec<u64>> = widths.iter().map(|w| vec![0; (w * count).div_ceil(8)]).collect();
        let mut lengths: Vec<Vec<isize>> = widths.iter().map(|_| vec![0; count]).collect();
        const ROW_STATUS: i32 = 25;
        const ROWS_FETCHED: i32 = 26;
        const ARRAY_SIZE: i32 = 27;
        self.set(ARRAY_SIZE, count as *mut c_void);
        self.set(ROW_STATUS, status.as_mut_ptr().cast());
        self.set(ROWS_FETCHED, (&raw mut *fetched).cast());
        let buffer_starts: Vec<*mut u64> = buffers.iter_mut().map(|b| b.as_mut_ptr()).collect();
        let length_starts: Vec<*mut isize> = lengths.iter_mut().map(|l| l.as_mut_ptr()).collect();
        let result = (|| {
            for (i, f) in forms.iter().enumerate() {
                // SAFETY: each buffer has room for `count` values of this width, and lives until all are unbound below.
                let r = unsafe {
                    (self.stmt.api.bind_col)(self.stmt.raw, i as u16 + 1, f.number(), buffer_starts[i].cast(), widths[i] as isize, length_starts[i])
                };
                self.stmt.check(r)?;
            }
            let mut left = most;
            while left > 0 {
                // Not every driver writes the length of a value that always has the same. What was NULL before must not stay so.
                // SAFETY: each has room for `count` lengths.
                length_starts.iter().for_each(|l| unsafe { l.write_bytes(0, count) });
                // SAFETY: the box is alive. A driver that does not count fetches a single row.
                unsafe { (&raw mut *fetched).write_volatile(usize::MAX) };
                // SAFETY: everything bound is alive.
                let r = unsafe { (self.stmt.api.fetch)(self.stmt.raw) };
                if r == NO_DATA {
                    break;
                }
                self.stmt.check(r)?;
                // SAFETY: the driver wrote the number there and does not run now.
                let now = match unsafe { (&raw const *fetched).read_volatile() } {
                    usize::MAX => 1,
                    n => n.min(count),
                };
                for at in 0..now.min(left) {
                    // SAFETY: as above.
                    let state = unsafe { status.as_ptr().add(at).read_volatile() };
                    if state == 5 {
                        return Err(self.stmt.error());
                    }
                    let mut out = Vec::with_capacity(forms.len());
                    for (i, f) in forms.iter().enumerate() {
                        // SAFETY: `at` is below `count`, which is what the buffers were made for.
                        let (len, bytes) = unsafe {
                            let len = length_starts[i].add(at).read_volatile();
                            (len, std::slice::from_raw_parts(buffer_starts[i].cast::<u8>().add(at * widths[i]), widths[i]))
                        };
                        out.push(match len {
                            NULL_DATA => None,
                            _ if !f.varies() => Some(f.show(bytes)),
                            // The last unit is the 0 at the end.
                            0.. if len as usize + f.end() <= widths[i] => Some(f.show(&bytes[..len as usize])),
                            _ => return Err(Error {
                                state: "01004".into(),
                                text: format!("a value of the column \"{}\" is longer than the driver said ({})", columns[i].name, columns[i].size),
                            }),
                        });
                    }
                    row(out);
                }
                left = left.saturating_sub(now);
                if now == 0 {
                    break;
                }
            }
            Ok(())
        })();
        // Nothing may point to the buffers any more.
        self.set(ROW_STATUS, null_mut());
        self.set(ROWS_FETCHED, null_mut());
        // SAFETY: a null pointer unbinds a column.
        (0..forms.len()).for_each(|i| unsafe {
            (self.stmt.api.bind_col)(self.stmt.raw, i as u16 + 1, forms[i].number(), null_mut(), 0, null_mut());
        });
        result
    }

    fn one_by_one(&self, forms: &[Form], most: usize, row: &mut dyn FnMut(Row)) -> Done<()> {
        let mut buffer = vec![0u64; 4096];
        for _ in 0..most {
            // SAFETY: nothing is bound.
            let r = unsafe { (self.stmt.api.fetch)(self.stmt.raw) };
            if r == NO_DATA {
                break;
            }
            self.stmt.check(r)?;
            let values = forms.iter().enumerate().map(|(i, f)| self.value(i as u16 + 1, *f, &mut buffer));
            row(values.collect::<Done<Row>>()?);
        }
        Ok(())
    }

    fn value(&self, column: u16, form: Form, buffer: &mut [u64]) -> Done<Option<String>> {
        let size = buffer.len() * 8;
        let mut all: Vec<u8> = Vec::new();
        loop {
            let mut len = 0;
            // SAFETY: the buffer is as long as is said.
            let r = unsafe { (self.stmt.api.get_data)(self.stmt.raw, column, form.number(), buffer.as_mut_ptr().cast(), size as isize, &mut len) };
            if r == NO_DATA {
                break;
            }
            self.stmt.check(r)?;
            // SAFETY: the buffer is initialized, and any bytes are bytes.
            let bytes = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), size) };
            match len {
                NULL_DATA => return Ok(None),
                _ if !form.varies() => return Ok(Some(form.show(bytes))),
                0.. if len as usize + form.end() <= size => {
                    all.extend(&bytes[..len as usize]);
                    break;
                }
                // Full up to the 0 at the end, and there is more.
                _ => all.extend(&bytes[..size - form.end()]),
            }
        }
        Ok(Some(form.show(&all)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows always has the driver manager, so this also proves that all functions are found there.
    #[test]
    fn drivers_are_listed() {
        let found = drivers();
        assert!(found.is_ok() || !cfg!(windows), "{found:?}");
        if let Err(e) = found {
            assert_eq!(e.state, "", "{e:?}");
        }
    }

    #[test]
    fn values_are_shown_like_iso() {
        let bytes = |v: &[u16], more: u32| v.iter().flat_map(|v| v.to_ne_bytes()).chain(more.to_ne_bytes()).collect::<Vec<u8>>();
        assert_eq!(Form::Timestamp.show(&bytes(&[2027, 1, 31, 7, 5, 0], 120_000_000)), "2027-01-31 07:05:00.12");
        assert_eq!(Form::Timestamp.show(&bytes(&[2027, 1, 31, 7, 5, 9], 0)), "2027-01-31 07:05:09");
        assert_eq!(Form::Date.show(&bytes(&[2027, 1, 31], 0)), "2027-01-31");
        assert_eq!(Form::Double.show(&1e21f64.to_ne_bytes()), "1000000000000000000000");
        assert_eq!(Form::Real.show(&f64::from(0.1f32).to_ne_bytes()), "0.1");
        assert_eq!([1, 0, b'1', b'0'].map(|b| Form::Bit.show(&[b])), ["true", "false", "true", "false"]);
        assert_eq!(Form::Bytes.show(&[0, 255, 16]), "00FF10");
    }
}
