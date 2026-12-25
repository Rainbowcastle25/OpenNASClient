use opennas_backup::{download_entry, is_internal};
use opennas_core::state::BackupState;
use opennas_protocol::{MAX_LISTED_ENTRIES, RemoteEntry};
use opennas_storage::{ItemRecord, Page};

use super::*;
use crate::{FfiDirectoryEntry, FfiDirectoryListing, FfiWorkspaceItem};

const PAGE_SIZE: u32 = 100;

/// Stops a download. Dropping the Swift task alone leaves the Rust one running.
#[derive(Debug, Default, uniffi::Object)]
pub struct DownloadCancellation(CancellationToken);

#[uniffi::export]
impl DownloadCancellation {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }
}

#[uniffi::export]
impl MobileEngine {
    /// Saves one listed file into an existing private directory and returns its path.
    pub async fn download_file(
        &self,
        href: String,
        dest_dir: String,
        cancellation: Arc<DownloadCancellation>,
    ) -> Result<String, FfiError> {
        let session = self.session()?;
        let dest = local_path(dest_dir)?;
        self.runtime
            .dispatch(async move { session.download(href, dest, &cancellation.0).await })
            .await
    }

    pub async fn browse(&self, href: Option<String>) -> Result<FfiDirectoryListing, FfiError> {
        let session = self.session()?;
        self.runtime
            .dispatch(async move { session.browse(href).await })
            .await
    }

    pub async fn verified_items(&self, offset: u32) -> Result<Vec<FfiWorkspaceItem>, FfiError> {
        self.workspace_items(BackupState::Verified, offset).await
    }

    pub async fn external_eligible(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<Vec<FfiWorkspaceItem>, FfiError> {
        let session = self.session()?;
        let after = after.as_deref().map(parse_id).transpose()?;
        self.runtime
            .dispatch(async move {
                session
                    .engine
                    .external_eligible(after, limit)
                    .await?
                    .into_iter()
                    .map(workspace_item)
                    .collect()
            })
            .await
    }
}

impl MobileEngine {
    async fn workspace_items(
        &self,
        state: BackupState,
        offset: u32,
    ) -> Result<Vec<FfiWorkspaceItem>, FfiError> {
        let _session = self.session()?;
        let path = self.db_path.clone();
        let records = Arc::clone(&self.records);
        self.runtime
            .dispatch(async move {
                tokio::task::spawn_blocking(move || {
                    let mut records = records.lock().map_err(|_| FfiError::runtime())?;
                    if records.is_none() {
                        *records = Some(Store::open(path).map_err(BackupError::from)?);
                    }
                    let store = records.as_ref().ok_or_else(FfiError::runtime)?;
                    let rows = store
                        .list_by_state(
                            state,
                            Page {
                                limit: PAGE_SIZE,
                                offset,
                            },
                        )
                        .map_err(BackupError::from)?;
                    rows.into_iter().map(workspace_item).collect()
                })
                .await
                .map_err(|_| FfiError::runtime())?
            })
            .await
    }
}

impl<T: Transport + 'static> Session<T> {
    pub(super) async fn download(
        &self,
        href: String,
        dest: PathBuf,
        cancel: &CancellationToken,
    ) -> Result<String, FfiError> {
        let entry =
            RemoteEntry::from_href(self.transport.base_url(), href).map_err(BackupError::from)?;
        download_entry(&self.transport, &entry, dest, cancel)
            .await?
            .into_os_string()
            .into_string()
            .map_err(|_| FfiError::runtime())
    }

    pub(super) async fn browse(
        &self,
        href: Option<String>,
    ) -> Result<FfiDirectoryListing, FfiError> {
        let listing = if let Some(href) = href {
            let entry = RemoteEntry::from_href(self.transport.base_url(), href)
                .map_err(BackupError::from)?;
            if is_internal(&entry.path) {
                return Err(FfiError::invalid("This collection is reserved for OpenNAS"));
            }
            self.transport.list_entry(&entry, MAX_LISTED_ENTRIES).await
        } else {
            self.transport.list_base(MAX_LISTED_ENTRIES).await
        }
        .map_err(BackupError::from)?;
        let mut entries = listing
            .entries
            .into_iter()
            .filter(|entry| !is_internal(&entry.path))
            .map(|entry| FfiDirectoryEntry {
                href: entry.raw_href().to_owned(),
                path: entry.path.to_string(),
                name: entry.path.file_name().as_str().to_owned(),
                directory: entry.is_dir,
                bytes: entry.len,
                modified_at: entry.modified.map(OffsetDateTime::unix_timestamp),
            })
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| {
            b.directory
                .cmp(&a.directory)
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(FfiDirectoryListing {
            entries,
            skipped_invalid: listing.skipped_invalid as u64,
            truncated: listing.truncated,
        })
    }
}

fn workspace_item(item: ItemRecord) -> Result<FfiWorkspaceItem, FfiError> {
    let path = item.remote_path.ok_or(BackupError::InvalidRecord)?;
    Ok(FfiWorkspaceItem {
        id: item.id.to_string(),
        source_id: item.source_id,
        source_locator: item.source_locator,
        path: path.to_string(),
        bytes: item.source_size,
        verified_at: item.verified_at.map(OffsetDateTime::unix_timestamp),
    })
}
