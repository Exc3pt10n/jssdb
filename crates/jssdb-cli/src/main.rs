//! `jssdb`: load tables, run SQL queries and JQIR plans, manage stored tables.
#![forbid(unsafe_code)]

mod learned;

use jssdb_engine::{Engine, EngineOptions, calibration_run};
use jssdb_execution::{Backend, Limits, QueryResult, VectorOptions, execute_with};
use jssdb_jqir::{Plan, ValidatedPlan, decode, encode, parse, print, validate};
use jssdb_optimizer::{BackendKind, Planner};
use jssdb_parquet::{ReadAs, is_parquet, read_parquet_in};
use jssdb_persist::{Store, Survey, TableReport, TableState, count};
use jssdb_sql::{Delta, check_changes, check_views, Content, Change, Define, Defined, Insert, Load, Loaded, Statement};
use jssdb_storage::{CsvOptions, Database, Object, Room, Table, read_csv_in};
use jssdb_types::Cancel;
use learned::{LearnedFile, Saver};
use std::collections::BTreeMap;
use std::io::{Seek, Write};
use std::net::TcpListener;
use std::ops::Range;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

#[cfg(all(windows, not(feature = "system-allocator")))]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

const USAGE: &str = "\
jssdb - JSSDB command line

  jssdb sql      QUERY TABLES [RUN]       run a SQL query, or with --data INSERT, DELETE, UPDATE, MERGE,
                                          CREATE TABLE, DROP TABLE, COPY table FROM 'file'
  jssdb run      PLAN TABLES [RUN]        run a JQIR plan, text or binary
  jssdb validate PLAN TABLES              check a plan and show its output schema
  jssdb plan     QUERY TABLES             show the JQIR plan of a SQL query
  jssdb encode   PLAN OUT                 convert a text plan to binary JQIR
  jssdb schema   TABLES                   show schemas and their fingerprints
  jssdb serve    TABLES [--write] [--port N] [--postgres N] [--postgres N] [--running N] [--short MS] [RUN]
                                          answer queries on 127.0.0.1 until Enter, at most N
                                          at once (default 8), and beside them one that takes
                                          less than MS (default 100; 0: none);
                                          --write with --data: also statements that change
                                          rows and tables, from every program and user on this computer;
                                          [--files DIR] lets them load the files in DIR, with COPY;
                                          --postgres: also answer clients of PostgreSQL,
                                          such as psql and drivers, on port N of 127.0.0.1;
                                          [--checkpoint MIB] folds the log into the table files
                                          when it has this size (default 64; 0: never);
                                          [--cache MIB] keeps so much of the table files in
                                          memory between queries (default: half of the memory),
                                          and reads columns in pieces if a query needs more
  jssdb version                           show which build this is
  jssdb hardware                          show the detected hardware profile
  jssdb calibrate OUT [--rows N]          measure all backends, for --telemetry

  jssdb import   NAME FILE --data DIR [LOAD] store a table, replacing an old one
  jssdb append   NAME FILE --data DIR [LOAD] add rows durably
  jssdb drop     NAME --data DIR            delete a stored table
  jssdb checkpoint --data DIR               fold the log into table files
  jssdb check    --data DIR                 report the state of every table, change nothing
  jssdb recover  NAME --data DIR [--without COLUMN]... [--into NEW | --replace]
                                            show which rows of a damaged table are intact;
                                            --into stores them as another table and keeps the
                                            damaged one, --replace gives up everything else;
                                            --without leaves out a column, to save more rows
  jssdb recover  --data DIR [--into NEW_DIR]
                                            show what is left of a database whose manifest or
                                            log is damaged; --into copies it to a new directory
                                            and leaves the damaged one as it is

  jssdb app      COMMAND PROJECT ...        data models and reports from text files, in German;
                                            'jssdb app' lists the commands

TABLES: --table NAME=FILE (repeatable) [LOAD] or --data DIR, a database directory
        --salvage with --data: work with the intact tables although others are damaged;
        a damaged one is kept until 'drop', 'import' or 'recover --replace' names it
LOAD:   for Parquet files, whose columns are otherwise refused if JSSDB lacks their type
        --without COLUMN   leave a column out
        --as COLUMN=TYPE   load binary or json as utf8, points in time as timestamp (in UTC),
                           integers as date (days since 1970) or as timestamp_s, timestamp_ms
                           or timestamp_us (seconds, milli- or microseconds since 1970)
        --binary-as-utf8   load all columns without a declared type for their bytes as utf8
RUN:    --backend auto|vectorized|jit|gpu|portable|reference   (default vectorized)
        --threads N   --time   --check (compare with the reference backend)
        --telemetry FILE (calibrates auto)
        --learned FILE (auto goes on with what it learned before, and saves it there)
        --timeout MS (stop a query after this time; 0: never, the default except for serve)
        --memory MIB (stop a query that holds more; default 2048)

FILE is CSV or Parquet. CSV headers are name:type, with '?' if nullable; types are bool, i64, f64, utf8, date, timestamp,
and decimal(DIGITS,PLACES), which needs quotes: \"price:decimal(15,2)\".";

