//! Storage for files in the cloud as a source: what speaks the protocol of Amazon S3, and Azure Blob
//! Storage. Files are listed and read, never written. Each request is signed here, so that no secret
//! leaves this computer.

use crate::build::{FIRST, hash_on};
use crate::connect::{Access, Trust};
use crate::disk::Reason;
use crate::http;
use crate::source::fits;
use crate::stream::Parts;
use aws_lc_rs::{digest, hmac};
use quick_xml::events::Event;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::{Agent, Proxy};

pub const S3: &str = "s3://";
pub const AZURE: &str = "azure://";
pub const EXAMPLE: &str = "s3://SCHLUESSEL@s3.eu-central-1.amazonaws.com/BUCKET";
const AZURE_EXAMPLE: &str = "azure://KONTO@KONTO.blob.core.windows.net/CONTAINER";

/// The one of Azure that this was written for.
const AZURE_VERSION: &str = "2021-12-02";

/// So long a server may say nothing.
const PATIENCE: Duration = Duration::from_secs(60);
/// A list of 1,000 names, or what is wrong.
const LARGEST: u64 = 64 << 20;
/// Each is remembered. More of them belong into folders.
const MOST: usize = 1_000_000;
/// A request is tried again after so many milliseconds if the server is busy or the connection broke.
const AGAIN: [u64; 3] = [500, 1500, 4000];

pub fn is_cloud(address: &str) -> bool {
    [S3, AZURE].iter().any(|p| address.starts_with(p))
}

/// A file that is there.
#[derive(Clone, Debug, PartialEq)]
pub struct Object {
    /// Below the folder of the address.
    pub name: String,
    pub size: u64,
    /// Changes whenever the content does.
    pub tag: String,
    /// What each `*` stands for, with a slash between them.
    pub star: String,
}

/// How to prove who asks.
enum Sign {
    Nobody,
    S3 { key: String, secret: String, region: String },
    /// With the key of the account.
    Shared { account: String, key: Vec<u8> },
    /// A signature that somebody made before, as it stands behind an address.
    Given(Vec<(String, String)>),
    /// An application of Entra ID, and its token with when it ends.
    Entra { url: String, client: String, secret: String, token: Mutex<Option<(String, Instant)>> },
}

/// An address, taken apart.
#[derive(Debug, PartialEq)]
struct Place {
    azure: bool,
    /// With the scheme, without a slash at the end.
    server: String,
    host: String,
    user: Option<String>,
    /// From the first slash to the bucket or container.
    root: String,
    /// The folder below it, empty or with a slash at the end.
    folder: String,
    region: String,
    /// Where an application gets its token, and its id.
    entra: Option<(String, String)>,
}

