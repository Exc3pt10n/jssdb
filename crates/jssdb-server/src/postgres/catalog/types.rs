//! Values in system tables and their types, which are known by PostgreSQL's numbers for them.

use crate::postgres::types as numbers;
use crate::postgres::wire::{Problem, Res, fail};
use std::rc::Rc;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(Rc<str>),
    Array(Rc<Vec<V>>),
    /// A number that is sent as text under this name, as those of the types `regclass` and `regtype`.
    Named(i64, Rc<str>),
}

pub fn text(s: impl AsRef<str>) -> V {
    V::Text(s.as_ref().into())
}

pub const BOOL: u32 = 16;
pub const CHAR: u32 = 18;
pub const NAME: u32 = 19;
pub const INT8: u32 = 20;
pub const INT2: u32 = 21;
pub const INT2VECTOR: u32 = 22;
pub const INT4: u32 = 23;
pub const REGPROC: u32 = 24;
pub const TEXT: u32 = 25;
pub const OID: u32 = 26;
pub const XID: u32 = 28;
pub const OIDVECTOR: u32 = 30;
pub const JSON: u32 = 114;
pub const FLOAT4: u32 = 700;
pub const FLOAT8: u32 = 701;
/// Of texts in a statement whose type nothing has decided yet.
pub const UNKNOWN: u32 = 705;
pub const VARCHAR: u32 = 1043;
pub const NUMERIC: u32 = 1700;
pub const REGCLASS: u32 = 2205;
pub const REGTYPE: u32 = 2206;
pub const RECORD: u32 = 2249;
pub const REGNAMESPACE: u32 = 4089;
pub const REGROLE: u32 = 4096;

/// A row of `types.txt`.
pub struct Type {
    pub oid: u32,
    pub name: &'static str,
    pub len: i16,
    /// The type of the elements, 0 if it is no array.
    pub elem: u32,
    pub array: u32,
    pub columns: Vec<&'static str>,
}

/// The types that a system table or JSSDB uses, as in `pg_type` of PostgreSQL 16.
pub static TYPES: LazyLock<Vec<Type>> = LazyLock::new(|| {
    include_str!("types.txt").lines().map(|l| {
        let c: Vec<&str> = l.split('|').collect();
        let number = |i: usize| c[i].parse::<u32>().expect("a number");
        Type { oid: number(0), name: c[1], len: c[2].parse().expect("a length"), elem: number(8), array: number(9), columns: c }
    }).collect()
});

pub fn by_oid(oid: u32) -> Option<&'static Type> {
    TYPES.iter().find(|t| t.oid == oid)
}

pub fn by_name(name: &str) -> Option<&'static Type> {
    TYPES.iter().find(|t| t.name == name)
}

/// The type of the elements of an array. `name` has some that are no elements in this sense.
pub fn element(oid: u32) -> Option<u32> {
    by_oid(oid).filter(|t| t.elem != 0 && t.oid != NAME).map(|t| t.elem)
}

/// Names of the SQL standard, and those that PostgreSQL shows.
const LONG_NAMES: [(&str, &str); 10] = [
    ("bool", "boolean"), ("int2", "smallint"), ("int4", "integer"), ("int8", "bigint"), ("float4", "real"), ("float8", "double precision"),
    ("bpchar", "character"), ("varchar", "character varying"), ("timestamp", "timestamp without time zone"),
    ("timestamptz", "timestamp with time zone"),
];

/// The name in `pg_type` for a name without quotes.
pub fn short_name(name: &str) -> &str {
    match name {
        "char" => "bpchar",
        "float" | "double" => "float8",
        "int" => "int4",
        "decimal" => "numeric",
        _ => LONG_NAMES.iter().find(|(_, long)| *long == name).map_or(name, |(short, _)| short),
    }
}

