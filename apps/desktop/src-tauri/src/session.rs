use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures_util::TryStreamExt;
use imagesize::ImageType;
use opennas_backup::{
    BackupError, CancellationToken, Engine, EngineConfig, RestoreRequest, RestoreSelection,
};
use opennas_core::{
    ContentHash, RandomJitter, RemotePath, ServerConfig, SystemClock, state::BackupState,
};
use opennas_protocol::{ListOutcome, RemoteEntry, Transport, WebDavTransport};
use opennas_storage::{Page, Store};
use serde::Serialize;
use uuid::Uuid;

use crate::profile::{KEYRING_ERROR, Profile, TrustPolicy, server_config};

const LIST_LIMIT: usize = 10_000;
const BACKUP_PAGE_SIZE: u32 = 100;
type AppResult<T> = Result<T, String>;
type DesktopEngine = Engine<WebDavTransport, SystemClock, RandomJitter>;

const LOCAL_STORE_ERROR: &str = "The local backup database is unavailable.";

fn engine_error(error: BackupError) -> String {
    match error {
        BackupError::EngineBusy => "Another OpenNAS instance is using this backup database.".into(),
        BackupError::DestinationMismatch => {
            "This backup database belongs to a different destination.".into()
        }
        BackupError::Transport(error) => error.message.to_string(),
        _ => format!("The backup operation ended with {:?}.", error.kind()),
    }
}

fn open_stores(app_dir: &Path, id: ContentHash) -> Result<(Store, Store), &'static str> {
    std::fs::create_dir_all(app_dir).map_err(|_| LOCAL_STORE_ERROR)?;
    let file = app_dir.join(format!("{id}.sqlite3"));
    let store = Store::open(&file).map_err(|_| LOCAL_STORE_ERROR)?;
    let records = Store::open(file).map_err(|_| LOCAL_STORE_ERROR)?;
    Ok((store, records))
}

async fn connect_transport(
    mut config: ServerConfig,
    profile: Profile,
) -> AppResult<(WebDavTransport, bool)> {
    config.trust = profile.trust.into();
    let transport = WebDavTransport::new(config.clone(), profile.credentials.clone())
        .map_err(|error| error.message.to_string())?;
    // Check credentials and TLS before opening a session that can recover or write.
    let Err(error) = transport.list_base(1).await else {
        return Ok((transport, profile.trust != TrustPolicy::SystemRoots));
    };
    let Some(change) = error.certificate_change else {
        return Err(error.message.to_string());
    };
    profile.trust.require_manual_pin_change()?;
    let confirm = rfd::AsyncMessageDialog::new()
        .set_level(rfd::MessageLevel::Warning)
        .set_title("NAS certificate changed")
        .set_description(format!(
            "Collection: {}\nSHA-256: {}\nSubject: {}\nValid from: {}\nValid until: {}\n\nVerify the fingerprint independently. Trust this certificate?",
            config.base_url, change.fingerprint, change.subject, change.not_before, change.not_after,
        ))
        .set_buttons(rfd::MessageButtons::YesNo)
        .show()
        .await;
    if confirm != rfd::MessageDialogResult::Yes {
        return Err(error.message.to_string());
    }
    let fingerprint = change.fingerprint;
    config.trust = TrustPolicy::Pinned(fingerprint).into();
    let replacement = WebDavTransport::new(config, profile.credentials.clone())
        .map_err(|error| error.message.to_string())?;
    // Prove the connection can use the exact confirmed certificate before
    // persisting it. A second change fails this request against that pin.
    replacement
        .list_base(1)
        .await
        .map_err(|error| error.message.to_string())?;
    tokio::task::spawn_blocking(move || profile.update_pin(fingerprint))
        .await
        .map_err(|_| KEYRING_ERROR)??;
    Ok((replacement, true))
}

pub struct Session {
    transport: WebDavTransport,
    engine: DesktopEngine,
    records: Arc<Mutex<Store>>,
    active_run: Mutex<Option<CancellationToken>>,
    pub connection: Connection,
    pub companion_account: Option<ContentHash>,
}

#[derive(Clone, Serialize)]
pub struct Connection {
    host: String,
    pinned: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    href: String,
    path: String,
    name: String,
    directory: bool,
    bytes: Option<u64>,
    modified_at: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    entries: Vec<Entry>,
    skipped_invalid: usize,
    duplicates: usize,
    truncated: bool,
}

impl From<ListOutcome> for Listing {
    fn from(outcome: ListOutcome) -> Self {
        let mut entries: Vec<_> = outcome
            .entries
            .into_iter()
            .filter_map(|entry| {
                let path = entry.path.to_string();
                // Engine-owned temporary, quarantine, and manifest objects are internal.
                if is_internal(&entry.path) {
                    return None;
                }
                Some(Entry {
                    href: entry.raw_href().to_owned(),
                    name: path.rsplit('/').next()?.to_owned(),
                    path,
                    directory: entry.is_dir,
                    bytes: entry.len,
                    modified_at: entry.modified.map(time_stamp),
                })
            })
            .collect();
        entries.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.cmp(&b.name))
        });
        Self {
            entries,
            skipped_invalid: outcome.skipped_invalid,
            duplicates: outcome.duplicates,
            truncated: outcome.truncated,
        }
    }
}

