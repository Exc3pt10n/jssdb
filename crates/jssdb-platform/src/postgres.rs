//! PostgreSQL as a source, read-only and in one transaction.

use crate::connect::{Access, Connection, Described, Texts, Trust};
use crate::model::Type;
use crate::tls::client;
use jssdb_types::Meaning;
use postgres::config::{Host, SslMode};
use postgres::error::ErrorPosition;
use postgres::types::{Kind, Type as Native};
use postgres::{Client, Config, Error, NoTls, Statement};
use std::io::{BufRead, BufReader};
use std::time::Duration;
use tokio_postgres_rustls::MakeRustlsConnect;

pub mod log;

pub struct Postgres(Client);

/// Holds until the connection is closed, which ends the transaction too. A table that somebody
/// has locked must not stop all later runs.
const BEGIN: &str = "\
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL DateStyle = 'ISO, YMD'; SET LOCAL TimeZone = 'UTC'; SET LOCAL extra_float_digits = 1;
SET LOCAL lock_timeout = '1min'; SET LOCAL statement_timeout = '1h'; SET LOCAL idle_in_transaction_session_timeout = 0";

fn message(e: &Error) -> String {
    let Some(d) = e.as_db_error() else {
        // The reason, such as a wrong certificate, is only in the source.
        let mut text = e.to_string();
        let mut next = std::error::Error::source(e);
        while let Some(s) = next {
            if !text.contains(&s.to_string()) {
                text = format!("{text}: {s}");
            }
            next = s.source();
        }
        return text;
    };
    let more = [d.detail(), d.hint()].into_iter().flatten().map(|m| format!(". {m}"));
    format!("die Datenbank meldet: {}{}", d.message(), more.collect::<String>())
}

fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The address with what must be in it. Everything about encryption is decided elsewhere.
fn config(address: &str) -> Result<(Config, bool), String> {
    let wrong = |what: &str| format!("die Adresse muss so aussehen: postgresql://NUTZER@SERVER:5432/DATENBANK. {what}");
    let config: Config = address.parse().map_err(|e| wrong(&message(&e)))?;
    if config.get_password().is_some() {
        return Err("das Passwort gehört nicht in die Adresse, sonst steht es im Verlauf der Befehle. Der Befehl fragt danach".into());
    }
    let [Host::Tcp(host)] = config.get_hosts() else { return Err(wrong("Es fehlt genau ein Server")) };
    // A folder with a socket, which only some systems take for one.
    if host.contains('/') {
        return Err(wrong("Es fehlt genau ein Server"));
    }
    if !config.get_hostaddrs().is_empty() {
        return Err(wrong("'hostaddr' geht hier nicht"));
    }
    if config.get_user().is_none_or(str::is_empty) || config.get_dbname().is_none_or(str::is_empty) {
        return Err(wrong("Es fehlt der Nutzer oder die Datenbank"));
    }
    let local = ["localhost", "127.0.0.1", "::1", "[::1]"].contains(&host.as_str());
    Ok((config, local))
}

pub fn check_address(address: &str) -> Result<(), String> {
    config(address).map(|_| ())
}

impl Postgres {
    pub fn connect(a: &Access) -> Result<Postgres, String> {
        let mut client = sign_in(a)?;
        client.batch_execute(BEGIN).map_err(|e| message(&e))?;
        Ok(Postgres(client))
    }
}

fn sign_in(a: &Access) -> Result<Client, String> {
    let (mut config, local) = config(&a.address)?;
    config.application_name("jssdb").connect_timeout(Duration::from_secs(15));
    config.keepalives_idle(Duration::from_secs(60)).tcp_user_timeout(Duration::from_secs(120));
    if let Some(p) = &a.password {
        config.password(p);
    }
    let authority = match &a.trust {
        Trust::Authority(pem) => Some(pem.as_bytes()),
        _ => None,
    };
    // On the own computer there is nobody in between.
    let done = if a.trust == Trust::Unencrypted || local && authority.is_none() {
        config.ssl_mode(SslMode::Disable).connect(NoTls)
    } else {
        config.ssl_mode(SslMode::Require).connect(MakeRustlsConnect::new(client(authority)?))
    };
    done.map_err(|e| message(&e))
}

/// Ready to stand within another query.
fn inner(sql: &str) -> &str {
    sql.trim_end().trim_end_matches(';')
}

