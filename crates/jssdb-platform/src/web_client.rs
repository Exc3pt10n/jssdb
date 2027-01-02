//! Asking services over HTTP, for all sources that are reached that way: whom to believe, where the
//! secret may go, and how long to wait.

// The sources that use all of it come one after the other.
#![allow(dead_code)]

use crate::connect::Trust;
use crate::stream::Parts;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use serde_json::Value as Json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use ureq::http::{HeaderMap, Response};
use ureq::tls::{Certificate, RootCerts, TlsConfig};
use ureq::{Agent, Body};

/// The way to a service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
    /// In the own network.
    Direct,
    /// Over the proxy in `HTTPS_PROXY`, if there is one and `NO_PROXY` does not name the service.
    Proxy,
}

/// The way for a service that may be anywhere. No proxy leads back to this computer.
pub fn way(url: &str) -> Way {
    let host = url.split_once("://").map_or(url, |u| u.1).split('/').next().unwrap_or("");
    let host = host.rsplit_once(':').filter(|h| h.1.bytes().all(|b| b.is_ascii_digit())).map_or(host, |h| h.0);
    if ["localhost", "127.0.0.1", "[::1]"].contains(&host) { Way::Direct } else { Way::Proxy }
}

/// Asks and answers. Every status is an answer, and a redirect too: whoever redirects could have the
/// secret sent elsewhere. `patience` is for a whole answer; a single request can have another one.
pub fn agent(trust: &Trust, way: Way, patience: Duration) -> Result<Agent, String> {
    let roots = match trust {
        Trust::Authority(pem) => {
            let all = CertificateDer::pem_slice_iter(pem.as_bytes()).map(|c| c.map(|c| Certificate::from_der(&c).to_owned()));
            let all: Vec<_> = all.collect::<Result<_, _>>().map_err(|e| format!("--ca: {e}"))?;
            if all.is_empty() {
                return Err("--ca: darin steht kein Zertifikat im PEM-Format".into());
            }
            RootCerts::from(all)
        }
        _ => RootCerts::PlatformVerifier,
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = Agent::config_builder()
        .tls_config(TlsConfig::builder().root_certs(roots).unversioned_rustls_crypto_provider(provider).build())
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(patience))
        .http_status_as_error(false)
        .max_redirects(0)
        .user_agent("jssdb");
    // Otherwise the proxy comes from the environment.
    let config = if way == Way::Direct { config.proxy(None) } else { config };
    Ok(config.build().new_agent())
}

/// An address such as `PREFIXhttps://USER@SERVER:PORT/PATH?a=b`, taken apart.
#[derive(Debug, PartialEq)]
pub struct Address {
    /// Without the user and without a slash at the end.
    pub url: String,
    pub user: Option<String>,
    pub options: Vec<(String, String)>,
}

