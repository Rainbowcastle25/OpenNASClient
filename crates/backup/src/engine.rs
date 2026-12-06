use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex as BlockingMutex},
};

use futures_util::future::join_all;
use opennas_core::{
    Clock, ErrorKind, JitterRng, PathSegment, RemotePath, RetryPolicy, hash_reader,
    state::BackupState::{self, *},
};
use opennas_protocol::{OwnedRemoteObject, Transport};
use opennas_storage::{
    ItemRecord, NewItem, SanitizedErrorMessage, Store, StoreError, TransitionPatch,
};
use time::OffsetDateTime;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::{
    BackupError, CancellationToken, ItemId, RecoveryReport, RunSummary, StatusSnapshot, blocking,
    local::{CHUNK_SIZE, LocalSource, SourceFacts},
};

pub(crate) const MAX_CONFLICTS: u32 = 100;
pub(crate) const MAX_ATTEMPTS: u32 = 8;
pub(crate) const LIST_LIMIT: usize = 10_000;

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
    pub(crate) clock: C,
    pub(crate) retry: RetryPolicy<J>,
    config: EngineConfig,
    // Recovery, scheduling, and temp sweeping share one lifecycle. An engine
    // instance is the in-process coordinator for its store and remote temp namespace.
    pub(crate) lifecycle: Mutex<bool>,
    active: BlockingMutex<HashMap<ItemId, CancellationToken>>,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub fn new(store: Store, transport: T, clock: C, jitter: J, mut config: EngineConfig) -> Self {
        config.concurrency = config.concurrency.clamp(1, 8);
        Self {
            store: Arc::new(BlockingMutex::new(store)),
            transport,
            clock,
            retry: RetryPolicy::new(jitter),
            config,
            lifecycle: Mutex::new(false),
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
        let (id, from, job) = (item.id, item.state, item.external_job_id.clone());
        self.db(move |store| store.transition_guarded(id, from, to, patch, job.as_deref()))
            .await
    }

    pub async fn recover(&self) -> Result<RecoveryReport, BackupError> {
        let mut recovered = self.lifecycle.lock().await;
        if *recovered {
            return Ok(RecoveryReport::default());
        }
        let now = self.clock.now();
        let report = self.db(move |store| store.recover_after_crash(now)).await?;
        for path in &report.temp_paths {
            if let Err(error) = self.clean_temp(Some(path)).await {
                tracing::warn!(kind = ?error.kind(), "Could not clean a recovered upload temp");
            }
        }
        *recovered = true;
        Ok(report)
    }

    pub async fn enqueue_file(
        &self,
        source_root: &Path,
        rel: &Path,
    ) -> Result<ItemId, BackupError> {
        let (root, rel) = (source_root.to_owned(), rel.to_owned());
        let source = blocking(move || LocalSource::new(&root, rel)).await?;
        self.enqueue_source(source).await
    }

    pub(crate) async fn enqueue_source(&self, source: LocalSource) -> Result<ItemId, BackupError> {
        let short = self.config.device_id.simple().to_string();
        let device = PathSegment::parse(&format!("{}-{}", self.config.device_label, &short[..8]))?;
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
                    source_size: facts.size,
                    source_mtime: facts.mtime,
                    created_at: now,
                },
                hash,
            ))
        })
        .await?;
        self.db(move |store| {
            if let Some(existing) =
                store.find_by_source(&item.source_kind, &item.source_id, hash)?
            {
                return Ok(Some(existing.id));
            }
            let mut patch = TransitionPatch::new(now);
            patch.local_sha256 = Some(hash);
            patch.original_remote_path = Some(original.clone());
            for index in 0..=MAX_CONFLICTS {
                let Some(path) = conflict_path(&original, index) else {
                    break;
                };
                patch.remote_path = Some(path);
                patch.conflict_index = Some(index);
                match store.insert_planned(&item, &patch) {
                    Ok(record) => return Ok(Some(record.id)),
                    Err(StoreError::RemotePathConflict) => {}
                    Err(StoreError::DuplicateItem) => {
                        if let Some(existing) =
                            store.find_by_source(&item.source_kind, &item.source_id, hash)?
                        {
                            return Ok(Some(existing.id));
                        }
                        return Err(StoreError::DuplicateItem);
                    }
                    Err(error) => return Err(error),
                }
            }
            Ok(None)
        })
        .await?
        .ok_or(BackupError::ConflictLimit)
    }

    pub async fn status(&self) -> Result<StatusSnapshot, BackupError> {
        self.db(|store| {
            Ok(StatusSnapshot {
                counts_by_state: store.counts_by_state()?,
                paused_reason: store.paused_reason()?,
            })
        })
        .await
    }

    pub async fn resume(&self) -> Result<(), BackupError> {
        let _guard = self.lifecycle.lock().await;
        self.db(|store| store.set_paused_reason(None)).await
    }

    pub async fn run_until_idle(
        &self,
        cancel: CancellationToken,
    ) -> Result<RunSummary, BackupError> {
        let recovered = self.lifecycle.lock().await;
        require_recovery(*recovered)?;
        let mut summary = RunSummary::default();
        while !cancel.is_cancelled() && !self.paused().await? {
            self.requeue_ready(&cancel, &mut summary).await?;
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
        self.drain_verification(&cancel, &mut summary).await?;
        Ok(summary)
    }

    pub async fn cancel_item(&self, id: ItemId) -> Result<(), BackupError> {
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
        let dir = RemotePath::parse(".opennas/tmp")?;
        if self.transport.stat(&dir).await?.is_none() {
            return Ok(0);
        }
        let mut removed = 0;
        for entry in self.transport.list(&dir, LIST_LIMIT).await?.entries {
            if entry.is_dir
                || entry.path.parent().as_ref() != Some(&dir)
                || temp_object(&entry.path).is_none()
            {
                continue;
            }
            let path = entry.path.clone();
            if !self.db(move |store| store.temp_is_live(&path)).await? {
                self.clean_temp(Some(&entry.path)).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub(crate) async fn clean_temp(&self, path: Option<&RemotePath>) -> Result<(), BackupError> {
        if let Some(path) = path {
            let object = temp_object(path).ok_or(BackupError::InvalidRecord)?;
            self.transport.delete_owned(object).await?;
        }
        Ok(())
    }

    pub(crate) async fn cleanup_best_effort(&self, item: &ItemRecord) {
        if let Err(error) = self.clean_temp(item.temp_path.as_ref()).await {
            tracing::warn!(item_id = %item.id, kind = ?error.kind(), "Could not clean the upload temp");
        }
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
        let cleanup = tokio::select! {
            biased;
            () = cancel.cancelled() => return Ok(None),
            cleanup = self.clean_temp(item.temp_path.as_ref()) => cleanup,
        };
        if let Err(error) = cleanup {
            let kind = error.kind();
            if kind.pauses_queue() {
                self.db(move |store| store.set_paused_reason(Some(kind)))
                    .await?;
                return Ok(None);
            }
            return Err(error);
        }
        if item.last_error_kind.is_some_and(ErrorKind::is_retryable)
            && item.attempt.saturating_add(1) >= MAX_ATTEMPTS
        {
            self.fail(item, item.last_error_kind.unwrap_or(ErrorKind::Transient))
                .await?;
            return Ok(Some(Failed));
        }
        Ok(None)
    }

    pub(crate) async fn requeue(
        &self,
        item: &ItemRecord,
        advance: bool,
    ) -> Result<BackupState, BackupError> {
        let original = item
            .original_remote_path
            .clone()
            .or_else(|| item.remote_path.clone())
            .ok_or(BackupError::InvalidRecord)?;
        let mut patch = TransitionPatch::new(self.clock.now());
        if advance {
            patch.last_error_kind = Some(ErrorKind::Conflict);
        }
        let first = item.conflict_index + u32::from(advance);
        let (id, state, job) = (item.id, item.state, item.external_job_id.clone());
        let result = self
            .db(move |store| {
                for index in first..=MAX_CONFLICTS {
                    let Some(path) = conflict_path(&original, index) else {
                        break;
                    };
                    patch.remote_path = Some(path);
                    patch.conflict_index = Some(index);
                    match store.transition_guarded(id, state, Queued, patch.clone(), job.as_deref())
                    {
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
        self.fail(item, ErrorKind::Conflict).await?;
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

    pub(crate) async fn fail(&self, item: &ItemRecord, kind: ErrorKind) -> Result<(), BackupError> {
        let patch = error_patch(self.clock.now(), kind);
        self.change(item, Failed, patch).await?;
        Ok(())
    }
}

pub(crate) fn require_recovery(recovered: bool) -> Result<(), BackupError> {
    if recovered {
        Ok(())
    } else {
        Err(BackupError::RecoveryRequired)
    }
}

pub(crate) fn temp_object(path: &RemotePath) -> Option<OwnedRemoteObject> {
    let id = path
        .file_name()
        .as_str()
        .strip_suffix(".part")?
        .parse::<Uuid>()
        .ok()?;
    let object = OwnedRemoteObject::temp(id);
    (object.path() == path).then_some(object)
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