/// `COPY` writes these characters with a backslash, and NULL as `\N`.
fn unescape(field: &str) -> Option<String> {
    if field == "\\N" {
        return None;
    }
    let mut out = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next() {
                Some('b') => '\u{8}',
                Some('f') => '\u{c}',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('v') => '\u{b}',
                Some(c) => c,
                None => '\\',
            },
            c => c,
        });
    }
    Some(out)
}

/// The type below all domains.
fn base(mut ty: &Native) -> &Native {
    while let Kind::Domain(of) = ty.kind() {
        ty = of;
    }
    ty
}

/// A value as `csv::value` reads it.
fn plain(text: String, ty: &Native) -> String {
    match *ty {
        Native::BOOL => if text == "t" { "true" } else { "false" }.into(),
        // The time zone is always UTC.
        Native::TIMESTAMPTZ => text.strip_suffix("+00").map_or(text.clone(), str::to_string),
        // A whole number is one, however many places the column has.
        Native::NUMERIC if text.contains('.') => text.trim_end_matches('0').trim_end_matches('.').into(),
        // Filled up with blanks that have no meaning.
        Native::BPCHAR => text.trim_end_matches(' ').into(),
        _ => text,
    }
}

/// The type of a column in a model, from its name in the catalog.
fn model_type(name: &str) -> Option<Type> {
    let time = Type { ty: Type::INTEGER.ty, meaning: Meaning::Timestamp };
    Some(match name {
        "smallint" | "integer" | "bigint" => Type::INTEGER,
        "real" | "double precision" => Type::FLOAT,
        "boolean" => Type::BOOL,
        "date" => Type::DATE,
        n if n.starts_with("timestamp") => time,
        // Without a scale the values have to tell.
        "numeric" => return None,
        n if n.starts_with("numeric(") => {
            let scale = n.strip_prefix("numeric(")?.strip_suffix(')')?.split_once(',')?.1.parse().ok()?;
            match scale {
                0 => Type::INTEGER,
                1..=9 => Type::decimal(scale),
                _ => return None,
            }
        }
        _ => Type::TEXT,
    })
}

impl Connection for Postgres {
    fn tables(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        let sql = "SELECT format('%I.%I', n.nspname, c.relname), c.reltuples::bigint
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
            WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition AND n.nspname !~ '^pg_' AND n.nspname <> 'information_schema'
              AND has_schema_privilege(n.oid, 'USAGE') AND has_any_column_privilege(c.oid, 'SELECT')
            ORDER BY 1";
        let rows = self.0.query(sql, &[]).map_err(|e| message(&e))?;
        // Zero or less also means that nobody has counted yet, and views are never counted.
        let count = |n: i64| u64::try_from(n).ok().filter(|n| *n > 0);
        Ok(rows.iter().map(|r| (r.get(0), count(r.get(1)))).collect())
    }

    fn describe(&mut self, table: &str) -> Result<Described, String> {
        let sql = "SELECT format('%I.%I', n.nspname, c.relname), c.oid
            FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.oid = to_regclass($1)";
        let row = self.0.query_opt(sql, &[&table]).map_err(|e| message(&e))?;
        let row = row.ok_or_else(|| format!("die Tabelle {table} gibt es dort nicht"))?;
        let (name, oid): (String, u32) = (row.get(0), row.get(1));
        // Of a domain, the type below it.
        let sql = "SELECT a.attname::text, CASE WHEN t.typtype = 'd' THEN format_type(t.typbasetype, t.typtypmod) ELSE format_type(a.atttypid, a.atttypmod) END,
              coalesce(a.attnum = ANY (i.indkey), false)
            FROM pg_attribute a JOIN pg_type t ON t.oid = a.atttypid LEFT JOIN pg_index i ON i.indrelid = a.attrelid AND i.indisprimary
            WHERE a.attrelid = $1 AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum";
        let rows = self.0.query(sql, &[&oid]).map_err(|e| message(&e))?;
        let columns: Vec<(String, Option<Type>)> = rows.iter().map(|r| (r.get(0), model_type(r.get(1)))).collect();
        let key = rows.iter().filter(|r| r.get(2)).map(|r| r.get(0)).collect();
        let list: Vec<_> = columns.iter().map(|(n, _)| format!("  {}", ident(n))).collect();
        Ok(Described { sql: format!("SELECT\n{}\nFROM {name}\n", list.join(",\n")), columns, key, since: None })
    }

