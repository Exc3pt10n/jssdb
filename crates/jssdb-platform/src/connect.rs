//! Databases as sources. The model only names one. Its address and password belong to one computer
//! and never into Git: a test and a live server read from different databases, and nobody who
//! changes a model can have a password sent somewhere else.

use crate::cloud::{self, Cloud, is_cloud};
use crate::csv::{Bad, Format, value};
use crate::influx::{self, Influx};
use crate::log::{self, Log, Reader};
use crate::model::{Field, hint};
use crate::odbc::{self, Odbc};
use crate::postgres::Postgres;
use crate::protocol::note;
use crate::stream::{self, Stream};
use crate::users::{guarded, write_private};
use crate::yaml::{self, quote};
use aws_lc_rs::digest::{SHA256, digest};
use jssdb_types::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// In the folder `zugang`. Left out of backups, because it contains passwords as they are.
pub const FILE: &str = "quellen.yaml";

/// Whom to believe that they are the server.
#[derive(Clone, Debug, PartialEq)]
pub enum Trust {
    /// Whoever has a certificate that this computer trusts.
    System,
    /// Whoever has one from this authority, in PEM format.
    Authority(String),
    /// Everybody, and nothing is encrypted.
    Unencrypted,
}

impl Trust {
    /// What to say behind an address.
    pub fn shown(&self) -> &'static str {
        match self {
            Trust::System => "",
            Trust::Authority(_) => " (eigene Zertifizierungsstelle)",
            Trust::Unencrypted => " (unverschlüsselt)",
        }
    }
}

/// Where a source is and how to sign in. Has no `Debug`, so that no message shows the password.
#[derive(Clone, PartialEq)]
pub struct Access {
    /// Without the password.
    pub address: String,
    pub password: Option<String>,
    pub trust: Trust,
    /// How to show the secret, where there is more than one way; only for REST.
    pub sign: Option<String>,
    /// Whether the model may send something. A service might change something then; only for REST.
    pub sends: bool,
}

impl Access {
    /// What is there besides the secret, for people.
    pub fn shown(&self) -> String {
        let sign = self.sign.as_ref().map_or(String::new(), |s| format!(" (Anmeldung: {s})"));
        format!("{}{}{sign}{}", self.address, self.trust.shown(), if self.sends { " (darf senden)" } else { "" })
    }
}

pub struct Sources {
    dir: PathBuf,
}

impl Sources {
    pub fn of(project: &Path) -> Sources {
        Sources { dir: project.join("zugang") }
    }

    pub fn read(&self) -> Result<BTreeMap<String, Access>, String> {
        let file = self.dir.join(FILE);
        let failed = |m: String| format!("{}: {m}", file.display());
        let text = match fs::read_to_string(&file) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            text => text.map_err(|e| failed(e.to_string()))?,
        };
        let node = yaml::parse(&text).map_err(|(line, m)| failed(format!("Zeile {line}: {m}")))?;
        let mut out = BTreeMap::new();
        let yaml::Value::Map(entries) = node.value else { return Err(failed("keine Liste von Quellen".into())) };
        for (name, node) in entries {
            out.insert(name.clone(), access(node.value).ok_or_else(|| failed(format!("die Angaben zu '{name}' sind unvollständig")))?);
        }
        Ok(out)
    }

    /// `who` changes them, which goes into the protocol first.
    pub fn change<T>(&self, who: &str, f: impl FnOnce(&mut BTreeMap<String, Access>) -> Result<T, String>) -> Result<T, String> {
        guarded(&self.dir, || {
            let mut all = self.read()?;
            let before = all.clone();
            let done = f(&mut all)?;
            for (name, a) in &all {
                let what = match before.get(name) {
                    None => "eingerichtet",
                    Some(b) if b == a => continue,
                    Some(_) => "geändert",
                };
                note(&self.dir, who, "daten", &format!("Quelle '{name}' {what}: {}", a.shown()))?;
            }
            for name in before.keys().filter(|n| !all.contains_key(*n)) {
                note(&self.dir, who, "daten", &format!("Quelle '{name}' gelöscht"))?;
            }
            let mut text = String::from("# Geschrieben von 'jssdb app quelle'. Enthält Passwörter und gehört nicht in Git.\n{\n");
            for (name, a) in &all {
                text.push_str(&format!("  \"{name}\": {{adresse: {}", quote(&a.address)));
                if let Some(p) = &a.password {
                    text.push_str(&format!(", passwort: {}", quote(p)));
                }
                match &a.trust {
                    Trust::System => {}
                    Trust::Authority(pem) => text.push_str(&format!(", zertifikat: {}", quote(pem))),
                    Trust::Unencrypted => text.push_str(", verschluesselt: nein"),
                }
                if let Some(s) = &a.sign {
                    text.push_str(&format!(", anmeldung: {}", quote(s)));
                }
                if a.sends {
                    text.push_str(", senden: ja");
                }
                text.push_str("},\n");
            }
            text.push_str("}\n");
            write_private(&self.dir, FILE, &text)?;
            Ok(done)
        })
    }
}