impl Address {
    /// `example` begins with `prefix`. Whether it may be unencrypted depends on `trust`.
    pub fn read(address: &str, prefix: &str, example: &str, trust: &Trust) -> Result<Address, String> {
        let wrong = |what: &str| format!("die Adresse muss so aussehen: {example}. {what}");
        let rest = address.strip_prefix(prefix).ok_or_else(|| wrong(""))?;
        let (scheme, rest) = rest.split_once("://").filter(|s| ["http", "https"].contains(&s.0)).ok_or_else(|| wrong(""))?;
        let (rest, options) = rest.split_once('?').unwrap_or((rest, ""));
        let (server, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = server.rsplit_once('@').map_or(server, |s| s.1);
        // Only an address of version 6 has colons of its own, and stands in brackets.
        let port = match host.rsplit_once(':').filter(|p| !p.1.contains(']')) {
            Some(_) => "",
            None if scheme == "https" => ":443",
            None => ":80",
        };
        // The same rules as for brokers.
        let shown = format!("{scheme}://{server}{port}");
        let parts = Parts::read(&shown, &format!("{scheme}://"), example)?;
        if parts.servers.len() != 1 || !is_plain(path) || !is_plain(options) || !is_plain(host) {
            return Err(wrong("Leerzeichen und Umlaute gehen nur als %20 und so weiter"));
        }
        if scheme == "http" && !parts.is_local() && *trust != Trust::Unencrypted {
            return Err("ohne Verschlüsselung (https) könnte jemand das Passwort und die Daten mitlesen. Wenn es nicht anders geht, erlaubt es '--unverschluesselt'".into());
        }
        if scheme == "https" && *trust == Trust::Unencrypted {
            return Err(format!("'--unverschluesselt' geht nur mit einer Adresse, die mit {prefix}http:// beginnt"));
        }
        if let Some(o) = options.split('&').find(|o| is_secret(o)) {
            return Err(format!("'{}' sieht aus wie ein Geheimnis. Es gehört nicht in die Adresse, sonst ist es überall zu lesen", o.split('=').next().unwrap_or("")));
        }
        let options = options.split('&').filter_map(|o| o.split_once('=')).map(|(k, v)| (k.into(), v.into())).collect();
        let url = format!("{scheme}://{host}/{path}").trim_end_matches('/').to_string();
        Ok(Address { url, user: parts.user.map(str::to_string), options })
    }

    /// Whether an address can be one, before it is known whether it may be unencrypted.
    pub fn check(address: &str, prefix: &str, example: &str) -> Result<Address, String> {
        let open = address.strip_prefix(prefix).is_some_and(|a| a.starts_with("http://"));
        Address::read(address, prefix, example, if open { &Trust::Unencrypted } else { &Trust::System })
    }
}

/// Whether text can be a part of an address as it is.
pub fn is_plain(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_graphic() && !matches!(c, '"' | '<' | '>' | '\\' | '#'))
}

