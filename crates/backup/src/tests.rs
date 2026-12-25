#![allow(clippy::unwrap_used)]

use std::{collections::HashMap, fs, path::Path, sync::Arc};

use bytes::Bytes;
use opennas_core::{
    Clock, ErrorKind, ManualClock, RemotePath, ServerConfig, SystemClock, TrustConfig, ZeroJitter,
    hash_reader, state::BackupState::*,
};
use opennas_protocol::{OwnedRemoteObject, Transport};
use opennas_storage::{ClaimExecutor, Companion, Executor, Store, StoreError};
use tempfile::{TempDir, tempdir};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    AddedFile, BackupError, CancellationToken, EarlierAccounts, Engine, EngineConfig,
    ExternalReporter, ItemId, PrehashedAsset, RestoreRequest, RestoreSelection, SameCompanion,
    Unfinished, same_companion,
    testing::{FakeTransport, Fault, Gate, Operation},
};

type TestEngine = Engine<FakeTransport, ManualClock, ZeroJitter>;
const ORIGINAL: &[u8] = b"original bytes";
const DIFFERENT: &[u8] = b"modified bytes";

#[tokio::test]
async fn prehashed_assets_share_planning_and_are_reserved_for_the_external_executor() {
    let f = Fixture::new().await;
    let hash = hash_reader(ORIGINAL, 256).unwrap().0;
    let enqueue = |kind: &str, id: &str, name: &'static str| {
        f.engine.enqueue_prehashed(
            PrehashedAsset {
                source_kind: kind.into(),
                source_id: id.into(),
                source_locator: None,
                size: ORIGINAL.len() as u64,
                mtime: f.engine.clock.now(),
                hash,
            },
            name,
        )
    };
    let first = enqueue("photo", "asset-1", "image.jpg").await.unwrap();
    assert_eq!(
        enqueue("photo", "asset-1", "new-hint.jpg").await.unwrap(),
        first
    );
    let second = enqueue("photo", "asset-2", "image.jpg").await.unwrap();
    assert_eq!(
        f.path(first).await.to_string(),
        "test-00000000/Photos/1970/01/image.jpg"
    );
    assert_eq!(
        f.path(second).await.to_string(),
        "test-00000000/Photos/1970/01/image (2).jpg"
    );
    for result in [
        enqueue("file", "asset", "image.jpg").await,
        enqueue("photo", "", "image.jpg").await,
        enqueue("photo", "asset", "../image.jpg").await,
    ] {
        assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidInput);
    }
    f.run().await;
    assert_eq!(f.engine.item(first).await.unwrap().state, Queued);
    assert!(f.dav.calls(Operation::Put).is_empty());
    let plan = f.engine.plan_external(first, "job").await.unwrap();
    assert_eq!(plan.transfer_id, first);
}

#[tokio::test]
async fn credential_free_reporting_fences_callbacks_and_defers_conflict_readback() {
    let db = tempdir().unwrap();
    let db_path = db.path().join("backup.sqlite");
    let dav = FakeTransport::default();
    let store = Store::open(&db_path).unwrap();
    let device_id = store.device_id();
    let engine = Engine::new(
        store,
        dav.clone(),
        SystemClock,
        ZeroJitter,
        EngineConfig {
            device_id,
            device_label: "iPhone".into(),
            ..EngineConfig::default()
        },
    );
    engine.start().await.unwrap();
    let id = engine
        .enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photo".into(),
                source_id: "asset".into(),
                source_locator: None,
                size: ORIGINAL.len() as u64,
                mtime: OffsetDateTime::UNIX_EPOCH,
                hash: hash_reader(ORIGINAL, 256).unwrap().0,
            },
            "asset.jpg",
        )
        .await
        .unwrap();
    let plan = engine.plan_external(id, "os-job").await.unwrap();
    let reporter = |label: &str| {
        ExternalReporter::new(
            Store::open(&db_path).unwrap(),
            ServerConfig {
                base_url: dav.base_url().clone(),
                trust: TrustConfig::SystemRoots,
                device_label: label.into(),
            },
        )
        .unwrap()
    };
    let reporter_for_other_destination = reporter("other");
    assert!(matches!(
        reporter_for_other_destination
            .mark_submitted("os-job", plan.claim_generation)
            .await,
        Err(BackupError::DestinationMismatch)
    ));
    let reporter = reporter("iPhone");
    assert!(
        reporter
            .mark_submitted("os-job", plan.claim_generation)
            .await
            .unwrap()
    );
    assert!(matches!(
        reporter_for_other_destination
            .report_external_outcome("os-job", plan.claim_generation, 201, None)
            .await,
        Err(BackupError::DestinationMismatch)
    ));
    reporter
        .report_external_outcome("os-job", plan.claim_generation + 1, 201, None)
        .await
        .unwrap();
    assert_eq!(engine.item(id).await.unwrap().state, Transferring);
    dav.seed_href(plan.url.path().into(), ORIGINAL);
    reporter
        .report_external_outcome("os-job", plan.claim_generation, 412, None)
        .await
        .unwrap();
    reporter
        .report_external_outcome(
            "os-job",
            plan.claim_generation,
            201,
            Some("\"stale\"".into()),
        )
        .await
        .unwrap();
    assert_eq!(engine.item(id).await.unwrap().state, Interrupted);
    assert!(dav.calls(Operation::Get).is_empty());
    assert!(matches!(
        engine
            .plan_external_with_conflict_readback(id, "new-job")
            .await,
        Err(BackupError::ItemUnavailable)
    ));
    let run = engine
        .verify_pending(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(run.verified, 1);
    let item = engine.item(id).await.unwrap();
    assert_eq!(
        (item.state, item.owned_remote, item.attempt),
        (Verified, false, 0)
    );
    assert_eq!(item.final_etag, None);

    let id = engine
        .enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photo".into(),
                source_id: "second-asset".into(),
                source_locator: None,
                size: ORIGINAL.len() as u64,
                mtime: OffsetDateTime::UNIX_EPOCH,
                hash: hash_reader(ORIGINAL, 256).unwrap().0,
            },
            "second.jpg",
        )
        .await
        .unwrap();
    let original = engine.plan_external(id, "conflicted-job").await.unwrap();
    assert!(
        engine
            .mark_submitted("conflicted-job", original.claim_generation)
            .await
            .unwrap()
    );
    dav.seed_href(original.url.path().into(), DIFFERENT);
    reporter
        .report_external_outcome("conflicted-job", original.claim_generation, 412, None)
        .await
        .unwrap();
    let retry = engine
        .plan_external_with_conflict_readback(id, "retry-job")
        .await
        .unwrap();
    assert!(retry.url.path().ends_with("/second%20(2).jpg"));
    assert_eq!(engine.item(id).await.unwrap().attempt, 0);
    let existing = RemotePath::from_href(dav.base_url(), original.url.as_str())
        .unwrap()
        .unwrap();
    assert_eq!(dav.bytes(&existing).as_deref(), Some(DIFFERENT));
}

#[tokio::test]
async fn r3_2_paused_cleanup_keeps_a_failed_delete_pending_with_backoff() {
    for reason in [ErrorKind::AuthRequired, ErrorKind::StorageFull] {
        let f = Fixture::new().await;
        let id = f.enqueue("photo.jpg", ORIGINAL).await;
        f.dav.inject(Operation::Move, 1, Fault::Error(reason));
        f.dav.inject(Operation::Delete, 1, Fault::Error(reason));
        f.run().await;
        let item = f.engine.item(id).await.unwrap();
        let temp = item.temp_path.unwrap();
        assert_eq!((item.state, item.attempt), (Interrupted, 0));
        assert_eq!(item.cleanup_failures, 1);
        assert_eq!(f.dav.calls(Operation::Delete).len(), 1);
        assert_eq!(f.dav.bytes(&temp).as_deref(), Some(ORIGINAL));
        assert_eq!(f.engine.status().await.unwrap().paused_reason, Some(reason));
        f.run().await;
        assert_eq!(f.dav.calls(Operation::Delete).len(), 1);
        f.engine.clock.advance(Duration::seconds(2));
        f.run().await;
        assert_eq!(f.dav.calls(Operation::Delete).len(), 2);
        assert_eq!(f.dav.bytes(&temp), None);
        assert_eq!(f.engine.item(id).await.unwrap().temp_path, None);
        assert_eq!(f.engine.status().await.unwrap().paused_reason, Some(reason));
        f.engine.resume().await.unwrap();
        f.run().await;
        let final_item = f.engine.item(id).await.unwrap();
        assert_eq!((final_item.state, final_item.attempt), (Verified, 0));
    }
}

struct Fixture {
    engine: Arc<TestEngine>,
    dav: FakeTransport,
    source: TempDir,
    database: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_transport(FakeTransport::default()).await
    }

    async fn with_transport(dav: FakeTransport) -> Self {
        let database = tempdir().unwrap();
        let engine = Arc::new(Engine::new(
            Store::open(database.path().join("state.sqlite")).unwrap(),
            dav.clone(),
            ManualClock::new(OffsetDateTime::UNIX_EPOCH),
            ZeroJitter,
            EngineConfig {
                device_id: Uuid::nil(),
                device_label: "test".into(),
                concurrency: 2,
            },
        ));
        engine.recover().await.unwrap();
        Self {
            engine,
            dav,
            source: tempdir().unwrap(),
            database,
        }
    }

    fn another_engine(&self) -> TestEngine {
        Engine::new(
            Store::open(self.database.path().join("state.sqlite")).unwrap(),
            self.dav.clone(),
            ManualClock::new(self.engine.clock.now()),
            ZeroJitter,
            EngineConfig {
                device_id: Uuid::nil(),
                device_label: "test".into(),
                concurrency: 2,
            },
        )
    }

    async fn enqueue(&self, file: &str, bytes: &[u8]) -> ItemId {
        let source = self.source.path().join(file);
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(source, bytes).unwrap();
        self.engine
            .enqueue_file(self.source.path(), Path::new(file))
            .await
            .unwrap()
    }

    async fn path(&self, id: ItemId) -> RemotePath {
        self.engine.item(id).await.unwrap().remote_path.unwrap()
    }

    async fn run(&self) {
        self.engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap();
    }

    fn start(&self, cancel: CancellationToken) -> tokio::task::JoinHandle<crate::RunSummary> {
        let engine = Arc::clone(&self.engine);
        tokio::spawn(async move { engine.run_until_idle(cancel).await.unwrap() })
    }

    async fn restore(
        &self,
        id: ItemId,
        dest: &TempDir,
    ) -> Result<crate::RestoreSummary, BackupError> {
        self.engine
            .restore(
                RestoreRequest {
                    selection: RestoreSelection::Items(vec![id]),
                    dest_root: dest.path().to_owned(),
                },
                CancellationToken::new(),
            )
            .await
    }
}

#[tokio::test]
async fn successful_move_remains_uploaded_until_readback_verifies() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Get, 1, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Verifying);
    assert!(item.owned_remote && item.uploaded_at.is_some());
    assert!(item.verified_sha256.is_none());
    assert_eq!(f.engine.status().await.unwrap().backed_up(), 0);
    gate.release();
    let result = run.await.unwrap();
    assert_eq!((result.uploaded, result.verified), (1, 1));
    assert_eq!(f.engine.status().await.unwrap().backed_up(), 1);
}

#[tokio::test]
async fn move_conflict_with_identical_bytes_verifies_as_unowned_and_cleans_temp() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav.inject(
        Operation::Move,
        1,
        Fault::OccupyDestination(Bytes::from_static(ORIGINAL)),
    );
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Verified);
    assert!(!item.owned_remote);
    assert_eq!(item.attempt, 0);
    assert!(item.temp_path.is_none());
    assert_eq!(f.dav.calls(Operation::Delete).len(), 1);
    assert_eq!(f.dav.calls(Operation::Get).len(), 2);
}

#[tokio::test]
async fn different_move_conflict_persists_suffix_before_retry_and_never_overwrites() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let original = f.path(id).await;
    f.dav.inject(
        Operation::Move,
        1,
        Fault::OccupyDestination(Bytes::from_static(DIFFERENT)),
    );
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 2, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    let expected = original.with_conflict_suffix(2).unwrap();
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Transferring);
    assert_eq!(item.remote_path.as_ref(), Some(&expected));
    assert_eq!((item.attempt, item.conflict_index), (0, 1));
    gate.release();
    run.await.unwrap();
    assert_eq!(f.dav.bytes(&original).unwrap(), DIFFERENT);
    assert_eq!(f.dav.bytes(&expected).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn finishes_after_exactly_one_hundred_conflict_suffixes() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo (2).jpg", ORIGINAL).await;
    let original = f.path(id).await;
    f.dav.seed(&original, DIFFERENT);
    for n in 2..=101 {
        f.dav
            .seed(&original.with_conflict_suffix(n).unwrap(), DIFFERENT);
    }
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(
        (item.state, item.attempt, item.conflict_index),
        (Failed, 0, 100)
    );
    assert_eq!(item.last_error_kind, Some(ErrorKind::Conflict));
    assert_eq!(f.dav.calls(Operation::Get).len(), 101);
    assert!(f.dav.calls(Operation::Put).is_empty());
}