/// The commit and its date tell builds apart, because the version number rarely changes.
const VERSION: &str =
    concat!("jssdb ", env!("CARGO_PKG_VERSION"), " (", env!("JSSDB_COMMIT"), ") ", env!("JSSDB_TARGET"));

type AnyResult<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    jssdb_odbc::prepare();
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
    backend: Option<String>,
    threads: Option<usize>,
    check: bool,
    time: bool,
    data: Option<String>,
    salvage: bool,
    without: Vec<String>,
    read_as: Vec<(String, ReadAs)>,
    binary_as_utf8: bool,
    into: Option<String>,
    replace: bool,
    telemetry: Option<String>,
    learned: Option<String>,
    port: u16,
    postgres: Option<u16>,
    write: bool,
    checkpoint: Option<u64>,
    files: Option<std::path::PathBuf>,
    rows: Option<usize>,
    timeout: Option<u64>,
    running: Option<usize>,
    short: Option<u64>,
    memory: Option<usize>,
    cache: Option<usize>,
}

fn options(args: &[String]) -> AnyResult<Options> {
    let mut o = Options::default();
    let mut tables = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--table" => {
                let v = value()?;
                tables.push(v.split_once('=').ok_or("--table expects NAME=FILE")?);
            }
            "--backend" => o.backend = Some(value()?.clone()),
            "--threads" => o.threads = Some(value()?.parse()?),
            "--data" => o.data = Some(value()?.clone()),
            "--telemetry" => o.telemetry = Some(value()?.clone()),
            "--learned" => o.learned = Some(value()?.clone()),
            "--port" => o.port = value()?.parse()?,
            "--postgres" => o.postgres = Some(value()?.parse()?),
            "--rows" => o.rows = Some(value()?.parse()?),
            "--timeout" => o.timeout = Some(value()?.parse()?),
            "--memory" => o.memory = Some(value()?.parse()?),
            "--cache" => o.cache = Some(value()?.parse()?),
            "--running" => o.running = Some(value()?.parse()?),
            "--short" => o.short = Some(value()?.parse()?),
            "--check" => o.check = true,
            "--salvage" => o.salvage = true,
            "--without" => o.without.push(value()?.clone()),
            "--as" => {
                let v = value()?;
                let (column, ty) = v.rsplit_once('=').ok_or("--as expects COLUMN=TYPE")?;
                let ty = ReadAs::parse(ty).ok_or(format!("--as cannot load a column as '{ty}'"))?;
                o.read_as.push((column.into(), ty));
            }
            "--binary-as-utf8" => o.binary_as_utf8 = true,
            "--into" => o.into = Some(value()?.clone()),
            "--replace" => o.replace = true,
            "--time" => o.time = true,
            "--write" => o.write = true,
            "--files" => o.files = Some(value()?.into()),
            "--checkpoint" => o.checkpoint = Some(value()?.parse()?),
            f if f.starts_with("--") => return Err(format!("unknown option {f}").into()),
            _ => o.positional.push(a.clone()),
        }
    }
    if o.learned.is_some() && o.backend.as_deref() != Some("auto") {
        return Err("--learned needs --backend auto".into());
    }
    if o.checkpoint.is_some() && !o.write {
        return Err("--checkpoint needs --write".into());
    }
    if o.files.is_some() && !o.write {
        return Err("--files needs --write".into());
    }
    if o.data.is_some() {
        if !tables.is_empty() {
            return Err("use either --table or --data".into());
        }
        return Ok(o);
    }
    if o.write {
        return Err("--write needs --data DIR, because tables from --table are not stored".into());
    }
    if o.salvage {
        return Err("--salvage needs --data DIR".into());
    }
    o.db.set_room(o.room());
    for (name, path) in tables {
        let table = load_file(path, &o)?;
        o.db.insert(name, table);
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
    for r in o.db.narrow_numbers() {
        if o.time {
            eprintln!("narrowed {}.{}: {} to {} bytes", r.table, r.column, r.bytes_before, r.bytes_after);
        }
    }
    Ok(o)
}

impl Options {
    /// The time limit for one query; none if not given or 0.
    fn limit(&self) -> Option<Duration> {
        self.timeout.filter(|ms| *ms > 0).map(Duration::from_millis)
    }

    fn limits(&self) -> Limits {
        self.memory.map_or(Limits::default(), |mib| Limits { max_bytes: mib.saturating_mul(1 << 20) })
    }

    /// A token for a query that starts now.
    fn cancel(&self) -> Cancel {
        self.limit().map_or_else(Cancel::new, |t| Cancel::new().with_timeout(t))
    }

    fn cache_bytes(&self) -> Option<usize> {
        self.cache.map(|mib| mib.saturating_mul(1 << 20))
    }

    /// What queries may load, as a `Store` does it.
    fn room(&self) -> usize {
        let half = || jssdb_hardware::memory().map_or(usize::MAX, |b| usize::try_from(b / 2).unwrap_or(usize::MAX));
        self.cache_bytes().unwrap_or_else(half)
    }

    /// The tables to query. A stored database is copied out, which releases its lock.
    fn load(&mut self) -> AnyResult<Database> {
        Ok(match &self.data {
            Some(_) => self.store(false)?.database().clone(),
            None => std::mem::take(&mut self.db),
        })
    }

