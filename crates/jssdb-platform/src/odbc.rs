//! Any database with an ODBC driver as a source. What differs between them is told by the name of the
//! product; one that is not known here is read in the ways that all have in common.

use crate::connect::{Access, Connection, Described, Texts, Trust};
use crate::model::Type;
use jiff::civil::DateTime;
use jiff::{SignedDuration, ToSpan};
use jssdb_odbc::{Column, Error, Row, kind};
use jssdb_types::Meaning;

pub mod log;

pub const PREFIX: &str = "odbc:";

/// As long as those of PostgreSQL.
const LOGIN_SECONDS: usize = 15;
const QUERY_SECONDS: usize = 3600;

pub struct Odbc {
    connection: jssdb_odbc::Connection,
    /// What stands around names.
    quote: char,
    product: Product,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Product {
    Hana,
    SqlServer,
    MySql,
    Oracle,
    Db2,
    Other,
}

const ORACLE_OWN: [&str; 22] = [
    "system", "xdb", "mdsys", "ctxsys", "wmsys", "outln", "dbsnmp", "gsmadmin_internal", "lbacsys", "olapsys", "ordsys", "orddata", "ordplugins",
    "dvsys", "dvf", "audsys", "appqossys", "ojvmsys", "dbsfwuser", "vecsys", "sysman", "si_informtn_schema",
];

impl Product {
    fn of(name: &str) -> Product {
        let name = name.to_lowercase();
        let has = |parts: &[&str]| parts.iter().any(|p| name.contains(p));
        match () {
            _ if has(&["hdb", "hana"]) => Product::Hana,
            _ if has(&["microsoft sql server", "sql server"]) => Product::SqlServer,
            _ if has(&["mysql", "mariadb"]) => Product::MySql,
            _ if has(&["oracle"]) => Product::Oracle,
            // Such as DB2/LINUXX8664.
            _ if name.starts_with("db2") => Product::Db2,
            _ => Product::Other,
        }
    }

