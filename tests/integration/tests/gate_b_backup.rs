#![allow(clippy::unwrap_used)]

use std::{fs, path::Path};

use opennas_backup::{BackupError, CancellationToken, ItemId, RestoreRequest, RestoreSelection};
use opennas_core::{ErrorKind, state::BackupState};
use opennas_integration_tests::{
    Environment, Fixture, SIZES, Snapshot, generate, hash, hash_file, run, seed,
};
use reqwest::StatusCode;
use tokio::sync::{Mutex, OnceCell};

#[tokio::test]
async fn server_health_propfind_succeeds() {
    let raw = Environment::load().raw();
    let response = raw.propfind("", "0").await;
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    assert!(response.text().await.unwrap().contains("/dav/test/"));
}

#[test]
fn deterministic_file_hashes_are_pinned() {
    const PINNED: [&str; 6] = [
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "9d277175737fb50041e75f641acf94d10df9b9721db8fffe874ab57f8ffb062e",
        "470a16c37f28cd01f95b6912fa88efaf2b072e75eb04c55bbeebffe2cc8b8bed",
        "1305542469b56f293ef44e64725e2120e7898d81b5d4e129f148ed0ae290dca2",
        "76b1ca26e988a46e689113aaa57527216fd553b0197bcf19e5516da0f5eaf7e8",
        "76bcbbb51fad6cb75920bf52f22bd8d6cbace29618ccef4a149346cf23ef2616",
    ];
    let temp = tempfile::tempdir().unwrap();
    for (size, expected) in SIZES.into_iter().zip(PINNED) {
        let path = temp.path().join(size.to_string());
        generate(&path, size);
        assert_eq!(fs::metadata(&path).unwrap().len(), size as u64);
        assert_eq!(
            hash_file(&path).to_string(),
            expected,
            "synthetic file size {size}"
        );
    }
}

struct Corpus {
    fixture: Fixture,
    ids: Vec<(ItemId, &'static str)>,
}

async fn corpus() -> &'static Mutex<Corpus> {
    // Reopen and restore use the exact uploaded corpus and share its lifecycle lock.
    // Sharing it also keeps the six files within the fixture's 64 MiB tmpfs.
    static CORPUS: OnceCell<Mutex<Corpus>> = OnceCell::const_new();
    CORPUS
        .get_or_init(|| async {
            const NAMES: [&str; 6] = [
                "empty",
                "one.bin",
                "nested/255KiB.bin",
                "nested/deep/256KiB+1.bin",
                "nested/deep/café.jpg",
                "nested/deep/cafe\u{301}.jpg",
            ];
            let fixture = Fixture::new("corpus");
            let engine = fixture.engine();
            engine.start().await.unwrap();
            let mut ids = Vec::new();
            for (name, size) in NAMES.into_iter().zip(SIZES) {
                let file = fixture.source.join(name);
                fs::create_dir_all(file.parent().unwrap()).unwrap();
                generate(&file, size);
                let id = fixture.enqueue(&engine, name).await;
                let queued = fixture.item(id);
                assert_eq!(queued.state, BackupState::Queued);
                assert_eq!(queued.local_sha256, Some(hash_file(&file)));
                ids.push((id, name));
            }
            assert_eq!(
                engine.status().await.unwrap().counts_by_state[&BackupState::Queued],
                6
            );
            let summary = run(&engine).await;
            assert_eq!((summary.uploaded, summary.verified), (6, 6));
            assert_eq!(engine.status().await.unwrap().backed_up(), 6);
            drop(engine);
            Mutex::new(Corpus { fixture, ids })
        })
        .await
}

#[tokio::test]
async fn authenticates_queues_uploads_and_verifies_every_size_and_unicode_spelling() {
    let corpus = corpus().await.lock().await;
    let actual = corpus.fixture.assert_backups(&corpus.ids).await;
    let expected: Snapshot = [
        "empty",
        "one.bin",
        "nested/255KiB.bin",
        "nested/deep/256KiB+1.bin",
        "nested/deep/café.jpg",
        "nested/deep/café (2).jpg",
    ]
    .into_iter()
    .zip(&corpus.ids)
    .map(|(remote, &(_, source))| {
        (
            format!("{}/Files/{remote}", corpus.fixture.folder()),
            hash_file(&corpus.fixture.source.join(source)),
        )
    })
    .collect();
    assert_eq!(actual, expected);
    corpus.fixture.assert_no_temps().await;
}

#[tokio::test]
async fn reopened_store_reports_all_verified_hashes() {
    let corpus = corpus().await.lock().await;
    let fixture = &corpus.fixture;
    let records: Vec<_> = corpus.ids.iter().map(|&(id, _)| fixture.item(id)).collect();
    let engine = fixture.engine();
    let recovery = engine.start().await.unwrap();
    assert!(recovery.temp_paths.is_empty());
    assert_eq!(recovery.verification_reset, 0);
    let status = engine.status().await.unwrap();
    assert_eq!(status.paused_reason, None);
    assert_eq!(status.backed_up(), corpus.ids.len() as u64);
    assert_eq!(
        status.counts_by_state.values().sum::<u64>(),
        status.backed_up()
    );
    assert_eq!(
        corpus
            .ids
            .iter()
            .map(|&(id, _)| fixture.item(id))
            .collect::<Vec<_>>(),
        records
    );
    fixture.assert_backups(&corpus.ids).await;
}