fn place(address: &str, trust: &Trust) -> Result<Place, String> {
    let azure = address.starts_with(AZURE);
    let (prefix, example) = if azure { (AZURE, AZURE_EXAMPLE) } else { (S3, EXAMPLE) };
    let wrong = |what: &str| format!("die Adresse muss so aussehen: {example}. {what}");
    let rest = address.strip_prefix(prefix).ok_or_else(|| wrong(""))?;
    let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
    let (server, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = server.rsplit_once('@').map_or(server, |s| s.1);
    let has_port = host.rsplit_once(':').is_some_and(|p| p.1.bytes().all(|b| b.is_ascii_digit()));
    // The same rules as for brokers.
    let with_port = format!("{prefix}{server}{}{}{options}", if has_port { "" } else { ":443" }, if options.is_empty() { "" } else { "?" });
    let parts = Parts::read(&with_port, prefix, example)?;
    if parts.servers.len() != 1 || !host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b)) {
        return Err(wrong("Nach dem @ steht genau ein Server"));
    }
    let mut folders: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if folders.is_empty() {
        return Err(wrong(if azure { "Der Name des Containers fehlt" } else { "Der Name des Buckets fehlt" }));
    }
    if folders.iter().any(|p| p.contains('*') || [".", ".."].contains(p) || p.contains(char::is_control)) {
        return Err(wrong("Der Ordner steht dort ohne *. Welche Dateien gemeint sind, sagt das Modell"));
    }
    let bucket = folders.remove(0);
    let folder = folders.iter().map(|f| format!("{f}/")).collect();
    let (mut region, mut tenant, mut client, mut sign_in) = (None, None, None, "login.microsoftonline.com");
    for (k, v) in &parts.options {
        // They become part of other addresses.
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:".contains(&b)) {
            return Err(wrong(&format!("Mit '{k}' stimmt etwas nicht")));
        }
        match *k {
            "region" if !azure => region = Some(v.to_string()),
            "mandant" if azure => tenant = Some(*v),
            "anwendung" if azure => client = Some(v.to_string()),
            "anmeldung" if azure => sign_in = v,
            _ => return Err(wrong(&format!("'{k}' gibt es hier nicht, nur {}", if azure { "mandant, anwendung und anmeldung" } else { "region" }))),
        }
    }
    let scheme = if parts.encrypted(trust) { "https" } else { "http" };
    let entra = match (tenant, client) {
        (None, None) => None,
        (Some(t), Some(c)) => {
            let local = ["localhost", "127.0.0.1"].contains(&sign_in.split(':').next().unwrap_or(""));
            Some((format!("{}://{sign_in}/{t}/oauth2/v2.0/token", if local { "http" } else { "https" }), c))
        }
        _ => return Err(wrong("'mandant' und 'anwendung' gehören zusammen")),
    };
    let user = parts.user.map(str::to_string);
    let root = match &user {
        // A server with one name for all accounts, such as a copy on this computer.
        Some(u) if azure && host.split(['.', ':']).next() != Some(u) => format!("/{u}/{}", http::encode(bucket)),
        _ => format!("/{}", http::encode(bucket)),
    };
    Ok(Place {
        azure, server: format!("{scheme}://{host}"), host: host.into(), user, root, folder,
        region: region.unwrap_or_else(|| region_of(host).unwrap_or("us-east-1").into()), entra,
    })
}

/// Amazon writes the region into the names of its servers, others have none.
fn region_of(host: &str) -> Option<&str> {
    let name = host.strip_suffix(".amazonaws.com").or_else(|| host.strip_suffix(".amazonaws.com.cn"))?;
    name.rsplit_once('.').map(|n| n.1).or_else(|| name.strip_prefix("s3-"))
}

pub fn check_address(address: &str) -> Result<(), String> {
    place(address, &Trust::System).map(|_| ())
}

/// Dates as both services want them, from one moment.
struct Now {
    /// `20270102T030405Z`
    basic: String,
    /// `Sat, 02 Jan 2027 03:04:05 GMT`
    long: String,
}

