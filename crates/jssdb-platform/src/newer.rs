//! Whether a newer version of JSSDB is published. It is only shown; nobody downloads or installs anything here.
//!
//! GitHub learns that some JSSDB asked, from which address of the internet, and nothing else: neither the
//! version nor anything about the project. Without a way to the internet nothing happens, and nobody is told.

use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig};

const PUBLISHED: &str = "https://api.github.com/repos/Exc3pt10n/jssdb/releases?per_page=30";
/// Where people read what has changed and get the files.
const PAGE: &str = "https://github.com/Exc3pt10n/jssdb/releases/tag/v";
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

/// `None` if GitHub did not answer as it should.
fn ask() -> Option<Option<String>> {
    let tls = TlsConfig::builder().root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).build();
    let agent: Agent = Agent::config_builder().tls_config(tls).https_only(true).max_redirects(3).timeout_global(Some(PATIENCE)).user_agent("jssdb").build().into();
    let mut answer = agent.get(PUBLISHED).call().ok()?;
    let text = answer.body_mut().with_config().limit(MAX_ANSWER).read_to_string().ok()?;
    newest(&serde_json::from_str(&text).ok()?, env!("CARGO_PKG_VERSION"))
}

/// The newest of the published versions if it is newer than `own`. Previews count only for who uses one, and a version
/// counts once it has its files: they are built after it is published, and the checksums come last.
fn newest(all: &Value, own: &str) -> Option<Option<String>> {
    let own = version(own)?;
    let found = all.as_array()?.iter()
        .filter(|r| r["draft"] != true && (own[0] == 0 || r["prerelease"] != true))
        .filter(|r| r["assets"].as_array().is_some_and(|a| a.iter().any(|f| f["name"] == "SHA256SUMS" && f["state"] == "uploaded")))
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

    /// Needs the internet: cargo test -p jssdb-platform github_answers -- --ignored
    #[test]
    #[ignore = "needs the internet"]
    fn github_answers() {
        assert!(ask().is_some());
    }
}
