use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use futures_util::TryStreamExt;
use imagesize::ImageType;
use opennas_backup::{
    AddedFile, BackupError, CancellationToken, Engine, EngineConfig, RestoreRequest,
    RestoreSelection, download_entry, is_internal,
};
use opennas_core::{
    ContentHash, ErrorKind, RandomJitter, ServerConfig, SystemClock, state::BackupState,
};
use opennas_protocol::{
    ListOutcome, MAX_LISTED_ENTRIES, RemoteEntry, Transport, WebDavTransport, pair,
};
use opennas_storage::{Companion, Page, Store, StoreError};
use serde::Serialize;
use tauri::AppHandle;
use url::Url;
use uuid::Uuid;

use crate::{
    profile::{Profile, TrustPolicy, server_config},
    relink,
    secrets::KEYRING_ERROR,
};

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

fn download_error(error: BackupError) -> String {
    match error.kind() {
        ErrorKind::Cancelled => "Download cancelled.".into(),
        ErrorKind::NotFound => "That file is no longer on the NAS.".into(),
        ErrorKind::StorageFull => "This device is out of space.".into(),
        ErrorKind::Integrity => "The download was incomplete. Try again.".into(),
        ErrorKind::InvalidInput => "That item can't be downloaded.".into(),
        _ => match error {
            BackupError::Transport(error) => error.message.to_string(),
            _ => "OpenNAS could not save to that folder. Choose another one.".into(),
        },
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
    app: &AppHandle,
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
    let message = format!(
        "Collection: {}\nSHA-256: {}\nSubject: {}\nValid from: {}\nValid until: {}\n\nVerify the fingerprint independently. Trust this certificate?",
        config.base_url, change.fingerprint, change.subject, change.not_before, change.not_after,
    );
    if !crate::dialogs::confirm(app, "NAS certificate changed", message).await {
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
    active_download: Mutex<Option<CancellationToken>>,
    pub app_dir: PathBuf,
    pub connection: Connection,
    pub companion_account: Option<ContentHash>,
}

#[derive(Clone, Serialize)]
pub struct Connection {
    host: String,
    pinned: bool,
    /// What the user should know about files an earlier link left waiting.
    notice: Option<String>,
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

fn time_stamp(value: time::OffsetDateTime) -> i64 {
    value.unix_timestamp()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    counts: Vec<(&'static str, u64)>,
    verified: u64,
    paused_reason: Option<String>,
    /// Files an error stopped. They need another run, or the user's attention.
    alerts: u64,
}

/// How a run the user started ended.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    /// The user paused it.
    stopped: bool,
    /// Files that still have no verified backup.
    not_backed_up: u64,
}

/// What happened to the files the user picked.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Added {
    queued: usize,
    waiting: usize,
    already_backed_up: usize,
    replaced_on_nas: usize,
    unchecked: usize,
}

impl Added {
    pub fn count(&mut self, file: AddedFile) {
        *match file {
            AddedFile::Queued => &mut self.queued,
            AddedFile::Waiting => &mut self.waiting,
            AddedFile::AlreadyBackedUp => &mut self.already_backed_up,
            AddedFile::ReplacedOnNas => &mut self.replaced_on_nas,
            AddedFile::Unchecked => &mut self.unchecked,
        } += 1;
    }

    pub fn total(&self) -> usize {
        self.queued + self.waiting + self.already_backed_up + self.replaced_on_nas + self.unchecked
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedFile {
    id: Uuid,
    path: String,
    bytes: u64,
    verified_at: Option<i64>,
}

/// This account and the others on the device.
struct Accounts<'a> {
    app_dir: &'a Path,
    current: ContentHash,
    records: &'a Arc<Mutex<Store>>,
}

impl Accounts<'_> {
    async fn records<R: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> Result<R, StoreError> + Send + 'static,
    ) -> Option<R> {
        let records = Arc::clone(self.records);
        tokio::task::spawn_blocking(move || work(&*records.lock().ok()?).ok())
            .await
            .ok()?
    }

    /// Queues the files that earlier links to this companion left waiting. A
    /// problem here never keeps the new link from opening, and the next connection
    /// tries again. Returns what to tell the user.
    async fn carry_over(
        &self,
        app: &AppHandle,
        engine: &DesktopEngine,
        collection: &Url,
        pin: ContentHash,
    ) -> Option<String> {
        const FAILED: &str = "OpenNAS could not check whether an earlier link left files waiting. It tries again the next time you connect.";
        let known = self.records(Store::companion).await.flatten();
        let id = match known.and_then(|companion| companion.id) {
            Some(id) => Some(id),
            // Older versions didn't record it. The certificate alone can still match.
            None => pair::fetch_companion_id(collection, pin).await.ok(),
        };
        let companion = Companion { id, pin };
        let (app_dir, current) = (self.app_dir.to_owned(), self.current);
        let found = self
            .records(move |records| {
                records.record_companion(companion)?;
                Ok(relink::find(
                    &app_dir,
                    current,
                    records,
                    companion,
                    Profile::companion_pin,
                ))
            })
            .await;
        let Some(Ok(mut links)) = found else {
            return Some(FAILED.into());
        };
        let copies = copies_dir(self.app_dir);
        for account in links.unconfirmed {
            let Ok(count) = engine
                .count_carry_over(vec![account.database.clone()], copies.as_deref())
                .await
            else {
                return Some(FAILED.into());
            };
            if count == 0 {
                continue;
            }
            let same = crate::dialogs::confirm(
                app,
                "Files from an earlier link",
                unconfirmed_message(count),
            )
            .await;
            let id = account.id;
            // Ask only once per link.
            self.records(move |records| records.record_earlier_link(id, same))
                .await;
            if same {
                links.same.push(account);
            }
        }
        let databases = links.same.into_iter().map(|link| link.database).collect();
        let Ok(carried) = engine.carry_over(databases, copies.as_deref()).await else {
            return Some(FAILED.into());
        };
        #[cfg(target_os = "android")]
        if let Some(copies) = copies {
            let covered = carried.covered;
            let _ = tokio::task::spawn_blocking(move || {
                crate::imports::remove_covered(&copies, &covered);
            })
            .await;
        }
        let mut damaged = false;
        for id in links.damaged {
            // Say it once. There is nothing more the app can do about it.
            let told = self
                .records(move |records| {
                    let told = records.earlier_link(id)?.is_some();
                    records.record_earlier_link(id, false)?;
                    Ok(told)
                })
                .await;
            damaged |= told == Some(false);
        }
        carry_notice(carried.queued, damaged)
    }
}

fn unconfirmed_message(count: usize) -> String {
    format!(
        "{} added under an earlier link. That NAS had the same ID as this one but a different certificate, so OpenNAS can't tell for sure that they are the same.\n\nDid you replace the certificate, and should the files upload here? If you are not sure, answer no. They then stay on this device and don't upload.",
        waiting_files(count),
    )
}

fn waiting_files(count: usize) -> String {
    if count == 1 {
        "1 waiting file was".into()
    } else {
        format!("{count} waiting files were")
    }
}

fn carry_notice(queued: usize, damaged: bool) -> Option<String> {
    let queued = (queued > 0).then(|| {
        format!(
            "{} moved over from an earlier link. Run the backup queue to upload.",
            waiting_files(queued)
        )
    });
    let damaged = damaged.then(|| {
        "An earlier link's backup list is damaged, so files still waiting in it can't be moved over. If you added files that never finished, add them again.".to_owned()
    });
    match (queued, damaged) {
        (Some(queued), Some(damaged)) => Some(format!("{queued} {damaged}")),
        (queued, damaged) => queued.or(damaged),
    }
}

/// Where Android keeps its private copies of picked files. Desktop reads files in place.
fn copies_dir(app_dir: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "android")]
    return Some(app_dir.join(crate::imports::DIRECTORY));
    #[cfg(not(target_os = "android"))]
    {
        let _ = app_dir;
        None
    }
}

