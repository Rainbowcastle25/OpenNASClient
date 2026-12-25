#![allow(clippy::unwrap_used)]

use std::{
    path::{Path, PathBuf},
    sync::Barrier,
    thread,
};

use time::macros::datetime;

use super::*;

const NOW: OffsetDateTime = datetime!(2026-12-06 12:00 UTC);
const HASH: ContentHash = ContentHash::from_bytes([1; 32]);
const OTHER_HASH: ContentHash = ContentHash::from_bytes([2; 32]);

struct TestDb(PathBuf);

impl TestDb {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("opennas-storage-{}", Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("state.sqlite")
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn open(path: impl AsRef<Path>) -> Store {
    Store::open(path).unwrap()
}

fn new_item(n: u128, created_at: OffsetDateTime) -> NewItem {
    NewItem {
        id: Uuid::from_u128(n),
        source_kind: "file".into(),
        source_id: format!("file-{n}"),
        source_locator: None,
        source_size: 1234,
        source_mtime: datetime!(1968-09-14 14:27:30.123456789 -04:00),
        created_at,
    }
}

fn discovered(store: &Store, n: u128, created_at: OffsetDateTime) -> ItemRecord {
    store.insert_discovered(new_item(n, created_at)).unwrap()
}

fn path(name: &str) -> RemotePath {
    RemotePath::parse(name).unwrap()
}

fn temp_path(id: Uuid) -> RemotePath {
    path(&format!(".opennas/tmp/{id}.part"))
}

fn patch_for(item: &ItemRecord, to: BackupState, at: OffsetDateTime) -> TransitionPatch {
    let mut patch = TransitionPatch::new(at);
    match to {
        Queued => {
            patch.local_sha256 = Some(HASH);
            patch.remote_path = Some(path(&format!("device/{}", item.source_id)));
        }
        Transferring => {
            patch.executor = Some(Executor::Engine);
            patch.temp_path = Some(temp_path(item.id));
        }
        Interrupted => {
            patch.last_error_kind = Some(ErrorKind::Transient);
            patch.next_attempt_at = Some(at);
        }
        Failed => {
            patch.last_error_kind = Some(ErrorKind::Permanent);
            patch.last_error_message =
                Some(SanitizedErrorMessage::from_safe_text("Source unavailable"));
        }
        Verified => patch.verified_sha256 = Some(HASH),
        _ => {}
    }
    patch
}

fn step(store: &mut Store, item: ItemRecord, to: BackupState, at: OffsetDateTime) -> ItemRecord {
    let patch = patch_for(&item, to, at);
    store.transition(item.id, item.state, to, patch).unwrap()
}

fn seed(store: &mut Store, n: u128, to: BackupState) -> ItemRecord {
    let mut item = discovered(store, n, NOW);
    let steps: &[BackupState] = match to {
        Discovered => &[],
        Queued => &[Queued],
        Transferring => &[Queued, Transferring],
        Interrupted => &[Queued, Transferring, Interrupted],
        Uploaded => &[Queued, Transferring, Uploaded],
        Verifying => &[Queued, Transferring, Uploaded, Verifying],
        Verified => &[Queued, Transferring, Uploaded, Verifying, Verified],
        Failed => &[Failed],
        Cancelled => &[Cancelled],
    };
    for &step_to in steps {
        item = step(store, item, step_to, NOW);
    }
    item
}

fn event_count(store: &Store, id: Uuid) -> i64 {
    store
        .conn
        .query_row(
            "SELECT count(*) FROM item_events WHERE item_id = ?1",
            [id.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn all_twenty_valid_transitions_update_the_item_and_append_one_event() {
    let valid = [
        (Discovered, Queued),
        (Discovered, Failed),
        (Discovered, Cancelled),
        (Queued, Transferring),
        (Queued, Verifying),
        (Queued, Cancelled),
        (Transferring, Uploaded),
        (Transferring, Interrupted),
        (Transferring, Failed),
        (Transferring, Cancelled),
        (Interrupted, Queued),
        (Interrupted, Failed),
        (Interrupted, Cancelled),
        (Uploaded, Verifying),
        (Verifying, Verified),
        (Verifying, Uploaded),
        (Verifying, Queued),
        (Verifying, Failed),
        (Failed, Queued),
        (Cancelled, Queued),
    ];
    let mut store = Store::open_in_memory().unwrap();
    let at = NOW + Duration::nanoseconds(1);
    for (i, (from, to)) in valid.into_iter().enumerate() {
        let original = seed(&mut store, i as u128, from);
        let count = event_count(&store, original.id);
        let generation = original.claim_generation;
        let result = step(&mut store, original, to, at);
        assert_eq!(result.state, to, "{from:?} -> {to:?}");
        assert_eq!(result.updated_at, at);
        assert_eq!(
            result.claim_generation,
            generation + i64::from(matches!(to, Transferring | Verifying))
        );
        assert_eq!(store.get(result.id).unwrap(), Some(result.clone()));
        assert_eq!(event_count(&store, result.id), count + 1);
        let event: (String, String, String, Option<String>) = store
            .conn
            .query_row(
                "SELECT from_state, to_state, at, error_kind
             FROM item_events WHERE item_id = ?1 ORDER BY id DESC LIMIT 1",
                [result.id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(event.0, from.as_str());
        assert_eq!(event.1, to.as_str());
        assert_eq!(event.2, timestamp(at).unwrap());
        assert_eq!(
            event.3.as_deref(),
            result
                .last_error_kind
                .map(error_kind_name)
                .transpose()
                .unwrap(),
        );
    }
}

#[test]
fn all_sixty_one_invalid_transitions_return_before_acquiring_a_writer_lock() {
    let db = TestDb::new();
    let mut blocker = open(db.path());
    let mut store = open(db.path());
    store.conn.busy_timeout(std::time::Duration::ZERO).unwrap();
    let _lock = blocker
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let mut invalid = 0;
    for from in BackupState::ALL {
        for to in BackupState::ALL {
            if !from.can_transition_to(to) {
                invalid += 1;
                assert!(matches!(
                    store.transition(Uuid::nil(), from, to, TransitionPatch::new(NOW)),
                    Err(StoreError::InvalidTransition { from: f, to: t }) if f == from && t == to
                ));
            }
        }
    }
    assert_eq!(invalid, 61);
    assert!(matches!(
        store.transition(Uuid::nil(), Discovered, Queued, TransitionPatch::new(NOW)),
        Err(StoreError::Database(rusqlite::ErrorCode::DatabaseBusy))
    ));
}

#[test]
fn stale_or_missing_item_reports_actual_state_without_an_event() {
    let mut store = Store::open_in_memory().unwrap();
    let item = seed(&mut store, 1, Queued);
    assert!(matches!(
        store.transition(item.id, Discovered, Queued, TransitionPatch::new(NOW)),
        Err(StoreError::Conflict {
            actual: Some(Queued)
        })
    ));
    assert!(matches!(
        store.transition(Uuid::nil(), Discovered, Queued, TransitionPatch::new(NOW)),
        Err(StoreError::Conflict { actual: None })
    ));
    assert_eq!(event_count(&store, item.id), 1);
    assert_eq!(store.get(item.id).unwrap(), Some(item));
}

#[test]
fn required_state_facts_are_enforced_and_failed_updates_leave_no_event() {
    let mut store = Store::open_in_memory().unwrap();
    let item = seed(&mut store, 1, Discovered);
    let mut patch = TransitionPatch::new(NOW);
    assert!(matches!(
        store.transition(item.id, Discovered, Queued, patch.clone()),
        Err(StoreError::MissingFact("local_sha256"))
    ));
    patch.local_sha256 = Some(HASH);
    assert!(matches!(
        store.transition(item.id, Discovered, Queued, patch),
        Err(StoreError::MissingFact("remote_path"))
    ));
    assert_eq!(event_count(&store, item.id), 0);

    let queued = step(&mut store, item, Queued, NOW);
    assert!(matches!(
        store.transition(queued.id, Queued, Transferring, TransitionPatch::new(NOW)),
        Err(StoreError::MissingFact("executor"))
    ));
    for (executor, missing) in [
        (Executor::Engine, "temp_path"),
        (Executor::External, "external_job_id"),
    ] {
        let mut patch = TransitionPatch::new(NOW);
        patch.executor = Some(executor);
        assert!(matches!(
            store.transition(queued.id, Queued, Transferring, patch),
            Err(StoreError::MissingFact(fact)) if fact == missing
        ));
    }

    let transferring = step(&mut store, queued, Transferring, NOW);
    let mut patch = TransitionPatch::new(NOW);
    assert!(matches!(
        store.transition(transferring.id, Transferring, Interrupted, patch.clone()),
        Err(StoreError::MissingFact("last_error_kind"))
    ));
    patch.last_error_kind = Some(ErrorKind::Transient);
    assert!(matches!(
        store.transition(transferring.id, Transferring, Interrupted, patch.clone()),
        Err(StoreError::MissingFact("next_attempt_at"))
    ));
    assert!(matches!(
        store.transition(transferring.id, Transferring, Failed, patch),
        Err(StoreError::MissingFact("last_error_message"))
    ));
    assert_eq!(event_count(&store, transferring.id), 2);
    assert_eq!(store.get(transferring.id).unwrap(), Some(transferring));
}

#[test]
fn verified_requires_matching_hashes_in_sql_and_cannot_be_rewritten() {
    let mut store = Store::open_in_memory().unwrap();
    let item = seed(&mut store, 1, Verifying);
    let mut patch = TransitionPatch::new(NOW);
    assert!(matches!(
        store.transition(item.id, Verifying, Verified, patch.clone()),
        Err(StoreError::MissingFact("verified_sha256"))
    ));
    patch.verified_sha256 = Some(OTHER_HASH);
    assert!(matches!(
        store.transition(item.id, Verifying, Verified, patch),
        Err(StoreError::HashMismatch)
    ));
    assert_eq!(event_count(&store, item.id), 4);
    let raw = store.conn.execute(
        "UPDATE items SET state = 'verified', verified_at = ?1, verified_sha256 = ?2 WHERE id = ?3",
        params![
            timestamp(NOW).unwrap(),
            OTHER_HASH.to_string(),
            item.id.to_string()
        ],
    );
    assert!(matches!(
        raw.map_err(StoreError::from),
        Err(StoreError::HashMismatch)
    ));
    assert_eq!(store.get(item.id).unwrap(), Some(item.clone()));
    let item = step(&mut store, item, Verified, NOW);
    assert!(item.state.is_backed_up());
    assert_eq!(item.verified_sha256, item.local_sha256);
    assert_eq!(item.verified_at, Some(NOW));
    assert!(matches!(
        store.transition(item.id, Verified, Queued, TransitionPatch::new(NOW)),
        Err(StoreError::InvalidTransition { .. })
    ));
}

#[test]
fn only_acknowledged_writes_confer_ownership_and_replanning_clears_it() {
    let mut store = Store::open_in_memory().unwrap();
    let engine = seed(&mut store, 1, Verifying);
    assert!(engine.owned_remote);
    let engine = step(&mut store, engine, Queued, NOW);
    assert!(!engine.owned_remote);
    assert_eq!(engine.attempt, 1);
    assert_eq!(engine.temp_path, None);
    assert_eq!(engine.uploaded_at, None);

    let queued = seed(&mut store, 2, Queued);
    let candidate = step(&mut store, queued, Verifying, NOW);
    assert!(!candidate.owned_remote);
    let verify_retry = step(&mut store, candidate, Uploaded, NOW + Duration::seconds(1));
    assert!(!verify_retry.owned_remote);
    assert_eq!(verify_retry.uploaded_at, Some(NOW));
}

#[test]
fn claim_is_atomic_across_connections_and_claims_each_ready_item_once() {
    for count in [1, 12] {
        let db = TestDb::new();
        let mut seed_store = open(db.path());
        for n in 1..=count {
            seed(&mut seed_store, n, Queued);
        }
        let one = open(db.path());
        let two = open(db.path());
        let barrier = Barrier::new(2);
        let (one, two) = thread::scope(|scope| {
            let race = |mut store: Store| {
                barrier.wait();
                store.claim_next(ClaimExecutor::Engine, NOW, 7).unwrap()
            };
            let one = scope.spawn(move || race(one));
            let two = scope.spawn(move || race(two));
            (one.join().unwrap(), two.join().unwrap())
        });

        if count == 1 {
            assert_eq!(one.is_empty(), !two.is_empty());
        }
        let mut ids = one
            .iter()
            .chain(&two)
            .map(|item| item.id)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        assert_eq!(ids, (1..=count).map(Uuid::from_u128).collect::<Vec<_>>());
        for item in one.iter().chain(&two) {
            assert_eq!(item.state, Transferring);
            assert_eq!(item.executor, Some(Executor::Engine));
            assert_eq!(item.claimed_at, Some(NOW));
            assert!(is_temp_path(item.temp_path.as_ref().unwrap()));
            assert_eq!(event_count(&seed_store, item.id), 2);
        }
    }
}

#[test]
fn claims_obey_due_time_age_order_limit_and_queue_pause() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let mut items = Vec::new();
    for (n, (created, due)) in [
        (NOW, None),
        (
            NOW - Duration::nanoseconds(2),
            Some(NOW + Duration::nanoseconds(1)),
        ),
        (NOW - Duration::nanoseconds(1), Some(NOW)),
    ]
    .into_iter()
    .enumerate()
    {
        let item = discovered(&store, n as u128, created);
        let mut patch = patch_for(&item, Queued, created);
        patch.next_attempt_at = due;
        items.push(
            store
                .transition(item.id, Discovered, Queued, patch)
                .unwrap(),
        );
    }
    store
        .set_paused_reason(Some(ErrorKind::AuthRequired))
        .unwrap();
    assert_eq!(
        store.paused_reason().unwrap(),
        Some(ErrorKind::AuthRequired)
    );
    assert!(
        store
            .claim_next(ClaimExecutor::Engine, NOW, 3)
            .unwrap()
            .is_empty()
    );
    store.set_paused_reason(None).unwrap();
    assert_eq!(store.paused_reason().unwrap(), None);
    let first = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].id, items[2].id);
    let second = store.claim_next(ClaimExecutor::Engine, NOW, 3).unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].id, items[0].id);
    let third = store
        .claim_next(ClaimExecutor::Engine, NOW + Duration::nanoseconds(1), 3)
        .unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].id, items[1].id);
}

