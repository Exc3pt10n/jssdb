//! What a client can set and ask with SET, RESET and SHOW.

use super::wire::{Problem, Res, fail};
use std::collections::BTreeMap;
use std::time::Duration;

/// Drivers read the number to find out what they can use.
pub const VERSION: &str = "15.0";

/// The settings that are sent at the start and after each change.
const REPORTED: [&str; 14] = [
    "server_version", "server_encoding", "client_encoding", "application_name", "is_superuser", "session_authorization",
    "DateStyle", "IntervalStyle", "TimeZone", "integer_datetimes", "standard_conforming_strings",
    "in_hot_standby", "default_transaction_read_only", "search_path",
];

/// Drivers and tools set these on their own. They change nothing here.
const WITHOUT_EFFECT: [(&str, &str); 14] = [
    ("extra_float_digits", "1"),
    ("client_min_messages", "notice"),
    ("bytea_output", "hex"),
    ("lock_timeout", "0"),
    ("idle_in_transaction_session_timeout", "0"),
    ("idle_session_timeout", "0"),
    ("jit", "off"),
    ("row_security", "on"),
    ("synchronous_commit", "on"),
    ("search_path", "\"$user\", public"),
    ("application_name", ""),
    ("TimeZone", "UTC"),
    ("default_transaction_isolation", "repeatable read"),
    ("work_mem", "4MB"),
];

const FIXED: [(&str, &str); 16] = [
    ("server_version_num", "150000"),
    ("server_encoding", "UTF8"),
    ("client_encoding", "UTF8"),
    ("is_superuser", "off"),
    ("DateStyle", "ISO, MDY"),
    ("IntervalStyle", "postgres"),
    ("integer_datetimes", "on"),
    ("standard_conforming_strings", "on"),
    ("in_hot_standby", "off"),
    ("transaction_isolation", "repeatable read"),
    ("max_identifier_length", "63"),
    // pgJDBC wants to know it to list foreign keys.
    ("max_index_keys", "32"),
    // pgAdmin shows them for a database and a table.
    ("default_tablespace", ""),
    ("default_table_access_method", "heap"),
    ("lc_collate", "C"),
    ("lc_ctype", "C"),
];

/// Under names in lower case, with the usual spelling of each.
#[derive(Clone, Debug)]
pub struct Settings {
    values: BTreeMap<String, (String, String)>,
    defaults: BTreeMap<String, (String, String)>,
}

impl Settings {
    pub fn new(user: &str, writable: bool) -> Settings {
        let mut values = BTreeMap::new();
        let mut add = |name: &str, value: &str| values.insert(name.to_lowercase(), (name.to_string(), value.to_string()));
        FIXED.iter().chain(&WITHOUT_EFFECT).for_each(|(n, v)| drop(add(n, v)));
        add("server_version", &format!("{VERSION} (JSSDB {})", env!("CARGO_PKG_VERSION")));
        add("session_authorization", user);
        add("statement_timeout", "0");
        add("default_transaction_read_only", if writable { "off" } else { "on" });
        Settings { defaults: values.clone(), values }
    }

    /// What is now the start becomes what RESET goes back to.
    pub fn started(&mut self) {
        self.defaults = self.values.clone();
    }

    pub fn get(&self, name: &str) -> Res<(&str, &str)> {
        match self.values.get(name) {
            Some((name, value)) => Ok((name, value)),
            None => fail("42704", format!("unrecognized configuration parameter \"{name}\"")),
        }
    }

    pub fn all(&self) -> impl Iterator<Item = (&str, &str)> {
        self.values.values().map(|(name, value)| (name.as_str(), value.as_str()))
    }

    pub fn reported(&self) -> impl Iterator<Item = (&str, &str)> {
        REPORTED.iter().filter_map(|n| self.get(&n.to_lowercase()).ok())
    }