/// As the function `format_type` shows a type. -1 as modifier stands for none.
pub fn show_type(oid: i64, modifier: i64) -> String {
    let Some(t) = u32::try_from(oid).ok().and_then(by_oid) else {
        return if oid == 0 { "-".into() } else { "???".into() };
    };
    if t.name.starts_with('_') {
        return show_type(t.elem.into(), modifier) + "[]";
    }
    let name = match t.name {
        "char" => "\"char\"",
        name => LONG_NAMES.iter().find(|(short, _)| *short == name).map_or(name, |(_, long)| long),
    };
    match t.oid {
        NUMERIC if modifier >= 4 => format!("numeric({},{})", (modifier - 4) >> 16, (modifier - 4) & 0x7FF),
        1042 | 1043 if modifier >= 4 => format!("{name}({})", modifier - 4),
        _ => name.into(),
    }
}

/// The number of a type for a name in any spelling.
pub fn parse_type(name: &str) -> Option<u32> {
    let name = name.trim().strip_prefix("pg_catalog.").unwrap_or(name.trim());
    if let Some(inner) = name.strip_suffix("[]") {
        return by_oid(parse_type(inner)?).map(|t| t.array).filter(|a| *a != 0);
    }
    if name == "\"char\"" {
        return Some(CHAR);
    }
    let name = name.split('(').next().unwrap_or_default().trim().to_lowercase();
    by_name(short_name(&name)).map(|t| t.oid)
}

/// How values of a type are held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Bool,
    Int,
    Float,
    Text,
    Array,
    Record,
}

pub fn kind(oid: u32) -> Kind {
    match oid {
        BOOL => Kind::Bool,
        INT2 | INT4 | INT8 | OID | XID => Kind::Int,
        FLOAT4 | FLOAT8 | NUMERIC => Kind::Float,
        RECORD => Kind::Record,
        o if is_reg(o) => Kind::Int,
        o if element(o).is_some() => Kind::Array,
        _ => Kind::Text,
    }
}

/// Numbers that are shown as names.
pub fn is_reg(oid: u32) -> bool {
    matches!(oid, REGPROC | REGCLASS | REGTYPE | REGNAMESPACE | REGROLE)
}

/// The value for a text of the type `oid`, which must not be one that is shown as a name.
pub fn parse(s: &str, oid: u32) -> Res<V> {
    let bad = || Problem::new("22P02", format!("'{s}' is no valid {}", show_type(oid.into(), -1)));
    Ok(match kind(oid) {
        Kind::Text => text(s),
        Kind::Bool => match s.trim().to_ascii_lowercase().as_str() {
            "t" | "true" | "1" | "y" | "yes" | "on" => V::Bool(true),
            "f" | "false" | "0" | "n" | "no" | "off" => V::Bool(false),
            _ => return Err(bad()),
        },
        Kind::Int => V::Int(s.trim().parse().map_err(|_| bad())?),
        Kind::Float => V::Float(s.trim().parse().map_err(|_| bad())?),
        Kind::Record => return Err(bad()),
        Kind::Array => {
            let elem = element(oid).expect("the kind is array");
            let items = if matches!(oid, INT2VECTOR | OIDVECTOR) {
                s.split_whitespace().map(|w| Some(w.to_string())).collect()
            } else {
                split_array(s).ok_or_else(bad)?
            };
            V::Array(Rc::new(items.into_iter().map(|i| i.map_or(Ok(V::Null), |i| parse(&i, elem))).collect::<Res<_>>()?))
        }
    })
}

/// The elements of `{a,"b c",NULL}`.
fn split_array(s: &str) -> Option<Vec<Option<String>>> {
    let inner = s.trim().strip_prefix('{')?.strip_suffix('}')?;
    let mut out = vec![];
    if inner.trim().is_empty() {
        return Some(out);
    }
    let (mut item, mut quoted, mut open) = (String::new(), false, false);
    let mut chars = inner.chars();
    let mut end = |item: &mut String, quoted: &mut bool| {
        let text = std::mem::take(item);
        let plain = !std::mem::take(quoted);
        let text = if plain { text.trim().to_string() } else { text };
        out.push(if plain && text.eq_ignore_ascii_case("null") { None } else { Some(text) });
    };
    while let Some(c) = chars.next() {
        match c {
            '"' => (open, quoted) = (!open, true),
            '\\' => item.push(chars.next()?),
            ',' if !open => end(&mut item, &mut quoted),
            '{' | '}' if !open => return None,
            // White space around quotes.
            c if !open && quoted && c.is_whitespace() => {}
            c => item.push(c),
        }
    }
    end(&mut item, &mut quoted);
    (!open).then_some(out)
}