#[tokio::test]
async fn r3_1_verified_store_refuses_a_different_destination_root() {
    let fixture = Fixture::new("destination");
    let name = "verified.bin";
    fixture.seed(name, b"verified only in the original DAV root");
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.verified, 1);
    assert_eq!(engine.status().await.unwrap().backed_up(), 1);
    drop(engine);
    let original = fixture.item(id);
    let other = fixture.env.other();
    assert!(other.snapshot(&fixture.folder()).await.is_empty());
    let wrong = fixture.engine_to(fixture.env.base.join("../other/").unwrap(), false);
    let start = wrong.start().await;
    let status = wrong.status().await;
    assert!(
        matches!(start, Err(BackupError::DestinationMismatch)) && status.is_err(),
        "start: {start:?}, backed_up: {:?}",
        status.as_ref().map(|status| status.backed_up())
    );
    assert_eq!(fixture.item(id), original);
    assert!(other.snapshot(&fixture.folder()).await.is_empty());
    drop(wrong);
    let reopened = fixture.engine();
    reopened.start().await.unwrap();
    assert_eq!(reopened.status().await.unwrap().backed_up(), 1);
}

#[tokio::test]
async fn restore_matches_every_byte_and_hash_then_skips_equal_and_suffixes_different() {
    let corpus = corpus().await.lock().await;
    let fixture = &corpus.fixture;
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let dest = tempfile::tempdir().unwrap();
    let restore = || {
        engine.restore(
            RestoreRequest {
                selection: RestoreSelection::Items(corpus.ids.iter().map(|&(id, _)| id).collect()),
                dest_root: dest.path().to_owned(),
            },
            CancellationToken::new(),
        )
    };
    let remote_before = fixture.assert_backups(&corpus.ids).await;
    let first = restore().await.unwrap();
    assert_eq!((first.restored, first.already_present), (6, 0));
    for &(id, name) in &corpus.ids {
        let item = fixture.item(id);
        let restored = dest
            .path()
            .join(item.remote_path.unwrap().to_local_relative().unwrap());
        assert!(
            fs::read(&restored).unwrap() == fs::read(fixture.source.join(name)).unwrap(),
            "{name}"
        );
        assert_eq!(Some(hash_file(&restored)), item.local_sha256);
    }
    let equal = restore().await.unwrap();
    assert_eq!((equal.restored, equal.already_present), (0, 6));

    let path = fixture.item(corpus.ids[1].0).remote_path.unwrap();
    let conflict = dest.path().join(path.to_local_relative().unwrap());
    fs::write(&conflict, b"keep existing local data").unwrap();
    let mixed = restore().await.unwrap();
    assert_eq!((mixed.restored, mixed.already_present), (1, 5));
    assert_eq!(fs::read(&conflict).unwrap(), b"keep existing local data");
    let suffixed = dest.path().join(
        path.with_conflict_suffix(2)
            .unwrap()
            .to_local_relative()
            .unwrap(),
    );
    assert_eq!(
        fs::read(&suffixed).unwrap(),
        fs::read(fixture.source.join(corpus.ids[1].1)).unwrap()
    );
    assert_eq!(
        hash_file(&suffixed),
        hash_file(&fixture.source.join(corpus.ids[1].1))
    );
    assert_eq!(fixture.assert_backups(&corpus.ids).await, remote_before);
}

#[tokio::test]
async fn unrelated_and_other_user_raw_snapshots_remain_identical() {
    let fixture = Fixture::new("isolation");
    let raw = fixture.env.raw();
    let other = fixture.env.other();
    let unrelated = format!("unrelated/{}", fixture.label);
    raw.seed(
        &format!("{unrelated}/original.txt"),
        b"primary user's original",
    )
    .await;
    raw.seed(&format!("{unrelated}/nested/other.bin"), b"\0\x01\xff")
        .await;
    other
        .seed(
            &format!("{}/outside.txt", fixture.label),
            b"other user's original",
        )
        .await;
    let before = raw.snapshot(&unrelated).await;
    let other_before = other.snapshot("").await;
    assert_eq!(before.len(), 2);
    assert_eq!(
        other_before[&format!("{}/outside.txt", fixture.label)],
        hash(b"other user's original")
    );

    let engine = fixture.engine();
    engine.start().await.unwrap();
    fixture.seed("new.txt", b"OpenNAS data");
    let id = fixture.enqueue(&engine, "new.txt").await;
    assert_eq!(run(&engine).await.verified, 1);
    engine.sweep_temp().await.unwrap();
    fixture.assert_backups(&[(id, "new.txt")]).await;
    assert_eq!(raw.snapshot(&unrelated).await, before);
    assert_eq!(other.snapshot("").await, other_before);
}

