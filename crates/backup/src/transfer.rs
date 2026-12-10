use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use opennas_core::{
    Clock, ContentHash, ErrorKind, JitterRng, RemotePath, StreamingHasher,
    state::BackupState::{self, *},
};
use opennas_protocol::{
    ByteStream, MoveOutcome, OwnedRemoteObject, PutCondition, RemoteEntry, Transport,
    TransportError, parse_etag,
};
use opennas_storage::{ItemRecord, StoreError, TransitionPatch};
use time::Duration;
use tokio_util::io::ReaderStream;

use crate::{
    BackupError, CancellationToken, Engine, RunSummary, blocking,
    engine::{MAX_ATTEMPTS, error_patch, required_path, temp_object},
    local::{CHUNK_SIZE, LocalSource, SourceFacts},
};

enum TransferOutcome {
    Uploaded {
        etag: Option<String>,
        final_etag: Option<String>,
    },
    Duplicate(RemoteEntry),
    Conflict,
}

pub(crate) enum Destination {
    Vacant,
    Equal(RemoteEntry),
    Occupied,
}

enum Readback {
    Match(ContentHash),
    Different(RemoteEntry),
    Replaced,
    Missing,
}

impl<T: Transport, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub(crate) async fn run_claim(
        &self,
        item: ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<BackupState, BackupError> {
        let explicit = self.item_cancellation(item.id)?;
        let result = async {
            tokio::select! {
                biased;
                () = explicit.cancelled() => {
                    self.mark_cancelled(&item).await?;
                    Ok(Cancelled)
                },
                () = cancel.cancelled() => self.transfer_error(&item, ErrorKind::Cancelled).await,
                outcome = self.upload(&item) => match outcome {
                    Ok(TransferOutcome::Uploaded { etag, final_etag }) => {
                        let mut patch = TransitionPatch::new(self.clock.now());
                        patch.etag = etag;
                        patch.final_etag = final_etag;
                        self.change(&item, Uploaded, patch).await?;
                        Ok(Uploaded)
                    }
                    Ok(TransferOutcome::Duplicate(entry)) => {
                        self.accept_duplicate(&item, entry.etag).await
                    }
                    Ok(TransferOutcome::Conflict) => self.transfer_error(&item, ErrorKind::Conflict).await,
                    Err(BackupError::SourceChanged) => {
                        let failed = self.fail(&item, ErrorKind::SourceChanged).await?;
                        self.clean_after_failure(&failed).await?;
                        Ok(Failed)
                    }
                    Err(error) => self.transfer_error(&item, error.kind()).await,
                },
            }
        }
        .await;
        self.forget_cancellation(item.id)?;
        result
    }

    async fn upload(&self, item: &ItemRecord) -> Result<TransferOutcome, BackupError> {
        let path = required_path(item)?;
        let expected = item.local_sha256.ok_or(BackupError::InvalidRecord)?;
        let temp = item.temp_path.as_ref().ok_or(BackupError::InvalidRecord)?;
        let expected_facts = SourceFacts {
            size: item.source_size,
            mtime: item.source_mtime,
        };
        let source = LocalSource::from_id(&item.source_id)?;
        let file = blocking(move || open_unchanged(&source, expected_facts)).await?;

        match self.destination(item).await? {
            Destination::Vacant => {}
            Destination::Equal(entry) => return Ok(TransferOutcome::Duplicate(entry)),
            Destination::Occupied => return Ok(TransferOutcome::Conflict),
        }
        let temp_dir = temp.parent().ok_or(BackupError::InvalidRecord)?;
        let final_dir = path.parent().ok_or(BackupError::InvalidRecord)?;
        self.transport.ensure_dir_all(&temp_dir).await?;
        self.transport.ensure_dir_all(&final_dir).await?;

        let source = LocalSource::from_id(&item.source_id)?;
        let file_facts = SourceFacts::read(&file)?;
        if file_facts != expected_facts {
            return Err(BackupError::SourceChanged);
        }
        let hash = Arc::new(Mutex::new(StreamingHasher::new()));
        let body_hash = Arc::clone(&hash);
        let body = ReaderStream::with_capacity(tokio::fs::File::from_std(file), CHUNK_SIZE).map(
            move |chunk| {
                let chunk = chunk.map_err(|_| TransportError::source_read())?;
                body_hash
                    .lock()
                    .map_err(|_| TransportError::source_read())?
                    .update(&chunk);
                Ok(chunk)
            },
        );
        let put = self
            .transport
            .put_stream(
                temp,
                Box::pin(body),
                item.source_size,
                PutCondition::IfNoneMatch,
            )
            .await;
        if let Some(etag) = put
            .as_ref()
            .ok()
            .and_then(|outcome| outcome.etag.as_deref())
            .and_then(strong_etag)
        {
            let snapshot = item.clone();
            let now = self.clock.now();
            self.db(move |store| store.record_temp_etag(&snapshot, now, &etag))
                .await?;
        }
        // A rejected request can stop consuming its body. Give its status precedence
        // unless the local source itself changed.
        blocking(move || open_unchanged(&source, expected_facts)).await?;
        let etag = put?.etag;
        let observed =
            std::mem::take(&mut *hash.lock().map_err(|_| BackupError::BlockingTask)?).finalize();
        if observed != (expected, item.source_size) {
            return Err(BackupError::SourceChanged);
        }

        let snapshot = item.clone();
        let now = self.clock.now();
        self.db(move |store| store.mark_final_write(&snapshot, now))
            .await?;
        match self.transport.move_no_overwrite(temp, path).await? {
            MoveOutcome::Moved => Ok(TransferOutcome::Uploaded {
                etag,
                final_etag: self.capture_final_etag(path).await,
            }),
            MoveOutcome::DestinationExists => match self.destination(item).await? {
                Destination::Equal(entry) => Ok(TransferOutcome::Duplicate(entry)),
                Destination::Vacant | Destination::Occupied => Ok(TransferOutcome::Conflict),
            },
        }
    }

    async fn capture_final_etag(&self, path: &RemotePath) -> Option<String> {
        match self.transport.stat(path).await {
            Ok(Some(entry)) if !entry.is_dir => entry.etag.as_deref().and_then(strong_etag),
            Ok(_) => None,
            Err(error) => {
                tracing::debug!(kind = ?error.kind, "Could not capture the final write validator");
                None
            }
        }
    }

    pub(crate) async fn destination(&self, item: &ItemRecord) -> Result<Destination, BackupError> {
        let Some(entry) = self.transport.stat(required_path(item)?).await? else {
            return Ok(Destination::Vacant);
        };
        if entry.is_dir {
            return Ok(Destination::Occupied);
        }
        let (observed, body) = match self.transport.get_entry_stream(&entry).await {
            Err(error) if error.status == Some(404) => return Ok(Destination::Vacant),
            result => result?,
        };
        let hash = hash_body(body, item.source_size).await?;
        if hash.is_some() && hash == item.local_sha256 {
            Ok(Destination::Equal(observed))
        } else {
            Ok(Destination::Occupied)
        }
    }

    pub(crate) async fn accept_duplicate(
        &self,
        item: &ItemRecord,
        etag: Option<String>,
    ) -> Result<BackupState, BackupError> {
        let item = item.clone();
        let now = self.clock.now();
        Ok(self
            .db(move |store| store.accept_duplicate(&item, now, etag))
            .await?
            .state)
    }

    pub(crate) async fn transfer_error(
        &self,
        item: &ItemRecord,
        kind: ErrorKind,
    ) -> Result<BackupState, BackupError> {
        let final_write_pending = kind == ErrorKind::Transient
            && item.attempt.saturating_add(1) >= MAX_ATTEMPTS
            && self.item(item.id).await?.final_write_pending;
        let patch = self.transfer_error_patch(item, kind, final_write_pending);
        if patch.next_attempt_at.is_some() {
            let interrupted = self.change(item, Interrupted, patch).await?;
            if kind.pauses_queue() {
                self.clean_after_failure(&interrupted).await?;
            }
            Ok(Interrupted)
        } else {
            let failed = self.change(item, Failed, patch).await?;
            self.clean_after_failure(&failed).await?;
            Ok(Failed)
        }
    }

    pub(crate) async fn drain_verification(
        &self,
        cancel: &CancellationToken,
        summary: &mut RunSummary,
    ) -> Result<(), BackupError> {
        while !cancel.is_cancelled() && !self.db(|store| store.paused_reason()).await?.is_some() {
            let now = self.clock.now();
            let items = self
                .db(move |store| {
                    let mut ready = store.ready_items(Verifying, now, 1)?;
                    if ready.is_empty() {
                        ready = store.ready_items(Uploaded, now, 1)?;
                    }
                    Ok(ready)
                })
                .await?;
            let Some(mut item) = items.into_iter().next() else {
                break;
            };
            if item.state == Uploaded {
                let patch = TransitionPatch::new(self.clock.now());
                match self.change(&item, Verifying, patch).await {
                    Ok(claimed) => item = claimed,
                    Err(BackupError::Store(StoreError::Conflict { .. })) => continue,
                    Err(error) => return Err(error),
                }
            }
            match self.verify(&item, cancel).await? {
                Verified => summary.verified += 1,
                Failed => summary.failed += 1,
                _ => {}
            }
        }
        Ok(())
    }

    async fn verify(
        &self,
        item: &ItemRecord,
        cancel: &CancellationToken,
    ) -> Result<BackupState, BackupError> {
        let readback = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(BackupError::Cancelled),
            outcome = self.readback(item) => outcome,
        };
        match readback {
            Ok(Readback::Match(hash)) => {
                let mut patch = TransitionPatch::new(self.clock.now());
                patch.verified_sha256 = Some(hash);
                Ok(self.change(item, Verified, patch).await?.state)
            }
            Ok(Readback::Different(entry)) if item.owned_remote => {
                if item.final_etag.is_none() {
                    return self.orphan_corrupt(item).await;
                }
                self.quarantine_and_retry(item, entry).await
            }
            Ok(Readback::Replaced) if item.owned_remote => self.orphan_corrupt(item).await,
            Ok(Readback::Missing) if item.owned_remote => self.settle_quarantine(item, false).await,
            Ok(Readback::Missing | Readback::Replaced | Readback::Different(_)) => {
                self.requeue(item, true).await
            }
            Err(error) => self.verification_error(item, error.kind()).await,
        }
    }

    async fn readback(&self, item: &ItemRecord) -> Result<Readback, BackupError> {
        let Some(entry) = self.transport.stat(required_path(item)?).await? else {
            return Ok(Readback::Missing);
        };
        if entry.is_dir {
            return Ok(Readback::Replaced);
        }
        let (entry, body) = match self.transport.get_entry_stream(&entry).await {
            Err(error) if error.status == Some(404) => return Ok(Readback::Missing),
            result => result?,
        };
        if let Some(hash) = hash_body(body, item.source_size).await?
            && Some(hash) == item.local_sha256
        {
            return Ok(Readback::Match(hash));
        }
        Ok(Readback::Different(entry))
    }

    async fn quarantine_and_retry(
        &self,
        item: &ItemRecord,
        entry: RemoteEntry,
    ) -> Result<BackupState, BackupError> {
        let path = required_path(item)?;
        // The readback entry supplies the exact href. Only the write-time validator
        // can authorize a MOVE, even if the readback reports a different ETag.
        let final_etag = item
            .final_etag
            .as_deref()
            .ok_or(BackupError::InvalidRecord)?;
        let transfer = item
            .temp_path
            .as_ref()
            .and_then(|path| temp_object(self.device_id, path))
            .and_then(|object| {
                object
                    .path()
                    .file_name()
                    .as_str()
                    .strip_suffix(".part")?
                    .parse()
                    .ok()
            })
            .unwrap_or(item.id);
        let owned = OwnedRemoteObject::from_owned_record(path.clone(), transfer, item.owned_remote)
            .ok_or(BackupError::InvalidRecord)?;
        let dir = RemotePath::parse(".opennas/quarantine")?;
        let current = if item.quarantine_intent_path.is_some() {
            item.clone()
        } else {
            let prefix = if item.temp_path.is_some() {
                format!("{transfer}-")
            } else {
                format!("{transfer}-{}-", item.attempt)
            };
            let name = path.file_name().as_str();
            let end = name.floor_char_boundary(255 - prefix.len());
            let name = name[..end].trim_end_matches(['.', ' ']);
            let destination = RemotePath::parse(&format!("{dir}/{prefix}{name}"))?;
            if let Err(error) = self.transport.ensure_dir_all(&dir).await {
                return self.verification_error(item, error.kind).await;
            }
            let snapshot = item.clone();
            let now = self.clock.now();
            self.db(move |store| store.persist_quarantine_intent(&snapshot, now, &destination))
                .await?
        };
        let destination = current
            .quarantine_intent_path
            .as_ref()
            .ok_or(BackupError::InvalidRecord)?;
        self.ensure_lease().await?;
        match self
            .transport
            .quarantine_owned(owned, &entry, final_etag, destination)
            .await
        {
            Ok(MoveOutcome::Moved) => self.settle_quarantine(&current, true).await,
            Ok(MoveOutcome::DestinationExists) => self.orphan_corrupt(&current).await,
            Err(error) if error.status == Some(404) => {
                self.settle_quarantine(&current, false).await
            }
            Err(error) => self.verification_error(&current, error.kind).await,
        }
    }

    async fn orphan_corrupt(&self, item: &ItemRecord) -> Result<BackupState, BackupError> {
        self.finish_integrity_attempt(item, Some(required_path(item)?.clone()))
            .await
    }

    async fn settle_quarantine(
        &self,
        item: &ItemRecord,
        moved: bool,
    ) -> Result<BackupState, BackupError> {
        if let Some(path) = item.quarantine_intent_path.as_ref()
            && item.quarantine_path.as_ref() != Some(path)
        {
            let retain = match self.should_retain_quarantine(item, path, moved).await {
                Ok(retain) => retain,
                Err(error) => return self.verification_error(item, error.kind()).await,
            };
            if retain {
                let snapshot = item.clone();
                let path = path.clone();
                let now = self.clock.now();
                self.db(move |store| store.retain_quarantine(&snapshot, now, &path))
                    .await?;
            }
        }
        self.finish_integrity_attempt(item, None).await
    }

    async fn should_retain_quarantine(
        &self,
        item: &ItemRecord,
        path: &RemotePath,
        moved: bool,
    ) -> Result<bool, BackupError> {
        if moved && item.quarantine_path.is_none() {
            return Ok(true);
        }
        // Check the destination after an ambiguous MOVE. A later quarantine can
        // replace the retained path only if its bytes match the local version.
        let Some(entry) = self
            .transport
            .stat(path)
            .await?
            .filter(|entry| !entry.is_dir)
        else {
            return Ok(false);
        };
        if item.quarantine_path.is_none() {
            return Ok(true);
        }
        let (_, body) = match self.transport.get_entry_stream(&entry).await {
            Err(error) if error.status == Some(404) => return Ok(false),
            result => result?,
        };
        let hash = hash_body(body, item.source_size).await?;
        Ok(hash.is_some() && hash == item.local_sha256)
    }

    async fn finish_integrity_attempt(
        &self,
        item: &ItemRecord,
        orphaned_path: Option<RemotePath>,
    ) -> Result<BackupState, BackupError> {
        let mut patch = error_patch(self.clock.now(), ErrorKind::Integrity);
        patch.charge_integrity_attempt = item.quarantine_intent_path.is_none();
        let attempt = item
            .attempt
            .saturating_add(u32::from(patch.charge_integrity_attempt));
        let advance = orphaned_path.is_some();
        patch.orphaned_corrupt_path = orphaned_path;
        if attempt >= MAX_ATTEMPTS {
            return Ok(self.change(item, Failed, patch).await?.state);
        }
        self.requeue_with_patch(item, advance, patch).await
    }

    async fn verification_error(
        &self,
        item: &ItemRecord,
        kind: ErrorKind,
    ) -> Result<BackupState, BackupError> {
        let now = self.clock.now();
        let mut patch = error_patch(now, kind);
        let delay = match kind {
            ErrorKind::Cancelled | ErrorKind::AuthRequired | ErrorKind::StorageFull => {
                Some(Duration::ZERO)
            }
            ErrorKind::Transient
                if item.quarantine_intent_path.is_some()
                    || item.attempt.saturating_add(1) < MAX_ATTEMPTS =>
            {
                self.retry
                    .next_delay(item.attempt.min(MAX_ATTEMPTS - 1))
                    .and_then(|delay| Duration::try_from(delay).ok())
            }
            _ => None,
        };
        if let Some(delay) = delay {
            patch.next_attempt_at = Some(now + delay);
            Ok(self.change(item, Uploaded, patch).await?.state)
        } else {
            self.fail(item, kind).await?;
            Ok(Failed)
        }
    }
}