/// The text that is sent for a value, or `None` for NULL.
pub fn show(v: &V, oid: u32) -> Option<String> {
    Some(match v {
        V::Null => return None,
        V::Bool(b) => if *b { "t" } else { "f" }.into(),
        V::Int(i) => i.to_string(),
        V::Float(f) => numbers::float(*f),
        V::Text(s) => s.to_string(),
        V::Named(_, s) => s.to_string(),
        V::Array(items) if oid == RECORD => {
            let items: Vec<String> = items.iter().map(|i| show(i, 0).unwrap_or_default()).collect();
            format!("({})", items.join(","))
        }
        V::Array(items) => {
            let elem = element(oid).unwrap_or(0);
            let show = |i: &V| show(i, elem);
            if matches!(oid, INT2VECTOR | OIDVECTOR) {
                return Some(items.iter().filter_map(show).collect::<Vec<_>>().join(" "));
            }
            let quote = |s: Option<String>| match s {
                None => "NULL".into(),
                Some(s) if s.is_empty() || s.eq_ignore_ascii_case("null") || s.contains(|c: char| c.is_whitespace() || "{},\"\\".contains(c)) => {
                    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
                }
                Some(s) => s,
            };
            format!("{{{}}}", items.iter().map(|i| quote(show(i))).collect::<Vec<_>>().join(","))
        }
    })
}

/// Append a value as it is sent; false for NULL.
pub fn write(out: &mut Vec<u8>, v: &V, oid: u32, binary: bool) -> Res<bool> {
    if !binary {
        let Some(s) = show(v, oid) else { return Ok(false) };
        if s.contains('\0') {
            return fail("22021", "a text with a zero byte, which the protocol cannot carry");
        }
        out.extend(s.as_bytes());
        return Ok(true);
    }
    match v {
        V::Null => return Ok(false),
        V::Bool(b) => out.push((*b).into()),
        V::Int(i) | V::Named(i, _) => match by_oid(oid).map_or(8, |t| t.len) {
            2 => out.extend((*i as i16).to_be_bytes()),
            4 => out.extend((*i as i32).to_be_bytes()),
            _ => out.extend(i.to_be_bytes()),
        },
        V::Float(f) if oid == FLOAT4 => out.extend((*f as f32).to_be_bytes()),
        V::Float(f) if oid == FLOAT8 => out.extend(f.to_be_bytes()),
        V::Float(f) => numbers::write_numeric(out, &format!("{f}")),
        V::Text(s) => out.extend(s.as_bytes()),
        V::Array(_) if oid == RECORD => return Err(Problem::unsupported("records in binary")),
        V::Array(items) => {
            let elem = element(oid).unwrap_or(TEXT);
            let mut put = |v: i32| out.extend(v.to_be_bytes());
            put(i32::from(!items.is_empty()));
            put(items.contains(&V::Null).into());
            put(elem as i32);
            if !items.is_empty() {
                put(items.len() as i32);
                put(if matches!(oid, INT2VECTOR | OIDVECTOR) { 0 } else { 1 });
            }
            for i in items.iter() {
                let at = out.len();
                out.extend((-1i32).to_be_bytes());
                if write(out, i, elem, true)? {
                    let n = (out.len() - at - 4) as i32;
                    out[at..at + 4].copy_from_slice(&n.to_be_bytes());
                }
            }
        }
    }
    Ok(true)
}