    fn data_dir(&self) -> AnyResult<&String> {
        Ok(self.data.as_ref().ok_or("this command needs --data DIR")?)
    }

    fn store(&self, create: bool) -> AnyResult<Store> {
        let dir = self.data_dir()?;
        if !create && !std::path::Path::new(dir).is_dir() {
            return Err(format!("{dir}: no such directory").into());
        }
        let mut store = match self.salvage {
            true => Store::open_salvage(dir)?,
            false => Store::open(dir).map_err(|e| match e {
                jssdb_persist::Error::Corrupt(_) => {
                    format!("{e}\n'jssdb check --data DIR' shows what is affected, --salvage opens the intact tables, \
                         'jssdb recover NAME --data DIR' shows what is left of a damaged one, \
                         and without NAME what is left if the manifest or the log is damaged")
                }
                e => e.to_string(),
            })?,
        };
        if let Some(bytes) = self.cache_bytes() {
            store.set_room(bytes);
        }
        for t in store.damaged() {
            eprintln!("warning: left out: {}", describe(t));
        }
        let r = store.recovery();
        if r.discarded_bytes > 0 {
            eprintln!("recovery removed {} bytes of an unfinished change", r.discarded_bytes);
        }
        Ok(store)
    }

    fn engine(&self, db: &Database, gpu: bool) -> AnyResult<Engine> {
        let mut e = EngineOptions { gpu, limits: self.limits(), ..EngineOptions::default() };
        e.threads = self.threads.unwrap_or(e.threads);
        let engine = Engine::new(e);
        // Costs matter only if there is a choice.
        if let Some(f) = self.telemetry.as_ref().filter(|_| self.backend.as_deref() == Some("auto")) {
            let bytes = std::fs::read(f).map_err(|e| format!("{f}: {e}"))?;
            match engine.load_telemetry(&bytes).map_err(|e| format!("{f}: {e}"))? {
                None => eprintln!("{f}: measured on another machine or by another build, using default costs; \
                    run 'jssdb calibrate' again"),
                Some(r) if r.model.is_none() => {
                    eprintln!("{f}: not enough or unsuitable measurements, using default costs");
                }
                Some(_) => {}
            }
        }
        engine.refresh(db);
        Ok(engine)
    }

    fn learned(&self, engine: &Engine) -> AnyResult<Option<LearnedFile>> {
        self.learned.as_ref().map(|f| LearnedFile::load(f, engine)).transpose()
    }
}

fn describe(t: &TableReport) -> String {
    let mut logged = if t.logged_rows > 0 { format!(" and {} in the log", t.logged_rows) } else { String::new() };
    if t.removed_rows > 0 {
        logged += &format!(", {} of these deleted or replaced", t.removed_rows);
    }
    let state = match &t.state {
        TableState::Intact => "intact".into(),
        TableState::Damaged(m) => format!("DAMAGED: {m}"),
        TableState::Unreadable(m) => format!("UNREADABLE, perhaps only for now: {m}"),
    };
    format!("{} ({}, {} rows{logged}): {state}", t.table, t.file, t.rows)
}

/// Fails if anything is damaged or unreadable.
fn check_data(dir: &str) -> AnyResult<()> {
    let check = Store::check(dir).map_err(|e| match e {
        jssdb_persist::Error::Corrupt(_) => format!("{e}\n'jssdb recover --data DIR' shows what is left"),
        e => e.to_string(),
    })?;
    check.tables.iter().for_each(|t| println!("{}", describe(t)));
    match &check.log {
        Ok(r) if r.discarded_bytes > 0 => {
            println!("log: intact, but opening will remove {} bytes of an unfinished change", r.discarded_bytes);
        }
        Ok(_) => println!("log: intact"),
        Err(e) => println!("log: {e}"),
    }
    if !check.manifest_copy {
        println!("the copy of the manifest is missing or out of date; opening the database renews it");
    }
    let bad = check.tables.iter().filter(|t| t.state != TableState::Intact).count();
    match (check.is_intact(), bad) {
        (true, _) => Ok(()),
        (_, 0) => Err("the log is not usable, so the database cannot be opened; \
                       'jssdb recover --data DIR' shows what is left".into()),
        (_, n) => Err(format!("{n} of {} tables are not usable", check.tables.len()).into()),
    }
}

/// Row ranges for people, counted from 1.
fn row_list(ranges: &[Range<u64>]) -> String {
    let show = |r: &Range<u64>| match r.end - r.start {
        1 => r.end.to_string(),
        _ => format!("{}-{}", r.start + 1, r.end),
    };
    let more = if ranges.len() > 5 { format!(" and {} more ranges", ranges.len() - 5) } else { String::new() };
    format!("{}{more}", ranges.iter().take(5).map(show).collect::<Vec<_>>().join(", "))
}