#[test]
fn reclaims_use_fresh_temp_paths_and_only_retryable_attempts_increment_the_counter() {
    for (kind, attempts) in [
        (ErrorKind::Transient, 1),
        (ErrorKind::AuthRequired, 0),
        (ErrorKind::StorageFull, 0),
        (ErrorKind::Conflict, 0),
    ] {
        let mut store = Store::open_in_memory().unwrap();
        let queued = seed(&mut store, 1, Queued);
        store.new_transfer_id = || Uuid::from_u128(100);
        let mut first = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
        assert_eq!(
            first.pop().unwrap().temp_path,
            Some(path(&format!(
                ".opennas/tmp/{}/{}.part",
                store.device_id(),
                Uuid::from_u128(100)
            )))
        );

        let mut patch = TransitionPatch::new(NOW);
        patch.last_error_kind = Some(kind);
        patch.next_attempt_at = Some(NOW);
        let interrupted = store
            .transition(queued.id, Transferring, Interrupted, patch)
            .unwrap();
        let queued = step(&mut store, interrupted, Queued, NOW);
        assert_eq!(queued.attempt, attempts);

        store.new_transfer_id = || Uuid::from_u128(101);
        let mut second = store.claim_next(ClaimExecutor::Engine, NOW, 1).unwrap();
        assert_eq!(
            second.pop().unwrap().temp_path,
            Some(path(&format!(
                ".opennas/tmp/{}/{}.part",
                store.device_id(),
                Uuid::from_u128(101)
            )))
        );
    }
}

