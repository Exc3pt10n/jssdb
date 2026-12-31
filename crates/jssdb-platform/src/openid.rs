//! OpenID Connect, for Entra ID and others: the browser signs in at the provider and comes back
//! with a code, for which the provider tells the platform who it is. Signatures are checked by
//! `jsonwebtoken`, connections by rustls.

use crate::company::{Entries, Failed, Found, name_here};
use crate::http::encode;
use crate::users::random_text;
use aws_lc_rs::digest::{SHA256, digest};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use ureq::Agent;
use ureq::tls::{Certificate, PemItem, RootCerts, TlsConfig, parse_pem};

/// For each request.
const PATIENCE: Duration = Duration::from_secs(5);
/// How long the addresses and keys of the provider are remembered.
const REMEMBER: Duration = Duration::from_secs(60 * 60);
/// An answer of a provider is never longer.
const MAX_ANSWER: u64 = 4 << 20;
/// Nor a code. It comes from the browser, so it can be anything.
const MAX_CODE: usize = 4096;
/// Where the provider sends the browser back to.
pub const BACK: &str = "/anmeldung/zurueck";
/// Signatures that only the provider can make. Those with a shared secret are none of them.
const SIGNATURES: [Algorithm; 9] = [
    Algorithm::RS256, Algorithm::RS384, Algorithm::RS512, Algorithm::PS256, Algorithm::PS384, Algorithm::PS512,
    Algorithm::ES256, Algorithm::ES384, Algorithm::EdDSA,
];

#[derive(Clone, Debug)]
pub struct OpenId {
    pub issuer: String,
    /// What the provider calls the platform.
    pub client: String,
    /// The address at which people open the platform.
    pub page: String,
    /// The claims with the name and the groups.
    name: String,
    groups: String,
    scopes: String,
    entra: bool,
    /// What stands on the button.
    pub button: String,
    /// The authority of the company, if this computer does not trust it.
    pub authority: Option<PathBuf>,
}

/// What the browser has to bring back.
#[derive(Clone, Debug)]
pub struct Begun {
    pub state: String,
    nonce: String,
    /// Proves that the one who asks for the answer is the one who began.
    verifier: String,
}

#[derive(Clone)]
struct Provider {
    issuer: String,
    since: Instant,
    authorize: String,
    token: String,
    /// The secret goes into the body, otherwise into a header.
    in_body: bool,
    keys: JwkSet,
}

/// The provider as it was seen last.
#[derive(Default)]
pub struct Seen(Mutex<Option<Provider>>);

/// Who it is, and with what to ask again later.
pub type Confirmed = (Found, Option<String>);

/// Why there are no tokens: the error of the provider, if it named one, and what to make of it.
type NoTokens = (String, Failed);

/// Where a provider describes itself, below its address.
const ABOUT: &str = "/.well-known/openid-configuration";

fn down(e: impl std::fmt::Display) -> Failed {
    Failed::Down(e.to_string())
}

fn field(v: &Value, name: &str) -> Result<String, Failed> {
    v[name].as_str().map(String::from).ok_or_else(|| down(format!("in der Antwort des Anbieters fehlt '{name}'")))
}

pub fn is_guid(text: &str) -> bool {
    text.len() == 36 && text.char_indices().all(|(i, c)| if [8, 13, 18, 23].contains(&i) { c == '-' } else { c.is_ascii_hexdigit() })
}

/// An address without a path.
pub fn is_page(text: &str) -> bool {
    let host = |h: &str| {
        let (name, port) = h.split_once(':').unwrap_or((h, "443"));
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) && port.parse::<u16>().is_ok()
    };
    match text.split_once("://") {
        Some(("https", h)) => host(h),
        // Only on the same computer.
        Some(("http", h)) => host(h) && ["localhost", "127.0.0.1"].contains(&h.split(':').next().unwrap_or("")),
        _ => false,
    }
}

