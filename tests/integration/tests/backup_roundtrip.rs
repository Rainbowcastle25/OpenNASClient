#![allow(clippy::unwrap_used)]

use std::{env, fs, path::Path};

use opennas_backup::{
    AddedFile, CancellationToken, Engine, EngineConfig, RestoreRequest, RestoreSelection,
};
use opennas_core::{
    Credentials, ErrorKind, Secret, ServerConfig, SystemClock, TrustConfig, ZeroJitter,
    state::BackupState,
};
use opennas_protocol::{Transport, WebDavTransport};
use opennas_storage::{Page, Store};
use tempfile::{TempDir, tempdir};

type BackupEngine = Engine<WebDavTransport, SystemClock, ZeroJitter>;
const PHOTO: &str = "nested/IMG 1.jpg";

struct Fixture {
    db: TempDir,
    source: TempDir,
    transport: WebDavTransport,
    config: EngineConfig,
}

impl Fixture {
    fn new(password: Option<&str>) -> Self {
        let url = env::var("OPENNAS_TEST_WEBDAV_URL").unwrap();
        assert_eq!(url, "https://127.0.0.1:8443/dav/test/");
        let transport = WebDavTransport::new(
            ServerConfig {
                base_url: url.parse().unwrap(),
                trust: TrustConfig::CustomCaPem(
                    fs::read_to_string(env::var_os("OPENNAS_TEST_CA").unwrap()).unwrap(),
                ),
                device_label: "backup-integration".into(),
            },
            Credentials {
                username: env::var("OPENNAS_TEST_WEBDAV_USER").unwrap(),
                password: Secret::new(
                    password
                        .map(str::to_owned)
                        .unwrap_or_else(|| env::var("OPENNAS_TEST_WEBDAV_PASSWORD").unwrap()),
                ),
            },
        )
        .unwrap();
        Self {
            db: tempdir().unwrap(),
            source: tempdir().unwrap(),
            transport,
            config: EngineConfig {
                device_label: "backup-integration".into(),
                ..EngineConfig::default()
            },
        }
    }

    async fn engine(&self, db: &str) -> BackupEngine {
        let engine = Engine::new(
            self.store(db),
            self.transport.clone(),
            SystemClock,
            ZeroJitter,
            self.config.clone(),
        );
        engine.recover().await.unwrap();
        engine
    }

    fn store(&self, db: &str) -> Store {
        Store::open(self.db.path().join(db)).unwrap()
    }

    fn write_photo(root: &Path, content: &[u8]) {
        let target = root.join(PHOTO);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, content).unwrap();
    }
}

