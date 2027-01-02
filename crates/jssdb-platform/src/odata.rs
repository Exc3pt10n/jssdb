//! Services that speak OData version 2 with links to later changes, as the gateway of SAP offers them for
//! extractors, views and data stores (operational data provisioning, ODP). The first reading brings all rows
//! and a link; whoever follows the link gets what has changed since, and the next link.
//!
//! Prepared from public descriptions and tried only against the stand-in in `tests/odata.rs`.

use crate::connect::{Access, Trust};
use crate::exact;
use crate::stream::{Message, Positions, Read, Stream};
use crate::web_client::{self, Address, Way, basic, harmless, unreachable};
use quick_xml::events::{BytesStart, Event};
use serde_json::{Map, Value as Json};
use std::time::Duration;
use ureq::Agent;

pub const PREFIX: &str = "odata:";
pub const EXAMPLE: &str = "odata:https://NUTZER@SERVER:44300/sap/opu/odata/SAP/DIENST_SRV?sap-client=100";

pub const ADVICE: &str = "Hinweis zu SAP: Der Weg über OData ist erlaubt, solange der Dienst dafür freigegeben ist, aber die API-Richtlinie von SAP begrenzt, \
    wie viel und wie regelmäßig Programme anderer Hersteller auslesen dürfen. Klär vor dem Einsatz mit SAP, ob dein Vertrag es deckt.";

/// How many rows the service should send at once.
const PAGE: usize = 20_000;

/// The gateway computes a page before it sends anything.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// No page can be larger, so that a service gone wild does not fill the memory.
const LARGEST: u64 = 1 << 30;

/// How a table knows where it is: the part of the link behind the question mark.
const CHANGES: &str = "aenderungen";
const PAGES: &str = "weiter";
/// For services without such links: the checksum of all that came.
const WHOLE: &str = "alles";

/// What rows of ODP say about the change they stand for.
pub const MODE: &str = "ODQ_CHANGEMODE";
pub const COUNTER: &str = "ODQ_ENTITYCNTR";

fn service(a: &str, trust: &Trust) -> Result<Address, String> {
    with_path(Address::read(a, PREFIX, EXAMPLE, trust)?)
}

fn with_path(a: Address) -> Result<Address, String> {
    if a.url.matches('/').count() < 3 {
        return Err(format!("die Adresse muss so aussehen: {EXAMPLE}. Der Pfad des Dienstes fehlt"));
    }
    Ok(a)
}

pub fn check_address(address: &str) -> Result<(), String> {
    with_path(Address::check(address, PREFIX, EXAMPLE)?).map(|_| ())
}

pub struct OData {
    service: Address,
    sign: Option<String>,
    password: String,
    agent: Agent,
}

/// A query with our own options, unless the link has them already.
fn query(link: &str, own: &[(String, String)]) -> String {
    let has = |k: &str| link.split('&').any(|o| o.split('=').next() == Some(k));
    let more = own.iter().filter(|(k, _)| !has(k)).map(|(k, v)| format!("{k}={v}"));
    std::iter::once(link.to_string()).filter(|l| !l.is_empty()).chain(more).collect::<Vec<_>>().join("&")
}

/// The part of a link that matters. The server in it may be known only inside the company, and nobody but
/// the one in the address may get the password.
fn behind(link: &str) -> Result<String, String> {
    let q = link.split_once('?').map(|l| l.1).filter(|q| !q.is_empty()).ok_or_else(|| format!("der Dienst nennt einen Verweis ohne Merker: {link}"))?;
    Ok(q.replace(' ', "%20"))
}