#[tokio::test]
async fn lost_move_response_cleans_old_temp_then_verifies_existing_bytes() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav.inject(Operation::Move, 1, Fault::LoseMoveResponse);
    f.run().await;
    let interrupted = f.engine.item(id).await.unwrap();
    assert_eq!(interrupted.state, Interrupted);
    let old_temp = interrupted.temp_path.unwrap();
    // Keep the same bytes and validator when modeling a leftover temp.
    f.dav.seed(&old_temp, ORIGINAL);
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Verified);
    assert!(!item.owned_remote);
    assert!(f.dav.bytes(&old_temp).is_none());
    assert_eq!(f.dav.calls(Operation::Put).len(), 1);
}

#[tokio::test]
async fn crash_recovery_deletes_temp_and_replans_against_different_final() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let original = f.path(id).await;
    let claimed = f
        .engine
        .db(|store| store.claim_next(ClaimExecutor::Engine, OffsetDateTime::UNIX_EPOCH, 1))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let temp = claimed.temp_path.unwrap();
    f.dav.seed(&temp, b"partial".as_slice());
    f.dav.seed(&original, DIFFERENT);
    let restarted = f.another_engine();
    drop(f.engine);
    let recovery = restarted.start().await.unwrap();
    assert_eq!(recovery.temp_paths, std::slice::from_ref(&temp));
    assert!(f.dav.bytes(&temp).is_none());
    restarted
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    let item = restarted.item(id).await.unwrap();
    assert_eq!(item.state, Verified);
    assert_eq!(
        item.remote_path.unwrap(),
        original.with_conflict_suffix(2).unwrap()
    );
    assert_eq!(f.dav.bytes(&original).unwrap(), DIFFERENT);
}

#[tokio::test]
async fn sweeps_only_unreferenced_canonical_temp_files() {
    let f = Fixture::new().await;
    f.enqueue("photo.jpg", ORIGINAL).await;
    let live = f
        .engine
        .db(|store| store.claim_next(ClaimExecutor::Engine, OffsetDateTime::UNIX_EPOCH, 1))
        .await
        .unwrap()
        .pop()
        .unwrap()
        .temp_path
        .unwrap();
    let orphan = OwnedRemoteObject::temp(f.engine.device_id, Uuid::from_u128(1));
    let foreign =
        RemotePath::parse(&format!(".opennas/tmp/{}/foreign.part", f.engine.device_id)).unwrap();
    f.dav.seed(&live, ORIGINAL);
    f.dav.seed(orphan.path(), ORIGINAL);
    f.dav.seed(&foreign, DIFFERENT);
    assert_eq!(f.engine.sweep_temp().await.unwrap(), 1);
    assert!(f.dav.bytes(orphan.path()).is_none());
    assert!(f.dav.bytes(&live).is_some());
    assert!(f.dav.bytes(&foreign).is_some());
}

#[tokio::test]
async fn source_changed_without_metadata_change_is_detected_before_move() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 1, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    let path = f.source.path().join("photo.jpg");
    let old_mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, DIFFERENT).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(old_mtime))
        .unwrap();
    gate.release();
    run.await.unwrap();
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Failed);
    assert_eq!(item.last_error_kind, Some(ErrorKind::SourceChanged));
    let temp_href = &f.dav.calls(Operation::Put)[0].href;
    let temp = RemotePath::parse(temp_href.strip_prefix("/dav/test/").unwrap()).unwrap();
    assert!(f.dav.bytes(&temp).is_none());
    assert_eq!(item.temp_path, None);
    assert_eq!(f.dav.calls(Operation::Move).len(), 1);
    assert_eq!(
        f.dav.bytes(item.remote_path.as_ref().unwrap()).unwrap(),
        DIFFERENT
    );
    let replacement = f
        .engine
        .enqueue_file(f.source.path(), Path::new("photo.jpg"))
        .await
        .unwrap();
    assert_ne!(id, replacement);
    assert_eq!(f.engine.item(replacement).await.unwrap().state, Verified);
}

#[tokio::test]
async fn source_restat_replans_a_changed_size_before_any_put() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    fs::write(f.source.path().join("photo.jpg"), b"new size").unwrap();
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(
        (item.state, item.last_error_kind),
        (Failed, Some(ErrorKind::SourceChanged))
    );
    assert_eq!(f.dav.calls(Operation::Put).len(), 1);
    assert_eq!(
        f.dav.bytes(item.remote_path.as_ref().unwrap()).unwrap(),
        b"new size".as_slice()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn source_refuses_symlink_files_directories_and_parent_traversal() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new().await;
    let other = tempdir().unwrap();
    fs::write(other.path().join("outside"), ORIGINAL).unwrap();
    symlink(other.path().join("outside"), f.source.path().join("link")).unwrap();
    symlink(other.path(), f.source.path().join("dir")).unwrap();
    for path in ["link", "dir/outside", "../outside"] {
        assert!(
            f.engine
                .enqueue_file(f.source.path(), Path::new(path))
                .await
                .is_err(),
            "{path}"
        );
    }
    assert!(f.dav.calls(Operation::Put).is_empty());
}

#[tokio::test]
async fn mismatch_quarantines_owned_upload_and_retries_after_durable_attempt_increment() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let final_path = f.path(id).await;
    f.dav.inject(
        Operation::Move,
        1,
        Fault::CorruptMovedObject(Bytes::from_static(DIFFERENT)),
    );
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 2, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    let calls = f.dav.calls(Operation::Quarantine);
    assert_eq!(calls.len(), 1);
    let href = calls[0].destination.as_ref().unwrap();
    let quarantined = RemotePath::parse(href.strip_prefix("/dav/test/").unwrap()).unwrap();
    assert_eq!(f.dav.bytes(&quarantined).unwrap(), DIFFERENT);
    assert!(f.dav.bytes(&final_path).is_none());
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(
        (item.attempt, item.state, item.owned_remote),
        (1, Transferring, false)
    );
    gate.release();
    run.await.unwrap();
    assert_eq!(f.dav.bytes(&final_path).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn mismatch_on_unowned_candidate_preserves_foreign_bytes_and_replans_without_attempt() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let original = f.path(id).await;
    f.dav.seed(&original, ORIGINAL);
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Get, 2, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    assert!(!f.engine.item(id).await.unwrap().owned_remote);
    f.dav.seed(&original, DIFFERENT);
    gate.release();
    run.await.unwrap();
    let item = f.engine.item(id).await.unwrap();
    assert_eq!((item.state, item.attempt), (Verified, 0));
    assert_eq!(
        item.remote_path.unwrap(),
        original.with_conflict_suffix(2).unwrap()
    );
    assert!(f.dav.calls(Operation::Quarantine).is_empty());
    assert_eq!(f.dav.bytes(&original).unwrap(), DIFFERENT);
}

#[tokio::test]
async fn backoff_is_clock_driven_and_exhausts_after_eight_transfer_attempts() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    for call in 1..=8 {
        f.dav
            .inject(Operation::Put, call, Fault::Error(ErrorKind::Transient));
    }
    for attempt in 0..7 {
        f.run().await;
        let item = f.engine.item(id).await.unwrap();
        let delay = Duration::seconds(2 << attempt);
        assert_eq!((item.state, item.attempt), (Interrupted, attempt));
        assert_eq!(item.next_attempt_at, Some(f.engine.clock.now() + delay));
        f.engine.clock.advance(delay - Duration::nanoseconds(1));
        f.run().await;
        assert_eq!(f.dav.calls(Operation::Put).len(), attempt as usize + 1);
        f.engine.clock.advance(Duration::nanoseconds(1));
    }
    f.run().await;
    let failed = f.engine.item(id).await.unwrap();
    assert_eq!((failed.state, failed.attempt), (Failed, 7));
    assert_eq!(f.dav.calls(Operation::Put).len(), 8);
}

#[tokio::test]
async fn auth_and_storage_full_pause_until_explicit_resume_without_burning_attempts() {
    for kind in [ErrorKind::AuthRequired, ErrorKind::StorageFull] {
        let f = Fixture::new().await;
        let id = f.enqueue("photo.jpg", ORIGINAL).await;
        f.dav.inject(Operation::Put, 1, Fault::Error(kind));
        f.run().await;
        assert_eq!(f.engine.status().await.unwrap().paused_reason, Some(kind));
        assert_eq!(f.engine.item(id).await.unwrap().state, Interrupted);
        let other = f.enqueue("other.jpg", DIFFERENT).await;
        f.engine.clock.advance(Duration::days(1));
        f.run().await;
        assert_eq!(f.engine.item(other).await.unwrap().state, Queued);
        assert_eq!(f.dav.calls(Operation::Put).len(), 1);
        f.engine.resume().await.unwrap();
        f.run().await;
        assert_eq!(f.engine.item(id).await.unwrap().attempt, 0);
        assert_eq!(f.engine.status().await.unwrap().backed_up(), 2);
    }
}

#[tokio::test]
async fn verification_transient_backs_off_without_reuploading() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav
        .inject(Operation::Get, 1, Fault::Error(ErrorKind::Transient));
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Uploaded);
    f.run().await;
    assert_eq!(f.dav.calls(Operation::Get).len(), 1);
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
    assert_eq!(f.dav.calls(Operation::Put).len(), 1);
}

#[tokio::test]
async fn cancellation_interrupts_every_claim_before_run_returns() {
    let f = Fixture::new().await;
    let first = f.enqueue("one.jpg", ORIGINAL).await;
    let second = f.enqueue("two.jpg", DIFFERENT).await;
    let one = Arc::new(Gate::default());
    let two = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 1, Fault::Block(Arc::clone(&one)));
    f.dav
        .inject(Operation::Put, 2, Fault::Block(Arc::clone(&two)));
    let cancel = CancellationToken::new();
    let run = f.start(cancel.clone());
    tokio::join!(one.reached(), two.reached());
    cancel.cancel();
    let result = run.await.unwrap();
    assert_eq!(result.interrupted, 2);
    for id in [first, second] {
        let item = f.engine.item(id).await.unwrap();
        assert_eq!(
            (item.state, item.last_error_kind),
            (Interrupted, Some(ErrorKind::Cancelled))
        );
    }
    assert_eq!(
        f.engine.status().await.unwrap().counts_by_state[&Transferring],
        0
    );
}

#[tokio::test]
async fn explicit_cancel_stops_an_active_claim_and_prevents_automatic_retry() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 1, Fault::Block(Arc::clone(&gate)));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    f.engine.cancel_item(id).await.unwrap();
    assert_eq!(run.await.unwrap().cancelled, 1);
    assert_eq!(f.engine.item(id).await.unwrap().state, Cancelled);
    f.run().await;
    assert_eq!(f.dav.calls(Operation::Put).len(), 1);
}

#[tokio::test]
async fn concurrent_workers_claim_once_and_place_same_names_at_distinct_paths() {
    let f = Fixture::new().await;
    let other_root = tempdir().unwrap();
    let a = f.enqueue("photo.jpg", ORIGINAL).await;
    fs::write(other_root.path().join("photo.jpg"), DIFFERENT).unwrap();
    let b = f
        .engine
        .enqueue_file(other_root.path(), Path::new("photo.jpg"))
        .await
        .unwrap();
    let one = Arc::new(Gate::default());
    let two = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Put, 1, Fault::Block(Arc::clone(&one)));
    f.dav
        .inject(Operation::Put, 2, Fault::Block(Arc::clone(&two)));
    let run = f.start(CancellationToken::new());
    tokio::join!(one.reached(), two.reached());
    assert_eq!(
        f.engine.status().await.unwrap().counts_by_state[&Transferring],
        2
    );
    let other_run = f.start(CancellationToken::new());
    one.release();
    two.release();
    assert_eq!(
        run.await.unwrap().verified + other_run.await.unwrap().verified,
        2
    );
    let (pa, pb) = (f.path(a).await, f.path(b).await);
    assert_ne!(pa, pb);
    assert_eq!(f.dav.bytes(&pa).unwrap(), ORIGINAL);
    assert_eq!(f.dav.bytes(&pb).unwrap(), DIFFERENT);
    assert_eq!(f.dav.calls(Operation::Put).len(), 2);
}