#[tokio::test]
async fn uploads_verifies_and_restores_five_mib_of_deterministic_bytes() {
    let f = Fixture::new(None);
    let engine = f.engine("backup.db").await;
    let content: Vec<u8> = (0..5 * 1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect();
    Fixture::write_photo(f.source.path(), &content);
    let id = engine
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    let run = engine
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((run.uploaded, run.verified), (1, 1));

    let item = f.store("backup.db").get(id).unwrap().unwrap();
    let target = item.remote_path.unwrap();
    let dest = tempdir().unwrap();
    let restored = engine
        .restore(
            RestoreRequest {
                selection: RestoreSelection::Items(vec![id]),
                dest_root: dest.path().to_owned(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(restored.restored, 1);
    assert_eq!(
        fs::read(dest.path().join(target.to_local_relative().unwrap())).unwrap(),
        content
    );
}

#[tokio::test]
async fn adding_a_file_that_left_the_nas_backs_it_up_again_without_touching_the_old_record() {
    let f = Fixture::new(None);
    let engine = f.engine("backup.db").await;
    Fixture::write_photo(f.source.path(), b"wanted back");
    let add = async || {
        engine
            .enqueue_file(f.source.path(), Path::new(PHOTO))
            .await
            .unwrap()
    };
    let run = async || {
        engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap()
    };
    let first = add().await;
    assert_eq!(run().await.verified, 1);
    assert_eq!(add().await, first);
    assert_eq!(run().await.uploaded, 0);

    // Apache now answers 404 for the path the record names.
    let record = f.store("backup.db").get(first).unwrap().unwrap();
    let path = record.remote_path.clone().unwrap();
    let elsewhere = path.with_conflict_suffix(99).unwrap();
    f.transport
        .move_no_overwrite(&path, &elsewhere)
        .await
        .unwrap();
    let second = add().await;
    assert_ne!(second, first);
    assert_eq!(engine.added_file(second).await.unwrap(), AddedFile::Queued);
    assert_eq!(run().await.verified, 1);
    assert_eq!(f.store("backup.db").get(first).unwrap().unwrap(), record);
}

#[tokio::test]
async fn different_bytes_with_the_same_name_get_distinct_destinations() {
    let f = Fixture::new(None);
    let engine = f.engine("backup.db").await;
    let other = tempdir().unwrap();
    Fixture::write_photo(f.source.path(), b"first photo");
    Fixture::write_photo(other.path(), b"different photo");
    engine
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    engine
        .enqueue_file(other.path(), Path::new(PHOTO))
        .await
        .unwrap();
    assert_eq!(
        engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        2
    );
    let items = f
        .store("backup.db")
        .list_by_state(
            BackupState::Verified,
            Page {
                limit: 2,
                offset: 0,
            },
        )
        .unwrap();
    assert_ne!(items[0].remote_path, items[1].remote_path);
    let parent = items[0].remote_path.as_ref().unwrap().parent().unwrap();
    assert_eq!(
        f.transport.list(&parent, 10).await.unwrap().entries.len(),
        2
    );
}

#[tokio::test]
async fn a_new_store_deduplicates_identical_remote_bytes_without_claiming_ownership() {
    let f = Fixture::new(None);
    let engine = f.engine("first.db").await;
    Fixture::write_photo(f.source.path(), b"already backed up");
    let id = engine
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    assert_eq!(
        engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        1
    );
    let first = f.store("first.db").get(id).unwrap().unwrap();

    let other = f.engine("second.db").await;
    let id = other
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    let summary = other
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!((summary.uploaded, summary.verified), (0, 1));
    let second = f.store("second.db").get(id).unwrap().unwrap();
    assert_eq!(first.remote_path, second.remote_path);
    assert!(!second.owned_remote);
    assert_eq!(first.verified_sha256, second.verified_sha256);
}

#[tokio::test]
async fn bad_webdav_credentials_pause_the_queue() {
    let f = Fixture::new(Some("synthetic-wrong-password"));
    let engine = f.engine("backup.db").await;
    Fixture::write_photo(f.source.path(), b"local original");
    engine
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    let run = engine
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(run.interrupted, 1);
    let status = engine.status().await.unwrap();
    assert_eq!(status.paused_reason, Some(ErrorKind::AuthRequired));
    assert_eq!(status.counts_by_state[&BackupState::Interrupted], 1);
    assert_eq!(status.backed_up(), 0);
}

fn set_dav_fixture_mtime(path: &opennas_core::RemotePath, mtime: &str) {
    // Apache emits weak validators for new files. Set the timestamp of the
    // synthetic file inside the loopback fixture to test both cases deterministically.
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = format!("/srv/dav/test/{path}");
    let status = std::process::Command::new("docker")
        .current_dir(project)
        .args([
            "compose", "exec", "-T", "webdav", "touch", "-c", "-t", mtime, &target,
        ])
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn quarantine_move_requires_unchanged_source_and_preserves_the_destination() {
    use opennas_core::RemotePath;
    use opennas_protocol::{MoveOutcome, OwnedRemoteObject};
    use uuid::Uuid;

    let f = Fixture::new(None);
    let engine = f.engine("backup.db").await;
    Fixture::write_photo(f.source.path(), b"backup bytes");
    let id = engine
        .enqueue_file(f.source.path(), Path::new(PHOTO))
        .await
        .unwrap();
    assert_eq!(
        engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap()
            .verified,
        1
    );

    let item = f.store("backup.db").get(id).unwrap().unwrap();
    let source = item.remote_path.unwrap();
    set_dav_fixture_mtime(&source, "200001010000.00");
    let entry = f.transport.stat(&source).await.unwrap().unwrap();
    let final_etag = entry.etag.as_deref().unwrap();
    assert!(!final_etag.starts_with("W/"));
    let proof =
        || OwnedRemoteObject::from_owned_record(source.clone(), id, item.owned_remote).unwrap();
    let dir = RemotePath::parse(".opennas/quarantine").unwrap();
    let target = RemotePath::parse(&format!("{dir}/{}", Uuid::new_v4())).unwrap();
    f.transport.ensure_dir_all(&dir).await.unwrap();
    assert_eq!(
        f.transport
            .quarantine_owned(proof(), &entry, "\"stale-etag\"", &target)
            .await
            .unwrap(),
        MoveOutcome::DestinationExists
    );
    assert!(f.transport.stat(&source).await.unwrap().is_some());
    assert!(f.transport.stat(&target).await.unwrap().is_none());
    assert_eq!(
        f.transport
            .quarantine_owned(proof(), &entry, final_etag, &target)
            .await
            .unwrap(),
        MoveOutcome::Moved
    );
    assert!(f.transport.stat(&source).await.unwrap().is_none());
    assert!(f.transport.stat(&target).await.unwrap().is_some());
}

#[tokio::test]
async fn r2_9_f1_docker_preserves_replacement_before_the_external_callback() {
    use bytes::Bytes;
    use futures_util::stream;
    use opennas_protocol::PutCondition;

    for record_validator in [true, false] {
        let f = Fixture::new(None);
        let engine = f.engine("backup.db").await;
        Fixture::write_photo(f.source.path(), b"original fixture");
        let id = engine
            .enqueue_file(f.source.path(), Path::new(PHOTO))
            .await
            .unwrap();
        let plan = engine.plan_external(id, "fixture-job").await.unwrap();
        assert!(
            engine
                .mark_submitted("fixture-job", plan.claim_generation)
                .await
                .unwrap()
        );
        let path = f
            .store("backup.db")
            .get(id)
            .unwrap()
            .unwrap()
            .remote_path
            .unwrap();
        let put = |bytes: &'static [u8]| {
            f.transport.put_stream(
                &path,
                Box::pin(stream::once(async move { Ok(Bytes::from_static(bytes)) })),
                bytes.len() as u64,
                PutCondition::IfNoneMatch,
            )
        };
        put(b"original fixture").await.unwrap();
        let mtime = if record_validator {
            "200001010000.00"
        } else {
            "209901010000.00"
        };
        set_dav_fixture_mtime(&path, mtime);
        let entry = f.transport.stat(&path).await.unwrap().unwrap();
        assert_eq!(
            !entry.etag.as_deref().unwrap().starts_with("W/"),
            record_validator
        );
        let moved = path.with_conflict_suffix(99).unwrap();
        assert_eq!(
            f.transport.move_no_overwrite(&path, &moved).await.unwrap(),
            opennas_protocol::MoveOutcome::Moved
        );
        put(b"independent fixture contents").await.unwrap();
        // Simulate both forms of PUT response validator from the first object.
        // Make the replacement's metadata strong before the delayed callback.
        set_dav_fixture_mtime(&path, "200101010000.00");
        engine
            .report_external_outcome("fixture-job", plan.claim_generation, 201, entry.etag)
            .await
            .unwrap();
        assert_eq!(
            f.store("backup.db")
                .get(id)
                .unwrap()
                .unwrap()
                .final_etag
                .is_some(),
            record_validator
        );
        engine
            .run_until_idle(CancellationToken::new())
            .await
            .unwrap();
        let (_, body) = f.transport.get_stream(&path).await.unwrap();
        use futures_util::TryStreamExt;
        let contents: Vec<_> = body.try_collect().await.unwrap();
        assert_eq!(contents.concat(), b"independent fixture contents");
        let item = f.store("backup.db").get(id).unwrap().unwrap();
        assert_eq!(
            item.remote_path,
            Some(path.with_conflict_suffix(2).unwrap())
        );
        assert_eq!(item.orphaned_corrupt_path, Some(path));
        assert_eq!(item.state, BackupState::Verified);
    }
}
