//! What each computer has to be told itself, because it is neither in Git nor in backups: what of it
//! is missing, and questions that set up the sign-in with the account of the company.

use crate::access::EVERYTHING;
use crate::company::{self, Company};
use crate::cloud::{Cloud, is_cloud};
use crate::connect::{Access, Sources, Trust, check_address, connect};
use crate::log;
use crate::model::{Kind, Project, is_name};
use crate::notify::Ways;
use crate::openid::{is_guid, is_page};
use crate::protocol::lines;
use crate::stream::{self, is_stream};
use crate::transport::Transport;
use crate::users::{Users, guarded, write_private};
use crate::yaml::quote;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{BufRead, Write};
use std::path::Path;

/// As a word for a shell, or what stands for it if shells would change it. Addresses contain `?`, `&` and `;`.
fn word(text: &str, instead: &str) -> String {
    if text.contains(['"', '$', '`', '!', '\n']) || text.ends_with('\\') {
        return instead.into();
    }
    if text.bytes().all(|b| b.is_ascii_alphanumeric() || b":/@.,-_".contains(&b)) { text.into() } else { format!("\"{text}\"") }
}

/// What was set up under a name and not deleted since, as the protocol tells: `Quelle 'erp' eingerichtet: ...`.
fn told(all: &[String], what: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for text in all {
        let Some((name, rest)) = text.strip_prefix(what).and_then(|t| t.strip_prefix(" '")?.split_once("' ")) else { continue };
        if rest == "gelöscht" {
            out.remove(name);
        } else if let Some((_, how)) = rest.split_once(": ") {
            out.insert(name.to_string(), how.to_string());
        }
    }
    out
}

/// An address as the protocol has it, as words of a command.
fn options(how: &str) -> String {
    // Only REST services have these, see `Access::shown`.
    if let Some(how) = how.strip_suffix(" (darf senden)") {
        return options(how) + " --darf-senden";
    }
    if let Some((how, sign)) = how.strip_suffix(')').and_then(|h| h.rsplit_once(" (Anmeldung: ")) {
        return format!("{} --anmeldung {}", options(how), word(sign, "ART"));
    }
    for (end, option) in [(Trust::Unencrypted.shown(), " --unverschluesselt"), (Trust::Authority(String::new()).shown(), " --ca DATEI")] {
        if let Some(address) = how.strip_suffix(end) {
            return word(address, "ADRESSE") + option;
        }
    }
    word(how, "ADRESSE")
}

