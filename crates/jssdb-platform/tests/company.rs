//! Signing in with the account of the company, against a made-up directory that speaks as much
//! LDAP as the platform asks for.

use jssdb_persist::Store;
use jssdb_platform::{Options, Project};
use rustls::pki_types::PrivateKeyDer;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("jssdb-company-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
    fn write(&self, file: &str, text: &str) {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn app(&self, args: &[&str]) -> Result<String, String> {
        let path = |a: &&str| a.strip_prefix('@').map_or(a.to_string(), |p| self.0.join(p).display().to_string());
        let mut out = Vec::new();
        jssdb_platform::run(&args.iter().map(path).collect::<Vec<_>>(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }
}

/// Runs a command with these answers at the keyboard, and gives all it says and how it ended.
fn answered(f: &Folder, args: &[&str], answers: &str) -> (String, Result<(), String>) {
    let path = |a: &&str| a.strip_prefix('@').map_or(a.to_string(), |p| f.0.join(p).display().to_string());
    let mut out = Vec::new();
    let done = jssdb_platform::run_asking(&args.iter().map(path).collect::<Vec<_>>(), &mut answers.as_bytes(), &mut out);
    (String::from_utf8(out).unwrap(), done)
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A project with one report, which the role `nord` sees in part.
fn project(name: &str) -> Folder {
    let f = Folder::new(name);
    f.write("p/daten/a.csv", "region,menge\nNord,1\nWest,10\n");
    f.write("p/merkmale/region.yaml", "merkmal: region\ntyp: text\n");
    f.write("p/tabellen/a_roh.yaml", "tabelle: a_roh\nart: rohdaten\ndatei: daten/a.csv\nfelder: {region: text, menge: ganzzahl}\n");
    f.write("p/tabellen/a.yaml", "tabelle: a\nart: bestand\nschluessel: [region]\nkennzahlen: {menge: ganzzahl}\naus: umrechnungen/a.sql\n");
    f.write("p/umrechnungen/a.sql", "SELECT region, menge FROM a_roh");
    f.write("p/sichten/s.yaml", "sicht: s\nvereint: [a]\n");
    f.write("p/berichte/summe.yaml", "bericht: summe\nsicht: s\nzeilen: [region]\nkennzahlen: [menge]\n");
    f.write("p/rollen/nord.yaml", "rolle: nord\nberichte: [summe]\nwerte: {region: [Nord]}\n");
    f.app(&["ausfuehren", "@p"]).unwrap();
    f
}

/// Tag and content of the first value, and what follows it.
fn read(bytes: &[u8]) -> (u8, &[u8], &[u8]) {
    let (mut length, mut at) = (usize::from(bytes[1]), 2);
    if length > 127 {
        let digits = length - 128;
        length = bytes[2..2 + digits].iter().fold(0, |l, b| l * 256 + usize::from(*b));
        at += digits;
    }
    (bytes[0], &bytes[at..at + length], &bytes[at + length..])
}

fn tagged(tag: u8, content: &[u8]) -> Vec<u8> {
    let length = (content.len() as u32).to_be_bytes();
    [&[tag, 0x84][..], &length, content].concat()
}

struct Person {
    name: &'static str,
    password: &'static str,
    control: &'static str,
    /// The last part of the security identifiers of their groups.
    groups: Vec<u8>,
}

type People = Arc<Mutex<Vec<Person>>>;

const GROUPS: [(&str, u8); 2] = [("Vertrieb", 1), ("Leitung", 2)];

fn entry(dn: &str, fields: &[(&str, Vec<Vec<u8>>)]) -> Vec<u8> {
    let one = |(n, values): &(&str, Vec<Vec<u8>>)| {
        let values: Vec<u8> = values.iter().flat_map(|v| tagged(4, v)).collect();
        tagged(0x30, &[tagged(4, n.as_bytes()), tagged(0x31, &values)].concat())
    };
    let fields: Vec<u8> = fields.iter().flat_map(one).collect();
    tagged(0x64, &[tagged(4, dn.as_bytes()), tagged(0x30, &fields)].concat())
}

/// The answers to one request.
fn answer(people: &People, tag: u8, content: &[u8]) -> Vec<Vec<u8>> {
    let people = people.lock().unwrap();
    let result = |tag: u8, code: u8| tagged(tag, &[tagged(10, &[code]), tagged(4, b""), tagged(4, b"")].concat());
    let sid = |n: u8| vec![1, 5, 0, 0, 0, 0, 0, 5, 0xff, n];
    match tag {
        // Signing in: version, name, password.
        0x60 => {
            let (_, name, rest) = read(read(content).2);
            let password = read(rest).1;
            let right = (name, password) == (b"leser@firma.test", b"Lesergeheimnis")
                || people.iter().any(|p| name == format!("CN={},DC=firma,DC=test", p.name).as_bytes() && password == p.password.as_bytes());
            vec![result(0x61, match password {
                b"seltsam" => 53,
                b"beschaeftigt" => 51,
                // A careless directory takes these for empty ones, and lets everybody in as nobody.
                p if p.contains(&0) || p.len() > 256 => 0,
                _ if right => 0,
                _ => 49,
            })]
        }
        0x63 => {
            let has = |part: &[u8]| content.windows(part.len()).any(|w| w == part);
            let mut out = Vec::new();
            for p in people.iter() {
                let dn = format!("CN={},DC=firma,DC=test", p.name);
                let id = [&[0xffu8; 15][..], &[p.name.len() as u8]].concat();
                if has(b"tokenGroups") {
                    if read(content).1 == dn.as_bytes() {
                        out.push(entry(&dn, &[("tokenGroups", p.groups.iter().map(|g| sid(*g)).collect())]));
                    }
                } else if has(b"person") && (has(&tagged_short(p.name.as_bytes())) || has(&id)) {
                    let texts = [("sAMAccountName", p.name), ("userAccountControl", p.control), ("accountExpires", "0"), ("pwdLastSet", "7")];
                    let mut fields: Vec<_> = texts.map(|(n, v)| (n, vec![v.as_bytes().to_vec()])).into();
                    fields.push(("objectGUID", vec![id]));
                    out.push(entry(&dn, &fields));
                }
            }
            if has(b"group") && has(b"objectSid") {
                // Capitals make no difference in names.
                let asked = String::from_utf8_lossy(content).to_lowercase();
                out.extend(GROUPS.iter().filter(|g| asked.contains(&g.0.to_lowercase())).map(|(n, s)| {
                    entry(&format!("CN={n},DC=firma,DC=test"), &[("sAMAccountName", vec![n.as_bytes().to_vec()]), ("objectSid", vec![sid(*s)])])
                }));
            }
            // Another part of the directory.
            out.push(tagged(0x73, &tagged(4, b"ldap://firma.test/DC=andere,DC=test")));
            out.push(result(0x65, 0));
            out
        }
        _ => Vec::new(),
    }
}

/// As a client writes a short text.
fn tagged_short(text: &[u8]) -> Vec<u8> {
    [&[4, text.len() as u8], text].concat()
}

/// A directory with these people. Writes the certificate of its authority to `ca.pem`.
fn directory(f: &Folder, people: People) -> SocketAddr {
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    f.write("ca.pem", &made.cert.pem());
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key).unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let (people, config) = (people.clone(), config.clone());
            std::thread::spawn(move || {
                let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(config).unwrap(), stream.unwrap());
                loop {
                    // Requests here are never longer than two bytes can say.
                    let mut head = [0; 2];
                    if s.read_exact(&mut head).is_err() {
                        return;
                    }
                    let mut more = vec![0; usize::from(head[1].saturating_sub(128))];
                    s.read_exact(&mut more).unwrap();
                    let length = if more.is_empty() { usize::from(head[1]) } else { more.iter().fold(0, |l, b| l * 256 + usize::from(*b)) };
                    let mut message = vec![0; length];
                    s.read_exact(&mut message).unwrap();
                    let (_, id, rest) = read(&message);
                    let (tag, content, _) = read(rest);
                    for a in answer(&people, tag, content) {
                        s.write_all(&tagged(0x30, &[tagged(2, id), a].concat())).unwrap();
                    }
                    s.flush().unwrap();
                }
            });
        }
    });
    addr
}