impl OpenId {
    pub fn read(e: &mut Entries, kind: &str, dir: &Path) -> Result<OpenId, String> {
        let entra = kind == "entra";
        let issuer = if entra {
            let tenant = e.needed("mandant")?;
            if !is_guid(&tenant) {
                return Err("'mandant' ist die Verzeichnis-ID (Mandanten-ID) aus Entra, wie 11111111-2222-3333-4444-555555555555".into());
            }
            format!("https://login.microsoftonline.com/{}/v2.0", tenant.to_lowercase())
        } else {
            e.needed("aussteller")?
        };
        if !issuer.starts_with("https://") {
            return Err("'aussteller' beginnt mit https://".into());
        }
        let mut page = e.needed("seite")?.trim_end_matches('/').to_lowercase();
        if !is_page(&page) {
            return Err("'seite' ist die Adresse, unter der die Plattform geöffnet wird, wie https://jssdb.firma.de".into());
        }
        // Browsers leave the usual port out.
        let usual = if page.starts_with("https:") { ":443" } else { ":80" };
        page.truncate(page.strip_suffix(usual).map_or(page.len(), str::len));
        let mut scopes = vec!["openid".to_string(), "profile".into()];
        // Without it Entra gives nothing to ask again with.
        scopes.extend(if entra { vec!["offline_access".into()] } else { e.texts("bereiche")? });
        let button = if entra { None } else { e.text("knopf")? };
        Ok(OpenId {
            issuer, page, entra,
            client: e.needed("anwendung")?,
            name: e.text("name")?.unwrap_or("preferred_username".into()),
            groups: e.text("gruppen_feld")?.unwrap_or(if entra { "roles" } else { "groups" }.into()),
            scopes: scopes.join(" "),
            button: button.unwrap_or(if entra { "Mit Microsoft anmelden" } else { "Mit dem Firmenkonto anmelden" }.into()),
            authority: e.text("ca")?.map(|f| dir.join(f)),
        })
    }