    /// Schemas of the database itself.
    fn is_own(self, schema: &str) -> bool {
        let s = schema.to_lowercase();
        ["information_schema", "sys", "pg_catalog", "performance_schema"].contains(&s.as_str())
            // Calculation views are in _SYS_BIC once they are activated.
            || self == Product::Hana && (s.starts_with("_sys") && s != "_sys_bic" || s.starts_with("sys_"))
            || self == Product::MySql && s == "mysql"
            || self == Product::Oracle && ORACLE_OWN.contains(&s.as_str())
            || self == Product::Db2 && (s.starts_with("sys") || s == "nullid")
    }
}

fn message(e: Error) -> String {
    if e.state.is_empty() {
        let how = if cfg!(windows) { "" } else { ". Installiere unixODBC, unter Ubuntu und Debian mit: sudo apt install unixodbc" };
        return format!("ODBC ist auf diesem Rechner nicht nutzbar ({}){how}", e.text);
    }
    // The driver manager found no driver or data source with that name, or could not load it.
    if ["IM002", "IM003", "01000"].contains(&e.state.as_str()) {
        let there = jssdb_odbc::drivers().unwrap_or_default();
        let there = if there.is_empty() { "Es ist keiner installiert".into() } else { format!("Installiert sind: {}", there.join(", ")) };
        return format!("der ODBC-Treiber lässt sich nicht laden: {}. {there}", e.text);
    }
    format!("die Datenbank meldet: {}", e.text)
}

/// The keys of an address and what they say.
fn keys(address: &str) -> Result<Vec<(String, String)>, String> {
    let mut rest = address.strip_prefix(PREFIX).unwrap_or(address).trim();
    let wrong = || "die Adresse muss so aussehen: odbc:Driver={NAME};Server=...;UID=NUTZER".to_string();
    let mut out = Vec::new();
    while !rest.is_empty() {
        let (key, after) = rest.split_once('=').ok_or_else(wrong)?;
        let after = after.trim_start();
        let (value, next) = if let Some(braced) = after.strip_prefix('{') {
            // A brace within is doubled.
            let mut end = 0;
            loop {
                end += braced[end..].find('}').ok_or_else(wrong)?;
                if !braced[end + 1..].starts_with('}') {
                    break;
                }
                end += 2;
            }
            let next = braced[end + 1..].trim_start();
            if !next.is_empty() && !next.starts_with(';') {
                return Err(wrong());
            }
            (&braced[..end], next.trim_start_matches(';'))
        } else {
            after.split_once(';').unwrap_or((after, ""))
        };
        let key = key.trim();
        if key.is_empty() || key.contains(['{', '}', ';']) {
            return Err(wrong());
        }
        out.push((key.to_lowercase(), value.trim().to_string()));
        rest = next.trim_start_matches([';', ' ']);
    }
    if !out.iter().any(|(k, v)| ["driver", "dsn", "filedsn"].contains(&k.as_str()) && !v.is_empty()) {
        return Err(wrong());
    }
    Ok(out)
}

pub fn check_address(address: &str) -> Result<(), String> {
    let keys = keys(address)?;
    if keys.iter().any(|(k, _)| ["pwd", "password", "passwort"].contains(&k.as_str())) {
        return Err("das Passwort gehört nicht in die Adresse, sonst steht es im Verlauf der Befehle. Der Befehl fragt danach".into());
    }
    Ok(())
}

/// What to know about the encryption of a connection, which only the driver decides.
pub fn advice(address: &str) -> Option<String> {
    let keys = keys(address).ok().filter(|_| address.starts_with(PREFIX))?;
    let get = |k: &str| keys.iter().find(|(n, _)| n == k).map_or("", |(_, v)| v.as_str());
    let on = |k: &str| ["yes", "true", "1", "strict", "mandatory"].contains(&get(k).to_lowercase().as_str());
    let driver = get("driver").to_lowercase();
    let (maria, mysql) = (driver.contains("maria") || driver.contains("maodbc"), driver.contains("mysql") || driver.contains("myodbc"));
    let (encrypted, blind) = if maria {
        (on("forcetls") || on("sslverify"), !on("sslverify"))
    } else if mysql {
        let mode = get("sslmode").to_lowercase();
        (mode == "required" || mode.starts_with("verify_"), mode == "required")
    } else {
        (on("encrypt"), on("trustservercertificate") || get("sslvalidatecertificate").eq_ignore_ascii_case("false"))
    };
    if encrypted {
        return blind.then(|| "Die Verbindung ist verschlüsselt, prüft aber nicht, ob der Server der richtige ist".into());
    }
    let hint = if driver.contains("hdb") {
        " Für SAP HANA ergänze: encrypt=TRUE;sslValidateCertificate=TRUE"
    } else if driver.contains("sql server") {
        " Für SQL Server ergänze: Encrypt=yes"
    } else if maria {
        " Ohne weitere Angabe ist sie es bei diesem Treiber oft nicht. Ergänze: FORCETLS=1;SSLVERIFY=1, und für eine eigene Zertifizierungsstelle SSLCA=DATEI"
    } else if mysql {
        " Für MySQL ergänze: SSLMODE=VERIFY_IDENTITY;SSLCA=DATEI"
    } else {
        ""
    };
    Some(format!("Ob die Verbindung verschlüsselt ist, entscheidet hier der ODBC-Treiber.{hint}"))
}

impl Odbc {
    pub fn connect(a: &Access) -> Result<Odbc, String> {
        let mut out = Odbc::open(a)?;
        out.begin()?;
        Ok(out)
    }

    /// Without a transaction, so that each query sees what is there by then.
    fn open(a: &Access) -> Result<Odbc, String> {
        check_address(&a.address)?;
        if a.trust != Trust::System {
            return Err("--ca und --unverschluesselt gelten nicht für ODBC. Schreib in die Adresse, was der Treiber dafür kennt".into());
        }
        let mut text = a.address.trim_start_matches(PREFIX).trim().trim_end_matches(';').to_string();
        if let Some(p) = &a.password {
            // Not every driver knows the braces, so they are only used where they are needed.
            let plain = p.chars().all(|c| c.is_alphanumeric() || "-_.:/+#$%&<>|~^".contains(c));
            let keys = keys(&a.address)?;
            let driver = keys.iter().find(|(k, _)| k == "driver").map_or(String::new(), |(_, v)| v.to_lowercase());
            // Those of Oracle and Db2 take braces for a part of the password.
            let never = ["oracle", "sqora", "db2"].iter().any(|d| driver.contains(d));
            if never && p.contains(';') {
                return Err("der ODBC-Treiber dieser Datenbank kann kein Passwort mit einem ';' übernehmen. Gib dem Nutzer dort ein anderes".into());
            }
            text += &if plain || never { format!(";PWD={p}") } else { format!(";PWD={{{}}}", p.replace('}', "}}")) };
        }
        let hide = |e: Error| {
            let text = message(e);
            match &a.password {
                // Very short ones are part of many words.
                Some(p) if p.len() > 2 => text.replace(p.as_str(), "***"),
                _ => text,
            }
        };
        let connection = jssdb_odbc::Connection::new(&text, LOGIN_SECONDS).map_err(hide)?;
        let quote = connection.quote().chars().next().filter(|c| !c.is_whitespace()).unwrap_or('"');
        let product = Product::of(&connection.product());
        Ok(Odbc { connection, quote, product })
    }

