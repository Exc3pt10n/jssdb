//! Active Directory over LDAPS. An account that may only read finds people and their groups, and
//! the directory itself checks their passwords.

use crate::company::{Company, Entries, Failed, Found, name_here};
use crate::tls::client;
use ldap3::{LdapConn, LdapConnSettings, LdapError, Scope, SearchEntry, ldap_escape};
use rustls::ClientConfig;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// For each step. Whoever signs in waits for it.
const PATIENCE: Duration = Duration::from_secs(5);
/// A bit of `userAccountControl`.
const DISABLED: i64 = 2;
/// From the first day of 1601 to that of 1970, in seconds.
const TO_1970: u64 = 11_644_473_600;
/// The account or the password is wrong.
const INVALID: u32 = 49;
const BUSY: u32 = 51;
const UNAVAILABLE: u32 = 52;
/// Active Directory allows no longer ones.
const MAX_PASSWORD: usize = 256;

#[derive(Clone, Debug)]
pub struct Directory {
    /// The next one is asked if one does not answer.
    servers: Vec<String>,
    /// Where people and groups are searched.
    pub base: String,
    /// Who searches.
    account: String,
    /// The attribute that people are called by here.
    name: String,
    /// The authority of the company, if this computer does not trust it.
    pub authority: Option<PathBuf>,
}

fn down(e: impl std::fmt::Display) -> Failed {
    Failed::Down(e.to_string())
}

/// All values of an attribute. Bytes that happen to be text are among the texts.
fn values<'a>(e: &'a SearchEntry, name: &'a str) -> impl Iterator<Item = &'a [u8]> {
    let same = move |n: &&String| n.eq_ignore_ascii_case(name);
    let texts = e.attrs.keys().find(same).into_iter().flat_map(|k| e.attrs[k].iter().map(String::as_bytes));
    texts.chain(e.bin_attrs.keys().find(same).into_iter().flat_map(|k| e.bin_attrs[k].iter().map(Vec::as_slice)))
}