    fn agent(&self) -> Result<Agent, Failed> {
        let roots = match &self.authority {
            None => RootCerts::PlatformVerifier,
            Some(file) => {
                let failed = |e: String| down(format!("{}: {e}", file.display()));
                let pem = fs::read(file).map_err(|e| failed(e.to_string()))?;
                let all = parse_pem(&pem).filter_map(|i| match i {
                    Ok(PemItem::Certificate(c)) => Some(Ok(c)),
                    Ok(_) => None,
                    Err(e) => Some(Err(failed(e.to_string()))),
                }).collect::<Result<Vec<Certificate<'static>>, _>>()?;
                if all.is_empty() {
                    return Err(failed("darin steht kein Zertifikat im PEM-Format".into()));
                }
                RootCerts::new_with_certs(&all)
            }
        };
        let tls = TlsConfig::builder().root_certs(roots)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).build();
        // A provider answers itself. Whoever redirects could have the secret sent elsewhere.
        Ok(Agent::config_builder().tls_config(tls).https_only(true).max_redirects(0).http_status_as_error(false)
            .timeout_global(Some(PATIENCE)).user_agent("jssdb").build().into())
    }

    fn get(agent: &Agent, url: &str) -> Result<Value, Failed> {
        let failed = |e: &dyn std::fmt::Display| down(format!("{url}: {e}"));
        let mut answer = agent.get(url).call().map_err(|e| failed(&format!("{e}{}{}", unknown_issuer(&e.to_string()), over_proxy(url))))?;
        if answer.status() == 404 && url.ends_with(ABOUT) {
            return Err(failed(&format!("{}. Stimmt die Adresse des Anbieters? Bei Keycloak endet sie auf /realms/ und den Namen des Realms", answer.status())));
        }
        if answer.status() != 200 {
            return Err(failed(&answer.status()));
        }
        let text = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_string().map_err(|e| failed(&e))?;
        serde_json::from_str(&text).map_err(|e| failed(&e))
    }

    /// Addresses and keys of the provider. With `anew` they are asked for again.
    fn provider(&self, seen: &Seen, anew: bool) -> Result<Provider, Failed> {
        let last = seen.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(p) = last.filter(|p| !anew && p.issuer == self.issuer && p.since.elapsed() < REMEMBER) {
            return Ok(p);
        }
        let agent = self.agent()?;
        let about = Self::get(&agent, &format!("{}{ABOUT}", self.issuer.trim_end_matches('/')))?;
        if field(&about, "issuer")? != self.issuer {
            return Err(down(format!("der Anbieter nennt sich '{}' und nicht '{}'. Trage die Adresse genau so ein, wie er sich nennt", field(&about, "issuer")?, self.issuer)));
        }
        let ways = about["token_endpoint_auth_methods_supported"].as_array();
        let keys = Self::get(&agent, &field(&about, "jwks_uri")?)?;
        let new = Provider {
            issuer: self.issuer.clone(),
            since: Instant::now(),
            authorize: field(&about, "authorization_endpoint")?,
            token: field(&about, "token_endpoint")?,
            in_body: ways.is_some_and(|w| w.iter().any(|w| w == "client_secret_post")),
            keys: serde_json::from_value(keys).map_err(|e| down(format!("die Schlüssel des Anbieters sind nicht lesbar: {e}")))?,
        };
        if !new.authorize.starts_with("https://") {
            return Err(down("der Anbieter nennt eine Adresse ohne Verschlüsselung"));
        }
        *seen.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(new.clone());
        Ok(new)
    }

    /// Where to send the browser. With `again` the provider asks for the password in any case.
    pub fn begin(&self, seen: &Seen, again: bool) -> Result<(String, Begun), Failed> {
        let p = self.provider(seen, false)?;
        let new = || random_text().map_err(Failed::Unknown);
        let b = Begun { state: new()?, nonce: new()?, verifier: new()? };
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, b.verifier.as_bytes()));
        let back = self.back();
        let mut values = vec![
            ("response_type", "code"), ("client_id", &self.client), ("redirect_uri", &back), ("scope", &self.scopes),
            ("state", &b.state), ("nonce", &b.nonce), ("code_challenge", &challenge), ("code_challenge_method", "S256"),
        ];
        if again {
            values.push(("prompt", "login"));
        }
        let query: Vec<_> = values.iter().map(|(n, v)| format!("{n}={}", encode(v))).collect();
        let mark = if p.authorize.contains('?') { '&' } else { '?' };
        Ok((format!("{}{mark}{}", p.authorize, query.join("&")), b))
    }

    /// Whether the provider is sure not to send anybody back here. Some say so only on a page for people.
    pub fn refuses_return(&self) -> bool {
        let answer = self.begin(&Seen::default(), false).and_then(|(url, _)| self.agent()?.get(&url).call().map_err(down));
        answer.is_ok_and(|a| a.status() == 400)
    }

    fn back(&self) -> String {
        format!("{}{BACK}", self.page)
    }

    /// Ask for tokens. If the provider refuses, it is still there for others: a stranger with a made-up
    /// code must not make anybody wait.
    fn tokens(&self, p: &Provider, secret: &str, values: &[(&str, &str)]) -> Result<Value, NoTokens> {
        let other = |e: Failed| (String::new(), e);
        let mut values = values.to_vec();
        let mut ask = self.agent().map_err(other)?.post(&p.token).header("accept", "application/json");
        if p.in_body {
            values.extend([("client_id", self.client.as_str()), ("client_secret", secret)]);
        } else {
            let both = format!("{}:{}", encode(&self.client), encode(secret));
            ask = ask.header("authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(both)));
        }
        let failed = |e: &dyn std::fmt::Display| other(down(format!("{}: {e}", p.token)));
        let mut answer = ask.send_form(values).map_err(|e| failed(&e))?;
        let status = answer.status();
        let text = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_string().map_err(|e| failed(&e))?;
        if status.is_server_error() {
            return Err(failed(&status));
        }
        let unknown = |what: String| Failed::Unknown(format!("{}: {what}", p.token));
        let v: Value = serde_json::from_str(&text).map_err(|_| other(unknown(format!("{status}, und die Antwort ist nicht lesbar"))))?;
        if status == 200 {
            return Ok(v);
        }
        let part = |n: &str| v[n].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(300).collect::<String>();
        let error = part("error");
        let what = unknown(format!("{status} {error} {}", part("error_description")));
        Err((error, what))
    }

    /// Who it is that came back with this code.
    pub fn finish(&self, seen: &Seen, secret: &str, code: &str, b: &Begun) -> Result<Confirmed, Failed> {
        let refused = || Failed::Refused("diese Anmeldung gilt nicht mehr. Versuche es noch einmal".into());
        if code.is_empty() || code.len() > MAX_CODE || code.contains(char::is_control) {
            return Err(refused());
        }
        let p = self.provider(seen, false)?;
        let back = self.back();
        let values = [("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &back), ("code_verifier", &b.verifier)];
        let v = self.tokens(&p, secret, &values).map_err(|(error, e)| match error.as_str() {
            "invalid_grant" | "invalid_request" => refused(),
            _ => e,
        })?;
        Ok((self.confirmed(seen, p, &v, Some(&b.nonce))?, v["refresh_token"].as_str().map(String::from)))
    }

    /// Who it is now that has signed in before. The provider refuses whoever may not any longer.
    /// Some take a refresh token only once, so the next one counts even if the rest of the answer does not.
    pub fn look(&self, seen: &Seen, secret: &str, token: &str) -> Result<(Result<Found, Failed>, Option<String>), Failed> {
        let p = self.provider(seen, false)?;
        let again = || Failed::Refused("neu anmelden".into());
        let mut values = vec![("grant_type", "refresh_token"), ("refresh_token", token)];
        // Others give what they gave before, and may refuse to be asked for it.
        if self.entra {
            values.push(("scope", self.scopes.as_str()));
        }
        let v = self.tokens(&p, secret, &values).map_err(|(error, e)| match error.as_str() {
            "invalid_grant" | "interaction_required" | "login_required" | "consent_required" => again(),
            _ => e,
        })?;
        // Without an ID token nobody says who it is now and in which groups.
        let found = if v["id_token"].is_string() { self.confirmed(seen, p, &v, None) } else { Err(again()) };
        Ok((found, v["refresh_token"].as_str().map(String::from)))
    }

    fn confirmed(&self, seen: &Seen, mut p: Provider, v: &Value, nonce: Option<&str>) -> Result<Found, Failed> {
        let wrong = |e: &dyn std::fmt::Display| Failed::Unknown(format!("der Nachweis des Anbieters gilt nicht: {e}"));
        let token = v["id_token"].as_str().ok_or_else(|| wrong(&"er fehlt in der Antwort"))?;
        let head = decode_header(token).map_err(|e| wrong(&e))?;
        // Providers change their keys from time to time.
        if key(&p.keys, head.kid.as_deref()).is_none() {
            p = self.provider(seen, true)?;
        }
        let key = key(&p.keys, head.kid.as_deref()).ok_or_else(|| wrong(&"der Schlüssel ist unbekannt"))?;
        let claims = self.claims(token, head.alg, key, nonce).map_err(|e| wrong(&e))?;
        self.found(&claims)
    }

    /// What a token says, if it is from the provider, for the platform, valid now, and the answer to this sign-in.
    fn claims(&self, token: &str, algorithm: Algorithm, key: &Jwk, nonce: Option<&str>) -> Result<Map<String, Value>, String> {
        if !SIGNATURES.contains(&algorithm) {
            return Err(format!("die Signatur {algorithm:?} wird nicht angenommen"));
        }
        let mut rules = Validation::new(algorithm);
        rules.set_audience(&[&self.client]);
        rules.set_issuer(&[&self.issuer]);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        rules.validate_nbf = true;
        let key = DecodingKey::from_jwk(key).map_err(|e| e.to_string())?;
        let claims = decode::<Map<String, Value>>(token, &key, &rules).map_err(|e| e.to_string())?.claims;
        // One that is for several has to say who asked for it.
        let several = claims.get("aud").and_then(Value::as_array).is_some_and(|a| a.len() > 1);
        match claims.get("azp") {
            None if !several => {}
            Some(by) if *by == self.client.as_str() => {}
            _ => return Err("er ist für eine andere Anwendung".into()),
        }
        if nonce.is_some_and(|n| claims.get("nonce").and_then(Value::as_str) != Some(n)) {
            return Err("er gehört zu einer anderen Anmeldung".into());
        }
        Ok(claims)
    }

    fn found(&self, claims: &Map<String, Value>) -> Result<Found, Failed> {
        let text = |n: &str| claims.get(n).and_then(Value::as_str).filter(|t| !t.is_empty());
        let missing = |n: &str| Failed::Refused(format!("der Anbieter nennt das Feld '{n}' nicht. Wende dich an den Administrator"));
        // People can enter any address with some providers, also that of somebody else.
        if self.name == "email" && claims.get("email_verified") != Some(&Value::Bool(true)) {
            return Err(Failed::Refused("der Anbieter hat deine E-Mail-Adresse nicht geprüft".into()));
        }
        // Entra leaves the groups out if there are too many.
        if claims.get("_claim_names").is_some_and(|n| n.get(&self.groups).is_some()) || (self.groups == "groups" && claims.contains_key("hasgroups")) {
            return Err(Failed::Refused("du bist in zu vielen Gruppen, als dass der Anbieter sie nennt. Der Administrator kann in Entra App-Rollen einrichten".into()));
        }
        let groups = match claims.get(&self.groups) {
            Some(Value::Array(all)) => all.iter().filter_map(Value::as_str).map(String::from).collect(),
            Some(Value::String(one)) => vec![one.clone()],
            _ => Vec::new(),
        };
        Ok(Found {
            name: name_here(text(&self.name).ok_or_else(|| missing(&self.name))?)?,
            id: format!("{} {}", self.issuer, text("sub").ok_or_else(|| missing("sub"))?),
            groups,
            stamp: String::new(),
        })
    }

    /// Whether the provider answers and does not refuse the secret.
    pub fn check(&self, secret: &str) -> Result<(), Failed> {
        let p = self.provider(&Seen::default(), true)?;
        let back = self.back();
        // No provider has given out this code. Most look at the secret first.
        match self.tokens(&p, secret, &[("grant_type", "authorization_code"), ("code", "jssdb"), ("redirect_uri", &back), ("code_verifier", &"0".repeat(64))]) {
            Err((error, _)) if error == "invalid_grant" || error == "invalid_request" => Ok(()),
            Err((error, e)) if error == "invalid_client" || error == "unauthorized_client" => {
                let (Failed::Refused(m) | Failed::Unknown(m) | Failed::Down(m)) = e;
                Err(Failed::Unknown(format!("{m}. Die Anwendungs-ID oder das Geheimnis stimmt nicht")))
            }
            Err((_, e)) => Err(e),
            Ok(_) => Err(down("der Anbieter nimmt jeden Code an")),
        }
    }
}

/// What to add to an error if nobody here knows who made the certificate.
fn unknown_issuer(e: &str) -> &'static str {
    if e.contains("UnknownIssuer") { ". Wer das Zertifikat des Anbieters ausgestellt hat, kennt dieser Rechner nicht. Hat eure Firma eine eigene Zertifizierungsstelle, gib deren Zertifikat an (in zugang/anmeldung.yaml: ca)" } else { "" }
}

/// The key with this name, or the only one.
fn key<'a>(all: &'a JwkSet, name: Option<&str>) -> Option<&'a Jwk> {
    let mut fit = all.keys.iter().filter(|k| k.common.public_key_use != Some(PublicKeyUse::Encryption) && (name.is_none() || k.common.key_id.as_deref() == name));
    match (fit.next(), fit.next()) {
        (Some(k), None) => Some(k),
        (Some(k), Some(_)) if name.is_some() => Some(k),
        _ => None,
    }
}

