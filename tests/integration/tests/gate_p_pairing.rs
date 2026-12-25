#![allow(clippy::unwrap_used)]

use std::{fs, path::Path};

use opennas_backup::{CancellationToken, RestoreRequest, RestoreSelection};
use opennas_core::{CompanionInfo, ContentHash, ErrorKind, PairingToken, state::BackupState};
use opennas_integration_tests::{
    TestClock,
    companion::{Admin, claim_request, pair_device},
    hash, make_engine, run,
};
use opennas_protocol::{
    Transport, WebDavTransport,
    pair::{self, PairError},
};
use opennas_storage::Store;
use rand::{SeedableRng, rngs::StdRng};
use reqwest::{Method, StatusCode, header};

#[tokio::test]
async fn pairs_backs_up_verifies_restores_and_revokes() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let (account, credentials) = pair_device(&link, "Gate P backup", 1).await;
    let transport = WebDavTransport::new(account.config, credentials).unwrap();

    const NAME: &str = "pairing-backup.bin";
    const CONTENT: &[u8] = b"OpenNAS Gate P synthetic file\n";
    let local = tempfile::tempdir().unwrap();
    let source = local.path().join("source");
    let restore = local.path().join("restore");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&restore).unwrap();
    fs::write(source.join(NAME), CONTENT).unwrap();
    let database = local.path().join("backup.db");
    let engine = make_engine(
        Store::open(&database).unwrap(),
        transport.clone(),
        TestClock::default(),
        "gate-p",
    );
    engine.start().await.unwrap();
    let id = engine.enqueue_file(&source, Path::new(NAME)).await.unwrap();
    let summary = run(&engine).await;
    assert_eq!((summary.uploaded, summary.verified), (1, 1));
    let item = Store::open(database).unwrap().get(id).unwrap().unwrap();
    assert_eq!(item.state, BackupState::Verified);
    assert_eq!(item.verified_sha256, Some(hash(CONTENT)));

    let result = engine
        .restore(
            RestoreRequest {
                selection: RestoreSelection::Items(vec![id]),
                dest_root: restore.clone(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(result.restored, 1);
    let path = item.remote_path.unwrap();
    assert_eq!(
        fs::read(restore.join(path.to_local_relative().unwrap())).unwrap(),
        CONTENT
    );
    assert_eq!(fs::read(source.join(NAME)).unwrap(), CONTENT);

    admin.revoke(&account.username).await;
    let error = transport.stat(&path).await.unwrap_err();
    assert_eq!(
        (error.kind, error.status),
        (ErrorKind::AuthRequired, Some(401))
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
    let carried = second.carry_over(vec![first_db.clone()], None).await;
    assert_eq!(carried.unwrap().queued, 2);
    assert_eq!(run(&second).await.verified, 2);
    let again = second.carry_over(vec![first_db], None).await;
    assert_eq!(again.unwrap().queued, 0);
    let records = Store::open(local.path().join("second.db")).unwrap();
    for id in ids {
        assert_eq!(
            records.get(id).unwrap().unwrap().state,
            BackupState::Verified
        );
    }
}

#[tokio::test]
async fn release_image_ignores_zero_token_ttl_override() {
    let admin = Admin::connected().await;
    let (link, seconds) = admin.issue_link().await;
    assert_eq!(seconds, 300);
    pair_device(&link, "Gate P release TTL", 2).await;
}

#[tokio::test]
async fn reused_token_is_rejected() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    pair_device(&link, "Gate P original claim", 3).await;
    let request = claim_request(&link, "Gate P repeated claim", 4);
    assert_eq!(
        pair::claim(&link, &request).await.unwrap_err(),
        PairError::LinkRejected
    );
}

#[tokio::test]
async fn wrong_token_is_rejected_without_consuming_the_valid_link() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let mut request = claim_request(&link, "Gate P wrong token", 5);
    let mut rng = StdRng::seed_from_u64(5);
    request.tok = PairingToken::generate(&mut rng);
    assert_ne!(request.tok, link.token);
    assert_eq!(
        pair::claim(&link, &request).await.unwrap_err(),
        PairError::LinkRejected
    );
    pair_device(&link, "Gate P correct token", 6).await;
}

#[tokio::test]
async fn wrong_pin_and_wrong_companion_id_are_rejected() {
    let admin = Admin::connected().await;
    let (link, _) = admin.issue_link().await;
    let mut wrong_pin = link.clone();
    let mut bytes = *link.leaf_sha256.as_bytes();
    bytes[0] ^= 1;
    wrong_pin.leaf_sha256 = ContentHash::from_bytes(bytes);
    let request = claim_request(&link, "Gate P incorrect pin", 7);
    assert_eq!(
        pair::fetch_info(&wrong_pin).await.unwrap_err(),
        PairError::CertificateMismatch
    );
    assert_eq!(
        pair::claim(&wrong_pin, &request).await.unwrap_err(),
        PairError::CertificateMismatch
    );

    let mut wrong_id = link.clone();
    wrong_id.companion_id = uuid::Uuid::from_u128(link.companion_id.as_u128() ^ 1);
    assert_eq!(
        pair::fetch_info(&wrong_id).await.unwrap_err(),
        PairError::WrongCompanion
    );
    pair_device(&link, "Gate P correct pin and identity", 8).await;
}

#[tokio::test]
async fn protected_admin_routes_require_session_and_post_requires_csrf() {
    let admin = Admin::connected().await;
    let anonymous = admin.without_session();
    for (method, path) in [
        (Method::GET, "/admin/status"),
        (
            Method::GET,
            "/admin/devices/00000000-0000-0000-0000-000000000000/revoke",
        ),
        (Method::POST, "/admin/links"),
        (Method::POST, "/admin/logout"),
        (Method::POST, "/admin/links/cancel"),
        (
            Method::POST,
            "/admin/devices/00000000-0000-0000-0000-000000000000/revoke",
        ),
    ] {
        let response = anonymous
            .request(method.clone(), admin.url(path))
            .send()
            .await
            .unwrap();
        if response.status().is_redirection() {
            assert_eq!(response.headers()[header::LOCATION], "/admin/");
        } else {
            assert_eq!(
                response.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {path}"
            );
        }
    }

    assert_eq!(
        admin.get("/admin/status").send().await.unwrap().status(),
        StatusCode::OK
    );
    let response = admin.post("/admin/links").send().await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn apache_replaces_the_external_client_ip_header() {
    let admin = Admin::connected().await;
    let baseline = admin.get("/pair/v1/info").send().await.unwrap();
    let spoofed = admin
        .get("/pair/v1/info")
        .header("X-OpenNAS-Client-IP", "203.0.113.7")
        .send()
        .await
        .unwrap();
    assert_eq!(baseline.status(), StatusCode::OK);
    assert_eq!(spoofed.status(), StatusCode::OK);
    assert_eq!(
        baseline.json::<CompanionInfo>().await.unwrap(),
        spoofed.json::<CompanionInfo>().await.unwrap(),
    );
}