fn open_unchanged(
    source: &LocalSource,
    expected: SourceFacts,
) -> Result<std::fs::File, BackupError> {
    match source.open() {
        Ok((file, actual)) if actual == expected => Ok(file),
        Ok(_)
        | Err(BackupError::Local(
            std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput,
        )) => Err(BackupError::SourceChanged),
        Err(error) => Err(error),
    }
}

fn strong_etag(etag: &str) -> Option<String> {
    (etag.len() <= 1024)
        .then(|| parse_etag(etag))
        .flatten()
        .filter(|tag| !tag.starts_with("W/"))
}

async fn hash_body(mut body: ByteStream, max: u64) -> Result<Option<ContentHash>, BackupError> {
    let mut hasher = StreamingHasher::new();
    let mut remaining = max;
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        let Some(left) = remaining.checked_sub(chunk.len() as u64) else {
            return Ok(None);
        };
        remaining = left;
        hasher.update(&chunk);
    }
    Ok(Some(hasher.finalize().0))
}

impl<T, C: Clock, J: JitterRng> Engine<T, C, J> {
    pub(crate) fn transfer_error_patch(
        &self,
        item: &ItemRecord,
        kind: ErrorKind,
        final_write_pending: bool,
    ) -> TransitionPatch {
        let now = self.clock.now();
        let mut patch = error_patch(now, kind);
        let delay = match kind {
            ErrorKind::AuthRequired | ErrorKind::StorageFull | ErrorKind::Cancelled => {
                Some(Duration::ZERO)
            }
            ErrorKind::Conflict if item.conflict_index < crate::engine::MAX_CONFLICTS => {
                Some(Duration::ZERO)
            }
            ErrorKind::Transient
                if item.attempt.saturating_add(1) >= MAX_ATTEMPTS && final_write_pending =>
            {
                Some(Duration::ZERO)
            }
            ErrorKind::Transient if item.attempt.saturating_add(1) < MAX_ATTEMPTS => self
                .retry
                .next_delay(item.attempt)
                .and_then(|delay| Duration::try_from(delay).ok()),
            _ => None,
        };
        patch.next_attempt_at = delay.map(|delay| now + delay);
        patch
    }
}