/// What is missing in a database that was read with a damaged manifest or log.
fn describe_survey(s: &Survey) {
    if let Some(m) = &s.manifest {
        println!("MANIFEST: DAMAGED: {m}");
        println!("  its copy is intact and used instead; it may lack an operation that was interrupted");
        for f in &s.unknown {
            println!("  {f} is unknown to the copy: left over from an interrupted operation, or newer than the copy,");
            println!("  which is then out of date because an older version of JSSDB changed the database");
        }
    }
    s.tables.iter().for_each(|t| println!("{}", describe(t)));
    let log = &s.log;
    match &log.damage {
        Some(m) => println!("{}: DAMAGED: {m}; {} entries are intact", log.file, log.entries),
        None => println!("{}: {} entries are intact", log.file, log.entries),
    }
    if !log.lost.is_empty() {
        let (n, places) = (count(&log.lost), row_list(&log.lost));
        match log.damage {
            Some(_) => println!("  {n} bytes hold no intact entry: {places}; any table may have lost appended rows or other changes there"),
            None => println!("  {n} bytes of an unfinished change are left out"),
        }
    }
    for (table, n) in &log.unusable {
        println!("  {table}: {n} deletes or updates cannot be applied, because an earlier change of the table is lost;");
        println!("  the rows they deleted are back, and those they updated have their old values");
    }
    if !log.sealed {
        println!("  the log has no intact end mark, so changes may also be missing at its end");
    }
}

/// Show what is left of a database and, if asked, copy it to a new directory.
fn recover_database(o: &Options) -> AnyResult<()> {
    if o.replace || !o.without.is_empty() {
        return Err("--replace and --without need the NAME of a table".into());
    }
    let dir = o.data_dir()?;
    let Some(new) = &o.into else {
        let survey = Store::survey(dir)?;
        describe_survey(&survey);
        match survey.is_damaged() {
            true => println!("--into NEW_DIR copies what is intact; {dir} stays as it is"),
            false => println!("neither the manifest nor the log is damaged"),
        }
        return Ok(());
    };
    let survey = Store::copy_remains(dir, new)?;
    describe_survey(&survey);
    println!("{new}: {} tables copied; only this report says what is missing there", survey.tables.len());
    if survey.tables.iter().any(|t| t.state != TableState::Intact) {
        println!("damaged tables are still damaged there; 'jssdb recover NAME --data {new}' shows what is left of one");
    }
    Ok(())
}

/// Show what is left of a damaged table and, if asked, store it.
fn recover(mut o: Options) -> AnyResult<()> {
    if o.positional.is_empty() {
        return recover_database(&o);
    }
    let [name] = &o.positional[..] else { return Err("expected at most one NAME".into()) };
    if o.into.is_some() && o.replace {
        return Err("use either --into or --replace".into());
    }
    o.salvage = true;
    let mut store = o.store(false)?;
    let found = store.recover_table(name, &o.without.iter().map(String::as_str).collect::<Vec<_>>())?;
    for (f, lost) in &found.columns {
        let left_out = if o.without.contains(&f.name) { " (left out)" } else { "" };
        match lost.is_empty() {
            true => println!("  {}:{}{left_out} intact", f.name, f.type_name()),
            false => println!("  {}:{}{left_out} lost in {} rows: {}", f.name, f.type_name(), count(lost), row_list(lost)),
        }
    }
    let (kept, lost) = (found.table.rows(), found.lost_rows());
    println!("{name}: {kept} rows can be recovered, {lost} are lost");
    let target = match (&o.into, o.replace) {
        (Some(new), _) => new,
        (None, true) => name,
        (None, false) => return Ok(()),
    };
    if kept == 0 && lost > 0 {
        return Err("nothing was stored, since no row is intact; --without COLUMN may help".into());
    }
    if o.replace {
        store.replace_table(target, found.table)?;
    } else {
        store.create_table(target, found.table)?;
    }
    println!("{target}: {kept} rows stored");
    Ok(())
}

fn load_file(path: &str, o: &Options) -> AnyResult<Table> {
    // A database that does not exist yet will be next to its parent's other files.
    let data = o.data.as_ref().map(std::path::Path::new);
    let dir = data.and_then(|d| if d.is_dir() { Some(d) } else { d.parent().filter(|p| p.is_dir()) });
    let mut db = Database::default();
    db.set_room(o.room());
    let room = Room { dir, ..db.loading_room() };
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let named = std::path::Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("parquet"));
    // What cannot be searched, such as a pipe, can still be CSV.
    if named || is_parquet(&file).unwrap_or(false) {
        let (without, read_as) = (o.without.clone(), o.read_as.clone());
        let options = jssdb_parquet::Options { without, read_as, binary_as_utf8: o.binary_as_utf8 };
        return Ok(read_parquet_in(file, &options, room).map_err(|e| format!("{path}: {e}"))?);
    }
    if !o.without.is_empty() || !o.read_as.is_empty() || o.binary_as_utf8 {
        return Err(format!("{path}: --without, --as and --binary-as-utf8 are for Parquet files only").into());
    }
    (&file).rewind().or_else(|e| if e.kind() == std::io::ErrorKind::NotSeekable { Ok(()) } else { Err(e) })?;
    Ok(read_csv_in(file, &CsvOptions::default(), room).map_err(|e| format!("{path}: {e}"))?)
}

fn compile(sql: Option<&String>, db: &Database) -> AnyResult<jssdb_sql::Query> {
    Ok(jssdb_sql::compile(sql.ok_or("missing QUERY")?, db)?)
}