/// What the model needs or the protocol knows and this computer does not have, each with the command for it.
pub fn missing(p: &Project) -> Result<Vec<String>, String> {
    let shown = word(&p.root.display().to_string(), "PROJEKT");
    let notes: Vec<String> = lines(&p.root, None, i64::MAX, "daten", u32::MAX as usize)?.0.into_iter().rev().map(|l| l.text).collect();
    let mut out = Vec::new();

    let sources = Sources::of(&p.root).read()?;
    let before = told(&notes, "Quelle");
    let mut needed: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, t) in p.tables.iter().filter(|(_, t)| t.kind == Kind::Raw) {
        if let Some(s) = t.origin.as_ref().map(|o| o.source.as_str()).filter(|s| !sources.contains_key(*s)) {
            needed.entry(s).or_default().push(name);
        }
    }
    for (source, tables) in needed {
        let address = before.get(source).map_or("ADRESSE".into(), |a| options(a));
        out.push(format!("Die Quelle '{source}' für {}. Ohne sie scheitert jeder Lauf\n    jssdb app quelle {shown} {source} {address}", tables.join(", ")));
    }

    let ways = Ways::of(&p.root).read()?;
    for (name, how) in told(&notes, "Nachrichten").iter().filter(|(n, _)| !ways.contains_key(*n)) {
        let args = how.strip_prefix("Mail an ").and_then(|h| h.split_once(", über ")).map_or("teams".into(), |(to, rest)| {
            let (address, from) = rest.split_once(", von ").unwrap_or((rest, ""));
            let (from, option) = [" --unverschluesselt", " --ca DATEI"].iter().zip([Trust::Unencrypted.shown(), Trust::Authority(String::new()).shown()])
                .find_map(|(o, end)| Some((from.strip_suffix(end)?, *o))).unwrap_or((from, ""));
            let from = if from.is_empty() { String::new() } else { format!(" --von {}", word(from, "ABSENDER")) };
            format!("{} --an {}{from}{option}", word(address, "ADRESSE"), word(&to.replace(", ", ","), "EMPFAENGER"))
        });
        out.push(format!("Die Nachrichten '{name}'. Ohne sie erfährt dort niemand, wenn Daten nicht laden\n    jssdb app nachricht {shown} {name} {args}"));
    }

    if Transport::of(&p.root).lacks_key() {
        out.push(format!("Der Schlüssel zum Freigeben. Der nächste Server muss danach den neuen erfahren\n    jssdb app transport {shown} --neu"));
    }

    let rights = lines(&p.root, None, i64::MAX, "rechte", u32::MAX as usize)?.0;
    if let Some(how) = rights.iter().find_map(|l| l.text.strip_prefix("Weitergabe des Protokolls ")?.strip_prefix("an "))
        && !rights.iter().take_while(|l| !l.text.ends_with(how)).any(|l| l.text == crate::forward::OFF)
        && crate::forward::Goal::read(&p.root)?.is_none()
    {
        out.push(format!("Die Weitergabe des Protokolls an ein anderes System\n    jssdb app protokoll {shown} --weitergeben {}", options(how)));
    }

    match Company::read(&p.root) {
        Ok(None) => {}
        Err(e) => out.push(format!("Die Anmeldung mit dem Firmenkonto ist falsch eingerichtet: {e}")),
        Ok(Some(c)) => {
            if !company::has_administrator(&Users::of(&p.root).read()?.unwrap_or_default()) {
                out.push(format!("Ein lokaler Nutzer mit der Rolle '{EVERYTHING}'. Ohne ihn startet die Seite nicht\n    jssdb app nutzer {shown} notfall --rollen {EVERYTHING}"));
            }
            if let Some(f) = c.authority().filter(|f| !f.exists()) {
                out.push(format!("Das Zertifikat {}, das in zugang/{} steht", f.display(), company::FILE));
            }
            if c.secret().is_err() {
                out.push(format!("Das Geheimnis für die Anmeldung mit dem Firmenkonto. Ohne es kann sich damit niemand anmelden\n    jssdb app anmeldung {shown} --geheimnis"));
            }
        }
    }
    Ok(out)
}

/// Asks somebody at the keyboard, or a file that takes their place.
pub struct Asker<'a> {
    pub input: &'a mut dyn BufRead,
    pub out: &'a mut dyn Write,
    /// Questions and answers so far, and those of the time before, which are proposed again.
    given: Vec<(String, String)>,
    before: Vec<(String, String)>,
}

impl<'a> Asker<'a> {
    pub fn new(input: &'a mut dyn BufRead, out: &'a mut dyn Write) -> Asker<'a> {
        Asker { input, out, given: Vec::new(), before: Vec::new() }
    }

    /// Begin again, with the answers given so far as proposals.
    pub fn again(&mut self) {
        self.before = std::mem::take(&mut self.given);
    }

    /// An answer that `right` accepts. Without one it is `usual`, if there is that.
    pub fn ask(&mut self, question: &str, usual: Option<&str>, right: &dyn Fn(&str) -> Result<(), String>) -> Result<String, String> {
        let failed = |e: std::io::Error| e.to_string();
        let last = self.before.get(self.given.len()).filter(|(q, a)| q == question && !a.is_empty()).map(|(_, a)| a.clone());
        // Whatever may be empty must be so again if somebody wants that.
        let can_go = last.is_some() && usual == Some("");
        let usual = last.as_deref().or(usual);
        loop {
            let hint = usual.filter(|u| !u.is_empty()).map_or(String::new(), |u| format!(" [{u}]{}", if can_go { " (- für leer)" } else { "" }));
            write!(self.out, "{question}{hint}: ").and_then(|()| self.out.flush()).map_err(failed)?;
            let mut line = String::new();
            if self.input.read_line(&mut line).map_err(failed)? == 0 {
                return Err("abgebrochen, es ist nichts eingerichtet".into());
            }
            let answer = match (line.trim(), usual) {
                ("", Some(u)) => u.to_string(),
                ("-", _) if can_go => String::new(),
                (a, _) => a.to_string(),
            };
            let wrong = match answer.as_str() {
                "" if usual.is_none() => Err("hier braucht es eine Antwort".into()),
                a if a.chars().any(char::is_control) => Err("darin steht ein Zeichen, das hier nicht geht".into()),
                a => right(a),
            };
            let Err(e) = wrong else {
                self.given.push((question.into(), answer.clone()));
                return Ok(answer);
            };
            writeln!(self.out, "  {e}").map_err(failed)?;
        }
    }

    pub fn yes(&mut self, question: &str, usual: bool) -> Result<bool, String> {
        let right = |a: &str| if ["ja", "nein"].contains(&a.to_lowercase().as_str()) { Ok(()) } else { Err("antworte mit ja oder nein".into()) };
        Ok(self.ask(question, Some(if usual { "ja" } else { "nein" }), &right)?.to_lowercase() == "ja")
    }
}

