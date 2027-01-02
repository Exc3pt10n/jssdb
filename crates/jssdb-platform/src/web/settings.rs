//! What administrators set up in the browser beside users: the sources of data, who gets messages, and updates.
//!
//! Somebody who takes over their browser must not get further than this. So no secret is ever shown, not even that an
//! old one goes along to a new address: whoever changes where a secret is sent has to type it again. Addresses that
//! make this computer load a library (ODBC) are only set on the server. Each action needs the password once more.

use super::admin::{maybe, texts};
use super::{Failure, Person, Web, needed, wrong};
use crate::build::checksum;
use crate::command::in_package;
use crate::connect::{Access, Sources, Trust};
use crate::http::{Request, list, text};
use crate::model::is_name;
use crate::notify::{self, Ways};
use crate::odbc;
use crate::post::{Letter, Mail, Way, check_webhook};
use crate::protocol::note;
use crate::setup::{check_source, let_go_of_log, try_source};
use crate::updates::{State, Updates};
use crate::users::guarded;
use crate::web_client::harmless;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

/// How long somebody waits for a source or a mail server.
const PATIENCE: Duration = Duration::from_secs(45);
/// So many are asked at once. One that hangs can take its place for an hour.
const AT_ONCE: usize = 4;
static ASKED: AtomicUsize = AtomicUsize::new(0);

/// Ask another computer something, without keeping anybody waiting for ever.
fn in_time<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    struct Place;
    impl Drop for Place {
        fn drop(&mut self) {
            ASKED.fetch_sub(1, Ordering::Relaxed);
        }
    }
    let place = Place;
    if ASKED.fetch_add(1, Ordering::Relaxed) >= AT_ONCE {
        return Err("es werden gerade schon mehrere Verbindungen ausprobiert. Versuche es gleich noch einmal".into());
    }
    let (send, answer) = mpsc::channel();
    let work = move || {
        let _place = place;
        let _ = send.send(work());
    };
    std::thread::Builder::new().spawn(work).map_err(|e| e.to_string())?;
    answer.recv_timeout(PATIENCE).unwrap_or_else(|e| Err(match e {
        RecvTimeoutError::Timeout => format!("die Gegenseite antwortet nicht innerhalb von {} Sekunden", PATIENCE.as_secs()),
        RecvTimeoutError::Disconnected => "das ließ sich nicht ausprobieren. Mehr sagt das Log der Plattform".into(),
    }))
}

/// Messages that name options of the command, for people who have a form in front of them.
fn in_form(message: &str) -> String {
    let words = [
        ("'--unverschluesselt'", "--unverschluesselt"), ("--unverschluesselt", "\"Ohne Verschlüsselung\""), ("--ca", "Zertifikat"), (": --an NAME@FIRMA.DE", ""),
        ("--anmeldung", "\"Anmeldung\""), ("--darf-senden", "\"Darf senden\""), ("sonst steht es im Verlauf der Befehle. Der Befehl fragt danach", "sondern in sein eigenes Feld"),
    ];
    words.iter().fold(message.to_string(), |m, (from, to)| m.replace(from, to))
}

/// What was typed into a field, without the spaces around it that come with copying.
fn typed<'a>(r: &'a Request, name: &str) -> Option<&'a str> {
    r.value(name).map(str::trim).filter(|v| !v.is_empty())
}

fn is_on(r: &Request, name: &str) -> bool {
    r.value(name) == Some("ja")
}

fn trust(r: &Request) -> Result<Trust, Failure> {
    match (typed(r, "zertifikat"), is_on(r, "offen")) {
        (Some(_), true) => Err(wrong("ein Zertifikat und \"Ohne Verschlüsselung\" widersprechen sich".into())),
        (Some(pem), _) => Ok(Trust::Authority(pem.into())),
        (None, true) => Ok(Trust::Unencrypted),
        (None, false) => Ok(Trust::System),
    }
}

