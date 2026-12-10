use std::sync::Arc;

use opennas_core::{ContentHash, ErrorKind, StreamingHasher, TrustConfig};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, OtherError, RootCertStore,
    SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use rustls_platform_verifier::BuilderVerifierExt;
use subtle::ConstantTimeEq;
use x509_cert::{Certificate, der::Decode};

use crate::{CertificateChange, TransportError};

pub(crate) fn client_config(trust: TrustConfig) -> Result<ClientConfig, TransportError> {
    // Match reqwest's selected rustls provider and use it for all signature checks.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| tls_config_error())?;
    let builder = match trust {
        TrustConfig::SystemRoots => builder
            .with_platform_verifier()
            .map_err(|_| tls_config_error())?,
        TrustConfig::CustomCaPem(pem) => {
            let mut roots = RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(pem.as_bytes()) {
                roots
                    .add(cert.map_err(|_| invalid_ca())?)
                    .map_err(|_| invalid_ca())?;
            }
            if roots.is_empty() {
                return Err(invalid_ca());
            }
            builder.with_root_certificates(roots)
        }
        TrustConfig::PinnedLeafSha256(pin) => builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedLeaf { pin, provider })),
    };
    Ok(builder.with_no_client_auth())
}

fn tls_config_error() -> TransportError {
    TransportError::new(ErrorKind::Permanent, "Could not configure WebDAV TLS")
}

fn invalid_ca() -> TransportError {
    TransportError::new(ErrorKind::InvalidInput, "Invalid WebDAV CA certificate")
}

#[derive(Debug)]
struct PinnedLeaf {
    pin: ContentHash,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for PinnedLeaf {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        let mut hash = StreamingHasher::new();
        hash.update(end_entity.as_ref());
        let (actual, _) = hash.finalize();
        let cert = Certificate::from_der(end_entity.as_ref())
            .map_err(|_| CertificateError::BadEncoding)?;
        let tbs = cert.tbs_certificate();
        let validity = tbs.validity();
        if !bool::from(actual.as_bytes().ct_eq(self.pin.as_bytes())) {
            let change = CertificateChange {
                fingerprint: actual,
                // A peer-controlled subject must not introduce dialog line breaks
                // or invisible direction changes. Escape it and bound its display.
                subject: tbs
                    .subject()
                    .to_string()
                    .escape_default()
                    .take(1024)
                    .collect(),
                not_before: validity.not_before.to_string(),
                not_after: validity.not_after.to_string(),
            };
            return Err(CertificateError::Other(OtherError(Arc::new(change))).into());
        }
        check_validity(
            now.as_secs(),
            validity.not_before.to_unix_duration().as_secs(),
            validity.not_after.to_unix_duration().as_secs(),
        )?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls12_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(
            message,
            cert,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn check_validity(now: u64, not_before: u64, not_after: u64) -> Result<(), CertificateError> {
    if now < not_before {
        return Err(CertificateError::NotValidYet);
    }
    if now > not_after {
        return Err(CertificateError::Expired);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_only_work_during_the_certificate_validity_period() {
        assert_eq!(
            check_validity(9, 10, 20),
            Err(CertificateError::NotValidYet)
        );
        assert_eq!(check_validity(10, 10, 20), Ok(()));
        assert_eq!(check_validity(20, 10, 20), Ok(()));
        assert_eq!(check_validity(21, 10, 20), Err(CertificateError::Expired));
    }

    #[test]
    fn rejects_empty_and_bad_ca_pems() {
        for pem in [
            "",
            "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----",
        ] {
            let result = client_config(TrustConfig::CustomCaPem(pem.into()));
            assert!(matches!(result, Err(error) if error.kind == ErrorKind::InvalidInput));
        }
    }
}
