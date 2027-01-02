//! Whether a newer version of JSSDB is published. The platform only shows it. Fetching it is a command of its own,
//! which `jssdb-server update` on a server with Linux uses.
//!
//! GitHub learns that some JSSDB asked, from which address of the internet, and nothing else: neither the
//! version nor anything about the project. Without a way to the internet nothing happens, and nobody is told.

use aws_lc_rs::digest::{SHA256, digest};
use serde_json::Value;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

const PUBLISHED: &str = "https://api.github.com/repos/Exc3pt10n/jssdb/releases?per_page=30";
/// Where people read what has changed and get the files.
const PAGE: &str = "https://github.com/Exc3pt10n/jssdb/releases/tag/v";
/// Where the files of a version are, which are public.
const FILES: &str = "https://github.com/Exc3pt10n/jssdb/releases/download/v";
const SUMS: &str = "SHA256SUMS";
const MAX_PACKAGE: u64 = 300 << 20;
const FETCHING: Duration = Duration::from_secs(15 * 60);
/// Who starts JSSDB only for a moment does not ask.
const FIRST: Duration = Duration::from_secs(60);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
const PATIENCE: Duration = Duration::from_secs(20);
const MAX_ANSWER: u64 = 4 << 20;

/// The program serves one project, so there is one answer.
static NEWER: Mutex<Option<String>> = Mutex::new(None);

type Version = [u32; 3];

/// Number and page of the newest version, if it is newer than this one.
pub fn newer() -> Option<(String, String)> {
    let n = NEWER.lock().unwrap_or_else(PoisonError::into_inner).clone()?;
    let page = format!("{PAGE}{n}");
    Some((n, page))
}

/// Ask every day until the program ends.
pub fn keep_asking() {
    // It is no reason not to start.
    let _ = std::thread::Builder::new().spawn(|| {
        std::thread::sleep(FIRST);
        loop {
            if let Some(found) = ask() {
                let mut now = NEWER.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(n) = found.as_ref().filter(|_| *now != found) {
                    eprintln!("Es gibt eine neuere Version von JSSDB, {n}: {PAGE}{n}");
                }
                *now = found;
            }
            std::thread::sleep(EVERY);
        }
    });
}

/// Only encrypted, and only to servers whose certificate this computer trusts.
fn agent(patience: Duration) -> Agent {
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).build();
    Agent::config_builder().tls_config(tls).https_only(true).max_redirects(3).timeout_global(Some(patience)).user_agent("jssdb").build().into()
}

/// Fetch the package for Linux of the newest version, if it is newer than this program, and its checksums. Nothing but
/// the number comes from the list of versions, and it is only digits. Returns what to say; the folder has files only if
/// the package fits its checksum.
pub fn fetch(into: &Path) -> Result<String, String> {
    let failed = |e: std::io::Error| format!("{}: {e}", into.display());
    let newest = ask().ok_or("GitHub antwortet nicht oder nicht wie erwartet. Der Server braucht für ein Update https://api.github.com und https://github.com, auf Wunsch über den Proxy in HTTPS_PROXY")?;
    let Some(version) = newest else { return Ok(format!("{} ist die neueste Version", env!("CARGO_PKG_VERSION"))) };
    let name = format!("jssdb-server-{version}-linux-x86_64.tar.gz");
    let agent = agent(FETCHING);
    let get = |file: &str, most: u64| {
        let wrong = |e: ureq::Error| format!("{file} von Version {version} ließ sich nicht holen: {e}");
        agent.get(format!("{FILES}{version}/{file}")).call().map_err(wrong)?.body_mut().with_config().limit(most).read_to_vec().map_err(wrong)
    };
    let sums = String::from_utf8(get(SUMS, MAX_ANSWER)?).map_err(|_| format!("{SUMS} ist unlesbar"))?;
    let package = get(&name, MAX_PACKAGE)?;
    fits(&sums, &name, &package)?;
    std::fs::write(into.join(&name), package).map_err(failed)?;
    std::fs::write(into.join(SUMS), sums).map_err(failed)?;
    Ok(format!("Geholt: {name}"))
}

