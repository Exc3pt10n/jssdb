//! Encrypted connections, with a certificate from files.

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rustls_platform_verifier::ConfigVerifierExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;
use x509_parser::prelude::{FromDer, X509Certificate};

/// A certificate with its key. A renewed one is used as soon as its files have changed.
pub struct Tls {
    certificate: PathBuf,
    key: PathBuf,
    now: Mutex<InUse>,
}

struct InUse {
    changed: Changed,
    config: Arc<ServerConfig>,
    good: Times,
    /// Why files that changed since are not in use, and since when.
    refused: Option<(String, i64)>,
}

/// How long the certificate in use is good for, in microseconds since 1970.
#[derive(Clone, Debug)]
pub struct Validity {
    pub from: i64,
    pub until: i64,
    /// Why a newer one is not in use, and since when.
    pub refused: Option<(String, i64)>,
}

/// From when to when a certificate can be used, if it says so in a way we understand.
type Times = Option<(i64, i64)>;

/// When the files were written.
type Changed = [Option<SystemTime>; 2];

impl Tls {
    /// Both files in PEM format, the certificate followed by those that lead to the root.
    pub fn read(certificate: &Path, key: &Path) -> Result<Tls, String> {
        let (config, good) = load(certificate, key)?;
        let now = Mutex::new(InUse { changed: changed(certificate, key), config, good, refused: None });
        Ok(Tls { certificate: certificate.into(), key: key.into(), now })
    }

    pub(crate) fn config(&self) -> Arc<ServerConfig> {
        self.latest().config.clone()
    }

    pub(crate) fn validity(&self) -> Option<Validity> {
        let now = self.latest();
        now.good.map(|(from, until)| Validity { from, until, refused: now.refused.clone() })
    }

    fn latest(&self) -> MutexGuard<'_, InUse> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = changed(&self.certificate, &self.key);
        if changed != now.changed {
            // Until it succeeds every connection tries again: while only one of the two files is new they do
            // not fit, and rights that are put right later do not change the time of a file.
            match load(&self.certificate, &self.key) {
                Ok((config, good)) => {
                    eprintln!("Das erneuerte Zertifikat ist in Gebrauch");
                    *now = InUse { changed, config, good, refused: None };
                }
                Err(e) if now.refused.as_ref().is_none_or(|(r, _)| *r != e) => {
                    eprintln!("Das erneuerte Zertifikat geht nicht, das alte bleibt in Gebrauch: {e}");
                    let since = now.refused.as_ref().map_or_else(crate::runs::now, |(_, since)| *since);
                    now.refused = Some((e, since));
                }
                Err(_) => {}
            }
        }
        now
    }
}

fn changed(certificate: &Path, key: &Path) -> Changed {
    [certificate, key].map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

fn load(certificate: &Path, key: &Path) -> Result<(Arc<ServerConfig>, Times), String> {
    let failed = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let chain: Vec<_> = CertificateDer::pem_file_iter(certificate)
        .and_then(Iterator::collect)
        .map_err(|e| failed(certificate, &e))?;
    if chain.is_empty() {
        return Err(failed(certificate, &"darin steht kein Zertifikat im PEM-Format"));
    }
    let good = validity(&chain);
    let secret = PrivateKeyDer::from_pem_file(key).map_err(|e| failed(key, &e))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(chain, secret))
        .map_err(|e| format!("Zertifikat und Schlüssel gehen nicht: {e}"))?;
    Ok((Arc::new(config), good))
}

/// The time in which all certificates of a chain can be used.
fn validity(chain: &[CertificateDer]) -> Times {
    let one = |c: &CertificateDer| {
        let v = X509Certificate::from_der(c).ok()?.1.tbs_certificate.validity;
        Some((v.not_before.timestamp().checked_mul(1_000_000)?, v.not_after.timestamp().saturating_mul(1_000_000)))
    };
    let all: Vec<_> = chain.iter().map(one).collect::<Option<_>>()?;
    Some((all.iter().map(|v| v.0).max()?, all.iter().map(|v| v.1).min()?))
}

/// Tell the parts that do not get their cryptography from us what to use.
pub fn install() {
    // Another part of the program may have done so already.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// For connections to others, who must have a certificate that the system trusts, or one of the
/// `authority` in PEM format.
pub fn client(authority: Option<&[u8]>) -> Result<ClientConfig, String> {
    let provider = rustls::crypto::aws_lc_rs::default_provider();
    let Some(pem) = authority else {
        install();
        return ClientConfig::with_platform_verifier().map_err(|e| e.to_string());
    };
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_slice_iter(pem) {
        roots.add(c.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    }
    if roots.is_empty() {
        return Err("darin steht kein Zertifikat im PEM-Format".into());
    }
    let builder = ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions();
    Ok(builder.map_err(|e| e.to_string())?.with_root_certificates(roots).with_no_client_auth())
}
