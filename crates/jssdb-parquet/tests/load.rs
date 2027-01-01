//! Files made with the writer of the `parquet` crate, intact and damaged.

use jssdb_parquet::{Options, ReadAs, is_parquet, read_parquet, read_parquet_with};
use jssdb_storage::Table;
use jssdb_types::Value;
use parquet::basic::{Compression, Encoding};
use parquet::data_type::{
    BoolType, ByteArrayType, DataType, DoubleType, FixedLenByteArrayType, FloatType, Int32Type, Int64Type, Int96,
    Int96Type,
};
use parquet::file::properties::{WriterProperties, WriterPropertiesBuilder, WriterVersion};
use parquet::file::writer::{SerializedColumnWriter, SerializedFileWriter};
use parquet::schema::parser::parse_message_type;
use std::io::Cursor;
use std::ops::Range;
use std::sync::Arc;

/// Values as they are stored, `None` for NULL.
#[derive(Clone)]
enum Cells {
    Bool(Vec<Option<bool>>),
    I32(Vec<Option<i32>>),
    I64(Vec<Option<i64>>),
    I96(Vec<Option<[u32; 3]>>),
    F32(Vec<Option<f32>>),
    F64(Vec<Option<f64>>),
    Bytes(Vec<Option<Vec<u8>>>),
    Fixed(Vec<Option<Vec<u8>>>),
}

fn put<T: DataType, V: Clone>(w: &mut SerializedColumnWriter, v: &[Option<V>], optional: bool, f: impl Fn(V) -> T::T) {
    let levels: Vec<i16> = v.iter().map(|v| i16::from(v.is_some())).collect();
    let values: Vec<T::T> = v.iter().flatten().cloned().map(f).collect();
    w.typed::<T>().write_batch(&values, optional.then_some(&levels[..]), None).unwrap();
}

impl Cells {
    fn write(&self, w: &mut SerializedColumnWriter, r: Range<usize>, optional: bool) {
        match self {
            Cells::Bool(v) => put::<BoolType, _>(w, &v[r], optional, |v| v),
            Cells::I32(v) => put::<Int32Type, _>(w, &v[r], optional, |v| v),
            Cells::I64(v) => put::<Int64Type, _>(w, &v[r], optional, |v| v),
            Cells::I96(v) => put::<Int96Type, _>(w, &v[r], optional, |v| Int96::from(v.to_vec())),
            Cells::F32(v) => put::<FloatType, _>(w, &v[r], optional, |v| v),
            Cells::F64(v) => put::<DoubleType, _>(w, &v[r], optional, |v| v),
            Cells::Bytes(v) => put::<ByteArrayType, _>(w, &v[r], optional, |v| v.into()),
            Cells::Fixed(v) => {
                put::<FixedLenByteArrayType, _>(w, &v[r], optional, |v| parquet::data_type::ByteArray::from(v).into())
            }
        }
    }
}

/// A file with the given columns, such as `optional int32 a (DATE)`, and rows per group.
fn file(columns: &[(&str, Cells)], groups: &[usize], props: WriterPropertiesBuilder) -> Vec<u8> {
    let declared: String = columns.iter().map(|(d, _)| format!("{d};\n")).collect();
    let schema = parse_message_type(&format!("message m {{ {declared} }}")).unwrap();
    let mut out = Vec::new();
    let mut w = SerializedFileWriter::new(&mut out, Arc::new(schema), Arc::new(props.build())).unwrap();
    let mut from = 0;
    for n in groups {
        let mut g = w.next_row_group().unwrap();
        for (d, cells) in columns {
            let mut c = g.next_column().unwrap().unwrap();
            cells.write(&mut c, from..from + n, d.starts_with("optional"));
            c.close().unwrap();
        }
        g.close().unwrap();
        from += n;
    }
    w.close().unwrap();
    out
}