    fn headings(&mut self, sql: &str) -> Result<Vec<String>, (Option<usize>, String)> {
        let line = |e: &Error| match e.as_db_error()?.position()? {
            ErrorPosition::Original(at) => Some(1 + sql.chars().take(*at as usize - 1).filter(|c| *c == '\n').count()),
            ErrorPosition::Internal { .. } => None,
        };
        // Refuses more than one statement, so nothing can follow the query.
        let s = self.0.prepare(sql).map_err(|e| (line(&e), message(&e)))?;
        if s.columns().is_empty() {
            return Err((None, "das ist keine Abfrage mit Spalten".into()));
        }
        Ok(s.columns().iter().map(|c| c.name().to_string()).collect())
    }

    fn ordered(&mut self, sql: &str, column: &str) -> Result<(), String> {
        let s = self.0.prepare(sql).map_err(|e| message(&e))?;
        let good = [
            Native::INT2, Native::INT4, Native::INT8, Native::NUMERIC, Native::FLOAT4, Native::FLOAT8,
            Native::DATE, Native::TIMESTAMP, Native::TIMESTAMPTZ,
        ];
        // A missing column is told by whoever reads it.
        match s.columns().iter().find(|c| c.name() == column) {
            Some(c) if !good.contains(base(c.type_())) => Err(format!(
                "'neu_ab' geht nicht mit der Spalte \"{column}\", weil sie in der Quelle vom Typ {} ist und anders sortiert wird. \
                 Wandle sie in der Abfrage um, etwa mit CAST({} AS bigint)", c.type_().name(), ident(column))),
            _ => Ok(()),
        }
    }

    fn read(&mut self, sql: &str, columns: &[&str], from: Option<(&str, &str)>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String> {
        let names: Vec<_> = columns.iter().map(|c| format!("q.{}", ident(c))).collect();
        let mut all = format!("SELECT {} FROM (\n{}\n) AS q", names.join(", "), inner(sql));
        if let Some((column, value)) = from {
            let column = ident(column);
            // The text takes on the type of the column. It is a number or a time and needs no escaping.
            all += &format!(" WHERE q.{column} >= '{value}' OR q.{column} IS NULL");
        }
        if let Some(n) = limit {
            all += &format!(" LIMIT {n}");
        }
        let s: Statement = self.0.prepare(&all).map_err(|e| message(&e))?;
        let types: Vec<Native> = s.columns().iter().map(|c| base(c.type_()).clone()).collect();
        let mut lines = BufReader::with_capacity(1 << 16, self.0.copy_out(&format!("COPY ({all}) TO STDOUT")).map_err(|e| message(&e))?);
        let mut line = String::new();
        let lost = |e: std::io::Error| match e.get_ref().and_then(|e| e.downcast_ref::<Error>()) {
            Some(e) => message(e),
            None => e.to_string(),
        };
        while lines.read_line(&mut line).map_err(lost)? > 0 {
            let fields = line.trim_end_matches('\n').split('\t');
            row(fields.zip(&types).map(|(f, ty)| unescape(f).map(|t| plain(t, ty))).collect());
            line.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_complete_and_without_password() {
        for good in ["postgresql://leser@db.firma.de/erp", "postgres://leser@10.0.0.7:5433/erp", "postgresql://leser@db/erp?options=-csearch_path%3Dx"] {
            assert!(config(good).is_ok_and(|c| !c.1), "{good}");
        }
        assert!(config("postgresql://leser@localhost/erp").unwrap().1);
        for bad in ["postgresql://leser:geheim@db/erp", "postgresql://db/erp", "postgresql://leser@db", "postgresql://leser@a,b/erp",
            "postgresql://leser@localhost/erp?hostaddr=10.0.0.7", "postgresql://leser@%2Ftmp/erp"] {
            assert!(config(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn copied_text_is_read_back() {
        assert_eq!(unescape("\\N"), None);
        assert_eq!(unescape("").unwrap(), "");
        assert_eq!(unescape("a\\tb\\\\N\\n\\r").unwrap(), "a\tb\\N\n\r");
    }
}
