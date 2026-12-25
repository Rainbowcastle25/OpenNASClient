//! Wire contract for linking a device to an OpenNAS companion.

use std::str::FromStr;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use subtle::ConstantTimeEq;
use url::{Position, Url};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{ContentHash, Secret, path::validate_base_path};

pub const PAIRING_PROTOCOL_VERSION: u32 = 1;
pub const MIN_COMPANION_VERSION: &str = "0.1.0";

const LINK_PREFIX: &str = "opennas://pair/v1#";
const MAX_LINK_BYTES: usize = 1024;
const TOKEN_BYTES: usize = 16;
const DEVICE_SECRET_BYTES: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingLink {
    pub origin: Url,
    pub leaf_sha256: ContentHash,
    pub token: PairingToken,
    pub companion_id: Uuid,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error("pairing link exceeds the size limit")]
    LinkTooLong,
    #[error("invalid pairing link prefix")]
    Prefix,
    #[error("invalid pairing link payload")]
    Payload,
    #[error("unsupported pairing protocol version")]
    ProtocolVersion,
    #[error("pairing requires an HTTPS origin")]
    Origin,
    #[error("invalid pairing certificate fingerprint")]
    Fingerprint,
    #[error("invalid pairing token")]
    Token,
    #[error("invalid pairing device secret")]
    DeviceSecret,
    #[error("invalid pairing display name")]
    Name,
    #[error("invalid pairing software version")]
    Version,
    #[error("invalid paired device username")]
    Username,
    #[error("invalid paired WebDAV collection path")]
    DavPath,
}

impl PairingLink {
    pub fn parse(input: &str) -> Result<Self, PairingError> {
        if input.len() > MAX_LINK_BYTES {
            return Err(PairingError::LinkTooLong);
        }
        let encoded = input
            .trim_ascii()
            .strip_prefix(LINK_PREFIX)
            .ok_or(PairingError::Prefix)?;
        let mut json = Zeroizing::new([0; MAX_LINK_BYTES]);
        let json_len = URL_SAFE_NO_PAD
            .decode_slice(encoded, &mut *json)
            .map_err(|_| PairingError::Payload)?;

        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Payload {
            v: u32,
            url: String,
            fp: String,
            tok: PairingToken,
            cid: Uuid,
            name: String,
        }

        let payload: Payload =
            serde_json::from_slice(&json[..json_len]).map_err(|_| PairingError::Payload)?;
        if payload.v != PAIRING_PROTOCOL_VERSION {
            return Err(PairingError::ProtocolVersion);
        }
        let origin = parse_origin(&payload.url)?;
        if payload.fp.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return Err(PairingError::Fingerprint);
        }
        let leaf_sha256 = payload.fp.parse().map_err(|_| PairingError::Fingerprint)?;
        validate_name(&payload.name)?;
        Ok(Self {
            origin,
            leaf_sha256,
            token: payload.tok,
            companion_id: payload.cid,
            name: payload.name,
        })
    }

    /// Returns the sensitive link for the owner to share with the device.
    pub fn encode(&self) -> String {
        #[derive(Serialize)]
        struct Payload<'a> {
            v: u32,
            url: &'a str,
            fp: ContentHash,
            tok: &'a PairingToken,
            cid: Uuid,
            name: &'a str,
        }

        let payload = Payload {
            v: PAIRING_PROTOCOL_VERSION,
            url: self.origin.as_str(),
            fp: self.leaf_sha256,
            tok: &self.token,
            cid: self.companion_id,
            name: &self.name,
        };
        // Serialization to a Vec cannot fail for these string and integer fields.
        let Ok(json) = serde_json::to_vec(&payload) else {
            unreachable!("pairing link fields are JSON serializable");
        };
        let json = Zeroizing::new(json);
        let mut link = String::from(LINK_PREFIX);
        URL_SAFE_NO_PAD.encode_string(json.as_slice(), &mut link);
        link
    }

    /// The address to show before pairing, without the scheme.
    pub fn host(&self) -> &str {
        &self.origin[Position::BeforeHost..Position::AfterPort]
    }

    /// The first 16 hex digits of the certificate pin, grouped for comparison.
    pub fn fingerprint_prefix(&self) -> String {
        let hex = self.leaf_sha256.to_string();
        format!(
            "{} {} {} {}",
            &hex[..4],
            &hex[4..8],
            &hex[8..12],
            &hex[12..16]
        )
    }

    /// Also checks links constructed directly from public fields.
    pub fn validate(&self) -> Result<(), PairingError> {
        validate_origin(&self.origin)?;
        validate_name(&self.name)
    }
}

/// Drops characters that can reorder text or break the lines of a confirmation dialog.
pub fn display_text(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .collect()
}

/// A device label for the companion's list: visible text, at most 64 characters.
pub fn device_label(name: &str, fallback: &str) -> String {
    let name: String = display_text(name).trim().chars().take(64).collect();
    let name = name.trim_end();
    if name.is_empty() { fallback } else { name }.to_owned()
}

fn parse_origin(input: &str) -> Result<Url, PairingError> {
    // Check the raw authority and path before URL parsing normalizes them.
    let (_, rest) = input.split_once("://").ok_or(PairingError::Origin)?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if authority.is_empty()
        || authority.contains('@')
        || !matches!(path, "" | "/")
        || input.contains(['?', '#', '\\'])
        || input
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(PairingError::Origin);
    }
    let url = Url::parse(input).map_err(|_| PairingError::Origin)?;
    validate_origin(&url)?;
    Ok(url)
}