fn one(declared: &str, cells: Cells, rows: usize) -> Vec<u8> {
    file(&[(declared, cells)], &[rows], WriterProperties::builder())
}

fn load(file: &[u8], options: &Options) -> Result<Table, String> {
    read_parquet(Cursor::new(file), options).map_err(|e| e.to_string())
}

fn read_as(column: &str, ty: &str) -> Options {
    Options { read_as: vec![(column.into(), ReadAs::parse(ty).unwrap())], ..Options::default() }
}

/// The type of the only column, and its values as shown.
fn shown(file: &[u8], options: &Options) -> Result<(String, Vec<String>), String> {
    let t = load(file, options)?;
    let f = &t.schema().fields[0];
    Ok((f.type_name().into(), (0..t.rows()).map(|r| f.show(&t.columns()[0].get(r))).collect()))
}

fn next(seed: &mut u64) -> usize {
    *seed = seed.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
    (*seed >> 33) as usize
}

fn cells<T>(s: &mut u64, rows: usize, nulls: usize, f: impl Fn(&mut u64) -> T) -> Vec<Option<T>> {
    (0..rows).map(|_| if nulls > 0 && next(s) % 100 < nulls { None } else { Some(f(s)) }).collect()
}

/// Columns with random values, and what they must become.
fn random(s: &mut u64, rows: usize) -> (Vec<(&'static str, Cells)>, Vec<Vec<Value>>) {
    fn want<T: Clone>(v: &[Option<T>], f: impl Fn(T) -> Value) -> Vec<Value> {
        v.iter().map(|v| v.clone().map_or(Value::Null, &f)).collect()
    }
    let nulls = [0, 1, 30, 100][next(s) % 4];
    let few = 1 + next(s) % 300;
    let b = cells(s, rows, nulls, |s| next(s) % 2 == 0);
    let i = cells(s, rows, nulls, |s| (next(s) % few) as i32 - 100);
    let l = cells(s, rows, 0, |s| (next(s) as i64) << (next(s) % 34));
    let f = cells(s, rows, nulls, |s| [f64::NAN, -0.0, 0.1, f64::NEG_INFINITY, next(s) as f64][next(s) % 5]);
    let g = cells(s, rows, 0, |s| next(s) as f32 / 3.0);
    let t = cells(s, rows, nulls, |s| ["", "é", "日本", "x"][next(s) % 4].repeat(next(s) % few % 20));
    let d = cells(s, rows, nulls, |s| (next(s) as i64 - (1 << 30)) * 1_000_003);
    let columns = vec![
        ("optional boolean b", Cells::Bool(b.clone())),
        ("optional int32 i", Cells::I32(i.clone())),
        ("required int64 l", Cells::I64(l.clone())),
        ("optional double f", Cells::F64(f.clone())),
        ("required float g", Cells::F32(g.clone())),
        ("optional binary t (UTF8)", Cells::Bytes(t.iter().map(|t| t.clone().map(String::into_bytes)).collect())),
        (
            "optional fixed_len_byte_array(9) d (DECIMAL(18,2))",
            Cells::Fixed(d.iter().map(|d| d.map(|d| i128::from(d).to_be_bytes()[7..].to_vec())).collect()),
        ),
    ];
    let want = vec![
        want(&b, Value::Bool),
        want(&i, |v| Value::Int64(v.into())),
        want(&l, Value::Int64),
        want(&f, Value::Float64),
        want(&g, |v| Value::Float64(v.into())),
        want(&t, Value::Utf8),
        want(&d, Value::Int64),
    ];
    (columns, want)
}

fn properties(s: &mut u64) -> WriterPropertiesBuilder {
    let codecs = [
        Compression::UNCOMPRESSED,
        Compression::SNAPPY,
        Compression::GZIP(Default::default()),
        Compression::ZSTD(Default::default()),
        Compression::LZ4,
        Compression::LZ4_RAW,
    ];
    let version = [WriterVersion::PARQUET_1_0, WriterVersion::PARQUET_2_0][next(s) % 2];
    WriterProperties::builder()
        .set_compression(codecs[next(s) % codecs.len()])
        .set_writer_version(version)
        .set_dictionary_enabled(next(s) % 2 == 0)
        .set_dictionary_page_size_limit([64, 1 << 20][next(s) % 2])
        .set_write_batch_size(64)
        .set_data_page_row_count_limit([100, 20_000][next(s) % 2])
}

#[test]
fn random_files_load_as_written() {
    for seed in 0..150u64 {
        let s = &mut (seed * 7919 + 1);
        let groups: Vec<usize> = (0..next(s) % 4).map(|_| [0, 1, 64, 700, 9000][next(s) % 5]).collect();
        let rows = groups.iter().sum();
        let (columns, want) = random(s, rows);
        let bytes = file(&columns, &groups, properties(s));
        assert!(is_parquet(Cursor::new(&bytes)).unwrap());
        for threads in [1, 3] {
            let t = read_parquet_with(Cursor::new(&bytes), &Options::default(), threads).unwrap();
            assert_eq!((t.rows(), t.columns().len()), (rows, want.len()), "seed {seed}");
            for (c, (want, (declared, _))) in t.columns().iter().zip(want.iter().zip(&columns)) {
                for (r, w) in want.iter().enumerate() {
                    match (c.get(r), w) {
                        (Value::Float64(a), Value::Float64(b)) => assert_eq!(a.to_bits(), b.to_bits()),
                        (a, b) => assert_eq!(&a, b, "seed {seed}, {declared}, row {r}"),
                    }
                }
            }
            let nullable: Vec<bool> = t.schema().fields.iter().map(|f| f.nullable).collect();
            assert_eq!(nullable, [true, true, false, true, false, true, true]);
        }
    }
}

#[test]
fn other_encodings_of_newer_writers() {
    let ints: Vec<_> = (0..5000i64).map(|i| (i % 7 > 0).then_some(i * i * 31 - 1000)).collect();
    let texts: Vec<_> = (0..5000).map(|i| Some(format!("https://example.org/{}", i / 3).into_bytes())).collect();
    let floats: Vec<_> = (0..5000).map(|i| Some(f64::from(i) / 7.0)).collect();
    let props = |e| WriterProperties::builder().set_dictionary_enabled(false).set_encoding(e);
    let check = |name: &str, c: Cells, e, want: &dyn Fn(usize) -> Value| {
        let t = load(&file(&[(name, c)], &[5000], props(e)), &Options::default()).unwrap();
        (0..5000).for_each(|r| assert_eq!(t.columns()[0].get(r), want(r), "{e} {r}"));
    };
    check("optional int64 a", Cells::I64(ints.clone()), Encoding::DELTA_BINARY_PACKED, &|r| {
        ints[r].map_or(Value::Null, Value::Int64)
    });
    let text = |r: usize| Value::Utf8(String::from_utf8(texts[r].clone().unwrap()).unwrap());
    for e in [Encoding::DELTA_LENGTH_BYTE_ARRAY, Encoding::DELTA_BYTE_ARRAY] {
        check("required binary a (UTF8)", Cells::Bytes(texts.clone()), e, &text);
    }
    check("required double a", Cells::F64(floats.clone()), Encoding::BYTE_STREAM_SPLIT, &|r| {
        Value::Float64(floats[r].unwrap())
    });
}

#[test]
fn types_and_their_limits() {
    let plain = Options::default();
    let i32s = |v: &[i32]| Cells::I32(v.iter().copied().map(Some).collect());
    let i64s = |v: &[i64]| Cells::I64(v.iter().copied().map(Some).collect());
    let ok = |declared: &str, c: Cells, options: &Options, ty: &str, want: &[&str]| {
        let (got_ty, got) = shown(&one(declared, c, want.len()), options).unwrap_or_else(|e| panic!("{declared}: {e}"));
        assert_eq!((got_ty.as_str(), got), (ty, want.iter().map(ToString::to_string).collect()), "{declared}");
    };
    ok("required int32 a (INTEGER(32,false))", i32s(&[-1, 7]), &plain, "i64", &["4294967295", "7"]);
    ok("required int32 a (UINT_8)", i32s(&[255]), &plain, "i64", &["255"]);
    ok("required int64 a (INTEGER(64,false))", i64s(&[i64::MAX]), &plain, "i64", &["9223372036854775807"]);
    ok("required int32 a (DATE)", i32s(&[-719_162, 0, 2_932_896]), &plain, "date", &["0001-01-01", "1970-01-01", "9999-12-31"]);
    let t = "1970-01-01 00:00:01.5";
    ok("required int64 a (TIMESTAMP(MILLIS,false))", i64s(&[1500]), &plain, "timestamp", &[t]);
    ok("required int64 a (TIMESTAMP(MICROS,false))", i64s(&[1_500_000]), &plain, "timestamp", &[t]);
    ok("required int64 a (TIMESTAMP(NANOS,false))", i64s(&[1_500_000_000, -1000]), &plain, "timestamp", &[t, "1969-12-31 23:59:59.999999"]);
    ok("required int32 a (DECIMAL(9,2))", i32s(&[-5]), &plain, "decimal(18,2)", &["-0.05"]);
    ok("required int64 a (DECIMAL(18,0))", i64s(&[12]), &plain, "decimal(18,0)", &["12"]);
    let numbers = [&[0xff][..], &[0, 0, 0, 0, 0, 0, 0, 0, 0, 200], &[0x80, 0, 0, 0, 0, 0, 0, 0]];
    let numbers = Cells::Bytes(numbers.iter().map(|b| Some(b.to_vec())).collect());
    ok("required binary a (DECIMAL(18,1))", numbers, &plain, "decimal(18,1)", &["-0.1", "20.0", "-922337203685477580.8"]);
    let text = |s: &[u8]| Cells::Bytes(vec![Some(s.to_vec())]);
    ok("required binary a (ENUM)", text(b"red"), &plain, "utf8", &["red"]);

    // Only on request.
    ok("required binary a (JSON)", text(b"{}"), &read_as("a", "utf8"), "utf8", &["{}"]);
    ok("required binary a", text(b"x"), &read_as("a", "utf8"), "utf8", &["x"]);
    ok("required binary a", text(b"x"), &Options { binary_as_utf8: true, ..Options::default() }, "utf8", &["x"]);
    for declared in ["TIMESTAMP(MILLIS,true)", "TIMESTAMP_MILLIS"] {
        ok(&format!("required int64 a ({declared})"), i64s(&[1500]), &read_as("a", "timestamp"), "timestamp", &[t]);
    }
    let noon = 43_200_000_000_000u64;
    let old = Cells::I96(vec![Some([noon as u32, (noon >> 32) as u32, 2_440_589])]);
    ok("required int96 a", old.clone(), &read_as("a", "timestamp"), "timestamp", &["1970-01-02 12:00:00"]);
    ok("required int32 a (UINT_16)", i32s(&[15_901]), &read_as("a", "date"), "date", &["2013-07-15"]);
    ok("required int64 a", i64s(&[1_373_834_327]), &read_as("a", "timestamp_s"), "timestamp", &["2013-07-14 20:38:47"]);
    ok("required int64 a", i64s(&[1500]), &read_as("a", "timestamp_ms"), "timestamp", &[t]);
    ok("required int64 a", i64s(&[1_500_000]), &read_as("a", "timestamp_us"), "timestamp", &[t]);

    for declared in ["required int64 a (TIMESTAMP(MICROS,true))", "required int64 a (TIMESTAMP_MICROS)"] {
        ok(declared, i64s(&[1_500_000]), &plain, "timestamptz", &[&format!("{t}+00")]);
    }

    let no = |declared: &str, c: Cells, rows: usize, options: &Options, why: &str| {
        let e = shown(&one(declared, c, rows), options).expect_err(declared);
        assert!(e.contains(why) && e.contains('a'), "{declared}: {e}");
    };
    no("required int64 a (INTEGER(64,false))", i64s(&[1, -1]), 2, &plain, "column 'a', row 2: 18446744073709551615");
    no("required int32 a (DATE)", i32s(&[i32::MAX]), 1, &plain, "2147483647 days");
    no("required int64 a (TIMESTAMP(MILLIS,false))", i64s(&[i64::MAX]), 1, &plain, "outside 0001-01-01");
    no("required int64 a (TIMESTAMP(NANOS,false))", i64s(&[1]), 1, &plain, "1 nanoseconds");
    no("required binary a (DECIMAL(18,1))", text(&[0, 0x80, 0, 0, 0, 0, 0, 0, 0]), 1, &plain, "18 digits");
    no("required binary a (DECIMAL(18,1))", text(b""), 1, &plain, "the decimal is empty");
    no("required binary a (UTF8)", text(b"\xff"), 1, &plain, "row 1: not valid UTF-8");
    no("required binary a (JSON)", text(b"{}"), 1, &plain, "json");
    no("required binary a", text(b"x"), 1, &plain, "binary");
    no("required int96 a", old, 1, &plain, "INT96");
    no("required int64 a (TIME(MICROS,false))", i64s(&[1]), 1, &plain, "times of day");
    no("required int64 a (TIME_MICROS)", i64s(&[1]), 1, &plain, "times of day");
    no("required fixed_len_byte_array(16) a (UUID)", Cells::Fixed(vec![Some(vec![1; 16])]), 1, &plain, "uuid");
    let long = |v: i128| Cells::Fixed(vec![Some(v.to_be_bytes().to_vec())]);
    let nines = 10i128.pow(38) - 1;
    ok("required fixed_len_byte_array(16) a (DECIMAL(38,2))", long(-nines), &plain, "decimal(38,2)", &["-999999999999999999999999999999999999.99"]);
    ok("required fixed_len_byte_array(16) a (DECIMAL(20,0))", long(1 << 64), &plain, "decimal(38,0)", &["18446744073709551616"]);
    no("required fixed_len_byte_array(16) a (DECIMAL(38,2))", long(nines + 1), 1, &plain, "more than 38 digits");
    no("required fixed_len_byte_array(17) a (DECIMAL(39,2))", Cells::Fixed(vec![Some(vec![0; 17])]), 1, &plain, "more than 38 digits");
    no("required fixed_len_byte_array(3) a", Cells::Fixed(vec![Some(vec![0; 3])]), 1, &plain, "fixed length");
    no("required double a", Cells::F64(vec![Some(1.0)]), 1, &read_as("a", "date"), "wanted");
    no("required int64 a (TIMESTAMP(NANOS,false))", i64s(&[1000]), 1, &read_as("a", "date"), "wanted");
    no("required int64 a", i64s(&[1]), 1, &read_as("b", "date"), "no column 'b'");
}

#[test]
fn columns_can_be_left_out() {
    let ints = |v: &[i64]| Cells::I64(v.iter().copied().map(Some).collect());
    let columns = [
        ("required int64 a", ints(&[1, 2])),
        ("required group s { required int64 x; required int64 y (TIME_MICROS); }", ints(&[3, 4])),
        ("optional int64 z", ints(&[7, 8])),
        ("repeated int64 r", ints(&[])),
    ];
    // The group has two leaves, so the columns behind it are not where their number says.
    let schema: String = columns.iter().map(|(d, _)| format!("{d}{}\n", if d.ends_with('}') { "" } else { ";" })).collect();
    let schema = Arc::new(parse_message_type(&format!("message m {{ {schema} }}")).unwrap());
    let mut bytes = Vec::new();
    let mut w = SerializedFileWriter::new(&mut bytes, schema, Default::default()).unwrap();
    let mut g = w.next_row_group().unwrap();
    for (cells, optional) in [(&columns[0].1, false), (&columns[1].1, false), (&columns[1].1, false), (&columns[2].1, true)] {
        let mut c = g.next_column().unwrap().unwrap();
        cells.write(&mut c, 0..2, optional);
        c.close().unwrap();
    }
    let mut c = g.next_column().unwrap().unwrap();
    c.typed::<Int64Type>().write_batch(&[], Some(&[0, 0]), Some(&[0, 0])).unwrap();
    c.close().unwrap();
    g.close().unwrap();
    w.close().unwrap();

    let e = load(&bytes, &Options::default()).unwrap_err();
    assert!(e.contains("s, r: nested values"), "{e}");
    let without = |names: &[&str]| Options { without: names.iter().map(ToString::to_string).collect(), ..Options::default() };
    let t = load(&bytes, &without(&["s", "r"])).unwrap();
    let row = |r| t.columns().iter().map(|c| c.get(r)).collect::<Vec<_>>();
    assert_eq!((row(0), row(1)), (vec![Value::Int64(1), Value::Int64(7)], vec![Value::Int64(2), Value::Int64(8)]));
    assert!(load(&bytes, &without(&["a", "s", "z", "r"])).unwrap_err().contains("no column to load"));
    assert!(load(&bytes, &without(&["nope"])).unwrap_err().contains("no column 'nope'"));
}

#[test]
fn the_first_bad_value_is_reported() {
    let v: Vec<_> = (0..4000i64).map(|i| Some(if i == 1500 || i == 3500 { -1 } else { i })).collect();
    let columns = [("required int64 a (INTEGER(64,false))", Cells::I64(v))];
    let bytes = file(&columns, &[1000; 4], WriterProperties::builder());
    for threads in [1, 2, 8] {
        let e = read_parquet_with(Cursor::new(&bytes), &Options::default(), threads).unwrap_err().to_string();
        assert!(e.contains("row 1501:"), "{e}");
    }
}

#[test]
fn damaged_files_are_errors_or_load() {
    let (mut refused, mut loaded) = (0, 0);
    for seed in 0..std::env::var("JSSDB_CASES").map_or(40, |n| n.parse().unwrap()) {
        let s = &mut (seed * 104_729 + 3);
        let (columns, _) = random(s, 300);
        let good = file(&columns, &[100, 200], properties(s));
        for case in 0..150 {
            let mut bad = good.clone();
            // The metadata is at the end, and most of what can go wrong is in there.
            let from = if case % 2 == 0 { bad.len().saturating_sub(1500) } else { 0 };
            for _ in 0..1 + next(s) % 3 {
                let at = from + next(s) % (bad.len() - from);
                bad[at] = [next(s) as u8, 0, 0xff, bad[at] ^ 1][next(s) % 4];
            }
            if next(s) % 8 == 0 {
                bad.truncate(next(s) % bad.len());
            }
            match load(&bad, &Options::default()) {
                Ok(_) => loaded += 1,
                Err(_) => refused += 1,
            }
        }
    }
    println!("{refused} refused, {loaded} loaded");
    assert!(refused > loaded && loaded > 200);
    for (bytes, why) in [(&b""[..], "not a parquet"), (b"PAR1PAR1", "not a parquet"), (b"PAR1\xff\xff\0\0PAR1", "longer than"), (b"PAR1\0\0\0\0PARE", "encrypted")] {
        assert!(load(bytes, &Options::default()).unwrap_err().contains(why));
    }
    assert!(!is_parquet(&mut Cursor::new(b"a:i64\n1\n2\n3\n")).unwrap());
}