#[tokio::test]
async fn restore_requires_verified_bytes_and_never_clobbers_existing_files() {
    let f = Fixture::new().await;
    let id = f.enqueue("sub/photo.jpg", ORIGINAL).await;
    let dest = tempdir().unwrap();
    assert!(matches!(
        f.restore(id, &dest).await,
        Err(BackupError::ItemUnavailable)
    ));
    f.run().await;
    let remote = f.path(id).await;
    let local = dest.path().join(remote.to_local_relative().unwrap());
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    fs::write(&local, DIFFERENT).unwrap();
    assert_eq!(f.restore(id, &dest).await.unwrap().restored, 1);
    let suffixed = dest.path().join(
        remote
            .with_conflict_suffix(2)
            .unwrap()
            .to_local_relative()
            .unwrap(),
    );
    assert_eq!(fs::read(&suffixed).unwrap(), ORIGINAL);
    assert_eq!(fs::read(&local).unwrap(), DIFFERENT);
    assert_eq!(f.restore(id, &dest).await.unwrap().already_present, 1);
    f.dav.seed(&remote, b"corrupt".as_slice());
    assert!(matches!(
        f.restore(id, &dest).await,
        Err(BackupError::Integrity)
    ));
    assert_eq!(local.parent().unwrap().read_dir().unwrap().count(), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn verified_unix_name_with_a_colon_restores_unchanged() {
    let f = Fixture::new().await;
    let id = f.enqueue("notes:today.txt", ORIGINAL).await;
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
    let remote = f.path(id).await;
    assert_eq!(remote.file_name().as_str(), "notes:today.txt");

    let dest = tempdir().unwrap();
    let summary = f.restore(id, &dest).await.unwrap();
    assert_eq!(summary.restored, 1);
    assert!(summary.renamed.is_empty());
    assert_eq!(
        fs::read(dest.path().join(remote.to_string())).unwrap(),
        ORIGINAL
    );
}

#[cfg(unix)]
#[tokio::test]
async fn restore_refuses_destination_symlinks_at_every_level() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new().await;
    let id = f.enqueue("sub/photo.jpg", ORIGINAL).await;
    f.run().await;
    let dest = tempdir().unwrap();
    let outside = tempdir().unwrap();
    let remote = f.path(id).await;
    let device = remote.segments()[0].as_str();
    symlink(outside.path(), dest.path().join(device)).unwrap();
    assert!(f.restore(id, &dest).await.is_err());
    assert_eq!(outside.path().read_dir().unwrap().count(), 0);

    let other = tempdir().unwrap();
    let local = other.path().join(remote.to_local_relative().unwrap());
    fs::create_dir_all(local.parent().unwrap()).unwrap();
    let original = outside.path().join("original");
    fs::write(&original, ORIGINAL).unwrap();
    symlink(&original, &local).unwrap();
    assert!(f.restore(id, &other).await.is_err());
    assert_eq!(fs::read(original).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn directory_restore_keeps_exact_href_and_requires_a_trusted_hash() {
    let f = Fixture::new().await;
    let dest = tempdir().unwrap();
    let href = "/dav/test/foreign/Cafe%CC%81.txt";
    f.dav.seed_href(href.into(), ORIGINAL);
    let directory = f
        .dav
        .stat(&RemotePath::parse("foreign").unwrap())
        .await
        .unwrap()
        .unwrap();
    let req = |hashes_by_href| RestoreRequest {
        selection: RestoreSelection::RemoteDirectory {
            directory: directory.clone(),
            hashes_by_href,
        },
        dest_root: dest.path().to_owned(),
    };
    assert!(matches!(
        f.engine
            .restore(req(HashMap::new()), CancellationToken::new())
            .await,
        Err(BackupError::Integrity)
    ));
    let hash = hash_reader(ORIGINAL, 3).unwrap().0;
    let result = f
        .engine
        .restore(
            req(HashMap::from([(href.into(), hash)])),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.restored, 1);
    assert_eq!(f.dav.calls(Operation::Get)[0].href, href);
    assert_eq!(
        fs::read(dest.path().join("foreign/Café.txt")).unwrap(),
        ORIGINAL
    );
}

#[tokio::test]
async fn external_plan_and_success_are_credential_free_and_job_scoped() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let plan = f.engine.plan_external(id, "job-1").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("job-1", plan.claim_generation)
            .await
            .unwrap()
    );
    assert_eq!(plan.transfer_id, id);
    assert_eq!(plan.method, "PUT");
    assert!(plan.url.username().is_empty() && plan.url.password().is_none());
    assert_eq!(
        plan.headers,
        [
            ("If-None-Match", "*".into()),
            ("X-OpenNAS-Transfer-Id", id.to_string())
        ]
    );
    assert_eq!(
        f.engine.list_external_in_flight().await.unwrap()[0].executor,
        Some(Executor::External)
    );
    f.engine
        .report_external_outcome("wrong-job", plan.claim_generation, 204, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);
    f.dav.seed(&f.path(id).await, ORIGINAL);
    f.engine
        .report_external_outcome(
            "job-1",
            plan.claim_generation,
            204,
            Some("Authorization: Basic synthetic".into()),
        )
        .await
        .unwrap();
    let uploaded = f.engine.item(id).await.unwrap();
    assert_eq!((uploaded.state, uploaded.owned_remote), (Uploaded, true));
    assert!(uploaded.etag.is_none());
    f.engine
        .report_external_outcome("job-1", plan.claim_generation, 403, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap(), uploaded);
    assert_eq!(
        f.engine
            .verify_pending(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        1
    );
}

#[tokio::test]
async fn external_conflict_compares_bytes_and_rejects_stale_job_reuse() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let path = f.path(id).await;
    let first = f.engine.plan_external(id, "job-1").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("job-1", first.claim_generation)
            .await
            .unwrap()
    );
    f.dav.seed(&path, DIFFERENT);
    f.engine
        .report_external_outcome("job-1", first.claim_generation, 412, None)
        .await
        .unwrap();
    let replanned = f.engine.item(id).await.unwrap();
    assert_eq!((replanned.state, replanned.attempt), (Queued, 0));
    assert_eq!(
        replanned.remote_path.unwrap(),
        path.with_conflict_suffix(2).unwrap()
    );
    assert!(matches!(
        f.engine.plan_external(id, "job-1").await,
        Err(BackupError::Store(StoreError::DuplicateItem))
    ));
    let second = f.engine.plan_external(id, "job-2").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("job-2", second.claim_generation)
            .await
            .unwrap()
    );
    f.engine
        .report_external_outcome("job-1", first.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);
    f.dav.seed(&f.path(id).await, ORIGINAL);
    f.engine
        .report_external_outcome("job-2", second.claim_generation, 412, None)
        .await
        .unwrap();
    let item = f.engine.item(id).await.unwrap();
    assert_eq!((item.state, item.owned_remote), (Verifying, false));
    f.engine
        .verify_pending(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
    assert_eq!(f.dav.bytes(&path).unwrap(), DIFFERENT);
}

#[tokio::test]
async fn persisted_failures_use_only_application_authored_error_text() {
    let f = Fixture::new().await;
    let id = f.enqueue("user-secret.jpg", ORIGINAL).await;
    f.dav
        .inject(Operation::Put, 1, Fault::Error(ErrorKind::Forbidden));
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    let message = item.last_error_message.unwrap();
    assert_eq!(message.as_str(), "Access forbidden");
    for unsafe_text in [
        "user-secret",
        "Authorization",
        "https://",
        "Could not read the upload source",
    ] {
        assert!(!message.as_str().contains(unsafe_text));
    }
    assert_eq!(item.state, Failed);
}

#[test]
fn conflict_suffix_preserves_a_long_utf8_name_and_extension() {
    let original = RemotePath::parse(&format!("folder/{}.jpg", "é".repeat(125))).unwrap();
    let path = crate::engine::conflict_path(&original, 100).unwrap();
    assert!(path.file_name().as_str().ends_with(" (101).jpg"));
    assert!(path.file_name().as_str().len() <= 255);
    assert_eq!(path.parent(), original.parent());
}

#[tokio::test]
async fn timed_out_external_job_replans_a_foreign_destination_before_retrying() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let original = f.path(id).await;
    let expired = f.engine.plan_external(id, "expired").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("expired", expired.claim_generation)
            .await
            .unwrap()
    );
    f.dav.seed(&original, DIFFERENT);
    f.engine.clock.advance(Duration::days(8));
    f.engine
        .verify_pending(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Interrupted);

    let next = f.engine.plan_external(id, "replacement").await.unwrap();
    let suffixed = original.with_conflict_suffix(2).unwrap();
    assert_eq!(
        next.url,
        suffixed.to_url(opennas_protocol::Transport::base_url(&f.dav))
    );
    assert_eq!(f.engine.item(id).await.unwrap().remote_path, Some(suffixed));
    f.engine
        .report_external_outcome("expired", expired.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(
        f.engine.item(id).await.unwrap().external_job_id.as_deref(),
        Some("replacement")
    );
}

#[tokio::test]
async fn r2_9_f1_replacement_during_validator_capture_keeps_its_path() {
    for strong in [false, true] {
        let transport = FakeTransport::default();
        let f = Fixture::with_transport(if strong {
            transport
        } else {
            transport.without_etags()
        })
        .await;
        let id = f.enqueue("photo.jpg", ORIGINAL).await;
        let path = f.path(id).await;
        let cancel = CancellationToken::new();
        let stat = Arc::new(Gate::default());
        let get = Arc::new(Gate::default());
        f.dav
            .inject(Operation::Stat, 2, Fault::BlockStatResponse(stat.clone()));
        f.dav.inject(Operation::Get, 1, Fault::Block(get.clone()));
        let run = f.start(cancel.clone());
        stat.reached().await;
        f.dav.seed(&path, DIFFERENT);
        stat.release();
        get.reached().await;
        assert_eq!(
            f.engine.item(id).await.unwrap().final_etag.is_some(),
            strong
        );
        cancel.cancel();
        run.await.unwrap();
        f.run().await;
        assert_eq!(f.dav.bytes(&path).as_deref(), Some(DIFFERENT));
        assert_eq!(f.path(id).await, path.with_conflict_suffix(2).unwrap());
        assert_eq!(
            f.engine.item(id).await.unwrap().orphaned_corrupt_path,
            Some(path)
        );
        assert_eq!(
            f.dav.calls(Operation::Quarantine).len(),
            usize::from(strong)
        );
    }
}

#[tokio::test]
async fn f2_second_store_preserves_live_temp_from_first_store() {
    let a = Fixture::new().await;
    a.enqueue("photo.jpg", ORIGINAL).await;
    let live = a
        .engine
        .db(|store| {
            Ok(store
                .claim_next(ClaimExecutor::Engine, OffsetDateTime::UNIX_EPOCH, 1)?
                .pop()
                .unwrap()
                .temp_path
                .unwrap())
        })
        .await
        .unwrap();
    a.dav.seed(&live, ORIGINAL);
    let b = Engine::new(
        Store::open_in_memory().unwrap(),
        a.dav.clone(),
        ManualClock::new(OffsetDateTime::UNIX_EPOCH),
        ZeroJitter,
        EngineConfig::default(),
    );
    b.recover().await.unwrap();
    assert_eq!(b.sweep_temp().await.unwrap(), 0);
    assert_eq!(a.dav.bytes(&live).as_deref(), Some(ORIGINAL));
}

#[tokio::test]
async fn r2_9_f3_old_claim_cannot_commit_after_lock_handoff() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let sibling = f.another_engine();
    sibling.clock.advance(Duration::minutes(3));
    assert!(matches!(
        sibling.start().await,
        Err(BackupError::EngineBusy)
    ));
    let first = f
        .engine
        .db(|store| {
            Ok(store
                .claim_next(ClaimExecutor::Engine, OffsetDateTime::UNIX_EPOCH, 1)?
                .pop()
                .unwrap())
        })
        .await
        .unwrap();
    drop(f.engine);
    let now = sibling.clock.now();
    assert_eq!(sibling.start().await.unwrap().temp_paths.len(), 1);
    let interrupted = sibling.item(id).await.unwrap();
    sibling.requeue(&interrupted, false).await.unwrap();
    let second = sibling
        .db(move |store| {
            Ok(store
                .claim_next(ClaimExecutor::Engine, now, 1)?
                .pop()
                .unwrap())
        })
        .await
        .unwrap();
    let patch = opennas_storage::TransitionPatch::new(now);
    assert!(matches!(
        sibling.change(&first, Uploaded, patch).await,
        Err(BackupError::Store(StoreError::Conflict { .. }))
    ));
    assert_eq!(sibling.item(id).await.unwrap(), second);
    assert!(second.claim_generation > first.claim_generation);
    assert_eq!(
        sibling
            .run_claim(second, &CancellationToken::new())
            .await
            .unwrap(),
        Uploaded
    );
    sibling
        .verify_pending(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(sibling.item(id).await.unwrap().state, Verified);
}

#[tokio::test]
async fn f5_lost_final_move_at_attempt_limit_verifies_existing_bytes() {
    for lost_response in [true, false] {
        let f = Fixture::new().await;
        let id = f.enqueue("photo.jpg", ORIGINAL).await;
        for attempt in 1..8 {
            f.dav
                .inject(Operation::Put, attempt, Fault::Error(ErrorKind::Transient));
            f.run().await;
            f.engine.clock.advance(Duration::minutes(15));
        }
        if lost_response {
            f.dav.inject(Operation::Move, 1, Fault::LoseMoveResponse);
        } else {
            let gate = Arc::new(Gate::default());
            f.dav
                .inject(Operation::Move, 1, Fault::BlockMoveResponse(gate.clone()));
            let cancel = CancellationToken::new();
            let run = f.start(cancel.clone());
            gate.reached().await;
            cancel.cancel();
            run.await.unwrap();
            assert!(f.engine.item(id).await.unwrap().final_write_pending);
        }
        f.run().await;
        let item = f.engine.item(id).await.unwrap();
        assert_eq!((item.state, item.owned_remote), (Verified, false));
        assert_eq!(f.dav.calls(Operation::Move).len(), 1);
    }
}