fn run_plan(o: &Options, v: &ValidatedPlan, db: &Database) -> AnyResult<QueryResult> {
    let threads = |v: VectorOptions| o.threads.map_or(v, |t| v.with_threads(t));
    let r = match o.backend.as_deref().unwrap_or("vectorized") {
        "vectorized" => timed(v, db, Backend::Vectorized(threads(VectorOptions::default())), o)?,
        "portable" => timed(v, db, Backend::Vectorized(threads(VectorOptions::portable())), o)?,
        "reference" => timed(v, db, Backend::Reference, o)?,
        name @ ("auto" | "jit" | "gpu") => {
            let engine = o.engine(db, name != "jit")?;
            let mut learned = o.learned(&engine)?;
            let cancel = o.cancel();
            let done = match name {
                "auto" => Some(engine.execute_with(v, db, &cancel)?),
                "jit" => engine.execute_on_with(BackendKind::Jit, v, db, &cancel)?,
                _ => engine.execute_on_with(BackendKind::Gpu, v, db, &cancel)?,
            };
            if let Some(f) = &mut learned {
                f.save(&engine);
            }
            let Some((r, t)) = done else {
                let gpu = if name == "gpu" { format!(" (device: {})", engine.gpu_status()) } else { String::new() };
                return Err(format!("the {name} backend does not support this query{gpu}").into());
            };
            if o.time {
                let ms = |d: std::time::Duration| d.as_secs_f64() * 1e3;
                eprintln!("{:?}: {:.3} ms once, {:.3} ms execution, {} rows, {:.0} estimated",
                    t.backend, ms(t.one_time), ms(t.execute), r.rows.len(), t.estimated_rows);
            }
            r
        }
        b => return Err(format!("unknown backend '{b}'").into()),
    };
    if o.check {
        let want = timed(v, db, Backend::Reference, o)?;
        if !r.same_as(&want) {
            return Err("result differs from the reference backend".into());
        }
        eprintln!("matches the reference backend");
    }
    Ok(r)
}

/// Runs the queries of statements that change a table. The time limit holds for these, not for
/// storing the result.
fn change_runner(o: &Options) -> AnyResult<impl Fn(&ValidatedPlan, &Database) -> AnyResult<Content>> {
    let threads = |v: VectorOptions| o.threads.map_or(v, |t| v.with_threads(t));
    let backend = match o.backend.as_deref().unwrap_or("vectorized") {
        // The other backends only run aggregations, so there is little to choose.
        "vectorized" | "auto" => Backend::Vectorized(threads(VectorOptions::default())),
        "portable" => Backend::Vectorized(threads(VectorOptions::portable())),
        "reference" => Backend::Reference,
        b => return Err(format!("statements that change something do not run on backend '{b}'").into()),
    };
    let cancel = o.cancel();
    let planner = Planner::new();
    Ok(move |plan: &ValidatedPlan, db: &Database| {
        let Backend::Vectorized(v) = backend else {
            return Ok(execute_with(plan, db, backend, o.limits(), &cancel)?.rows.into());
        };
        if o.check {
            let r = planner.execute(plan, db, backend, o.limits(), &cancel)?;
            if !r.same_as(&execute_with(plan, db, Backend::Reference, o.limits(), &cancel)?) {
                return Err("result differs from the reference backend, so nothing was changed".into());
            }
            return Ok(r.rows.into());
        }
        Ok(planner.run(plan, db, backend, o.limits(), &cancel, |p, db, limits| {
            if !jssdb_execution::reads_many(p, db) {
                match execute_with(p, db, backend, limits, &cancel) {
                    // Too many rows to have them all at once.
                    Err(jssdb_types::Error::ResourceLimit(_)) => {}
                    r => return r.map(|r| r.rows.into()),
                }
            }
            jssdb_execution::collect(p, db, v, limits, db.loading_room(), &cancel).map(Content::Columns)
        })?)
    })
}

fn show_times(o: &Options, start: Instant, found: Duration) {
    if o.time {
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        eprintln!("{:.3} ms to find the rows, {:.3} ms to store the change", ms(found), ms(start.elapsed() - found));
    }
}

/// Keep the log so small that the next start has enough memory for it.
fn fold(store: &mut Store) {
    if store.is_log_too_large()
        && let Err(e) = store.checkpoint()
    {
        eprintln!("the change is stored, but not yet the checkpoint after it: {e}");
    }
}

/// Fails if a change of a table breaks a rule of it or of one that refers to it.
fn check_rules(o: &Options, db: &Database, table: &str, removed: &[std::ops::Range<usize>], added: &Table) -> AnyResult<()> {
    check_changes(db, &[Delta { table, removed, added }], change_runner(o)?)
}

/// Run a DELETE or UPDATE.
fn change_rows(o: &Options, c: &Change, store: &mut Store) -> AnyResult<()> {
    let run = change_runner(o)?;
    let start = Instant::now();
    store.database().load_some(&c.table, &c.needs(store.database()), &o.cancel())?;
    let new = c.prepare_in(store.database(), store.database().loading_room(), run)?;
    check_rules(o, store.database(), &c.table, &new.removed, &new.added)?;
    let found = start.elapsed();
    store.replace_rows(&c.table, &new.removed, &new.added)?;
    fold(store);
    show_times(o, start, found);
    println!("{}: {} rows {}", c.table, new.rows(), c.done());
    Ok(())
}