fn access(v: yaml::Value) -> Option<Access> {
    let yaml::Value::Map(entries) = v else { return None };
    let (mut address, mut password, mut trust, mut sign, mut sends) = (None, None, Trust::System, None, false);
    for (key, node) in entries {
        let yaml::Value::Text(text) = node.value else { return None };
        match key.as_str() {
            "adresse" => address = Some(text),
            "passwort" => password = Some(text),
            "zertifikat" => trust = Trust::Authority(text),
            "anmeldung" => sign = Some(text),
            "senden" if text == "ja" => sends = true,
            "verschluesselt" if text == "nein" => trust = Trust::Unencrypted,
            _ => return None,
        }
    }
    Some(Access { address: address?, password, trust, sign, sends })
}

/// A table of a source, as its catalog describes it.
pub struct Described {
    /// A query for all of it.
    pub sql: String,
    /// Headings, with the type if there is one here that fits.
    pub columns: Vec<(String, Option<crate::model::Type>)>,
    /// Headings of the primary key.
    pub key: Vec<String>,
    /// If rows are only ever added: the heading of their time, and how many minutes late they may come.
    pub since: Option<(String, u32)>,
}

/// A row as text, in the way that `Format::default()` describes. `None` is NULL.
pub type Texts = Vec<Option<String>>;

/// What a kind of database must be able to do. All that is read over one connection belongs to one
/// moment, so that orders fit their customers.
pub trait Connection {
    /// Tables and views with their estimated numbers of rows, if those are known.
    fn tables(&mut self) -> Result<Vec<(String, Option<u64>)>, String>;
    fn describe(&mut self, table: &str) -> Result<Described, String>;
    /// The headings of a query. An error comes with the line in the query, if it is known. Empty if only
    /// reading tells; then `read` refuses columns that are missing.
    fn headings(&mut self, sql: &str) -> Result<Vec<String>, (Option<usize>, String)>;
    /// Refuses a column that the database does not compare as numbers or times, such as a text with
    /// numbers in it, where '10' comes before '9'.
    fn ordered(&mut self, sql: &str, column: &str) -> Result<(), String>;
    /// Read these columns, and only rows in which the column `from.0` is not below `from.1` or is empty.
    fn read(&mut self, sql: &str, columns: &[&str], from: Option<(&str, &str)>, limit: Option<u32>, row: &mut dyn FnMut(Texts)) -> Result<(), String>;
}

/// The kinds of databases, told by the beginning of the address.
pub fn connect(a: &Access) -> Result<Box<dyn Connection>, String> {
    match &a.address {
        p if is_postgres(p) => Ok(Box::new(Postgres::connect(a)?)),
        o if o.starts_with(odbc::PREFIX) => Ok(Box::new(Odbc::connect(a)?)),
        i if i.starts_with(influx::PREFIX) => Ok(Box::new(Influx::connect(a)?)),
        _ => Err(UNKNOWN.into()),
    }
}

/// Whether an address can be one, before anybody is asked for a password.
pub fn check_address(address: &str) -> Result<(), String> {
    match address {
        p if is_postgres(p) => crate::postgres::check_address(p),
        o if o.starts_with(odbc::PREFIX) => odbc::check_address(o),
        i if i.starts_with(influx::PREFIX) => influx::check_address(i),
        s if stream::is_stream(s) => stream::check_address(s),
        c if is_cloud(c) => cloud::check_address(c),
        _ => Err(UNKNOWN.into()),
    }
}

const UNKNOWN: &str = "die Adresse muss so aussehen: postgresql://NUTZER@SERVER:5432/DATENBANK. \
    Für andere Datenbanken, über deren ODBC-Treiber: \"odbc:Driver={NAME};Server=SERVER;UID=NUTZER\". Für InfluxDB: influxdb:https://SERVER:8086/DATENBANK. Für Ströme: kafka://NUTZER@SERVER:9092 oder mqtt://NUTZER@SERVER:8883. Für REST-Schnittstellen: rest:https://SERVER/PFAD. \
    Für Dateien in der Cloud: s3://SCHLUESSEL@SERVER/BUCKET oder azure://KONTO@KONTO.blob.core.windows.net/CONTAINER";