    /// See to it that all tables are read as of one moment, where that disturbs nobody who writes.
    fn begin(&mut self) -> Result<(), String> {
        let run = |sql: &str| self.connection.execute(sql).map_err(message);
        if self.product == Product::SqlServer {
            run("SET LOCK_TIMEOUT 60000")?;
            // Whoever runs the database must have allowed it. Everything else would lock out writers.
            let sql = "SELECT snapshot_isolation_state FROM sys.databases WHERE database_id = DB_ID()";
            let mut allowed = false;
            let s = self.connection.query(sql, 60, 0).map_err(message)?;
            s.read(1, &mut |r| allowed = r[0].as_deref() == Some("1")).map_err(message)?;
            // Only possible before the transaction begins.
            if allowed {
                run("SET TRANSACTION ISOLATION LEVEL SNAPSHOT")?;
            }
        }
        if self.product == Product::Oracle {
            // Otherwise times with a zone arrive in the one of this computer.
            run("ALTER SESSION SET TIME_ZONE = 'UTC'")?;
            self.keeps_characters()?;
        }
        self.connection.begin();
        match self.product {
            Product::Hana => {
                run("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")?;
                // Only one more safeguard.
                let _ = run("SET TRANSACTION READ ONLY");
                Ok(())
            }
            Product::Oracle => run("SET TRANSACTION READ ONLY"),
            Product::MySql => {
                // Otherwise a year, if somebody changes a table and does not finish.
                run("SET SESSION lock_wait_timeout = 60")?;
                run("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")?;
                run("START TRANSACTION WITH CONSISTENT SNAPSHOT, READ ONLY")
            }
            Product::Db2 => {
                // Otherwise it waits forever, and not every Db2 knows this.
                let _ = run("SET CURRENT LOCK TIMEOUT 60");
                Ok(())
            }
            Product::SqlServer | Product::Other => Ok(()),
        }
    }

    /// Beside a long text, the driver of Oracle hands over other texts in the characters of `NLS_LANG`. What
    /// those lack would be lost in silence.
    fn keeps_characters(&self) -> Result<(), String> {
        let sql = "SELECT t, ASCIISTR(t), TO_CLOB('x') FROM (SELECT CAST(UNISTR('\\00C4\\20AC\\0141') AS VARCHAR2(20)) t FROM DUAL)";
        let ascii = |t: &str| t.encode_utf16().map(|u| if u < 128 { char::from(u as u8).to_string() } else { format!("\\{u:04X}") }).collect::<String>();
        let mut kept = true;
        let s = self.connection.query(sql, 60, 0).map_err(message)?;
        s.read(1, &mut |r| kept = r[0].as_deref().map(ascii) == r[1]).map_err(message)?;
        if kept {
            return Ok(());
        }
        Err("der ODBC-Treiber von Oracle würde Umlaute und andere Zeichen verlieren. Setze die Umgebungsvariable NLS_LANG auf .AL32UTF8 \
             und starte JSSDB neu".into())
    }

    fn ident(&self, name: &str) -> String {
        let q = self.quote;
        format!("{q}{}{q}", name.replace(q, &format!("{q}{q}")))
    }

    /// The columns of tables with this name: catalog, schema, table, column, and the name of the type in the sixth place.
    fn catalog_columns(&self, catalog: Option<&str>, schema: Option<&str>, name: &str) -> Result<Vec<Row>, String> {
        if self.product != Product::Oracle {
            return self.connection.columns(catalog, schema, name).map_err(message);
        }
        // The function of its driver (23.26) gives wrong numbers there and sometimes ends the whole program.
        let owner = schema.map_or(String::new(), |s| format!(" AND OWNER = {}", quoted(s)));
        self.all(&format!("SELECT NULL, OWNER, TABLE_NAME, COLUMN_NAME, NULL, DATA_TYPE FROM ALL_TAB_COLUMNS \
                           WHERE TABLE_NAME = {}{owner} ORDER BY OWNER, COLUMN_ID", quoted(name)))
    }

