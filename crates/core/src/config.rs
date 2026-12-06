use std::fmt;

use percent_encoding::percent_decode_str;
use url::{Position, Url};

use crate::{ContentHash, PathError, PathSegment, StreamingHasher, path::validate_base_path};

#[derive(Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub base_url: Url,
    pub trust: TrustConfig,
    pub device_label: String,
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("origin", &self.base_url.origin())
            .field("trust", &self.trust)
            .field("device_label", &self.device_label)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustConfig {
    SystemRoots,
    PinnedLeafSha256(ContentHash),
    CustomCaPem(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("server URL must use HTTPS")]
    InsecureScheme,
    #[error("server URL must have a host")]
    MissingHost,
    #[error("server URL must not contain credentials")]
    UserInfo,
    #[error("server URL must not contain a query or fragment")]
    QueryOrFragment,
    #[error("server URL does not have a valid collection path")]
    InvalidBasePath(#[source] PathError),
}

impl ServerConfig {
    /// Validates the URL and normalizes its collection path to end in a slash.
    pub fn validate(&mut self) -> Result<(), ConfigError> {
        let base = &mut self.base_url;
        if base.scheme() != "https" {
            return Err(ConfigError::InsecureScheme);
        }
        if !base.has_host() {
            return Err(ConfigError::MissingHost);
        }
        if !base.username().is_empty() || base.password().is_some() {
            return Err(ConfigError::UserInfo);
        }
        if base.query().is_some() || base.fragment().is_some() {
            return Err(ConfigError::QueryOrFragment);
        }
        validate_base_path(base.path()).map_err(ConfigError::InvalidBasePath)?;
        if !base.path().ends_with('/') {
            let path = format!("{}/", base.path());
            base.set_path(&path);
        }
        Ok(())
    }

    /// Identify the collection and device folder independently of authentication or TLS trust.
    pub fn destination_fingerprint(
        &mut self,
        device_folder: &PathSegment,
    ) -> Result<ContentHash, ConfigError> {
        self.validate()?;
        let base = &self.base_url;
        let path = percent_decode_str(base.path())
            .decode_utf8()
            .map_err(|_| ConfigError::InvalidBasePath(PathError::InvalidCharacter))?;
        // URL validation rules out embedded NULs. Preserve exact decoded Unicode
        // in the collection name as href validation does.
        let mut hasher = StreamingHasher::new();
        hasher.update(base[..Position::BeforePath].as_bytes());
        hasher.update(b"\0");
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(device_folder.as_str().as_bytes());
        Ok(hasher.finalize().0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn config(url: &str) -> ServerConfig {
        ServerConfig {
            base_url: Url::parse(url).unwrap(),
            trust: TrustConfig::SystemRoots,
            device_label: "desktop".into(),
        }
    }

    #[test]
    fn validates_and_normalizes_https_collection_urls() {
        for (input, expected) in [
            ("https://nas.test", "https://nas.test/"),
            (
                "https://[::1]:8443/dav%20root",
                "https://[::1]:8443/dav%20root/",
            ),
            ("https://nas.test/dav%252F/", "https://nas.test/dav%252F/"),
        ] {
            let mut config = config(input);
            assert_eq!(config.validate(), Ok(()));
            assert_eq!(config.base_url.as_str(), expected);
            assert_eq!(config.validate(), Ok(()));
            assert_eq!(config.base_url.as_str(), expected);
        }
    }

    #[test]
    fn r3_1_destination_uses_normalized_url_and_exact_device_folder() {
        let folder = PathSegment::parse("Backup-00000000").unwrap();
        let fingerprint = |url| config(url).destination_fingerprint(&folder).unwrap();
        let original = fingerprint("https://nas.test/dav/café/");
        assert_eq!(
            original,
            fingerprint("https://NAS.test:443/dav/%63af%c3%a9")
        );
        for different in [
            "https://nas.test/dav/cafe%cc%81/",
            "https://nas.test/dav/other/",
            "https://nas.test:8443/dav/café/",
            "https://other.test/dav/café/",
        ] {
            assert_ne!(original, fingerprint(different));
        }
        let other_folder = PathSegment::parse("Other-00000000").unwrap();
        assert_ne!(
            original,
            config("https://nas.test/dav/café/")
                .destination_fingerprint(&other_folder)
                .unwrap()
        );
    }

    #[test]
    fn rejects_disallowed_server_url_components() {
        for (url, error) in [
            ("http://nas.test/", ConfigError::InsecureScheme),
            ("file:///dav", ConfigError::InsecureScheme),
            ("https://user@nas.test/", ConfigError::UserInfo),
            ("https://:synthetic-secret@nas.test/", ConfigError::UserInfo),
            ("https://nas.test/?", ConfigError::QueryOrFragment),
            ("https://nas.test/#", ConfigError::QueryOrFragment),
            (
                "https://nas.test/dav?token=synthetic-secret",
                ConfigError::QueryOrFragment,
            ),
            (
                "https://nas.test/dav//other",
                ConfigError::InvalidBasePath(PathError::EmptyOrDotSegment),
            ),
            (
                "https://nas.test/dav%2fother",
                ConfigError::InvalidBasePath(PathError::InvalidCharacter),
            ),
        ] {
            let mut config = config(url);
            let original = config.clone();
            assert_eq!(config.validate(), Err(error));
            assert_eq!(config, original);
            assert!(!format!("{config:?} {error:?} {error}").contains("synthetic-secret"));
        }
        assert!(Url::parse("https://").is_err());
    }
}