/// What to add to an error if the way to an address leads over a proxy, which rarely reaches the own network.
fn over_proxy(url: &str) -> &'static str {
    let proxied = ureq::Proxy::try_from_env().zip(url.parse().ok()).is_some_and(|(p, uri)| !p.is_no_proxy(&uri));
    if proxied { ". Der Weg dorthin führt über den Proxy aus HTTPS_PROXY. Steht der Anbieter im eigenen Netz, gehört sein Name in NO_PROXY" } else { "" }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use serde_json::json;

    fn openid() -> OpenId {
        OpenId {
            issuer: "https://firma.test".into(), client: "jssdb".into(), page: "https://jssdb.firma.test".into(), name: "preferred_username".into(),
            groups: "groups".into(), scopes: "openid".into(), entra: false, button: String::new(), authority: None,
        }
    }

    fn signed(key: &EcdsaKeyPair, head: &Value, claims: &Value) -> String {
        let text = format!("{}.{}", URL_SAFE_NO_PAD.encode(head.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let signature = key.sign(&SystemRandom::new(), text.as_bytes()).unwrap();
        format!("{text}.{}", URL_SAFE_NO_PAD.encode(signature))
    }

    fn new_key(kid: &str) -> (EcdsaKeyPair, JwkSet) {
        let key = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        let point = key.public_key().as_ref();
        let (x, y) = (URL_SAFE_NO_PAD.encode(&point[1..33]), URL_SAFE_NO_PAD.encode(&point[33..65]));
        let set = serde_json::from_value(json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": kid, "use": "sig", "alg": "ES256", "x": x, "y": y}]})).unwrap();
        (key, set)
    }

    #[test]
    fn only_a_right_token_counts() {
        let o = openid();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let (mine, keys) = new_key("a");
        let provider = |keys: &JwkSet| Provider { issuer: o.issuer.clone(), since: Instant::now(), authorize: String::new(), token: String::new(), in_body: true, keys: keys.clone() };
        let ask = |token: &str, nonce| o.confirmed(&Seen::default(), provider(&keys), &json!({"id_token": token}), nonce);
        let head = json!({"alg": "ES256", "kid": "a"});
        let right = json!({"iss": "https://firma.test", "aud": "jssdb", "sub": "7", "exp": now + 60, "nonce": "n", "preferred_username": "Anna@Firma.test", "groups": ["x", "y"]});
        let found = ask(&signed(&mine, &head, &right), Some("n")).unwrap();
        assert_eq!(found, Found { name: "anna@firma.test".into(), id: "https://firma.test 7".into(), groups: vec!["x".into(), "y".into()], stamp: String::new() });

        let with = |name: &str, v: Value| {
            let mut all = right.clone();
            all[name] = v;
            signed(&mine, &head, &all)
        };
        let without = |name: &str| {
            let mut all = right.clone();
            all.as_object_mut().unwrap().remove(name);
            signed(&mine, &head, &all)
        };
        for (what, token) in [
            ("another issuer", with("iss", json!("https://andere.test"))),
            ("another application", with("aud", json!("andere"))),
            ("several applications", with("aud", json!(["jssdb", "andere"]))),
            ("asked for by another", with("azp", json!("andere"))),
            ("too old", with("exp", json!(now - 120))),
            ("not yet", with("nbf", json!(now + 120))),
            ("another sign-in", with("nonce", json!("m"))),
            ("no sign-in", without("nonce")),
            ("for ever", without("exp")),
            ("from nobody", without("iss")),
            ("for nobody", without("aud")),
            ("about nobody", without("sub")),
            ("without a name", without("preferred_username")),
            ("with a strange name", with("preferred_username", json!("anna müller"))),
            ("too many groups", with("_claim_names", json!({"groups": "src1"}))),
            ("another key", signed(&new_key("a").0, &head, &right)),
        ] {
            assert!(ask(&token, Some("n")).is_err(), "{what}");
        }
        // Without a signature, or with one that everybody can make from the public key.
        let text = signed(&mine, &json!({"alg": "none"}), &right);
        assert!(ask(&format!("{}.", text.rsplit_once('.').unwrap().0), Some("n")).is_err());
        let shared = jsonwebtoken::encode(&jsonwebtoken::Header { kid: Some("a".into()), ..Default::default() }, &right, &jsonwebtoken::EncodingKey::from_secret(mine.public_key().as_ref()).unwrap()).unwrap();
        assert!(ask(&shared, Some("n")).is_err());
        // The same token with other content.
        let (a, b) = (signed(&mine, &head, &right), with("sub", json!("8")));
        let (a, b): (Vec<_>, Vec<_>) = (a.split('.').collect(), b.split('.').collect());
        assert!(ask(&[a[0], b[1], a[2]].join("."), Some("n")).is_err());
        // An address that nobody has checked is not a name.
        let mail = OpenId { name: "email".into(), ..openid() };
        let claims = |checked: Value| json!({"sub": "7", "email": "chef@firma.test", "email_verified": checked}).as_object().unwrap().clone();
        assert!(mail.found(&claims(json!(true))).is_ok());
        assert!(mail.found(&claims(json!(false))).is_err() && mail.found(&claims(Value::Null)).is_err());
    }

    /// A provider that gives these answers one after the other and keeps what it was asked.
    fn answering(o: &mut OpenId, dir: &Path, answers: Vec<(&'static str, String)>) -> std::thread::JoinHandle<Vec<String>> {
        use std::io::{Read, Write};
        let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("ca.pem"), made.cert.pem()).unwrap();
        o.authority = Some(dir.join("ca.pem"));
        let key = rustls::pki_types::PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
        let config = Arc::new(rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth().with_single_cert(vec![made.cert.der().clone()], key).unwrap());
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        o.page = format!("https://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || answers.into_iter().map(|(status, body)| {
            let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), listener.accept().unwrap().0);
            let (mut text, mut part) = (String::new(), [0; 4096]);
            // The last value in every body.
            while !text.contains("client_secret=") {
                let n = s.read(&mut part).unwrap();
                text.push_str(std::str::from_utf8(&part[..n]).unwrap());
            }
            write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            s.conn.send_close_notify();
            s.flush().unwrap();
            text
        }).collect())
    }

    #[test]
    fn asking_again_and_strange_answers() {
        let mut o = openid();
        let dir = std::env::temp_dir().join(format!("jssdb-openid-{}", std::process::id()));
        let end = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 60;
        let (mine, keys) = new_key("a");
        let token = |sub: &str| signed(&mine, &json!({"alg": "ES256", "kid": "a"}), &json!({"iss": "https://firma.test", "aud": "jssdb", "sub": sub, "exp": end, "preferred_username": "anna"}));
        let server = answering(&mut o, &dir, vec![
            ("200 OK", json!({"id_token": token("7"), "refresh_token": "zwei"}).to_string()),
            ("200 OK", json!({"id_token": token("7")}).to_string()),
            ("200 OK", json!({"id_token": "kaputt", "refresh_token": "drei"}).to_string()),
            ("200 OK", json!({"access_token": "x", "refresh_token": "vier"}).to_string()),
            ("400 Bad Request", json!({"error": "invalid_grant"}).to_string()),
            ("401 Unauthorized", json!({"error": "invalid_client"}).to_string()),
            ("429 Too Many Requests", "langsam".into()),
            ("503 Service Unavailable", "weg".into()),
            // For a code from the browser.
            ("400 Bad Request", json!({"error": "invalid_request"}).to_string()),
            ("400 Bad Request", json!({"error": "unauthorized_client"}).to_string()),
            ("200 OK", json!({"access_token": "x"}).to_string()),
        ]);
        let p = Provider { issuer: o.issuer.clone(), since: Instant::now(), authorize: String::new(), token: format!("{}/token", o.page), in_body: true, keys };
        let seen = Seen(Mutex::new(Some(p)));
        let look = || o.look(&seen, "geheim", "eins");

        let (found, next) = look().unwrap();
        assert_eq!((found.unwrap().id.as_str(), next.as_deref()), ("https://firma.test 7", Some("zwei")));
        assert_eq!(look().unwrap().1, None);
        // The next token counts, although nobody knows who it is.
        let (found, next) = look().unwrap();
        assert!(matches!(found, Err(Failed::Unknown(_))) && next.as_deref() == Some("drei"));
        assert!(matches!(look().unwrap().0, Err(Failed::Refused(_))));
        assert!(matches!(look(), Err(Failed::Refused(_))));
        assert!(matches!(look(), Err(Failed::Unknown(_))));
        assert!(matches!(look(), Err(Failed::Unknown(_))));
        assert!(matches!(look(), Err(Failed::Down(_))));

        // Strangers can send any code, and it must not look as if the provider were down.
        let begun = Begun { state: "s".into(), nonce: "n".into(), verifier: "v".into() };
        let finish = |code: &str| o.finish(&seen, "geheim", code, &begun);
        for never_sent in ["", "a\nb", &"x".repeat(MAX_CODE + 1)] {
            assert!(matches!(finish(never_sent), Err(Failed::Refused(_))));
        }
        assert!(matches!(finish("x"), Err(Failed::Refused(_))));
        assert!(matches!(finish("x"), Err(Failed::Unknown(_))));
        assert!(matches!(finish("x"), Err(Failed::Unknown(_))));

        let asked = server.join().unwrap();
        assert!(asked[0].contains("grant_type=refresh_token&refresh_token=eins&") && !asked[0].contains("scope="), "{}", asked[0]);
        // Nobody listens any longer.
        assert!(matches!(look(), Err(Failed::Down(_))));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn addresses_of_the_page() {
        for good in ["https://jssdb.firma.de", "https://jssdb:4443", "http://localhost:4080", "http://127.0.0.1:4080"] {
            assert!(is_page(good), "{good}");
        }
        for bad in ["http://jssdb.firma.de", "https://a@b", "https://a/b", "https://", "ftp://a", "a", "http://localhost.firma.de"] {
            assert!(!is_page(bad), "{bad}");
        }
        for (typed, page) in [("https://JSSDB.firma.de:443/", "https://jssdb.firma.de"), ("http://localhost:80", "http://localhost"), ("https://jssdb:80", "https://jssdb:80")] {
            let text = format!("aussteller: https://firma.test\nanwendung: x\nseite: {typed}\n");
            let crate::yaml::Value::Map(all) = crate::yaml::parse(&text).unwrap().value else { panic!() };
            assert_eq!(OpenId::read(&mut Entries::new(all), "oidc", Path::new("")).unwrap().page, page);
        }
        assert!(is_guid("11111111-2222-3333-4444-55555555555a") && !is_guid("common") && !is_guid("111111111222213333344444555555555555"));
    }
}
