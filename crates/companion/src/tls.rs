use std::{fs, io, os::unix::fs::PermissionsExt, path::Path};

use opennas_core::ContentHash;
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ECDSA_P256_SHA256};
use rustls_pki_types::{CertificateDer, pem::PemObject};
use time::{Duration, OffsetDateTime};
use url::Host;
use zeroize::Zeroizing;

use crate::{
    config::Identity,
    security::digest,
    store::{publish, stage, sync_directory},
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum TlsError {
    #[error("could not read or write the companion TLS files")]
    Io(#[from] io::Error),
    #[error("could not generate the companion TLS certificate")]
    Generate,
    #[error("invalid companion TLS certificate")]
    InvalidCertificate,
    #[error("companion TLS key must have mode 0600")]
    KeyPermissions,
}

pub(crate) fn load_or_create(
    state: &Path,
    identity: &Identity,
    now: OffsetDateTime,
) -> Result<ContentHash, TlsError> {
    let tls = state.join("tls");
    if !tls.try_exists()? {
        let staged = tempfile::tempdir_in(state)?;
        let mut names = vec!["localhost".to_owned()];
        if let Some(host) = identity.public_host() {
            let host = match host {
                Host::Domain(name) => name.to_owned(),
                Host::Ipv4(ip) => ip.to_string(),
                Host::Ipv6(ip) => ip.to_string(),
            };
            if host != "localhost" {
                names.push(host);
            }
        }
        let mut params = CertificateParams::new(names).map_err(|_| TlsError::Generate)?;
        params
            .distinguished_name
            .push(DnType::CommonName, "OpenNAS Companion");
        params.not_before = now;
        params.not_after = now + Duration::days(825);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).map_err(|_| TlsError::Generate)?;
        let leaf = params.self_signed(&key).map_err(|_| TlsError::Generate)?;
        let key_pem = Zeroizing::new(key.serialize_pem());
        let dir = staged.path();
        publish(stage(dir, key_pem.as_bytes())?, &dir.join("key.pem"))?;
        publish(stage(dir, leaf.pem().as_bytes())?, &dir.join("cert.pem"))?;
        sync_directory(dir)?;
        fs::rename(dir, &tls)?;
        sync_directory(state)?;
    }

    let key = fs::symlink_metadata(tls.join("key.pem"))?;
    if !key.is_file() || key.permissions().mode() & 0o7777 != 0o600 {
        return Err(TlsError::KeyPermissions);
    }
    let leaf = CertificateDer::from_pem_file(tls.join("cert.pem"))
        .map_err(|_| TlsError::InvalidCertificate)?;
    Ok(digest(leaf.as_ref()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_first_leaf_and_owner_only_key_across_restarts() {
        let state = tempfile::tempdir().unwrap();
        let identity = Identity::new("NAS".into(), Some("https://[fd00::1]:8443")).unwrap();
        let now = OffsetDateTime::now_utc();
        let initial = load_or_create(state.path(), &identity, now).unwrap();
        let changed_name = Identity::new("NAS".into(), Some("https://nas.local")).unwrap();
        let again = load_or_create(state.path(), &changed_name, now + Duration::days(1)).unwrap();
        assert_eq!(initial, again);
        let key = state.path().join("tls/key.pem");
        fs::set_permissions(key, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            load_or_create(state.path(), &identity, now),
            Err(TlsError::KeyPermissions)
        ));
    }
}
