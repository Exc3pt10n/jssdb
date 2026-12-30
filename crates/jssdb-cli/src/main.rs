//! `jssdb`: load CSV tables and run JQIR plans.
#![forbid(unsafe_code)]

use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute};
use jssdb_jqir::{Catalog, Plan, ValidatedPlan, decode, encode, parse, print, validate};
use jssdb_storage::{Database, load_csv};
use std::process::ExitCode;
use std::time::Instant;

const USAGE: &str = "\
jssdb - JSSDB command line

  jssdb hardware                          show the detected hardware profile
  jssdb schema   --table NAME=FILE.csv    show schemas and their fingerprints
  jssdb validate PLAN --table NAME=FILE   check a plan and show its output schema
  jssdb run      PLAN --table NAME=FILE   execute a plan
        [--backend vectorized|portable|reference] [--threads N] [--check] [--time]
  jssdb encode   PLAN OUT                 convert a text plan to binary JQIR

PLAN is text or binary JQIR. CSV headers are name:type, with '?' if nullable;
types are bool, i64, f64, utf8. --check compares against the reference backend.";

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[derive(Default)]
struct Options {
    positional: Vec<String>,
    db: Database,
    names: Vec<String>,
    backend: Option<String>,
    threads: Option<usize>,
    check: bool,
    time: bool,
}

fn options(args: &[String]) -> AnyResult<Options> {
    let mut o = Options::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--table" => {
                let v = value()?;
                let (name, path) = v.split_once('=').ok_or("--table expects NAME=FILE")?;
                let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
                o.db.insert(name, load_csv(&text).map_err(|e| format!("{path}: {e}"))?);
                o.names.push(name.into());
            }
            "--backend" => o.backend = Some(value()?.clone()),
            "--threads" => o.threads = Some(value()?.parse()?),
            "--check" => o.check = true,
            "--time" => o.time = true,
            f if f.starts_with("--") => return Err(format!("unknown option {f}").into()),
            _ => o.positional.push(a.clone()),
        }
    }
    // A physical choice only: results and fingerprints are unaffected.
    for r in o.db.encode_text() {
        if o.time {
            eprintln!(
                "dictionary-encoded {}.{}: {} values, {} to {} bytes",
                r.table, r.column, r.distinct, r.bytes_before, r.bytes_after
            );
        }
    }
    Ok(o)
}

fn read_plan(path: Option<&String>) -> AnyResult<Plan> {
    let path = path.ok_or("missing PLAN file")?;
    let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if bytes.starts_with(b"JQIR") {
        return Ok(decode(&bytes)?);
    }
    Ok(parse(std::str::from_utf8(&bytes)?)?)
}

fn show(r: &QueryResult) {
    let line = |cells: Vec<String>| println!("{}", cells.join("\t"));
    line(r.schema.fields.iter().map(|f| format!("{}:{}", f.name, f.ty)).collect());
    r.rows.iter().for_each(|row| line(row.iter().map(ToString::to_string).collect()));
}

fn timed(p: &ValidatedPlan, db: &Database, b: Backend, time: bool) -> AnyResult<QueryResult> {
    let t = Instant::now();
    let r = execute(p, db, b, Limits::default())?;
    if time {
        eprintln!("{:.3} ms, {} rows", t.elapsed().as_secs_f64() * 1e3, r.rows.len());
    }
    Ok(r)
}

fn run(args: Vec<String>) -> AnyResult<()> {
    let Some((cmd, rest)) = args.split_first() else {
        println!("{USAGE}");
        return Ok(());
    };
    match cmd.as_str() {
        "help" | "--help" | "-h" => println!("{USAGE}"),
        "hardware" => {
            let h = jssdb_hardware::detect();
            println!("cpu       {}", h.cpu_name.as_deref().unwrap_or("unknown"));
            println!("platform  {} {}, {} logical cores", h.os, h.architecture, h.logical_cores);
            println!("simd      {}", h.simd_extensions.join(" "));
            for c in &h.caches {
                println!("cache     L{} {}: {} KiB", c.level, c.kind, c.bytes / 1024);
            }
            match h.gpu_devices {
                Some(g) => g.iter().for_each(|g| println!("gpu       {g} (detected; no GPU backend yet)")),
                None => println!("gpu       unknown (vulkaninfo not available)"),
            }
        }
        "schema" => {
            let o = options(rest)?;
            for n in &o.names {
                let s = o.db.table_schema(n).ok_or("table vanished")?;
                println!("{n} {:016x}", s.fingerprint());
                for (i, f) in s.fields.iter().enumerate() {
                    println!("  {i} {}:{}{}", f.name, f.ty, if f.nullable { "?" } else { "" });
                }
            }
        }
        "encode" => {
            let plan = read_plan(rest.first())?;
            std::fs::write(rest.get(1).ok_or("missing OUT file")?, encode(&plan))?;
        }
        "validate" => {
            let o = options(rest)?;
            let v = validate(read_plan(o.positional.first())?, &o.db)?;
            print!("{}", print(v.plan()));
            for f in &v.output_schema().fields {
                println!("; {}:{}{}", f.name, f.ty, if f.nullable { "?" } else { "" });
            }
        }
        "run" => {
            let o = options(rest)?;
            let v = validate(read_plan(o.positional.first())?, &o.db)?;
            let threads = |v: VectorOptions| o.threads.map_or(v, |t| v.with_threads(t));
            let backend = match o.backend.as_deref() {
                None | Some("vectorized") => Backend::Vectorized(threads(VectorOptions::default())),
                Some("portable") => Backend::Vectorized(threads(VectorOptions::portable())),
                Some("reference") => Backend::Reference,
                Some(b) => return Err(format!("unknown backend '{b}'").into()),
            };
            let r = timed(&v, &o.db, backend, o.time)?;
            if o.check {
                let want = timed(&v, &o.db, Backend::Reference, o.time)?;
                if !r.same_as(&want) {
                    return Err("result differs from the reference backend".into());
                }
                eprintln!("matches the reference backend");
            }
            show(&r);
        }
        c => return Err(format!("unknown command '{c}'\n\n{USAGE}").into()),
    }
    Ok(())
}