/// The value of a parameter in binary.
pub fn read_binary(b: &[u8], oid: u32) -> Res<V> {
    let bad = || Problem::new("22P03", format!("a parameter is no valid {}", show_type(oid.into(), -1)));
    Ok(match (kind(oid), b) {
        (Kind::Text, _) => text(std::str::from_utf8(b).map_err(|_| Problem::new("22021", "text that is not UTF-8"))?),
        (Kind::Bool, [v @ (0 | 1)]) => V::Bool(*v == 1),
        (Kind::Int, [a, b]) => V::Int(i16::from_be_bytes([*a, *b]).into()),
        (Kind::Int, [a, b, c, d]) if matches!(oid, INT4) => V::Int(i32::from_be_bytes([*a, *b, *c, *d]).into()),
        (Kind::Int, [a, b, c, d]) => V::Int(u32::from_be_bytes([*a, *b, *c, *d]).into()),
        (Kind::Int, _) => V::Int(i64::from_be_bytes(b.try_into().map_err(|_| bad())?)),
        (Kind::Float, [a, b, c, d]) if oid == FLOAT4 => V::Float(f32::from_be_bytes([*a, *b, *c, *d]).into()),
        (Kind::Float, _) if oid == FLOAT8 => V::Float(f64::from_be_bytes(b.try_into().map_err(|_| bad())?)),
        (Kind::Array, _) => {
            let elem = element(oid).expect("the kind is array");
            let mut words = b.chunks(4).map(|c| c.try_into().ok().map(i32::from_be_bytes));
            let mut word = || words.next().flatten().ok_or_else(bad);
            let (dimensions, _, _) = (word()?, word()?, word()?);
            if dimensions == 0 {
                return Ok(V::Array(Rc::default()));
            }
            if dimensions != 1 {
                return Err(Problem::unsupported("arrays with more than one dimension"));
            }
            let n = word()?;
            let mut rest = b.get(20..).ok_or_else(bad)?;
            let mut items = vec![];
            for _ in 0..n {
                let (len, after) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
                rest = after;
                items.push(match usize::try_from(i32::from_be_bytes(*len)) {
                    Err(_) => V::Null,
                    Ok(len) => {
                        let (item, after) = rest.split_at_checked(len).ok_or_else(bad)?;
                        rest = after;
                        read_binary(item, elem)?
                    }
                });
            }
            V::Array(Rc::new(items))
        }
        _ => return Err(bad()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrays_as_text_and_in_binary() {
        for (oid, s) in [(1009, "{}"), (1009, r#"{a,"b c",NULL,"null","","q\"\\,{}"}"#), (1005, "{1,-2,NULL}"), (OIDVECTOR, "23 25"), (INT2VECTOR, ""),
            (1000, "{t,f}"), (1003, "{pg_catalog,public}")] {
            let v = parse(s, oid).unwrap();
            assert_eq!(show(&v, oid).unwrap(), s);
            let mut b = vec![];
            assert!(write(&mut b, &v, oid, true).unwrap());
            assert_eq!(read_binary(&b, oid).unwrap(), v, "{s}");
            for n in 0..b.len() {
                let _ = read_binary(&b[..n], oid);
            }
        }
        for s in ["", "{", "{a", "a,b", "{\"a}", "{{1},{2}}", "{\\"] {
            assert!(parse(s, 1009).is_err(), "{s}");
        }
        assert!(parse("{a}", 1005).is_err() && parse("x", INT4).is_err() && parse("x", BOOL).is_err());
        // An array that claims to have more elements than it brings.
        assert!(read_binary(&[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 23, 0x7F, 0xFF, 0xFF, 0xFF, 0, 0, 0, 1], 1007).is_err());
    }

    #[test]
    fn names_of_types() {
        for (name, oid, shown) in [("int4", INT4, "integer"), ("INTEGER", INT4, "integer"), ("bigint[]", 1016, "bigint[]"), ("_text", 1009, "text[]"),
            ("character varying(5)", VARCHAR, "character varying"), ("\"char\"", CHAR, "\"char\""), ("char", 1042, "character"),
            ("timestamp without time zone", 1114, "timestamp without time zone"), ("pg_catalog.regclass", REGCLASS, "regclass")] {
            assert_eq!(parse_type(name), Some(oid), "{name}");
            assert_eq!(show_type(oid.into(), -1), shown);
        }
        assert_eq!(parse_type("hstore"), None);
        assert_eq!(show_type(1700, ((18 << 16) | 2) + 4), "numeric(18,2)");
        assert_eq!((show_type(0, -1), show_type(99, -1)), ("-".into(), "???".into()));
    }
}