fn served(f: &Folder) -> Result<SocketAddr, String> {
    let root = f.0.join("p");
    let store = Store::open(root.join("datenbank")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let project = Project::read(&root).unwrap().0;
    let done = std::thread::spawn(move || jssdb_platform::serve(&listener, project, store, Options::default()).map_err(|e| e.to_string()));
    std::thread::sleep(std::time::Duration::from_millis(200));
    if done.is_finished() { Err(done.join().unwrap().unwrap_err()) } else { Ok(addr) }
}

fn request(addr: SocketAddr, method: &str, path: &str, cookie: &str, body: &str) -> (String, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(s, "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-JSSDB: 1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    (answer[9..12].to_string(), answer)
}

/// The cookie, or the answer that refuses.
fn enter(addr: SocketAddr, name: &str, password: &str) -> Result<String, String> {
    let (_, answer) = request(addr, "POST", "/api/anmelden", "", &format!("name={name}&passwort={password}"));
    let cookie = answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ")).map(|c| c.split(';').next().unwrap().to_string());
    cookie.ok_or(answer)
}

#[test]
fn people_of_the_directory_sign_in_with_the_roles_of_their_groups() {
    let f = project("directory");
    let person = |name, password, control, groups: &[u8]| Person { name, password, control, groups: groups.to_vec() };
    let people: People = Arc::new(Mutex::new(vec![
        person("anna", "Annas Passwort", "512", &[1, 9]),
        person("bernd", "Bernds Passwort", "514", &[1]),
        person("clara", "Claras Passwort", "512", &[2]),
        person("dieter", "Dieters Passwort", "512", &[9]),
        person("notfall", "Passwort im Verzeichnis", "512", &[2]),
    ]));
    let at = directory(&f, people.clone());
    let file = format!("art: active-directory\nserver: 127.0.0.1:{}\nbasis: DC=firma,DC=test\nkonto: leser@firma.test\nca: ../../ca.pem\ngruppen:\n  vertrieb: nord\n  CN=Leitung,DC=firma,DC=test: [alles]\n  Fehlt: [nord, fehlt]\n", at.port());
    assert!(f.app(&["anmeldung", "@p"]).unwrap_err().contains("nicht eingerichtet"));
    f.write("p/zugang/anmeldung.yaml", &file);
    assert!(f.app(&["anmeldung", "@p"]).unwrap_err().contains("--geheimnis"));
    f.write("p/zugang/anmeldung-geheimnis.yaml", "geheimnis: \"Lesergeheimnis\"\n");
    // Without somebody who gets in when the directory is down nothing starts.
    assert!(served(&f).unwrap_err().contains("notfall"));
    let made = f.app(&["nutzer", "@p", "notfall", "--rollen", "alles"]).unwrap();
    let password = made.lines().find_map(|l| l.strip_prefix("Passwort: ")).unwrap().to_string();
    for change in [&["nutzer", "@p", "notfall", "--loeschen"][..], &["nutzer", "@p", "notfall", "--rollen", "nord"]] {
        assert!(f.app(change).unwrap_err().contains("der letzte lokale Nutzer"));
    }
    let told = f.app(&["anmeldung", "@p"]).unwrap();
    assert!(told.contains("vertrieb: nord\n") && told.contains("alles\n  Fehlt: nord, fehlt\n    Achtung: Diese Gruppe gibt es im Verzeichnis nicht\n    Achtung: die Rolle 'fehlt' gibt es nicht"), "{told}");
    assert_eq!(f.app(&["anmeldung", "@p", "anna"]).unwrap(), "Name hier: anna\nGruppen aus zugang/anmeldung.yaml: vertrieb\nRollen: nord\n");

    let addr = served(&f).unwrap();
    // With the account of the company an administrator ships models, but manages nobody. The page that explains rights says so.
    let clara = enter(addr, "clara", "Claras+Passwort").unwrap();
    let status = |path, body| request(addr, "POST", path, &clara, body).0.lines().next().unwrap().to_string();
    assert!(status("/api/ausliefern", "datei=merkmale/neu.yaml&inhalt=merkmal%3A+neu%0Atyp%3A+text%0A").contains("400"));
    assert!(status("/api/verwaltung/nutzer", "aktion=loeschen&name=x&passwort=x").contains("403"));
    assert!(request(addr, "GET", "/api/verwaltung/rechte?name=clara", &clara, "").1.contains("Auch Modelle ausliefern erlaubt die Rolle. Mit dem Firmenkonto"));
    let wrong = "Name oder Passwort stimmt nicht";
    // Also with the right password, and with that of somebody who has the name of a local user.
    for (name, password) in [("anna", "falsch"), ("anna", ""), ("bernd", "Bernds+Passwort"), ("niemand", "x"), ("*", "Annas+Passwort"), ("notfall", "Passwort+im+Verzeichnis"), ("FIRMA%5Cnotfall", "Passwort+im+Verzeichnis")] {
        let e = enter(addr, name, password).unwrap_err();
        assert!(e.contains(wrong), "{name}: {e}");
    }
    assert!(enter(addr, "dieter", "Dieters+Passwort").unwrap_err().contains("keine deiner Gruppen"));
    // Passwords that a directory could take for none, and one that makes it answer something else.
    for password in ["%00", "%00Claras+Passwort", &"x".repeat(257), "seltsam"] {
        assert!(enter(addr, "clara", password).unwrap_err().contains(wrong));
    }
    assert!(enter(addr, "clara", "beschaeftigt").unwrap_err().contains("antwortet nicht"));
    // None of it keeps others out.
    let (anna, clara) = (enter(addr, "FIRMA%5CAnna", "Annas+Passwort").unwrap(), enter(addr, "clara", "Claras+Passwort").unwrap());
    let report = |cookie: &str| request(addr, "GET", "/api/bericht?name=summe", cookie, "");
    assert!(report(&anna).1.contains("Nord") && !report(&anna).1.contains("West"));
    assert!(report(&clara).1.contains("West"));
    assert!(request(addr, "GET", "/api/app", &anna, "").1.contains(r#""firma":true,"nutzer":"anna""#));
    assert!(request(addr, "POST", "/api/passwort", &anna, "alt=Annas+Passwort&neu=ein+neues+Passwort").1.contains("gehört der Firma"));
    let chef = enter(addr, "notfall", &password).unwrap();
    assert!(request(addr, "GET", "/api/app", &chef, "").1.contains(r#""firma":false"#));
    let log = request(addr, "GET", "/api/protokoll?art=rechte", &chef, "").1;
    assert!(log.contains("\"anna\",\"rechte\",\"'anna' zum ersten Mal mit dem Firmenkonto angemeldet, Rollen: nord\"") && !log.contains("dieter") && !log.contains("Lesergeheimnis"), "{log}");

    // Another spelling of the name does not give more tries. On a slow computer one can be free again
    // before the next try, so there may be more than five.
    let answers: Vec<String> = ["clara", "FIRMA%5Cclara"].iter().cycle().take(15).map(|n| enter(addr, n, "falsch").unwrap_err()).collect();
    let stopped = answers.iter().position(|a| a.contains("zu viele")).expect("no end of tries");
    assert!(stopped >= 5 && answers[..stopped].iter().all(|a| a.contains(wrong)), "{answers:?}");
    // Nobody can become one of them, and a backup has everything but the secret.
    assert!(f.app(&["nutzer", "@p", "anna", "--rollen", "alles"]).unwrap_err().contains("mit dem Firmenkonto"));
    // The file counts from the next request on.
    f.write("p/zugang/anmeldung.yaml", &file.replace("  vertrieb: nord\n", ""));
    assert_eq!((report(&anna).0, report(&clara).0), ("401".into(), "200".into()));
    assert!(request(addr, "GET", "/api/protokoll?art=rechte", &chef, "").1.contains("-   vertrieb: nord"));
    f.write("p/zugang/anmeldung.yaml", "art: [");
    assert_eq!((report(&clara).0, report(&chef).0), ("500".into(), "200".into()));
    assert!(enter(addr, "dieter", "x").unwrap_err().contains("falsch eingerichtet") && enter(addr, "notfall", &password).is_ok());
    fs::remove_file(f.0.join("p/zugang/anmeldung.yaml")).unwrap();
    assert_eq!((report(&clara).0, report(&chef).0), ("401".into(), "200".into()));
    // The name is free only after somebody says so.
    f.write("p/zugang/anmeldung.yaml", &file);
    f.app(&["anmeldung", "@p", "anna", "--loeschen"]).unwrap();
    f.app(&["nutzer", "@p", "anna", "--rollen", "nord"]).unwrap();
    f.app(&["nutzer", "@p", "anna", "--loeschen"]).unwrap();
}

#[test]
fn a_backup_leaves_out_the_secret_of_the_company() {
    let f = project("backup");
    for name in ["anmeldung.yaml", "anmeldung-geheimnis.yaml", "anmeldung-geheimnis.neu", "quellen.neu", "personen.yaml"] {
        f.write(&format!("p/zugang/{name}"), "{}\n");
    }
    let out = f.app(&["sichern", "@p", "@sicherungen"]).unwrap();
    let access = PathBuf::from(out.trim_end().split_once(": ").unwrap().1).join("zugang");
    assert!(access.join("anmeldung.yaml").exists() && access.join("personen.yaml").exists() && !["anmeldung-geheimnis.yaml", "anmeldung-geheimnis.neu", "quellen.neu"].iter().any(|n| access.join(n).exists()));
}

/// A provider with one person. `state` has their groups, the nonce it was asked with, and whether it refuses them.
fn provider(f: &Folder, state: Arc<Mutex<(Vec<&'static str>, String, bool)>>) -> SocketAddr {
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let made = rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_string()]).unwrap();
    f.write("ca.pem", &made.cert.pem());
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let config = Arc::new(rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
        .with_single_cert(vec![made.cert.der().clone()], key).unwrap());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let own = format!("https://127.0.0.1:{}", addr.port());
    let signing = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut s = rustls::StreamOwned::new(rustls::ServerConnection::new(config.clone()).unwrap(), stream.unwrap());
            let (mut text, mut part) = (String::new(), [0; 4096]);
            // The body follows the head, and has its length there.
            while let Ok(n @ 1..) = s.read(&mut part) {
                text.push_str(std::str::from_utf8(&part[..n]).unwrap());
                let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                let length = head.lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|n| n.parse::<usize>().unwrap()));
                if body.len() >= length.unwrap_or(0) {
                    break;
                }
            }
            let point = signing.public_key().as_ref();
            let encode = |b: &[u8]| URL_SAFE_NO_PAD.encode(b);
            let (groups, nonce, refuses) = &*state.lock().unwrap();
            let (status, body) = match text.split(' ').nth(1).unwrap_or("") {
                "/.well-known/openid-configuration" => ("200 OK", format!(
                    r#"{{"issuer":"{own}","authorization_endpoint":"{own}/auth","token_endpoint":"{own}/token","jwks_uri":"{own}/keys","token_endpoint_auth_methods_supported":["client_secret_basic"]}}"#)),
                "/keys" => ("200 OK", format!(r#"{{"keys":[{{"kty":"EC","crv":"P-256","kid":"a","use":"sig","x":"{}","y":"{}"}}]}}"#, encode(&point[1..33]), encode(&point[33..65]))),
                "/token" => {
                    // jssdb:geheim&nis, both encoded first.
                    let known = text.contains("Basic anNzZGI6Z2VoZWltJTI2bmlz");
                    let right = text.contains("grant_type=authorization_code&code=richtig&") && text.contains("code_verifier=");
                    if !known {
                        ("401 Unauthorized", r#"{"error":"invalid_client"}"#.into())
                    } else if !right || *refuses {
                        ("400 Bad Request", r#"{"error":"invalid_grant"}"#.into())
                    } else {
                        let end = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 60;
                        let claims = format!(r#"{{"iss":"{own}","aud":"jssdb","sub":"17","exp":{end},"nonce":"{nonce}","preferred_username":"Anna@Firma.test","groups":{groups:?}}}"#);
                        let said = format!("{}.{}", encode(br#"{"alg":"ES256","kid":"a"}"#), encode(claims.as_bytes()));
                        let signature = signing.sign(&aws_lc_rs::rand::SystemRandom::new(), said.as_bytes()).unwrap();
                        ("200 OK", format!(r#"{{"id_token":"{said}.{}","refresh_token":"r"}}"#, encode(signature.as_ref())))
                    }
                }
                _ => ("404 Not Found", "{}".into()),
            };
            let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            s.conn.send_close_notify();
            let _ = s.flush();
        }
    });
    addr
}

#[test]
fn people_come_back_from_a_provider() {
    let f = project("provider");
    let state = Arc::new(Mutex::new((vec!["Vertrieb"], String::new(), false)));
    let at = provider(&f, state.clone());
    f.app(&["nutzer", "@p", "notfall", "--rollen", "alles"]).unwrap();
    let addr = served(&f).unwrap();
    assert!(request(addr, "GET", "/api/anmeldung", "", "").1.ends_with(r#"{"knopf":null}"#));
    assert!(request(addr, "GET", "/anmeldung/firma", "", "").1.contains("mit Name und Passwort"));
    f.write("p/zugang/anmeldung.yaml", &format!(
        "art: oidc\naussteller: https://127.0.0.1:{}\nanwendung: jssdb\nseite: http://{addr}\nca: ../../ca.pem\nknopf: \"Zur Firma\"\ngruppen: {{Vertrieb: nord}}\n", at.port()));
    f.write("p/zugang/anmeldung-geheimnis.yaml", "geheimnis: \"falsch\"\n");
    assert!(f.app(&["anmeldung", "@p"]).unwrap_err().contains("invalid_client"));
    f.write("p/zugang/anmeldung-geheimnis.yaml", "geheimnis: \"geheim&nis\"\n");
    assert!(f.app(&["anmeldung", "@p"]).unwrap().contains(&format!("http://{addr}/anmeldung/zurueck")));
    assert!(request(addr, "GET", "/api/anmeldung", "", "").1.ends_with(r#"{"knopf":"Zur Firma"}"#));

    // Begins a sign-in, and returns what comes back in the address and the cookie.
    let begin = || {
        let answer = request(addr, "GET", "/anmeldung/firma", "", "").1;
        assert!(answer.starts_with("HTTP/1.1 303") && answer.contains("; Path=/anmeldung; HttpOnly; SameSite=Lax; Max-Age=600\r\n"), "{answer}");
        let line = |start: &str| answer.lines().find_map(|l| l.strip_prefix(start)).unwrap().to_string();
        let to = line("Location: ");
        assert!(to.starts_with(&format!("https://127.0.0.1:{}/auth?response_type=code&client_id=jssdb&redirect_uri=http%3A%2F%2F", at.port())) && to.contains("&code_challenge_method=S256"), "{to}");
        let value = |n: &str| to.split('&').find_map(|p| p.strip_prefix(&format!("{n}="))).unwrap().to_string();
        state.lock().unwrap().1 = value("nonce");
        (value("state"), line("Set-Cookie: ").split(';').next().unwrap().to_string())
    };
    let back = |state: &str, code: &str, cookie: &str| request(addr, "GET", &format!("/anmeldung/zurueck?state={state}&code={code}"), cookie, "");
    let session = |answer: &str| answer.lines().find_map(|l| l.strip_prefix("Set-Cookie: ").filter(|c| c.contains("Path=/;"))).map(|c| c.split(';').next().unwrap().to_string());

    let (one, cookie) = begin();
    // Not without the cookie of the browser that began, and the right one still can.
    for wrong in ["", "x=y", &format!("{cookie}0")] {
        assert_eq!(back(&one, "richtig", wrong).0, "403");
    }
    let (status, answer) = back(&one, "richtig", &cookie);
    assert!(status == "303" && answer.contains("Location: /\r\n") && answer.contains("SameSite=Strict"), "{answer}");
    let anna = session(&answer).unwrap();
    let report = |cookie: &str| request(addr, "GET", "/api/bericht?name=summe", cookie, "");
    assert!(report(&anna).1.contains("Nord") && !report(&anna).1.contains("West"));
    assert!(request(addr, "GET", "/api/app", &anna, "").1.contains(r#""firma":true,"nutzer":"anna@firma.test""#));
    // Once only.
    assert_eq!(back(&one, "richtig", &cookie).0, "403");
    // The answer to another sign-in, a wrong code, no rights, and refused.
    let (two, cookie) = begin();
    state.lock().unwrap().1 = "andere".into();
    assert!(session(&back(&two, "richtig", &cookie).1).is_none());
    let (three, cookie) = begin();
    assert!(back(&three, "falsch", &cookie).1.contains("gilt nicht mehr"));
    let (four, cookie) = begin();
    state.lock().unwrap().0 = vec!["Kantine"];
    let answer = back(&four, "richtig", &cookie).1;
    assert!(answer.contains("keine deiner Gruppen") && answer.contains("Der Anbieter nennt: Kantine.") && session(&answer).is_none(), "{answer}");
    // The provider refuses. Only the browser that began can say so.
    let (five, cookie) = begin();
    let refuse = |cookie: &str| request(addr, "GET", &format!("/anmeldung/zurueck?state={five}&error=%3Cscript%3E&error_description=x"), cookie, "").1;
    assert!(refuse("").contains("nicht hier begonnen"));
    let refused = refuse(&cookie);
    assert!(refused.contains("abgelehnt oder abgebrochen") && !refused.contains("script>"), "{refused}");
    // A code that is none does not keep others out.
    state.lock().unwrap().0 = vec!["Vertrieb"];
    let (six, cookie) = begin();
    assert!(back(&six, "", &cookie).1.contains("gilt nicht mehr"));
    let (seven, cookie) = begin();
    assert!(session(&back(&seven, "richtig", &cookie).1).is_some());
    // A name and a password work only for local users.
    assert!(enter(addr, "anna@firma.test", "x").unwrap_err().contains("Name oder Passwort"));
}

#[test]
fn questions_set_up_the_sign_in_and_a_backup_tells_what_it_lacks() {
    let f = project("guided");
    let at = directory(&f, Arc::new(Mutex::new(Vec::new())));
    let set_up = &["anmeldung", "@p", "--einrichten"];
    // Not before somebody can get in without the directory.
    assert!(answered(&f, set_up, "").1.unwrap_err().contains("notfall --rollen alles"));
    f.app(&["nutzer", "@p", "notfall", "--rollen", "alles"]).unwrap();
    assert!(answered(&f, set_up, "active-directory\n").1.unwrap_err().contains("abgebrochen"));
    let answers = |server: &str| format!("active-directory\n{server}\nDC=firma,DC=test\nleser@firma.test\n{}\nvertrieb\nnord\nFehlt\nalles\n\n", f.0.join("ca.pem").display());
    // SAFETY: everything in this program reads the environment through std, which locks it.
    unsafe { std::env::set_var("JSSDB_PASSWORT", "Lesergeheimnis") };
    let file = f.0.join("p/zugang/anmeldung.yaml");
    let (out, done) = answered(&f, set_up, &(answers("127.0.0.1:1") + "nein\n\n"));
    assert!(out.contains("Das hat nicht geklappt") && done.is_err() && !file.exists(), "{out}");
    assert!(!f.0.join("p/zugang/firma-ca.pem").exists(), "nothing is left");
    // The second time only what was wrong has to be written again.
    let (out, done) = answered(&f, set_up, &(answers("127.0.0.1:1") + &format!("ja\n\n{at}\n") + &"\n".repeat(8)));
    assert!(out.contains("(PEM). Leer, wenn dieser Rechner sie schon kennt [") && out.contains("(- für leer)"), "{out}");
    assert!(f.0.join("p/zugang/firma-ca.pem").exists());
    assert!(done.is_ok() && out.contains("Diese Gruppe gibt es im Verzeichnis nicht") && !out.contains("Lesergeheimnis"), "{out} {done:?}");
    assert!(!fs::read_to_string(&file).unwrap().contains("Lesergeheimnis"));
    assert!(f.app(&["anmeldung", "@p"]).unwrap().contains("vertrieb: nord"));
    assert!(answered(&f, set_up, "").1.unwrap_err().contains("gibt es schon"));
    assert!(f.app(&["einrichten", "@p"]).unwrap().contains("Es fehlt nichts"));

    let way = "Nachrichten 'it' eingerichtet: Mail an a@firma.test, b@firma.test, über smtp://mail.firma.test, von c@firma.test (unverschlüsselt)";
    let note = |time: u8, text: &str| format!("{}\n", serde_json::json!({"zeit": time, "nutzer": "x", "art": "daten", "text": text}));
    f.write("p/zugang/protokoll.jsonl", &(note(1, way) + &note(2, "Quelle 'erp' eingerichtet: postgresql://leser@db.firma.test:5432/erp") + &note(3, "Nachrichten 'alt' eingerichtet: Teams") + &note(4, "Nachrichten 'alt' gelöscht")));
    f.write("p/tabellen/b_roh.yaml", "tabelle: b_roh\nart: rohdaten\nquelle: erp\nabfrage: b.sql\nfelder: {x: text}\n");
    f.write("p/b.sql", "SELECT x FROM b");
    let out = f.app(&["sichern", "@p", "@sicherungen"]).unwrap();
    let from = out.trim_end().split_once(": ").unwrap().1.to_string();
    // Paths of Windows are between quotation marks.
    let out = f.app(&["wiederherstellen", &from, "@q"]).unwrap().replace('"', "");
    let to = f.0.join("q").display().to_string();
    for line in [format!("    jssdb app quelle {to} erp postgresql://leser@db.firma.test:5432/erp\n"), format!("    jssdb app anmeldung {to} --geheimnis\n"),
        format!("    jssdb app nachricht {to} it smtp://mail.firma.test --an a@firma.test,b@firma.test --von c@firma.test --unverschluesselt\n")] {
        assert!(out.contains(&line), "{line} is not in {out}");
    }
    assert!(!out.contains("'alt'") && !out.contains("Lesergeheimnis"), "{out}");
}