/// The name of a parameter, as the service reads it.
fn name_of(option: &str) -> String {
    let name = option.split('=').next().unwrap_or("").as_bytes();
    let (mut out, mut i) = (Vec::new(), 0);
    while i < name.len() {
        let code = name.get(i + 1..i + 3).filter(|_| name[i] == b'%').and_then(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok());
        out.push(code.unwrap_or(name[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn simple(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_lowercase()
}

/// Whether a parameter or header such as `_method=DELETE` makes many services take a question for
/// something else. `method` alone is a name like others.
pub fn is_method(option: &str) -> bool {
    let (name, short) = (name_of(option), simple(&name_of(option)));
    short == "method" && name != "method" || ["methodoverride", "httpmethod", "overridemethod"].iter().any(|w| short.contains(w))
}

/// Whether a parameter such as `api_key=...` is one that nobody else may read.
pub fn is_secret(option: &str) -> bool {
    let name = simple(&name_of(option));
    ["token", "secret", "password", "passwort", "passwd", "apikey", "accesskey", "signature"].iter().any(|w| name.contains(w)) || ["key", "sig", "auth", "pwd"].contains(&name.as_str())
}

/// As a part of an address or a form.
pub fn encoded(s: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~".contains(&b);
    s.bytes().map(|b| if plain(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}

/// What a service says, without the secrets that it may repeat and in one line.
pub fn harmless(text: &str, secrets: &[&str]) -> String {
    let mut text: String = text.to_string();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        let url = encoded(s);
        let inside = Json::String(s.to_string()).to_string();
        let code = BASE64_STANDARD.encode(s);
        let xml = s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        for form in [*s, &xml, &url, &url.replace("%20", "+"), &url.to_lowercase(), &inside[1..inside.len() - 1], &code] {
            text = text.replace(form, "...");
        }
    }
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The header `Authorization` for a user with a password.
pub fn basic(user: &str, password: Option<&str>) -> String {
    format!("Basic {}", BASE64_STANDARD.encode(format!("{user}:{}", password.unwrap_or(""))))
}

/// Why there is no answer.
pub fn unreachable(url: &str, way: Way, e: &ureq::Error) -> String {
    let proxied = way == Way::Proxy && ureq::Proxy::try_from_env().zip(url.parse().ok()).is_some_and(|(p, uri)| !p.is_no_proxy(&uri));
    let proxy = if proxied { ". Der Weg dorthin führt über den Proxy aus HTTPS_PROXY. Steht der Dienst im eigenen Netz, gehört sein Name in NO_PROXY" } else { "" };
    format!("der Dienst ist nicht erreichbar: {e}{proxy}")
}

/// No message to a program that signs in is longer.
const TOKEN: u64 = 1 << 20;

/// What a program gets that signs in with an id and a secret of its own (OAuth 2, client credentials),
/// and until when it may use it.
pub fn token(agent: &Agent, url: &str, (id, secret): (&str, &str), scope: Option<&str>) -> Result<(String, Instant), String> {
    let asked = Instant::now();
    let mut form = vec![("grant_type", "client_credentials")];
    form.extend(scope.map(|s| ("scope", s)));
    let failed = |e: ureq::Error| format!("Anmeldung: {}", unreachable(url, way(url), &e));
    let in_body: Vec<_> = form.iter().copied().chain([("client_id", id), ("client_secret", secret)]).collect();
    let mut answer = patiently(|| agent.post(url).send_form(in_body.iter().copied())).map_err(failed)?;
    if [400, 401].contains(&answer.status().as_u16()) {
        // Some want both only in the header.
        let other = agent.post(url).header("Authorization", basic(&encoded(id), Some(&encoded(secret)))).send_form(form.iter().copied()).map_err(failed)?;
        if other.status() == 200 {
            answer = other;
        }
    }
    let status = answer.status().as_u16();
    let text = answer.body_mut().with_config().limit(TOKEN).read_to_string().map_err(failed)?;
    let v: Json = serde_json::from_str(&text).unwrap_or_default();
    let Some(token) = v["access_token"].as_str().filter(|t| (200..300).contains(&status) && !t.is_empty() && is_plain(t)) else {
        let why = v["error_description"].as_str().or(v["error"].as_str()).map_or(String::new(), |w| format!(": {}", harmless(w, &[secret]).chars().take(300).collect::<String>()));
        return Err(format!("die Anmeldung bei {url} ist abgelehnt (Status {status}){why}"));
    };
    let seconds = v["expires_in"].as_u64().or_else(|| v["expires_in"].as_str()?.parse().ok()).unwrap_or(300).min(86_400);
    // Time enough to ask with it.
    Ok((token.into(), asked + Duration::from_secs(seconds - (seconds / 4).min(60))))
}

/// How long to wait before the next try. The last one is final.
const WAITS: [u64; 5] = [1, 3, 8, 20, 45];
/// So often a connection is tried again that did not come about.
const CONNECTS: usize = 2;
/// A service that wants longer pauses than these together has to wait for the next run.
const LONGEST: u64 = 5 * 60;

/// How many seconds the service asks to wait: a number or a point in time.
fn retry_after(head: &HeaderMap) -> Option<u64> {
    let v = head.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(n) = v.parse::<f64>() {
        return Some(n.clamp(0.0, 1e9).ceil() as u64);
    }
    let at = jiff::fmt::rfc2822::parse(v).ok()?.timestamp();
    Some(at.as_second().saturating_sub(jiff::Timestamp::now().as_second()).max(0) as u64)
}

/// Whether a failure may be over in a moment. A wrong certificate stays wrong.
pub fn passes(e: &ureq::Error) -> bool {
    match e {
        ureq::Error::Io(e) => !e.get_ref().is_some_and(|e| e.is::<rustls::Error>()),
        ureq::Error::ConnectionFailed | ureq::Error::HostNotFound => true,
        _ => false,
    }
}

/// Ask until there is an answer that counts. A service that has too much to do says so, and most
/// services in the cloud allow only so many questions in a minute. Only for questions that change nothing.
pub fn patiently(mut ask: impl FnMut() -> Result<Response<Body>, ureq::Error>) -> Result<Response<Body>, ureq::Error> {
    let mut waited = 0;
    for (i, wait) in WAITS.into_iter().enumerate() {
        let done = ask();
        let wait = match &done {
            Ok(a) if [429, 502, 503, 504].contains(&a.status().as_u16()) => retry_after(a.headers()).unwrap_or(wait),
            Err(e) if i < CONNECTS && passes(e) => wait,
            _ => return done,
        };
        waited += wait;
        if waited > LONGEST {
            return done;
        }
        // Gives the connection back before the pause.
        drop(done);
        std::thread::sleep(Duration::from_secs(wait));
    }
    ask()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    #[test]
    fn addresses_are_taken_apart() {
        let read = |a: &str, t: &Trust| Address::read(a, "odata:", "odata:https://SERVER/PFAD", t);
        let is = |url: &str, user: Option<&str>, options: usize| (url.to_string(), user.map(str::to_string), options);
        let of = |a: &str, t: &Trust| read(a, t).map(|a| (a.url, a.user, a.options.len()));
        assert_eq!(of("odata:https://a@h/x/Y_SRV/?sap-client=100", &Trust::System), Ok(is("https://h/x/Y_SRV", Some("a"), 1)));
        assert_eq!(of("odata:https://a@b.de@h:44300", &Trust::System), Ok(is("https://h:44300", Some("a@b.de"), 0)));
        assert_eq!(of("odata:http://127.0.0.1:80/x", &Trust::System), Ok(is("http://127.0.0.1:80/x", None, 0)));
        assert!(read("odata:http://h/x", &Trust::System).unwrap_err().contains("--unverschluesselt"));
        assert!(read("odata:https://h/x", &Trust::Unencrypted).unwrap_err().contains("odata:http://"));
        assert!(read("odata:http://h/x", &Trust::Unencrypted).is_ok());
        assert!(Address::check("odata:http://h/x", "odata:", "").is_ok());
        assert_eq!(of("odata:https://[::1]/x", &Trust::System), Ok(is("https://[::1]/x", None, 0)));
        assert_eq!(harmless("a b&c=\"d\n\u{1b}[0m a+b%26c%3D%22d a b&c=\\\"d", &["a b&c=\"d", ""]), "...  [0m ... ...");
        for a in ["odata:https://a:b@h/x", "odata:ftp://h/x", "odata:https://h/x y", "https://h/x", "odata:https://h,i/x", "odata:https:///x", "odata:https://h/ü", "odata:https://h/x#y", "odata:https://h?x#y", "odata:https://a@b\\c/x",
            "odata:https://h:99999/x", "odata:https://h:abc/x", "odata:https://h:/x", "odata:https://[::1]:abc/x", "odata:https://h/x?api_key=a", "odata:https://h/x?a=b&token=c"] {
            assert!(read(a, &Trust::System).is_err(), "{a}");
        }
        for (url, want) in [("http://localhost:80/x", Way::Direct), ("https://127.0.0.1", Way::Direct), ("http://[::1]:5/x", Way::Direct), ("https://localhost.firma.de/x", Way::Proxy), ("https://firma.de", Way::Proxy)] {
            assert_eq!(way(url), want, "{url}");
        }
        assert_eq!(basic("leser", Some("geheim")), "Basic bGVzZXI6Z2VoZWlt");
    }

    #[test]
    fn names_that_change_the_question_are_known() {
        for n in ["_method=DELETE", "%5Fmethod=x", ".method", "%20_METHOD=x", "_method[]=x", "X-HTTP-Method-Override", "X-HTTP-Method", "X-Method-Override"] {
            assert!(is_method(n), "{n}");
        }
        assert!(!is_method("method=flickr.photos.search") && !is_method("payment_method=card") && is_secret("api%5Fkey=x"));
    }

    #[test]
    fn pauses_are_numbers_or_times() {
        let after = |v: &str| retry_after(&HeaderMap::from_iter([("retry-after".parse().unwrap(), v.parse().unwrap())]));
        assert_eq!([after("3"), after("0.5"), after("-1"), after("bald")], [Some(3), Some(1), Some(0), None]);
        assert_eq!(after("Fri, 31 Dec 1999 23:59:59 GMT"), Some(0));
        assert!(after("Fri, 31 Dec 2100 23:59:59 GMT").unwrap() > 1_000_000);
    }

    /// Answers one question after the other, each with a head and a body.
    fn serve(answers: &'static [(&'static str, &'static str)]) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let all = move || answers.iter().map(|(head, body)| {
            let (mut s, _) = listener.accept().unwrap();
            let mut input = BufReader::new(s.try_clone().unwrap());
            let head_of: Vec<String> = input.by_ref().lines().map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let length = head_of.iter().find_map(|l| l.to_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or(0);
            let mut form = vec![0; length];
            input.read_exact(&mut form).unwrap();
            write!(s, "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            format!("{} {}", head_of.join("|"), String::from_utf8(form).unwrap())
        }).collect();
        (url, std::thread::spawn(all))
    }

    #[test]
    fn programs_sign_in_with_a_secret() {
        let (url, server) = serve(&[
            ("200 OK", r#"{"access_token": "abc", "expires_in": "3600"}"#), ("401 X", ""), ("200 OK", r#"{"access_token": "def"}"#),
            ("400 X", r#"{"error": "invalid_client", "error_description": "Falsch: geheim\nx"}"#), ("401 X", ""),
        ]);
        let agent = agent(&Trust::System, way(&url), Duration::from_secs(20)).unwrap();
        let (t, until) = token(&agent, &url, ("id", "g&h"), Some("a b")).unwrap();
        assert!(t == "abc" && until > Instant::now() + Duration::from_secs(3000));
        assert_eq!(token(&agent, &url, ("id", "x"), None).unwrap().0, "def");
        let e = token(&agent, &url, ("id", "geheim"), None).unwrap_err();
        assert!(e.contains("Status 400): Falsch: ... x") && !e.contains("geheim"), "{e}");
        let asked = server.join().unwrap();
        assert!(asked[0].ends_with(" grant_type=client_credentials&scope=a+b&client_id=id&client_secret=g%26h"), "{}", asked[0]);
        assert!(asked[2].to_lowercase().contains("authorization: basic") && !asked[2].contains("client_secret"), "{}", asked[2]);
    }

    /// What came in the end, and how many questions it took.
    fn asked(answers: &'static [(&'static str, &'static str)]) -> (u16, usize) {
        let (url, _) = serve(answers);
        let agent = agent(&Trust::System, way(&url), Duration::from_secs(20)).unwrap();
        let mut n = 0;
        let done = patiently(|| {
            n += 1;
            agent.get(&url).call()
        });
        (done.unwrap().status().as_u16(), n)
    }

    #[test]
    fn a_busy_service_is_asked_again() {
        assert_eq!(asked(&[("429 X\r\nRetry-After: 0", ""), ("503 X\r\nRetry-After: 0", ""), ("200 X", "")]), (200, 3));
        // Nobody waits an hour, and some answers never change.
        assert_eq!(asked(&[("429 X\r\nRetry-After: 3600", "")]), (429, 1));
        assert_eq!(asked(&[("500 X", "")]), (500, 1));
        assert_eq!(asked(&[("302 X\r\nLocation: http://127.0.0.1:1/", "")]), (302, 1));
    }

    #[test]
    fn what_stays_wrong_is_not_tried_again() {
        let (url, _) = serve(&[("200 X", "")]);
        let agent = agent(&Trust::System, Way::Direct, Duration::from_secs(20)).unwrap();
        let url = url.replace("http:", "https:");
        let mut n = 0;
        let done = patiently(|| {
            n += 1;
            agent.get(&url).call()
        });
        assert!(done.is_err() && n == 1, "{n}: {done:?}");
    }

    #[test]
    fn an_authority_needs_a_certificate() {
        assert!(agent(&Trust::Authority("nichts".into()), Way::Direct, Duration::from_secs(1)).is_err());
    }
}