impl Now {
    fn of(t: jiff::Timestamp) -> Now {
        Now { basic: t.strftime("%Y%m%dT%H%M%SZ").to_string(), long: t.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string() }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hmac(key: &[u8], text: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text.as_bytes())
}

/// The SHA-256 of nothing, because no request has a body.
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// The header of version 4 of the signatures of Amazon. `path` and `query` are as they are sent, the query in order.
fn sign_s3((key, secret, region): (&str, &str, &str), host: &str, path: &str, query: &str, now: &Now) -> String {
    let day = &now.basic[..8];
    let scope = format!("{day}/{region}/s3/aws4_request");
    const SIGNED: &str = "host;x-amz-content-sha256;x-amz-date";
    let request = format!("GET\n{path}\n{query}\nhost:{host}\nx-amz-content-sha256:{EMPTY}\nx-amz-date:{}\n\n{SIGNED}\n{EMPTY}", now.basic);
    let text = format!("AWS4-HMAC-SHA256\n{}\n{scope}\n{}", now.basic, hex(digest::digest(&digest::SHA256, request.as_bytes()).as_ref()));
    let mut k = hmac(format!("AWS4{secret}").as_bytes(), day);
    for part in [region, "s3", "aws4_request", &text] {
        k = hmac(k.as_ref(), part);
    }
    format!("AWS4-HMAC-SHA256 Credential={key}/{scope}, SignedHeaders={SIGNED}, Signature={}", hex(k.as_ref()))
}

/// What the key of an account signs.
fn shared_text(account: &str, path: &str, query: &[(String, String)], tag: &str, now: &Now) -> String {
    let query: String = query.iter().map(|(k, v)| format!("\n{k}:{v}")).collect();
    format!("GET\n\n\n\n\n\n\n\n{tag}\n\n\n\nx-ms-date:{}\nx-ms-version:{AZURE_VERSION}\n/{account}{path}{query}", now.long)
}

/// What a request came to, and whether it may go better next time.
type Tried<T> = Result<T, (String, bool)>;

pub struct Cloud {
    place: Place,
    sign: Sign,
    agent: Agent,
}

impl Cloud {
    pub fn connect(a: &Access) -> Result<Cloud, String> {
        let mut place = place(&a.address, &a.trust)?;
        let secret = a.password.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let sign = match (place.azure, place.entra.take(), secret, &place.user) {
            (_, Some((url, client)), Some(s), _) => Sign::Entra { url, client, secret: s.into(), token: Mutex::default() },
            (_, Some(_), None, _) => return Err("das Geheimnis der Anwendung fehlt".into()),
            (false, _, Some(s), Some(u)) => Sign::S3 { key: u.clone(), secret: s.into(), region: place.region.clone() },
            (true, _, Some(s), _) if s.contains("sig=") => {
                // Some copy the whole address that the portal shows.
                let all = s.rsplit_once('?').map_or(s, |s| s.1).split('&').filter_map(|p| p.split_once('='));
                Sign::Given(all.map(|(k, v)| (k.to_string(), v.to_string())).collect())
            }
            (true, _, Some(s), Some(u)) => {
                use base64::Engine;
                let key = base64::engine::general_purpose::STANDARD.decode(s);
                Sign::Shared { account: u.clone(), key: key.map_err(|_| "das ist weder ein Zugriffsschlüssel des Kontos noch ein SAS-Token (mit sig=)")? }
            }
            (_, _, Some(_), None) => return Err("in der Adresse fehlt vor dem @, wem das Geheimnis gehört".into()),
            (_, _, None, Some(_)) if !place.azure => return Err("der geheime Zugriffsschlüssel fehlt. Ohne Anmeldung geht es nur ohne SCHLUESSEL@ in der Adresse".into()),
            (_, _, None, _) => Sign::Nobody,
        };
        Ok(Cloud { place, sign, agent: agent(&a.trust)? })
    }

    /// The token of an application, which holds for about an hour.
    fn token(&self) -> Tried<Option<String>> {
        let Sign::Entra { url, client, secret, token } = &self.sign else { return Ok(None) };
        let mut token = token.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((t, _)) = token.as_ref().filter(|t| t.1 > Instant::now()) {
            return Ok(Some(t.clone()));
        }
        let form = [("grant_type", "client_credentials"), ("client_id", client), ("client_secret", secret), ("scope", "https://storage.azure.com/.default")];
        let mut answer = self.agent.post(url).send_form(form).map_err(|e| (format!("Entra ID ist nicht erreichbar: {e}"), true))?;
        let (status, body) = (answer.status().as_u16(), answer.body_mut().with_config().limit(LARGEST).read_to_string());
        let body: Json = body.ok().and_then(|b| serde_json::from_str(&b).ok()).unwrap_or_default();
        let Some(new) = body["access_token"].as_str().filter(|_| status == 200) else {
            // AADSTS7000215 and so on; the description would name the application and more.
            let why = body["error_codes"][0].as_i64().map_or(String::new(), |c| format!(" (AADSTS{c})"));
            return Err((format!("Entra ID nimmt die Anwendung nicht an{why}. Stimmen Mandant, Anwendungs-ID und Geheimnis, und ist das Geheimnis noch gültig?"), status >= 500 || status == 429));
        };
        let seconds = body["expires_in"].as_u64().unwrap_or(0).saturating_sub(300);
        *token = Some((new.into(), Instant::now() + Duration::from_secs(seconds.min(86_400))));
        Ok(Some(new.into()))
    }

