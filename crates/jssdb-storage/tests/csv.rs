//! The CSV loader against a simple one that builds a value per field.
use jssdb_storage::{Column, Table, load_csv, read_csv_with};
use jssdb_types::{DataType, Field, Meaning, Schema, Value, time};
use std::io::{self, Read};

type Loaded = Result<Table, String>;

/// Fields first become strings, then values, then columns.
fn simple(text: &str) -> Loaded {
    let bad = |line: usize, m: String| format!("storage error: csv record {line}: {m}");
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
                if !f.nullable {
                    return Err(bad(line, format!("NULL in non-nullable column '{}'", f.name)));
                }
                Some(Value::Null)
            } else {
                match f.ty {
                    _ if matches!(f.meaning, Meaning::Decimal(_)) => f.meaning.parse_int(&s).map(Value::Int64),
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
    let columns = fields.iter().zip(cols).map(|(f, c)| Column::from_values(f.ty, c).unwrap()).collect();
    Table::new(Schema::new(fields), columns).map_err(|e| e.to_string())
}

struct Records<'a> {
    rest: &'a str,
}

impl Iterator for Records<'_> {
    type Item = Result<Vec<(String, bool)>, String>;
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
                let cr = !out.last().unwrap().1 && r.starts_with('\r');
                let m = if cr { "carriage return without line feed" } else { "text after closing quote" };
                return Some(Err(m.into()));
            }
            return Some(Ok(out));
        }
    }
}

/// Everything about a table but its identity numbers.
fn contents(t: &Loaded) -> Result<String, &String> {
    let column = |c: &Column| format!("{:?} {:?} {:?} {:?}", c.data(), c.validity(), c.stats(), c.zones());
    t.as_ref().map(|t| format!("{:?} {} {:?}", t.schema(), t.rows(), t.columns().iter().map(column).collect::<Vec<_>>()))
}

fn load(bytes: &[u8], chunk: usize, threads: usize) -> Loaded {
    read_csv_with(bytes, chunk, threads).map_err(|e| e.to_string())
}

fn random(seed: u64) -> impl FnMut() -> usize {
    let mut s = seed;
    move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 8) as usize
    }
}

/// Mostly valid files with every type, NULLs, quoting and line breaks in text.
fn file(next: &mut impl FnMut() -> usize) -> String {
    let types = ["bool?", "i64", "f64?", "utf8?", "utf8", "i64?", "date?", "timestamp", "decimal(9,2)?"];
    let columns: Vec<&str> = (0..1 + next() % 4).map(|_| types[next() % types.len()]).collect();
    let header: Vec<String> = columns.iter().enumerate().map(|(i, t)| match t.contains(',') {
        true => format!("\"c{i}:{t}\""),
        false => format!("c{i}:{t}"),
    }).collect();
    let mut out = header.join(",");
    for _ in 0..next() % 90 {
        out += ["\n", "\r\n"][next() % 2];
        for (i, t) in columns.iter().enumerate() {
            out += if i > 0 { "," } else { "" };
            if t.ends_with('?') && next() % 4 == 0 {
                continue;
            }
            out += &match t.trim_end_matches('?') {
                "bool" => ["true", "false", "\"true\""][next() % 3].to_string(),
                "i64" => ["0", "-7", "+3", "9223372036854775807", "\"12\""][next() % 5].to_string(),
                "f64" => ["0.5", "-0", "NaN", "-inf", "1e300", "\"2.5\""][next() % 6].to_string(),
                "decimal(9,2)" => ["1.25", "-0.5", "\"7\"", "+3.100", "92233720368547758.07"][next() % 5].to_string(),
                "date" => ["2013-07-14", "0001-01-01", "\"2000-02-29\""][next() % 3].to_string(),
                "timestamp" => ["2013-07-14 20:38:47", "1969-12-31T23:59", "\"2000-02-29\"", "1970-01-01 00:00:00.5"]
                    [next() % 4].to_string(),
                _ => ["\"\"", "é", "\"a,b\"", "\"x\ny\"", "\"\"\"\"", "\"say \"\"日本\"\"\"", "p\"q\"", "long text"]
                    [next() % 8].to_string(),
            };
        }
    }
    out + ["", "\n", "\r\n"][next() % 3]
}

