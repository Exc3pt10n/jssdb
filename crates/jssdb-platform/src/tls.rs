//! Encrypted connections, with a certificate from files.

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use rustls_platform_verifier::ConfigVerifierExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// A certificate with its key. A renewed one is used as soon as its files have changed.
pub struct Tls {
    certificate: PathBuf,
    key: PathBuf,
    now: Mutex<InUse>,
}

struct InUse {
    changed: Changed,
    config: Arc<ServerConfig>,
    /// Why files that changed since are not in use.
    refused: Option<String>,
}

/// When the files were written.
type Changed = [Option<SystemTime>; 2];

impl Tls {
    /// Both files in PEM format, the certificate followed by those that lead to the root.
    pub fn read(certificate: &Path, key: &Path) -> Result<Tls, String> {
        let config = load(certificate, key)?;
        let now = Mutex::new(InUse { changed: changed(certificate, key), config, refused: None });
        Ok(Tls { certificate: certificate.into(), key: key.into(), now })
    }

    pub(crate) fn config(&self) -> Arc<ServerConfig> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = changed(&self.certificate, &self.key);
        if changed != now.changed {
            // Until it succeeds every connection tries again: while only one of the two files is new they do
            // not fit, and rights that are put right later do not change the time of a file.
            match load(&self.certificate, &self.key) {
                Ok(new) => {
                    eprintln!("Das erneuerte Zertifikat ist in Gebrauch");
                    *now = InUse { changed, config: new, refused: None };
                }
                Err(e) if now.refused.as_ref() != Some(&e) => {
                    eprintln!("Das erneuerte Zertifikat geht nicht, das alte bleibt in Gebrauch: {e}");
                    now.refused = Some(e);
                }
                Err(_) => {}
            }
        }
        now.config.clone()
    }
}

fn changed(certificate: &Path, key: &Path) -> Changed {
    [certificate, key].map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
}

fn load(certificate: &Path, key: &Path) -> Result<Arc<ServerConfig>, String> {
    let failed = |p: &Path, e: &dyn std::fmt::Display| format!("{}: {e}", p.display());
    let chain: Vec<_> = CertificateDer::pem_file_iter(certificate)
        .and_then(Iterator::collect)
        .map_err(|e| failed(certificate, &e))?;
    if chain.is_empty() {
        return Err(failed(certificate, &"darin steht kein Zertifikat im PEM-Format"));
    }
    let secret = PrivateKeyDer::from_pem_file(key).map_err(|e| failed(key, &e))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_no_client_auth().with_single_cert(chain, secret))
        .map_err(|e| format!("Zertifikat und Schlüssel gehen nicht: {e}"))?;
    Ok(Arc::new(config))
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