    /// Ask for something below the bucket. With a `tag` only if it is still the same.
    fn ask(&self, name: &str, query: &[(&str, &str)], tag: &str) -> Tried<ureq::http::Response<ureq::Body>> {
        let path = name.split('/').map(http::encode).collect::<Vec<_>>().join("/");
        let path = if path.is_empty() && self.place.azure { self.place.root.clone() } else { format!("{}/{path}", self.place.root) };
        let mut query: Vec<(String, String)> = query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        query.sort();
        let now = Now::of(jiff::Timestamp::now());
        let signed: Vec<String> = query.iter().map(|(k, v)| format!("{}={}", http::encode(k), http::encode(v))).collect();
        let mut line = signed.join("&");
        let mut headers: Vec<(&str, String)> = Vec::new();
        if !tag.is_empty() {
            headers.push(("If-Match", tag.into()));
        }
        if self.place.azure {
            headers.extend([("x-ms-version", AZURE_VERSION.into()), ("x-ms-date", now.long.clone())]);
        }
        match &self.sign {
            Sign::Nobody => {}
            Sign::S3 { key, secret, region } => headers.extend([
                ("x-amz-date", now.basic.clone()),
                ("x-amz-content-sha256", EMPTY.into()),
                ("Authorization", sign_s3((key, secret, region), &self.place.host, &path, &line, &now)),
            ]),
            Sign::Shared { account, key } => {
                use base64::Engine;
                let text = shared_text(account, &path, &query, tag, &now);
                let signature = base64::engine::general_purpose::STANDARD.encode(hmac(key, &text));
                headers.push(("Authorization", format!("SharedKey {account}:{signature}")));
            }
            Sign::Given(all) => line = signed.into_iter().chain(all.iter().map(|(k, v)| format!("{k}={v}"))).collect::<Vec<_>>().join("&"),
            Sign::Entra { .. } => headers.push(("Authorization", format!("Bearer {}", self.token()?.unwrap_or_default()))),
        }
        let url = format!("{}{path}{}{line}", self.place.server, if line.is_empty() { "" } else { "?" });
        let mut request = self.agent.get(&url).header("Host", &self.place.host).header("Accept-Encoding", "identity");
        for (k, v) in &headers {
            request = request.header(*k, v);
        }
        let answer = request.call().map_err(unreachable)?;
        let status = answer.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(answer);
        }
        let region = answer.headers().get("x-amz-bucket-region").and_then(|r| r.to_str().ok()).map(str::to_string);
        let body = answer.into_body().into_with_config().limit(LARGEST).read_to_string().unwrap_or_default();
        Err((self.complaint(status, &body, region), matches!(status, 408 | 429 | 500 | 502 | 503 | 504)))
    }