/// Deterministic mutation fuzzing. Whatever the chunks and threads, the result or
/// the error with its record number must be that of the simple loader.
#[test]
fn mutated_files_load_like_with_the_simple_loader() {
    let mut next = random(0x1234_5678_9abc_def1);
    let (mut good, mut bad, mut invalid) = (0, 0, 0);
    for round in 0..30_000 {
        let mut b = file(&mut next).into_bytes();
        for _ in 0..next() % 4 {
            let (i, j) = (next() % b.len(), next() % b.len());
            match next() % 6 {
                0 => b[i] = next() as u8,
                1 => b[i] ^= 1 << (next() % 8),
                2 if b.len() > 1 => drop(b.remove(i)),
                3 => b.insert(i, b[j]),
                4 => b.insert(i, b"\",\n\r:?"[next() % 6]),
                _ => b.truncate(i.max(1)),
            }
        }
        let threads = if round % 10 == 0 { 3 } else { 1 };
        let got = load(&b, 1 + next() % 200, threads);
        match std::str::from_utf8(&b) {
            Ok(text) => {
                let want = simple(text);
                assert_eq!(contents(&got), contents(&want), "{text:?}");
                *if want.is_ok() { &mut good } else { &mut bad } += 1;
            }
            Err(_) => {
                assert_eq!(contents(&got), contents(&load(&b, 1 << 20, 1)), "{b:?}");
                assert!(got.is_err());
                invalid += 1;
            }
        }
    }
    println!("{good} loaded, {bad} rejected, {invalid} not UTF-8");
    assert!(good > 5000 && bad > 5000 && invalid > 1000, "{good} {bad} {invalid}");
}

#[test]
fn large_files_on_many_threads() {
    let mut next = random(7);
    let mut text = String::from("a:i64,b:bool?,c:f64?,d:utf8?,e:utf8\n");
    for i in 0..150_000 {
        let flag = ["true", "false", ""][next() % 3];
        let words = ["", "\"\"", "one", "\"two\n\"\"lines\"\"\""][next() % 4];
        text += &format!("{},{flag},{}.5,{words},{}\n", next() as i64, next() % 1000, i % 9);
    }
    let want = simple(&text);
    assert!(want.is_ok());
    for (chunk, threads) in [(1 << 20, 1), (1 << 16, 4), (100_003, 7)] {
        assert!(contents(&load(text.as_bytes(), chunk, threads)) == contents(&want), "{chunk} {threads}");
    }
    // The first bad record counts, although others are found at the same time.
    let bad = text.replacen("\n", "\nx,,,,x\n", 1) + "y\n";
    let e = load(bad.as_bytes(), 1 << 16, 4).unwrap_err();
    assert_eq!(e, "storage error: csv record 2: 'x' is not i64");
    let e = load((text + "y\n").as_bytes(), 1 << 16, 4).unwrap_err();
    assert_eq!(e, "storage error: csv record 150002: 1 fields, expected 5");
}

#[test]
fn errors_name_the_record() {
    let error = |b: &[u8]| {
        let e = load(b, 1 << 20, 1).unwrap_err();
        for chunk in 1..b.len() {
            assert_eq!(load(b, chunk, 2).unwrap_err(), e);
        }
        e.strip_prefix("storage error: csv record ").unwrap().to_string()
    };
    assert_eq!(error(b""), "1: missing header");
    assert_eq!(error(b"a\n1\n"), "1: 'a' lacks a type");
    assert_eq!(error(b"a:day\n"), "1: unknown type 'day'");
    assert_eq!(error(b"a:date\n2013-02-29\n"), "2: '2013-02-29' is not date");
    assert_eq!(error(b"a:timestamp\n2013-02-28 24:00\n"), "2: '2013-02-28 24:00' is not timestamp");
    assert_eq!(error(b"\"a:decimal(19,2)\"\n"), "1: unknown type 'decimal(19,2)'");
    assert_eq!(error(b"\"a:decimal(9,2)\"\n1.255\n"), "2: '1.255' is not decimal(18,2)");
    assert_eq!(error(b"a:utf8\xff\n1\n"), "1: not valid UTF-8");
    assert_eq!(error(b"a:utf8\nx\n\xff\n"), "3: not valid UTF-8");
    assert_eq!(error(b"a:utf8\nx\n\"\n\xff\"\n"), "3: not valid UTF-8");
    assert_eq!(error(b"a:i64\nx\n\xff\n"), "2: 'x' is not i64");
    assert_eq!(error(b"a:i64,b:i64\n1,2\n3\n"), "3: 1 fields, expected 2");
    assert_eq!(error(b"a:i64\n1\n\n2\n"), "3: NULL in non-nullable column 'a'");
    assert_eq!(error(b"a:utf8\n\"x\ny\n"), "2: unterminated quote");
    assert_eq!(error(b"a:utf8\n\"x\"y\n"), "2: text after closing quote");
    assert_eq!(error(b"a:utf8\nx\ry\n"), "2: carriage return without line feed");
    assert!(load_csv("a:i64,a:i64\n").unwrap_err().to_string().contains("duplicate"));
}

/// Hands out a few bytes at a time, then fails.
struct Failing(usize);

impl Read for Failing {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0 = self.0.checked_sub(1).ok_or_else(|| io::Error::other("gone"))?;
        let text = b"a:i64\n1\n";
        buf[..text.len()].copy_from_slice(text);
        Ok(text.len())
    }
}

#[test]
fn a_failed_read_is_not_the_end_of_the_file() {
    for reads in [0, 1, 5] {
        let e = read_csv_with(Failing(reads), 1 << 10, 2).unwrap_err().to_string();
        assert_eq!(e, "storage error: cannot read csv: gone");
    }
}
