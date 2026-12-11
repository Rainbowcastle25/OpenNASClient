#[cfg(any(not(target_os = "android"), test))]
use std::ffi::OsStr;

use opennas_core::{
    ClaimRequest, CompanionInfo, Compatibility, ContentHash, Credentials, DeviceSecret,
    MIN_COMPANION_VERSION, PAIRING_PROTOCOL_VERSION, PairingLink, Platform, Secret,
    StreamingHasher, TrustConfig, Version, compatibility,
};
use opennas_protocol::pair::{self, PairError};
use rand::{
    SeedableRng,
    rngs::{StdRng, SysRng},
};
use serde::Serialize;
use tauri::{AppHandle, ipc::InvokeBody};
use url::Position;

use crate::profile::{self, TrustPolicy};

const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const INVALID_LINK: &str = "Paste a valid OpenNAS pairing link from your NAS.";
const CLIPBOARD_ERROR: &str = "Copy the pairing link from your NAS and paste it here.";
const SAVE_ERROR: &str =
    "Could not save the device credentials. Revoke this device on the NAS and try again.";

pub fn check_request(body: &InvokeBody) -> Result<(), PairingIssue> {
    match body {
        InvokeBody::Json(value) if value.as_object().is_some_and(|fields| fields.is_empty()) => {
            Ok(())
        }
        _ => Err("Invalid pairing request.".into()),
    }
}

pub async fn read_clipboard(app: &AppHandle) -> Result<(PairingLink, ContentHash), PairingIssue> {
    let raw = clipboard_link(app).await?;
    let link = PairingLink::parse(raw.expose()).map_err(|_| INVALID_LINK)?;
    // Keep only a digest between inspection and claim.
    let mut hasher = StreamingHasher::new();
    hasher.update(raw.expose().as_bytes());
    Ok((link, hasher.finalize().0))
}

