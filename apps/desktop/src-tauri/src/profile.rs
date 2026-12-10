use opennas_core::{ContentHash, Credentials, Secret, ServerConfig, StreamingHasher, TrustConfig};
use url::Url;

pub const KEYRING_ERROR: &str = "NAS credentials are unavailable in the system credential store.";
pub const BAD_PIN: &str = "The certificate fingerprint must contain 64 hexadecimal characters.";
const BAD_ENDPOINT: &str =
    "Enter an HTTPS WebDAV collection URL without credentials, query, or fragment.";

type ProfileResult<T> = Result<T, &'static str>;

pub fn server_config(endpoint: &str) -> ProfileResult<ServerConfig> {
    let mut config = ServerConfig {
        base_url: Url::parse(endpoint).map_err(|_| BAD_ENDPOINT)?,
        trust: TrustConfig::SystemRoots,
        device_label: "OpenNAS".into(),
    };
    config.validate().map_err(|_| BAD_ENDPOINT)?;
    Ok(config)
}

fn hash(parts: &[&str]) -> ContentHash {
    let mut hasher = StreamingHasher::new();
    for part in parts {
        hasher.update(part.as_bytes());
    }
    hasher.finalize().0
}

pub(crate) fn account_id(base: &Url, username: &str) -> ContentHash {
    hash(&[base.as_str(), "\n", username])
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustPolicy {
    SystemRoots,
    Pinned(ContentHash),
}

impl From<TrustPolicy> for TrustConfig {
    fn from(policy: TrustPolicy) -> Self {
        match policy {
            TrustPolicy::SystemRoots => Self::SystemRoots,
            TrustPolicy::Pinned(pin) => Self::PinnedLeafSha256(pin),
        }
    }
}

pub struct Profile {
    pub id: ContentHash,
    pub credentials: Credentials,
    pub trust: TrustPolicy,
}

impl Profile {
    fn entry(id: ContentHash) -> ProfileResult<keyring::Entry> {
        keyring::Entry::new("OpenNAS", &id.to_string()).map_err(|_| KEYRING_ERROR)
    }

    fn selection(base: &Url) -> ProfileResult<keyring::Entry> {
        let collection = hash(&[base.as_str()]);
        keyring::Entry::new("OpenNAS selected profile", &collection.to_string())
            .map_err(|_| KEYRING_ERROR)
    }

    pub fn load(base: &Url) -> ProfileResult<Self> {
        let selected = Self::selection(base)?
            .get_password()
            .map_err(|_| KEYRING_ERROR)?;
        let id = selected.parse().map_err(|_| KEYRING_ERROR)?;
        let profile = Self::load_id(id)?;
        if account_id(base, &profile.credentials.username) != id {
            return Err(KEYRING_ERROR);
        }
        Ok(profile)
    }

    fn load_id(id: ContentHash) -> ProfileResult<Self> {
        let stored = Secret::new(Self::entry(id)?.get_password().map_err(|_| KEYRING_ERROR)?);
        Self::decode(id, stored.expose())
    }

    fn decode(id: ContentHash, stored: &str) -> ProfileResult<Self> {
        let mut fields = stored.splitn(3, '\n');
        let (Some(policy), Some(username), Some(password)) =
            (fields.next(), fields.next(), fields.next())
        else {
            return Err(KEYRING_ERROR);
        };
        if username.is_empty() || password.is_empty() {
            return Err(KEYRING_ERROR);
        }
        let trust = if policy == "system" {
            TrustPolicy::SystemRoots
        } else {
            TrustPolicy::Pinned(policy.parse().map_err(|_| KEYRING_ERROR)?)
        };
        Ok(Self {
            id,
            credentials: Credentials {
                username: username.to_owned(),
                password: Secret::new(password.to_owned()),
            },
            trust,
        })
    }

    fn encode(&self) -> Secret<String> {
        let policy = match self.trust {
            TrustPolicy::SystemRoots => "system".to_owned(),
            TrustPolicy::Pinned(pin) => pin.to_string(),
        };
        Secret::new(format!(
            "{policy}\n{}\n{}",
            self.credentials.username,
            self.credentials.password.expose()
        ))
    }

    fn save(&self) -> ProfileResult<()> {
        Self::entry(self.id)?
            .set_password(self.encode().expose())
            .map_err(|_| KEYRING_ERROR)
    }

    fn for_account(base: &Url, credentials: Credentials, trust: TrustPolicy) -> Self {
        Self {
            id: account_id(base, &credentials.username),
            credentials,
            trust,
        }
    }

    pub fn update_pin(&self, fingerprint: ContentHash) -> ProfileResult<()> {
        // Re-read the profile after the dialog and connection check so a password
        // rotation while the dialog was open is preserved.
        let mut latest = Self::load_id(self.id)?;
        if latest.trust != self.trust || latest.credentials.username != self.credentials.username {
            return Err("The native profile changed. Connect again to load it.");
        }
        latest.trust = TrustPolicy::Pinned(fingerprint);
        latest.save()
    }
}

pub fn save_and_select(
    base: &Url,
    credentials: Credentials,
    trust: TrustPolicy,
) -> ProfileResult<ContentHash> {
    let profile = Profile::for_account(base, credentials, trust);
    profile.save()?;
    // Select the opaque account ID only after its credentials have been saved.
    Profile::selection(base)?
        .set_password(&profile.id.to_string())
        .map_err(|_| KEYRING_ERROR)?;
    Ok(profile.id)
}

pub fn save_credentials(endpoint: &str, pin: Option<&str>) -> ProfileResult<()> {
    let config = server_config(endpoint)?;
    let trust = match pin {
        Some(pin) => TrustPolicy::Pinned(pin.parse().map_err(|_| BAD_PIN)?),
        None => TrustPolicy::SystemRoots,
    };
    let username = Secret::new(
        rpassword::prompt_password("NAS username: ")
            .map_err(|_| "Enter the username in a terminal.")?,
    );
    let password = Secret::new(
        rpassword::prompt_password("NAS password: ")
            .map_err(|_| "Enter the password in a terminal.")?,
    );
    if username.expose().is_empty() || password.expose().is_empty() {
        return Err("Enter both a username and a password.");
    }
    save_and_select(
        &config.base_url,
        Credentials {
            username: username.expose().to_owned(),
            password,
        },
        trust,
    )
    .map(|_| ())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn paired_profiles_use_the_existing_normalized_account_id() {
        let base = server_config("https://NAS.test:443/dav").unwrap().base_url;
        let username = "device-00000000-0000-0000-0000-000000000001";
        let credentials = Credentials {
            username: username.into(),
            password: Secret::new("synthetic-password".into()),
        };
        let paired = Profile::for_account(
            &base,
            credentials.clone(),
            TrustPolicy::Pinned(ContentHash::from_bytes([5; 32])),
        );
        let manual = Profile::for_account(&base, credentials, TrustPolicy::SystemRoots);
        assert_eq!(paired.id, manual.id);
        assert_eq!(paired.id, hash(&["https://nas.test/dav/\n", username]));
    }

    #[test]
    fn native_profile_preserves_the_account_id_across_password_and_trust_changes() {
        let config = server_config("https://NAS.test:443/dav").unwrap();
        assert_eq!(config.base_url.as_str(), "https://nas.test/dav/");
        let id = account_id(&config.base_url, "account-one");
        assert_eq!(id, hash(&["https://nas.test/dav/\naccount-one"]));
        let pin = ContentHash::from_bytes([5; 32]);
        let initial = Profile::decode(id, "system\naccount-one\ninitial-password").unwrap();
        let rotated = Profile::decode(
            id,
            &format!("{pin}\naccount-one\nrotated-password\nwith-line-break"),
        )
        .unwrap();
        assert_eq!(initial.id, rotated.id);
        assert!(initial.trust == TrustPolicy::SystemRoots);
        assert!(rotated.trust == TrustPolicy::Pinned(pin));
        let round_trip = Profile::decode(id, rotated.encode().expose()).unwrap();
        assert_eq!(round_trip.id, id);
        assert_eq!(
            round_trip.credentials.password.expose(),
            "rotated-password\nwith-line-break"
        );
        assert!(round_trip.trust == rotated.trust);
    }
}