/// Dates are written as `/Date(1767225600000)/`, times of a day as `PT08H30M00S`.
fn plain(v: Json) -> Json {
    let Json::String(s) = &v else { return v };
    if let Some(inner) = s.strip_prefix("/Date(").and_then(|s| s.strip_suffix(")/")) {
        // What follows the number says from which zone it was, but the number is in UTC.
        let end = inner[1.min(inner.len())..].find(['+', '-']).map_or(inner.len(), |i| i + 1);
        if let Some(t) = inner[..end].parse().ok().and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok()) {
            let text = t.to_string();
            return Json::String(text.strip_suffix("T00:00:00Z").map(str::to_string).unwrap_or(text));
        }
    }
    if let Some(inner) = s.strip_prefix("PT").and_then(|s| s.strip_suffix('S')) {
        let parts: Option<Vec<u32>> = inner.split_once('H').and_then(|(h, r)| r.split_once('M').map(|(m, s)| [h, m, s]))
            .and_then(|p| p.iter().map(|n| n.split('.').next()?.parse().ok()).collect());
        if let Some([h, m, s]) = parts.as_deref() {
            return Json::String(format!("{h:02}:{m:02}:{s:02}"));
        }
    }
    v
}

/// A row without what only programs that browse need.
fn row(o: Map<String, Json>) -> Map<String, Json> {
    let keep = |(k, v): &(String, Json)| k != "__metadata" && !v.as_object().is_some_and(|o| o.contains_key("__deferred"));
    o.into_iter().filter(keep).map(|(k, v)| (k, plain(v))).collect()
}

/// A page: its rows and the links to the next page and to later changes.
type Page = (Vec<Map<String, Json>>, Option<String>, Option<String>);

fn page(mut v: Json) -> Result<Page, String> {
    let odd = || "der Dienst antwortet anders als OData in Version 2".to_string();
    let d = v.get_mut("d").ok_or_else(odd)?.take();
    let link = |o: &Map<String, Json>, name: &str| o.get(name).and_then(Json::as_str).map(behind).transpose();
    let (rows, next, changes) = match d {
        Json::Object(mut o) => {
            let Some(Json::Array(rows)) = o.remove("results") else { return Err(odd()) };
            (rows, link(&o, "__next")?, link(&o, "__delta")?)
        }
        Json::Array(rows) => (rows, None, None),
        _ => return Err(odd()),
    };
    let rows = rows.into_iter().map(|r| if let Json::Object(o) = r { Ok(row(o)) } else { Err(odd()) });
    Ok((rows.collect::<Result<_, _>>()?, next, changes))
}

/// What the service says is wrong. It answers in JSON or XML.
fn complaint(body: &str) -> String {
    let json = serde_json::from_str::<Json>(body).ok();
    let text = json.as_ref().and_then(|v| v.get("error")?.get("message")).and_then(|m| m.get("value").unwrap_or(m).as_str().map(str::to_string));
    let xml = || body.split_once("<message").and_then(|b| b.1.split_once('>')).and_then(|b| b.1.split_once("</message")).map(|b| b.0.to_string());
    text.or_else(xml).map_or(String::new(), |t| format!(": {}", t.chars().take(500).collect::<String>()))
}

impl OData {
    pub fn connect(a: &Access) -> Result<OData, String> {
        let service = service(&a.address, &a.trust)?;
        // A gateway is in the own network.
        let agent = web_client::agent(&a.trust, Way::Direct, PATIENCE)?;
        let sign = service.user.as_ref().map(|u| basic(u, a.password.as_deref()));
        Ok(OData { service, sign, password: a.password.clone().unwrap_or_default(), agent })
    }