    /// The columns of the primary key. Empty if the driver does not know, or if the database does not check
    /// the key, as is common in warehouses. Then the values have to tell.
    fn primary_key(&self, catalog: Option<&str>, schema: Option<&str>, name: &str) -> Result<Vec<String>, String> {
        let first = |rows: Vec<Row>, at: usize| rows.into_iter().filter_map(|r| r.into_iter().nth(at).flatten()).collect::<Vec<_>>();
        if self.product == Product::Oracle {
            let owner = quoted(schema.unwrap_or_default());
            return Ok(first(self.all(&format!(
                "SELECT k.COLUMN_NAME FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS k ON k.OWNER = c.OWNER AND k.CONSTRAINT_NAME = c.CONSTRAINT_NAME \
                 WHERE c.CONSTRAINT_TYPE = 'P' AND c.STATUS = 'ENABLED' AND c.VALIDATED = 'VALIDATED' AND c.OWNER = {owner} AND c.TABLE_NAME = {} ORDER BY k.POSITION", quoted(name)))?, 0));
        }
        let key = first(self.connection.primary_key(catalog, schema, name).unwrap_or_default(), 3);
        if self.product == Product::Db2 && !key.is_empty() {
            let checked = self.all(&format!("SELECT ENFORCED FROM SYSCAT.TABCONST WHERE TYPE = 'P' AND TABSCHEMA = {} AND TABNAME = {}",
                                            quoted(schema.unwrap_or_default()), quoted(name)));
            return Ok(if checked.is_ok_and(|r| first(r, 0) == ["Y"]) { key } else { Vec::new() });
        }
        // The driver of MariaDB finds none in MySQL 8 and later.
        let Some(c) = catalog.filter(|c| self.product == Product::MySql && key.is_empty() && ![*c, name].iter().any(|n| n.contains(['\'', '\\']))) else {
            return Ok(key);
        };
        let rows = self.all(&format!("SELECT COLUMN_NAME FROM information_schema.STATISTICS \
                                      WHERE TABLE_SCHEMA = '{c}' AND TABLE_NAME = '{name}' AND INDEX_NAME = 'PRIMARY' ORDER BY SEQ_IN_INDEX"));
        Ok(first(rows.unwrap_or_default(), 0))
    }

    /// All rows of a short result.
    fn all(&self, sql: &str) -> Result<Vec<Row>, String> {
        let mut rows = Vec::new();
        let s = self.connection.query(sql, QUERY_SECONDS, 0).map_err(message)?;
        s.read(usize::MAX, &mut |r| rows.push(r)).map_err(message)?;
        Ok(rows)
    }