#[test]
fn external_claim_binds_the_os_job_to_its_planned_item() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let first = seed(&mut store, 1, Queued);
    let second = seed(&mut store, 2, Queued);
    let claim = ClaimExecutor::External {
        item_id: second.id,
        job_id: "job-2",
    };
    let result = store.claim_next(claim, NOW, 1).unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].id, second.id);
    assert_eq!(result[0].external_job_id.as_deref(), Some("job-2"));
    assert_eq!(result[0].executor, Some(Executor::External));
    assert_eq!(result[0].temp_path, None);
    assert_eq!(store.get(first.id).unwrap(), Some(first));
    assert_eq!(store.pending_external().unwrap(), result);
    assert!(store.claim_next(claim, NOW, 1).unwrap().is_empty());
}

#[test]
fn crash_recovery_handles_all_states_and_respects_external_timeout_boundary() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let items = BackupState::ALL
        .into_iter()
        .enumerate()
        .map(|(i, state)| seed(&mut store, i as u128, state))
        .collect::<Vec<_>>();
    let engine = items
        .iter()
        .find(|item| item.state == Transferring)
        .unwrap();
    let remote_candidate = seed(&mut store, 12, Queued);
    let remote_candidate = step(&mut store, remote_candidate, Verifying, NOW);
    let mut externals = Vec::new();
    for (n, claimed_at) in [
        (30, NOW - EXTERNAL_TIMEOUT - Duration::nanoseconds(1)),
        (31, NOW - EXTERNAL_TIMEOUT),
        (32, NOW),
    ] {
        let item = seed(&mut store, n, Queued);
        let job = format!("job-{n}");
        let claim = store
            .claim_next(
                ClaimExecutor::External {
                    item_id: item.id,
                    job_id: &job,
                },
                claimed_at,
                1,
            )
            .unwrap()
            .pop()
            .unwrap();
        assert!(
            store
                .mark_submitted(&job, claim.claim_generation, claimed_at)
                .unwrap()
        );
        externals.push(store.get(item.id).unwrap().unwrap());
    }

    let report = store.recover_after_crash(NOW).unwrap();
    assert_eq!(report.temp_paths, vec![engine.temp_path.clone().unwrap()]);
    assert_eq!(report.external_interrupted, 1);
    assert_eq!(report.verification_reset, 2);
    for item in items {
        let recovered = store.get(item.id).unwrap().unwrap();
        match item.state {
            Transferring => {
                assert_eq!(recovered.state, Interrupted);
                assert_eq!(recovered.last_error_kind, Some(ErrorKind::CrashRecovery));
                assert_eq!(recovered.next_attempt_at, Some(NOW));
                assert_eq!(recovered.temp_path, item.temp_path);
                assert_eq!(event_count(&store, item.id), 3);
            }
            Verifying => {
                assert_eq!(recovered.state, Uploaded);
                assert_eq!(recovered.uploaded_at, item.uploaded_at);
                assert!(recovered.owned_remote);
                assert_eq!(event_count(&store, item.id), 5);
            }
            _ => assert_eq!(recovered, item),
        }
    }
    let candidate = store.get(remote_candidate.id).unwrap().unwrap();
    assert_eq!(candidate.state, Uploaded);
    assert!(!candidate.owned_remote);
    let expired = store.get(externals[0].id).unwrap().unwrap();
    assert_eq!(expired.state, Interrupted);
    assert_eq!(expired.last_error_kind, Some(ErrorKind::CrashRecovery));
    assert_eq!(expired.next_attempt_at, Some(NOW));
    assert_eq!(store.pending_external().unwrap(), externals[1..]);
    assert_eq!(
        store.recover_after_crash(NOW).unwrap(),
        RecoveryReport::default()
    );
}