fn validate_origin(url: &Url) -> Result<(), PairingError> {
    if url.scheme() != "https"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err(PairingError::Origin);
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct PairingToken(Secret<String>);

impl PairingToken {
    pub fn generate(rng: &mut impl rand::CryptoRng) -> Self {
        Self(generate_value::<TOKEN_BYTES>(rng))
    }

    pub fn parse(value: String) -> Result<Self, PairingError> {
        let value = Secret::new(value);
        validate_encoded_value(value.expose(), TOKEN_BYTES).ok_or(PairingError::Token)?;
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl PartialEq for PairingToken {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.expose().as_bytes().ct_eq(other.expose().as_bytes()))
    }
}

impl Eq for PairingToken {}

impl Serialize for PairingToken {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for PairingToken {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

#[derive(Debug, Clone)]
pub struct DeviceSecret(Secret<String>);

impl DeviceSecret {
    pub fn generate(rng: &mut impl rand::CryptoRng) -> Self {
        Self(generate_value::<DEVICE_SECRET_BYTES>(rng))
    }

    /// Accepts a secret generated by a native platform RNG.
    pub fn parse(value: String) -> Result<Self, PairingError> {
        let value = Secret::new(value);
        validate_encoded_value(value.expose(), DEVICE_SECRET_BYTES)
            .ok_or(PairingError::DeviceSecret)?;
        Ok(Self(value))
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }

    pub fn into_secret(self) -> Secret<String> {
        self.0
    }
}

impl Serialize for DeviceSecret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.expose())
    }
}

impl<'de> Deserialize<'de> for DeviceSecret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(String::deserialize(deserializer)?).map_err(de::Error::custom)
    }
}

fn generate_value<const N: usize>(rng: &mut impl rand::CryptoRng) -> Secret<String> {
    let mut bytes = Zeroizing::new([0; N]);
    rng.fill_bytes(&mut *bytes);
    Secret::new(URL_SAFE_NO_PAD.encode(bytes.as_slice()))
}

fn validate_encoded_value(value: &str, expected_bytes: usize) -> Option<()> {
    let mut decoded = Zeroizing::new([0; DEVICE_SECRET_BYTES]);
    let bytes = URL_SAFE_NO_PAD.decode_slice(value, &mut *decoded).ok()?;
    (bytes == expected_bytes).then_some(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompanionInfo {
    pub v: u32,
    pub cid: Uuid,
    /// Shown to the user, so it follows the same rules as the link's display name.
    #[serde(deserialize_with = "deserialize_name")]
    pub name: String,
    pub version: String,
    pub min_client_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimRequest {
    pub v: u32,
    pub tok: PairingToken,
    #[serde(deserialize_with = "deserialize_name")]
    pub device_name: String,
    pub platform: Platform,
    pub client_version: String,
    pub secret: DeviceSecret,
}

impl ClaimRequest {
    pub fn validate(&self) -> Result<(), PairingError> {
        if self.v != PAIRING_PROTOCOL_VERSION {
            return Err(PairingError::ProtocolVersion);
        }
        validate_name(&self.device_name)?;
        Version::parse(&self.client_version)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Linux,
    Windows,
    Ios,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimResponse {
    #[serde(deserialize_with = "deserialize_username")]
    pub username: String,
    #[serde(deserialize_with = "deserialize_dav_path")]
    pub dav_path: String,
    pub companion_version: String,
    pub min_client_version: String,
}

fn validate_name(name: &str) -> Result<(), PairingError> {
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(PairingError::Name);
    }
    Ok(())
}

fn deserialize_name<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    validate_name(&value).map_err(de::Error::custom)?;
    Ok(value)
}

fn deserialize_username<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if let Some(suffix) = value.strip_prefix("device-")
        && let Ok(id) = Uuid::parse_str(suffix)
        && id.hyphenated().encode_lower(&mut Uuid::encode_buffer()) == suffix
    {
        return Ok(value);
    }
    Err(de::Error::custom(PairingError::Username))
}

fn deserialize_dav_path<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let value = String::deserialize(deserializer)?;
    if value.ends_with('/') && !value.contains(['?', '#']) && validate_base_path(&value).is_ok() {
        return Ok(value);
    }
    Err(de::Error::custom(PairingError::DavPath))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    pub fn parse(input: &str) -> Result<Self, PairingError> {
        let mut parts = input.split('.');
        let mut component = || {
            parts
                .next()
                .filter(|part| {
                    !part.is_empty()
                        && (part.len() == 1 || !part.starts_with('0'))
                        && part.bytes().all(|byte| byte.is_ascii_digit())
                })
                .and_then(|part| part.parse::<u32>().ok())
                .ok_or(PairingError::Version)
        };
        let version = Self(component()?, component()?, component()?);
        if parts.next().is_some() {
            return Err(PairingError::Version);
        }
        Ok(version)
    }
}

impl FromStr for Version {
    type Err = PairingError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compatibility {
    Compatible,
    UpdateClient,
    UpdateCompanion,
}

pub fn compatibility(client: &Version, info: &CompanionInfo) -> Compatibility {
    let (Ok(companion), Ok(min_companion), Ok(min_client)) = (
        Version::parse(&info.version),
        Version::parse(MIN_COMPANION_VERSION),
        Version::parse(&info.min_client_version),
    ) else {
        return Compatibility::UpdateCompanion;
    };
    if companion < min_companion {
        Compatibility::UpdateCompanion
    } else if *client < min_client {
        Compatibility::UpdateClient
    } else {
        Compatibility::Compatible
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
