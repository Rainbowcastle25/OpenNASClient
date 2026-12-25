use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex as BlockingMutex},
};

use futures_util::future::join_all;
use opennas_core::{
    Clock, ContentHash, ErrorKind, JitterRng, PathSegment, RemotePath, RetryPolicy, ServerConfig,
    StreamingHasher, TrustConfig, hash_reader,
    state::BackupState::{self, *},
};
use opennas_protocol::{MAX_LISTED_ENTRIES, OwnedRemoteObject, Transport};
use opennas_storage::{
    ItemRecord, NewItem, Page, SanitizedErrorMessage, Store, StoreError, TransitionPatch,
    split_file_source,
};
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    BackupError, CancellationToken, ItemId, RecoveryReport, RunSummary, StatusSnapshot, Unfinished,
    blocking,
    local::{CHUNK_SIZE, LocalSource, SourceFacts},
    transfer::Destination,
};

pub(crate) const MAX_CONFLICTS: u32 = 100;
pub(crate) const MAX_ATTEMPTS: u32 = 8;
const RETRY_PAGE: u32 = 500;

#[derive(Debug)]
pub struct PrehashedAsset {
    pub source_kind: String,
    pub source_id: String,
    pub source_locator: Option<String>,
    pub size: u64,
    pub mtime: OffsetDateTime,
    pub hash: ContentHash,
}

enum Cleanup {
    Done,
    Cancelled,
    Failed(ErrorKind),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddedFile {
    Queued,
    /// Not queued yet, because the NAS couldn't clean up the last attempt.
    /// The next run the user starts tries again.
    Waiting,
    AlreadyBackedUp,
    /// The NAS now has something else under that name.
    ReplacedOnNas,
    /// Backed up before, but the NAS couldn't say whether it still has the copy.
    Unchecked,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub device_id: Uuid,
    pub device_label: String,
    pub concurrency: u32,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            device_id: Uuid::new_v4(),
            device_label: "OpenNAS".into(),
            concurrency: 2,
        }
    }
}

#[derive(Debug)]
pub struct Engine<T, C, J> {
    store: Arc<BlockingMutex<Store>>,
    pub(crate) transport: T,
    pub(crate) clock: Arc<C>,
    pub(crate) retry: RetryPolicy<J>,
    config: EngineConfig,
    pub(crate) device_id: Uuid,
    // Recovery, scheduling, and temp sweeping share one lifecycle. An engine
    // instance is the in-process coordinator for its store and remote temp namespace.
    pub(crate) lifecycle: Mutex<bool>,
    owner_id: Uuid,
    active: BlockingMutex<HashMap<ItemId, CancellationToken>>,
}

impl<T, C, J: JitterRng> Engine<T, C, J> {
    pub fn new(store: Store, transport: T, clock: C, jitter: J, mut config: EngineConfig) -> Self {
        config.concurrency = config.concurrency.clamp(1, 8);
        Self {
            device_id: store.device_id(),
            store: Arc::new(BlockingMutex::new(store)),
            transport,
            clock: Arc::new(clock),
            retry: RetryPolicy::new(jitter),
            config,
            lifecycle: Mutex::new(false),
            owner_id: Uuid::new_v4(),
            active: BlockingMutex::default(),
        }
    }