#[test]
fn audit_failure_rolls_back_every_recovery_update_and_event() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let engine = seed(&mut store, 1, Transferring);
    let verifying = seed(&mut store, 2, Verifying);
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER fail_audit BEFORE INSERT ON item_events WHEN NEW.to_state = 'uploaded'
         BEGIN SELECT RAISE(ABORT, 'injected event failure'); END;",
        )
        .unwrap();
    assert!(store.recover_after_crash(NOW).is_err());
    assert_eq!(event_count(&store, engine.id), 2);
    assert_eq!(event_count(&store, verifying.id), 4);
    assert_eq!(store.get(engine.id).unwrap(), Some(engine));
    assert_eq!(store.get(verifying.id).unwrap(), Some(verifying));
}

#[test]
fn invalid_temp_paths_cannot_be_persisted_or_returned_for_cleanup() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let queued = seed(&mut store, 1, Queued);
    let mut patch = patch_for(&queued, Transferring, NOW);
    patch.temp_path = Some(path(".opennas/tmp/foreign.part"));
    assert!(matches!(
        store.transition(queued.id, Queued, Transferring, patch),
        Err(StoreError::InvalidInput(_))
    ));
    let transferring = step(&mut store, queued, Transferring, NOW);
    store
        .conn
        .execute(
            "UPDATE items SET temp_path = 'device/foreign.jpg' WHERE id = ?1",
            [transferring.id.to_string()],
        )
        .unwrap();
    assert!(matches!(
        store.recover_after_crash(NOW),
        Err(StoreError::Corrupt)
    ));
    assert_eq!(event_count(&store, transferring.id), 2);
}

#[test]
fn live_paths_are_unique_and_terminal_failures_release_the_reservation() {
    for released in [Failed, Cancelled] {
        let mut store = Store::open_in_memory().unwrap();
        let first = seed(&mut store, 1, Transferring);
        let second = seed(&mut store, 2, Discovered);
        let mut patch = patch_for(&second, Queued, NOW);
        patch.remote_path = first.remote_path.clone();
        assert!(matches!(
            store.transition(second.id, Discovered, Queued, patch.clone()),
            Err(StoreError::RemotePathConflict)
        ));
        assert_eq!(event_count(&store, second.id), 0);
        let first = step(&mut store, first, released, NOW);
        let second = store
            .transition(second.id, Discovered, Queued, patch)
            .unwrap();
        assert_eq!(second.remote_path, first.remote_path);
        assert!(matches!(
            store.transition(first.id, released, Queued, TransitionPatch::new(NOW)),
            Err(StoreError::RemotePathConflict)
        ));
    }
}

#[test]
fn source_content_is_deduped_and_state_queries_are_paginated() {
    let mut store = Store::open_in_memory().unwrap();
    let input = new_item(1, NOW);
    let item = store.insert_discovered(input.clone()).unwrap();
    assert_eq!(item.source_size, input.source_size);
    assert_eq!(item.source_mtime, input.source_mtime);
    let first = step(&mut store, item, Queued, NOW);
    let second = store
        .insert_discovered(NewItem {
            id: Uuid::from_u128(2),
            ..input
        })
        .unwrap();
    let mut patch = TransitionPatch::new(NOW);
    patch.local_sha256 = Some(HASH);
    patch.remote_path = Some(path("device/new-version.jpg"));
    assert!(matches!(
        store.transition(second.id, Discovered, Queued, patch.clone()),
        Err(StoreError::DuplicateItem)
    ));
    patch.local_sha256 = Some(OTHER_HASH);
    let second = store
        .transition(second.id, Discovered, Queued, patch)
        .unwrap();
    assert_eq!(
        store
            .find_by_source("file", &first.source_id, HASH)
            .unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        store
            .find_by_source("file", &first.source_id, OTHER_HASH)
            .unwrap(),
        Some(second.clone())
    );
    assert_eq!(store.counts_by_state().unwrap()[&Queued], 2);
    assert_eq!(store.counts_by_state().unwrap()[&Verified], 0);
    assert_eq!(
        store
            .list_by_state(
                Queued,
                Page {
                    limit: 1,
                    offset: 0
                }
            )
            .unwrap(),
        vec![first]
    );
    assert_eq!(
        store
            .list_by_state(
                Queued,
                Page {
                    limit: 1,
                    offset: 1
                }
            )
            .unwrap(),
        vec![second]
    );
}