    /// What the service says is wrong, in words that say what to do.
    fn complaint(&self, status: u16, body: &str, region: Option<String>) -> String {
        let said = parse(body, "").map(|p| p.1).unwrap_or_default();
        let code = said.get("Code").map_or("", String::as_str);
        let what = if self.place.azure { "Container" } else { "Bucket" };
        match code {
            "InvalidAccessKeyId" | "SignatureDoesNotMatch" | "AuthenticationFailed" | "InvalidSecurity" => "Zugriffsschlüssel oder Geheimnis stimmen nicht oder gelten nicht mehr".into(),
            "RequestTimeTooSkewed" => "die Uhr dieses Rechners geht zu sehr falsch".into(),
            "NoSuchBucket" | "ContainerNotFound" => format!("den {what} gibt es dort nicht"),
            "InvalidObjectState" | "BlobArchived" => "die Datei liegt im Archiv und muss dort erst zurückgeholt werden".into(),
            "PermanentRedirect" | "AuthorizationHeaderMalformed" | "TemporaryRedirect" | "IllegalLocationConstraintException" => {
                let region = said.get("Region").cloned().or(region).filter(|r| r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
                format!("der {what} gehört zu einer anderen Region{}. Ändere die Adresse", region.map_or(String::new(), |r| format!(": {r}")))
            }
            _ => {
                let more = match said.get("Message") {
                    Some(m) => format!(" ({code}: {})", m.split(['\n', '\r']).next().unwrap_or("").chars().filter(|c| !c.is_control()).take(300).collect::<String>()),
                    None => String::new(),
                };
                match status {
                    301..=308 => format!("der Server verweist auf eine andere Adresse. Trag diese als Quelle ein{more}"),
                    401 | 403 => format!("der Zugang reicht nicht, um das zu lesen. Nötig sind Auflisten und Lesen{more}"),
                    404 => format!("das gibt es dort nicht{more}"),
                    412 => "die Datei wurde geändert, während sie gelesen wurde".into(),
                    _ => format!("der Server meldet Fehler {status}{more}"),
                }
            }
        }
    }

    /// Files whose names begin with `start`, page after page. `flat`: only those directly in the folder.
    fn list(&self, start: &str, flat: bool, each: &mut dyn FnMut(Object) -> Result<bool, String>) -> Result<(), String> {
        let azure = self.place.azure;
        let start = format!("{}{start}", self.place.folder);
        let mut next = String::new();
        loop {
            let mut query = if azure { vec![("restype", "container"), ("comp", "list")] } else { vec![("list-type", "2"), ("encoding-type", "url")] };
            query.extend([("prefix", start.as_str()), ("delimiter", "/"), (if azure { "marker" } else { "continuation-token" }, &next)].into_iter()
                .filter(|(k, v)| !v.is_empty() && (flat || *k != "delimiter")));
            let body = patiently(|| {
                let answer = self.ask("", &query, "")?;
                answer.into_body().into_with_config().limit(LARGEST).read_to_string().map_err(unreachable)
            })?;
            let (root, item) = if azure { ("EnumerationResults", "Blob") } else { ("ListBucketResult", "Contents") };
            let odd = || format!("unter der Adresse antwortet etwas anderes als {}", if azure { "Azure Blob Storage" } else { "ein Speicher mit dem Protokoll von S3" });
            let (items, about) = parse(&body, item).filter(|_| body.contains(&format!("<{root}"))).ok_or_else(odd)?;
            let coded = about.get("EncodingType").is_some_and(|e| e == "url");
            for mut o in items {
                let name = o.remove(if azure { "Name" } else { "Key" }).ok_or_else(odd)?;
                let name = match () {
                    _ if coded => http::decode(&name).map_err(|_| odd())?,
                    _ if o.contains_key(ENCODED) => http::decode(&name.replace('+', "%2B")).map_err(|_| odd())?,
                    _ => name,
                };
                // Folders can be files without content.
                let is_folder = name.ends_with('/') || o.get("ResourceType").is_some_and(|t| t == "directory");
                let Some(name) = name.strip_prefix(&self.place.folder).filter(|n| !n.is_empty() && !is_folder) else { continue };
                let size = o.get(if azure { "Content-Length" } else { "Size" }).and_then(|s| s.parse().ok()).ok_or_else(odd)?;
                let tag = o.remove(if azure { "Etag" } else { "ETag" }).ok_or_else(odd)?;
                if !each(Object { name: name.into(), size, tag, star: String::new() })? {
                    return Ok(());
                }
            }
            let more = about.get(if azure { "NextMarker" } else { "NextContinuationToken" }).cloned().unwrap_or_default();
            let more = if azure || about.get("IsTruncated").is_some_and(|t| t == "true") { more } else { String::new() };
            if more.is_empty() {
                return Ok(());
            }
            if more == next {
                return Err("der Server verweist von einer Seite der Liste auf dieselbe".into());
            }
            next = more;
        }
    }

    pub fn check(&self) -> Result<(), String> {
        self.list("", false, &mut |_| Ok(false))
    }

    /// The files that fit a pattern, by name, and how many were left out because nobody can write their names down.
    pub fn find(&self, pattern: &str) -> Result<(Vec<Object>, usize), String> {
        let (start, flat) = match pattern.find('*') {
            None => (pattern, true),
            // The name itself is compared here, because capitals make no difference.
            Some(at) => (pattern[..at].rsplit_once('/').map_or("", |s| &pattern[..s.0.len() + 1]), !pattern[at..].contains('/')),
        };
        let (mut out, mut strange) = (Vec::new(), 0);
        self.list(start, flat, &mut |mut o| {
            if let Some(star) = stars(pattern, &o.name) {
                if o.name.contains(char::is_control) {
                    strange += 1;
                } else if out.len() == MOST {
                    return Err(format!("auf '{pattern}' passen mehr als eine Million Dateien. Verteile sie auf Ordner oder Tabellen"));
                } else {
                    o.star = star;
                    out.push(o);
                }
            }
            Ok(true)
        })?;
        out.sort_by_cached_key(|o| (o.name.to_ascii_lowercase(), o.name.clone()));
        Ok((out, strange))
    }

    /// Patterns for what is there, each with the number of files and their size, and whether that is everything.
    pub fn overview(&self) -> Result<(Vec<(String, usize, u64)>, bool), String> {
        const LOOKED_AT: usize = 100_000;
        let (mut groups, mut seen) = (BTreeMap::<String, (usize, u64, String)>::new(), 0);
        self.list("", false, &mut |o| {
            seen += 1;
            let g = groups.entry(group(&o.name)).or_insert((0, 0, o.name.clone()));
            (g.0, g.1) = (g.0 + 1, g.1 + o.size);
            Ok(seen < LOOKED_AT)
        })?;
        let shown = |s: String| s.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
        let all = groups.into_iter().map(|(pattern, (n, size, name))| (shown(if n == 1 { name } else { pattern }), n, size));
        Ok((all.collect(), seen < LOOKED_AT))
    }

    /// Write the content to a new file each time `open` is called, and return its checksum.
    pub fn fetch(&self, o: &Object, mut open: impl FnMut() -> std::io::Result<std::fs::File>) -> Result<String, String> {
        patiently(|| {
            let full = |e: std::io::Error| (format!("die Datei lässt sich nicht zwischenspeichern: {}", e.reason()), false);
            let mut to = open().map_err(full)?;
            let answer = self.ask(&format!("{}{}", self.place.folder, o.name), &[], &o.tag)?;
            // Such a file has another size once it is unpacked.
            let packed = answer.headers().contains_key("content-encoding");
            let mut from = answer.into_body().into_reader();
            let (mut sum, mut bytes, mut size) = (FIRST, vec![0; 1 << 18], 0);
            loop {
                match from.read(&mut bytes) {
                    Ok(0) => break,
                    Ok(n) => {
                        to.write_all(&bytes[..n]).map_err(full)?;
                        (sum, size) = (hash_on(sum, &bytes[..n]), size + n as u64);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => return Err((format!("die Übertragung ist abgebrochen: {e}"), true)),
                }
            }
            if size != o.size && !packed {
                return Err((format!("es kamen {size} Bytes statt {}", o.size), true));
            }
            Ok(format!("{sum:032x}"))
        })
    }
}

/// Try again what may go better next time.
fn patiently<T>(mut act: impl FnMut() -> Tried<T>) -> Result<T, String> {
    for wait in AGAIN {
        match act() {
            Err((_, true)) => std::thread::sleep(Duration::from_millis(wait)),
            done => return done.map_err(|e| e.0),
        }
    }
    act().map_err(|e| e.0)
}

/// No address, since it can have a signature in it.
fn unreachable(e: ureq::Error) -> (String, bool) {
    let again = !matches!(e, ureq::Error::HostNotFound | ureq::Error::BadUri(_) | ureq::Error::Http(_) | ureq::Error::Rustls(_) | ureq::Error::BodyExceedsLimit(_));
    let why = if matches!(e, ureq::Error::BadUri(_) | ureq::Error::Http(_)) { "die Adresse ist ungültig".into() } else { e.to_string() };
    (format!("der Server ist nicht erreichbar: {why}"), again)
}

fn agent(trust: &Trust) -> Result<Agent, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = match trust {
        Trust::Authority(pem) => {
            let all = CertificateDer::pem_slice_iter(pem.as_bytes()).map(|c| c.map(|c| Certificate::from_der(&c).to_owned()));
            RootCerts::from(all.collect::<Result<Vec<_>, _>>().map_err(|e| format!("--ca: {e}"))?)
        }
        _ => RootCerts::PlatformVerifier,
    };
    let config = Agent::config_builder()
        .tls_config(TlsConfig::builder().root_certs(roots).unversioned_rustls_crypto_provider(provider).build())
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(PATIENCE))
        .timeout_per_read(Some(PATIENCE))
        .http_status_as_error(false)
        // Nobody else may learn what is asked for.
        .max_redirects(0)
        // The cloud is outside, and companies let nobody out without one.
        .proxy(Proxy::try_from_env())
        .user_agent("jssdb");
    Ok(config.build().new_agent())
}

