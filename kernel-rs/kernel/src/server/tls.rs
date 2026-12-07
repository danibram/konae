use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};

pub(crate) fn load(
    root: &Path,
    certificate: &Path,
    private_key: &Path,
    service: &str,
) -> Result<Arc<rustls::ServerConfig>> {
    let certificate = installation_path(root, certificate, service)?;
    let private_key = installation_path(root, private_key, service)?;
    ensure_private_key(&private_key, service)?;
    Ok(Arc::new(tls_config(&certificate, &private_key, service)?))
}

fn tls_config(
    certificate: &Path,
    private_key: &Path,
    service: &str,
) -> Result<rustls::ServerConfig> {
    let certificates = CertificateDer::pem_file_iter(certificate)
        .with_context(|| {
            format!(
                "Could not read {service} certificate {}",
                certificate.display()
            )
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    ensure!(
        !certificates.is_empty(),
        "{service} certificate {} contains no certificates.",
        certificate.display()
    );
    let key = PrivateKeyDer::from_pem_file(private_key).with_context(|| {
        format!(
            "Could not read {service} private key {}",
            private_key.display()
        )
    })?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .with_context(|| format!("{service} certificate and private key do not match"))?;
    Ok(config)
}

fn installation_path(root: &Path, value: &Path, service: &str) -> Result<PathBuf> {
    ensure!(
        !value.is_absolute(),
        "{service} TLS paths must be relative to the installation data directory."
    );
    let mut path = root.to_path_buf();
    for component in value.components() {
        match component {
            Component::Normal(part) => path.push(part),
            _ => bail!("{service} TLS paths must stay inside the installation data directory."),
        }
    }
    let canonical_root = std::fs::canonicalize(root)?;
    let canonical_path = std::fs::canonicalize(path)?;
    ensure!(
        canonical_path.starts_with(&canonical_root),
        "{service} TLS files must stay inside the installation data directory."
    );
    ensure!(
        !canonical_path.starts_with(canonical_root.join("apps")),
        "{service} TLS files must stay outside app folders."
    );
    Ok(canonical_path)
}

fn ensure_private_key(path: &Path, service: &str) -> Result<()> {
    require_private_file(path, || format!(
        "{service} private key {} must be readable only by its owner.", path.display(),
    ))
}

pub(crate) fn require_private_file(path: &Path, message: impl FnOnce() -> String) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        anyhow::ensure!(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0, "{}", message());
    }
    #[cfg(not(unix))]
    let _ = (path, message);
    Ok(())
}