#[test]
fn failed_error_messages_are_sanitized_and_capped_at_512_unicode_characters() {
    let mut store = Store::open_in_memory().unwrap();
    let item = seed(&mut store, 1, Discovered);
    let mut patch = patch_for(&item, Failed, NOW);
    let message = "é\n\0".repeat(600);
    patch.last_error_message = Some(SanitizedErrorMessage::from_safe_text(&message));
    let failed = store
        .transition(item.id, Discovered, Failed, patch)
        .unwrap();
    assert_eq!(failed.last_error_message.unwrap().as_str(), "é".repeat(512));
    let stored: String = store
        .conn
        .query_row(
            "SELECT last_error_message FROM items WHERE id = ?1",
            [item.id.to_string()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(stored, "é".repeat(512));
}

#[test]
fn migrations_are_idempotent_and_file_pragmas_apply_on_each_open() {
    let db = TestDb::new();
    let mut store = open(db.path());
    let item = seed(&mut store, 1, Uploaded);
    for _ in 0..2 {
        drop(store);
        store = open(db.path());
        assert_eq!(store.get(item.id).unwrap(), Some(item.clone()));
        assert_eq!(event_count(&store, item.id), 3);
        let conn = &store.conn;
        assert_eq!(
            conn.query_row("SELECT version FROM schema_version", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            crate::schema::SCHEMA_VERSION
        );
        assert_eq!(
            conn.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        for (pragma, value) in [
            ("synchronous", 2),
            ("foreign_keys", 1),
            ("busy_timeout", 5_000),
        ] {
            assert_eq!(
                conn.pragma_query_value(None, pragma, |row| row.get::<_, i64>(0))
                    .unwrap(),
                value
            );
        }
    }
}

#[test]
fn newer_schema_fails_closed_without_migrating_it() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    raw.execute_batch("CREATE TABLE schema_version (version INTEGER PRIMARY KEY);")
        .unwrap();
    let supported = crate::schema::SCHEMA_VERSION;
    raw.execute("INSERT INTO schema_version VALUES (?1)", [supported + 1])
        .unwrap();
    assert!(matches!(
        Store::open(db.path()),
        Err(StoreError::NewerSchema {
            found,
            supported: actual,
        }) if found == supported + 1 && actual == supported
    ));
    assert_eq!(
        raw.query_row("SELECT version FROM schema_version", [], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        supported + 1
    );
    assert_eq!(
        raw.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'items'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        raw.pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
            .unwrap(),
        "delete"
    );
}

#[test]
fn corrupt_db_and_incomplete_schema_fail_closed() {
    let db = TestDb::new();
    let store = open(db.path());
    let item = discovered(&store, 1, NOW);
    store
        .conn
        .execute_batch("PRAGMA ignore_check_constraints = ON;")
        .unwrap();
    store
        .conn
        .execute(
            "UPDATE items SET source_size = -1 WHERE id = ?1",
            [item.id.to_string()],
        )
        .unwrap();
    drop(store);
    assert!(matches!(Store::open(db.path()), Err(StoreError::Corrupt)));

    let db = TestDb::new();
    let store = open(db.path());
    store
        .conn
        .execute_batch("DROP INDEX items_live_remote_path")
        .unwrap();
    drop(store);
    assert!(matches!(
        Store::open(db.path()),
        Err(StoreError::InvalidSchema)
    ));
}

#[test]
fn existing_item_events_are_append_only() {
    let mut store = Store::open_in_memory().unwrap();
    let item = seed(&mut store, 1, Queued);
    for sql in [
        "UPDATE item_events SET to_state = 'verified'",
        "DELETE FROM item_events",
        "INSERT OR REPLACE INTO item_events SELECT * FROM item_events",
    ] {
        assert!(store.conn.execute(sql, []).is_err());
    }
    assert_eq!(event_count(&store, item.id), 1);
}

#[test]
fn v1_migration_preserves_paths_and_retires_ambiguous_external_job_ids() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    raw.execute_batch(include_str!("schema_v1.sql")).unwrap();
    raw.execute("INSERT INTO schema_version VALUES (1)", [])
        .unwrap();
    let at = timestamp(NOW).unwrap();
    for (n, job, path) in [
        (1, "ambiguous", "device/first"),
        (2, "ambiguous", "device/second"),
        (3, "unique", "device/third"),
    ] {
        raw.execute(
            "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime,
                local_sha256, remote_path, state, executor, external_job_id, claimed_at,
                created_at, updated_at)
             VALUES (?1, 'photo', ?1, 1, ?2, ?3, ?4, 'transferring', 'external', ?5, ?2, ?2, ?2)",
            params![
                Uuid::from_u128(n).to_string(),
                at,
                HASH.to_string(),
                path,
                job
            ],
        )
        .unwrap();
    }
    drop(raw);
    let store = Store::open(db.path()).unwrap();
    assert!(store.pending_external_job("ambiguous").unwrap().is_none());
    let item = store.pending_external_job("unique").unwrap().unwrap();
    assert_eq!(item.id, Uuid::from_u128(3));
    assert_eq!(item.original_remote_path, item.remote_path);
    assert_eq!(item.conflict_index, 0);
}

#[test]
fn stale_job_cannot_commit_an_outcome_against_a_new_transferring_claim() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::nil()).unwrap();
    let queued = seed(&mut store, 1, Queued);
    let claim = |job_id| ClaimExecutor::External {
        item_id: queued.id,
        job_id,
    };
    let old = store
        .claim_next(claim("old"), NOW, 1)
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        store
            .mark_submitted("old", old.claim_generation, NOW)
            .unwrap()
    );
    let mut patch = TransitionPatch::new(NOW);
    patch.last_error_kind = Some(ErrorKind::Conflict);
    patch.next_attempt_at = Some(NOW);
    let interrupted = store
        .transition(queued.id, Transferring, Interrupted, patch)
        .unwrap();
    step(&mut store, interrupted, Queued, NOW);
    let current = store
        .claim_next(claim("new"), NOW, 1)
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        store
            .mark_submitted("new", current.claim_generation, NOW)
            .unwrap()
    );
    let current = store.get(queued.id).unwrap().unwrap();
    assert!(matches!(
        store.report_external_outcome(&old, ExternalOutcome::Uploaded(TransitionPatch::new(NOW))),
        Err(StoreError::Conflict {
            actual: Some(Transferring)
        })
    ));
    assert!(matches!(
        store.report_external_outcome(
            &old,
            ExternalOutcome::Duplicate {
                at: NOW,
                etag: None
            }
        ),
        Err(StoreError::Conflict { .. })
    ));
    assert_eq!(store.get(queued.id).unwrap(), Some(current));
}