pub fn is_postgres(address: &str) -> bool {
    ["postgresql://", "postgres://"].iter().any(|p| address.starts_with(p))
}

const FILES: &str = "die Quelle '{}' ist ein Speicher für Dateien. Die Tabelle braucht 'datei', etwa umsatz/*.csv";

/// The connections of one run. Each is opened when the first table needs it.
pub struct Links {
    project: PathBuf,
    sources: Sources,
    open: BTreeMap<String, Box<dyn Connection>>,
    streams: BTreeMap<String, Box<dyn Stream>>,
    clouds: BTreeMap<String, Cloud>,
    logs: BTreeMap<String, Box<dyn Log>>,
    /// Nothing will be stored, so nothing may change in a source.
    look: bool,
}

impl Links {
    pub fn of(project: &Path) -> Links {
        Links { project: project.into(), sources: Sources::of(project), open: BTreeMap::new(), streams: BTreeMap::new(), clouds: BTreeMap::new(), logs: BTreeMap::new(), look: false }
    }

    /// For a preview.
    pub fn looking(self) -> Links {
        Links { look: true, ..self }
    }

    pub fn is_looking(&self) -> bool {
        self.look
    }

    /// The log of a source. `readers` are all tables that follow it, also those that are not loaded now.
    pub fn log(&mut self, name: &str, readers: impl FnOnce() -> Vec<Reader>) -> Result<&mut dyn Log, String> {
        if !self.logs.contains_key(name) {
            let access = self.access(name)?;
            let new = log::connect(&access, &self.project, name, readers(), self.look).map_err(|e| format!("Quelle '{name}': {e}"))?;
            self.logs.insert(name.into(), new);
        }
        self.logs.get_mut(name).map(|c| &mut **c as _).ok_or_else(|| name.to_string())
    }

    pub fn access(&self, name: &str) -> Result<Access, String> {
        let all = self.sources.read()?;
        all.get(name).cloned().ok_or_else(|| {
            let hint = hint(name, all.keys().map(String::as_str));
            format!("die Quelle '{name}' ist auf diesem Rechner nicht eingerichtet{hint} \
                     Einrichten: jssdb app quelle PROJEKT {name} ADRESSE, etwa postgresql://NUTZER@SERVER:5432/DATENBANK, {}, {}, {} oder {}", influx::EXAMPLE, crate::kafka::EXAMPLE, crate::mqtt::EXAMPLE, cloud::EXAMPLE)
        })
    }

    pub fn stream(&mut self, name: &str) -> Result<&mut dyn Stream, String> {
        if !self.streams.contains_key(name) {
            let access = self.access(name)?;
            if is_cloud(&access.address) {
                return Err(FILES.replace("{}", name));
            }
            if !stream::is_stream(&access.address) {
                return Err(format!("die Quelle '{name}' ist eine Datenbank. Die Tabelle braucht 'abfrage'"));
            }
            let new = stream::connect(&access, &self.project, name).map_err(|e| format!("Quelle '{name}': {e}"))?;
            self.streams.insert(name.into(), new);
        }
        self.streams.get_mut(name).map(|c| &mut **c as _).ok_or_else(|| name.to_string())
    }

    pub fn cloud(&mut self, name: &str) -> Result<&Cloud, String> {
        if !self.clouds.contains_key(name) {
            let access = self.access(name)?;
            if !is_cloud(&access.address) {
                let instead = if stream::is_stream(&access.address) { "'thema' oder 'entitaet'" } else { "'abfrage'" };
                return Err(format!("die Quelle '{name}' ist kein Speicher für Dateien. Die Tabelle braucht {instead} statt 'datei'"));
            }
            let new = Cloud::connect(&access).map_err(|e| format!("Quelle '{name}': {e}"))?;
            self.clouds.insert(name.into(), new);
        }
        self.clouds.get(name).ok_or_else(|| name.to_string())
    }

    pub fn get(&mut self, name: &str) -> Result<&mut dyn Connection, String> {
        if !self.open.contains_key(name) {
            let access = self.access(name)?;
            if stream::is_stream(&access.address) {
                let (what, word) = match &access.address {
                    a if a.starts_with(crate::rest::PREFIX) => ("eine REST-Schnittstelle", "abruf"),
                    a if a.starts_with(crate::odata::PREFIX) => ("ein Dienst mit OData", "entitaet"),
                    _ => ("ein Strom von Nachrichten", "thema"),
                };
                return Err(format!("die Quelle '{name}' ist {what}. Die Tabelle braucht '{word}' statt 'abfrage'"));
            }
            if is_cloud(&access.address) {
                return Err(FILES.replace("{}", name));
            }
            let new = connect(&access).map_err(|e| format!("Quelle '{name}': {e}"))?;
            self.open.insert(name.into(), new);
        }
        self.open.get_mut(name).map(|c| &mut **c as _).ok_or_else(|| name.to_string())
    }
}