    fn get(&self, path: &str, link: &str, json: bool, prefer: &str) -> Result<String, String> {
        let mut own = self.service.options.clone();
        if json {
            own.push(("$format".into(), "json".into()));
        }
        let q = query(link, &own);
        let url = format!("{}/{path}{}{q}", self.service.url, if q.is_empty() { "" } else { "?" });
        let mut request = self.agent.get(&url).header("Accept", if json { "application/json" } else { "application/xml" });
        if let Some(s) = &self.sign {
            request = request.header("Authorization", s);
        }
        if !prefer.is_empty() {
            request = request.header("Prefer", prefer);
        }
        let failed = |e: ureq::Error| unreachable(&self.service.url, Way::Direct, &e);
        let mut answer = request.call().map_err(failed)?;
        let status = answer.status().as_u16();
        let body = answer.body_mut().with_config().limit(LARGEST).read_to_string().map_err(failed)?;
        let complaint = |body: &str| complaint(&harmless(body, &[self.sign.as_deref().unwrap_or("").trim_start_matches("Basic "), &self.password]));
        match status {
            200 => Ok(body),
            301..=308 => Err("der Dienst verweist auf eine andere Adresse. Trag diese als Quelle ein".into()),
            401 => Err("Nutzer oder Passwort stimmen nicht".into()),
            403 => Err(format!("der Nutzer darf den Dienst oder diese Daten nicht lesen{}", complaint(&body))),
            404 => Err(format!("das gibt es dort nicht: {path}{}", complaint(&body))),
            _ => Err(format!("der Dienst meldet Fehler {status}{}", complaint(&body))),
        }
    }

    fn json(&self, path: &str, link: &str, prefer: &str) -> Result<Json, String> {
        let body = self.get(path, link, true, prefer)?;
        exact::fits(&body)?;
        exact::json(&body).map_err(|e| format!("der Dienst antwortet nicht in JSON: {e}"))
    }
}

/// The name of a set of rows goes into the address.
fn check_set(name: &str) -> Result<(), String> {
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!("'{name}' ist kein Name einer Entitätsmenge, etwa AttrOf0CUSTOMER"));
    }
    Ok(())
}

/// The key of the rows in a set, from the description of the service.
fn key_of(metadata: &str, set: &str) -> Vec<String> {
    let value = |e: &BytesStart, name: &str| {
        let a = e.try_get_attribute(name).ok()??;
        Some(a.value.into_owned())
    };
    let (mut kind, mut keys, mut within) = (None, Vec::<(String, String)>::new(), String::new());
    let mut r = quick_xml::Reader::from_str(metadata);
    while let Ok(event) = r.read_event() {
        let e = match event {
            Event::Start(e) | Event::Empty(e) => e,
            Event::Eof => break,
            _ => continue,
        };
        match e.local_name().as_ref() {
            "EntityType" => within = value(&e, "Name").unwrap_or_default(),
            "PropertyRef" => keys.extend(value(&e, "Name").map(|n| (within.clone(), n))),
            "EntitySet" if value(&e, "Name").as_deref() == Some(set) => kind = value(&e, "EntityType"),
            _ => {}
        }
    }
    let kind = kind.unwrap_or_default();
    let kind = kind.rsplit('.').next().unwrap_or_default();
    keys.into_iter().filter(|(k, n)| k == kind && !n.starts_with("ODQ_")).map(|k| k.1).collect()
}

fn message(set: &str, row: Map<String, Json>, number: usize) -> Message {
    let content = Some(Json::Object(row).to_string().into_bytes());
    Message { topic: set.into(), place: format!("Zeile {number} der Antwort"), time: Some(crate::runs::now()), key: None, content }
}

impl Stream for OData {
    fn check(&mut self) -> Result<String, String> {
        Ok(format!("{} Entitätsmengen sind da", self.topics()?.len()))
    }

    fn topics(&mut self) -> Result<Vec<(String, Option<u64>)>, String> {
        let v = self.json("", "", "")?;
        let sets = v.get("d").and_then(|d| d.get("EntitySets")).and_then(Json::as_array).ok_or("unter der Adresse antwortet kein Dienst mit OData in Version 2")?;
        // The links that were given out are no data.
        let names = sets.iter().filter_map(Json::as_str).filter(|n| !n.starts_with("DeltaLinksOf"));
        Ok(names.map(|n| (n.to_string(), None)).collect())
    }