fn is_internal(path: &RemotePath) -> bool {
    path.segments()
        .first()
        .is_some_and(|segment| segment.as_str().eq_ignore_ascii_case(".opennas"))
}

fn time_stamp(value: time::OffsetDateTime) -> i64 {
    value.unix_timestamp()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    counts: Vec<(&'static str, u64)>,
    verified: u64,
    paused_reason: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedFile {
    id: Uuid,
    path: String,
    bytes: u64,
    verified_at: Option<i64>,
}

impl Session {
    pub async fn open(
        app_dir: PathBuf,
        endpoint: String,
        paired_account: Option<ContentHash>,
    ) -> AppResult<Self> {
        let config = server_config(&endpoint)?;
        let host = config
            .base_url
            .host_str()
            .ok_or("The WebDAV collection URL has no host.")?
            .to_owned();
        let device_label = config.device_label.clone();
        let base = config.base_url.clone();
        let profile = tokio::task::spawn_blocking(move || Profile::load(&base))
            .await
            .map_err(|_| KEYRING_ERROR)??;
        let companion_account =
            matches!(profile.trust, TrustPolicy::CompanionPinned(_)).then_some(profile.id);
        if paired_account.is_some() && paired_account != companion_account {
            return Err("The selected NAS account changed after pairing.".into());
        }
        let database_id = profile.id;
        let (transport, pinned) = connect_transport(config, profile).await?;
        let (store, records) =
            tokio::task::spawn_blocking(move || open_stores(&app_dir, database_id))
                .await
                .map_err(|_| LOCAL_STORE_ERROR)??;
        let engine_config = EngineConfig {
            device_id: store.device_id(),
            device_label,
            concurrency: 2,
        };
        let engine = Engine::new(
            store,
            transport.clone(),
            SystemClock,
            RandomJitter,
            engine_config,
        );
        engine.start().await.map_err(engine_error)?;
        Ok(Self {
            transport,
            engine,
            records: Arc::new(Mutex::new(records)),
            active_run: Mutex::default(),
            connection: Connection { host, pinned },
            companion_account,
        })
    }

    pub async fn list(&self, href: Option<String>) -> AppResult<Listing> {
        let outcome = if let Some(href) = href {
            let entry = RemoteEntry::from_href(self.transport.base_url(), href)
                .map_err(|_| "That collection path is invalid.")?;
            if is_internal(&entry.path) {
                return Err("That collection is reserved for OpenNAS.".into());
            }
            self.transport.list_entry(&entry, LIST_LIMIT).await
        } else {
            self.transport.list_base(LIST_LIMIT).await
        };
        outcome
            .map(Listing::from)
            .map_err(|error| error.message.to_string())
    }

    pub async fn preview(&self, href: String) -> AppResult<Vec<u8>> {
        const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
        let entry = RemoteEntry::from_href(self.transport.base_url(), href)
            .map_err(|_| "That preview path is invalid.")?;
        let format = match entry.path.file_name().as_str().rsplit_once('.') {
            Some((_, ext)) if ext.eq_ignore_ascii_case("png") => Some(ImageType::Png),
            Some((_, ext))
                if ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg") =>
            {
                Some(ImageType::Jpeg)
            }
            _ => None,
        }
        .filter(|_| !is_internal(&entry.path))
        .ok_or("Preview is available for small JPEG and PNG files.")?;
        let (metadata, mut body) = self
            .transport
            .get_entry_stream(&entry)
            .await
            .map_err(|error| error.message.to_string())?;
        if metadata
            .len
            .is_some_and(|len| len > MAX_PREVIEW_BYTES as u64)
        {
            return Err("The preview exceeds the 4 MiB limit.".into());
        }
        let mut preview = Vec::new();
        while let Some(chunk) = body
            .try_next()
            .await
            .map_err(|error| error.message.to_string())?
        {
            if chunk.len() > MAX_PREVIEW_BYTES - preview.len() {
                return Err("The preview exceeds the 4 MiB limit.".into());
            }
            preview.extend_from_slice(&chunk);
        }
        crate::preview::preview_image(preview, format)
    }

    pub async fn status(&self) -> AppResult<Status> {
        let snapshot = self.engine.status().await.map_err(engine_error)?;
        let mut counts: Vec<_> = snapshot
            .counts_by_state
            .iter()
            .map(|(state, count)| (state.as_str(), *count))
            .collect();
        counts.sort_unstable_by_key(|(name, _)| *name);
        Ok(Status {
            counts,
            verified: snapshot.backed_up(),
            paused_reason: snapshot.paused_reason.map(|reason| format!("{reason:?}")),
        })
    }

    pub async fn verified(&self, offset: u32) -> AppResult<Vec<VerifiedFile>> {
        let records = Arc::clone(&self.records);
        tokio::task::spawn_blocking(move || {
            let store = records.lock().map_err(|_| LOCAL_STORE_ERROR)?;
            let records = store
                .list_by_state(
                    BackupState::Verified,
                    Page {
                        limit: BACKUP_PAGE_SIZE,
                        offset,
                    },
                )
                .map_err(|_| LOCAL_STORE_ERROR)?;
            Ok(records
                .into_iter()
                .filter_map(|record| {
                    Some(VerifiedFile {
                        id: record.id,
                        path: record.remote_path?.to_string(),
                        bytes: record.source_size,
                        verified_at: record.verified_at.map(time_stamp),
                    })
                })
                .collect())
        })
        .await
        .map_err(|_| LOCAL_STORE_ERROR)?
    }

    pub async fn enqueue(&self, path: &Path) -> AppResult<()> {
        let parent = path.parent().ok_or("Choose a regular local file.")?;
        let name = path.file_name().ok_or("Choose a regular local file.")?;
        self.engine
            .enqueue_file(parent, Path::new(name))
            .await
            .map_err(engine_error)?;
        Ok(())
    }

    pub async fn run(&self, resume: bool) -> AppResult<bool> {
        let token = CancellationToken::new();
        {
            let mut active = self
                .active_run
                .lock()
                .map_err(|_| "The backup run state is unavailable.")?;
            if active.is_some() {
                return Err("A backup run is already active.".into());
            }
            *active = Some(token.clone());
        }
        let result = async {
            if resume {
                self.engine.resume().await?;
            }
            self.engine.run_until_idle(token.clone()).await
        }
        .await;
        *self
            .active_run
            .lock()
            .map_err(|_| "The backup run state is unavailable.")? = None;
        result.map(|_| token.is_cancelled()).map_err(engine_error)
    }

    pub fn pause(&self) -> AppResult<()> {
        let active = self
            .active_run
            .lock()
            .map_err(|_| "The backup run state is unavailable.")?;
        if let Some(token) = active.as_ref() {
            token.cancel();
        }
        Ok(())
    }

    pub async fn restore(&self, id: Uuid, destination: PathBuf) -> AppResult<String> {
        let summary = self
            .engine
            .restore(
                RestoreRequest {
                    selection: RestoreSelection::Items(vec![id]),
                    dest_root: destination,
                },
                CancellationToken::new(),
            )
            .await
            .map_err(engine_error)?;
        let mut message = if summary.restored == 1 {
            "Restored a verified copy."
        } else {
            "The destination already contains a matching copy."
        }
        .to_owned();
        for rename in summary.renamed {
            message.push_str(&format!(" {} → {}", rename.original, rename.restored));
        }
        Ok(message)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use opennas_storage::{ClaimExecutor, NewItem, TransitionPatch};
    use time::OffsetDateTime;

    use super::*;
    use crate::profile::account_id;

    #[test]
    fn usernames_at_the_same_collection_never_share_verified_records() {
        let dir = tempfile::tempdir().unwrap();
        let config = server_config("https://127.0.0.1:8443/dav").unwrap();
        let first_id = account_id(&config.base_url, "account-one");
        let (mut first, first_reader) = open_stores(dir.path(), first_id).unwrap();
        first.acquire_engine_lease(Uuid::new_v4()).unwrap();
        let now = OffsetDateTime::UNIX_EPOCH;
        let item = NewItem {
            id: Uuid::new_v4(),
            source_kind: "file".into(),
            source_id: "sample.txt".into(),
            source_locator: None,
            source_size: 0,
            source_mtime: now,
            created_at: now,
        };
        let hash = ContentHash::from_bytes([1; 32]);
        let mut plan = TransitionPatch::new(now);
        plan.local_sha256 = Some(hash);
        plan.remote_path = Some(RemotePath::parse("OpenNAS/sample.txt").unwrap());
        first.insert_planned(&item, &plan, None).unwrap();
        let claim = first.claim_next(ClaimExecutor::Engine, now, 1).unwrap();
        let verifying = first.accept_duplicate(&claim[0], now, None).unwrap();
        let mut verified = TransitionPatch::new(now);
        verified.verified_sha256 = Some(hash);
        first
            .transition_guarded(&verifying, BackupState::Verified, verified)
            .unwrap();
        assert_eq!(
            first_reader.counts_by_state().unwrap()[&BackupState::Verified],
            1
        );

        let second_id = account_id(&config.base_url, "account-two");
        let (_, second_reader) = open_stores(dir.path(), second_id).unwrap();
        assert_eq!(
            second_reader.counts_by_state().unwrap()[&BackupState::Verified],
            0
        );
    }
}