/// What the stars of a pattern stand for, with a slash between them, if a name fits. Each part of a path may have one.
pub fn stars(pattern: &str, name: &str) -> Option<String> {
    let (mut parts, mut names) = (pattern.split('/').peekable(), name.split('/'));
    let mut out: Vec<&str> = Vec::new();
    while let Some(p) = parts.next() {
        let n = names.next()?;
        if p.contains('*') {
            out.push(fits(p, n)?);
        } else if p != n && !(parts.peek().is_none() && p.eq_ignore_ascii_case(n) && pattern.contains('*')) {
            return None;
        }
    }
    names.next().is_none().then(|| out.join("/"))
}

/// A pattern for files like this one: in the same folder with the same ending. Folders like `jahr=2027` say a value
/// of a column, as programs for large amounts of data write them, so others stand beside them.
fn group(name: &str) -> String {
    let (folder, last) = name.rsplit_once('/').map_or(("", name), |f| f);
    let folders = folder.split('/').filter(|f| !f.is_empty()).map(|f| match f.split_once('=') {
        Some((k, _)) if !k.is_empty() => format!("{k}=*/"),
        _ => format!("{f}/"),
    });
    let end = last.rsplit_once('.').filter(|e| !e.0.is_empty()).map_or(String::new(), |e| format!(".{}", e.1.to_ascii_lowercase()));
    folders.collect::<String>() + "*" + &end
}

