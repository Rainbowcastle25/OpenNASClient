use std::{
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use opennas_core::{Secret, pairing::Platform};
use rand::CryptoRng;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use time::OffsetDateTime;
use uuid::{Builder, Uuid};
use zeroize::Zeroizing;

use crate::{
    config::valid_name,
    security::{KnownBrowsers, PasswordHash, SETUP_TTL, random_bytes},
};

pub(crate) const MAX_DEVICES: usize = 64;
const STATE_VERSION: u32 = 1;
const STATE_FILE: &str = "companion.json";
/// Separate from the state file, so an older companion can still read that one.
const BROWSERS_FILE: &str = "browsers.json";
const HTPASSWD: &str = "devices.htpasswd";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Device {
    pub(crate) id: Uuid,
    pub(crate) name: String,
    pub(crate) platform: Platform,
    #[serde(with = "time::serde::timestamp")]
    pub(crate) created_at: OffsetDateTime,
}

impl Device {
    pub(crate) fn username(&self) -> String {
        format!("device-{}", self.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredDevice {
    #[serde(flatten)]
    pub(crate) device: Device,
    pub(crate) password_hash: PasswordHash,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PersistentState {
    version: u32,
    pub(crate) cid: Uuid,
    pub(crate) admin_hash: Option<PasswordHash>,
    #[serde(with = "time::serde::timestamp::nanoseconds")]
    pub(crate) setup_deadline: OffsetDateTime,
    pub(crate) devices: Vec<StoredDevice>,
}

impl PersistentState {
    fn new(now: OffsetDateTime, rng: &mut impl CryptoRng) -> Self {
        Self {
            version: STATE_VERSION,
            cid: random_uuid(rng),
            admin_hash: None,
            setup_deadline: now + SETUP_TTL,
            devices: Vec::new(),
        }
    }

    pub(crate) fn setup_open(&self, now: OffsetDateTime) -> bool {
        self.admin_hash.is_none() && now < self.setup_deadline
    }

    fn valid(&self) -> bool {
        self.version == STATE_VERSION
            && self.devices.len() <= MAX_DEVICES
            && self
                .admin_hash
                .as_ref()
                .is_none_or(|hash| hash.expose().starts_with("$argon2id$"))
            && self.devices.iter().enumerate().all(|(i, record)| {
                let device = &record.device;
                let hash = record.password_hash.expose();
                valid_name(&device.name)
                    && hash.starts_with("$6$")
                    && hash.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'/' | b'$' | b'=')
                    })
                    && self.devices[..i]
                        .iter()
                        .all(|other| other.device.id != device.id)
            })
    }

    pub(crate) fn add_device(&mut self, record: StoredDevice) -> bool {
        if self.devices.len() >= MAX_DEVICES {
            return false;
        }
        self.devices.push(record);
        true
    }

    pub(crate) fn revoke(&mut self, id: Uuid) -> bool {
        let len = self.devices.len();
        self.devices.retain(|record| record.device.id != id);
        self.devices.len() != len
    }
}

pub(crate) fn random_uuid(rng: &mut impl CryptoRng) -> Uuid {
    Builder::from_random_bytes(random_bytes(rng)).into_uuid()
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error("could not read or write companion state")]
    Io(#[from] io::Error),
    #[error("invalid or unsupported companion state")]
    InvalidState,
    #[error("could not confirm companion state on disk")]
    Uncertain,
}

#[derive(Debug)]
pub(crate) struct Store(PathBuf);

impl Store {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self(directory)
    }

    pub(crate) fn load(
        &self,
        now: OffsetDateTime,
        rng: &mut impl CryptoRng,
    ) -> Result<PersistentState, StoreError> {
        let path = self.0.join(STATE_FILE);
        let state = match File::open(&path) {
            Ok(file) => {
                const MAX_STATE_BYTES: u64 = 128 * 1024;
                let mut bytes = Zeroizing::new(Vec::new());
                file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
                if bytes.len() as u64 > MAX_STATE_BYTES {
                    return Err(StoreError::InvalidState);
                }
                serde_json::from_slice(&bytes).map_err(|_| StoreError::InvalidState)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let state = PersistentState::new(now, rng);
                let staged = self.stage_state(&state)?;
                publish(staged, &path)?;
                sync_directory(&self.0)?;
                state
            }
            Err(error) => return Err(error.into()),
        };
        if !state.valid() {
            return Err(StoreError::InvalidState);
        }
        let htpasswd = self.stage_htpasswd(&state)?;
        publish(htpasswd, &self.0.join(HTPASSWD))?;
        sync_directory(&self.0)?;
        Ok(state)
    }

    pub(crate) fn commit(
        &self,
        current: &PersistentState,
        next: &PersistentState,
    ) -> Result<(), StoreError> {
        if !next.valid() {
            return Err(StoreError::InvalidState);
        }
        let state = self.stage_state(next)?;
        let htpasswd = self.stage_htpasswd(next)?;
        let rollback = self.stage_state(current)?;
        let state_path = self.0.join(STATE_FILE);

        // State is authoritative. Startup republishes htpasswd before Apache accepts requests.
        publish(state, &state_path)?;
        if let Err(error) = publish(htpasswd, &self.0.join(HTPASSWD)) {
            publish(rollback, &state_path)
                .and_then(|()| sync_directory(&self.0))
                .map_err(|_| StoreError::Uncertain)?;
            return Err(error.into());
        }
        sync_directory(&self.0).map_err(|_| StoreError::Uncertain)
    }

    /// Losing this file only means that browsers count as unknown until they sign in again.
    pub(crate) fn load_browsers(&self) -> KnownBrowsers {
        const MAX_BYTES: u64 = 16 * 1024;
        let mut bytes = Vec::new();
        File::open(self.0.join(BROWSERS_FILE))
            .and_then(|file| file.take(MAX_BYTES).read_to_end(&mut bytes))
            .ok()
            .and_then(|_| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save_browsers(&self, browsers: &KnownBrowsers) -> Result<(), StoreError> {
        let json = serde_json::to_vec(browsers).map_err(|_| StoreError::InvalidState)?;
        publish(stage(&self.0, &json)?, &self.0.join(BROWSERS_FILE))?;
        Ok(sync_directory(&self.0)?)
    }

    fn stage_state(&self, state: &PersistentState) -> Result<NamedTempFile, StoreError> {
        let json = Secret::new(serde_json::to_vec(state).map_err(|_| StoreError::InvalidState)?);
        Ok(stage(&self.0, json.expose())?)
    }

    fn stage_htpasswd(&self, state: &PersistentState) -> io::Result<NamedTempFile> {
        let mut file = NamedTempFile::new_in(&self.0)?;
        for record in &state.devices {
            writeln!(
                file,
                "{}:{}",
                record.device.username(),
                record.password_hash.expose()
            )?;
        }
        file.as_file().sync_all()?;
        Ok(file)
    }
}

pub(crate) fn stage(dir: &Path, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

pub(crate) fn publish(file: NamedTempFile, path: &Path) -> io::Result<()> {
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(unix)]
pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn sync_directory(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};
    use sha_crypt::{PasswordHashRef, PasswordVerifier, ShaCrypt};
    use std::fs;
    use time::Duration;

    #[test]
    fn setup_deadline_and_identity_survive_reload() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into());
        let mut rng = StdRng::seed_from_u64(1);
        let now = OffsetDateTime::UNIX_EPOCH;
        let first = store.load(now, &mut rng).unwrap();
        let boundary = now + SETUP_TTL;
        assert!(first.setup_open(boundary - Duration::milliseconds(1)));
        assert!(!first.setup_open(boundary));
        let restarted = store.load(boundary, &mut rng).unwrap();
        assert_eq!(restarted.cid, first.cid);
        assert_eq!(restarted.setup_deadline, boundary);
        assert!(!restarted.setup_open(boundary));
    }

    #[test]
    fn a_damaged_browser_list_is_empty_and_never_stops_the_companion() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into());
        let mut rng = StdRng::seed_from_u64(1);
        let now = OffsetDateTime::UNIX_EPOCH;
        let mut browsers = store.load_browsers();
        let cookie = browsers.remember(None, now, &mut rng);
        store.save_browsers(&browsers).unwrap();
        assert!(
            store
                .load_browsers()
                .recognize(Some(&cookie), now)
                .is_some()
        );
        fs::write(dir.path().join(BROWSERS_FILE), b"{").unwrap();
        assert!(
            store
                .load_browsers()
                .recognize(Some(&cookie), now)
                .is_none()
        );
        store.load(now, &mut rng).unwrap();
    }

    #[test]
    fn publishes_and_rebuilds_apache_hash_then_removes_it_on_revoke() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into());
        let mut rng = StdRng::seed_from_u64(1);
        let now = OffsetDateTime::UNIX_EPOCH;
        let first = store.load(now, &mut rng).unwrap();
        let mut next = first.clone();
        let password = "synthetic-device-secret";
        let device = Device {
            id: random_uuid(&mut rng),
            name: "Test device".to_owned(),
            platform: Platform::Linux,
            created_at: now,
        };
        let id = device.id;
        let username = device.username();
        assert!(next.add_device(StoredDevice {
            device,
            password_hash: PasswordHash::device(password, &mut rng).unwrap(),
        }));
        store.commit(&first, &next).unwrap();
        let reloaded = store.load(now, &mut rng).unwrap();
        let path = dir.path().join(HTPASSWD);
        let htpasswd = fs::read_to_string(&path).unwrap();
        let (user, hash) = htpasswd.trim_end().split_once(':').unwrap();
        assert_eq!(user, username);
        assert!(hash.starts_with("$6$rounds=5000$"));
        assert_eq!(hash.split('$').nth(3).unwrap().len(), 16);
        let parsed = PasswordHashRef::new(hash).unwrap();
        assert!(
            ShaCrypt::default()
                .verify_password(password.as_bytes(), parsed)
                .is_ok()
        );
        assert!(!format!("{reloaded:?}").contains(hash));
        assert!(
            !fs::read_to_string(dir.path().join(STATE_FILE))
                .unwrap()
                .contains(password)
        );

        fs::write(&path, "").unwrap();
        let current = store.load(now, &mut rng).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), htpasswd);
        let mut revoked = current.clone();
        assert!(revoked.revoke(id));
        store.commit(&current, &revoked).unwrap();
        assert!(fs::read_to_string(path).unwrap().is_empty());
        assert!(store.load(now, &mut rng).unwrap().devices.is_empty());
    }

    #[test]
    fn state_rolls_back_if_apache_projection_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into());
        let mut rng = StdRng::seed_from_u64(1);
        let now = OffsetDateTime::UNIX_EPOCH;
        let first = store.load(now, &mut rng).unwrap();
        let mut next = first.clone();
        next.setup_deadline += Duration::minutes(1);
        let htpasswd = dir.path().join(HTPASSWD);
        fs::remove_file(&htpasswd).unwrap();
        fs::create_dir(&htpasswd).unwrap();
        assert!(matches!(
            store.commit(&first, &next),
            Err(StoreError::Io(_))
        ));
        fs::remove_dir(htpasswd).unwrap();
        let reloaded = store.load(now, &mut rng).unwrap();
        assert_eq!(reloaded.setup_deadline, first.setup_deadline);
    }
}