#[tokio::test]
async fn f5_recovery_checks_final_write_intent_before_exhausting_attempts() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    for attempt in 1..8 {
        f.dav
            .inject(Operation::Put, attempt, Fault::Error(ErrorKind::Transient));
        f.run().await;
        f.engine.clock.advance(Duration::minutes(15));
    }
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Move, 1, Fault::BlockMoveResponse(gate.clone()));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);

    let next = f.another_engine();
    drop(f.engine);
    next.start().await.unwrap();
    next.run_until_idle(CancellationToken::new()).await.unwrap();
    let item = next.item(id).await.unwrap();
    assert_eq!((item.state, item.owned_remote), (Verified, false));
    assert_eq!(f.dav.calls(Operation::Move).len(), 1);
}

#[tokio::test]
async fn f6_scheduler_expires_external_claim_without_restart() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let plan = f.engine.plan_external(id, "expired").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("expired", plan.claim_generation)
            .await
            .unwrap()
    );
    f.engine.clock.advance(Duration::days(8));
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Interrupted);
}

#[tokio::test]
async fn f7_mtime_only_change_refreshes_and_requeues_same_item() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let file = fs::File::options()
        .write(true)
        .open(f.source.path().join("photo.jpg"))
        .unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(item.state, Verified);
    assert_eq!(item.source_mtime, OffsetDateTime::UNIX_EPOCH);
}

#[tokio::test]
async fn r2_9_f9_second_cleanup_retry_succeeds_while_other_items_finish() {
    let f = Fixture::new().await;
    let id = f.enqueue("first.jpg", ORIGINAL).await;
    f.dav
        .inject(Operation::Put, 1, Fault::Error(ErrorKind::Transient));
    f.run().await;
    let temp = f.engine.item(id).await.unwrap().temp_path.unwrap();
    f.dav.seed(&temp, ORIGINAL);
    let other = f.enqueue("second.jpg", DIFFERENT).await;
    f.dav
        .inject(Operation::Delete, 1, Fault::Error(ErrorKind::Transient));
    f.dav
        .inject(Operation::Delete, 2, Fault::Error(ErrorKind::Transient));
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    let interrupted = f.engine.item(id).await.unwrap();
    assert_eq!(interrupted.state, Interrupted);
    assert_eq!(interrupted.temp_path, Some(temp.clone()));
    assert!(interrupted.next_attempt_at.unwrap() > f.engine.clock.now());
    assert_eq!(f.engine.item(other).await.unwrap().state, Verified);
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    assert_eq!(f.dav.calls(Operation::Delete).len(), 2);
    assert_eq!(f.dav.bytes(&temp).as_deref(), Some(ORIGINAL));
    f.engine.clock.advance(Duration::seconds(4));
    f.run().await;
    assert_eq!(f.dav.calls(Operation::Delete).len(), 3);
    assert!(f.dav.bytes(&temp).is_none());
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
}

#[tokio::test]
async fn f10_integrity_attempt_is_durable_before_quarantine_move() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav.inject(
        Operation::Move,
        1,
        Fault::CorruptMovedObject(Bytes::from_static(DIFFERENT)),
    );
    let gate = Arc::new(Gate::default());
    f.dav
        .inject(Operation::Quarantine, 1, Fault::Block(gate.clone()));
    let run = f.start(CancellationToken::new());
    gate.reached().await;
    let attempt = f.engine.item(id).await.unwrap().attempt;
    gate.release();
    run.await.unwrap();
    assert_eq!(attempt, 1);
}

#[tokio::test]
async fn r2_9_f6_reconciles_only_the_job_generations_in_the_snapshot() {
    let f = Fixture::new().await;
    let missing = f.enqueue("missing.jpg", ORIGINAL).await;
    let active = f.enqueue("active.jpg", ORIGINAL).await;
    let newer = f.enqueue("newer.jpg", ORIGINAL).await;
    let old = f.engine.plan_external(missing, "missing").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("missing", old.claim_generation)
            .await
            .unwrap()
    );
    let plan = f.engine.plan_external(active, "active").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("active", plan.claim_generation)
            .await
            .unwrap()
    );
    let snapshot = f.engine.external_candidates().await.unwrap();
    let plan = f.engine.plan_external(newer, "newer").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("newer", plan.claim_generation)
            .await
            .unwrap()
    );
    assert_eq!(
        f.engine
            .reconcile_external(&snapshot, &["active".to_owned()])
            .await
            .unwrap(),
        1
    );
    assert_eq!(f.engine.item(newer).await.unwrap().state, Transferring);
    let extension = f.another_engine();
    extension
        .report_external_outcome("missing", old.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(missing).await.unwrap().state, Interrupted);
    extension
        .report_external_outcome("active", plan.claim_generation + 1, 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(active).await.unwrap().state, Transferring);
    f.dav.seed(&f.path(active).await, ORIGINAL);
    extension
        .report_external_outcome("active", plan.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(active).await.unwrap().state, Uploaded);
}

#[tokio::test]
async fn f7_startup_replans_a_durable_rescan_obligation() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let now = f.engine.clock.now();
    let claim = f
        .engine
        .db(move |store| Ok(store.claim_engine_files(now, 1)?.pop().unwrap()))
        .await
        .unwrap();
    fs::write(f.source.path().join("photo.jpg"), DIFFERENT).unwrap();
    let failed = f
        .engine
        .fail(&claim, ErrorKind::SourceChanged)
        .await
        .unwrap();
    assert!(failed.needs_rescan);

    let next = f.another_engine();
    drop(f.engine);
    next.start().await.unwrap();
    assert!(!next.item(id).await.unwrap().needs_rescan);
    assert_eq!(
        next.run_until_idle(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        1
    );
    assert_eq!(next.item(id).await.unwrap().state, Failed);
}

#[tokio::test]
async fn r2_9_f8_directory_restore_distinguishes_truncation_from_missing_hashes() {
    let f = Fixture::new().await;
    let dir = RemotePath::parse("Photos").unwrap();
    f.dav
        .seed(&RemotePath::parse("Photos/a.jpg").unwrap(), ORIGINAL);
    f.dav
        .seed(&RemotePath::parse("Photos/b.jpg").unwrap(), ORIGINAL);
    let directory = f.dav.stat(&dir).await.unwrap().unwrap();
    f.dav.inject(Operation::List, 1, Fault::ListingLimit(1));
    let dest = tempdir().unwrap();
    let hash = hash_reader(ORIGINAL, 32).unwrap().0;
    let hashes_by_href = ["a.jpg", "b.jpg"]
        .map(|name| (format!("/dav/test/Photos/{name}"), hash))
        .into();
    let request = || RestoreRequest {
        dest_root: dest.path().to_owned(),
        selection: RestoreSelection::RemoteDirectory {
            directory: directory.clone(),
            hashes_by_href: HashMap::clone(&hashes_by_href),
        },
    };
    let result = f.engine.restore(request(), CancellationToken::new()).await;
    assert!(matches!(result, Err(BackupError::ListingTruncated)));
    assert!(dest.path().read_dir().unwrap().next().is_none());
    let restored = f
        .engine
        .restore(request(), CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(restored.restored, 2);
    for name in ["a.jpg", "b.jpg"] {
        assert_eq!(
            fs::read(dest.path().join("Photos").join(name)).unwrap(),
            ORIGINAL
        );
    }
}

#[tokio::test]
async fn f10_lost_quarantine_response_does_not_charge_twice() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav.inject(
        Operation::Move,
        1,
        Fault::CorruptMovedObject(Bytes::from_static(DIFFERENT)),
    );
    f.dav
        .inject(Operation::Quarantine, 1, Fault::LoseMoveResponse);
    f.run().await;
    let pending = f.engine.item(id).await.unwrap();
    assert_eq!((pending.state, pending.attempt), (Uploaded, 1));
    let quarantined = pending.quarantine_intent_path.unwrap();
    assert_eq!(f.dav.bytes(&quarantined).as_deref(), Some(DIFFERENT));
    let next = f.another_engine();
    drop(f.engine);
    next.start().await.unwrap();
    next.clock.advance(Duration::minutes(3));
    next.run_until_idle(CancellationToken::new()).await.unwrap();
    let verified = next.item(id).await.unwrap();
    assert_eq!((verified.state, verified.attempt), (Verified, 1));
    assert_eq!(verified.quarantine_intent_path, None);
    assert_eq!(verified.quarantine_path, Some(quarantined));
    assert_eq!(verified.quarantine_sha256, verified.local_sha256);
    assert_eq!(f.dav.calls(Operation::Quarantine).len(), 1);
}

#[tokio::test]
async fn r2_1_delayed_external_callback_preserves_the_foreign_replacement() {
    let original = format!("\"{}\"", hash_reader(ORIGINAL, 32).unwrap().0);
    let weak = format!("W/{original}");
    for response_tag in [Some(original.as_str()), Some(weak.as_str()), None] {
        let f = Fixture::new().await;
        let id = f.enqueue("photo.jpg", ORIGINAL).await;
        let path = f.path(id).await;
        let plan = f.engine.plan_external(id, "job").await.unwrap();
        assert!(
            f.engine
                .mark_submitted("job", plan.claim_generation)
                .await
                .unwrap()
        );
        f.dav.seed(&path, ORIGINAL);
        f.dav.seed(&path, DIFFERENT);
        let extension = f.another_engine();
        extension
            .report_external_outcome(
                "job",
                plan.claim_generation,
                201,
                response_tag.map(str::to_owned),
            )
            .await
            .unwrap();
        let stats = f.dav.calls(Operation::Stat);
        let expected_tag = response_tag.filter(|tag| !tag.starts_with("W/"));
        let uploaded = f.engine.item(id).await.unwrap();
        f.run().await;
        assert_eq!(f.dav.bytes(&path).as_deref(), Some(DIFFERENT));
        assert!(stats.is_empty());
        assert_eq!(uploaded.final_etag.as_deref(), expected_tag);
        assert_eq!(f.path(id).await, path.with_conflict_suffix(2).unwrap());
    }
}

#[tokio::test]
async fn r2_2_cleanup_preserves_a_replacement_of_the_validated_temp() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let gate = Arc::new(Gate::default());
    f.dav.inject(Operation::Move, 1, Fault::Block(gate.clone()));
    let cancel = CancellationToken::new();
    let run = f.start(cancel.clone());
    gate.reached().await;
    let temp = f.engine.item(id).await.unwrap().temp_path.unwrap();
    f.dav.seed(&temp, DIFFERENT);
    cancel.cancel();
    run.await.unwrap();
    f.run().await;
    assert_eq!(f.dav.bytes(&temp).as_deref(), Some(DIFFERENT));
    assert_eq!(f.engine.item(id).await.unwrap().temp_path, Some(temp));
}

#[tokio::test]
async fn r2_2_live_engine_excludes_takeover_across_clock_jumps_then_releases_on_drop() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let claimed = f
        .engine
        .db(|store| store.claim_engine_files(OffsetDateTime::UNIX_EPOCH, 1))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let temp = claimed.temp_path.unwrap();
    f.dav.seed(&temp, ORIGINAL);
    let competing = f.another_engine();
    competing.clock.advance(Duration::days(1));
    assert!(matches!(
        competing.start().await,
        Err(BackupError::EngineBusy)
    ));
    assert!(f.dav.calls(Operation::Delete).is_empty());
    drop(f.engine);
    assert_eq!(
        competing.start().await.unwrap().temp_paths,
        vec![temp.clone()]
    );
    assert!(f.dav.bytes(&temp).is_none());
    assert_eq!(competing.item(id).await.unwrap().state, Interrupted);

    drop(competing);
    let reopened = Engine::new(
        Store::open(f.database.path().join("state.sqlite")).unwrap(),
        f.dav.clone(),
        ManualClock::new(OffsetDateTime::UNIX_EPOCH),
        ZeroJitter,
        EngineConfig {
            device_id: Uuid::nil(),
            device_label: "test".into(),
            concurrency: 2,
        },
    );
    assert!(reopened.start().await.unwrap().temp_paths.is_empty());
    assert_eq!(reopened.item(id).await.unwrap().state, Interrupted);
}