/// Everything but the secret in one word, to notice that somebody else has changed it meanwhile.
fn print(a: &Access) -> String {
    checksum(format!("{:?}", (&a.address, &a.trust, &a.sign, a.sends)).as_bytes())
}

fn print_way(w: &Way) -> String {
    match w {
        // Its address is the secret. Nobody gets anything to try guesses on.
        Way::Teams(_) => "teams".into(),
        Way::Mail(m) => checksum(format!("{:?}", (&m.address, &m.from, &m.to, &m.trust)).as_bytes()),
    }
}

/// An error unless what somebody has in front of them is still there. `seen` is empty for something new.
fn unchanged(name: &str, seen: &str, now: Option<String>) -> Result<(), String> {
    match now {
        None if !seen.is_empty() => Err(format!("'{name}' gibt es nicht mehr")),
        Some(_) if seen.is_empty() => Err(format!("'{name}' gibt es schon")),
        Some(n) if n != seen => Err(format!("'{name}' hat inzwischen jemand geändert. Sieh es dir noch einmal an")),
        _ => Ok(()),
    }
}

/// The servers in an address, and in the way to sign in, without their ports.
fn hosts(a: &Access) -> Vec<String> {
    let one = |text: &str| {
        let Some((_, rest)) = text.split_once("://") else { return Vec::new() };
        let servers = rest.split(['/', '?']).next().unwrap_or("");
        let servers = servers.rsplit_once('@').map_or(servers, |s| s.1);
        let host = |s: &str| {
            let host = s.rsplit_once(':').filter(|p| p.1.bytes().all(|b| b.is_ascii_digit())).map_or(s, |p| p.0);
            host.trim_matches(['[', ']']).to_string()
        };
        servers.split(',').map(host).collect::<Vec<_>>()
    };
    let sign = a.sign.as_deref().unwrap_or("");
    std::iter::once(a.address.as_str()).chain(sign.split_whitespace()).flat_map(one).collect()
}

/// Addresses that every network has for itself. In a cloud, a server gets its own credentials there.
fn is_link_local(ip: IpAddr) -> bool {
    match ip {
        // The second one is Alibaba's.
        IpAddr::V4(v4) => v4.is_link_local() || v4.octets() == [100, 100, 100, 200],
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // An address of version 4 can stand in one of version 6, as such or for a gateway (NAT64).
            let inner = v6.to_ipv4_mapped().or((s[..6] == [0x64, 0xff9b, 0, 0, 0, 0]).then(|| Ipv4Addr::from((u32::from(s[6]) << 16) | u32::from(s[7]))));
            v6.is_unicast_link_local() || inner.is_some_and(|v4| is_link_local(v4.into())) || s[..2] == [0xfd00, 0xec2]
        }
    }
}

fn refuse_own_credentials(a: &Access) -> Result<(), String> {
    let leads_there = |h: &String| (h.as_str(), 0).to_socket_addrs().is_ok_and(|mut all| all.any(|s| is_link_local(s.ip())));
    match hosts(a).iter().find(|h| leads_there(h)) {
        Some(h) => Err(format!("'{h}' führt zu einer Adresse, unter der Server in einer Cloud ihre eigenen Zugangsdaten bekommen. So eine Quelle lässt sich nur auf dem Server einrichten")),
        None => Ok(()),
    }
}

impl Web {
    /// Why somebody cannot change settings here, although they may see them.
    pub(super) fn may_not_set(me: &Person) -> Option<String> {
        me.company.then(|| "Ändern kann das hier nur, wer mit einem eigenen Passwort von JSSDB angemeldet ist, nicht mit dem Firmenkonto".into())
    }

    /// `own` proves that somebody knew their password a moment ago. Since then others may have taken their rights.
    fn still(&self, me: &Person, own: &str) -> Result<(), String> {
        super::admin::still(&self.users.read()?.unwrap_or_default(), &me.name, own)
    }

    fn may_set(&self, r: &Request, me: &Person, undone: &str) -> Result<String, Failure> {
        if let Some(why) = Web::may_not_set(me) {
            return Err(super::forbidden(&why));
        }
        self.confirmed(r, me, undone)
    }

