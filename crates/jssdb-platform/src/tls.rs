//! Encrypted connections, with a certificate from files.

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::ServerConfig;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

/// A certificate with its key. A renewed one is used as soon as its files have changed.
pub struct Tls {
    certificate: PathBuf,
    key: PathBuf,
    now: Mutex<(Changed, Arc<ServerConfig>)>,
}

/// When the files were written.
type Changed = [Option<SystemTime>; 2];

impl Tls {
    /// Both files in PEM format, the certificate followed by those that lead to the root.
    pub fn read(certificate: &Path, key: &Path) -> Result<Tls, String> {
        let config = load(certificate, key)?;
        let now = Mutex::new((changed(certificate, key), config));
        Ok(Tls { certificate: certificate.into(), key: key.into(), now })
    }

    pub(crate) fn config(&self) -> Arc<ServerConfig> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let changed = changed(&self.certificate, &self.key);
        if changed != now.0 {
            // While only one of the two files is new they do not fit. The next change is tried again.
            now.0 = changed;
            if let Ok(new) = load(&self.certificate, &self.key) {
                now.1 = new;
            }
        }
        now.1.clone()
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