#[tokio::test]
async fn r2_3_duplicate_verifies_while_temp_cleanup_retries_across_restart() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    let now = f.engine.clock.now();
    let claimed = f
        .engine
        .db(move |store| store.claim_engine_files(now, 1))
        .await
        .unwrap()
        .pop()
        .unwrap();
    f.dav.inject(
        Operation::Move,
        1,
        Fault::OccupyDestination(Bytes::from_static(ORIGINAL)),
    );
    f.dav
        .inject(Operation::Delete, 1, Fault::Error(ErrorKind::AuthRequired));
    f.dav
        .inject(Operation::Delete, 2, Fault::Error(ErrorKind::Transient));
    let temp = claimed.temp_path.clone().unwrap();
    f.engine
        .run_claim(claimed, &CancellationToken::new())
        .await
        .unwrap();
    let other = f.enqueue("other.jpg", DIFFERENT).await;
    f.run().await;
    let duplicate = f.engine.item(id).await.unwrap();
    assert_eq!((duplicate.state, duplicate.owned_remote), (Verified, false));
    assert_eq!(f.engine.item(other).await.unwrap().state, Verified);
    assert_eq!(f.engine.status().await.unwrap().paused_reason, None);
    let path = f.dav.calls(Operation::Delete)[0].href.clone();
    let next = f.another_engine();
    drop(f.engine);
    next.start().await.unwrap();
    assert_eq!(next.sweep_temp().await.unwrap(), 0);
    assert_eq!(f.dav.calls(Operation::Delete).len(), 1);
    next.clock.advance(Duration::seconds(2));
    next.run_until_idle(CancellationToken::new()).await.unwrap();
    assert_eq!(f.dav.calls(Operation::Delete).len(), 2);
    next.clock.advance(Duration::seconds(4));
    next.run_until_idle(CancellationToken::new()).await.unwrap();
    let calls = f.dav.calls(Operation::Delete);
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|call| call.href == path));
    assert!(f.dav.bytes(&temp).is_none());
    assert_eq!(next.sweep_temp().await.unwrap(), 0);
}

#[tokio::test]
async fn r2_4_rescan_refreshes_historical_failed_hash_and_preserves_cancellation() {
    for historical_state in [Failed, Cancelled] {
        let f = Fixture::new().await;
        let historical = f.enqueue("photo.jpg", ORIGINAL).await;
        let now = f.engine.clock.now();
        if historical_state == Failed {
            let claim = f
                .engine
                .db(move |store| store.claim_engine_files(now, 1))
                .await
                .unwrap()
                .pop()
                .unwrap();
            f.engine.fail(&claim, ErrorKind::Permanent).await.unwrap();
        } else {
            f.engine.cancel_item(historical).await.unwrap();
        }
        let changed = f.enqueue("photo.jpg", DIFFERENT).await;
        let file = f.source.path().join("photo.jpg");
        fs::write(&file, ORIGINAL).unwrap();
        fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        f.run().await;
        let current = f.engine.item(historical).await.unwrap();
        let obligation = f.engine.item(changed).await.unwrap();
        if historical_state == Failed {
            assert_eq!(
                (current.state, current.source_mtime),
                (Verified, OffsetDateTime::UNIX_EPOCH)
            );
            assert!(!obligation.needs_rescan);
        } else {
            assert_eq!(current.state, Cancelled);
            assert!(obligation.needs_rescan);
        }
    }
}

#[tokio::test]
async fn r2_5_twelve_source_changes_back_off_and_each_scheduler_run_terminates() {
    let f = Fixture::new().await;
    f.enqueue("photo.jpg", ORIGINAL).await;
    let path = f.source.path().join("photo.jpg");
    let mut changes = 0;
    let mut runs = 0;
    while changes < 12 {
        let mut gate = Arc::new(Gate::default());
        f.dav
            .inject(Operation::Put, changes + 1, Fault::Block(gate.clone()));
        let mut run = f.start(CancellationToken::new());
        loop {
            tokio::select! {
                () = gate.reached() => {
                    changes += 1;
                    let bytes = format!("{changes:014}");
                    fs::write(&path, bytes).unwrap();
                    fs::File::options().write(true).open(&path).unwrap()
                        .set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(changes as u64))
                        .unwrap();
                    let next = Arc::new(Gate::default());
                    if changes < 12 {
                        f.dav.inject(Operation::Put, changes + 1, Fault::Block(next.clone()));
                    }
                    gate.release();
                    if changes == 12 {
                        run.await.unwrap();
                        break;
                    }
                    gate = next;
                }
                result = &mut run => {
                    result.unwrap();
                    break;
                }
            }
        }
        runs += 1;
        if changes < 12 {
            assert!(
                runs <= changes,
                "the scheduler never reached the next source version"
            );
            f.engine.clock.advance(Duration::minutes(15));
        }
    }
    assert!(runs > 1, "one run chased all twelve mutations");
    let hash = hash_reader(b"00000000000011".as_slice(), 32).unwrap().0;
    let pending = f
        .engine
        .db(move |store| {
            Ok(store
                .list_by_state(
                    Failed,
                    opennas_storage::Page {
                        limit: 32,
                        offset: 0,
                    },
                )?
                .into_iter()
                .find(|item| item.local_sha256 == Some(hash))
                .unwrap())
        })
        .await
        .unwrap();
    assert!(pending.needs_rescan);
    assert!(pending.rescan_due_at.unwrap() > f.engine.clock.now());
}

#[tokio::test]
async fn r2_6_reconcile_does_not_expire_jobs_planned_after_the_snapshot() {
    let f = Fixture::new().await;
    let older = f.enqueue("old.jpg", ORIGINAL).await;
    let newer = f.enqueue("new.jpg", DIFFERENT).await;
    let plan = f.engine.plan_external(older, "old").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("old", plan.claim_generation)
            .await
            .unwrap()
    );
    let candidates = f.engine.external_candidates().await.unwrap();
    assert_eq!(candidates.len(), 1);
    let plan = f.engine.plan_external(newer, "new").await.unwrap();
    assert!(
        f.engine
            .mark_submitted("new", plan.claim_generation)
            .await
            .unwrap()
    );
    assert_eq!(
        f.engine.reconcile_external(&candidates, &[]).await.unwrap(),
        1
    );
    assert_eq!(f.engine.item(older).await.unwrap().state, Interrupted);
    assert_eq!(f.engine.item(newer).await.unwrap().state, Transferring);
}

#[tokio::test]
async fn r2_7_corrupt_placements_without_a_validator_exhaust_the_integrity_budget() {
    let f = Fixture::with_transport(FakeTransport::default().without_etags()).await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    for index in 1..=crate::engine::MAX_ATTEMPTS as usize {
        f.dav.inject(
            Operation::Move,
            index,
            Fault::CorruptMovedObject(Bytes::from_static(DIFFERENT)),
        );
    }
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!(
        (item.state, item.attempt, item.last_error_kind),
        (
            Failed,
            crate::engine::MAX_ATTEMPTS,
            Some(ErrorKind::Integrity)
        )
    );
    assert_eq!(
        f.dav.calls(Operation::Move).len(),
        crate::engine::MAX_ATTEMPTS as usize
    );
    assert!(f.dav.calls(Operation::Quarantine).is_empty());
    let last_path = item.remote_path.unwrap();
    assert_eq!(item.orphaned_corrupt_path.as_ref(), Some(&last_path));
    assert_eq!(f.dav.bytes(&last_path).as_deref(), Some(DIFFERENT));
}

#[tokio::test]
async fn r2_3_lost_move_duplicate_verifies_despite_failed_temp_cleanup() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav.inject(Operation::Move, 1, Fault::LoseMoveResponse);
    f.run().await;
    let temp = f.engine.item(id).await.unwrap().temp_path.unwrap();
    f.dav.seed(&temp, ORIGINAL);
    f.dav
        .inject(Operation::Delete, 1, Fault::Error(ErrorKind::StorageFull));
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!((item.state, item.owned_remote), (Verified, false));
    assert_eq!(f.dav.bytes(&temp).as_deref(), Some(ORIGINAL));
    assert_eq!(f.engine.status().await.unwrap().paused_reason, None);
    f.engine.clock.advance(Duration::seconds(2));
    f.run().await;
    assert!(f.dav.bytes(&temp).is_none());
}

#[tokio::test]
async fn ios_planned_claims_are_fenced_and_can_be_released_without_an_attempt() {
    let f = Fixture::new().await;
    let id = f.enqueue("fence.jpg", ORIGINAL).await;
    let expired = f.engine.plan_external(id, "expired-plan").await.unwrap();
    f.engine.clock.advance(Duration::days(8));
    assert!(!ios_mark(&f.engine, "expired-plan", expired.claim_generation).await);

    let plan = f.engine.plan_external(id, "paused-plan").await.unwrap();
    assert!(f.engine.external_candidates().await.unwrap().is_empty());
    assert_eq!(
        f.engine
            .reconcile_external(&[("paused-plan".into(), plan.claim_generation)], &[])
            .await
            .unwrap(),
        0
    );
    f.engine
        .report_external_outcome("paused-plan", plan.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);
    f.engine
        .db(|store| store.set_paused_reason(Some(ErrorKind::StorageFull)))
        .await
        .unwrap();
    assert!(!ios_mark(&f.engine, "paused-plan", plan.claim_generation).await);
    assert!(!ios_release(&f.engine, "paused-plan", plan.claim_generation + 1).await);
    assert!(ios_release(&f.engine, "paused-plan", plan.claim_generation).await);
    let released = f.engine.item(id).await.unwrap();
    assert_eq!((released.state, released.attempt), (Queued, 0));

    f.engine.resume().await.unwrap();
    let replacement = f
        .engine
        .plan_external(id, "replacement-plan")
        .await
        .unwrap();
    assert!(!ios_mark(&f.engine, "paused-plan", plan.claim_generation).await);
    assert!(!ios_mark(&f.engine, "replacement-plan", plan.claim_generation).await);
    assert!(ios_mark(&f.engine, "replacement-plan", replacement.claim_generation).await);
    assert!(!ios_mark(&f.engine, "replacement-plan", replacement.claim_generation).await);
    assert!(!ios_release(&f.engine, "replacement-plan", replacement.claim_generation).await);
    assert_eq!(
        f.engine.external_candidates().await.unwrap(),
        vec![("replacement-plan".into(), replacement.claim_generation)]
    );
}

#[tokio::test]
async fn ios_indeterminate_readback_accepts_only_matching_bytes() {
    for found in [None, Some(DIFFERENT), Some(ORIGINAL)] {
        let f = Fixture::new().await;
        let id = f.enqueue("indeterminate.jpg", ORIGINAL).await;
        let plan = f.engine.plan_external(id, "os-job").await.unwrap();
        assert!(ios_mark(&f.engine, "os-job", plan.claim_generation).await);
        if let Some(bytes) = found {
            f.dav.seed_href(plan.url.path().into(), bytes);
        }
        ios_indeterminate(&f.engine, plan.claim_generation).await;
        let item = f.engine.item(id).await.unwrap();
        if found == Some(ORIGINAL) {
            assert!(!item.owned_remote);
            assert_eq!(
                f.engine
                    .verify_pending(CancellationToken::new())
                    .await
                    .unwrap()
                    .verified,
                1
            );
        } else {
            assert_eq!(
                (item.state, item.last_error_kind),
                (Interrupted, Some(ErrorKind::Transient))
            );
        }
    }
}

#[tokio::test]
async fn ios_indeterminate_readback_pauses_on_storage_or_authentication_errors() {
    for kind in [ErrorKind::StorageFull, ErrorKind::AuthRequired] {
        let f = Fixture::new().await;
        let id = f.enqueue("paused.jpg", ORIGINAL).await;
        let plan = f.engine.plan_external(id, "os-job").await.unwrap();
        assert!(ios_mark(&f.engine, "os-job", plan.claim_generation).await);
        f.dav.inject(Operation::Stat, 1, Fault::Error(kind));
        ios_indeterminate(&f.engine, plan.claim_generation).await;
        assert_eq!(f.engine.status().await.unwrap().paused_reason, Some(kind));
        assert_eq!(f.engine.item(id).await.unwrap().attempt, 0);
    }
}

#[tokio::test]
async fn ios_asset_locator_is_persisted_with_enqueue() {
    let f = Fixture::new().await;
    let id = ios_enqueue(&f.engine, "locator", "locator.jpg").await;
    let locator = f
        .engine
        .db(move |store| Ok(store.get(id)?.unwrap().source_locator))
        .await
        .unwrap();
    assert_eq!(locator.as_deref(), Some("opaque Photokit locator"));
}

#[tokio::test]
async fn ios_external_cursor_survives_a_duplicate_leaving_the_previous_page() {
    let f = Fixture::new().await;
    for (id, name) in [
        ("one", "one.jpg"),
        ("two", "two.jpg"),
        ("three", "three.jpg"),
    ] {
        ios_enqueue(&f.engine, id, name).await;
    }
    let first = ios_page(&f.engine, None, 1).await[0];
    let plan = f.engine.plan_external(first, "duplicate").await.unwrap();
    assert!(ios_mark(&f.engine, "duplicate", plan.claim_generation).await);
    f.dav.seed_href(plan.url.path().into(), ORIGINAL);
    f.engine
        .report_external_outcome("duplicate", plan.claim_generation, 412, None)
        .await
        .unwrap();
    assert_eq!(
        f.engine
            .verify_pending(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        1
    );
    let tail = ios_page(&f.engine, Some(first), 2).await;
    assert_eq!(tail.len(), 2);
    assert!(tail[0] > first && tail[1] > tail[0]);
}

async fn ios_mark(engine: &TestEngine, job: &str, generation: i64) -> bool {
    engine.mark_submitted(job, generation).await.unwrap()
}
async fn ios_release(engine: &TestEngine, job: &str, generation: i64) -> bool {
    engine.release_unsubmitted(job, generation).await.unwrap()
}
async fn ios_indeterminate(engine: &TestEngine, generation: i64) {
    engine
        .report_external_indeterminate("os-job", generation)
        .await
        .unwrap();
}
async fn ios_enqueue(engine: &TestEngine, source_id: &str, name: &str) -> ItemId {
    engine
        .enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photokit".into(),
                source_id: source_id.into(),
                source_locator: Some("opaque Photokit locator".into()),
                size: ORIGINAL.len() as u64,
                mtime: engine.clock.now(),
                hash: hash_reader(ORIGINAL, 256).unwrap().0,
            },
            name,
        )
        .await
        .unwrap()
}
async fn ios_page(engine: &TestEngine, after: Option<ItemId>, limit: u32) -> Vec<ItemId> {
    engine
        .external_eligible(after, limit)
        .await
        .unwrap()
        .into_iter()
        .map(|item| item.id)
        .collect()
}