    pub(super) fn list_sources(&self, me: &Person) -> Result<String, Failure> {
        let all = Sources::of(&self.root).read().map_err(wrong)?;
        let (p, _) = self.now();
        let mut used: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (table, t) in &p.tables {
            if let Some(o) = &t.origin {
                used.entry(&o.source).or_default().push(table);
            }
        }
        let tables = |name: &str| texts(used.get(name).into_iter().flatten());
        let source = |(name, a): (&String, &Access)| format!(
            "{{\"name\":{},\"adresse\":{},\"gezeigt\":{},\"geheimnis\":{},\"zertifikat\":{},\"offen\":{},\"anmeldung\":{},\"senden\":{},\"nur_server\":{},\"tabellen\":{},\"gesehen\":{}}}",
            text(name), text(&a.address), text(&a.shown()), a.password.is_some(), matches!(a.trust, Trust::Authority(_)), a.trust == Trust::Unencrypted, text(a.sign.as_deref().unwrap_or("")),
            a.sends, a.address.starts_with(odbc::PREFIX), tables(name), text(&print(a)));
        let missing = used.keys().filter(|n| !all.contains_key(**n)).map(|n| list([text(n), tables(n)]));
        Ok(format!("{{\"quellen\":{},\"fehlen\":{},\"gesperrt\":{}}}", list(all.iter().map(source)), list(missing), maybe(Web::may_not_set(me))))
    }

    /// Set up, try or delete a source. Says what came of it.
    pub(super) fn manage_source(&self, r: &Request, me: &Person) -> Result<String, Failure> {
        let (name, action) = (needed(r, "name")?.to_string(), needed(r, "aktion")?);
        let seen = needed(r, "gesehen")?.to_string();
        let sources = Sources::of(&self.root);
        let before = sources.read().map_err(wrong)?.remove(&name);
        if !matches!(action, "einrichten" | "passwort" | "testen" | "loeschen") {
            return Err(wrong(format!("die Aktion '{action}' gibt es nicht")));
        }
        if action != "einrichten" && before.is_none() {
            return Err(wrong(format!("'{name}' gibt es nicht mehr")));
        }
        unchanged(&name, &seen, before.as_ref().map(print)).map_err(wrong)?;
        // Not trimmed: a password can begin with a space.
        let secret = r.value("geheimnis").filter(|s| !s.is_empty()).map(str::to_string);
        let access = match (action, before) {
            ("einrichten", _) => {
                let a = Access { address: needed(r, "adresse")?.trim().into(), password: secret, trust: trust(r)?, sign: typed(r, "anmeldung").map(str::to_string), sends: is_on(r, "senden") };
                if a.address.trim_start().to_lowercase().starts_with(odbc::PREFIX) {
                    let there = if in_package() { "jssdb-server app quelle" } else { "jssdb app quelle" };
                    return Err(wrong(format!("eine Adresse für ODBC lädt einen Treiber in die Plattform. Deshalb richtest du sie nur auf dem Server ein: {there}. Ihr Passwort lässt sich danach hier ändern")));
                }
                check_source(&name, &a).map_err(|e| wrong(in_form(&e)))?;
                a
            }
            ("passwort", Some(a)) => Access { password: Some(secret.ok_or(wrong("das neue Passwort fehlt".into()))?), ..a },
            (_, Some(a)) => a,
            (_, None) => return Err(wrong(format!("'{name}' gibt es nicht mehr"))),
        };
        let own = self.may_set(r, me, &format!("Quelle '{name}' ist nicht geändert"))?;
        let (root, known) = (self.root.clone(), name.clone());
        if action == "loeschen" {
            let said = in_time(move || let_go_of_log(&root, &known)).unwrap_or_else(|e| Some(format!("Achtung: Las JSSDB Änderungen aus dem Log dieser Datenbank, dann hebt sie es womöglich weiter auf. Abmelden ging nicht: {e}")));
            sources.change(&me.name, |all| {
                self.still(me, &own)?;
                unchanged(&name, &seen, all.get(&name).map(print))?;
                all.remove(&name);
                Ok(())
            }).map_err(wrong)?;
            return Ok(format!("{{\"meldung\":{}}}", text(&format!("'{name}' ist gelöscht. Geladene Daten bleiben.{}", said.map_or(String::new(), |s| format!(" {s}"))))));
        }
        let (tried, is_new) = (access.clone(), action == "einrichten");
        let hidden = access.password.clone().unwrap_or_default();
        let found = in_time(move || {
            if is_new {
                refuse_own_credentials(&tried)?;
            }
            try_source(&root, &known, &tried)
        });
        let found = found.map_err(|e| wrong(format!("{}{}", harmless(&in_form(&e), &[&hidden]), if action == "testen" { "" } else { ". Gespeichert ist nichts" })))?;
        if action != "testen" {
            sources.change(&me.name, |all| {
                self.still(me, &own)?;
                unchanged(&name, &seen, all.get(&name).map(print))?;
                // The protocol tells only what can be seen of it, and that is the same as before.
                if all.get(&name).is_some_and(|b| b.password != access.password && print(b) == print(&access)) {
                    note(&self.root.join("zugang"), &me.name, "daten", &format!("Neues Passwort für die Quelle '{name}'"))?;
                }
                all.insert(name.clone(), access);
                Ok(())
            }).map_err(wrong)?;
        }
        let what = match action {
            "testen" => "antwortet",
            "passwort" => "hat ein neues Passwort",
            _ => "ist eingerichtet",
        };
        Ok(format!("{{\"meldung\":{}}}", text(&format!("'{name}' {what}: {}.", harmless(&found, &[&hidden])))))
    }