#[test]
fn r3_1_v4_migration_preserves_identity_with_an_unbound_destination() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    for schema in [
        include_str!("schema_v1.sql"),
        include_str!("schema_v2.sql"),
        include_str!("schema_v3.sql"),
        include_str!("schema_v4.sql"),
    ] {
        raw.execute_batch(schema).unwrap();
    }
    raw.execute("INSERT INTO schema_version VALUES (4)", [])
        .unwrap();
    let device = Uuid::from_u128(21);
    raw.execute(
        "INSERT INTO store_identity (id, device_id) VALUES (1, ?1)",
        [device.to_string()],
    )
    .unwrap();
    drop(raw);

    let mut store = Store::open(db.path()).unwrap();
    assert_eq!(store.device_id(), device);
    let fingerprint: Option<String> = store
        .conn
        .query_row(
            "SELECT destination_fingerprint FROM store_identity WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(fingerprint, None);
    let owner = Uuid::from_u128(22);
    store
        .acquire_engine_lease_for_destination(owner, HASH)
        .unwrap();
    drop(store);

    let mut reopened = Store::open(db.path()).unwrap();
    let different = ContentHash::from_bytes([7; 32]);
    assert!(matches!(
        reopened.acquire_engine_lease_for_destination(owner, different),
        Err(StoreError::DestinationMismatch)
    ));
    assert!(matches!(
        reopened.ensure_engine_lease(),
        Err(StoreError::LeaseLost)
    ));
    reopened
        .acquire_engine_lease_for_destination(owner, HASH)
        .unwrap();
}

#[test]
fn r3_3_v5_migration_preserves_pending_quarantine_and_its_attempt_charge() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    for schema in [
        include_str!("schema_v1.sql"),
        include_str!("schema_v2.sql"),
        include_str!("schema_v3.sql"),
        include_str!("schema_v4.sql"),
        include_str!("schema_v5.sql"),
    ] {
        raw.execute_batch(schema).unwrap();
    }
    raw.execute("INSERT INTO schema_version VALUES (5)", [])
        .unwrap();
    raw.execute(
        "INSERT INTO store_identity (id, device_id) VALUES (1, ?1)",
        [Uuid::from_u128(21).to_string()],
    )
    .unwrap();
    let id = Uuid::from_u128(22);
    let at = timestamp(NOW).unwrap();
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime,
            local_sha256, remote_path, state, uploaded_at, attempt, quarantine_path, created_at, updated_at)
         VALUES (?1, 'file', ?1, 1, ?2, ?3, 'device/file', 'uploaded', ?2, 1, '.opennas/quarantine/copy', ?2, ?2)",
        params![id.to_string(), at, HASH.to_string()],
    ).unwrap();
    drop(raw);

    let store = Store::open(db.path()).unwrap();
    let metadata: (String, Option<String>, Option<String>) = store
        .conn
        .query_row(
            "SELECT quarantine_intent_path, quarantine_path, quarantine_sha256 FROM items WHERE id = ?1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(metadata, (".opennas/quarantine/copy".into(), None, None));
    assert_eq!(store.get(id).unwrap().unwrap().attempt, 1);
}