    /// The description of a query, without reading rows.
    fn columns_of(&self, sql: &str) -> Result<Vec<Column>, String> {
        let sql = format!("SELECT * FROM (\n{}\n) q WHERE 1 = 0", single(sql)?);
        let s = self.connection.query(&sql, QUERY_SECONDS, 0).map_err(message)?;
        s.describe().map_err(message)
    }
}

/// A text in the SQL of Oracle and Db2, where a backslash has no meaning.
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// A query that can only be one, so that nobody who writes a model can have something else run.
/// Some databases take several statements at once, even without a `;` between them.
fn single(sql: &str) -> Result<&str, String> {
    let sql = sql.trim_end().trim_end_matches(';').trim_end();
    if sql.contains(';') {
        return Err("ein ';' darf nur am Ende der Abfrage stehen, auch in Texten und Kommentaren".into());
    }
    let open = || "in der Abfrage fehlt ein Ende: von einem Text, einem Namen oder einem Kommentar".to_string();
    let mut depth = 0usize;
    let mut rest = sql;
    while let Some(c) = rest.chars().next() {
        let after = &rest[c.len_utf8()..];
        rest = match c {
            '\'' | '"' | '`' | '[' => {
                let end = if c == '[' { ']' } else { c };
                let at = after.find(end).ok_or_else(open)?;
                // Only some databases let a backslash keep the text open.
                if after[..at].ends_with('\\') {
                    return Err(format!("ein \\ vor {end} geht nicht, weil es nicht jede Datenbank gleich versteht"));
                }
                // A doubled end begins the next text, which comes to the same.
                &after[at + 1..]
            }
            '-' if after.starts_with('-') => after.split_once('\n').map_or("", |r| r.1),
            '/' if after.starts_with('*') => {
                let (inside, next) = after[1..].split_once("*/").ok_or_else(open)?;
                if inside.contains("/*") || inside.starts_with(['!', '+', 'M']) {
                    return Err("solche Kommentare gehen in der Abfrage nicht".into());
                }
                next
            }
            '(' => {
                depth += 1;
                after
            }
            ')' => {
                depth = depth.checked_sub(1).ok_or("in der Abfrage gibt es eine ')' zu viel")?;
                after
            }
            _ => after,
        };
    }
    if depth > 0 { Err("in der Abfrage fehlt eine ')'".into()) } else { Ok(sql) }
}

/// The parts of `schema.table`, any of which may stand in quotes.
pub fn parts(table: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut within = None;
    for c in table.chars() {
        match (within, c) {
            (None, '"' | '`') => within = Some(c),
            (None, '[') => within = Some(']'),
            (None, '.') => out.push(String::new()),
            (Some(end), c) if c == end => within = None,
            (_, c) => out.last_mut().into_iter().for_each(|p| p.push(c)),
        }
    }
    out
}

fn model_type(c: &Column, product: Product) -> Option<Type> {
    let time = Type { ty: Type::INTEGER.ty, meaning: Meaning::Timestamp };
    Some(match c.kind {
        kind::TINYINT | kind::SMALLINT | kind::INTEGER | kind::BIGINT => Type::INTEGER,
        // Also what SUM gives there. The values have to tell.
        kind::FLOAT if product == Product::Oracle => return None,
        kind::REAL | kind::FLOAT | kind::DOUBLE => Type::FLOAT,
        kind::BIT => Type::BOOL,
        kind::DATE => Type::DATE,
        kind::TIMESTAMP | kind::WITH_OFFSET => time,
        kind::DECIMAL | kind::NUMERIC => match c.digits {
            // There a DECIMAL without digits has as many as each value needs.
            0 if product == Product::Hana => return None,
            0 if c.size <= 18 => Type::INTEGER,
            1..=9 => Type::decimal(c.digits as u8),
            // The values have to tell.
            _ => return None,
        },
        // The values have to tell.
        kind::DECFLOAT => return None,
        _ => Type::TEXT,
    })
}

/// A value as `csv::value` reads it.
fn plain(text: String, c: &Column) -> String {
    match c.kind {
        // Some drivers leave out the 0 before the point, or write a comma as Windows is set up.
        kind::DECIMAL | kind::NUMERIC | kind::FLOAT if !text.contains(['e', 'E']) => {
            let text = if text.contains('.') { text } else { text.replace(',', ".") };
            let (sign, digits) = text.strip_prefix('-').map_or(("", text.as_str()), |d| ("-", d));
            let digits = if digits.contains('.') { digits.trim_end_matches('0').trim_end_matches('.') } else { digits };
            let zero = if digits.is_empty() || digits.starts_with('.') { "0" } else { "" };
            format!("{sign}{zero}{digits}")
        }
        kind::XML => text.trim_start_matches('\u{feff}').into(),
        kind::WITH_OFFSET => utc(&text).unwrap_or(text),
        // CHAR, filled up with blanks that have no meaning.
        1 | -8 | kind::GRAPHIC => text.trim_end_matches(' ').into(),
        _ => text,
    }
}

/// `2027-01-31 12:00:00.5000000 +02:00` as it is in UTC.
fn utc(text: &str) -> Option<String> {
    let (time, offset) = text.trim().rsplit_once(' ')?;
    let (hours, minutes) = offset.get(1..)?.split_once(':')?;
    let minutes = hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?;
    let minutes = if offset.starts_with('-') { -minutes } else { minutes };
    let time: DateTime = time.parse().ok()?;
    let time = time.checked_sub(minutes.minutes()).ok()?;
    let time = time.checked_sub(SignedDuration::from_nanos(i64::from(time.subsec_nanosecond() % 1000))).ok()?;
    Some(time.to_string().replace('T', " "))
}

/// A number or a time in the way that every driver translates for its database. Thousandths of a
/// second are the most that all know, so `read` leaves out what comes too much.
fn literal(value: &str, product: Product) -> String {
    match value.split_once(' ') {
        Some(_) if product == Product::Hana => format!("TO_TIMESTAMP('{value}')"),
        None if product == Product::Hana && value.get(1..).is_some_and(|v| v.contains('-')) => format!("TO_DATE('{value}')"),
        Some((date, time)) => {
            let (whole, fraction) = time.split_once('.').unwrap_or((time, ""));
            let fraction = &fraction[..fraction.len().min(3)];
            format!("{{ts '{date} {whole}{}{fraction}'}}", if fraction.is_empty() { "" } else { "." })
        }
        None if value.get(1..).is_some_and(|v| v.contains('-')) => format!("{{d '{value}'}}"),
        None => value.into(),
    }
}

impl Connection for Odbc {
    fn tables(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        // The catalog function knows tables and views, but may leave out calculation views.
        let hana = "SELECT NULL, SCHEMA_NAME, TABLE_NAME FROM SYS.TABLES UNION ALL SELECT NULL, SCHEMA_NAME, VIEW_NAME FROM SYS.VIEWS";
        // The driver of MySQL leaves out all databases but the one in the address.
        let mysql = "SELECT TABLE_SCHEMA, NULL, TABLE_NAME FROM information_schema.TABLES";
        let own = match self.product {
            Product::Hana => Some(hana),
            Product::MySql => Some(mysql),
            Product::Oracle => Some("SELECT NULL, OWNER, TABLE_NAME FROM ALL_TABLES UNION ALL SELECT NULL, OWNER, VIEW_NAME FROM ALL_VIEWS"),
            _ => None,
        };
        let mut rows = Vec::new();
        if let Some(sql) = own && let Ok(s) = self.connection.query(sql, QUERY_SECONDS, 0) {
            s.read(usize::MAX, &mut |r| rows.push(r)).map_err(message)?;
        } else {
            rows = self.connection.tables().map_err(message)?;
        }
        let mut out: Vec<_> = rows.iter().filter_map(|r| {
            let part = |i: usize| r.get(i).cloned().flatten().filter(|p: &String| !p.is_empty());
            let within = part(1).or(part(0));
            let hidden = within.as_ref().is_some_and(|s| self.product.is_own(s));
            // In quotes if it could not be read back otherwise.
            let show = |p: String| if p.contains(['.', '"', ' ']) { format!("\"{p}\"") } else { p };
            let name = part(2).filter(|_| !hidden)?;
            Some((within.into_iter().chain([name]).map(show).collect::<Vec<_>>().join("."), None))
        }).collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    fn describe(&mut self, table: &str) -> Result<Described, String> {
        let parts = parts(table);
        let (within, name) = match &parts[..] {
            [name] => (None, name.as_str()),
            [within, name] => (Some(within.as_str()), name.as_str()),
            _ => return Err(format!("der Name muss SCHEMA.TABELLE sein, nicht {table}")),
        };
        // In MySQL a database takes the place of a schema.
        let of_catalog = self.product == Product::MySql;
        let (catalog, schema) = if of_catalog { (within, None) } else { (None, within) };
        let mut found = Vec::new();
        // As it was written, then as databases store names without quotes.
        for spelled in [str::to_string as fn(&str) -> String, str::to_uppercase, str::to_lowercase] {
            let (c, s, n) = (catalog.map(spelled), schema.map(spelled), spelled(name));
            let mut rows = self.catalog_columns(c.as_deref(), s.as_deref(), &n)?;
            // `_` in a name stands for any character there.
            rows.retain(|r| r.get(2).cloned().flatten().is_some_and(|t| t.eq_ignore_ascii_case(name)));
            // With `Kunde` and `kunde` the one that was asked for, and otherwise all, which is an error below.
            let exact = |r: &Row| {
                [(0, catalog), (1, schema), (2, Some(name))].iter().all(|(i, want)| want.is_none_or(|w| r.get(*i).cloned().flatten().as_deref() == Some(w)))
            };
            if rows.iter().any(exact) {
                rows.retain(exact);
            }
            if !rows.is_empty() {
                found = rows;
                break;
            }
        }
        if found.is_empty() {
            // Such as a synonym, which not every catalog function knows.
            let full = within.map_or(String::new(), |w| format!("{}.", self.ident(w))) + &self.ident(name);
            let columns = self.columns_of(&format!("SELECT * FROM {full}"));
            let columns = columns.map_err(|e| format!("die Tabelle {table} gibt es dort nicht, oder der Nutzer darf sie nicht lesen ({e})"))?;
            let names: Vec<_> = columns.iter().map(|c| format!("  {}", self.ident(&c.name))).collect();
            let sql = format!("SELECT\n{}\nFROM {full}\n", names.join(",\n"));
            return Ok(Described { sql, columns: columns.iter().map(|c| (c.name.clone(), model_type(c, self.product))).collect(), key: Vec::new(), since: None });
        }
        let text = |r: &[Option<String>], i: usize| r.get(i).cloned().flatten().filter(|t| !t.is_empty());
        let first = &found[0];
        let place = [text(first, 0), text(first, 1), text(first, 2)];
        if found.iter().any(|r| (0..3).any(|i| text(r, i) != place[i])) {
            return Err(format!("{table} gibt es dort mehrfach. Gib das Schema und die genaue Schreibweise an, wie 'jssdb app quelle' sie zeigt"));
        }
        let [catalog, schema, name] = place;
        let name = name.unwrap_or_default();
        let within = schema.as_ref().or(catalog.as_ref().filter(|_| of_catalog));
        let full = within.map_or(String::new(), |w| format!("{}.", self.ident(w))) + &self.ident(&name);
        let column = |r: &Row| {
            let name = self.ident(&text(r, 3)?);
            // Its driver fails on these without saying why.
            let interval = self.product == Product::Oracle && text(r, 5).is_some_and(|t| t.starts_with("INTERVAL"));
            Some(if interval { format!("  TO_CHAR({name}) AS {name}") } else { format!("  {name}") })
        };
        let names: Vec<_> = found.iter().filter_map(column).collect();
        let sql = format!("SELECT\n{}\nFROM {full}\n", names.join(",\n"));
        let columns = self.columns_of(&sql)?.iter().map(|c| (c.name.clone(), model_type(c, self.product))).collect();
        let key = self.primary_key(catalog.as_deref(), schema.as_deref(), &name)?;
        Ok(Described { sql, columns, key, since: None })
    }

    fn headings(&mut self, sql: &str) -> Result<Vec<String>, (Option<usize>, String)> {
        Ok(self.columns_of(sql).map_err(|e| (None, e))?.into_iter().map(|c| c.name).collect())
    }

    fn ordered(&mut self, sql: &str, column: &str) -> Result<(), String> {
        let columns = self.columns_of(sql)?;
        // A missing column is told by whoever reads it.
        let Some(c) = columns.iter().find(|c| c.name == column) else { return Ok(()) };
        let number = matches!(c.kind, kind::DECIMAL | kind::NUMERIC | kind::FLOAT | kind::DECFLOAT);
        if number || model_type(c, self.product).is_some_and(|t| t != Type::TEXT && t != Type::BOOL) {
            return Ok(());
        }
        Err(format!("'neu_ab' geht nicht mit der Spalte \"{column}\", weil sie in der Quelle ein Text ist und anders sortiert wird. \
                     Wandle sie in der Abfrage in eine Zahl oder eine Zeit um"))
    }

    fn read(&mut self, sql: &str, columns: &[&str], from: Option<(&str, &str)>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String> {
        // The driver of Oracle rounds numbers without fixed digits, such as sums, to 15. Oracle itself does not.
        let rounded: Vec<Column> = match self.product {
            Product::Oracle => self.columns_of(sql)?.into_iter().filter(|c| c.kind == kind::FLOAT).collect(),
            _ => Vec::new(),
        };
        let names: Vec<_> = columns.iter().map(|c| {
            let name = self.ident(c);
            let exact = rounded.iter().any(|r| r.name == *c);
            if exact { format!("TO_CHAR(q.{name}, 'TM9', 'NLS_NUMERIC_CHARACTERS=''.,''') AS {name}") } else { format!("q.{name}") }
        }).collect();
        let mut all = format!("SELECT {} FROM (\n{}\n) q", names.join(", "), single(sql)?);
        if let Some((column, value)) = from {
            let column = self.ident(column);
            all += &format!(" WHERE q.{column} >= {} OR q.{column} IS NULL", literal(value, self.product));
        }
        let most = limit.map_or(0, |n| n as usize);
        let s = self.connection.query(&all, QUERY_SECONDS, most).map_err(message)?;
        let mut types = s.describe().map_err(message)?;
        for t in &mut types {
            if let Some(r) = rounded.iter().find(|r| r.name == t.name) {
                *t = r.clone();
            }
        }
        // Times are written so that their order as text is right, once zeros at the end are gone.
        let bare = |t: &str| if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.').to_string() } else { t.to_string() };
        let since = from.filter(|(_, v)| v.contains(' ')).and_then(|(c, v)| Some((columns.iter().position(|n| *n == c)?, bare(v))));
        s.read(if most > 0 { most } else { usize::MAX }, &mut |r| {
            let texts: Texts = r.into_iter().zip(&types).map(|(v, c)| v.map(|v| plain(v, c))).collect();
            let early = since.as_ref().is_some_and(|(at, first)| texts[*at].as_ref().is_some_and(|t| bare(t) < *first));
            if !early {
                row(texts);
            }
        }).map_err(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_have_a_driver_and_no_password() {
        for good in ["odbc:Driver={HDBODBC};ServerNode=db:30015;UID=leser", "odbc:DSN=erp", "odbc: driver = {a}}b} ; Server=x;"] {
            assert_eq!(check_address(good), Ok(()), "{good}");
        }
        for bad in ["odbc:", "odbc:Server=x", "odbc:Driver={x", "odbc:Driver={x}y;UID=a", "odbc:Driver=x;PWD=geheim", "odbc:DSN=x; Password={g}", "odbc:DSN"] {
            assert!(check_address(bad).is_err_and(|e| !e.contains("geheim")), "{bad}");
        }
        assert!(advice("odbc:Driver={HDBODBC};ServerNode=db").unwrap().contains("encrypt=TRUE"));
        assert_eq!(advice("odbc:Driver={ODBC Driver 18 for SQL Server};Server=db;Encrypt=yes"), None);
        assert!(advice("odbc:Driver={MariaDB Unicode};Server=db").unwrap().contains("FORCETLS=1"));
        assert!(advice("odbc:Driver={MariaDB Unicode};Server=db;FORCETLS=1").unwrap().contains("prüft aber nicht"));
        assert_eq!(advice("odbc:Driver={MariaDB Unicode};Server=db;FORCETLS=1;SSLVERIFY=1"), None);
        assert!(advice("odbc:Driver={MySQL ODBC 9.7 Unicode Driver};Server=db").unwrap().contains("SSLMODE="));
        assert!(advice("odbc:Driver={MySQL ODBC 9.7 Unicode Driver};Server=db;SSLMODE=REQUIRED").unwrap().contains("prüft aber nicht"));
        assert_eq!(advice("odbc:Driver={MySQL ODBC 9.7 Unicode Driver};Server=db;SSLMODE=VERIFY_IDENTITY"), None);
    }

    #[test]
    fn a_query_stays_a_single_one() {
        for good in ["SELECT 1;\n", "SELECT ')' AS a, [x)] FROM (SELECT 1) t -- )", "SELECT 'it''s (' /* ) */", "WITH a AS (SELECT 1) SELECT * FROM a"] {
            assert!(single(good).is_ok(), "{good}");
        }
        for bad in ["SELECT 1) q DELETE FROM t SELECT * FROM (SELECT 1", "SELECT 1; DELETE FROM t", "SELECT '\\') q DELETE FROM t --'", "SELECT 'a",
            "SELECT 1 /* /* */ ) q DELETE */", "SELECT 1 /*! ) q */", "SELECT (1", "SELECT 1 /*"] {
            assert!(single(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn values_are_made_equal() {
        let c = |kind| Column { name: "a".into(), kind, size: 10, digits: 2 };
        for (text, want) in [(".50", "0.5"), ("-.5", "-0.5"), ("1200", "1200"), ("12.00", "12"), ("3,25", "3.25"), (".00", "0")] {
            assert_eq!(plain(text.into(), &c(kind::DECIMAL)), want);
        }
        assert_eq!(plain("1.50E-130".into(), &c(kind::FLOAT)), "1.50E-130");
        assert_eq!(plain("\u{feff}<a/>".into(), &c(kind::XML)), "<a/>");
        assert_eq!(plain("2027-01-01 01:30:00.1234567 +02:00".into(), &c(kind::WITH_OFFSET)), "2026-12-31 23:30:00.123456");
        assert_eq!(plain("2027-01-01 01:30:00 -05:30".into(), &c(kind::WITH_OFFSET)), "2027-01-01 07:00:00");
        assert_eq!(literal("-5", Product::Other), "-5");
        assert_eq!(literal("2027-01-31", Product::Other), "{d '2027-01-31'}");
        assert_eq!(literal("2027-01-31 10:00:00.123456", Product::SqlServer), "{ts '2027-01-31 10:00:00.123'}");
        assert_eq!(literal("2027-01-31 10:00:00.123456", Product::Hana), "TO_TIMESTAMP('2027-01-31 10:00:00.123456')");
        assert!(single("SELECT * FROM \"_SYS_BIC\".\"a.b/CV_X\"(PLACEHOLDER.\"$$P_JAHR$$\" => '2027') WHERE \"X\" = 1").is_ok());
        assert!(!Product::of("HDB").is_own("_SYS_BIC") && Product::of("HDB").is_own("_SYS_REPO"));
        assert!(Product::of("DB2/LINUXX8664").is_own("SYSCAT") && !Product::of("DB2/LINUXX8664").is_own("DB2INST1"));
        assert!(Product::of("Oracle").is_own("AUDSYS") && !Product::of("Oracle").is_own("VERTRIEB"));
        assert_eq!(parts("\"a.b\".[c d]"), ["a.b", "c d"]);
    }
}