/// Drives one item to `Failed` the way a NAS that stays unreachable does.
async fn exhaust_attempts(f: &Fixture, id: ItemId) {
    for _ in 0..8 {
        f.dav.inject(
            Operation::Put,
            f.dav.calls(Operation::Put).len() + 1,
            Fault::Error(ErrorKind::Transient),
        );
        f.run().await;
        f.engine.clock.advance(Duration::seconds(3600));
    }
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Failed);
}

#[tokio::test]
async fn adding_a_failed_file_again_uploads_it() {
    let f = Fixture::new().await;
    let id = f.enqueue("video.mp4", ORIGINAL).await;
    exhaust_attempts(&f, id).await;

    assert_eq!(f.enqueue("video.mp4", ORIGINAL).await, id);
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!((item.state, item.attempt), (Verified, 0));
    assert_eq!(f.dav.bytes(&f.path(id).await).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn adding_a_file_that_was_deleted_from_the_nas_backs_it_up_again() {
    let f = Fixture::new().await;
    let mut ids = vec![f.enqueue("photo.jpg", ORIGINAL).await];
    f.run().await;
    // Each time someone deletes it, adding it again makes a new record.
    for _ in 0..3 {
        let last = *ids.last().unwrap();
        assert_eq!(f.enqueue("photo.jpg", ORIGINAL).await, last);
        assert_eq!(
            f.engine.added_file(last).await.unwrap(),
            AddedFile::AlreadyBackedUp
        );
        f.dav.remove(&f.path(last).await);

        let again = f.enqueue("photo.jpg", ORIGINAL).await;
        assert!(!ids.contains(&again));
        assert_eq!(f.engine.added_file(again).await.unwrap(), AddedFile::Queued);
        // Adding it twice before the run changes nothing.
        assert_eq!(f.enqueue("photo.jpg", ORIGINAL).await, again);
        f.run().await;
        assert_eq!(f.dav.bytes(&f.path(again).await).unwrap(), ORIGINAL);
        ids.push(again);
    }
    // The verified records never change.
    for id in &ids {
        assert_eq!(f.engine.item(*id).await.unwrap().state, Verified);
    }
    assert_eq!(f.dav.files("/Files/").len(), 1);
}

#[tokio::test]
async fn a_backed_up_file_is_never_added_again_without_a_clear_answer_from_the_nas() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.run().await;
    let path = f.path(id).await;
    f.dav.remove(&path);
    let puts = f.dav.calls(Operation::Put).len();
    for kind in [
        ErrorKind::Transient,
        ErrorKind::AuthRequired,
        ErrorKind::Forbidden,
        ErrorKind::Permanent,
        ErrorKind::StorageFull,
    ] {
        for call in 1..=2 {
            let next = f.dav.calls(Operation::Stat).len() + call;
            f.dav.inject(Operation::Stat, next, Fault::Error(kind));
        }
        assert_eq!(f.enqueue("photo.jpg", ORIGINAL).await, id, "{kind:?}");
        assert_eq!(
            f.engine.added_file(id).await.unwrap(),
            AddedFile::Unchecked,
            "{kind:?}"
        );
    }
    // Something else now has the name. That isn't a missing file either.
    f.dav.seed(&path, &b"another file"[..]);
    assert_eq!(f.enqueue("photo.jpg", ORIGINAL).await, id);
    assert_eq!(
        f.engine.added_file(id).await.unwrap(),
        AddedFile::ReplacedOnNas
    );
    f.run().await;
    assert_eq!(f.dav.calls(Operation::Put).len(), puts);
}

#[tokio::test]
async fn a_routine_rescan_leaves_a_deleted_backup_deleted() {
    let f = Fixture::new().await;
    let first = f.enqueue("notes.txt", ORIGINAL).await;
    f.run().await;
    f.dav.remove(&f.path(first).await);
    // An edit is queued, then undone before it uploads.
    let edited = f.enqueue("notes.txt", b"an edited version").await;
    fs::write(f.source.path().join("notes.txt"), ORIGINAL).unwrap();
    let puts = f.dav.calls(Operation::Put).len();
    f.run().await;
    let edited = f.engine.item(edited).await.unwrap();
    assert_eq!((edited.state, edited.needs_rescan), (Failed, false));
    assert_eq!(f.dav.calls(Operation::Put).len(), puts);

    // A photo scan only passes over an asset, so it doesn't count as adding it.
    let scan = || {
        f.engine.enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photokit".into(),
                source_id: "asset".into(),
                source_locator: None,
                size: ORIGINAL.len() as u64,
                mtime: f.engine.clock.now(),
                hash: hash_reader(ORIGINAL, 256).unwrap().0,
            },
            "image.jpg",
        )
    };
    let photo = scan().await.unwrap();
    let plan = f.engine.plan_external(photo, "job").await.unwrap();
    f.engine
        .mark_submitted("job", plan.claim_generation)
        .await
        .unwrap();
    f.dav.seed(&f.path(photo).await, ORIGINAL);
    f.engine
        .report_external_outcome("job", plan.claim_generation, 201, None)
        .await
        .unwrap();
    f.run().await;
    assert_eq!(f.engine.item(photo).await.unwrap().state, Verified);
    f.dav.remove(&f.path(photo).await);
    assert_eq!(scan().await.unwrap(), photo);
}

#[tokio::test]
async fn a_re_added_file_that_changes_is_rescanned_like_any_other() {
    let f = Fixture::new().await;
    let first = f.enqueue("notes.txt", ORIGINAL).await;
    f.run().await;
    f.dav.remove(&f.path(first).await);
    let again = f.enqueue("notes.txt", ORIGINAL).await;
    let source = f.source.path().join("notes.txt");
    // Only the modification time changes, then the contents.
    fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    f.run().await;
    assert_eq!(f.engine.item(again).await.unwrap().state, Verified);
    assert_eq!(f.dav.files("/Files/"), [ORIGINAL]);

    f.dav.remove(&f.path(again).await);
    f.enqueue("notes.txt", ORIGINAL).await;
    fs::write(&source, DIFFERENT).unwrap();
    f.run().await;
    assert_eq!(f.dav.files("/Files/"), [DIFFERENT]);
    assert_eq!(
        f.engine.unfinished(None).await.unwrap(),
        Unfinished::default()
    );
}

#[tokio::test]
async fn adding_a_deleted_file_twice_at_once_makes_one_new_item() {
    let f = Fixture::new().await;
    let id = f.enqueue("photo.jpg", ORIGINAL).await;
    f.run().await;
    f.dav.remove(&f.path(id).await);
    let gates = [Arc::new(Gate::default()), Arc::new(Gate::default())];
    let stats = f.dav.calls(Operation::Stat).len();
    let mut adding = Vec::new();
    for (index, gate) in gates.iter().enumerate() {
        f.dav.inject(
            Operation::Stat,
            stats + 1 + index,
            Fault::BlockStatResponse(gate.clone()),
        );
        let engine = Arc::clone(&f.engine);
        let root = f.source.path().to_owned();
        adding.push(tokio::spawn(async move {
            engine.enqueue_file(&root, Path::new("photo.jpg")).await
        }));
        gate.reached().await;
    }
    for gate in &gates {
        gate.release();
    }
    let mut added = Vec::new();
    for task in adding {
        added.push(task.await.unwrap().unwrap());
    }
    assert_eq!(added[0], added[1]);
    assert_ne!(added[0], id);
}

#[tokio::test]
async fn many_assets_can_share_one_filename_in_a_month() {
    // iOS names the extra files of every edited photo the same way.
    let f = Fixture::new().await;
    let mut paths = std::collections::HashSet::new();
    for index in 0..150_u32 {
        let id = f
            .engine
            .enqueue_prehashed(
                PrehashedAsset {
                    source_kind: "photokit".into(),
                    source_id: format!("asset-{index}|7|0"),
                    source_locator: None,
                    size: 4,
                    mtime: f.engine.clock.now(),
                    hash: hash_reader(&index.to_le_bytes()[..], 256).unwrap().0,
                },
                "Adjustments.plist",
            )
            .await
            .unwrap_or_else(|error| panic!("asset {index}: {error}"));
        let path = f.path(id).await.to_string();
        assert!(path.ends_with(".plist"), "{path}");
        paths.insert(path);
    }
    assert_eq!(paths.len(), 150);
}

#[tokio::test]
async fn retry_failed_picks_up_files_that_failed_before_an_app_update() {
    let f = Fixture::new().await;
    let failed = f.enqueue("video.mp4", ORIGINAL).await;
    exhaust_attempts(&f, failed).await;
    let waiting = f.enqueue("waiting.txt", b"still queued").await;
    let database = f.database.path().join("state.sqlite");
    let Fixture {
        engine,
        dav,
        source: _source,
        database: _database,
    } = f;
    drop(engine);

    // A new process opens the store the old one left behind.
    let engine = Engine::new(
        Store::open(database).unwrap(),
        dav.clone(),
        ManualClock::new(OffsetDateTime::UNIX_EPOCH + Duration::days(1)),
        ZeroJitter,
        EngineConfig {
            device_id: Uuid::nil(),
            device_label: "test".into(),
            concurrency: 2,
        },
    );
    engine.recover().await.unwrap();
    assert_eq!(engine.item(waiting).await.unwrap().state, Queued);
    assert_eq!(engine.retry_failed(None).await.unwrap(), 1);
    engine
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    for id in [failed, waiting] {
        assert_eq!(engine.item(id).await.unwrap().state, Verified);
    }
    assert_eq!(engine.retry_failed(None).await.unwrap(), 0);
}

#[tokio::test]
async fn retry_failed_keeps_an_item_whose_partial_upload_cannot_be_deleted_yet() {
    let f = Fixture::new().await;
    let first = f.enqueue("first.bin", ORIGINAL).await;
    let second = f.enqueue("second.bin", ORIGINAL).await;
    for call in 1..=64 {
        f.dav
            .inject(Operation::Delete, call, Fault::Error(ErrorKind::Transient));
        f.dav
            .inject(Operation::Put, call, Fault::Error(ErrorKind::Transient));
    }
    // The engine cleans up before each retry, so force both straight to Failed.
    for id in [first, second] {
        let claimed = f
            .engine
            .db(|store| store.claim_engine_files(OffsetDateTime::UNIX_EPOCH, 1))
            .await
            .unwrap()
            .remove(0);
        assert!([first, second].contains(&claimed.id), "{id}");
        f.engine.fail(&claimed, ErrorKind::Permanent).await.unwrap();
    }
    assert_eq!(f.engine.retry_failed(None).await.unwrap(), 0);
    // One refused cleanup is enough to know the NAS isn't taking them.
    assert_eq!(f.dav.calls(Operation::Delete).len(), 1);
    for id in [first, second] {
        let item = f.engine.item(id).await.unwrap();
        assert_eq!(item.state, Failed);
        assert!(item.temp_path.is_some());
    }
    // Adding one again can't queue it yet either, and says so.
    assert_eq!(f.enqueue("first.bin", ORIGINAL).await, first);
    assert_eq!(
        f.engine.added_file(first).await.unwrap(),
        AddedFile::Waiting
    );
}

#[tokio::test]
async fn a_photo_scan_retries_failed_items_but_not_cancelled_ones() {
    let f = Fixture::new().await;
    let add = |id: &str, at: i64| {
        f.engine.enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photokit".into(),
                source_id: id.into(),
                source_locator: Some(format!("locator {at}")),
                size: ORIGINAL.len() as u64,
                mtime: OffsetDateTime::from_unix_timestamp(at).unwrap(),
                hash: hash_reader(ORIGINAL, 256).unwrap().0,
            },
            "image.jpg",
        )
    };
    let failed = add("failed", 0).await.unwrap();
    let cancelled = add("cancelled", 0).await.unwrap();
    let plan = f.engine.plan_external(failed, "job").await.unwrap();
    f.engine
        .mark_submitted("job", plan.claim_generation)
        .await
        .unwrap();
    f.engine
        .report_external_outcome("job", plan.claim_generation, 403, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(failed).await.unwrap().state, Failed);
    f.engine.cancel_item(cancelled).await.unwrap();

    assert_eq!(add("failed", 60).await.unwrap(), failed);
    assert_eq!(add("cancelled", 60).await.unwrap(), cancelled);
    let item = f.engine.item(failed).await.unwrap();
    assert_eq!(item.state, Queued);
    assert_eq!(item.source_mtime.unix_timestamp(), 60);
    assert_eq!(item.source_locator.as_deref(), Some("locator 60"));
    assert_eq!(f.engine.item(cancelled).await.unwrap().state, Cancelled);
}