    pub(crate) async fn db<R: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Store) -> Result<R, StoreError> + Send + 'static,
    ) -> Result<R, BackupError> {
        let store = Arc::clone(&self.store);
        blocking(move || {
            let mut store = store.lock().map_err(|_| BackupError::BlockingTask)?;
            Ok(operation(&mut store)?)
        })
        .await
    }

    fn device_folder(&self) -> Result<PathSegment, BackupError> {
        let short = self.config.device_id.simple().to_string();
        Ok(PathSegment::parse(&format!(
            "{}-{}",
            self.config.device_label,
            &short[..8]
        ))?)
    }

    pub(crate) fn fingerprint_for(&self, base_url: &url::Url) -> Result<ContentHash, BackupError> {
        ServerConfig {
            base_url: base_url.clone(),
            trust: TrustConfig::SystemRoots,
            device_label: String::new(),
        }
        .destination_fingerprint(&self.device_folder()?)
        .map_err(|_| BackupError::InvalidRecord)
    }
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub(crate) async fn item(&self, id: ItemId) -> Result<ItemRecord, BackupError> {
        self.db(move |store| store.get(id))
            .await?
            .ok_or(BackupError::ItemUnavailable)
    }

    pub(crate) async fn change(
        &self,
        item: &ItemRecord,
        to: BackupState,
        patch: TransitionPatch,
    ) -> Result<ItemRecord, BackupError> {
        let item = item.clone();
        self.db(move |store| store.transition_guarded(&item, to, patch))
            .await
    }

    pub async fn start(&self) -> Result<RecoveryReport, BackupError> {
        let mut recovered = self.lifecycle.lock().await;
        if *recovered {
            return Ok(RecoveryReport::default());
        }
        let now = self.clock.now();
        let owner = self.owner_id;
        let destination = self.destination_fingerprint()?;
        let report = self
            .db(move |store| {
                store.acquire_engine_lease_for_destination(owner, destination)?;
                store.recover_after_crash(now)
            })
            .await
            .map_err(|error| match error {
                BackupError::Store(StoreError::LeaseBusy) => BackupError::EngineBusy,
                BackupError::Store(StoreError::DestinationMismatch) => {
                    BackupError::DestinationMismatch
                }
                error => error,
            })?;
        for path in &report.temp_paths {
            let path = path.clone();
            if let Some(item) = self.db(move |store| store.interrupted_temp(&path)).await? {
                self.clean_item_temp(&item, &CancellationToken::new())
                    .await?;
            }
        }
        let cancel = CancellationToken::new();
        self.cleanup_due_item_temps(&cancel).await?;
        self.cleanup_duplicate_temps(&cancel).await?;
        self.rescan_sources().await?;
        *recovered = true;
        Ok(report)
    }

    pub async fn recover(&self) -> Result<RecoveryReport, BackupError> {
        self.start().await
    }

    pub(crate) async fn ensure_lease(&self) -> Result<(), BackupError> {
        let owner = self.owner_id;
        self.db(move |store| store.ensure_engine_owner(owner)).await
    }

    pub(crate) fn destination_fingerprint(&self) -> Result<ContentHash, BackupError> {
        self.fingerprint_for(self.transport.base_url())
    }

    pub async fn enqueue_file(
        &self,
        source_root: &Path,
        rel: &Path,
    ) -> Result<ItemId, BackupError> {
        self.ensure_lease().await?;
        let (root, rel) = (source_root.to_owned(), rel.to_owned());
        let source = blocking(move || LocalSource::new(&root, rel)).await?;
        self.plan_source(source, None).await
    }

    /// Queues already-hashed asset bytes for an external executor.
    /// The `file` source kind is reserved for sources the engine can open itself.
    pub async fn enqueue_prehashed(
        &self,
        asset: PrehashedAsset,
        remote_name_hint: &str,
    ) -> Result<ItemId, BackupError> {
        let PrehashedAsset {
            source_kind,
            source_id,
            source_locator,
            size,
            mtime,
            hash,
        } = asset;
        self.ensure_lease().await?;
        if source_kind == "file"
            || [&source_kind, &source_id]
                .into_iter()
                .any(|value| value.is_empty() || value.chars().any(char::is_control))
        {
            return Err(StoreError::InvalidInput("invalid external source kind or ID").into());
        }
        if source_locator.as_ref().is_some_and(|locator| {
            locator.is_empty() || locator.len() > 16_384 || locator.contains('\0')
        }) {
            return Err(StoreError::InvalidInput("invalid external source locator").into());
        }
        let name = PathSegment::parse(remote_name_hint)?;
        let original = RemotePath::parse(&format!(
            "{}/Photos/{:04}/{:02}",
            self.device_folder()?.as_str(),
            mtime.year(),
            u8::from(mtime.month()),
        ))?
        .join(&name)?;
        let item = NewItem {
            id: Uuid::new_v4(),
            source_kind,
            source_id,
            source_locator,
            source_size: size,
            source_mtime: mtime,
            created_at: self.clock.now(),
        };
        self.insert_plan(item, hash, original, None).await
    }

    async fn plan_source(
        &self,
        source: LocalSource,
        rescan: Option<&ItemRecord>,
    ) -> Result<ItemId, BackupError> {
        let device = self.device_folder()?;
        let original = source.remote_path(&device)?;
        let id = Uuid::new_v4();
        let now = self.clock.now();
        let (item, hash) = blocking(move || {
            let (mut file, facts) = source.open()?;
            let (hash, bytes) = hash_reader(&mut file, CHUNK_SIZE)?;
            let (_, path_facts) = source.open()?;
            if bytes != facts.size || facts != SourceFacts::read(&file)? || facts != path_facts {
                return Err(BackupError::SourceChanged);
            }
            Ok((
                NewItem {
                    id,
                    source_kind: "file".into(),
                    source_id: source.id()?,
                    source_locator: None,
                    source_size: facts.size,
                    source_mtime: facts.mtime,
                    created_at: now,
                },
                hash,
            ))
        })
        .await?;
        self.insert_plan(item, hash, original, rescan.cloned())
            .await
    }

    async fn insert_plan(
        &self,
        item: NewItem,
        hash: ContentHash,
        original: RemotePath,
        obligation: Option<ItemRecord>,
    ) -> Result<ItemId, BackupError> {
        let facts = (item.source_size, item.source_mtime);
        // Picking a file names it. A photo scan only passes over it.
        let picked = item.source_kind == "file";
        let added = obligation.is_none();
        let (planned, name) = (item.clone(), original.clone());
        let id = self
            .db(move |store| {
                let existing =
                    store.find_latest_by_source(&item.source_kind, &item.source_id, hash)?;
                let Some(existing) = existing else {
                    return insert_new(store, &item, hash, &original, obligation.as_ref());
                };
                let Some(obligation) = obligation else {
                    if let Some(locator) = item.source_locator.as_deref()
                        && existing.source_locator.as_deref() != Some(locator)
                    {
                        store.refresh_source_locator(existing.id, locator)?;
                    }
                    return Ok(Some(existing.id));
                };
                let mut patch = TransitionPatch::new(item.created_at);
                patch.local_sha256 = Some(hash);
                patch.rescan_failures = Some(obligation.rescan_failures);
                patch.refreshed_source = Some((item.source_size, item.source_mtime));
                // The existing item keeps the name its conflict suffixes count from.
                if existing.state != Failed {
                    return Ok(store
                        .settle_rescan(&obligation, &existing, &patch)?
                        .then_some(existing.id));
                }
                for name in retry_names(&existing) {
                    name.apply(&mut patch);
                    match store.settle_rescan(&obligation, &existing, &patch) {
                        Ok(settled) => return Ok(settled.then_some(existing.id)),
                        Err(StoreError::RemotePathConflict) => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(None)
            })
            .await?
            .ok_or(BackupError::ConflictLimit)?;
        if !added {
            return Ok(id);
        }
        if picked && self.is_gone_from_nas(id).await? {
            return self.add_again(id, planned, hash, name).await;
        }
        self.requeue_added(id, facts, picked).await?;
        Ok(id)
    }

    /// Whether a verified backup is no longer on the NAS. Only a clear "not found"
    /// counts. An error of any kind says nothing about the file.
    async fn is_gone_from_nas(&self, id: ItemId) -> Result<bool, BackupError> {
        let item = self.item(id).await?;
        Ok(item.state == Verified
            && matches!(self.transport.stat(required_path(&item)?).await, Ok(None)))
    }

    /// Queues a file whose verified backup was deleted from the NAS. The verified
    /// record is final, so this makes a new one.
    async fn add_again(
        &self,
        verified: ItemId,
        mut item: NewItem,
        hash: ContentHash,
        original: RemotePath,
    ) -> Result<ItemId, BackupError> {
        self.db(move |store| {
            let latest = store
                .find_latest_by_source(&item.source_kind, &item.source_id, hash)?
                .ok_or(StoreError::Corrupt)?;
            // The user added it twice at once, and the other call came first.
            if latest.id != verified {
                return Ok(Some(latest.id));
            }
            item.source_id = latest.next_source_id().ok_or(StoreError::Corrupt)?;
            insert_new(store, &item, hash, &original, None)
        })
        .await?
        .ok_or(BackupError::ConflictLimit)
    }

    /// Adding a source again retries a settled item. It never touches one in progress.
    async fn requeue_added(
        &self,
        id: ItemId,
        (size, mtime): (u64, OffsetDateTime),
        picked: bool,
    ) -> Result<(), BackupError> {
        let item = self.item(id).await?;
        let retry = match item.state {
            Failed => true,
            Cancelled => picked,
            _ => false,
        };
        if !retry {
            return Ok(());
        }
        match self.clean_item_temp(&item, &CancellationToken::new()).await {
            Ok(true) => {}
            // The scheduler is working on it, or the next run will.
            Ok(false) | Err(BackupError::Store(StoreError::Conflict { .. })) => return Ok(()),
            Err(error) => return Err(error),
        }
        let mut patch = TransitionPatch::new(self.clock.now());
        // The same bytes can carry a newer modification time.
        patch.refreshed_source = Some((size, mtime));
        match self.requeue_with_patch(&item, false, patch).await {
            // A run the user started in the meantime queued it first.
            Err(BackupError::Store(StoreError::Conflict { .. })) => Ok(()),
            result => result.map(drop),
        }
    }

    /// What adding a file led to, so the app can say so.
    pub async fn added_file(&self, id: ItemId) -> Result<AddedFile, BackupError> {
        let item = self.item(id).await?;
        match item.state {
            Verified => {}
            Failed | Cancelled => return Ok(AddedFile::Waiting),
            _ => return Ok(AddedFile::Queued),
        }
        Ok(match self.transport.stat(required_path(&item)?).await {
            Ok(Some(entry))
                if entry.is_dir || entry.len.is_some_and(|len| len != item.source_size) =>
            {
                AddedFile::ReplacedOnNas
            }
            Ok(Some(_)) => AddedFile::AlreadyBackedUp,
            // Adding a missing file queues it, so here the NAS changed its answer.
            Ok(None) | Err(_) => AddedFile::Unchecked,
        })
    }

    /// Whether another app-made copy of the same file is already queued or backed up.
    async fn has_live_copy(
        &self,
        item: &ItemRecord,
        copies: Option<&Path>,
    ) -> Result<bool, BackupError> {
        let (Some(copies), Some(hash)) = (copies, item.local_sha256) else {
            return Ok(false);
        };
        let live = self
            .db(move |store| store.live_files_with_hash(hash))
            .await?;
        Ok(has_twin(item, &live, copies))
    }

    /// Queues every failed item again with a fresh set of attempts. Call it only
    /// when the user asks for a run. Returns how many were queued.
    ///
    /// Android copies every picked file into its own directory under `copies`, so
    /// one file picked twice looks like two sources. Only one of them is retried.
    pub async fn retry_failed(&self, copies: Option<&Path>) -> Result<usize, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        self.ensure_lease().await?;
        let mut failed = Vec::new();
        loop {
            let page = Page {
                limit: RETRY_PAGE,
                offset: failed.len() as u32,
            };
            let items = self
                .db(move |store| store.list_by_state(Failed, page))
                .await?;
            let last = items.len() < RETRY_PAGE as usize;
            failed.extend(items);
            if last {
                break;
            }
        }
        let mut queued = 0;
        let mut reachable = true;
        for item in failed {
            // A changed source has its own rescan, before or after its newer version.
            if item.needs_rescan
                || item.is_replaced_version()
                || self.has_live_copy(&item, copies).await?
            {
                continue;
            }
            if item.temp_path.is_some() {
                if !reachable {
                    continue;
                }
                match self
                    .try_clean_item_temp(&item, &CancellationToken::new())
                    .await
                {
                    Ok(Cleanup::Done) => {}
                    Ok(Cleanup::Failed(kind)) => {
                        // An offline NAS would otherwise cost one timeout per item.
                        reachable = !(kind == ErrorKind::Transient || kind.pauses_queue());
                        continue;
                    }
                    Ok(Cleanup::Cancelled)
                    | Err(BackupError::Store(StoreError::Conflict { .. })) => continue,
                    Err(error) => return Err(error),
                }
            }
            match self.requeue(&item, false).await {
                Ok(_) => queued += 1,
                Err(
                    BackupError::ConflictLimit | BackupError::Store(StoreError::Conflict { .. }),
                ) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(queued)
    }

    async fn rescan_sources(&self) -> Result<(), BackupError> {
        let now = self.clock.now();
        for pending in self.db(move |store| store.pending_rescans(now)).await? {
            // An earlier rescan may have re-queued this same content version.
            let item = self.item(pending.id).await?;
            if !item.needs_rescan || item.rescan_due_at.is_none_or(|due| due > now) {
                continue;
            }
            let source = LocalSource::from_id(&item.source_id)?;
            match self.plan_source(source, Some(&item)).await {
                Ok(_) => {}
                Err(
                    BackupError::Local(_) | BackupError::SourceChanged | BackupError::ConflictLimit,
                ) => {
                    tracing::debug!(item_id = %item.id, "Source rescan remains pending");
                    let now = self.clock.now();
                    let due = now + self.retry_delay(item.rescan_failures.saturating_sub(1));
                    self.db(move |store| store.defer_rescan(&item, now, due))
                        .await?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub async fn status(&self) -> Result<StatusSnapshot, BackupError> {
        self.ensure_lease().await?;
        self.db(|store| {
            Ok(StatusSnapshot {
                counts_by_state: store.counts_by_state()?,
                paused_reason: store.paused_reason()?,
            })
        })
        .await
    }

    /// Counts the files without a verified backup, so a run that left some behind
    /// can say so. `copies` is where the app keeps its private copies, as in
    /// [`Self::retry_failed`]: a copy that another one stands in for isn't counted.
    pub async fn unfinished(&self, copies: Option<&Path>) -> Result<Unfinished, BackupError> {
        self.ensure_lease().await?;
        let copies = copies.map(Path::to_owned);
        self.db(move |store| {
            let counts = store.counts_by_state()?;
            let count = |state| counts.get(&state).copied().unwrap_or(0);
            let twins = if copies.is_some() && count(Failed) > 0 {
                store.live_twins_of_failed()?
            } else {
                Vec::new()
            };
            let failed = store
                .failed_items()?
                .iter()
                .filter(|item| {
                    !item.is_replaced_version()
                        && !copies
                            .as_deref()
                            .is_some_and(|copies| has_twin(item, &twins, copies))
                })
                .count() as u64;
            let waiting: u64 = BackupState::ALL
                .into_iter()
                .filter(|state| !matches!(state, Verified | Failed | Cancelled))
                .map(count)
                .sum();
            Ok(Unfinished {
                total: waiting + failed,
                alerts: store.count_stopped()? + failed,
            })
        })
        .await
    }

    pub async fn resume(&self) -> Result<(), BackupError> {
        let _guard = self.lifecycle.lock().await;
        self.ensure_lease().await?;
        let now = self.clock.now();
        self.db(move |store| store.resume_queue(now)).await
    }

    pub async fn run_until_idle(
        &self,
        cancel: CancellationToken,
    ) -> Result<RunSummary, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        let mut summary = RunSummary::default();
        while !cancel.is_cancelled() {
            self.expire_external().await?;
            self.cleanup_due_item_temps(&cancel).await?;
            self.rescan_sources().await?;
            if !self.paused().await? {
                self.requeue_ready(&cancel, &mut summary).await?;
            }
            self.cleanup_duplicate_temps(&cancel).await?;
            self.drain_verification(&cancel, &mut summary).await?;
            if cancel.is_cancelled() || self.paused().await? {
                break;
            }
            let now = self.clock.now();
            let limit = self.config.concurrency;
            let claims = self
                .db(move |store| store.claim_engine_files(now, limit))
                .await?;
            if claims.is_empty() {
                break;
            }
            let outcomes =
                join_all(claims.into_iter().map(|item| self.run_claim(item, &cancel))).await;
            // Drain all in-flight work even when one worker returns a database error.
            for outcome in outcomes {
                match outcome? {
                    Uploaded => summary.uploaded += 1,
                    Interrupted => summary.interrupted += 1,
                    Failed => summary.failed += 1,
                    Cancelled => summary.cancelled += 1,
                    _ => {}
                }
            }
        }
        Ok(summary)
    }

    pub async fn verify_pending(
        &self,
        cancel: CancellationToken,
    ) -> Result<RunSummary, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        let mut summary = RunSummary::default();
        self.expire_external().await?;
        self.cleanup_due_item_temps(&cancel).await?;
        self.cleanup_duplicate_temps(&cancel).await?;
        self.rescan_sources().await?;
        self.drain_verification(&cancel, &mut summary).await?;
        Ok(summary)
    }

    pub async fn cancel_item(&self, id: ItemId) -> Result<(), BackupError> {
        self.ensure_lease().await?;
        let request = self.item_cancellation(id)?;
        request.cancel();
        let _guard = self.lifecycle.lock().await;
        self.active
            .lock()
            .map_err(|_| BackupError::BlockingTask)?
            .remove(&id);
        let item = self.item(id).await?;
        if item.state == Cancelled {
            return Ok(());
        }
        if !item.state.can_transition_to(Cancelled) {
            return Err(BackupError::ItemUnavailable);
        }
        self.mark_cancelled(&item).await
    }

    pub async fn sweep_temp(&self) -> Result<usize, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        let dir = RemotePath::parse(&format!(".opennas/tmp/{}", self.device_id))?;
        if self.transport.stat(&dir).await?.is_none() {
            return Ok(0);
        }
        let mut removed = 0;
        for entry in self.transport.list(&dir, MAX_LISTED_ENTRIES).await?.entries {
            if entry.is_dir
                || entry.path.parent().as_ref() != Some(&dir)
                || temp_object(self.device_id, &entry.path).is_none()
            {
                continue;
            }
            let path = entry.path.clone();
            if !self.db(move |store| store.temp_is_live(&path)).await? {
                self.clean_temp(&entry.path, entry.etag.as_deref()).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    async fn clean_temp(&self, path: &RemotePath, etag: Option<&str>) -> Result<(), BackupError> {
        // v2 temp paths have no device namespace and are left untouched.
        if let Some(object) = temp_object(self.device_id, path) {
            self.transport
                .delete_owned(object.with_temp_etag(etag))
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn clean_after_failure(&self, item: &ItemRecord) -> Result<(), BackupError> {
        match self.clean_item_temp(item, &CancellationToken::new()).await {
            // The user queued the item again in the meantime.
            Err(BackupError::Store(StoreError::Conflict { .. })) => Ok(()),
            result => result.map(drop),
        }
    }

    async fn cleanup_due_item_temps(&self, cancel: &CancellationToken) -> Result<(), BackupError> {
        let now = self.clock.now();
        for item in self.db(move |store| store.ready_temp_cleanup(now)).await? {
            if cancel.is_cancelled() {
                break;
            }
            match self.clean_item_temp(&item, cancel).await {
                // The user queued the item again in the meantime.
                Err(BackupError::Store(StoreError::Conflict { .. })) => {}
                result => drop(result?),
            }
        }
        Ok(())
    }

    async fn cleanup_duplicate_temps(&self, cancel: &CancellationToken) -> Result<(), BackupError> {
        let now = self.clock.now();
        for cleanup in self.db(move |store| store.due_temp_cleanups(now)).await? {
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                result = self.clean_temp(&cleanup.path, cleanup.etag.as_deref()) => result,
            };
            let retry_at = result.err().map(|error| {
                tracing::warn!(kind = ?error.kind(), "Scheduled duplicate upload temp cleanup");
                self.clock.now() + self.retry_delay(cleanup.failures)
            });
            self.db(move |store| store.settle_temp_cleanup(&cleanup.path, retry_at))
                .await?;
        }
        Ok(())
    }

    async fn clean_item_temp(
        &self,
        item: &ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<bool, BackupError> {
        let outcome = self.try_clean_item_temp(item, cancel).await?;
        Ok(matches!(outcome, Cleanup::Done))
    }

    async fn try_clean_item_temp(
        &self,
        item: &ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<Cleanup, BackupError> {
        let Some(path) = item.temp_path.as_ref() else {
            return Ok(Cleanup::Done);
        };
        self.ensure_lease().await?;
        let cleanup = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(Cleanup::Cancelled),
            cleanup = self.clean_temp(path, item.temp_etag.as_deref()) => cleanup,
        };
        let failure = cleanup.as_ref().err().map(BackupError::kind);
        let now = self.clock.now();
        let retry_at = cleanup.err().map(|error| {
            tracing::warn!(item_id = %item.id, kind = ?error.kind(), "Scheduled the upload temp for another cleanup attempt");
            now + self.retry_delay(item.cleanup_failures)
        });
        let snapshot = item.clone();
        self.db(move |store| store.record_temp_cleanup(&snapshot, now, retry_at))
            .await?;
        Ok(failure.map_or(Cleanup::Done, Cleanup::Failed))
    }

    fn retry_delay(&self, attempt: u32) -> Duration {
        self.retry
            .next_delay(attempt.min(MAX_ATTEMPTS - 1))
            .and_then(|delay| Duration::try_from(delay).ok())
            .unwrap_or(Duration::seconds(2))
    }

    async fn paused(&self) -> Result<bool, BackupError> {
        Ok(self.db(|store| store.paused_reason()).await?.is_some())
    }

    async fn requeue_ready(
        &self,
        cancel: &CancellationToken,
        summary: &mut RunSummary,
    ) -> Result<(), BackupError> {
        while !cancel.is_cancelled() && !self.paused().await? {
            let now = self.clock.now();
            let limit = self.config.concurrency;
            let items = self
                .db(move |store| store.ready_engine_interruptions(now, limit))
                .await?;
            if items.is_empty() {
                break;
            }
            for item in items {
                if cancel.is_cancelled() || self.paused().await? {
                    return Ok(());
                }
                match self.requeue_interrupted(&item, cancel).await? {
                    Some(Failed) => summary.failed += 1,
                    None => return Ok(()),
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn requeue_interrupted(
        &self,
        item: &ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<Option<BackupState>, BackupError> {
        if let Some(state) = self.prepare_interrupted(item, cancel).await? {
            return Ok(Some(state));
        }
        if cancel.is_cancelled() || self.paused().await? {
            return Ok(None);
        }
        let advance = item.last_error_kind == Some(ErrorKind::Conflict);
        self.requeue(item, advance).await.map(Some)
    }

    pub(crate) async fn prepare_interrupted(
        &self,
        item: &ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<Option<BackupState>, BackupError> {
        let exhausted = item.last_error_kind.is_some_and(ErrorKind::is_retryable)
            && item.attempt.saturating_add(1) >= MAX_ATTEMPTS;
        let mut destination = Destination::Vacant;
        if item.final_write_pending || item.last_error_kind == Some(ErrorKind::CrashRecovery) {
            let probe = tokio::select! {
                biased;
                () = cancel.cancelled() => return Ok(None),
                result = self.destination(item) => result,
            };
            match probe {
                Ok(Destination::Equal(entry)) => {
                    return Ok(Some(self.accept_duplicate(item, entry.etag).await?));
                }
                Ok(result) => destination = result,
                Err(error) => {
                    let kind = error.kind();
                    let now = self.clock.now();
                    let next = if kind.pauses_queue() {
                        now
                    } else {
                        now + self.retry_delay(item.attempt)
                    };
                    let snapshot = item.clone();
                    self.db(move |store| {
                        store.defer_interruption(&snapshot, now, next)?;
                        if kind.pauses_queue() {
                            store.set_paused_reason(Some(kind))?;
                        }
                        Ok(())
                    })
                    .await?;
                    if kind.pauses_queue() {
                        self.clean_item_temp(item, cancel).await?;
                    }
                    return Ok(Some(Interrupted));
                }
            }
        }
        if !self.clean_item_temp(item, cancel).await? {
            return Ok((!cancel.is_cancelled()).then_some(Interrupted));
        }
        if cancel.is_cancelled() {
            return Ok(None);
        }
        if exhausted {
            self.fail(item, item.last_error_kind.unwrap_or(ErrorKind::Transient))
                .await?;
            return Ok(Some(Failed));
        }
        if matches!(destination, Destination::Occupied)
            && item.executor != Some(opennas_storage::Executor::External)
        {
            return self.requeue(item, true).await.map(Some);
        }
        Ok(None)
    }

    pub(crate) async fn requeue(
        &self,
        item: &ItemRecord,
        advance: bool,
    ) -> Result<BackupState, BackupError> {
        self.requeue_with_patch(item, advance, TransitionPatch::new(self.clock.now()))
            .await
    }

    pub(crate) async fn requeue_with_patch(
        &self,
        item: &ItemRecord,
        advance: bool,
        mut patch: TransitionPatch,
    ) -> Result<BackupState, BackupError> {
        let original = item
            .original_remote_path
            .clone()
            .or_else(|| item.remote_path.clone())
            .ok_or(BackupError::InvalidRecord)?;
        if advance && patch.last_error_kind.is_none() {
            patch.last_error_kind = Some(ErrorKind::Conflict);
        }
        let first = item.conflict_index + u32::from(advance);
        let names = if matches!(item.state, Failed | Cancelled) {
            retry_names(item)
        } else {
            suffixed_names(&original, first, false)
        };
        let expected = item.clone();
        let failure = if patch.last_error_kind == Some(ErrorKind::Integrity) {
            patch.clone()
        } else {
            error_patch(patch.at, ErrorKind::Conflict)
        };
        let result = self
            .db(move |store| {
                for name in names {
                    name.apply(&mut patch);
                    match store.transition_guarded(&expected, Queued, patch.clone()) {
                        Ok(record) => return Ok(Some(record.state)),
                        Err(StoreError::RemotePathConflict) => {}
                        Err(error) => return Err(error),
                    }
                }
                Ok(None)
            })
            .await?;
        if let Some(state) = result {
            return Ok(state);
        }
        if matches!(item.state, Failed | Cancelled) {
            return Err(BackupError::ConflictLimit);
        }
        self.change(item, Failed, failure).await?;
        Ok(Failed)
    }

    pub(crate) fn item_cancellation(&self, id: ItemId) -> Result<CancellationToken, BackupError> {
        Ok(self
            .active
            .lock()
            .map_err(|_| BackupError::BlockingTask)?
            .entry(id)
            .or_default()
            .clone())
    }

    pub(crate) fn forget_cancellation(&self, id: ItemId) -> Result<(), BackupError> {
        let mut active = self.active.lock().map_err(|_| BackupError::BlockingTask)?;
        if active.get(&id).is_some_and(|token| !token.is_cancelled()) {
            active.remove(&id);
        }
        Ok(())
    }

    pub(crate) async fn mark_cancelled(&self, item: &ItemRecord) -> Result<(), BackupError> {
        self.change(item, Cancelled, TransitionPatch::new(self.clock.now()))
            .await?;
        Ok(())
    }

    pub(crate) async fn fail(
        &self,
        item: &ItemRecord,
        kind: ErrorKind,
    ) -> Result<ItemRecord, BackupError> {
        let now = self.clock.now();
        let mut patch = error_patch(now, kind);
        if kind == ErrorKind::SourceChanged {
            patch.rescan_failures = Some(item.rescan_failures.saturating_add(1));
            patch.rescan_due_at = Some(match item.rescan_failures {
                0 => now,
                failures => now + self.retry_delay(failures - 1),
            });
        }
        self.change(item, Failed, patch).await
    }
}

pub(crate) fn require_recovery(recovered: bool) -> Result<(), BackupError> {
    if recovered {
        Ok(())
    } else {
        Err(BackupError::RecoveryRequired)
    }
}

pub(crate) fn temp_object(device_id: Uuid, path: &RemotePath) -> Option<OwnedRemoteObject> {
    let id = path
        .file_name()
        .as_str()
        .strip_suffix(".part")?
        .parse::<Uuid>()
        .ok()?;
    let object = OwnedRemoteObject::temp(device_id, id);
    (object.path() == path).then_some(object)
}

/// A remote name to try for an item, with the facts to record if it is free.
pub(crate) struct Name {
    path: RemotePath,
    index: u32,
    /// Set when suffixes must count from a new original name.
    original: Option<RemotePath>,
}

impl Name {
    pub(crate) fn apply(self, patch: &mut TransitionPatch) {
        patch.remote_path = Some(self.path);
        patch.conflict_index = Some(self.index);
        patch.original_remote_path = self.original;
    }
}

/// Records a new source version under the first free name.
fn insert_new(
    store: &mut Store,
    item: &NewItem,
    hash: ContentHash,
    original: &RemotePath,
    obligation: Option<&ItemRecord>,
) -> Result<Option<ItemId>, StoreError> {
    let mut patch = TransitionPatch::new(item.created_at);
    patch.local_sha256 = Some(hash);
    patch.rescan_failures = obligation.map(|record| record.rescan_failures);
    // iOS gives the extra files of every edited photo the same name, so a
    // folder can run out of suffixes. A name of its own always fits.
    let mut names = suffixed_names(original, 0, true);
    if let Some(unique) = unique_path(original, &item.source_kind, &item.source_id, hash) {
        names.extend(suffixed_names(&unique, 0, true));
    }
    for name in names {
        name.apply(&mut patch);
        match store.insert_planned(item, &patch, obligation) {
            Ok(record) => return Ok(Some(record.id)),
            Err(StoreError::RemotePathConflict) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

fn suffixed_names(original: &RemotePath, first: u32, renamed: bool) -> Vec<Name> {
    (first..=MAX_CONFLICTS)
        .filter_map(|index| {
            Some(Name {
                path: conflict_path(original, index)?,
                index,
                original: renamed.then(|| original.clone()),
            })
        })
        .collect()
}

/// Names for a failed or cancelled item: its own and the suffixes after it, then
/// one no other source shares. An item that failed because it ran out of names
/// goes straight to that one, since the free-looking names hold other files.
pub(crate) fn retry_names(item: &ItemRecord) -> Vec<Name> {
    let Some(original) = item
        .original_remote_path
        .as_ref()
        .or(item.remote_path.as_ref())
    else {
        return Vec::new();
    };
    let mut names = if item.last_error_kind == Some(ErrorKind::Conflict) {
        Vec::new()
    } else {
        suffixed_names(original, item.conflict_index, false)
    };
    if let Some(unique) = item
        .local_sha256
        .and_then(|hash| unique_path(original, &item.source_kind, &item.source_id, hash))
    {
        names.extend(suffixed_names(&unique, 0, true));
    }
    names
}

/// The file name of a source the app copied into its own directory under `copies`.
fn copied_name<'a>(source_id: &'a str, copies: &Path) -> Option<&'a str> {
    let (root, name) = split_file_source(source_id)?;
    (Path::new(root).parent() == Some(copies)).then_some(name)
}

/// Whether two items are private copies the app made of one file.
pub(crate) fn same_file(first: &ItemRecord, second: &ItemRecord, copies: &Path) -> bool {
    let name = copied_name(&first.source_id, copies);
    name.is_some()
        && name == copied_name(&second.source_id, copies)
        && first.local_sha256 == second.local_sha256
}

/// Whether one of `others` is another private copy of the same file that covers `item`.
pub(crate) fn has_twin(item: &ItemRecord, others: &[ItemRecord], copies: &Path) -> bool {
    others
        .iter()
        .any(|other| other.stands_in_for(item) && same_file(item, other, copies))
}

/// A name no other source or version shares: the original stem plus a short
/// digest of the source and its content.
fn unique_path(
    original: &RemotePath,
    source_kind: &str,
    source_id: &str,
    hash: ContentHash,
) -> Option<RemotePath> {
    let mut digest = StreamingHasher::new();
    for part in [source_kind, source_id, &hash.to_string()] {
        digest.update(part.as_bytes());
        digest.update(b"\0");
    }
    let digest = digest.finalize().0.to_string();
    let tag = &digest[..16];
    let name = original.file_name().as_str();
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 16 => (stem, format!(".{ext}")),
        _ => (name, String::new()),
    };
    // Leave room for a conflict suffix as well.
    let stem = &stem[..stem.floor_char_boundary(200)];
    let segment = PathSegment::parse(&format!("{stem}-{tag}{ext}")).ok()?;
    match original.parent() {
        Some(parent) => parent.join(&segment).ok(),
        None => RemotePath::parse(segment.as_str()).ok(),
    }
}

pub(crate) fn conflict_path(original: &RemotePath, index: u32) -> Option<RemotePath> {
    if index == 0 {
        return Some(original.clone());
    }
    let n = index + 1;
    if let Ok(path) = original.with_conflict_suffix(n) {
        return Some(path);
    }
    // A valid source can already use the full segment or path budget. Leave
    // room for the suffix by shortening the stem at a UTF-8 boundary.
    let name = original.file_name().as_str();
    let prefix_bytes = original.to_string().len() - name.len();
    let budget = 255
        .min(4096 - prefix_bytes)
        .checked_sub(format!(" ({n})").len())?;
    let shorter = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() + 1 < budget => {
            let end = stem.floor_char_boundary(budget - ext.len() - 1);
            if end == 0 {
                return None;
            }
            format!("{}.{ext}", &stem[..end])
        }
        _ => name[..name.floor_char_boundary(budget)]
            .trim_end_matches(['.', ' '])
            .to_owned(),
    };
    let segment = PathSegment::parse(&shorter).ok()?;
    let shortened = match original.parent() {
        Some(parent) => parent.join(&segment),
        None => RemotePath::parse(&shorter),
    }
    .ok()?;
    shortened.with_conflict_suffix(n).ok()
}

pub(crate) fn error_patch(now: OffsetDateTime, kind: ErrorKind) -> TransitionPatch {
    let mut patch = TransitionPatch::new(now);
    patch.last_error_kind = Some(kind);
    // Persist only application-authored text, including for IO and transport errors.
    patch.last_error_message = Some(SanitizedErrorMessage::from_safe_text(match kind {
        ErrorKind::AuthRequired => "Authentication required",
        ErrorKind::StorageFull => "Storage is full",
        ErrorKind::Forbidden => "Access forbidden",
        ErrorKind::Transient => "Backup operation interrupted",
        ErrorKind::Conflict => "Backup destination conflict",
        ErrorKind::Integrity => "Remote content failed verification",
        ErrorKind::SourceChanged => "The source changed during backup",
        ErrorKind::Cancelled => "Backup interrupted by cancellation",
        _ => "Backup operation failed",
    }));
    patch
}

pub(crate) fn required_path(item: &ItemRecord) -> Result<&RemotePath, BackupError> {
    item.remote_path.as_ref().ok_or(BackupError::InvalidRecord)
}