#[tokio::test]
async fn distinct_bytes_with_duplicate_filenames_are_preserved() {
    let fixture = Fixture::new("duplicate-names");
    let raw = fixture.env.raw();
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let second = tempfile::tempdir().unwrap();
    let name = "album/picture.jpg";
    fixture.seed(name, b"first original");
    seed(second.path(), name, b"second original");
    let first_id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.verified, 1);
    let original = fixture.assert_backups(&[(first_id, name)]).await;
    let second_id = engine
        .enqueue_file(second.path(), Path::new(name))
        .await
        .unwrap();
    assert_eq!(run(&engine).await.verified, 1);
    let (second_path, second_hash) = fixture
        .assert_verified(second_id, &second.path().join(name), &raw)
        .await;
    assert_eq!(
        second_path,
        format!("{}/Files/album/picture (2).jpg", fixture.folder())
    );
    fixture
        .assert_verified(first_id, &fixture.source.join(name), &raw)
        .await;
    let mut expected = original;
    assert_eq!(expected.insert(second_path, second_hash), None);
    assert_eq!(raw.snapshot(&fixture.folder()).await, expected);
}

#[tokio::test]
async fn identical_input_is_idempotent_and_existing_destination_is_reused() {
    let fixture = Fixture::new("identical");
    let other = Fixture::with_label(fixture.label.clone());
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let names = ["one/same.txt", "two/same.txt"];
    for name in names {
        fixture.seed(name, b"identical bytes");
    }
    other.seed(names[0], b"identical bytes");
    let first = fixture.enqueue(&engine, names[0]).await;
    let second = fixture.enqueue(&engine, names[1]).await;
    assert_ne!(first, second);
    assert_eq!(fixture.enqueue(&engine, names[0]).await, first);
    assert_eq!(run(&engine).await.verified, 2);
    assert_eq!(fixture.enqueue(&engine, names[0]).await, first);
    assert_eq!(engine.status().await.unwrap().backed_up(), 2);
    let before = fixture
        .assert_backups(&[(first, names[0]), (second, names[1])])
        .await;
    assert_eq!(
        before.keys().cloned().collect::<Vec<_>>(),
        names.map(|name| format!("{}/Files/{name}", fixture.folder()))
    );

    let other_engine = other.engine();
    other_engine.start().await.unwrap();
    let other_id = other.enqueue(&other_engine, names[0]).await;
    let summary = run(&other_engine).await;
    assert_eq!((summary.uploaded, summary.verified), (0, 1));
    let raw = fixture.env.raw();
    let (path, expected) = other
        .assert_verified(other_id, &other.source.join(names[0]), &raw)
        .await;
    assert_eq!(before[&path], expected);
    assert!(!other.item(other_id).owned_remote);
    assert_eq!(raw.snapshot(&fixture.folder()).await, before);
    other.assert_no_temps().await;
}

#[tokio::test]
async fn bad_credentials_pause_without_charging_then_resume_after_reopen() {
    let fixture = Fixture::new("auth");
    let wrong = fixture.engine_to(fixture.env.base.clone(), true);
    wrong.start().await.unwrap();
    let names = ["first.bin", "second.bin"];
    fixture.seed(names[0], b"first item after 401");
    fixture.seed(names[1], b"second item after 401");
    let first = fixture.enqueue(&wrong, names[0]).await;
    let second = fixture.enqueue(&wrong, names[1]).await;
    run(&wrong).await;
    let status = wrong.status().await.unwrap();
    assert_eq!(status.paused_reason, Some(ErrorKind::AuthRequired));
    assert_eq!(status.backed_up(), 0);
    assert_eq!(status.counts_by_state[&BackupState::Queued], 1);
    assert_eq!(status.counts_by_state[&BackupState::Interrupted], 1);
    for id in [first, second] {
        let item = fixture.item(id);
        assert_eq!(item.attempt, 0);
        if item.state == BackupState::Interrupted {
            assert_eq!(item.last_error_kind, Some(ErrorKind::AuthRequired));
        }
    }
    assert!(
        fixture
            .env
            .raw()
            .snapshot(&fixture.folder())
            .await
            .is_empty()
    );
    drop(wrong);
    let fixed = fixture.engine();
    fixed.start().await.unwrap();
    assert_eq!(
        fixed.status().await.unwrap().paused_reason,
        Some(ErrorKind::AuthRequired)
    );
    fixed.resume().await.unwrap();
    assert_eq!(run(&fixed).await.verified, 2);
    assert_eq!(fixed.status().await.unwrap().paused_reason, None);
    assert_eq!(
        (fixture.item(first).attempt, fixture.item(second).attempt),
        (0, 0)
    );
    fixture
        .assert_backups(&[(first, names[0]), (second, names[1])])
        .await;
    fixture.assert_no_temps().await;
}