    fn sample(&mut self, _: &str, set: &str, most: usize) -> Result<Vec<Message>, String> {
        check_set(set)?;
        // Without asking for changes, so that the service does not begin to collect them.
        let v = self.json(set, &format!("$top={most}"), &format!("odata.maxpagesize={most}"))?;
        Ok(page(v)?.0.into_iter().take(most).enumerate().map(|(i, r)| message(set, r, i + 1)).collect())
    }

    fn key(&mut self, set: &str) -> Result<Vec<String>, String> {
        Ok(key_of(&self.get("$metadata", "", false, "")?, set))
    }

    fn word(&self) -> &'static str {
        "entitaet"
    }

    fn read_again(&self) -> bool {
        true
    }

    fn read(&mut self, _: &str, set: &str, from: &Positions, most: usize) -> Result<Read, String> {
        check_set(set)?;
        let changes = from.get(CHANGES);
        let mut next = from.get(PAGES).or(changes).cloned();
        let mut out = Read { whole: next.is_none(), ..Read::default() };
        let mut sum = from.get(WHOLE).filter(|_| !out.whole).cloned().unwrap_or_default();
        let (prefer, pages) = ("odata.track-changes,", format!("odata.maxpagesize={PAGE}"));
        loop {
            let first = next.is_none();
            let link = next.take().unwrap_or_default();
            let v = self.json(set, &link, &if first { format!("{prefer}{pages}") } else { pages.clone() }).map_err(|e| match changes {
                Some(c) if *c == link => format!("{e}. Kennt der Dienst den Merker für Änderungen nicht mehr, dann lies die Tabelle neu: jssdb app ausfuehren PROJEKT --tabelle NAME"),
                _ => e,
            })?;
            let (rows, more, later) = page(v)?;
            for r in rows {
                let m = message(set, r, out.messages.len() + 1);
                sum = crate::build::checksum(&[sum.as_bytes(), m.content.as_deref().unwrap_or_default()].concat());
                out.messages.push(m);
            }
            if more.is_none() {
                // Changes always end with the next link. Without it some would be lost or come again.
                if later.is_none() && changes.is_some() {
                    return Err("der Dienst nennt nach den Änderungen keinen neuen Merker, deshalb wird nichts davon gespeichert".into());
                }
                out.positions = [later.map_or((WHOLE.to_string(), sum), |l| (CHANGES.to_string(), l))].into();
                return Ok(out);
            }
            if more.as_deref() == Some(link.as_str()) {
                return Err("der Dienst verweist von einer Seite auf dieselbe".into());
            }
            if out.messages.len() >= most {
                out.more = true;
                out.positions = [(WHOLE.to_string(), sum)].into_iter().chain(more.map(|m| (PAGES.to_string(), m))).chain(changes.map(|c| (CHANGES.to_string(), c.clone()))).collect();
                return Ok(out);
            }
            next = more;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_written_as_everywhere_else() {
        for (from, to) in [
            ("/Date(1767225600000)/", "2026-01-01"), ("/Date(1767258000000+0060)/", "2026-01-01T09:00:00Z"), ("/Date(-86400000)/", "1969-12-31"),
            ("PT08H30M05S", "08:30:05"), ("PTX", "PTX"), ("/Date()/", "/Date()/"), ("Kühl & Co", "Kühl & Co"),
        ] {
            assert_eq!(plain(Json::String(from.into())), Json::String(to.into()));
        }
    }

    #[test]
    fn addresses_are_taken_apart() {
        assert_eq!(service("odata:https://a@h/x/Y_SRV/?sap-client=100", &Trust::System).map(|s| s.url).as_deref(), Ok("https://h/x/Y_SRV"));
        for a in ["odata:https://h", "odata:https://h/", "https://h/x"] {
            assert!(service(a, &Trust::System).is_err() && check_address(a).is_err(), "{a}");
        }
        assert_eq!(query("$skiptoken='1'&sap-client=1", &[("sap-client".into(), "2".into()), ("$format".into(), "json".into())]), "$skiptoken='1'&sap-client=1&$format=json");
    }
}
