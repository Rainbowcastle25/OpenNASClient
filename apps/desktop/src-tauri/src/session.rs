use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use futures_util::TryStreamExt;
use opennas_backup::{
    BackupError, CancellationToken, Engine, EngineConfig, RestoreRequest, RestoreSelection,
};
use opennas_core::{
    ContentHash, Credentials, PathSegment, RandomJitter, RemotePath, Secret, ServerConfig,
    SystemClock, TrustConfig, state::BackupState,
};
use opennas_protocol::{ListOutcome, RemoteEntry, Transport, WebDavTransport};
use opennas_storage::{Page, Store};
use serde::Serialize;
use url::Url;
use uuid::Uuid;

const LIST_LIMIT: usize = 10_000;
const BACKUP_PAGE_SIZE: u32 = 100;
type AppResult<T> = Result<T, String>;
type DesktopEngine = Engine<WebDavTransport, SystemClock, RandomJitter>;

const LOCAL_STORE_ERROR: &str = "The local backup database is unavailable.";
const KEYRING_ERROR: &str = "NAS credentials are unavailable in the system credential store.";
const BAD_ENDPOINT: &str =
    "Enter an HTTPS WebDAV collection URL without credentials, query, or fragment.";

fn engine_error(error: BackupError) -> String {
    match error {
        BackupError::EngineBusy => "Another OpenNAS instance is using this backup database.".into(),
        BackupError::DestinationMismatch => {
            "This backup database belongs to a different destination.".into()
        }
        _ => format!("The backup operation ended with {:?}.", error.kind()),
    }
}

fn config(endpoint: &str, pin: Option<&str>) -> AppResult<ServerConfig> {
    let mut config = ServerConfig {
        base_url: Url::parse(endpoint).map_err(|_| BAD_ENDPOINT)?,
        trust: match pin.filter(|value| !value.is_empty()) {
            Some(hex) => TrustConfig::PinnedLeafSha256(hex.parse().map_err(
                |_| "The certificate fingerprint must contain 64 hexadecimal characters.",
            )?),
            None => TrustConfig::SystemRoots,
        },
        device_label: "OpenNAS".into(),
    };
    config.validate().map_err(|_| BAD_ENDPOINT)?;
    Ok(config)
}

fn endpoint_id(config: &mut ServerConfig) -> AppResult<ContentHash> {
    let name = PathSegment::parse("OpenNAS").map_err(|_| BAD_ENDPOINT)?;
    config
        .destination_fingerprint(&name)
        .map_err(|_| BAD_ENDPOINT.into())
}

fn credential_entry(id: ContentHash) -> AppResult<keyring::Entry> {
    keyring::Entry::new("OpenNAS", &id.to_string()).map_err(|_| KEYRING_ERROR.into())
}

pub fn save_credentials(endpoint: &str) -> AppResult<()> {
    let id = endpoint_id(&mut config(endpoint, None)?)?;
    let username = Secret::new(
        rpassword::prompt_password("NAS username: ")
            .map_err(|_| "Enter the username in a terminal.")?,
    );
    let password = Secret::new(
        rpassword::prompt_password("NAS password: ")
            .map_err(|_| "Enter the password in a terminal.")?,
    );
    if username.expose().is_empty() || password.expose().is_empty() {
        return Err("Enter both a username and a password.".into());
    }
    let value = Secret::new(format!("{}\n{}", username.expose(), password.expose()));
    credential_entry(id)?
        .set_password(value.expose())
        .map_err(|_| KEYRING_ERROR.into())
}

fn credentials(id: ContentHash) -> AppResult<Credentials> {
    let saved = Secret::new(
        credential_entry(id)?
            .get_password()
            .map_err(|_| KEYRING_ERROR)?,
    );
    let (username, password) = saved.expose().split_once('\n').ok_or(KEYRING_ERROR)?;
    Ok(Credentials {
        username: username.to_owned(),
        password: Secret::new(password.to_owned()),
    })
}

pub struct Session {
    transport: WebDavTransport,
    engine: DesktopEngine,
    records: Arc<Mutex<Store>>,
    active_run: Mutex<Option<CancellationToken>>,
    pub host: String,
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
    pub async fn open(app_dir: PathBuf, endpoint: String, pin: Option<String>) -> AppResult<Self> {
        let mut config = config(&endpoint, pin.as_deref())?;
        let id = endpoint_id(&mut config)?;
        let host = config.base_url.host_str().ok_or(BAD_ENDPOINT)?.to_owned();
        let device_label = config.device_label.clone();
        let credentials = tokio::task::spawn_blocking(move || credentials(id))
            .await
            .map_err(|_| KEYRING_ERROR)??;
        let transport = WebDavTransport::new(config, credentials).map_err(|error| {
            format!("The connection could not be configured ({:?}).", error.kind)
        })?;
        // Check credentials and TLS before opening a session that can recover or write.
        transport.list_base(1).await.map_err(|error| {
            format!(
                "Cannot connect to this WebDAV collection ({:?}).",
                error.kind
            )
        })?;
        let (store, records) = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&app_dir).map_err(|_| LOCAL_STORE_ERROR)?;
            let file = app_dir.join(format!("{id}.sqlite3"));
            let store = Store::open(&file).map_err(|_| LOCAL_STORE_ERROR)?;
            let records = Store::open(file).map_err(|_| LOCAL_STORE_ERROR)?;
            Ok::<_, &str>((store, records))
        })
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
            host,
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
            .map_err(|error| format!("Cannot list this folder ({:?}).", error.kind))
    }

    pub async fn preview(&self, href: String) -> AppResult<String> {
        const MAX_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
        let entry = RemoteEntry::from_href(self.transport.base_url(), href)
            .map_err(|_| "That preview path is invalid.")?;
        let path = entry.path.to_string();
        let content_type = if is_internal(&entry.path) {
            None
        } else {
            match path
                .rsplit('.')
                .next()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("jpeg" | "jpg") => Some("image/jpeg"),
                Some("png") => Some("image/png"),
                _ => None,
            }
        }
        .ok_or("Preview is available for small JPEG and PNG files.")?;
        let (_, mut body) = self
            .transport
            .get_entry_stream(&entry)
            .await
            .map_err(|error| format!("Cannot open the preview ({:?}).", error.kind))?;
        let mut preview = Vec::new();
        while let Some(chunk) = body
            .try_next()
            .await
            .map_err(|error| format!("Cannot read the preview ({:?}).", error.kind))?
        {
            if chunk.len() > MAX_PREVIEW_BYTES - preview.len() {
                return Err("The preview exceeds the 4 MiB limit.".into());
            }
            preview.extend_from_slice(&chunk);
        }
        let expected_prefix: &[u8] = if content_type == "image/png" {
            b"\x89PNG\r\n\x1a\n"
        } else {
            b"\xff\xd8\xff"
        };
        if !preview.starts_with(expected_prefix) {
            return Err("The file does not match its image format.".into());
        }
        Ok(format!(
            "data:{content_type};base64,{}",
            STANDARD.encode(preview)
        ))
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
        Ok(if summary.restored == 1 {
            "Restored a verified copy."
        } else {
            "The destination already contains a matching copy."
        }
        .into())
    }
}
