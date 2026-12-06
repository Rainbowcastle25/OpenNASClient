#![allow(clippy::unwrap_used)]

use std::{collections::HashMap, fs, path::Path, sync::Arc};

use bytes::Bytes;
use opennas_core::{
    Clock, ErrorKind, ManualClock, RemotePath, ZeroJitter, hash_reader, state::BackupState::*,
};
use opennas_protocol::OwnedRemoteObject;
use opennas_storage::{ClaimExecutor, Executor, Store, StoreError};
use tempfile::{TempDir, tempdir};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::{
    BackupError, CancellationToken, Engine, EngineConfig, ItemId, RestoreRequest, RestoreSelection,
    testing::{FakeTransport, Fault, Gate, Operation},
};

type TestEngine = Engine<FakeTransport, ManualClock, ZeroJitter>;
const ORIGINAL: &[u8] = b"original bytes";
const DIFFERENT: &[u8] = b"modified bytes";

struct Fixture {
    engine: Arc<TestEngine>,
    dav: FakeTransport,
    source: TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let dav = FakeTransport::default();
        let engine = Arc::new(Engine::new(
            Store::open_in_memory().unwrap(),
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
        }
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
    f.dav.seed(&old_temp, b"partial".as_slice());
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
    // Simulate process restart by resetting the coordinator startup gate while preserving the durable store.
    *f.engine.lifecycle.lock().await = false;
    let recovery = f.engine.recover().await.unwrap();
    assert_eq!(recovery.temp_paths, std::slice::from_ref(&temp));
    assert!(f.dav.bytes(&temp).is_none());
    f.run().await;
    let item = f.engine.item(id).await.unwrap();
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
    let orphan = OwnedRemoteObject::temp(Uuid::from_u128(1));
    let foreign = RemotePath::parse(".opennas/tmp/foreign.part").unwrap();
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
    assert!(f.dav.bytes(item.temp_path.as_ref().unwrap()).is_none());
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
    let directory = RemotePath::parse("foreign").unwrap();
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
        .report_external_outcome("wrong-job", 204, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);
    f.dav.seed(&f.path(id).await, ORIGINAL);
    f.engine
        .report_external_outcome("job-1", 204, Some("Authorization: Basic synthetic".into()))
        .await
        .unwrap();
    let uploaded = f.engine.item(id).await.unwrap();
    assert_eq!((uploaded.state, uploaded.owned_remote), (Uploaded, true));
    assert!(uploaded.etag.is_none());
    f.engine
        .report_external_outcome("job-1", 403, None)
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
    f.engine.plan_external(id, "job-1").await.unwrap();
    f.dav.seed(&path, DIFFERENT);
    f.engine
        .report_external_outcome("job-1", 412, None)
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
    f.engine.plan_external(id, "job-2").await.unwrap();
    f.engine
        .report_external_outcome("job-1", 201, None)
        .await
        .unwrap();
    assert_eq!(f.engine.item(id).await.unwrap().state, Transferring);
    f.dav.seed(&f.path(id).await, ORIGINAL);
    f.engine
        .report_external_outcome("job-2", 412, None)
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
    f.engine.plan_external(id, "expired").await.unwrap();
    f.dav.seed(&original, DIFFERENT);
    f.engine.clock.advance(Duration::days(8));
    *f.engine.lifecycle.lock().await = false;
    assert_eq!(f.engine.recover().await.unwrap().external_interrupted, 1);

    let next = f.engine.plan_external(id, "replacement").await.unwrap();
    let suffixed = original.with_conflict_suffix(2).unwrap();
    assert_eq!(
        next.url,
        suffixed.to_url(opennas_protocol::Transport::base_url(&f.dav))
    );
    assert_eq!(f.engine.item(id).await.unwrap().remote_path, Some(suffixed));
    f.engine
        .report_external_outcome("expired", 201, None)
        .await
        .unwrap();
    assert_eq!(
        f.engine.item(id).await.unwrap().external_job_id.as_deref(),
        Some("replacement")
    );
}