    pub(super) fn list_messages(&self, me: &Person) -> Result<String, Failure> {
        let all = Ways::of(&self.root).read().map_err(wrong)?;
        let told = self.told().clone();
        let way = |(name, w): (&String, &Way)| {
            let failed = told.iter().find(|t| t.0 == *name && t.1 == w.show() && !t.2.is_empty()).map(|t| t.2.clone());
            let mail = match w {
                Way::Teams(_) => "null".into(),
                Way::Mail(m) => format!("{{\"adresse\":{},\"von\":{},\"an\":{},\"zertifikat\":{},\"offen\":{}}}", text(&m.address), text(&m.from), text(&m.to.join(", ")),
                    matches!(m.trust, Trust::Authority(_)), m.trust == Trust::Unencrypted),
            };
            format!("{{\"name\":{},\"gezeigt\":{},\"mail\":{mail},\"fehler\":{},\"gesehen\":{}}}", text(name), text(&w.show()), maybe(failed), text(&print_way(w)))
        };
        Ok(format!("{{\"wege\":{},\"gesperrt\":{}}}", list(all.iter().map(way)), maybe(Web::may_not_set(me))))
    }

    /// Set up, try or delete a way to tell people what is wrong.
    pub(super) fn manage_message(&self, r: &Request, me: &Person) -> Result<String, Failure> {
        let (name, action) = (needed(r, "name")?.to_string(), needed(r, "aktion")?);
        let seen = needed(r, "gesehen")?.to_string();
        let ways = Ways::of(&self.root);
        let before = ways.read().map_err(wrong)?.remove(&name);
        if !matches!(action, "einrichten" | "empfaenger" | "testen" | "loeschen") {
            return Err(wrong(format!("die Aktion '{action}' gibt es nicht")));
        }
        if action != "einrichten" && before.is_none() {
            return Err(wrong(format!("'{name}' gibt es nicht mehr")));
        }
        unchanged(&name, &seen, before.as_ref().map(print_way)).map_err(wrong)?;
        let to = || r.value("an").unwrap_or("").split([',', ';', '\n']).map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect::<Vec<_>>();
        let secret = r.value("geheimnis").filter(|s| !s.is_empty()).map(str::to_string);
        let way = match (action, &before) {
            ("einrichten", _) if !is_name(&name) => return Err(wrong(format!("'{name}' geht nicht als Name: nur Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe"))),
            ("einrichten", _) if r.value("art") == Some("teams") => {
                let url = secret.unwrap_or_default().trim().to_string();
                check_webhook(&url).map_err(wrong)?;
                Way::Teams(url)
            }
            ("einrichten", _) => {
                let mail = Mail { address: needed(r, "adresse")?.trim().into(), password: secret, from: needed(r, "von")?.trim().into(), to: to(), trust: trust(r)? };
                mail.check().map_err(|e| wrong(in_form(&e)))?;
                if mail.has_user().map_err(wrong)? != mail.password.is_some() {
                    return Err(wrong("ein Passwort gehört dazu, wenn in der Adresse ein Nutzer steht, und nur dann".into()));
                }
                Way::Mail(mail)
            }
            // The server stays the same, so its password may stay too.
            ("empfaenger", Some(Way::Mail(m))) => {
                let mail = Mail { to: to(), ..m.clone() };
                mail.check().map_err(|e| wrong(in_form(&e)))?;
                Way::Mail(mail)
            }
            ("empfaenger", _) => return Err(wrong("Empfänger hat nur eine Mail".into())),
            (_, Some(w)) => w.clone(),
            (_, None) => return Err(wrong(format!("'{name}' gibt es nicht mehr"))),
        };
        let own = self.may_set(r, me, &format!("Nachrichten '{name}' sind nicht geändert"))?;
        let title = notify::title(&self.root);
        if action != "loeschen" {
            let (tried, letter) = (way.clone(), notify::trial(&title));
            let hidden = match &way {
                Way::Teams(url) => url.clone(),
                Way::Mail(m) => m.password.clone().unwrap_or_default(),
            };
            let sent = in_time(move || tried.send(&letter));
            sent.map_err(|e| wrong(format!("die Probe ging nicht: {}{}", harmless(&e, &[&hidden]), if action == "testen" { "" } else { ". Gespeichert ist nichts" })))?;
        }
        if action == "testen" {
            return Ok(format!("{{\"meldung\":{}}}", text(&format!("Die Probe an '{name}' ist abgeschickt. Sieh nach, ob sie angekommen ist."))));
        }
        let gone = action == "loeschen";
        ways.change(&me.name, |all| {
            self.still(me, &own)?;
            unchanged(&name, &seen, all.get(&name).map(print_way))?;
            if gone {
                all.remove(&name);
                return Ok(());
            }
            if let Some(Way::Teams(_)) = all.get(&name).filter(|b| **b != way && b.show() == way.show()) {
                note(&self.root.join("zugang"), &me.name, "daten", &format!("Neue Adresse für die Nachrichten '{name}'"))?;
            }
            all.insert(name.clone(), way.clone());
            Ok(())
        }).map_err(wrong)?;
        // Whoever wants to go unnoticed would begin here. So those who were told until now hear of it.
        if let Some(old) = before.filter(|b| gone || *b != way) {
            let letter = Letter {
                title: format!("JSSDB {title}: Nachrichten {}", if gone { "abgestellt" } else { "geändert" }),
                lines: vec![
                    format!("{} hat im Browser {}.", me.name, if gone { format!("die Nachrichten '{name}' abgestellt. Hierher kommt keine mehr") } else { format!("die Nachrichten '{name}' geändert. Sie gehen jetzt so: {}", way.show()) }),
                    "War das nicht so gemeint, dann sieh in JSSDB unter Protokoll nach, was sich noch geändert hat.".into(),
                ],
            };
            let told = move || in_time(move || old.send(&letter)).unwrap_or_else(|e| eprintln!("Die Nachricht über die geänderten Nachrichten ging nicht: {e}"));
            let _ = std::thread::Builder::new().spawn(told);
        }
        Ok(format!("{{\"meldung\":{}}}", text(&if gone { format!("'{name}' ist gelöscht. Wer dort Nachrichten bekam, erfährt es noch.") } else { format!("'{name}' ist eingerichtet, und eine Probe ist abgeschickt. Sieh nach, ob sie angekommen ist.") })))
    }