/// Whether a file is the one that its checksum tells of.
fn fits(sums: &str, name: &str, content: &[u8]) -> Result<(), String> {
    let is: String = digest(&SHA256, content).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    let mut of = sums.lines().filter_map(|l| l.split_once("  ")).filter(|l| l.1 == name);
    match (of.next(), of.next()) {
        (Some((sum, _)), None) if sum == is => Ok(()),
        _ => Err(format!("{name} passt nicht zu seiner Prüfsumme. Nichts davon wird benutzt")),
    }
}

/// `None` if GitHub did not answer as it should.
fn ask() -> Option<Option<String>> {
    let mut answer = agent(PATIENCE).get(PUBLISHED).call().ok()?;
    let text = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_string().ok()?;
    newest(&serde_json::from_str(&text).ok()?, env!("CARGO_PKG_VERSION"))
}

/// The newest of the published versions if it is newer than `own`. Previews count only for who uses one, and a version
/// counts once it has its files: they are built after it is published, and the checksums come last.
fn newest(all: &Value, own: &str) -> Option<Option<String>> {
    let own = version(own)?;
    let found = all.as_array()?.iter()
        .filter(|r| r["draft"] != true && (own[0] == 0 || r["prerelease"] != true))
        .filter(|r| r["assets"].as_array().is_some_and(|a| a.iter().any(|f| f["name"] == SUMS && f["state"] == "uploaded")))
        .filter_map(|r| version(r["tag_name"].as_str()?.strip_prefix('v')?))
        .max();
    Some(found.filter(|v| *v > own).map(|[a, b, c]| format!("{a}.{b}.{c}")))
}

fn version(s: &str) -> Option<Version> {
    let parts: Option<Vec<u32>> = s.split('.').map(|p| p.parse().ok()).collect();
    parts?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_newer_version_is_news() {
        let out = |tag: &str, prerelease: bool| json!({"tag_name": tag, "draft": false, "prerelease": prerelease, "assets": [{"name": "x.zip", "state": "uploaded"}, {"name": "SHA256SUMS", "state": "uploaded"}]});
        let all = json!([out("v0.9.0", true), out("v0.10.1", true), out("v0.10.0", true), out("nightly", true), out("v7", true), out("v1.0.0-rc.1", true)]);
        assert_eq!(newest(&all, "0.9.0"), Some(Some("0.10.1".into())));
        assert_eq!(newest(&all, "0.10.1"), Some(None));
        assert_eq!(newest(&all, "0.11.0"), Some(None));
        // Published, but its files are still being built.
        let all = json!([{"tag_name": "v0.11.0", "draft": false, "prerelease": true, "assets": [{"name": "x.zip", "state": "uploaded"}, {"name": "SHA256SUMS", "state": "starter"}]}, out("v0.10.1", true)]);
        assert_eq!(newest(&all, "0.9.0"), Some(Some("0.10.1".into())));
        // Who runs a finished version is not led to a preview.
        let all = json!([out("v1.1.0", true), out("v1.0.1", false), {"tag_name": "v3.0.0", "draft": true}]);
        assert_eq!(newest(&all, "1.0.0"), Some(Some("1.0.1".into())));
        assert_eq!(newest(&json!([]), "0.2.0"), Some(None));
        assert_eq!(newest(&json!({"message": "rate limit"}), "0.2.0"), None);
        assert!(newest(&json!([]), env!("CARGO_PKG_VERSION")).is_some());
    }

    #[test]
    fn a_package_has_to_fit_its_checksum() {
        let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let sums = format!("{sum}  a.tar.gz\n{}  b.tar.gz\n", "0".repeat(64));
        assert!(fits(&sums, "a.tar.gz", b"abc").is_ok());
        assert!(fits(&sums, "a.tar.gz", b"abd").is_err() && fits(&sums, "b.tar.gz", b"abc").is_err() && fits(&sums, "c.tar.gz", b"abc").is_err());
        assert!(fits(&format!("{sums}{sum}  a.tar.gz\n"), "a.tar.gz", b"abc").is_err());
    }

    /// Needs the internet: cargo test -p jssdb-platform github_answers -- --ignored
    #[test]
    #[ignore = "needs the internet"]
    fn github_answers() {
        assert!(ask().is_some());
    }
}