fn insert_rows(o: &Options, i: &Insert, store: &mut Store) -> AnyResult<()> {
    let run = change_runner(o)?;
    let start = Instant::now();
    let rows = i.prepare(store.database(), run)?;
    check_rules(o, store.database(), &i.table, &[], &rows)?;
    let found = start.elapsed();
    store.append(&i.table, &rows)?;
    fold(store);
    show_times(o, start, found);
    println!("{}: {} rows inserted", i.table, rows.rows());
    Ok(())
}

fn define_table(o: &Options, d: &Define, store: &mut Store) -> AnyResult<()> {
    if store.damaged().iter().any(|t| t.table == d.name) {
        return Err(format!("table '{}' is damaged; first use 'jssdb recover' or 'jssdb drop'", d.name).into());
    }
    let run = change_runner(o)?;
    let start = Instant::now();
    let defined = d.prepare(store.database(), run)?;
    let found = start.elapsed();
    let done = match &defined {
        Defined::Dropped(views, others) if !views.is_empty() || !others.is_empty() => {
            let views = if views.is_empty() { vec![] } else { vec![format!("the views {}", views.join(", "))] };
            let keys = others.iter().map(|(n, _)| format!("a foreign key of {n}"));
            format!("dropped, and with it {}", views.into_iter().chain(keys).collect::<Vec<_>>().join(" and "))
        }
        Defined::Created(Object::Table(t)) => format!("created with {} rows", t.rows()),
        Defined::Replaced(Object::Table(t)) => format!("replaced, now with {} rows", t.rows()),
        Defined::Altered(Object::Table(t), to, views, _) => {
            let fields = t.schema().fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ");
            let to = to.as_ref().map_or(String::new(), |n| format!("is now called {n}, "));
            let gone = if views.is_empty() { String::new() } else { format!("; dropped with it the views {}", views.join(", ")) };
            format!("altered, {to}has the columns {fields}{gone}")
        }
        d => d.done().into(),
    };
    let switches = defined.switches(&d.name);
    drop(defined);
    if !switches.is_empty() {
        store.commit_with(&[], switches)?;
    }
    show_times(o, start, found);
    println!("{}: {done}", d.name);
    Ok(())
}

fn copy_file(o: &Options, l: &Load, store: &mut Store) -> AnyResult<()> {
    if store.damaged().iter().any(|t| t.table == l.table) {
        return Err(format!("table '{}' is damaged; first use 'jssdb recover' or 'jssdb drop'", l.table).into());
    }
    if !l.is_needed(store.database()) {
        println!("{}: unchanged", l.table);
        return Ok(());
    }
    let start = Instant::now();
    let file = std::fs::File::open(&l.file.path).map_err(|e| format!("{}: {e}", l.file.path))?;
    let content = jssdb_server::read_file(file, l, store.database().loading_room(), &o.cancel())?;
    let (found, rows) = (start.elapsed(), content.rows());
    let done = match l.place(store.database(), content)? {
        Loaded::Unchanged => "unchanged".into(),
        Loaded::Added(added) => {
            check_rules(o, store.database(), &l.table, &[], &added)?;
            store.commit(&[jssdb_persist::Change { table: l.table.clone(), removed: vec![], added }])?;
            fold(store);
            format!("{rows} rows loaded")
        }
        Loaded::Created(t) => {
            store.switch_tables(vec![(l.table.clone(), Some(t))])?;
            format!("created with {rows} rows")
        }
        Loaded::Replaced(t) => {
            store.switch_tables(vec![(l.table.clone(), Some(t))])?;
            format!("replaced, now with {rows} rows")
        }
    };
    show_times(o, start, found);
    println!("{}: {done}", l.table);
    Ok(())
}

/// Statistics are collected anew once this part of a table has changed. Old ones only mislead the
/// choice of a backend, and collecting them makes the engine forget what it has compiled.
const STALE: f64 = 0.1;

/// Refreshes the engine when a table has changed enough.
fn refresher(engine: Arc<Engine>) -> impl Fn(&Database, &str, usize) + Send + Sync {
    let changed = Mutex::new(BTreeMap::<String, usize>::new());
    move |db, table, rows| {
        let mut changed = changed.lock().unwrap_or_else(PoisonError::into_inner);
        let n = changed.entry(table.into()).or_default();
        *n += rows;
        if *n as f64 >= STALE * db.table(table).map_or(0, Table::rows) as f64 {
            changed.clear();
            engine.refresh(db);
        }
    }
}

/// Queries that need the rest of such a table still work.
fn report_damage(e: &jssdb_persist::Error) {
    eprintln!("warning: {e}; queries that read it fail, see 'jssdb check'");
}