/// What the answers say: the file, and the certificate of an authority.
pub struct Answers {
    pub text: String,
    /// The name in `zugang` and the content.
    pub authority: Option<(String, String)>,
    /// Whether that was not there before.
    placed: bool,
}

/// Ask for all that `anmeldung.yaml` needs. Secrets are not among it.
pub fn company(p: &Project, a: &mut Asker) -> Result<Answers, String> {
    let any = |_: &str| Ok(());
    let kinds = |k: &str| if ["active-directory", "entra", "oidc"].contains(&k) { Ok(()) } else { Err("möglich sind: active-directory, entra, oidc".into()) };
    let art = a.ask("Woher kommen die Konten? active-directory, entra (Microsoft Entra ID) oder oidc (ein anderer Anbieter, etwa Keycloak)", None, &kinds)?;
    let mut text = format!("art: {art}\n");
    let mut put = |key: &str, value: &str| _ = writeln!(text, "{key}: {}", quote(value));
    if art == "active-directory" {
        let servers = |s: &str| if s.contains("://") { Err("nur der Name, etwa dc1.firma.local, ohne ldaps://".into()) } else { Ok(()) };
        let server = a.ask("Server, mehrere mit Komma, etwa dc1.firma.local", None, &servers)?;
        let first = server.split([',', ':']).next().unwrap_or_default().trim();
        // Servers are usually called after the domain.
        let base = first.split_once('.').filter(|(_, d)| d.contains(|c: char| c.is_ascii_alphabetic())).map(|(_, d)| d.split('.').map(|p| format!("DC={p}")).collect::<Vec<_>>().join(","));
        let base = a.ask("Wo nach Personen und Gruppen gesucht wird, etwa DC=firma,DC=local", base.as_deref(), &any)?;
        let account = a.ask("Ein Konto, das nur lesen darf, etwa jssdb-leser@firma.local", None, &any)?;
        put("basis", &base);
        put("konto", &account);
        let list: Vec<_> = server.split(',').map(str::trim).filter(|s| !s.is_empty()).map(quote).collect();
        let _ = writeln!(text, "server: [{}]", list.join(", "));
    } else {
        if art == "entra" {
            let tenant = |t: &str| if is_guid(t) { Ok(()) } else { Err("das ist eine Nummer wie 11111111-2222-3333-4444-555555555555".into()) };
            put("mandant", &a.ask("Verzeichnis-ID (Mandant) aus Entra", None, &tenant)?);
        } else {
            let issuer = |t: &str| if t.starts_with("https://") { Ok(()) } else { Err("die Adresse beginnt mit https://".into()) };
            put("aussteller", &a.ask("Adresse des Anbieters (Issuer), etwa https://sso.firma.de/realms/firma", None, &issuer)?);
        }
        put("anwendung", &a.ask("Anwendungs-ID beim Anbieter (Client-ID)", (art == "oidc").then_some("jssdb"), &any)?);
        let page = |t: &str| if is_page(&t.trim_end_matches('/').to_lowercase()) { Ok(()) } else { Err("das ist die Adresse, unter der die Seite geöffnet wird, etwa https://jssdb.firma.de".into()) };
        let page = a.ask("Adresse, unter der alle diese Seite öffnen, etwa https://jssdb.firma.de", None, &page)?;
        put("seite", &page);
        if art == "oidc" {
            put("gruppen_feld", &a.ask("Feld im ID-Token, in dem die Gruppen stehen", Some("groups"), &any)?);
        }
        writeln!(a.out, "  Beim Anbieter muss als Umleitung eingetragen sein: {}{}", page.trim_end_matches('/').to_lowercase(), crate::openid::BACK).map_err(|e| e.to_string())?;
        if art == "oidc" {
            writeln!(a.out, "  Und er muss die Gruppen im ID-Token mitschicken. Keycloak tut das erst, wenn du es dort einrichtest").map_err(|e| e.to_string())?;
        }
    }
    let mut authority = None;
    if art != "entra" {
        let pem = |f: &str| match fs::read_to_string(f) {
            _ if f.is_empty() => Ok(()),
            Ok(t) if t.contains("-----BEGIN CERTIFICATE-----") => Ok(()),
            Ok(_) => Err("darin steht kein Zertifikat im PEM-Format".into()),
            Err(e) => Err(e.to_string()),
        };
        let file = a.ask("Datei mit dem Zertifikat eurer eigenen Zertifizierungsstelle (PEM). Leer, wenn dieser Rechner sie schon kennt", Some(""), &pem)?;
        if !file.is_empty() {
            let content = fs::read_to_string(&file).map_err(|e| format!("{file}: {e}"))?;
            let dir = p.root.join("zugang");
            // Another one may be in use for something else.
            let free = |n: &String| fs::read_to_string(dir.join(n)).map_or(!dir.join(n).exists(), |t| t == content);
            let name = std::iter::once("firma-ca.pem".to_string()).chain((2..).map(|i| format!("firma-ca-{i}.pem"))).find(free).unwrap_or_default();
            let _ = writeln!(text, "ca: {name}");
            authority = Some((name, content));
        }
    }
    let kind = if art == "entra" { "App-Rolle (ihr Wert)" } else { "Gruppe" };
    let known: Vec<_> = p.roles.keys().map(String::as_str).chain([EVERYTHING]).collect();
    text.push_str("gruppen:\n");
    let mut groups: Vec<String> = Vec::new();
    loop {
        let new = |g: &str| match groups.iter().any(|o| o == g) {
            _ if g.is_empty() && groups.is_empty() => Err("ohne eine Gruppe kommt niemand hinein".into()),
            true => Err("die gibt es schon".into()),
            false => Ok(()),
        };
        let question = if groups.is_empty() { format!("{kind} mit Rechten hier") } else { format!("Noch eine {kind}? Leer, wenn nicht") };
        let group = a.ask(&question, Some(""), &new)?;
        if group.is_empty() {
            break;
        }
        let split = |t: &str| t.split(',').map(|r| r.trim().to_string()).filter(|r| !r.is_empty()).collect::<Vec<_>>();
        let roles = a.ask(&format!("Rollen für '{group}', mehrere mit Komma. Vorhanden: {}", known.join(", ")), None, &|t| match split(t) {
            r if r.is_empty() => Err("hier braucht es eine Rolle".into()),
            r => p.known_roles(&r),
        })?;
        let _ = writeln!(text, "  {}: [{}]", quote(&group), split(&roles).join(", "));
        groups.push(group);
    }
    Ok(Answers { text, authority, placed: false })
}

