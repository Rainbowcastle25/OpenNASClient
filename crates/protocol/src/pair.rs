//! Pinned HTTPS client for the OpenNAS companion pairing API.

use std::time::Duration;

use opennas_core::{
    ClaimRequest, ClaimResponse, CompanionInfo, ContentHash, ErrorKind, PAIRING_PROTOCOL_VERSION,
    PairingLink, ServerConfig, TrustConfig, Version,
};
use reqwest::{Client, Response, StatusCode, header, redirect, retry};
use serde::de::DeserializeOwned;
use url::Url;
use uuid::Uuid;

use crate::{TransportError, tls};

const MAX_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedAccount {
    pub config: ServerConfig,
    pub username: String,
    pub companion_version: String,
    pub min_client_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error("the NAS certificate does not match the pairing link")]
    CertificateMismatch,
    #[error("the NAS certificate is not valid yet by this device's clock")]
    CertificateNotValidYet,
    #[error("could not reach the NAS companion")]
    Unreachable,
    #[error("the pairing link is invalid, expired or already used")]
    LinkRejected,
    #[error("the NAS companion is limiting pairing requests")]
    RateLimited,
    #[error("the NAS companion has reached its paired device limit")]
    DeviceLimit,
    #[error("the NAS companion identity or protocol version does not match the pairing link")]
    WrongCompanion,
    #[error("invalid NAS companion pairing message")]
    Protocol,
    #[error("the NAS companion reported a server error")]
    Server,
}

impl PairError {
    pub const fn kind(self) -> ErrorKind {
        match self {
            Self::Unreachable | Self::RateLimited | Self::Server => ErrorKind::Transient,
            Self::LinkRejected => ErrorKind::AuthRequired,
            Self::DeviceLimit => ErrorKind::Conflict,
            Self::CertificateMismatch
            | Self::CertificateNotValidYet
            | Self::WrongCompanion
            | Self::Protocol => ErrorKind::Permanent,
        }
    }

    /// What to tell the user. Contains nothing from the link or the server.
    pub const fn user_message(self) -> &'static str {
        match self {
            Self::CertificateMismatch => {
                "The NAS certificate does not match this link. Copy a new link from your NAS."
            }
            Self::CertificateNotValidYet => {
                "This device's clock is behind the NAS. Check the date and time on both, then try again."
            }
            Self::LinkRejected => {
                "This link expired or was already used. Create a new link on the NAS."
            }
            Self::Unreachable => "Could not reach the NAS. Check the address and your network.",
            Self::RateLimited => "Too many pairing requests. Wait a moment and try again.",
            Self::DeviceLimit => {
                "The NAS has reached its device limit. Revoke a device on the NAS and try again."
            }
            Self::WrongCompanion => {
                "This link does not match the NAS. Copy a new link from your NAS."
            }
            Self::Protocol => "The NAS sent an invalid pairing response.",
            Self::Server => "The NAS could not complete pairing. Try again on the NAS.",
        }
    }

    fn request(error: reqwest::Error) -> Self {
        let error = TransportError::request(error);
        if error.certificate_change.is_some() {
            Self::CertificateMismatch
        } else if error == TransportError::certificate_not_valid_yet() {
            Self::CertificateNotValidYet
        } else if error.kind == ErrorKind::Transient {
            Self::Unreachable
        } else {
            Self::Protocol
        }
    }

    fn status(status: StatusCode) -> Self {
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::GONE => Self::LinkRejected,
            StatusCode::TOO_MANY_REQUESTS => Self::RateLimited,
            StatusCode::CONFLICT => Self::DeviceLimit,
            status if status.is_server_error() => Self::Server,
            _ => Self::Protocol,
        }
    }
}

pub async fn fetch_info(link: &PairingLink) -> Result<CompanionInfo, PairError> {
    let info = read_info(endpoint(link, "pair/v1/info")?, link.leaf_sha256).await?;
    if info.cid != link.companion_id || info.v != PAIRING_PROTOCOL_VERSION {
        return Err(PairError::WrongCompanion);
    }
    validate_versions(&info.version, &info.min_client_version)?;
    Ok(info)
}

/// The ID that the companion behind an already linked collection reports.
pub async fn fetch_companion_id(collection: &Url, pin: ContentHash) -> Result<Uuid, PairError> {
    let url = collection
        .join("/pair/v1/info")
        .map_err(|_| PairError::Protocol)?;
    Ok(read_info(url, pin).await?.cid)
}

async fn read_info(url: Url, pin: ContentHash) -> Result<CompanionInfo, PairError> {
    let response = pinned_client(pin)?
        .get(url)
        .send()
        .await
        .map_err(PairError::request)?;
    read_json(response).await
}

/// Submit a claim after checking the companion with [`fetch_info`].
pub async fn claim(link: &PairingLink, request: &ClaimRequest) -> Result<PairedAccount, PairError> {
    let url = endpoint(link, "pair/v1/claim")?;
    request.validate().map_err(|_| PairError::Protocol)?;
    let response = pinned_client(link.leaf_sha256)?
        .post(url)
        .json(request)
        .send()
        .await
        .map_err(PairError::request)?;
    let account: ClaimResponse = read_json(response).await?;
    validate_versions(&account.companion_version, &account.min_client_version)?;
    let base_url = link
        .origin
        .join(&account.dav_path)
        .map_err(|_| PairError::Protocol)?;
    if base_url.origin() != link.origin.origin() {
        return Err(PairError::Protocol);
    }
    let mut config = ServerConfig {
        base_url,
        trust: TrustConfig::PinnedLeafSha256(link.leaf_sha256),
        device_label: "OpenNAS".into(),
    };
    config.validate().map_err(|_| PairError::Protocol)?;
    Ok(PairedAccount {
        config,
        username: account.username,
        companion_version: account.companion_version,
        min_client_version: account.min_client_version,
    })
}

fn endpoint(link: &PairingLink, path: &str) -> Result<Url, PairError> {
    link.validate().map_err(|_| PairError::Protocol)?;
    link.origin.join(path).map_err(|_| PairError::Protocol)
}

fn pinned_client(pin: ContentHash) -> Result<Client, PairError> {
    let tls =
        tls::client_config(TrustConfig::PinnedLeafSha256(pin)).map_err(|_| PairError::Protocol)?;
    Client::builder()
        .use_preconfigured_tls(tls)
        .https_only(true)
        .no_proxy()
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        // Bound the whole exchange too, so a slow-drip response can't stall pairing.
        .timeout(Duration::from_secs(60))
        .build()
        .map_err(PairError::request)
}

async fn read_json<T: DeserializeOwned>(mut response: Response) -> Result<T, PairError> {
    if !response.status().is_success() {
        return Err(PairError::status(response.status()));
    }
    let mut types = response.headers().get_all(header::CONTENT_TYPE).iter();
    let content_type = types
        .next()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<mime::Mime>().ok());
    if types.next().is_some()
        || !content_type.is_some_and(|value| value.essence_str() == "application/json")
    {
        return Err(PairError::Protocol);
    }

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(PairError::request)? {
        if chunk.len() > MAX_RESPONSE_BYTES - body.len() {
            return Err(PairError::Protocol);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| PairError::Protocol)
}

fn validate_versions(companion: &str, min_client: &str) -> Result<(), PairError> {
    Version::parse(companion).map_err(|_| PairError::Protocol)?;
    Version::parse(min_client).map_err(|_| PairError::Protocol)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
