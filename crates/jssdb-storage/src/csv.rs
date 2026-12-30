use crate::{Column, Table};
use jssdb_types::{DataType, Error, Field, Meaning, Result, Schema, Value, time};

/// Load CSV whose header is `name:type` or `name:type?` (nullable). An empty
/// unquoted field is NULL; `""` is the empty string.
pub fn load_csv(text: &str) -> Result<Table> {
    let bad = |line: usize, m: String| Error::Storage(format!("csv record {line}: {m}"));
    let mut records = Records { rest: text };
    let header = records.next().ok_or_else(|| bad(1, "missing header".into()))?.map_err(|m| bad(1, m))?;
    let mut fields = Vec::new();
    for (h, _) in &header {
        let (name, ty) = h.rsplit_once(':').ok_or_else(|| bad(1, format!("'{h}' lacks a type")))?;
        let (ty, nullable) = ty.strip_suffix('?').map_or((ty, false), |t| (t, true));
        let (ty, meaning) = Meaning::parse_type(ty).ok_or_else(|| bad(1, format!("unknown type '{ty}'")))?;
        fields.push(Field::new(name, ty, nullable).meaning(meaning));
    }
    let mut cols: Vec<Vec<Value>> = vec![Vec::new(); fields.len()];
    for (i, rec) in records.enumerate() {
        let line = i + 2;
        let rec = rec.map_err(|m| bad(line, m))?;
        if rec.len() != fields.len() {
            return Err(bad(line, format!("{} fields, expected {}", rec.len(), fields.len())));
        }
        for ((f, col), (s, quoted)) in fields.iter().zip(&mut cols).zip(rec) {
            let parsed = if s.is_empty() && !quoted {
                Some(Value::Null)
            } else {
                match f.ty {
                    _ if f.meaning == Meaning::Date => time::parse_date(&s).map(Value::Int64),
                    _ if f.meaning == Meaning::Timestamp => time::parse_timestamp(&s).map(Value::Int64),
                    DataType::Bool => s.parse().ok().map(Value::Bool),
                    DataType::Int64 => s.parse().ok().map(Value::Int64),
                    DataType::Float64 => s.parse().ok().map(Value::Float64),
                    DataType::Utf8 => Some(Value::Utf8(s.clone())),
                }
            };
            col.push(parsed.ok_or_else(|| bad(line, format!("'{s}' is not {}", f.type_name())))?);
        }
    }
    let columns = fields.iter().zip(cols).map(|(f, c)| Column::from_values(f.ty, c)).collect::<Result<_>>()?;
    Table::new(Schema::new(fields), columns)
}

struct Records<'a> {
    rest: &'a str,
}

impl Iterator for Records<'_> {
    type Item = std::result::Result<Vec<(String, bool)>, String>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        loop {
            let (field, quoted) = if let Some(body) = self.rest.strip_prefix('"') {
                let (mut s, mut from) = (String::new(), 0);
                loop {
                    let Some(q) = body[from..].find('"') else {
                        self.rest = "";
                        return Some(Err("unterminated quote".into()));
                    };
                    s.push_str(&body[from..from + q]);
                    from += q + 1;
                    if body[from..].starts_with('"') {
                        s.push('"');
                        from += 1;
                    } else {
                        break;
                    }
                }
                self.rest = &body[from..];
                (s, true)
            } else {
                let end = self.rest.find([',', '\n', '\r']).unwrap_or(self.rest.len());
                let (f, rest) = self.rest.split_at(end);
                self.rest = rest;
                (f.to_string(), false)
            };
            out.push((field, quoted));
            if let Some(r) = self.rest.strip_prefix(',') {
                self.rest = r;
                continue;
            }
            let r = self.rest;
            self.rest = r.strip_prefix("\r\n").or(r.strip_prefix('\n')).unwrap_or(r);
            if self.rest.len() == r.len() && !r.is_empty() {
                self.rest = "";
                return Some(Err("text after closing quote".into()));
            }
            return Some(Ok(out));
        }
    }
}