impl Session {
    pub async fn open(
        app: &AppHandle,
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
        let companion_pin = match profile.trust {
            TrustPolicy::CompanionPinned(pin) => Some(pin),
            TrustPolicy::SystemRoots | TrustPolicy::Pinned(_) => None,
        };
        let (transport, pinned) = connect_transport(app, config, profile).await?;
        // Android user data may be reached through /data/user/0. The engine requires a symlink-free root.
        #[cfg(target_os = "android")]
        let app_dir = app_dir.canonicalize().map_err(|_| LOCAL_STORE_ERROR)?;
        let data_dir = app_dir.clone();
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
        let records = Arc::new(Mutex::new(records));
        let notice = match companion_pin {
            Some(pin) => {
                let accounts = Accounts {
                    app_dir: &data_dir,
                    current: database_id,
                    records: &records,
                };
                accounts
                    .carry_over(app, &engine, transport.base_url(), pin)
                    .await
            }
            None => None,
        };
        #[cfg(target_os = "android")]
        {
            let root = data_dir.clone();
            let records = Arc::clone(&records);
            tokio::task::spawn_blocking(move || {
                let records = records.lock().map_err(|_| LOCAL_STORE_ERROR)?;
                crate::imports::cleanup_after_open(&root, database_id, &records)
            })
            .await
            .map_err(|_| LOCAL_STORE_ERROR)??;
        }
        Ok(Self {
            transport,
            engine,
            records,
            active_run: Mutex::default(),
            active_download: Mutex::default(),
            app_dir: data_dir,
            connection: Connection {
                host,
                pinned,
                notice,
            },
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
            self.transport.list_entry(&entry, MAX_LISTED_ENTRIES).await
        } else {
            self.transport.list_base(MAX_LISTED_ENTRIES).await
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

    /// Saves one listed file under a free name in `destination`, a folder chosen by the host.
    pub async fn download(&self, href: String, destination: PathBuf) -> AppResult<PathBuf> {
        const STATE_ERROR: &str = "The download state is unavailable.";
        let entry = RemoteEntry::from_href(self.transport.base_url(), href)
            .map_err(|_| "That file path is invalid.")?;
        let token = CancellationToken::new();
        {
            let mut active = self.active_download.lock().map_err(|_| STATE_ERROR)?;
            if active.is_some() {
                return Err("Wait for the current download to finish.".into());
            }
            *active = Some(token.clone());
        }
        let result = download_entry(&self.transport, &entry, destination, &token).await;
        *self.active_download.lock().map_err(|_| STATE_ERROR)? = None;
        result.map_err(download_error)
    }

    pub fn cancel_download(&self) -> AppResult<()> {
        let active = self
            .active_download
            .lock()
            .map_err(|_| "The download state is unavailable.")?;
        if let Some(token) = active.as_ref() {
            token.cancel();
        }
        Ok(())
    }

    pub async fn status(&self) -> AppResult<Status> {
        let snapshot = self.engine.status().await.map_err(engine_error)?;
        let unfinished = self
            .engine
            .unfinished(copies_dir(&self.app_dir).as_deref())
            .await
            .map_err(engine_error)?;
        #[cfg(target_os = "android")]
        self.sweep_imports().await?;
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
            alerts: unfinished.alerts,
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

    pub async fn enqueue(&self, path: &Path) -> AppResult<AddedFile> {
        let parent = path.parent().ok_or("Choose a regular local file.")?;
        let name = path.file_name().ok_or("Choose a regular local file.")?;
        let id = self
            .engine
            .enqueue_file(parent, Path::new(name))
            .await
            .map_err(engine_error)?;
        self.engine.added_file(id).await.map_err(engine_error)
    }

    pub async fn run(&self, resume: bool) -> AppResult<RunResult> {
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
        let copies = copies_dir(&self.app_dir);
        let result = async {
            if resume {
                self.engine.resume().await?;
            }
            // Starting a run is the user's request to try failed files again.
            self.engine.retry_failed(copies.as_deref()).await?;
            self.engine.run_until_idle(token.clone()).await?;
            self.engine.unfinished(copies.as_deref()).await
        }
        .await;
        *self
            .active_run
            .lock()
            .map_err(|_| "The backup run state is unavailable.")? = None;
        #[cfg(target_os = "android")]
        let cleanup = self.sweep_imports().await;
        let unfinished = result.map_err(engine_error)?;
        #[cfg(target_os = "android")]
        cleanup?;
        Ok(RunResult {
            stopped: token.is_cancelled(),
            not_backed_up: unfinished.total,
        })
    }

    #[cfg(target_os = "android")]
    async fn sweep_imports(&self) -> AppResult<()> {
        let root = self.app_dir.join(crate::imports::DIRECTORY);
        let records = Arc::clone(&self.records);
        tokio::task::spawn_blocking(move || {
            let records = records.lock().map_err(|_| LOCAL_STORE_ERROR)?;
            crate::imports::sweep(&root, &records)
        })
        .await
        .map_err(|_| LOCAL_STORE_ERROR)?
        .map_err(str::to_owned)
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

    async fn restore_item(
        &self,
        id: Uuid,
        destination: PathBuf,
    ) -> AppResult<opennas_backup::RestoreSummary> {
        self.engine
            .restore(
                RestoreRequest {
                    selection: RestoreSelection::Items(vec![id]),
                    dest_root: destination,
                },
                CancellationToken::new(),
            )
            .await
            .map_err(engine_error)
    }

    #[cfg(not(target_os = "android"))]
    pub async fn restore(&self, id: Uuid, destination: PathBuf) -> AppResult<String> {
        let summary = self.restore_item(id, destination).await?;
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

    #[cfg(target_os = "android")]
    pub async fn restore(&self, id: Uuid, destination: PathBuf) -> AppResult<PathBuf> {
        let records = Arc::clone(&self.records);
        let remote = tokio::task::spawn_blocking(move || {
            let store = records.lock().map_err(|_| LOCAL_STORE_ERROR)?;
            store
                .get(id)
                .map_err(|_| LOCAL_STORE_ERROR)?
                .filter(|record| record.state == BackupState::Verified)
                .and_then(|record| record.remote_path)
                .ok_or("Choose a verified file to restore.")
        })
        .await
        .map_err(|_| LOCAL_STORE_ERROR)??;
        let summary = self.restore_item(id, destination.clone()).await?;
        // Each Android restore uses a new private directory, so there is no name conflict.
        if summary.restored != 1 || !summary.renamed.is_empty() {
            return Err("OpenNAS could not prepare the verified file for export.".into());
        }
        Ok(destination.join(
            remote
                .segments()
                .iter()
                .map(|part| part.as_str())
                .collect::<PathBuf>(),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use opennas_core::RemotePath;
    use opennas_storage::{ClaimExecutor, NewItem, TransitionPatch};
    use time::OffsetDateTime;

    use super::*;
    use crate::profile::account_id;

    #[test]
    fn carried_files_and_damaged_accounts_are_reported() {
        assert_eq!(carry_notice(0, false), None);
        let one = carry_notice(1, false).unwrap();
        assert!(one.starts_with("1 waiting file was moved over"), "{one}");
        let both = carry_notice(30, true).unwrap();
        assert!(both.starts_with("30 waiting files were moved over"));
        assert!(both.contains("damaged"));
        assert!(unconfirmed_message(2).starts_with("2 waiting files were added"));
    }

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
