use std::sync::Arc;

use opennas_core::{ContentHash, ErrorKind, StreamingHasher, TrustConfig};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, OtherError, PeerMisbehaved,
    RootCertStore, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{CryptoProvider, verify_tls13_signature_with_raw_key},
    pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime, pem::PemObject},
};
use rustls_platform_verifier::BuilderVerifierExt;
use subtle::ConstantTimeEq;
use x509_cert::{
    Certificate,
    der::{Decode, Encode},
};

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

impl PinnedLeaf {
    /// Returns the public key of `cert` once it matches the pin.
    ///
    /// The pin covers the whole certificate, so its key needs no further X.509
    /// checks. rustls' default signature helpers parse the certificate with
    /// webpki, which only accepts X.509 v3. Many NAS appliances, including UGREEN,
    /// serve a self-signed v1 certificate, so the key is taken from the pinned
    /// certificate directly instead.
    fn pinned_key(
        &self,
        cert: &CertificateDer<'_>,
    ) -> Result<SubjectPublicKeyInfoDer<'static>, Error> {
        let mut hash = StreamingHasher::new();
        hash.update(cert.as_ref());
        let (actual, _) = hash.finalize();
        // verify_server_cert already rejected any other certificate; check again so
        // this key is never trusted without the pin.
        if !bool::from(actual.as_bytes().ct_eq(self.pin.as_bytes())) {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        let spki = Certificate::from_der(cert.as_ref())
            .map_err(|_| CertificateError::BadEncoding)?
            .tbs_certificate()
            .subject_public_key_info()
            .to_der()
            .map_err(|_| CertificateError::BadEncoding)?;
        Ok(SubjectPublicKeyInfoDer::from(spki))
    }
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
        let spki = self.pinned_key(cert)?;
        let key = webpki::RawPublicKeyEntity::try_from(&spki)
            .map_err(|_| CertificateError::BadEncoding)?;
        // Mirrors rustls::crypto::verify_tls12_signature: TLS 1.2 schemes may map
        // to several algorithms (for example ECDSA over different curves).
        let algorithms = self
            .provider
            .signature_verification_algorithms
            .mapping
            .iter()
            .find_map(|(scheme, algorithms)| (*scheme == signature.scheme).then_some(*algorithms))
            .ok_or(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme)?;
        for algorithm in algorithms {
            match key.verify_signature(*algorithm, message, signature.signature()) {
                Ok(()) => return Ok(HandshakeSignatureValid::assertion()),
                Err(webpki::Error::UnsupportedSignatureAlgorithmForPublicKeyContext(_)) => {}
                Err(_) => break,
            }
        }
        Err(CertificateError::BadSignature.into())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature_with_raw_key(
            message,
            &self.pinned_key(cert)?,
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
#[allow(clippy::unwrap_used)]
mod tests {
    use rustls::{
        ClientConnection, ServerConfig, ServerConnection, SupportedProtocolVersion,
        pki_types::PrivateKeyDer,
        server::{ClientHello, ResolvesServerCert},
        sign::CertifiedKey,
    };

    use super::*;

    // A test-only X.509 v1 self-signed certificate, like the UGREEN WebDAV default.
    const V1_CERT: &str = include_str!("../testdata/v1-self-signed-rsa.crt.pem");
    const V1_KEY: &str = include_str!("../testdata/v1-self-signed-rsa.key.pem");
    const OTHER_KEY: &str = include_str!("../testdata/other-rsa.key.pem");

    #[derive(Debug)]
    struct FixedCert(Arc<CertifiedKey>);

    impl ResolvesServerCert for FixedCert {
        fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
            Some(Arc::clone(&self.0))
        }
    }

    fn v1_leaf() -> CertificateDer<'static> {
        CertificateDer::from_pem_slice(V1_CERT.as_bytes()).unwrap()
    }

    fn pin_of(cert: &CertificateDer<'_>) -> ContentHash {
        let mut hash = StreamingHasher::new();
        hash.update(cert.as_ref());
        hash.finalize().0
    }

    /// Runs an in-memory handshake against a server presenting the v1 certificate.
    fn handshake(
        trust: TrustConfig,
        version: &'static SupportedProtocolVersion,
    ) -> Result<(), Error> {
        handshake_signed_by(V1_KEY, trust, version)
    }

    fn handshake_signed_by(
        server_key: &str,
        trust: TrustConfig,
        version: &'static SupportedProtocolVersion,
    ) -> Result<(), Error> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::from_pem_slice(server_key.as_bytes()).unwrap())
            .unwrap();
        // CertifiedKey::new skips the key/cert consistency check, which would also
        // reject a v1 certificate on the server side.
        let certified = Arc::new(CertifiedKey::new(vec![v1_leaf()], key));
        let server = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[version])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(FixedCert(certified)));
        let client = client_config(trust).unwrap();
        let name = ServerName::try_from("192.0.2.1").unwrap();
        let mut client = ClientConnection::new(Arc::new(client), name).unwrap();
        let mut server = ServerConnection::new(Arc::new(server)).unwrap();
        for _ in 0..10 {
            if !client.is_handshaking() && !server.is_handshaking() {
                return Ok(());
            }
            let mut wire = Vec::new();
            client.write_tls(&mut wire).unwrap();
            server.read_tls(&mut wire.as_slice()).unwrap();
            // The client's failure is the interesting one; a server error here only
            // reports the client's alert.
            let server_result = server.process_new_packets().map(|_| ());
            wire.clear();
            server.write_tls(&mut wire).unwrap();
            client.read_tls(&mut wire.as_slice()).unwrap();
            client.process_new_packets()?;
            server_result?;
        }
        panic!("handshake did not finish");
    }

    #[test]
    fn pinned_v1_self_signed_certificates_connect_over_tls12_and_tls13() {
        let pin = pin_of(&v1_leaf());
        for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
            assert_eq!(
                handshake(TrustConfig::PinnedLeafSha256(pin), version),
                Ok(()),
                "{version:?}"
            );
        }
    }

    #[test]
    fn v1_certificates_still_fail_without_a_matching_pin() {
        let mut wrong = *pin_of(&v1_leaf()).as_bytes();
        wrong[0] ^= 1;
        for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
            let result = handshake(
                TrustConfig::PinnedLeafSha256(ContentHash::from_bytes(wrong)),
                version,
            );
            assert!(
                matches!(
                    result,
                    Err(Error::InvalidCertificate(CertificateError::Other(_)))
                ),
                "{version:?}: {result:?}"
            );
            assert!(handshake(TrustConfig::SystemRoots, version).is_err());
        }
    }

    #[test]
    fn pinned_certificate_signed_by_another_key_is_rejected() {
        let pin = pin_of(&v1_leaf());
        for version in [&rustls::version::TLS12, &rustls::version::TLS13] {
            let result =
                handshake_signed_by(OTHER_KEY, TrustConfig::PinnedLeafSha256(pin), version);
            assert!(
                matches!(
                    result,
                    Err(Error::InvalidCertificate(CertificateError::BadSignature))
                ),
                "{version:?}: {result:?}"
            );
        }
    }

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
