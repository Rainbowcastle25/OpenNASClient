#![allow(clippy::unwrap_used)]

use std::{
    env, fs,
    io::{Cursor, Read},
};

use opennas_core::state::BackupState;
use opennas_integration_tests::{DEADLINE, Environment};
use opennas_mobile::{
    ExternalReporter, FfiExternalCandidate, FfiExternalOutcome, FfiServerConfig, FfiTrustConfig,
    MobileEngine,
};
use opennas_storage::Store;
use reqwest::{Method, Url, header::ETAG};
use tempfile::tempdir;

#[tokio::test]
async fn mobile_facade_hashes_an_asset_and_verifies_the_external_upload() {
    tokio::time::timeout(DEADLINE, async {
        let fixture = Environment::load();
        let username = env::var("OPENNAS_TEST_WEBDAV_USER").unwrap();
        let password = env::var("OPENNAS_TEST_WEBDAV_PASSWORD").unwrap();
        let config = FfiServerConfig {
            base_url: fixture.base.to_string(),
            trust: FfiTrustConfig::CustomCaPem {
                pem: fs::read_to_string(&fixture.ca_path).unwrap(),
            },
            device_label: "mobile-integration".into(),
        };
        let db = tempdir().unwrap();
        let db_path = db.path().join("mobile.sqlite").to_str().unwrap().to_owned();
        let mobile =
            MobileEngine::open(db_path.clone(), config.clone(), config.device_label.clone())
                .unwrap();
        mobile
            .clone()
            .start_session(username.clone(), password.clone())
            .await
            .unwrap();

        let asset: Vec<u8> = (0..524_329).map(|index| (index % 251) as u8).collect();
        let mut reader = Cursor::new(&asset);
        let hasher = mobile.begin_asset_hash();
        let mut chunk = [0_u8; 8192];
        loop {
            let size = reader.read(&mut chunk).unwrap();
            if size == 0 {
                break;
            }
            hasher.update(chunk[..size].to_vec()).unwrap();
        }
        let hash = hasher.finish().unwrap();
        assert_eq!(hash.size, asset.len() as u64);
        assert!(matches!(
            mobile
                .enqueue_asset(
                    "photo".into(),
                    "synthetic-asset".into(),
                    "opaque locator".into(),
                    hash.size,
                    0,
                    "malformed".into(),
                    "IMG 1.jpg".into(),
                )
                .await,
            Err(opennas_mobile::FfiError::Operation {
                kind: opennas_mobile::FfiErrorKind::InvalidInput,
                ..
            })
        ));
        let id = mobile
            .enqueue_asset(
                "photo".into(),
                "synthetic-asset".into(),
                "opaque locator".into(),
                hash.size,
                0,
                hash.sha256_hex.clone(),
                "IMG 1.jpg".into(),
            )
            .await
            .unwrap();
        assert_eq!(mobile.status().await.unwrap().counts_by_state["queued"], 1);
        let eligible = mobile.external_eligible(None, 1).await.unwrap();
        assert_eq!(eligible[0].id, id);
        assert_eq!(
            eligible[0].source_locator.as_deref(),
            Some("opaque locator")
        );
        let plan = mobile
            .plan_external(id.clone(), "mobile-os-job".into())
            .await
            .unwrap();
        let reporter = ExternalReporter::open(db_path.clone(), config).unwrap();
        assert!(
            reporter
                .mark_submitted("mobile-os-job".into(), plan.claim_generation)
                .await
                .unwrap()
        );
        let candidates = mobile.external_candidates().await.unwrap();
        assert_eq!(
            candidates,
            [FfiExternalCandidate {
                job_id: "mobile-os-job".into(),
                generation: plan.claim_generation
            }]
        );
        assert_eq!(
            mobile
                .reconcile_external(candidates, vec!["mobile-os-job".into()])
                .await
                .unwrap(),
            0
        );

        let url = Url::parse(&plan.url).unwrap();
        assert_eq!(url.origin(), fixture.base.origin());
        assert!(url.path().starts_with(fixture.base.path()));
        assert!(url.username().is_empty() && url.password().is_none());
        assert_eq!(plan.headers.len(), 2);
        assert_eq!(plan.headers["If-None-Match"], "*");
        assert_eq!(plan.headers["X-OpenNAS-Transfer-Id"], id);
        // Simulate the OS executor sending the bytes with credentials from its own store.
        let mut put = fixture
            .raw_client()
            .request(plan.method.parse::<Method>().unwrap(), url)
            .basic_auth(username, Some(password))
            .body(asset.clone());
        for (name, value) in plan.headers {
            put = put.header(name, value);
        }
        let response = put.send().await.unwrap().error_for_status().unwrap();
        let etag = response
            .headers()
            .get(ETAG)
            .map(|tag| tag.to_str().unwrap().to_owned());
        reporter
            .report_external_outcome(
                "mobile-os-job".into(),
                plan.claim_generation,
                FfiExternalOutcome::Http {
                    status: response.status().as_u16(),
                    etag,
                },
            )
            .await
            .unwrap();
        let status = mobile.status().await.unwrap();
        assert_eq!(
            (status.counts_by_state["uploaded"], status.backed_up),
            (1, 0)
        );
        assert_eq!(mobile.run_until_idle().await.unwrap().verified, 1);
        let status = mobile.status().await.unwrap();
        assert_eq!(
            (status.counts_by_state["verified"], status.backed_up),
            (1, 1)
        );
        let item = Store::open(db_path)
            .unwrap()
            .get(id.parse().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(item.state, BackupState::Verified);
        assert_eq!(item.verified_sha256.unwrap().to_string(), hash.sha256_hex);

        let dest = tempdir().unwrap();
        let restore = mobile
            .restore_items(vec![id], dest.path().to_str().unwrap().into())
            .await
            .unwrap();
        assert_eq!(restore.restored, 1);
        let path = item.remote_path.unwrap().to_local_relative().unwrap();
        assert_eq!(fs::read(dest.path().join(path)).unwrap(), asset);
    })
    .await
    .unwrap();
}