#[test]
fn f2_f3_v2_migration_persists_identity_and_initializes_claim_facts() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    raw.execute_batch(include_str!("schema_v1.sql")).unwrap();
    raw.execute_batch(include_str!("schema_v2.sql")).unwrap();
    raw.execute("INSERT INTO schema_version VALUES (2)", [])
        .unwrap();
    let id = Uuid::from_u128(20).to_string();
    let at = timestamp(NOW).unwrap();
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime,
              local_sha256, remote_path, state, executor, temp_path, claimed_at, created_at, updated_at)
         VALUES (?1, 'file', ?1, 1, ?2, ?3, 'device/file', 'transferring', 'engine', ?4, ?2, ?2, ?2)",
        params![id, at, HASH.to_string(), temp_path(Uuid::from_u128(21)).to_string()],
    ).unwrap();
    drop(raw);
    let store = Store::open(db.path()).unwrap();
    assert_eq!(
        store
            .conn
            .query_row("SELECT version FROM schema_version", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        crate::schema::SCHEMA_VERSION
    );
    let read_identity = |store: &Store| {
        store
            .conn
            .query_row(
                "SELECT device_id FROM store_identity WHERE id = 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
            .parse::<Uuid>()
            .unwrap()
    };
    let device_id = read_identity(&store);
    assert_ne!(device_id, Uuid::nil());
    let facts = store
        .conn
        .query_row(
            "SELECT claim_generation, final_etag, orphaned_corrupt_path, needs_rescan,
                final_write_pending, quarantine_intent_path, cleanup_failures FROM items WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, bool>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, u32>(6)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(facts, (0, None, None, false, false, None, 0));
    assert_eq!(read_identity(&Store::open(db.path()).unwrap()), device_id);
    assert_ne!(read_identity(&Store::open_in_memory().unwrap()), device_id);
}

#[test]
fn r2_2_engine_lock_requires_ownership_and_persists_diagnostic_generation() {
    let db = TestDb::new();
    let mut first = Store::open(db.path()).unwrap();
    let mut next = Store::open(db.path()).unwrap();
    assert!(matches!(
        next.recover_after_crash(NOW),
        Err(StoreError::LeaseLost)
    ));
    let first_owner = Uuid::from_u128(1);
    let next_owner = Uuid::from_u128(2);
    first.acquire_engine_lease(first_owner).unwrap();
    first.acquire_engine_lease(first_owner).unwrap();
    assert!(matches!(
        next.acquire_engine_lease(next_owner),
        Err(StoreError::LeaseBusy)
    ));
    drop(first);
    next.acquire_engine_lease(next_owner).unwrap();
    next.ensure_engine_lease().unwrap();
    let diagnostic: (String, i64) = next
        .conn
        .query_row(
            "SELECT owner_id, generation FROM engine_lease WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(diagnostic, (next_owner.to_string(), 2));
}

#[test]
fn r2_2_non_holder_can_only_report_external_outcomes() {
    let db = TestDb::new();
    let mut holder = Store::open(db.path()).unwrap();
    let mut extension = Store::open(db.path()).unwrap();
    holder.acquire_engine_lease(Uuid::nil()).unwrap();
    let item = seed(&mut holder, 1, Queued);
    let claim = holder
        .claim_next(
            ClaimExecutor::External {
                item_id: item.id,
                job_id: "os-job",
            },
            NOW,
            1,
        )
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        extension
            .mark_submitted("os-job", claim.claim_generation, NOW)
            .unwrap()
    );
    let claim = holder.get(item.id).unwrap().unwrap();
    assert!(matches!(
        extension.transition_guarded(&claim, Cancelled, TransitionPatch::new(NOW)),
        Err(StoreError::LeaseLost)
    ));
    assert!(matches!(
        extension.accept_duplicate(&claim, NOW, None),
        Err(StoreError::LeaseLost)
    ));
    let candidates = vec![("os-job".to_owned(), claim.claim_generation)];
    assert!(matches!(
        extension.reconcile_external(NOW, &candidates, &[]),
        Err(StoreError::LeaseLost)
    ));
    assert!(matches!(
        extension.expire_external(NOW + Duration::days(8)),
        Err(StoreError::LeaseLost)
    ));
    let other = seed(&mut holder, 2, Queued);
    assert!(matches!(
        extension.claim_next(
            ClaimExecutor::External {
                item_id: other.id,
                job_id: "new-job"
            },
            NOW,
            1
        ),
        Err(StoreError::LeaseLost)
    ));
    assert_eq!(holder.get(item.id).unwrap(), Some(claim.clone()));
    extension
        .report_external_outcome(&claim, ExternalOutcome::Uploaded(TransitionPatch::new(NOW)))
        .unwrap();
    assert_eq!(holder.get(item.id).unwrap().unwrap().state, Uploaded);
}

#[test]
fn r2_4_r2_5_v3_upgrade_preserves_pending_rescans_and_engine_generation() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    raw.execute_batch(include_str!("schema_v1.sql")).unwrap();
    raw.execute_batch(include_str!("schema_v2.sql")).unwrap();
    raw.execute_batch(include_str!("schema_v3.sql")).unwrap();
    raw.execute("INSERT INTO schema_version VALUES (3)", [])
        .unwrap();
    let owner = Uuid::from_u128(10).to_string();
    let device = Uuid::from_u128(11);
    raw.execute(
        "INSERT INTO store_identity VALUES (1, ?1)",
        [device.to_string()],
    )
    .unwrap();
    let at = timestamp(NOW).unwrap();
    raw.execute(
        "UPDATE engine_lease SET owner_id = ?1, generation = 9, heartbeat_at = ?2",
        params![owner, at],
    )
    .unwrap();
    let id = Uuid::from_u128(12);
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime, state,
              local_sha256, remote_path, last_error_kind, last_error_message, needs_rescan,
              claim_generation, created_at, updated_at)
         VALUES (?1, 'file', ?1, 1, ?2, 'failed', ?3, 'device/file', 'source_changed',
              'Source changed', 1, 3, ?2, ?2)",
        params![id.to_string(), at, HASH.to_string()],
    )
    .unwrap();
    let external = Uuid::from_u128(13);
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime, state,
              local_sha256, remote_path, executor, external_job_id, uploaded_at, created_at,
              updated_at, owned_remote, final_etag)
         VALUES (?1, 'file', ?1, 1, ?2, 'uploaded', ?3, 'device/external', 'external',
              'old-os-job', ?2, ?2, ?2, 1, ?4)",
        params![
            external.to_string(),
            at,
            HASH.to_string(),
            "\"v3-final-validator\""
        ],
    )
    .unwrap();
    drop(raw);
    let store = Store::open(db.path()).unwrap();
    assert_eq!(store.device_id(), device);
    let (pending, due, failures, temp_etag): (bool, String, u32, Option<String>) = store.conn.query_row(
        "SELECT needs_rescan, rescan_due_at, rescan_failures, temp_etag FROM items WHERE id = ?1",
        [id.to_string()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    ).unwrap();
    assert_eq!((pending, due, failures, temp_etag), (true, at, 1, None));
    assert_eq!(store.get(id).unwrap().unwrap().claim_generation, 3);
    let external = store.get(external).unwrap().unwrap();
    assert_eq!(external.state, Uploaded);
    assert!(external.owned_remote);
    assert!(external.final_etag.is_none());
    let diagnostic: (String, i64) = store
        .conn
        .query_row(
            "SELECT owner_id, generation FROM engine_lease WHERE id = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(diagnostic, (owner, 9));
    let heartbeat: u32 = store
        .conn
        .query_row(
            "SELECT count(*) FROM pragma_table_info('engine_lease') WHERE name = 'heartbeat_at'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(heartbeat, 0);
}

#[test]
fn ios_v6_migration_preserves_legacy_submissions_and_allows_absent_locators() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    for schema in [
        include_str!("schema_v1.sql"),
        include_str!("schema_v2.sql"),
        include_str!("schema_v3.sql"),
        include_str!("schema_v4.sql"),
        include_str!("schema_v5.sql"),
        include_str!("schema_v6.sql"),
    ] {
        raw.execute_batch(schema).unwrap();
    }
    raw.execute("INSERT INTO schema_version VALUES (6)", [])
        .unwrap();
    raw.execute(
        "INSERT INTO store_identity (id, device_id) VALUES (1, ?1)",
        [Uuid::from_u128(23).to_string()],
    )
    .unwrap();
    let id = Uuid::from_u128(24).to_string();
    let at = timestamp(NOW).unwrap();
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime,
            local_sha256, remote_path, state, executor, external_job_id, claim_generation,
            claimed_at, created_at, updated_at)
         VALUES (?1, 'photokit', 'asset', 1, ?2, ?3, 'device/asset', 'transferring',
                 'external', 'legacy-job', 4, ?2, ?2, ?2)",
        params![id, at, HASH.to_string()],
    )
    .unwrap();
    raw.execute("INSERT INTO external_jobs VALUES ('legacy-job', ?1)", [&id])
        .unwrap();
    drop(raw);

    let store = Store::open(db.path()).unwrap();
    let locator: Option<String> = store
        .conn
        .query_row(
            "SELECT source_locator FROM items WHERE id = ?1",
            [&id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(locator, None);
    assert_eq!(
        store.external_candidates().unwrap(),
        vec![("legacy-job".into(), 4)]
    );
}

#[test]
fn v7_migration_keeps_waiting_items_and_starts_without_a_companion() {
    let db = TestDb::new();
    let raw = Connection::open(db.path()).unwrap();
    for schema in [
        include_str!("schema_v1.sql"),
        include_str!("schema_v2.sql"),
        include_str!("schema_v3.sql"),
        include_str!("schema_v4.sql"),
        include_str!("schema_v5.sql"),
        include_str!("schema_v6.sql"),
        include_str!("schema_v7.sql"),
    ] {
        raw.execute_batch(schema).unwrap();
    }
    raw.execute("INSERT INTO schema_version VALUES (7)", [])
        .unwrap();
    raw.execute(
        "INSERT INTO store_identity (id, device_id) VALUES (1, ?1)",
        [Uuid::from_u128(7).to_string()],
    )
    .unwrap();
    raw.execute(
        "INSERT INTO items (id, source_kind, source_id, source_size, source_mtime, local_sha256,
            remote_path, state, created_at, updated_at)
         VALUES (?1, 'file', 'root', 1, ?2, ?3, 'Files/a', 'queued', ?2, ?2)",
        params![
            Uuid::from_u128(1).to_string(),
            timestamp(NOW).unwrap(),
            HASH.to_string()
        ],
    )
    .unwrap();
    drop(raw);

    let store = open(db.path());
    assert_eq!(store.device_id(), Uuid::from_u128(7));
    assert_eq!(store.waiting_files().unwrap().len(), 1);
    assert_eq!(store.companion().unwrap(), None);

    let known = Companion {
        id: Some(Uuid::from_u128(9)),
        pin: HASH,
    };
    store.record_companion(known).unwrap();
    // The NAS didn't answer the second time. That never erases the ID.
    store
        .record_companion(Companion {
            id: None,
            pin: HASH,
        })
        .unwrap();
    assert_eq!(store.companion().unwrap(), Some(known));
    assert_eq!(store.earlier_link(OTHER_HASH).unwrap(), None);
    for answer in [false, true] {
        store.record_earlier_link(OTHER_HASH, answer).unwrap();
        assert_eq!(store.earlier_link(OTHER_HASH).unwrap(), Some(answer));
    }
    assert!(store.report_damage(OTHER_HASH).unwrap());
    assert!(!store.report_damage(OTHER_HASH).unwrap());
    // Reporting damage is not an answer.
    assert_eq!(store.earlier_link(OTHER_HASH).unwrap(), Some(true));
}

