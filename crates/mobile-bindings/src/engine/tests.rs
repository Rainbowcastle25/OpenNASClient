#![allow(clippy::unwrap_used)]

use std::path::Path;

use opennas_backup::testing::{FakeTransport, Fault, Gate, Operation};
use tempfile::tempdir;

use super::*;
use crate::{FfiErrorKind, FfiHashResult, FfiTrustConfig};

const HASH_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn config() -> FfiServerConfig {
    FfiServerConfig {
        base_url: "https://127.0.0.1/dav/test/".into(),
        trust: FfiTrustConfig::SystemRoots,
        device_label: "iPhone".into(),
    }
}

async fn fake_session(dav: FakeTransport) -> Arc<Session<FakeTransport>> {
    let store = Store::open_in_memory().unwrap();
    let config = EngineConfig {
        device_id: store.device_id(),
        device_label: "iPhone".into(),
        ..EngineConfig::default()
    };
    let engine = Engine::new(store, dav.clone(), SystemClock, RandomJitter, config);
    engine.start().await.unwrap();
    Arc::new(Session::new(engine, dav))
}

#[test]
fn streaming_asset_hasher_finishes_once() {
    let hasher = AssetHasher::new();
    hasher.update(b"a".to_vec()).unwrap();
    hasher.update(vec![]).unwrap();
    hasher.update(b"bc".to_vec()).unwrap();
    assert_eq!(
        hasher.finish(),
        Ok(FfiHashResult {
            sha256_hex: HASH_ABC.into(),
            size: 3
        })
    );
    assert_eq!(hasher.update(b"def".to_vec()), Err(FfiError::HashFinished));
    assert_eq!(hasher.finish(), Err(FfiError::HashFinished));
}

#[test]
fn invalid_server_config_redacts_input() {
    let mut config = config();
    config.base_url = "https://synthetic-user:synthetic-secret@127.0.0.1/dav/".into();
    let debug = format!("{config:?}");
    let error = MobileEngine::open("/unopened.db".into(), config, "iPhone".into()).unwrap_err();
    assert!(matches!(
        error,
        FfiError::Operation {
            kind: FfiErrorKind::InvalidInput,
            ..
        }
    ));
    let diagnostic = format!("{debug} {error:?} {error}");
    assert!(!diagnostic.contains("synthetic-secret"));
    assert!(!diagnostic.contains("synthetic-user"));
}