#[tokio::test]
async fn a_failed_item_whose_names_were_all_taken_gets_its_own_name() {
    let f = Fixture::new().await;
    let add = |index: u32| {
        f.engine.enqueue_prehashed(
            PrehashedAsset {
                source_kind: "photokit".into(),
                source_id: format!("asset-{index}|7|0"),
                source_locator: None,
                size: 4,
                mtime: f.engine.clock.now(),
                hash: hash_reader(&index.to_le_bytes()[..], 256).unwrap().0,
            },
            "Adjustments.plist",
        )
    };
    let mut ids = Vec::new();
    for index in 0..101 {
        ids.push(add(index).await.unwrap());
    }
    let failed = ids[40];
    let plan = f.engine.plan_external(failed, "job").await.unwrap();
    f.engine
        .mark_submitted("job", plan.claim_generation)
        .await
        .unwrap();
    f.engine
        .report_external_outcome("job", plan.claim_generation, 403, None)
        .await
        .unwrap();
    // A failed item gives up its name, so the next asset takes it.
    let taken = f.path(failed).await;
    let next = add(101).await.unwrap();
    assert_eq!(f.path(next).await, taken);

    assert_eq!(f.engine.retry_failed(None).await.unwrap(), 1);
    let item = f.engine.item(failed).await.unwrap();
    assert_eq!((item.state, item.conflict_index), (Queued, 0));
    assert_ne!(item.remote_path, Some(taken));
    // Later conflicts continue from the new name, not the crowded one.
    assert_eq!(item.original_remote_path, item.remote_path);
    assert_eq!(add(40).await.unwrap(), failed);
}

#[tokio::test]
async fn copies_the_app_made_of_one_file_upload_once() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    // Each pick is its own source root, as on Android.
    let pick = |name: &str, bytes: &'static [u8]| {
        let root = imports.join(name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("video.mp4"), bytes).unwrap();
        let engine = Arc::clone(&f.engine);
        async move {
            engine
                .enqueue_file(&root, Path::new("video.mp4"))
                .await
                .unwrap()
        }
    };
    let mut failed = Vec::new();
    for name in ["a", "b", "c"] {
        failed.push(pick(name, ORIGINAL).await);
    }
    failed.push(pick("d", DIFFERENT).await);
    for _ in 0..failed.len() {
        let claimed = f
            .engine
            .db(|store| store.claim_engine_files(OffsetDateTime::UNIX_EPOCH, 1))
            .await
            .unwrap()
            .remove(0);
        f.engine.fail(&claimed, ErrorKind::Permanent).await.unwrap();
    }

    // One of the three equal copies, and the file with other content.
    assert_eq!(f.engine.retry_failed(Some(&imports)).await.unwrap(), 2);
    f.run().await;
    let verified = async |ids: &[ItemId]| {
        let mut count = 0;
        for id in ids {
            count += usize::from(f.engine.item(*id).await.unwrap().state == Verified);
        }
        count
    };
    assert_eq!(verified(&failed).await, 2);
    // The verified copy keeps standing in for the others on later runs.
    assert_eq!(f.engine.retry_failed(Some(&imports)).await.unwrap(), 0);
    // Files the user picked in place are separate sources, even with equal content.
    assert_eq!(f.engine.retry_failed(None).await.unwrap(), 2);
}

#[tokio::test]
async fn an_older_backup_never_stands_in_for_a_newer_failed_copy() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    let pick = |name: &str| {
        let root = imports.join(name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("video.mp4"), ORIGINAL).unwrap();
        let engine = Arc::clone(&f.engine);
        async move {
            engine
                .enqueue_file(&root, Path::new("video.mp4"))
                .await
                .unwrap()
        }
    };
    let old = pick("a").await;
    f.run().await;
    let old_path = f.path(old).await;
    // Someone deletes it on the NAS. Later the user picks the file again.
    f.dav.remove(&old_path);
    f.engine.clock.advance(Duration::days(30));
    let new = pick("b").await;
    f.dav.inject(
        Operation::Put,
        f.dav.calls(Operation::Put).len() + 1,
        Fault::Error(ErrorKind::Forbidden),
    );
    f.run().await;
    assert_eq!(f.engine.item(new).await.unwrap().state, Failed);

    assert_eq!(f.engine.retry_failed(Some(&imports)).await.unwrap(), 1);
    f.run().await;
    assert_eq!(f.engine.item(new).await.unwrap().state, Verified);
    assert_eq!(f.dav.bytes(&f.path(new).await).unwrap(), ORIGINAL);
}

#[tokio::test]
async fn a_run_that_cannot_reach_the_nas_reports_every_file_it_left_behind() {
    let f = Fixture::new().await;
    f.enqueue("done.jpg", ORIGINAL).await;
    f.run().await;
    let unfinished = async || f.engine.unfinished(None).await.unwrap();
    assert_eq!(unfinished().await, Unfinished::default());

    // The NAS drops off the network.
    let start = f.dav.calls(Operation::Put).len();
    for call in 1..=3 {
        f.dav.inject(
            Operation::Put,
            start + call,
            Fault::Error(ErrorKind::Transient),
        );
    }
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        f.enqueue(name, name.as_bytes()).await;
    }
    assert_eq!(
        unfinished().await,
        Unfinished {
            total: 3,
            alerts: 0
        }
    );
    f.run().await;
    let left = Unfinished {
        total: 3,
        alerts: 3,
    };
    assert_eq!(unfinished().await, left);

    f.engine.clock.advance(Duration::hours(1));
    f.run().await;
    assert_eq!(unfinished().await, Unfinished::default());
}

#[tokio::test]
async fn an_upload_that_could_not_be_verified_counts_as_not_backed_up() {
    let f = Fixture::new().await;
    f.enqueue("photo.jpg", ORIGINAL).await;
    f.dav
        .inject(Operation::Get, 1, Fault::Error(ErrorKind::Transient));
    f.run().await;
    assert_eq!(
        f.engine.unfinished(None).await.unwrap(),
        Unfinished {
            total: 1,
            alerts: 1
        }
    );
}

#[tokio::test]
async fn files_the_nas_refused_stay_counted_until_another_version_or_copy_covers_them() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    let pick = async |name: &str| {
        let root = imports.join(name);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("video.mp4"), ORIGINAL).unwrap();
        f.engine
            .enqueue_file(&root, Path::new("video.mp4"))
            .await
            .unwrap()
    };
    pick("a").await;
    f.dav
        .inject(Operation::Put, 1, Fault::Error(ErrorKind::Forbidden));
    f.run().await;
    let one = Unfinished {
        total: 1,
        alerts: 1,
    };
    assert_eq!(f.engine.unfinished(Some(&imports)).await.unwrap(), one);

    pick("b").await;
    f.run().await;
    let done = Unfinished::default();
    assert_eq!(f.engine.unfinished(Some(&imports)).await.unwrap(), done);
    // Without private copies, two paths are two files.
    assert_eq!(f.engine.unfinished(None).await.unwrap(), one);
}

#[tokio::test]
async fn an_edited_file_stops_counting_once_its_new_version_is_backed_up() {
    let f = Fixture::new().await;
    let old = f.enqueue("notes.txt", ORIGINAL).await;
    fs::write(
        f.source.path().join("notes.txt"),
        b"a longer second version",
    )
    .unwrap();
    f.run().await;
    assert_eq!(f.engine.item(old).await.unwrap().state, Failed);
    assert_eq!(f.engine.status().await.unwrap().backed_up(), 1);
    // The replaced version can never upload again, so later runs leave it alone.
    for _ in 0..2 {
        assert_eq!(
            f.engine.unfinished(None).await.unwrap(),
            Unfinished::default()
        );
        assert_eq!(f.engine.retry_failed(None).await.unwrap(), 0);
        f.run().await;
    }
}

/// Another account on the same NAS and device, like a second link makes.
fn relinked(f: &Fixture, database: &Path) -> TestEngine {
    Engine::new(
        Store::open(database).unwrap(),
        f.dav.clone(),
        ManualClock::new(f.engine.clock.now()),
        ZeroJitter,
        EngineConfig {
            device_id: Uuid::from_u128(database.to_str().unwrap().len() as u128 + 1),
            device_label: "relinked".into(),
            concurrency: 2,
        },
    )
}

/// Accounts that are known to be on this companion.
fn from<const N: usize>(paths: [&Path; N]) -> EarlierAccounts {
    EarlierAccounts {
        from: paths.map(Path::to_owned).into(),
        evidence: Vec::new(),
    }
}

async fn finish(engine: &TestEngine) {
    engine
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
}

/// The bytes of every backed-up file on the NAS, sorted.
fn stored(f: &Fixture) -> Vec<Bytes> {
    let mut files = f.dav.files("/Files/");
    files.sort();
    files
}

#[tokio::test]
async fn relinking_uploads_the_files_the_old_link_left_waiting_exactly_once() {
    let f = Fixture::new().await;
    f.enqueue("done.jpg", b"done").await;
    f.run().await;
    let gone = f.enqueue("cancelled.jpg", b"cancelled").await;
    f.engine.cancel_item(gone).await.unwrap();
    // One upload reaches the NAS but can't be verified, one is refused, one is
    // interrupted and one never starts.
    let get = f.dav.calls(Operation::Get).len() + 1;
    f.dav
        .inject(Operation::Get, get, Fault::Error(ErrorKind::Transient));
    let uploaded = f.enqueue("uploaded.jpg", b"uploaded").await;
    f.run().await;
    for (name, kind) in [
        ("refused.jpg", ErrorKind::Forbidden),
        ("interrupted.jpg", ErrorKind::Transient),
    ] {
        let put = f.dav.calls(Operation::Put).len() + 1;
        f.dav.inject(Operation::Put, put, Fault::Error(kind));
        f.enqueue(name, name.as_bytes()).await;
        f.run().await;
    }
    let queued = f.enqueue("queued.jpg", b"queued").await;
    assert_eq!(f.engine.item(uploaded).await.unwrap().state, Uploaded);

    // The device was revoked and linked again: a new database, the old one stays.
    let old = f.database.path().join("state.sqlite");
    let new = relinked(&f, &f.database.path().join("new.sqlite"));
    new.start().await.unwrap();
    assert_eq!(
        new.count_carry_over(from([&old]), None)
            .await
            .unwrap()
            .files,
        4
    );
    let puts = f.dav.calls(Operation::Put).len();
    assert_eq!(new.carry_over(from([&old]), None).await.unwrap().queued, 4);
    finish(&new).await;
    assert_eq!(new.status().await.unwrap().backed_up(), 4);
    // The one that was already on the NAS was only verified.
    assert_eq!(f.dav.calls(Operation::Put).len() - puts, 3);
    let expected: [&[u8]; 5] = [
        b"done",
        b"interrupted.jpg",
        b"queued",
        b"refused.jpg",
        b"uploaded",
    ];
    assert_eq!(stored(&f), expected);

    // The old account's records are exactly as they were.
    for (id, state) in [(uploaded, Uploaded), (queued, Queued), (gone, Cancelled)] {
        assert_eq!(f.engine.item(id).await.unwrap().state, state);
    }
    // Opening the app again finds nothing more to do.
    let again = new.carry_over(from([&old]), None).await.unwrap();
    assert_eq!(again.queued, 0);
    finish(&new).await;
    assert_eq!(stored(&f), expected);
}

#[tokio::test]
async fn an_interrupted_carry_over_continues_where_it_stopped() {
    let f = Fixture::new().await;
    let old = f.database.path().join("state.sqlite");
    let path = f.database.path().join("new.sqlite");
    let first = f.enqueue("first.jpg", b"first").await;
    let new = relinked(&f, &path);
    new.start().await.unwrap();
    assert_eq!(new.carry_over(from([&old]), None).await.unwrap().queued, 1);
    // The app dies here. Only part of the queue has moved.
    drop(new);
    let second = f.enqueue("second.jpg", b"second").await;
    let new = relinked(&f, &path);
    new.start().await.unwrap();
    assert_eq!(
        new.carry_over(from([&old]), None).await.unwrap().queued,
        1,
        "only the file that hadn't moved"
    );
    for id in [first, second] {
        assert_eq!(new.item(id).await.unwrap().state, Queued);
    }
    finish(&new).await;
    assert_eq!(stored(&f), [&b"first"[..], b"second"]);
}