    /// The setting to tell the client about, if there is one.
    pub fn set(&mut self, name: &str, value: &str) -> Res<Option<(&str, &str)>> {
        let lower = value.to_lowercase();
        let on = || match lower.as_str() {
            "on" | "true" | "yes" | "1" => Ok("on"),
            "off" | "false" | "no" | "0" => Ok("off"),
            _ => fail("22023", format!("{name} needs on or off")),
        };
        let value = match name {
            // Every text is sent as UTF-8. SQL_ASCII means that the client takes what comes.
            "client_encoding" => match lower.replace(['-', '_', '\''], "").as_str() {
                "utf8" | "unicode" | "sqlascii" => "UTF8",
                _ => return Err(Problem::unsupported("encodings other than UTF8")),
            },
            "datestyle" => match lower.split(',').next().map(str::trim) {
                Some("iso") => "ISO, MDY",
                _ => return Err(Problem::unsupported("date styles other than ISO")),
            },
            "intervalstyle" => "postgres",
            "standard_conforming_strings" => match on()? {
                "on" => "on",
                _ => return Err(Problem::unsupported("backslashes as escapes in strings")),
            },
            "default_transaction_isolation" => match lower.as_str() {
                "read committed" | "read uncommitted" | "repeatable read" => "repeatable read",
                _ => return Err(Problem::unsupported("isolation levels above REPEATABLE READ")),
            },
            "default_transaction_read_only" => match on()? {
                "off" if self.defaults[name].1 == "on" => return fail("25006", "this server does not allow changes"),
                v => v,
            },
            "statement_timeout" => {
                milliseconds(&lower).ok_or_else(|| Problem::new("22023", "statement_timeout needs milliseconds, or a number with ms, s, min or h"))?;
                value
            }
            _ if WITHOUT_EFFECT.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)) => value,
            // Settings of extensions, which PostgreSQL accepts without knowing them.
            _ if name.contains('.') => value,
            _ => {
                self.get(name)?;
                return fail("55P02", format!("parameter \"{name}\" cannot be changed"));
            }
        };
        let entry = self.values.entry(name.into()).or_insert_with(|| (name.into(), String::new()));
        entry.1 = value.into();
        Ok(self.report(name))
    }

    fn report(&self, name: &str) -> Option<(&str, &str)> {
        self.reported().find(|(n, _)| n.eq_ignore_ascii_case(name))
    }

    pub fn reset(&mut self, name: &str) -> Res<Option<(&str, &str)>> {
        self.get(name)?;
        match self.defaults.get(name) {
            Some(d) => drop(self.values.insert(name.into(), d.clone())),
            None => drop(self.values.remove(name)),
        }
        Ok(self.report(name))
    }

    /// What RESET ALL goes back to.
    pub fn at_start(&self) -> Settings {
        Settings { values: self.defaults.clone(), defaults: self.defaults.clone() }
    }

    pub fn read_only(&self) -> bool {
        self.values["default_transaction_read_only"].1 == "on"
    }

    pub fn timeout(&self) -> Option<Duration> {
        milliseconds(&self.values["statement_timeout"].1.to_lowercase()).filter(|t| !t.is_zero())
    }
}

/// `100`, `5s`, `2 min`.
fn milliseconds(s: &str) -> Option<Duration> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let unit = match unit.trim() {
        "" | "ms" => 1,
        "s" => 1000,
        "min" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    // PostgreSQL has the same limit, a bit less than 25 days.
    n.parse::<u64>().ok()?.checked_mul(unit).filter(|ms| *ms <= i32::MAX as u64).map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_reset_and_report() {
        let mut s = Settings::new("me", true);
        assert_eq!(s.get("server_version").unwrap().1, format!("15.0 (JSSDB {})", env!("CARGO_PKG_VERSION")));
        assert_eq!(s.reported().count(), REPORTED.len());
        assert_eq!(s.set("timezone", "Europe/Berlin").unwrap(), Some(("TimeZone", "Europe/Berlin")));
        assert_eq!(s.set("extra_float_digits", "3").unwrap(), None);
        assert_eq!(s.set("client_encoding", "'utf-8'").unwrap(), Some(("client_encoding", "UTF8")));
        for (value, want) in [("0", None), ("250", Some(250)), ("5s", Some(5000)), ("2 min", Some(120_000))] {
            s.set("statement_timeout", value).unwrap();
            assert_eq!(s.timeout(), want.map(Duration::from_millis));
        }
        for (name, value, state) in [("client_encoding", "latin1", "0A000"), ("datestyle", "german", "0A000"), ("nonsense", "1", "42704"),
            ("standard_conforming_strings", "off", "0A000"), ("server_version", "16", "55P02"), ("statement_timeout", "-1", "22023"),
            ("statement_timeout", "99999999999999999999", "22023")] {
            assert_eq!(s.set(name, value).unwrap_err().state, state, "{name}");
        }
        s.set("a.b", "c").unwrap();
        assert_eq!(s.reset("timezone").unwrap(), Some(("TimeZone", "UTC")));
        s.reset("a.b").unwrap();
        assert!(s.get("a.b").is_err() && !s.read_only());
        s.set("default_transaction_read_only", "on").unwrap();
        assert!(s.read_only());
        s = s.at_start();
        assert!(!s.read_only() && s.timeout().is_none());
        assert_eq!(Settings::new("me", false).set("default_transaction_read_only", "off").unwrap_err().state, "25006");
    }
}