#[tokio::test]
async fn session_requires_recovery_and_surfaces_engine_lock_and_destination_errors() {
    let db = tempdir().unwrap();
    let db = db.path().join("mobile.sqlite").to_str().unwrap().to_owned();
    let open = |label: &str| MobileEngine::open(db.clone(), config(), label.into()).unwrap();
    let start = |engine: &Arc<MobileEngine>| {
        Arc::clone(engine).start_session("synthetic-user".into(), "synthetic-secret".into())
    };
    let owner = open("iPhone");
    assert_eq!(owner.status().await, Err(FfiError::SessionRequired));
    start(&owner).await.unwrap();
    assert_eq!(start(&owner).await, Err(FfiError::SessionAlreadyStarted));
    let contender = open("iPhone");
    assert_eq!(start(&contender).await, Err(FfiError::EngineBusy));
    drop(owner);
    assert_eq!(
        start(&open("other")).await,
        Err(FfiError::DestinationMismatch)
    );
    start(&contender).await.unwrap();
    let status = contender.status().await.unwrap();
    assert_eq!(status.backed_up, 0);
    assert_eq!(status.counts_by_state.len(), 9);
    assert!(status.counts_by_state.values().all(|&count| count == 0));
    assert!(contender.verified_items(0).await.unwrap().is_empty());
    assert!(
        contender
            .external_eligible(None, 100)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn fake_transport_exercises_hash_metadata_plan_and_verified_status() {
    let dav = FakeTransport::default();
    let runtime = MobileRuntime::new().unwrap();
    let session = fake_session(dav.clone()).await;
    let id = session
        .enqueue_asset(
            PrehashedAsset {
                source_kind: "photo".into(),
                source_id: "asset".into(),
                source_locator: Some("locator".into()),
                size: 3,
                mtime: OffsetDateTime::UNIX_EPOCH,
                hash: HASH_ABC.parse().unwrap(),
            },
            "photo.jpg".into(),
        )
        .await
        .unwrap();
    let plan = session
        .plan_external(id.clone(), "os-job".into())
        .await
        .unwrap();
    assert_eq!(plan.method, "PUT");
    assert_eq!(plan.headers.len(), 2);
    assert_eq!(plan.headers["If-None-Match"], "*");
    assert_eq!(plan.headers["X-OpenNAS-Transfer-Id"], id);
    assert!(
        session
            .engine
            .mark_submitted("os-job", plan.claim_generation)
            .await
            .unwrap()
    );
    let href = plan.url.strip_prefix("https://127.0.0.1").unwrap();
    dav.seed_href(href.into(), &b"abc"[..]);
    session
        .engine
        .report_external_outcome("os-job", plan.claim_generation, 201, None)
        .await
        .unwrap();
    assert_eq!(session.status().await.unwrap().backed_up, 0);
    assert_eq!(session.run(&runtime, true).await.unwrap().verified, 1);
    assert_eq!(session.status().await.unwrap().backed_up, 1);
}

#[tokio::test]
async fn cancel_run_settles_claim_and_the_next_run_gets_a_fresh_token() {
    let dav = FakeTransport::default();
    let runtime = MobileRuntime::new().unwrap();
    let session = fake_session(dav.clone()).await;
    let sources = tempdir().unwrap();
    std::fs::write(sources.path().join("file"), b"abc").unwrap();
    session
        .engine
        .enqueue_file(sources.path(), Path::new("file"))
        .await
        .unwrap();
    let gate = Arc::new(Gate::default());
    dav.inject(Operation::Put, 1, Fault::Block(Arc::clone(&gate)));
    let running = tokio::spawn({
        let session = Arc::clone(&session);
        let runtime = Arc::clone(&runtime);
        async move { session.run(&runtime, false).await }
    });
    gate.reached().await;
    assert_eq!(
        session.run(&runtime, false).await,
        Err(FfiError::RunInProgress)
    );
    session.cancel_run().unwrap();
    assert_eq!(running.await.unwrap().unwrap().interrupted, 1);
    assert_eq!(
        session.status().await.unwrap().counts_by_state["interrupted"],
        1
    );
    assert_eq!(session.status().await.unwrap().not_backed_up, 1);
    assert_eq!(session.run(&runtime, false).await.unwrap().verified, 1);
    assert_eq!(session.status().await.unwrap().backed_up, 1);
    assert_eq!(session.status().await.unwrap().not_backed_up, 0);
}

#[tokio::test]
async fn browse_validates_folder_hrefs() {
    let session = fake_session(FakeTransport::default()).await;
    assert!(
        session
            .browse(Some("/dav/test/.opennas/".into()))
            .await
            .is_err()
    );
    assert!(session.browse(Some("/dav/outside/".into())).await.is_err());
}

#[tokio::test]
async fn browse_reaches_everything_in_a_folder_of_thousands() {
    let dav = FakeTransport::default();
    for index in 0..3000 {
        dav.seed_href(format!("/dav/test/Photos/IMG_{index}.JPG"), &b"x"[..]);
    }
    dav.seed_href("/dav/test/Photos/Zoo/lion.jpg".into(), &b"x"[..]);
    let session = fake_session(dav).await;
    let listing = session
        .browse(Some("/dav/test/Photos".into()))
        .await
        .unwrap();
    assert_eq!(listing.entries.len(), 3001);
    assert_eq!(listing.entries[0].name, "Zoo");
    assert!(!listing.truncated);
}

#[tokio::test]
async fn download_saves_a_listed_file_and_refuses_reserved_paths() {
    let dav = FakeTransport::default();
    dav.seed_href("/dav/test/Family/note.txt".into(), &b"abc"[..]);
    let session = fake_session(dav).await;
    let folder = tempdir().unwrap();
    let cancel = CancellationToken::new();
    let download = |href: &str| session.download(href.into(), folder.path().to_owned(), &cancel);
    let saved = download("/dav/test/Family/note.txt").await.unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), b"abc");
    for href in [
        "/dav/test/.opennas/tmp/x",
        "/dav/outside/x",
        "/dav/test/Family",
    ] {
        assert!(download(href).await.is_err(), "{href}");
    }
    assert_eq!(session.status().await.unwrap().backed_up, 0);
}

#[tokio::test]
async fn pinned_accounts_never_plan_or_submit_os_uploads() {
    let db = tempdir().unwrap();
    let db = db.path().join("mobile.sqlite").to_str().unwrap().to_owned();
    let mut config = config();
    config.trust = FfiTrustConfig::PinnedLeafSha256 {
        sha256_hex: "3f".repeat(32),
    };
    let engine = MobileEngine::open(db.clone(), config.clone(), "iPhone".into()).unwrap();
    Arc::clone(&engine)
        .start_session("synthetic-user".into(), "synthetic-secret".into())
        .await
        .unwrap();
    let refused = |error| {
        assert!(matches!(
            error,
            FfiError::Operation {
                kind: FfiErrorKind::InvalidInput,
                ..
            }
        ));
    };
    let id = opennas_backup::ItemId::nil().to_string();
    refused(engine.plan_external(id, "job".into()).await.unwrap_err());
    refused(engine.mark_submitted("job".into(), 1).await.unwrap_err());
    let reporter = crate::ExternalReporter::open(db, config.clone()).unwrap();
    refused(reporter.mark_submitted("job".into(), 1).await.unwrap_err());

    config.trust = FfiTrustConfig::PinnedLeafSha256 {
        sha256_hex: "damaged".into(),
    };
    refused(MobileEngine::open("/unopened.db".into(), config, "iPhone".into()).unwrap_err());
}