#[tokio::test]
async fn a_third_link_uploads_nothing_twice_even_if_the_second_is_damaged() {
    for damaged in [false, true] {
        let f = Fixture::new().await;
        f.enqueue("moved.jpg", b"moved").await;
        let first = f.database.path().join("state.sqlite");
        let second = f.database.path().join("second.sqlite");
        let engine = relinked(&f, &second);
        engine.start().await.unwrap();
        engine.carry_over(from([&first]), None).await.unwrap();
        finish(&engine).await;
        let waiting = f.source.path().join("waiting.jpg");
        fs::write(&waiting, b"waiting").unwrap();
        engine
            .enqueue_file(f.source.path(), Path::new("waiting.jpg"))
            .await
            .unwrap();
        drop(engine);
        if damaged {
            for suffix in ["-wal", "-shm"] {
                let _ = fs::remove_file(format!("{}{suffix}", second.display()));
            }
            fs::write(&second, b"not a database").unwrap();
        }

        let puts = f.dav.calls(Operation::Put).len();
        let third = relinked(&f, &f.database.path().join("third.sqlite"));
        third.start().await.unwrap();
        // The damaged account comes first and must not hide the readable one.
        third
            .carry_over(from([&second, &first]), None)
            .await
            .unwrap();
        finish(&third).await;
        let new_uploads = f.dav.calls(Operation::Put).len() - puts;
        if damaged {
            assert_eq!(new_uploads, 0);
            assert_eq!(stored(&f), [&b"moved"[..]]);
        } else {
            assert_eq!(new_uploads, 1);
            assert_eq!(stored(&f), [&b"moved"[..], b"waiting"]);
        }
    }
}

#[tokio::test]
async fn private_copies_move_once_and_are_only_given_up_after_a_verified_backup() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    let pick = async |engine: &TestEngine, copy: &str, name: &str, bytes: &[u8]| {
        let root = imports.join(copy);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(name), bytes).unwrap();
        engine.enqueue_file(&root, Path::new(name)).await.unwrap()
    };
    let video = pick(&f.engine, "a", "video.mp4", ORIGINAL).await;
    let photo = pick(&f.engine, "b", "photo.jpg", DIFFERENT).await;
    let lost = pick(&f.engine, "c", "lost.jpg", b"lost").await;
    fs::remove_dir_all(imports.join("c")).unwrap();

    // Before anything moved, the user picked the video again on the new link.
    let new = relinked(&f, &f.database.path().join("new.sqlite"));
    new.start().await.unwrap();
    pick(&new, "d", "video.mp4", ORIGINAL).await;
    finish(&new).await;

    let old = from([&f.database.path().join("state.sqlite")]);
    let carried = new.carry_over(old.clone(), Some(&imports)).await.unwrap();
    assert_eq!(carried.queued, 1);
    let covered: Vec<_> = carried.covered.iter().map(|item| item.id).collect();
    assert_eq!(covered, [video]);
    assert!(new.item(photo).await.is_ok());
    // A copy that no longer exists has nothing to upload.
    assert!(new.item(lost).await.is_err());
    finish(&new).await;
    assert_eq!(stored(&f), [DIFFERENT, ORIGINAL]);
    // This never deletes anything itself.
    assert!(imports.join("a/video.mp4").exists());
}

#[tokio::test]
async fn two_failed_copies_of_one_file_move_as_one() {
    for relink in [false, true] {
        let f = Fixture::new().await;
        let imports = f.source.path().join("imports");
        let pick = async |copy: &str, name: &str, bytes: &[u8]| {
            let root = imports.join(copy);
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join(name), bytes).unwrap();
            f.engine.enqueue_file(&root, Path::new(name)).await.unwrap()
        };
        // The user picks the video again after it failed, and that fails too.
        for copy in ["a", "b"] {
            let id = pick(copy, "video.mp4", ORIGINAL).await;
            let put = f.dav.calls(Operation::Put).len() + 1;
            f.dav
                .inject(Operation::Put, put, Fault::Error(ErrorKind::Forbidden));
            f.run().await;
            assert_eq!(f.engine.item(id).await.unwrap().state, Failed);
            f.engine.clock.advance(Duration::minutes(1));
        }
        // Another file with the same name isn't a copy of it.
        let put = f.dav.calls(Operation::Put).len() + 1;
        f.dav
            .inject(Operation::Put, put, Fault::Error(ErrorKind::Forbidden));
        pick("c", "video.mp4", DIFFERENT).await;
        f.run().await;

        if relink {
            let new = relinked(&f, &f.database.path().join("new.sqlite"));
            new.start().await.unwrap();
            let old = from([&f.database.path().join("state.sqlite")]);
            let carried = new.carry_over(old.clone(), Some(&imports)).await.unwrap();
            assert_eq!(carried.queued, 2);
            // The next connection comes before the upload, and then after it.
            let again = new.carry_over(old.clone(), Some(&imports)).await.unwrap();
            assert_eq!((again.queued, again.covered.len()), (0, 0));
            finish(&new).await;
            let after = new.carry_over(old, Some(&imports)).await.unwrap();
            assert_eq!((after.queued, after.covered.len()), (0, 1));
        } else {
            assert_eq!(f.engine.retry_failed(Some(&imports)).await.unwrap(), 2);
            f.run().await;
        }
        assert_eq!(stored(&f), [DIFFERENT, ORIGINAL], "relink: {relink}");
    }
}

#[tokio::test]
async fn a_waiting_copy_moves_before_a_failed_one() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    let pick = async |copy: &str| {
        let root = imports.join(copy);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("video.mp4"), ORIGINAL).unwrap();
        f.engine
            .enqueue_file(&root, Path::new("video.mp4"))
            .await
            .unwrap()
    };
    let failed = pick("a").await;
    f.dav
        .inject(Operation::Put, 1, Fault::Error(ErrorKind::Forbidden));
    f.run().await;
    f.engine.clock.advance(Duration::minutes(1));
    let waiting = pick("b").await;
    let old = from([&f.database.path().join("state.sqlite")]);
    // If the waiting copy can't move, the failed one must not be left behind for it.
    for gone in [false, true] {
        if gone {
            fs::remove_dir_all(imports.join("b")).unwrap();
        }
        let new = relinked(&f, &f.database.path().join(format!("new-{gone}.sqlite")));
        new.start().await.unwrap();
        let carried = new.carry_over(old.clone(), Some(&imports)).await.unwrap();
        assert_eq!(carried.queued, 1);
        let moved = if gone { failed } else { waiting };
        assert_eq!(new.item(moved).await.unwrap().state, Queued);
    }
}

#[tokio::test]
async fn evidence_stops_moves_but_never_causes_one_or_gives_up_a_private_copy() {
    let f = Fixture::new().await;
    let imports = f.source.path().join("imports");
    let pick = async |engine: &TestEngine, copy: &str, name: &str| {
        let root = imports.join(copy);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(name), name).unwrap();
        engine.enqueue_file(&root, Path::new(name)).await.unwrap()
    };
    pick(&f.engine, "a", "sent.mp4").await;
    let shared = pick(&f.engine, "b", "shared.mp4").await;
    let needed = pick(&f.engine, "c", "needed.mp4").await;
    let mine = f.database.path().join("state.sqlite");

    // An account on a server that only repeats the companion ID. The user picked
    // the first file again there, and two more that never uploaded.
    let named = f.database.path().join("named.sqlite");
    let other = relinked(&f, &named);
    other.start().await.unwrap();
    pick(&other, "d", "sent.mp4").await;
    finish(&other).await;
    let theirs = pick(&other, "e", "theirs.mp4").await;
    pick(&other, "f", "needed.mp4").await;

    let earlier = EarlierAccounts {
        from: vec![mine.clone()],
        // Listing an account twice changes nothing.
        evidence: vec![named.clone(), mine.clone()],
    };
    let new = relinked(&f, &f.database.path().join("new.sqlite"));
    new.start().await.unwrap();
    let count = new.count_carry_over(earlier.clone(), Some(&imports)).await;
    assert_eq!(count.unwrap().files, 2);
    let carried = new.carry_over(earlier, Some(&imports)).await.unwrap();
    assert_eq!(carried.queued, 2);
    assert!(carried.covered.is_empty());
    assert!(carried.unreadable.is_empty());
    for id in [shared, needed] {
        assert_eq!(new.item(id).await.unwrap().state, Queued);
    }
    assert!(new.item(theirs).await.is_err());

    // Once the user confirms that account, its backup covers the other copy.
    let confirmed = from([&mine, &named]);
    let carried = new.carry_over(confirmed, Some(&imports)).await.unwrap();
    assert_eq!(carried.covered.len(), 1);
    assert!(new.item(theirs).await.is_ok());
}

#[tokio::test]
async fn accounts_that_cannot_be_read_are_reported_and_hold_nothing_up() {
    let f = Fixture::new().await;
    let id = f.enqueue("readable.jpg", b"readable").await;
    let old = f.database.path().join("state.sqlite");
    let garbage = f.database.path().join("garbage.sqlite");
    fs::write(&garbage, b"not a database").unwrap();
    // These open, but one record in each has a value that makes no sense.
    let mut damaged = Vec::new();
    for state in ["queued", "verified"] {
        let path = f.database.path().join(format!("{state}.sqlite"));
        let account = relinked(&f, &path);
        account.start().await.unwrap();
        account
            .enqueue_file(f.source.path(), Path::new("readable.jpg"))
            .await
            .unwrap();
        if state == "verified" {
            finish(&account).await;
        }
        drop(account);
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute("UPDATE items SET source_mtime = 'damaged'", [])
            .unwrap();
        damaged.push(path);
    }
    let unreadable = [vec![garbage], damaged].concat();
    for evidence in [false, true] {
        let new = relinked(
            &f,
            &f.database.path().join(format!("new-{evidence}.sqlite")),
        );
        new.start().await.unwrap();
        let mut earlier = EarlierAccounts {
            from: vec![old.clone()],
            evidence: unreadable.clone(),
        };
        if !evidence {
            earlier.from.append(&mut earlier.evidence);
        }
        let count = new.count_carry_over(earlier.clone(), None).await.unwrap();
        assert_eq!((count.files, count.unreadable), (1, unreadable.clone()));
        let carried = new.carry_over(earlier, None).await.unwrap();
        assert_eq!(
            (carried.queued, carried.unreadable),
            (1, unreadable.clone())
        );
        assert_eq!(new.item(id).await.unwrap().state, Queued);
    }
}

#[test]
fn only_a_shared_certificate_proves_the_same_companion() {
    use opennas_core::ContentHash;
    let companion = |id: Option<u128>, pin: u8| Companion {
        id: id.map(Uuid::from_u128),
        pin: ContentHash::from_bytes([pin; 32]),
    };
    let new = companion(Some(1), 1);
    for (old, expected) in [
        (companion(Some(1), 1), SameCompanion::Proven),
        // Linked before the app recorded companion IDs.
        (companion(None, 1), SameCompanion::Proven),
        // The certificate was replaced, or another server repeats a public ID.
        (companion(Some(1), 2), SameCompanion::Claimed),
        (companion(None, 2), SameCompanion::No),
        (companion(Some(2), 2), SameCompanion::No),
        // Two companions that were given one copied certificate.
        (companion(Some(2), 1), SameCompanion::No),
    ] {
        assert_eq!(same_companion(new, old), expected, "{old:?}");
        assert_eq!(same_companion(old, new), expected, "{old:?}");
    }
}

/// Fills `Files/<name>` and suffixes `from..=100` with live items.
async fn occupy_names(f: &Fixture, name: &str, from: u32) {
    for index in from..=100 {
        let root = f.source.path().join(format!("other-{index}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(name), index.to_le_bytes()).unwrap();
        f.engine.enqueue_file(&root, Path::new(name)).await.unwrap();
    }
}

#[tokio::test]
async fn a_conflict_below_the_last_suffix_still_ends_in_a_free_name() {
    let f = Fixture::new().await;
    let id = f.enqueue("video.mp4", ORIGINAL).await;
    let original = f.path(id).await;
    // The other sources take every remaining suffix, and the NAS already has
    // a different file under this item's own name.
    occupy_names(&f, "video.mp4", 1).await;
    f.dav.seed(&original, DIFFERENT);
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
    assert_eq!((item.state, item.conflict_index), (Failed, 0));

    assert_eq!(f.engine.retry_failed(None).await.unwrap(), 1);
    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
    assert_eq!(f.dav.bytes(&f.path(id).await).unwrap(), ORIGINAL);
    assert_eq!(f.dav.bytes(&original).unwrap(), DIFFERENT);
}

#[tokio::test]
async fn a_rescan_finds_a_free_name_when_every_suffix_is_taken() {
    let f = Fixture::new().await;
    let id = f.enqueue("video.mp4", ORIGINAL).await;
    // Same bytes, newer modification time: the upload fails and asks for a rescan.
    let file = fs::File::options()
        .write(true)
        .open(f.source.path().join("video.mp4"))
        .unwrap();
    file.set_modified(std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(60))
        .unwrap();
    let claimed = f
        .engine
        .db(|store| store.claim_engine_files(OffsetDateTime::UNIX_EPOCH, 1))
        .await
        .unwrap()
        .remove(0);
    let failed = f
        .engine
        .fail(&claimed, ErrorKind::SourceChanged)
        .await
        .unwrap();
    f.engine.clean_after_failure(&failed).await.unwrap();
    assert!(f.engine.item(id).await.unwrap().needs_rescan);
    occupy_names(&f, "video.mp4", 0).await;

    f.run().await;
    assert_eq!(f.engine.item(id).await.unwrap().state, Verified);
    assert_eq!(f.dav.bytes(&f.path(id).await).unwrap(), ORIGINAL);
}