/// With a store, clients may change its tables.
fn serve(o: &Options, db: Database, store: Option<Store>) -> AnyResult<()> {
    jssdb_hardware::return_large_memory();
    let mut options = jssdb_server::Options::default();
    if o.timeout.is_some() {
        options.query_timeout = o.limit();
    }
    options.max_running = o.running.unwrap_or(options.max_running);
    options.short_query = o.short.map_or(options.short_query, Duration::from_millis);
    options.limits = o.limits();
    let half = || jssdb_hardware::memory().map_or(usize::MAX, |b| usize::try_from(b / 2).unwrap_or(usize::MAX));
    options.cache_bytes = o.cache_bytes().unwrap_or_else(half);
    let listener = TcpListener::bind(("127.0.0.1", o.port))?;
    let postgres = o.postgres.map(|p| TcpListener::bind(("127.0.0.1", p))).transpose()?;
    let mut saver = None;
    let mut changed: jssdb_server::Listener = Box::new(|_, _, _| {});
    let v = o.threads.map_or(VectorOptions::default(), |t| VectorOptions::default().with_threads(t));
    options.backend = Backend::Vectorized(v);
    let limits = o.limits();
    let vectorized: fn(VectorOptions, Limits) -> jssdb_server::Runner = |v, limits| {
        let planner = Planner::new();
        Box::new(move |p, db, running, cancel| planner.execute(p, db, Backend::Vectorized(v.split(running)), limits, cancel))
    };
    let run: jssdb_server::Runner = match o.backend.as_deref().unwrap_or("vectorized") {
        "auto" => {
            let engine = Arc::new(o.engine(&db, true)?);
            saver = o.learned(&engine)?.map(|f| Saver::start(f, engine.clone()));
            changed = Box::new(refresher(engine.clone()));
            Box::new(move |p, db, running, cancel| engine.execute_beside(running, p, db, cancel).map(|r| r.0))
        }
        "vectorized" => vectorized(v, limits),
        b => return Err(format!("serve supports auto and vectorized, not '{b}'").into()),
    };
    let mut server = match store {
        None => jssdb_server::serve_with(listener, Arc::new(db), options, run)?,
        Some(store) => {
            // This copy would keep all columns that are ever loaded.
            drop(db);
            eprintln!("every program and user on this computer can change the tables");
            if let Some(dir) = &o.files {
                eprintln!("and load, so also read, the files in {}", dir.display());
            }
            let writes = jssdb_server::Writes {
                store,
                run: vectorized(v, limits),
                changed,
                checkpoint_at: Some(o.checkpoint.unwrap_or(64)).filter(|m| *m > 0).map(|m| m.saturating_mul(1 << 20)),
                checkpoint_failed: Box::new(|e| eprintln!("checkpoint failed: {e}")),
                files: o.files.clone(),
            };
            jssdb_server::serve_writes(listener, writes, options, run)?
        }
    };
    println!("listening on {}; press Enter to stop", server.local_addr());
    if let Some(l) = postgres {
        println!("clients of PostgreSQL: {}", server.serve_postgres(l)?);
    }
    std::io::stdout().flush()?;
    std::io::stdin().read_line(&mut String::new())?;
    server.shutdown();
    saver.into_iter().for_each(Saver::finish);
    Ok(())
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
    line(r.schema.fields.iter().map(|f| format!("{}:{}", f.name, f.type_name())).collect());
    let fields = &r.schema.fields;
    r.rows.iter().for_each(|row| line(row.iter().zip(fields).map(|(v, f)| f.show(v)).collect()));
}