pub fn require_inspection(
    inspected: Option<ContentHash>,
    clipboard: ContentHash,
) -> Result<(), PairingIssue> {
    if inspected != Some(clipboard) {
        return Err("The pairing link changed. Paste it again to review it.".into());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
async fn clipboard_link(app: &AppHandle) -> Result<Secret<String>, PairingIssue> {
    use gtk::{Clipboard, gdk};
    use std::time::Duration;
    use tokio::{sync::oneshot, time};

    let (send, receive) = oneshot::channel();
    app.run_on_main_thread(move || {
        if let Some(display) = gdk::Display::default() {
            Clipboard::for_display(&display, &gdk::SELECTION_CLIPBOARD).request_text(
                move |_, text| {
                    let _ = send.send(text.map(|text| Secret::new(text.to_owned())));
                },
            );
        }
    })
    .map_err(|_| CLIPBOARD_ERROR)?;
    time::timeout(Duration::from_secs(5), receive)
        .await
        .map_err(|_| CLIPBOARD_ERROR)?
        .map_err(|_| CLIPBOARD_ERROR)?
        .ok_or_else(|| CLIPBOARD_ERROR.into())
}

#[cfg(target_os = "windows")]
async fn clipboard_link(_app: &AppHandle) -> Result<Secret<String>, PairingIssue> {
    tokio::task::spawn_blocking(|| clipboard_win::get_clipboard_string().map(Secret::new))
        .await
        .map_err(|_| CLIPBOARD_ERROR)?
        .map_err(|_| CLIPBOARD_ERROR.into())
}

#[cfg(target_os = "android")]
async fn clipboard_link(app: &AppHandle) -> Result<Secret<String>, PairingIssue> {
    use tauri_plugin_opennas_android::OpennasAndroidExt;
    // The native read waits for the Android UI thread, so keep it off the
    // async runtime's worker.
    let app = app.clone();
    tokio::task::spawn_blocking(move || app.opennas_android().clipboard_text())
        .await
        .map_err(|_| CLIPBOARD_ERROR)?
        .map_err(|_| CLIPBOARD_ERROR)?
        .ok_or_else(|| CLIPBOARD_ERROR.into())
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "message", rename_all = "snake_case")]
pub enum PairingIssue {
    Cancelled,
    Expired(&'static str),
    Certificate(&'static str),
    Message(&'static str),
}

impl From<&'static str> for PairingIssue {
    fn from(message: &'static str) -> Self {
        Self::Message(message)
    }
}

impl From<PairError> for PairingIssue {
    fn from(error: PairError) -> Self {
        match error {
            PairError::CertificateMismatch => Self::Certificate(
                "The NAS certificate does not match this link. Copy a new link from your NAS.",
            ),
            PairError::LinkRejected => Self::Expired(
                "This link expired or was already used. Create a new link on the NAS.",
            ),
            PairError::Unreachable => {
                "Could not reach the NAS. Check the address and your network.".into()
            }
            PairError::RateLimited => {
                "Too many pairing requests. Wait a moment and try again.".into()
            }
            PairError::DeviceLimit => {
                "The NAS has reached its device limit. Revoke a device on the NAS and try again."
                    .into()
            }
            PairError::WrongCompanion => {
                "This link does not match the NAS. Copy a new link from your NAS.".into()
            }
            PairError::Protocol => "The NAS sent an invalid pairing response.".into(),
            PairError::Server => "The NAS could not complete pairing. Try again on the NAS.".into(),
        }
    }
}

#[derive(Serialize)]
struct VersionSummary {
    status: &'static str,
    companion_version: String,
    minimum_version: Option<String>,
}

impl VersionSummary {
    fn new(client: &Version, info: &CompanionInfo) -> Self {
        let (status, minimum_version) = match compatibility(client, info) {
            Compatibility::Compatible => ("compatible", None),
            Compatibility::UpdateClient => ("update_client", Some(info.min_client_version.clone())),
            Compatibility::UpdateCompanion => {
                ("update_companion", Some(MIN_COMPANION_VERSION.into()))
            }
        };
        Self {
            status,
            companion_version: info.version.clone(),
            minimum_version,
        }
    }
}

#[derive(Serialize)]
pub struct LinkSummary {
    name: String,
    host: String,
    fingerprint_prefix: String,
    compatibility: VersionSummary,
}

impl LinkSummary {
    fn new(link: &PairingLink, info: &CompanionInfo, client: &Version) -> Self {
        let hex = link.leaf_sha256.to_string();
        let fingerprint_prefix = format!(
            "{} {} {} {}",
            &hex[..4],
            &hex[4..8],
            &hex[8..12],
            &hex[12..16]
        );
        let name: String = info
            .name
            .chars()
            .filter(|&ch| display_character(ch))
            .collect();
        Self {
            name: if name.trim().is_empty() {
                "NAS".into()
            } else {
                name
            },
            host: link.origin[Position::BeforeHost..Position::AfterPort].to_owned(),
            fingerprint_prefix,
            compatibility: VersionSummary::new(client, info),
        }
    }
}

#[derive(Serialize)]
pub struct PairedSummary {
    pub endpoint: String,
    name: String,
    compatibility: VersionSummary,
}

fn client_version() -> Result<Version, PairingIssue> {
    CLIENT_VERSION
        .parse()
        .map_err(|_| "The OpenNAS version is invalid.".into())
}

pub async fn inspect(link: &PairingLink) -> Result<LinkSummary, PairingIssue> {
    let info = pair::fetch_info(link).await?;
    Ok(LinkSummary::new(link, &info, &client_version()?))
}

// Exclude characters that can reorder the host or break the native dialog's lines.
fn display_character(ch: char) -> bool {
    !ch.is_control()
        && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

#[cfg(any(not(target_os = "android"), test))]
fn device_name(hostname: Option<&OsStr>) -> String {
    let name: String = hostname
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .chars()
        .filter(|&ch| display_character(ch))
        .collect();
    let sanitized: String = name.trim().chars().take(64).collect();
    let sanitized = sanitized.trim_end();
    if sanitized.is_empty() {
        "Desktop".into()
    } else {
        sanitized.into()
    }
}

pub async fn confirm_and_claim(
    app: &AppHandle,
    link: &PairingLink,
) -> Result<(PairedSummary, ContentHash), PairingIssue> {
    let client = client_version()?;
    let mut info = pair::fetch_info(link).await?;
    match compatibility(&client, &info) {
        Compatibility::Compatible => {}
        Compatibility::UpdateClient => return Err("Update this app".into()),
        Compatibility::UpdateCompanion => return Err("Update the OpenNAS app on your NAS".into()),
    }

    let summary = LinkSummary::new(link, &info, &client);
    let device = if cfg!(target_os = "android") {
        "device"
    } else {
        "computer"
    };
    let message = format!(
        "Link this {device} to \u{2068}{}\u{2069} at {}? Certificate begins {}.",
        summary.name, summary.host, summary.fingerprint_prefix,
    );
    if !crate::dialogs::confirm(app, "Link NAS", message).await {
        return Err(PairingIssue::Cancelled);
    }

    let mut rng = StdRng::try_from_rng(&mut SysRng)
        .map_err(|_| "Could not generate secure device credentials.")?;
    #[cfg(target_os = "linux")]
    let platform = Platform::Linux;
    #[cfg(target_os = "windows")]
    let platform = Platform::Windows;
    // Pairing v1 has no Android platform value. Use a value accepted by existing companions.
    #[cfg(target_os = "android")]
    let (platform, label) = (Platform::Linux, "Android device".into());
    #[cfg(not(target_os = "android"))]
    let label = device_name(hostname::get().ok().as_deref());
    let request = ClaimRequest {
        v: PAIRING_PROTOCOL_VERSION,
        tok: link.token.clone(),
        device_name: label,
        platform,
        client_version: CLIENT_VERSION.into(),
        secret: DeviceSecret::generate(&mut rng),
    };
    let account = pair::claim(link, &request).await?;
    let TrustConfig::PinnedLeafSha256(pin) = account.config.trust else {
        return Err(PairError::Protocol.into());
    };
    let base = account.config.base_url;
    let endpoint = base.as_str().to_owned();
    let credentials = Credentials {
        username: account.username,
        password: request.secret.into_secret(),
    };
    let id = tokio::task::spawn_blocking(move || {
        profile::save_and_select(&base, credentials, TrustPolicy::CompanionPinned(pin))
    })
    .await
    .map_err(|_| SAVE_ERROR)?
    .map_err(|_| SAVE_ERROR)?;
    info.version = account.companion_version;
    info.min_client_version = account.min_client_version;
    Ok((
        PairedSummary {
            endpoint,
            name: summary.name,
            compatibility: VersionSummary::new(&client, &info),
        },
        id,
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use opennas_core::PairingToken;
    use uuid::Uuid;

    #[test]
    fn pairing_rejects_webview_supplied_auth_fields() {
        assert!(check_request(&InvokeBody::Json(serde_json::json!({}))).is_ok());
        for field in ["link", "pin", "token", "secret", "username", "confirmed"] {
            let mut request = serde_json::json!({});
            request[field] = "webview value".into();
            assert!(
                check_request(&InvokeBody::Json(request)).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn claim_requires_the_inspected_clipboard() {
        let inspected = ContentHash::from_bytes([1; 32]);
        let different = ContentHash::from_bytes([2; 32]);
        assert!(require_inspection(None, inspected).is_err());
        assert!(require_inspection(Some(inspected), different).is_err());
        assert!(require_inspection(Some(inspected), inspected).is_ok());
    }

    #[test]
    fn link_summary_returns_only_review_details() {
        let token = PairingToken::generate(&mut StdRng::seed_from_u64(1));
        let fingerprint = "3f9a1c027be490d1".repeat(4);
        let link = PairingLink {
            origin: "https://[::1]:8443/".parse().unwrap(),
            name: "Name in link".into(),
            leaf_sha256: fingerprint.parse().unwrap(),
            token,
            companion_id: Uuid::nil(),
        };
        let info = CompanionInfo {
            v: PAIRING_PROTOCOL_VERSION,
            cid: link.companion_id,
            name: "Verified NAS".into(),
            version: "0.1.0".into(),
            min_client_version: "0.1.1".into(),
        };
        let summary = LinkSummary::new(&link, &info, &Version::parse("0.1.0").unwrap());
        let json = serde_json::to_value(summary).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "name": "Verified NAS",
                "host": "[::1]:8443",
                "fingerprint_prefix": "3f9a 1c02 7be4 90d1",
                "compatibility": {
                    "status": "update_client",
                    "companion_version": "0.1.0",
                    "minimum_version": "0.1.1",
                },
            })
        );
        assert!(!json.to_string().contains(link.token.expose()));
        assert!(!json.to_string().contains(&fingerprint));
    }

    #[test]
    fn pairing_errors_map_to_sanitized_messages() {
        use PairError::*;
        let messages = [
            (
                CertificateMismatch,
                "certificate",
                "The NAS certificate does not match this link. Copy a new link from your NAS.",
            ),
            (
                LinkRejected,
                "expired",
                "This link expired or was already used. Create a new link on the NAS.",
            ),
            (
                Unreachable,
                "message",
                "Could not reach the NAS. Check the address and your network.",
            ),
            (
                RateLimited,
                "message",
                "Too many pairing requests. Wait a moment and try again.",
            ),
            (
                DeviceLimit,
                "message",
                "The NAS has reached its device limit. Revoke a device on the NAS and try again.",
            ),
            (
                WrongCompanion,
                "message",
                "This link does not match the NAS. Copy a new link from your NAS.",
            ),
            (
                Protocol,
                "message",
                "The NAS sent an invalid pairing response.",
            ),
            (
                Server,
                "message",
                "The NAS could not complete pairing. Try again on the NAS.",
            ),
        ];
        for (error, kind, message) in messages {
            let issue = PairingIssue::from(error);
            assert_eq!(
                serde_json::to_value(issue).unwrap(),
                serde_json::json!({"kind": kind, "message": message})
            );
        }
    }

    #[test]
    fn hostname_uses_at_most_64_visible_scalars_or_a_fallback() {
        assert_eq!(device_name(None), "Desktop");
        assert_eq!(device_name(Some(OsStr::new("\n \u{202e}\t"))), "Desktop");
        assert_eq!(
            device_name(Some(OsStr::new("  länd\u{202e}esk\n  "))),
            "ländesk"
        );
        assert_eq!(
            device_name(Some(OsStr::new(&"ó".repeat(65)))),
            "ó".repeat(64)
        );
    }
}
