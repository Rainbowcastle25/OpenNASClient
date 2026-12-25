//! The phone flow through the iOS bindings: link, browse, save a copy, revoke.
//! Also a device that is revoked and linked again. This is a separate binary because the companion keeps at most five unclaimed
//! links, and the pairing tests already issue that many in parallel.

#![allow(clippy::unwrap_used)]

use std::{fs, path::Path};

use opennas_backup::EarlierAccounts;
use opennas_core::{DeviceSecret, state::BackupState};
use opennas_integration_tests::{
    TestClock,
    companion::{Admin, pair_device},
    make_engine, run,
};
use opennas_mobile::{
    DownloadCancellation, FfiServerConfig, FfiTrustConfig, MobileEngine, inspect_pairing_link,
};
use opennas_protocol::{WebDavTransport, pair};
use opennas_storage::Store;
use rand::{SeedableRng, rngs::StdRng};
use reqwest::Method;

#[tokio::test]
async fn a_linked_phone_browses_and_saves_files_already_on_the_nas() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let inspection = inspect_pairing_link(link.encode()).await.unwrap();
    let summary = inspection.summary();
    assert_eq!(summary.host, "127.0.0.1:18443");
    assert_eq!(summary.update_message, None);
    let secret = DeviceSecret::generate(&mut StdRng::seed_from_u64(9));
    let account = inspection
        .claim("Gate P phone".into(), secret.expose().into())
        .await
        .unwrap();
    assert_eq!(account.pinned_sha256, link.leaf_sha256.to_string());
    assert!(
        inspection
            .claim("Gate P phone".into(), secret.expose().into())
            .await
            .is_err()
    );

    let local = tempfile::tempdir().unwrap();
    let path = |name: &str| local.path().join(name).to_str().unwrap().to_owned();
    let phone = MobileEngine::open(
        path("phone.db"),
        FfiServerConfig {
            base_url: account.base_url.clone(),
            trust: FfiTrustConfig::PinnedLeafSha256 {
                sha256_hex: account.pinned_sha256.clone(),
            },
            device_label: "iOS".into(),
        },
        "iOS".into(),
    )
    .unwrap();
    phone
        .clone()
        .connect_session(account.username.clone(), secret.expose().into())
        .await
        .unwrap();

    let root = phone.browse(None).await.unwrap();
    let folder = root.entries.iter().find(|e| e.name == "Existing").unwrap();
    assert!(folder.directory);
    let listing = phone.browse(Some(folder.href.clone())).await.unwrap();
    let note = listing
        .entries
        .iter()
        .find(|e| e.name == "note.txt")
        .unwrap();
    fs::create_dir(path("saved")).unwrap();
    let saved = phone
        .download_file(
            note.href.clone(),
            path("saved"),
            DownloadCancellation::new(),
        )
        .await
        .unwrap();
    const CONTENT: &[u8] = b"A file that was already on the NAS\n";
    assert_eq!(fs::read(&saved).unwrap(), CONTENT);
    assert_eq!(phone.status().await.unwrap().backed_up, 0);

    // The read-only mount protects the original from a linked device.
    let url = link.origin.join(&note.href).unwrap();
    for method in [Method::PUT, Method::DELETE] {
        let response = admin
            .without_session()
            .request(method, url.clone())
            .basic_auth(&account.username, Some(secret.expose()))
            .body("changed")
            .send()
            .await
            .unwrap();
        assert!(!response.status().is_success(), "{}", response.status());
    }
    let again = phone
        .download_file(
            note.href.clone(),
            path("saved"),
            DownloadCancellation::new(),
        )
        .await
        .unwrap();
    assert_eq!(again, saved);

    admin.revoke(&account.username).await;
    assert!(
        phone
            .download_file(
                note.href.clone(),
                path("saved"),
                DownloadCancellation::new()
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn files_waiting_at_a_revoked_link_upload_after_linking_again() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let (account, credentials) = pair_device(&link, "Gate P first link", 8).await;
    let collection = account.config.base_url.clone();
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("source");
    fs::create_dir(&source).unwrap();
    let first_db = local.path().join("first.db");
    let first = make_engine(
        Store::open(&first_db).unwrap(),
        WebDavTransport::new(account.config, credentials).unwrap(),
        TestClock::default(),
        "gate-p-relink",
    );
    first.start().await.unwrap();
    let mut ids = Vec::new();
    for name in ["waiting-a.bin", "waiting-b.bin"] {
        fs::write(source.join(name), name).unwrap();
        ids.push(first.enqueue_file(&source, Path::new(name)).await.unwrap());
    }
    admin.revoke(&account.username).await;
    assert_eq!(run(&first).await.verified, 0);

    let (link, _) = admin.issue_link().await;
    let (account, credentials) = pair_device(&link, "Gate P second link", 9).await;
    // The new link reports the same companion ID over the same certificate.
    assert_eq!(
        pair::fetch_companion_id(&collection, link.leaf_sha256).await,
        Ok(link.companion_id)
    );
    let second = make_engine(
        Store::open(local.path().join("second.db")).unwrap(),
        WebDavTransport::new(account.config, credentials).unwrap(),
        TestClock::default(),
        "gate-p-relink",
    );
    second.start().await.unwrap();
    let earlier = EarlierAccounts {
        from: vec![first_db],
        ..EarlierAccounts::default()
    };
    let carried = second.carry_over(earlier.clone(), None).await;
    assert_eq!(carried.unwrap().queued, 2);
    assert_eq!(run(&second).await.verified, 2);
    let again = second.carry_over(earlier, None).await;
    assert_eq!(again.unwrap().queued, 0);
    let records = Store::open(local.path().join("second.db")).unwrap();
    for id in ids {
        assert_eq!(
            records.get(id).unwrap().unwrap().state,
            BackupState::Verified
        );
    }
}