fn timed(p: &ValidatedPlan, db: &Database, b: Backend, o: &Options) -> AnyResult<QueryResult> {
    let t = Instant::now();
    let r = match b {
        // What the others are compared with.
        Backend::Reference => execute_with(p, db, b, o.limits(), &o.cancel())?,
        b => Planner::new().execute(p, db, b, o.limits(), &o.cancel())?,
    };
    if o.time {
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
        "version" | "--version" | "-V" => println!("{VERSION}"),
        "app" => jssdb_platform::run(rest, &mut std::io::stdout())?,
        "hardware" => {
            let h = jssdb_hardware::detect();
            println!("cpu       {}", h.cpu_name.as_deref().unwrap_or("unknown"));
            println!("platform  {} {}, {} logical cores", h.os, h.architecture, h.logical_cores);
            println!("simd      {}", h.simd_extensions.join(" "));
            for c in &h.caches {
                println!("cache     L{} {}: {} KiB", c.level, c.kind, c.bytes / 1024);
            }
            match h.gpu_devices {
                Some(g) => g.iter().for_each(|g| println!("gpu       {g}")),
                None => println!("gpu       unknown (vulkaninfo not available)"),
            }
        }
        "schema" => {
            let db = options(rest)?.load()?;
            for (n, t) in db.tables() {
                let s = t.schema();
                println!("{n} {:016x} {} rows", s.fingerprint(), t.rows());
                for (i, f) in s.fields.iter().enumerate() {
                    println!("  {i} {}:{}{}", f.name, f.type_name(), if f.nullable { "?" } else { "" });
                }
            }
            for (n, v) in db.views() {
                println!("{n} view: {}", v.sql);
                match jssdb_sql::view_fields(n, &db) {
                    Ok(fields) => fields.iter().enumerate().for_each(|(i, f)| println!("  {i} {}:{}{}", f.name, f.type_name(), if f.nullable { "?" } else { "" })),
                    Err(e) => println!("  does not work: {}", e.message),
                }
            }
        }
        "encode" => {
            let plan = read_plan(rest.first())?;
            std::fs::write(rest.get(1).ok_or("missing OUT file")?, encode(&plan))?;
        }
        "validate" => {
            let mut o = options(rest)?;
            let db = o.load()?;
            let v = validate(read_plan(o.positional.first())?, &db)?;
            print!("{}", print(v.plan()));
            for f in &v.output_schema().fields {
                println!("; {}:{}{}", f.name, f.type_name(), if f.nullable { "?" } else { "" });
            }
        }
        "plan" => {
            let mut o = options(rest)?;
            let db = o.load()?;
            print!("{}", print(&compile(o.positional.first(), &db)?.plan));
        }
        "run" => {
            let mut o = options(rest)?;
            let db = o.load()?;
            let v = validate(read_plan(o.positional.first())?, &db)?;
            show(&run_plan(&o, &v, &db)?);
        }
        "sql" => {
            let mut o = options(rest)?;
            let sql = o.positional.first().ok_or("missing QUERY")?.clone();
            let db = match &o.data {
                None => o.load()?,
                Some(_) => {
                    let mut store = o.store(false)?;
                    match jssdb_sql::compile_statement(&sql, store.database())? {
                        Statement::Change(c) => return change_rows(&o, &c, &mut store),
                        Statement::Insert(i) => return insert_rows(&o, &i, &mut store),
                        Statement::Define(d) => return define_table(&o, &d, &mut store),
                        Statement::Load(l) => return copy_file(&o, &l, &mut store),
                        Statement::Begin { .. } | Statement::Commit | Statement::Rollback => {
                            return Err("every call is a transaction of its own; one over several statements needs `jssdb serve --write`".into());
                        }
                        Statement::Query(_) => {}
                    }
                    // Copied, so that the lock is released.
                    store.database().clone()
                }
            };
            let Statement::Query(q) = jssdb_sql::compile_statement(&sql, &db)? else {
                return Err("statements that change something need --data DIR, because tables from --table are not stored".into());
            };
            let mut r = run_plan(&o, &validate(q.plan.clone(), &db)?, &db)?;
            q.strip_hidden(&mut r.schema, &mut r.rows);
            show(&r);
        }
        "serve" => {
            let mut o = options(rest)?;
            if o.write {
                // Keeps the directory locked, so nobody else changes it meanwhile.
                let mut store = o.store(false)?;
                store.verify_in_background(report_damage);
                serve(&o, store.database().clone(), Some(store))?;
            } else {
                let db = match &o.data {
                    None => std::mem::take(&mut o.db),
                    Some(_) => {
                        let mut store = o.store(false)?;
                        store.verify_in_background(report_damage);
                        store.database().clone()
                    }
                };
                serve(&o, db, None)?;
            }
        }
        "calibrate" => {
            let o = options(rest)?;
            let out = o.positional.first().ok_or("missing OUT file")?;
            let engine = o.engine(&Database::default(), true)?;
            println!("gpu: {}", engine.gpu_status());
            let report = calibration_run(&engine, o.rows.unwrap_or(4_000_000))?;
            for (kind, fit) in &report.fits {
                println!("{kind:?}: {fit:?}");
            }
            println!("usable for --telemetry: {}", report.model.is_some());
            std::fs::write(out, engine.save_telemetry())?;
        }
        "import" | "append" => {
            let o = options(rest)?;
            let [name, file] = &o.positional[..] else { return Err("expected NAME FILE".into()) };
            let table = load_file(file, &o)?;
            let mut store = o.store(cmd == "import")?;
            if cmd == "append" {
                if store.database().table(name).is_some_and(|t| t.schema() == table.schema()) {
                    check_rules(&o, store.database(), name, &[], &table)?;
                }
                store.append(name, &table)?;
                fold(&mut store);
            } else if store.database().table(name).is_some_and(|t| t.rules().is_some()) {
                return Err(format!("table '{name}' has keys, conditions or defaults, which a new table would not have; delete its rows and use 'append'").into());
            } else {
                let mut one = Database::default();
                one.insert(name, table);
                one.encode_text();
                one.narrow_numbers();
                let table = one.remove(name).ok_or("table vanished")?;
                let damaged = store.damaged().iter().any(|d| d.table == *name);
                match store.database().table(name) {
                    None if !damaged => store.create_table(name, table)?,
                    _ => store.replace_table(name, table)?,
                }
            }
            println!("{name}: {} rows", store.database().table(name).map_or(0, Table::rows));
        }
        "drop" => {
            let o = options(rest)?;
            let (mut store, name) = (o.store(false)?, o.positional.first().ok_or("missing NAME")?);
            // What is damaged is not among these and can always be dropped.
            if store.database().object(name).is_some() {
                check_views(store.database(), &[(name.clone(), None)])?;
            }
            store.drop_table(name)?;
        }
        "check" => check_data(options(rest)?.data_dir()?)?,
        "recover" => recover(options(rest)?)?,
        "checkpoint" => options(rest)?.store(false)?.checkpoint()?,
        c => return Err(format!("unknown command '{c}'\n\n{USAGE}").into()),
    }
    Ok(())
}