/// What a query yielded besides the rows that fit.
#[derive(Default)]
pub struct Sent {
    pub bad: Vec<Bad>,
    /// How many rows the source sent, and a sum of the hashes of what it sent, which does not depend on their order.
    pub rows: usize,
    pub sum: u128,
    /// The hashes themselves, if there are not more than `HASHES`.
    pub hashes: Vec<u128>,
}

/// So many rows are told apart from others by their sorted hashes, more of them by their sum, which takes no memory.
pub const HASHES: usize = 1 << 22;

/// The value of a field. Here NULL and an empty text are told apart, other than in files.
pub fn cell(f: &Field, text: Option<&str>, line: usize, format: &Format) -> Result<Value, Bad> {
    match text {
        None => Ok(Value::Null),
        Some(t) if f.ty == crate::model::Type::TEXT => Ok(Value::Utf8(t.into())),
        Some(t) => value(t, f.ty, format).ok_or_else(|| Bad {
            line,
            column: f.heading.clone(),
            value: t.into(),
            reason: format!("ist kein Wert vom Typ {}", f.ty.name()),
        }),
    }
}

/// A hash that can be added up. With a simple one the sum stays the same if two rows swap their values.
fn mixed(bytes: &[u8]) -> u128 {
    let all = digest(&SHA256, bytes);
    all.as_ref().first_chunk().map_or(0, |b| u128::from_le_bytes(*b))
}

/// Read the columns of a table and pass on each row that fits. The error names the file with the query.
pub fn rows(
    c: &mut dyn Connection, (file, sql): &(String, String), fields: &[Field], from: Option<(&str, &str)>, hash: impl Fn(&[u8]) -> u128,
    each: &mut dyn FnMut(Vec<Value>) -> Result<(), String>,
) -> Result<Sent, String> {
    let found = c.headings(sql).map_err(|(line, e)| match line {
        Some(line) => format!("{file}:{line}: {e}"),
        None => format!("{file}: {e}"),
    })?;
    for f in fields.iter().filter(|_| !found.is_empty()) {
        match found.iter().filter(|h| **h == f.heading).count() {
            1 => {}
            0 => {
                let hint = hint(&f.heading, found.iter().map(String::as_str));
                return Err(format!("{file}: die Spalte \"{}\" fehlt im Ergebnis{hint} Vorhanden sind: {}", f.heading, found.join(", ")));
            }
            _ => return Err(format!("{file}: die Spalte \"{}\" kommt im Ergebnis mehrfach vor", f.heading)),
        }
    }
    let headings: Vec<&str> = fields.iter().map(|f| f.heading.as_str()).collect();
    let (mut out, format) = (Sent::default(), Format::default());
    let mut failed = None;
    c.read(sql, &headings, from, None, &mut |texts| {
        if failed.is_some() {
            return;
        }
        let text = format!("{texts:?}");
        (out.rows, out.sum) = (out.rows + 1, out.sum.wrapping_add(mixed(text.as_bytes())));
        match out.rows {
            0..=HASHES => out.hashes.push(hash(text.as_bytes())),
            _ => out.hashes = Vec::new(),
        }
        match fields.iter().zip(&texts).map(|(f, t)| cell(f, t.as_deref(), out.rows, &format)).collect() {
            Ok(row) => failed = each(row).err(),
            Err(bad) => out.bad.push(bad),
        }
    })
    .map_err(|e| format!("{file}: {e}"))?;
    match failed {
        Some(e) => Err(format!("{file}: {e}")),
        None => Ok(out),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sum_of_rows_notices_swapped_values() {
        let sum = |rows: [(u32, u32); 2], of: fn(&[u8]) -> u128| rows.iter().fold(0u128, |sum, (id, v)| sum.wrapping_add(of(format!("{:?}", [Some(id.to_string()), Some(v.to_string())]).as_bytes())));
        let (one, other) = ([(237796, 6), (3269954, 9)], [(237796, 9), (3269954, 6)]);
        // FNV-1a did not.
        let simple = |b: &[u8]| crate::build::hash_on(crate::build::FIRST, b);
        assert_eq!(sum(one, simple), sum(other, simple));
        assert_ne!(sum(one, mixed), sum(other, mixed));
    }
}