impl Answers {
    /// Put the certificate in its place, and read the rest as if it were there too.
    pub fn read(&mut self, project: &Path) -> Result<Company, String> {
        let dir = project.join("zugang");
        if let Some((name, content)) = &self.authority {
            self.placed = !dir.join(name).exists();
            guarded(&dir, || write_private(&dir, name, content))?;
        }
        Company::parse(dir, &self.text)
    }

    /// Take the certificate away again.
    pub fn forget(&self, project: &Path) {
        if let Some((name, _)) = self.authority.as_ref().filter(|_| self.placed) {
            let _ = fs::remove_file(project.join("zugang").join(name));
        }
    }

    pub fn keep(&self, project: &Path) -> Result<(), String> {
        let dir = project.join("zugang");
        guarded(&dir, || {
            if dir.join(company::FILE).exists() {
                return Err(format!("zugang/{} gibt es inzwischen schon", company::FILE));
            }
            write_private(&dir, company::FILE, &format!("# Geschrieben von 'jssdb app anmeldung --einrichten'. Hier darfst du ändern.\n{}", self.text))
        })
    }
}

/// Whether a source can be meant like this, before anybody is asked for a password.
pub fn check_source(name: &str, a: &Access) -> Result<(), String> {
    if (a.sign.is_some() || a.sends) && !a.address.starts_with(crate::rest::PREFIX) {
        return Err("--anmeldung und --darf-senden gehören nur zu Adressen, die mit rest: beginnen".into());
    }
    if !is_name(name) {
        return Err(format!("'{name}' geht nicht als Name: nur Kleinbuchstaben, Ziffern und _, zuerst ein Buchstabe"));
    }
    check_address(&a.address)
}

