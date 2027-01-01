//! Parameters such as `$1`. A statement is compiled twice: first without values, to find out the
//! types of the parameters and of the result, and then with values, which are treated like literals.
//! So `LIKE $1`, `LIMIT $1` and `DATE` arithmetic work wherever they do with a literal.

use crate::parser::{Ast, Kind};
use crate::types::Type;
use jssdb_types::{DataType, Meaning, Value};
use std::cell::RefCell;
use std::rc::Rc;

/// The type of a parameter. Decimals can have any number of places, so a value brings its own.
pub type ParamType = (DataType, Meaning);

/// The types found so far. The first use of a parameter decides.
#[derive(Clone, Debug, Default)]
pub struct Inferred(Rc<RefCell<Vec<Option<Type>>>>);

impl Inferred {
    pub fn new(declared: &[Option<ParamType>]) -> Inferred {
        Inferred(Rc::new(RefCell::new(declared.iter().map(|d| d.map(|(t, m)| Type::of(t, m))).collect())))
    }
    pub fn get(&self, n: usize) -> Option<Type> {
        self.0.borrow().get(n).copied().flatten()
    }
    pub fn set(&self, n: usize, ty: Type) {
        self.mention(n);
        self.0.borrow_mut()[n].get_or_insert(ty);
    }
    fn mention(&self, n: usize) {
        let mut types = self.0.borrow_mut();
        if types.len() <= n {
            types.resize(n + 1, None);
        }
    }
    /// One that nothing decides about is a text, as in PostgreSQL.
    pub fn types(&self) -> Vec<ParamType> {
        self.0.borrow().iter().map(|t| t.unwrap_or(Type::Utf8)).map(|t| (t.data(), t.meaning())).collect()
    }
}

pub enum Params<'a> {
    Infer(Inferred),
    Known(&'a [(ParamType, Value)]),
}

impl Params<'_> {
    pub fn ast(&self, n: usize, pos: usize) -> Result<Ast, String> {
        let known = match self {
            Params::Infer(i) => {
                i.mention(n);
                return Ok(Ast::leaf(pos, Kind::Param(n, i.clone())));
            }
            Params::Known(k) => k,
        };
        let ((ty, meaning), v) = known.get(n).ok_or_else(|| missing(n))?;
        let v = match (v, meaning) {
            // The compiler reads these from texts.
            (Value::Int64(v), Meaning::Date) => Value::Utf8(jssdb_types::time::format_date(*v)),
            (Value::Int64(v), Meaning::Timestamp) => Value::Utf8(jssdb_types::time::format_timestamp(*v)),
            (Value::Int64(v), Meaning::Instant) => Value::Utf8(jssdb_types::time::format_instant(*v)),
            (Value::Int64(v), Meaning::Decimal(s)) => Value::Utf8(jssdb_types::decimal::format(*v, *s)),
            (Value::Utf8(v), Meaning::Long(s)) => Value::Utf8(jssdb_types::long::show(v, *s)),
            (v, _) => v.clone(),
        };
        // The cast also keeps `ORDER BY $1` from being taken for the position of a column.
        Ok(Ast::leaf(pos, Kind::Literal(v)).cast(Type::of(*ty, *meaning)))
    }

    /// The value where the syntax needs a constant of this type. Without values, some constant.
    pub fn constant(&self, n: usize, ty: Type) -> Result<Value, String> {
        match self {
            Params::Infer(i) => {
                i.set(n, ty);
                Ok(if ty == Type::Utf8 { Value::Utf8(String::new()) } else { Value::Int64(0) })
            }
            Params::Known(k) => k.get(n).map(|(_, v)| v.clone()).ok_or_else(|| missing(n)),
        }
    }
}

fn missing(n: usize) -> String {
    format!("there is no value for the parameter ${}", n + 1)
}