/// Stands beside a name of Azure that is written in another way because XML cannot have it.
const ENCODED: &str = "(Encoded)";

/// The texts in each element `item` by the names of the innermost elements, and those outside of them.
fn parse(xml: &str, item: &str) -> Option<(Vec<BTreeMap<String, String>>, BTreeMap<String, String>)> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let (mut items, mut about) = (Vec::new(), BTreeMap::new());
    let (mut inside, mut text, mut any) = (None::<BTreeMap<String, String>>, String::new(), false);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) => {
                any = true;
                text.clear();
                if e.local_name().as_ref() == item {
                    inside = Some(BTreeMap::new());
                } else if let Some(i) = &mut inside && e.try_get_attribute("Encoded").ok()?.is_some_and(|a| &*a.value == "true") {
                    i.insert(ENCODED.into(), String::new());
                }
            }
            Event::Text(t) => text.push_str(&t.xml10_content()),
            Event::CData(t) => text.push_str(&t.xml10_content()),
            Event::GeneralRef(r) => match r.resolve_char_ref().ok()? {
                Some(c) => text.push(c),
                None => text.push_str(quick_xml::escape::resolve_predefined_entity(r.as_ref())?),
            },
            Event::End(e) => {
                if e.local_name().as_ref() == item {
                    items.extend(inside.take());
                } else {
                    inside.as_mut().unwrap_or(&mut about).entry(e.local_name().as_ref().into()).or_insert_with(|| std::mem::take(&mut text));
                }
                text.clear();
            }
            Event::Eof => return any.then_some((items, about)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_signed_as_amazon_describes_it() {
        // The example "GET Bucket (List Objects)" in the documentation of version 4 of the signatures.
        let now = Now::of("2013-05-24T00:00:00Z".parse().unwrap());
        let who = ("AKIAIOSFODNN7EXAMPLE", "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1");
        let got = sign_s3(who, "examplebucket.s3.amazonaws.com", "/", "max-keys=2&prefix=J", &now);
        assert!(got.ends_with("Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"), "{got}");
        assert_eq!(hex(digest::digest(&digest::SHA256, b"").as_ref()), EMPTY);
        assert_eq!(now.long, "Fri, 24 May 2013 00:00:00 GMT");
    }

    #[test]
    fn addresses_are_taken_apart() {
        let p = |a: &str| place(a, &Trust::System).unwrap();
        let a = p("s3://AKIA@s3.eu-central-1.amazonaws.com/firma/export/erp/");
        assert_eq!((a.server.as_str(), a.root.as_str(), a.folder.as_str(), a.region.as_str()), ("https://s3.eu-central-1.amazonaws.com", "/firma", "export/erp/", "eu-central-1"));
        assert_eq!([p("s3://s3.dualstack.eu-west-1.amazonaws.com/b").region, p("s3://a@minio.firma.de:9000/b?region=hier").region, p("s3://a@x.de/b").region], ["eu-west-1", "hier", "us-east-1"]);
        assert_eq!(p("s3://a@127.0.0.1:9000/b").server, "http://127.0.0.1:9000");
        assert_eq!(place("s3://a@h/b", &Trust::Unencrypted).unwrap().server, "http://h");
        let a = p("azure://konto@konto.blob.core.windows.net/daten?mandant=m-1&anwendung=a-1");
        assert_eq!((a.root.as_str(), a.entra.unwrap()), ("/daten", ("https://login.microsoftonline.com/m-1/oauth2/v2.0/token".into(), "a-1".into())));
        assert_eq!(p("azure://konto@127.0.0.1:10000/daten").root, "/konto/daten");
        for a in [
            "s3://a@h", "s3://a:b@h/c", "s3://a@h,i/c", "s3://a@h/b/*", "s3://a@h/b/../c", "s3://a@h/b?mandant=x", "azure://a@h/b?region=x", "azure://a@h/b?mandant=x",
            "s3://a@h/b?region=x/y", "s3:///b", "s3://a@h x/b",
        ] {
            assert!(place(a, &Trust::System).is_err(), "{a}");
        }
    }

    #[test]
    fn patterns_may_have_a_star_in_each_part() {
        for (pattern, name, star) in [
            ("umsatz/*.csv", "umsatz/Nord.CSV", Some("Nord")), ("umsatz/*.csv", "umsatz/alt/Nord.csv", None), ("*.csv", "a.csv", Some("a")), ("*.csv", "x/a.csv", None),
            ("u/jahr=*/monat=*/*.parquet", "u/jahr=2026/monat=01/p-0.parquet", Some("2026/01/p-0")), ("u/*/stand.csv", "u/x/Stand.csv", Some("x")),
            ("u/stand.csv", "u/stand.csv", Some("")), ("u/stand.csv", "u/Stand.csv", None), ("U/*", "u/a", None), ("*/*", "a/.b", None), ("a*", "a", Some("")),
        ] {
            assert_eq!(stars(pattern, name).as_deref(), star, "{pattern} {name}");
        }
        assert_eq!([group("a/jahr=2026/x.Parquet"), group("x.csv"), group("a/_SUCCESS"), group("a/.x")], ["a/jahr=*/*.parquet", "*.csv", "a/*", "a/*"]);
    }

    #[test]
    fn lists_are_read_with_every_kind_of_name() {
        let xml = "<?xml version=\"1.0\"?><R xmlns=\"x\"><M>a</M><C><Key>K&amp;L &#252;.csv</Key><Owner><ID>7</ID></Owner></C><C><Key Encoded=\"true\">a%0Ab</Key></C><N/></R>";
        let (items, about) = parse(xml, "C").unwrap();
        assert_eq!((items[0]["Key"].as_str(), items[0]["ID"].as_str(), about["M"].as_str()), ("K&L ü.csv", "7", "a"));
        assert!(items[1].contains_key(ENCODED) && !items[0].contains_key(ENCODED));
        assert!(parse("", "C").is_none() && parse("<a><b></a>", "C").is_none());
    }
}