/// Sign in at a source and say what can be read there. Changes nothing.
pub fn try_source(project: &Path, name: &str, a: &Access) -> Result<String, String> {
    if is_cloud(&a.address) {
        return Cloud::connect(a)?.check().map(|()| "Dateien lassen sich auflisten".into());
    }
    if is_stream(&a.address) {
        return stream::connect(a, project, name)?.check();
    }
    Ok(format!("{} Tabellen sind lesbar", connect(a)?.tables()?.len()))
}

/// A source that is forgotten must not go on keeping its log for us. If it cannot be told, it is forgotten all the same.
/// Returns what people should know about it.
pub fn let_go_of_log(project: &Path, name: &str) -> Result<Option<String>, String> {
    let Some(access) = Sources::of(project).read()?.remove(name) else { return Ok(None) };
    let place = log::name_there(project, name, true)?;
    // Without a name of our own, no log was ever read.
    if !project.join("zugang").join(log::FILE).exists() {
        return Ok(None);
    }
    Ok(match log::end(&access, &place) {
        Ok(false) => None,
        Ok(true) => Some("Die Datenbank hebt ihr Log nicht länger für JSSDB auf".into()),
        Err(e) => Some(format!("Achtung: Falls JSSDB Änderungen aus dem Log dieser Datenbank las, hebt sie es weiter auf, bis ihre Platte voll ist. Abmelden ging nicht: {e}. \
            Ein Verwalter der Datenbank führt dort aus: SELECT pg_drop_replication_slot('{place}');")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_protocol_tells_what_was_set_up() {
        let all = ["Quelle 'erp' eingerichtet: postgresql://a@b:1/c", "Quelle 'alt' eingerichtet: kafka://x:1", "Quelle 'alt' gelöscht", "Lauf: Quelle 'nein' eingerichtet: x",
            "Quelle 'erp' geändert: odbc:Driver={X};UID=a (unverschlüsselt)"].map(String::from);
        let found = told(&all, "Quelle");
        assert_eq!(found.len(), 1);
        assert_eq!(options(&found["erp"]), "\"odbc:Driver={X};UID=a\" --unverschluesselt");
        let a = crate::connect::Access { address: "rest:http://a@b/c".into(), password: None, trust: Trust::Unencrypted, sign: Some("oauth http://b/token a b".into()), sends: true };
        assert_eq!(options(&a.shown()), "rest:http://a@b/c --unverschluesselt --anmeldung \"oauth http://b/token a b\" --darf-senden");
        assert_eq!(options("odbc:Driver={X};UID=a$b (unverschlüsselt)"), "ADRESSE --unverschluesselt");
    }

    #[test]
    fn answers_become_a_file_that_can_be_read() {
        let p = Project::default();
        let mut out = Vec::new();
        let mut ask = |text: &str| company(&p, &mut Asker::new(&mut text.as_bytes(), &mut out)).map(|a| a.text);
        let text = ask("ldap\nactive-directory\nldaps://dc1\ndc1.firma.local, dc2.firma.local:636\n\nleser@firma.local\n\n\nVertrieb: \"Nord\"\nchef\nalles\nVertrieb: \"Nord\"\nLeitung\nalles\n\n").unwrap();
        assert!(text.contains("basis: \"DC=firma,DC=local\"\n"), "{text}");
        let c = Company::parse("x".into(), &text).unwrap();
        assert_eq!(c.group_names(), ["Vertrieb: \"Nord\"", "Leitung"]);
        let text = ask("entra\n1\n11111111-2222-3333-4444-555555555555\n\napp\nhttp://jssdb.firma.de\nhttps://JSSDB.firma.de/\nLeitung\nalles\n\n").unwrap();
        assert!(Company::parse("x".into(), &text).is_ok(), "{text}");
        assert!(ask("oidc\nhttps://sso\n").unwrap_err().contains("abgebrochen"));
        let shown = String::from_utf8(out).unwrap();
        for part in ["möglich sind: active-directory", "ohne ldaps://", "ohne eine Gruppe", "die Rolle 'chef' gibt es nicht", "die gibt es schon", "eine Nummer wie", "hier braucht es eine Antwort", "https://jssdb.firma.de/anmeldung/zurueck"] {
            assert!(shown.contains(part), "{part} is not in {shown}");
        }
    }
}