#[test]
fn the_latest_repeat_of_a_source_version_is_found_and_neighbours_are_not() {
    let mut store = Store::open_in_memory().unwrap();
    store.acquire_engine_lease(Uuid::new_v4()).unwrap();
    let mut add = |n: u128, source_id: &str, hash: ContentHash| {
        let mut item = new_item(n, NOW);
        item.source_id = source_id.into();
        let mut patch = TransitionPatch::new(NOW);
        patch.local_sha256 = Some(hash);
        patch.remote_path = Some(path(&format!("Files/{n}")));
        store.insert_planned(&item, &patch, None).unwrap()
    };
    let first = add(1, "/photos\0a.jpg", HASH);
    assert_eq!(
        first.next_source_id().as_deref(),
        Some("/photos\0a.jpg\x001")
    );
    add(2, "/photos\0a.jpg\x002", HASH);
    // Ten sorts before two as text.
    let last = add(3, "/photos\0a.jpg\x0010", HASH);
    add(4, "/photos\0a.jpg\x0011", OTHER_HASH);
    add(5, "/photos\0a.jpg2", HASH);
    add(6, "/photos\0a.jp", HASH);
    let find = |source_id: &str| {
        let found = store.find_latest_by_source("file", source_id, HASH);
        found.unwrap().map(|item| item.id)
    };
    assert_eq!(find("/photos\0a.jpg"), Some(last.id));
    assert_eq!(find("/photos\0a.jp"), Some(Uuid::from_u128(6)));
    assert_eq!(find("/photos\0a"), None);
    assert_eq!(
        last.next_source_id().as_deref(),
        Some("/photos\0a.jpg\x0011")
    );
    assert_eq!(
        split_file_source(&last.source_id),
        Some(("/photos", "a.jpg"))
    );
}