fn text(e: &SearchEntry, name: &str) -> Option<String> {
    values(e, name).next().and_then(|v| String::from_utf8(v.into()).ok())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes in a filter, from `hex`.
fn escaped(hex: &str) -> String {
    hex.as_bytes().chunks(2).map(|c| format!("\\{}", String::from_utf8_lossy(c))).collect()
}

/// Whether an account may sign in at `now`, in seconds since 1970.
fn is_open(control: i64, expires: u64, now: u64) -> bool {
    // Tenths of microseconds since 1601. Both 0 and the largest number stand for never.
    let expired = expires != 0 && expires < i64::MAX as u64 && expires / 10_000_000 <= now + TO_1970;
    control & DISABLED == 0 && !expired
}

impl Directory {
    pub fn read(e: &mut Entries, dir: &Path) -> Result<Directory, String> {
        let servers = e.texts("server")?;
        if servers.is_empty() {
            return Err("die Angabe 'server' fehlt".into());
        }
        let is_server = |s: &str| {
            let (host, port) = s.split_once(':').unwrap_or((s, "636"));
            !host.is_empty() && host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) && port.parse::<u16>().is_ok()
        };
        if let Some(s) = servers.iter().find(|s| !is_server(s)) {
            return Err(format!("'{s}' ist kein Name eines Servers wie dc1.firma.local oder dc1.firma.local:636. Die Verbindung ist immer verschlüsselt (LDAPS)"));
        }
        let name = e.text("name")?.unwrap_or("sAMAccountName".into());
        if !["samaccountname", "userprincipalname"].contains(&name.to_lowercase().as_str()) {
            return Err(format!("'name: {name}' geht nicht. Möglich sind sAMAccountName und userPrincipalName, die im Verzeichnis nur einmal vorkommen"));
        }
        Ok(Directory { servers, base: e.needed("basis")?, account: e.needed("konto")?, name, authority: e.text("ca")?.map(|f| dir.join(f)) })
    }

    fn config(&self) -> Result<Arc<ClientConfig>, String> {
        let pem = self.authority.as_ref().map(|f| fs::read(f).map_err(|e| format!("{}: {e}", f.display()))).transpose()?;
        Ok(Arc::new(client(pem.as_deref())?))
    }

    /// A connection of the account that may search.
    fn connect(&self, secret: &str) -> Result<LdapConn, Failed> {
        let config = self.config().map_err(Failed::Unknown)?;
        let mut problems = Vec::new();
        for server in &self.servers {
            let settings = LdapConnSettings::new().set_conn_timeout(PATIENCE).set_config(config.clone());
            let bound = LdapConn::with_settings(settings, &format!("ldaps://{server}")).and_then(|mut c| {
                c.with_timeout(PATIENCE).simple_bind(&self.account, secret)?.success()?;
                Ok(c)
            });
            match bound {
                Ok(c) => return Ok(c),
                // Asking others too could lock the account.
                Err(LdapError::LdapResult { result }) if result.rc == INVALID => {
                    return Err(Failed::Down(format!("{server} nimmt Name oder Passwort des Kontos '{}' nicht an", self.account)));
                }
                Err(e) => problems.push(format!("{server}: {e}")),
            }
        }
        Err(Failed::Down(problems.join("; ")))
    }

    fn search(&self, c: &mut LdapConn, base: &str, scope: Scope, filter: &str, attributes: &[&str]) -> Result<Vec<SearchEntry>, Failed> {
        let (found, _) = c.with_timeout(PATIENCE).search(base, scope, filter, attributes).and_then(|r| r.success()).map_err(down)?;
        // Other parts of the directory are named, too. People there are not from here.
        Ok(found.into_iter().filter(|e| !e.is_ref() && !e.is_intermediate()).map(SearchEntry::construct).collect())
    }

    /// The only person that fits, with what the file calls their groups. The first text is their place in the directory.
    fn person(&self, c: &mut LdapConn, groups: &[&str], filter: &str) -> Result<(String, Found), Failed> {
        let filter = format!("(&(objectCategory=person)(objectClass=user){filter})");
        let wanted = [self.name.as_str(), "objectGUID", "userAccountControl", "accountExpires", "pwdLastSet"];
        let mut all = self.search(c, &self.base, Scope::Subtree, &filter, &wanted)?;
        let (Some(e), true) = (all.pop(), all.is_empty()) else { return Err(Failed::Refused("das Konto gibt es nicht".into())) };
        let unreadable = |what: &str| Failed::Unknown(format!("das Konto '{}' darf bei {} das Feld {what} nicht lesen", self.account, e.dn));
        let control = text(&e, "userAccountControl").and_then(|t| t.parse().ok()).ok_or_else(|| unreadable("userAccountControl"))?;
        let expires = text(&e, "accountExpires").and_then(|t| t.parse().ok()).unwrap_or(0);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(down)?.as_secs();
        if !is_open(control, expires, now) {
            return Err(Failed::Refused("das Konto ist im Firmenverzeichnis gesperrt oder abgelaufen".into()));
        }
        let id = hex(values(&e, "objectGUID").next().ok_or_else(|| unreadable("objectGUID"))?);
        let name = name_here(&text(&e, &self.name).ok_or_else(|| unreadable(&self.name))?)?;
        let stamp = text(&e, "pwdLastSet").ok_or_else(|| unreadable("pwdLastSet"))?;
        // The directory works them out itself, also for groups within groups.
        let own = self.search(c, &e.dn, Scope::Base, "(objectClass=*)", &["tokenGroups"])?;
        let own: Vec<&[u8]> = own.iter().flat_map(|o| values(o, "tokenGroups")).collect();
        let groups = self.groups(c, groups)?.into_iter().filter(|(_, sid)| own.contains(&&sid[..])).map(|(g, _)| g).collect();
        Ok((e.dn.clone(), Found { name, id, groups, stamp }))
    }

    /// Those of these groups that exist, with their security identifiers.
    fn groups(&self, c: &mut LdapConn, names: &[&str]) -> Result<Vec<(String, Vec<u8>)>, Failed> {
        let one = |n: &&str| format!("(sAMAccountName={0})(distinguishedName={0})", ldap_escape(*n));
        let filter = format!("(&(objectClass=group)(|{}))", names.iter().map(one).collect::<String>());
        let found = self.search(c, &self.base, Scope::Subtree, &filter, &["sAMAccountName", "objectSid"])?;
        let mut out = Vec::new();
        for n in names {
            let same = |e: &&SearchEntry| [Some(e.dn.clone()), text(e, "sAMAccountName")].iter().flatten().any(|t| t.to_lowercase() == n.to_lowercase());
            for e in found.iter().filter(same) {
                out.extend(values(e, "objectSid").next().map(|sid| (n.to_string(), sid.to_vec())));
            }
        }
        Ok(out)
    }

    fn named(name: &str) -> String {
        format!("(|(sAMAccountName={0})(userPrincipalName={0}))", ldap_escape(name))
    }

    /// Whether the password is right, and who it is. `counted` can refuse to try it.
    pub fn enter(&self, c: &Company, name: &str, password: &str, counted: impl FnOnce(&Found) -> Result<(), String>) -> Result<Found, Failed> {
        let wrong = || Failed::Refused(crate::users::WRONG.into());
        // With an empty one the directory would let everybody in as nobody, and some end a text at a zero.
        if password.is_empty() || password.contains('\0') || password.chars().count() > MAX_PASSWORD {
            return Err(wrong());
        }
        let mut conn = self.connect(&c.secret().map_err(Failed::Unknown)?)?;
        let person = self.person(&mut conn, &c.group_names(), &Directory::named(name));
        // Why somebody is not let in is only for those who know the password.
        let (at, found) = match person {
            // It should not take less time either.
            Err(Failed::Refused(_)) => (format!("CN=jssdb-niemand,{}", self.base), None),
            other => other.map(|(at, f)| (at, Some(f)))?,
        };
        if let Some(f) = &found {
            counted(f).map_err(Failed::Refused)?;
        }
        // It has just answered, so whatever happens now is only about this person. Otherwise somebody
        // who finds a password that confuses it could keep everybody out.
        let r = conn.with_timeout(PATIENCE).simple_bind(&at, password).map_err(|e| Failed::Unknown(e.to_string()))?;
        match r.rc {
            0 => found.ok_or_else(wrong),
            // Active Directory says so only if the password is right.
            INVALID if ["data 532", "data 773"].iter().any(|d| r.text.contains(d)) => {
                Err(Failed::Refused("dein Passwort ist abgelaufen. Ändere es an einem Rechner der Firma und melde dich dann hier an".into()))
            }
            INVALID => Err(wrong()),
            // It could not try the password.
            BUSY | UNAVAILABLE => Err(Failed::Unknown(r.to_string())),
            _ => {
                eprintln!("Firmenanmeldung: das Verzeichnis nimmt '{name}' nicht an: {r}");
                Err(wrong())
            }
        }
    }

    /// Somebody who has signed in before, as they are now.
    pub fn look(&self, c: &Company, id: &str) -> Result<Found, Failed> {
        let mut conn = self.connect(&c.secret().map_err(Failed::Unknown)?)?;
        Ok(self.person(&mut conn, &c.group_names(), &format!("(objectGUID={})", escaped(id)))?.1)
    }

    /// For the administrator: who somebody is and which of the groups they have.
    pub fn describe(&self, c: &Company, name: &str) -> Result<Found, Failed> {
        let mut conn = self.connect(&c.secret().map_err(Failed::Unknown)?)?;
        Ok(self.person(&mut conn, &c.group_names(), &Directory::named(name))?.1)
    }

    /// Whether the connection works. Returns the groups of the file that the directory does not have.
    pub fn check(&self, c: &Company, secret: &str) -> Result<Vec<String>, Failed> {
        let mut conn = self.connect(secret)?;
        let names = c.group_names();
        let found = self.groups(&mut conn, &names)?;
        Ok(names.iter().filter(|n| found.iter().all(|(f, _)| f != *n)).map(ToString::to_string).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_can_be_closed() {
        let at = |s: u64| (s + TO_1970) * 10_000_000;
        assert!(is_open(512, 0, 1000) && is_open(512, i64::MAX as u64, 1000) && is_open(66048, at(1001), 1000));
        assert!(!is_open(514, 0, 1000) && !is_open(512, at(1000), 1000) && !is_open(512, 1, 1000));
    }

    #[test]
    fn nothing_that_is_typed_changes_a_filter() {
        assert_eq!(Directory::named("a*)(b"), r"(|(sAMAccountName=a\2a\29\28b)(userPrincipalName=a\2a\29\28b))");
        assert_eq!(escaped(&hex(&[1, 0xab, 0x2a])), r"\01\ab\2a");
    }
}