    /// What the page shows about updates: nothing where they have to be installed by hand.
    pub(super) fn show_update(&self) -> String {
        let Some(u) = self.updates.as_deref().map(Updates::of) else { return "null".into() };
        let (word, at, said) = match u.state() {
            None => (None, None, None),
            Some(State::Asked) => (Some("angefordert"), None, None),
            Some(State::Running(at)) => (Some("laeuft"), Some(at), None),
            Some(State::Done(at, t)) => (Some("fertig"), Some(at), Some(t)),
            Some(State::Failed(at, t)) => (Some("fehler"), Some(at), Some(t)),
        };
        format!("{{\"erlaubt\":{},\"zustand\":{},\"zeit\":{},\"text\":{}}}", u.allowed(), maybe(word.map(str::to_string)), maybe(at), maybe(said))
    }

    pub(super) fn ask_for_update(&self, r: &Request, me: &Person) -> Result<String, Failure> {
        let Some(u) = self.updates.as_deref().map(Updates::of) else {
            return Err(wrong("hier spielst du eine neue Version auf dem Rechner selbst ein, mit dem Setup oder dem Linux-Paket".into()));
        };
        u.check().map_err(wrong)?;
        let own = self.may_set(r, me, "ein Update ist nicht angefordert")?;
        let dir = self.root.join("zugang");
        guarded(&dir, || {
            self.still(me, &own)?;
            note(&dir, &me.name, "daten", &format!("Update des Programms angefordert, bisher {}", env!("CARGO_PKG_VERSION")))?;
            u.ask()
        }).map_err(wrong)?;
        Ok("{\"meldung\":\"Das Update ist angefordert.\"}".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(address: &str, sign: Option<&str>) -> Access {
        Access { address: address.into(), password: None, trust: Trust::System, sign: sign.map(str::to_string), sends: false }
    }

    #[test]
    fn all_servers_of_an_address_are_known() {
        for (address, want) in [
            ("postgresql://u@db.firma.de:5432/x", &["db.firma.de"][..]), ("kafka://u@a:9092,b:9092?x=y", &["a", "b"]), ("rest:https://[::1]:80/a@b", &["::1"]),
            ("influxdb:http://10.0.0.1:8086/d", &["10.0.0.1"]), ("s3://K@h/b", &["h"]), ("mqtt://u@[fe80::1]:1883", &["fe80::1"]),
        ] {
            assert_eq!(hosts(&access(address, None)), want, "{address}");
        }
        assert_eq!(hosts(&access("rest:https://a/x", Some("oauth https://b:1/t"))), ["a", "b"]);
    }

    #[test]
    fn nobody_fetches_the_credentials_of_the_server() {
        for a in ["rest:http://169.254.169.254/latest/meta-data", "influxdb:http://169.254.1.1:8086/x", "rest:http://[fe80::1]/x", "rest:http://[::ffff:169.254.169.254]/x", "rest:http://[fd00:ec2::254]/x",
            "rest:http://[64:ff9b::a9fe:a9fe]/x", "rest:http://100.100.100.200/x"] {
            assert!(refuse_own_credentials(&access(a, None)).is_err(), "{a}");
        }
        assert!(refuse_own_credentials(&access("rest:https://127.0.0.1/x", Some("oauth http://169.254.169.254/t"))).is_err());
        assert!(refuse_own_credentials(&access("rest:https://127.0.0.1/x", None)).is_ok());
    }

    #[test]
    fn messages_speak_of_the_form() {
        for m in ["Wenn es nicht anders geht, erlaubt es '--unverschluesselt'", "--ca: darin steht kein Zertifikat", "zu --anmeldung gehört ein Geheimnis", "es fehlt, an wen die Mail geht: --an NAME@FIRMA.DE"] {
            assert!(!in_form(m).contains("--"), "{}", in_form(m));
        }
    }
}
