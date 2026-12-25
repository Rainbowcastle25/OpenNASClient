use std::sync::{Arc, Mutex, PoisonError};

use opennas_core::{
    ClaimRequest, Compatibility, DeviceSecret, ErrorKind, PAIRING_PROTOCOL_VERSION, PairingLink,
    Platform, TrustConfig, Version, compatibility, device_label, display_text,
};
use opennas_protocol::pair::{self, PairError};

use crate::{FfiError, MobileRuntime};

const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// What the user reviews before linking. Never contains the pairing token.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPairingSummary {
    pub name: String,
    pub host: String,
    pub fingerprint_prefix: String,
    pub companion_version: String,
    /// Set when linking can't continue until an app is updated.
    pub update_message: Option<String>,
}

/// A linked companion. The caller already holds the device secret it supplied.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPairedAccount {
    pub base_url: String,
    pub username: String,
    pub pinned_sha256: String,
}

/// A checked pairing link. Only this object can claim it, once, so a claim
/// always uses the link the user confirmed.
#[derive(uniffi::Object)]
pub struct PairingInspection {
    link: Mutex<Option<PairingLink>>,
    summary: FfiPairingSummary,
    runtime: Arc<MobileRuntime>,
}

impl std::fmt::Debug for PairingInspection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairingInspection").finish_non_exhaustive()
    }
}

/// Reads a pairing link and checks the companion against its certificate pin.
#[uniffi::export]
pub async fn inspect_pairing_link(link: String) -> Result<Arc<PairingInspection>, FfiError> {
    let link = PairingLink::parse(&link)
        .map_err(|_| FfiError::invalid("Paste a valid OpenNAS pairing link from your NAS."))?;
    let runtime = MobileRuntime::new()?;
    let (link, info) = runtime
        .dispatch(async move {
            let info = pair::fetch_info(&link).await?;
            Ok((link, info))
        })
        .await?;
    let update_message = update_message(compatibility(&client_version()?, &info));
    let name = display_text(&info.name);
    Ok(Arc::new(PairingInspection {
        summary: FfiPairingSummary {
            name: if name.trim().is_empty() {
                "NAS".into()
            } else {
                name
            },
            host: link.host().to_owned(),
            fingerprint_prefix: link.fingerprint_prefix(),
            companion_version: info.version,
            update_message: update_message.map(Into::into),
        },
        link: Mutex::new(Some(link)),
        runtime,
    }))
}

#[uniffi::export]
impl PairingInspection {
    pub fn summary(&self) -> FfiPairingSummary {
        self.summary.clone()
    }

    /// Links this device after the user confirmed the summary. `secret` is 32
    /// random bytes in unpadded base64url from the platform's secure generator.
    pub async fn claim(
        &self,
        device_name: String,
        secret: String,
    ) -> Result<FfiPairedAccount, FfiError> {
        let secret = DeviceSecret::parse(secret)
            .map_err(|_| FfiError::invalid("Could not generate secure device credentials."))?;
        let link = self
            .link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .ok_or_else(|| FfiError::invalid("Paste the pairing link again."))?;
        let client = client_version()?;
        self.runtime
            .dispatch(async move {
                // The companion may have been updated since the inspection.
                let info = pair::fetch_info(&link).await?;
                if let Some(message) = update_message(compatibility(&client, &info)) {
                    return Err(FfiError::Operation {
                        kind: ErrorKind::Permanent.into(),
                        message: message.into(),
                    });
                }
                let request = ClaimRequest {
                    v: PAIRING_PROTOCOL_VERSION,
                    tok: link.token.clone(),
                    device_name: device_label(&device_name, "iOS device"),
                    platform: Platform::Ios,
                    client_version: CLIENT_VERSION.into(),
                    secret,
                };
                let account = pair::claim(&link, &request).await?;
                let TrustConfig::PinnedLeafSha256(pin) = account.config.trust else {
                    return Err(PairError::Protocol.into());
                };
                Ok(FfiPairedAccount {
                    base_url: account.config.base_url.into(),
                    username: account.username,
                    pinned_sha256: pin.to_string(),
                })
            })
            .await
    }
}

impl From<PairError> for FfiError {
    fn from(error: PairError) -> Self {
        Self::Operation {
            kind: error.kind().into(),
            message: error.user_message().into(),
        }
    }
}

fn client_version() -> Result<Version, FfiError> {
    CLIENT_VERSION.parse().map_err(|_| FfiError::runtime())
}

fn update_message(compatibility: Compatibility) -> Option<&'static str> {
    match compatibility {
        Compatibility::Compatible => None,
        Compatibility::UpdateClient => Some("Update this app to link your NAS."),
        Compatibility::UpdateCompanion => Some("Update the OpenNAS app on your NAS."),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use opennas_core::PairingToken;
    use rand::{SeedableRng, rngs::StdRng};

    use super::*;
    use crate::FfiErrorKind;

    fn inspection() -> PairingInspection {
        PairingInspection {
            link: Mutex::new(Some(PairingLink {
                // Nothing listens on the discard port.
                origin: "https://127.0.0.1:9/".parse().unwrap(),
                leaf_sha256: "3f".repeat(32).parse().unwrap(),
                token: PairingToken::generate(&mut StdRng::seed_from_u64(1)),
                companion_id: uuid::Uuid::nil(),
                name: "NAS".into(),
            })),
            summary: FfiPairingSummary {
                name: "NAS".into(),
                host: "127.0.0.1:9".into(),
                fingerprint_prefix: "3f3f 3f3f 3f3f 3f3f".into(),
                companion_version: "0.1.0".into(),
                update_message: None,
            },
            runtime: MobileRuntime::new().unwrap(),
        }
    }

    #[tokio::test]
    async fn a_weak_secret_is_refused_without_spending_the_link() {
        let inspection = inspection();
        for secret in ["", "short", &"A".repeat(44), "not base64url!"] {
            let error = inspection
                .claim("iPhone".into(), secret.into())
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                FfiError::Operation {
                    kind: FfiErrorKind::InvalidInput,
                    ..
                }
            ));
        }
        assert!(inspection.link.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn an_inspected_link_can_be_claimed_once() {
        let inspection = inspection();
        // 43 characters decode to 32 bytes.
        let secret = "A".repeat(43);
        let first = inspection.claim("iPhone".into(), secret.clone()).await;
        assert!(matches!(
            first,
            Err(FfiError::Operation {
                kind: FfiErrorKind::Transient,
                ..
            })
        ));
        assert_eq!(
            inspection.claim("iPhone".into(), secret).await,
            Err(FfiError::invalid("Paste the pairing link again."))
        );
    }

    #[test]
    fn diagnostics_never_show_the_token() {
        let inspection = inspection();
        let token = inspection.link.lock().unwrap().clone().unwrap().token;
        assert!(!format!("{inspection:?}{:?}", inspection.summary()).contains(token.expose()));
    }
}
