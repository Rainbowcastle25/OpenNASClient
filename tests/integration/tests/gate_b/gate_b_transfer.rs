use std::{fs, sync::Arc};

use opennas_backup::{
    BackupError, CancellationToken, RestoreOutcome, RestoreRequest, RestoreSelection,
};
use opennas_core::{ErrorKind, RemotePath, state::BackupState};
use opennas_integration_tests::{Fixture, docker_webdav, generate, hash, hash_file, run};
use opennas_protocol::Transport;

use crate::fault_proxy::{Action, FaultProxy, Pause, Rule};

const TEST_DAV: &str = "/dav/test/";
pub const TEMP_PART: &str = "/dav/test/.opennas/tmp/*/*.part";

#[tokio::test]
async fn r3_5_reset_mid_put_retries_once_and_sweep_leaves_no_partial_upload() {
    let fixture = Fixture::new("reset");
    let name = "interrupted.bin";
    generate(&fixture.source.join(name), 1024 * 1024);
    let limit = 128 * 1024 + 3;
    let proxy = FaultProxy::start(
        &fixture.env,
        vec![Rule::new(
            "PUT",
            TEMP_PART,
            1,
            Action::ResetAfterRequestBodyBytes(limit),
        )],
    )
    .await;
    let engine = fixture.engine_to(proxy.url(), false);
    engine.start().await.unwrap();
    let id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.interrupted, 1);
    let failed = fixture.item(id);
    assert_eq!(failed.state, BackupState::Interrupted);
    assert_eq!(failed.last_error_kind, Some(ErrorKind::Transient));
    assert_eq!(failed.attempt, 0);
    assert_eq!(
        failed.next_attempt_at.unwrap() - failed.updated_at,
        time::Duration::seconds(2)
    );
    assert!(
        fixture
            .env
            .raw()
            .snapshot(&fixture.folder())
            .await
            .is_empty()
    );
    let hits = proxy.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].request_bytes, Some(limit));
    assert!(
        !hits[0]
            .upstream_status
            .is_some_and(|status| (200..300).contains(&status))
    );
    let old_temp = failed.temp_path.unwrap().to_string();
    assert_eq!(hits[0].path, format!("{TEST_DAV}{old_temp}"));
    let bytes = fs::read(fixture.source.join(name)).unwrap();
    let raw = fixture.env.raw();
    raw.seed(&old_temp, &bytes[..limit]).await;
    assert_eq!(raw.get(&old_temp).await.as_ref(), &bytes[..limit]);

    fixture.clock.advance(time::Duration::seconds(2));
    let retried = run(&engine).await;
    assert_eq!((retried.uploaded, retried.verified), (1, 1));
    assert_eq!(fixture.item(id).attempt, 1);
    engine.sweep_temp().await.unwrap();
    assert_eq!(
        raw.propfind(&old_temp, "0").await.status(),
        reqwest::StatusCode::NOT_FOUND
    );
    fixture.assert_no_temps().await;
    fixture.assert_backups(&[(id, name)]).await;
}

#[tokio::test]
async fn corrupt_put_is_quarantined_with_a_strong_validator_and_reuploaded() {
    assert_quarantine(true, false).await;
}

#[tokio::test]
async fn corrupt_verify_get_quarantines_an_intact_copy_and_restores_a_verified_final() {
    assert_quarantine(false, false).await;
}

#[tokio::test]
async fn r3_3_restore_recovers_an_intact_quarantine_after_the_source_disappears() {
    assert_quarantine(false, true).await;
}

#[tokio::test]
async fn r3_3_restore_rejects_corrupt_quarantine_after_the_source_disappears() {
    assert_quarantine(true, true).await;
}

async fn assert_quarantine(corrupt_put: bool, lose_source: bool) {
    let fixture = Fixture::new(if corrupt_put {
        "put-corruption"
    } else {
        "get-corruption"
    });
    let name = format!("{}.bin", fixture.label);
    let source = fixture.source.join(&name);
    generate(&source, 1024 * 1024);
    let original = fs::read(&source).unwrap();
    let offset = 256 * 1024 + 9;
    let mut expected_quarantine = original.clone();
    let final_path = format!("{}/Files/{name}", fixture.folder());
    let final_href = format!("{TEST_DAV}{final_path}");
    let fault = if corrupt_put {
        expected_quarantine[offset] ^= 1;
        Rule::new("PUT", TEMP_PART, 1, Action::CorruptRequestBody { offset })
    } else {
        Rule::new(
            "GET",
            &final_href,
            1,
            Action::CorruptResponseBody { offset },
        )
    };
    let final_move = Arc::new(Pause::default());
    let quarantine_move = Arc::new(Pause::default());
    let proxy = FaultProxy::start(
        &fixture.env,
        vec![
            fault,
            Rule::new(
                "MOVE",
                TEMP_PART,
                1,
                Action::PauseBeforeUpstream(Arc::clone(&final_move)),
            ),
            Rule::new(
                "MOVE",
                &final_href,
                1,
                Action::PauseBeforeUpstream(Arc::clone(&quarantine_move)),
            ),
        ],
    )
    .await;
    let engine = fixture.engine_to(proxy.url(), false);
    engine.start().await.unwrap();
    let id = fixture.enqueue(&engine, &name).await;
    let raw = fixture.env.raw();

    let (summary, (quarantine_path, validator)) = tokio::join!(run(&engine), async {
        final_move.reached().await;
        let temp = fixture.item(id).temp_path.unwrap();
        assert!(
            temp.to_string()
                .starts_with(&format!("{}/", fixture.temp_folder()))
        );
        assert!(raw.get(&temp.to_string()).await == expected_quarantine);
        // Apache tags freshly modified files as weak. Age this fixture file
        // before the final MOVE so Apache can issue its own strong validator.
        let changed = docker_webdav(&[
            "touch",
            "-t",
            "200001010000",
            &format!("/srv/dav/test/{temp}"),
        ])
        .unwrap();
        assert!(
            changed.status.success(),
            "age fixture temp: {}",
            String::from_utf8_lossy(&changed.stderr)
        );
        final_move.release();

        quarantine_move.reached().await;
        let item = fixture.item(id);
        assert_eq!(item.state, BackupState::Verifying);
        assert_eq!(item.attempt, 1);
        assert!(item.owned_remote);
        let validator = item.final_etag.unwrap();
        assert!(validator.starts_with('"'));
        let present = raw.get(&final_path).await;
        assert!(present == expected_quarantine);
        assert_eq!(hash(&present), hash(&expected_quarantine));
        let path = item.quarantine_intent_path.unwrap().to_string();
        if lose_source {
            fs::remove_file(&source).unwrap();
        }
        quarantine_move.release();
        (path, validator)
    });
    if lose_source {
        assert_eq!(
            (summary.uploaded, summary.verified, summary.failed),
            (1, 0, 1)
        );
    } else {
        assert_eq!((summary.uploaded, summary.verified), (2, 1));
    }
    let item = fixture.item(id);
    assert_eq!(item.attempt, 1);
    assert!(item.orphaned_corrupt_path.is_none());
    assert_eq!(item.remote_path.unwrap().to_string(), final_path);
    let hits = proxy.hits();
    assert_eq!(hits.len(), 3);
    assert!(
        hits.iter()
            .any(|hit| hit.method == if corrupt_put { "PUT" } else { "GET" })
    );
    let quarantine_hit = &hits[2];
    assert_eq!(quarantine_hit.method, "MOVE");
    assert_eq!(quarantine_hit.path, final_href);
    assert_eq!(quarantine_hit.if_match.as_deref(), Some(validator.as_str()));
    assert!(
        quarantine_hit
            .upstream_status
            .is_some_and(|status| (200..300).contains(&status))
    );
    assert!(quarantine_path.starts_with(".opennas/quarantine/"));
    let quarantine = raw.snapshot(".opennas/quarantine").await;
    let copies: Vec<_> = quarantine
        .iter()
        .filter(|(path, _)| path.ends_with(&name))
        .collect();
    assert_eq!(
        copies,
        vec![(&quarantine_path, &hash(&expected_quarantine))]
    );
    let retained = raw.get(&quarantine_path).await;
    assert!(retained == expected_quarantine);
    assert_eq!(item.quarantine_intent_path, None);
    assert_eq!(
        item.quarantine_path.as_ref().unwrap().to_string(),
        quarantine_path
    );
    assert_eq!(item.quarantine_sha256, Some(hash(&original)));
    if lose_source {
        assert_eq!(item.state, BackupState::Failed);
        assert_eq!(engine.status().await.unwrap().backed_up(), 0);
        drop(engine);
        let reopened = fixture.engine_to(proxy.url(), false);
        reopened.start().await.unwrap();
        let dest = tempfile::tempdir().unwrap();
        let result = reopened
            .restore(
                RestoreRequest {
                    selection: RestoreSelection::Items(vec![id]),
                    dest_root: dest.path().to_owned(),
                },
                CancellationToken::new(),
            )
            .await;
        let restored = dest.path().join(final_path);
        if corrupt_put {
            assert!(matches!(result, Err(BackupError::Integrity)), "{result:?}");
            assert!(!restored.exists());
            assert_eq!(restored.parent().unwrap().read_dir().unwrap().count(), 0);
        } else {
            let summary = result.unwrap();
            assert_eq!(summary.restored, 1);
            assert_eq!(
                summary.item_outcomes,
                [(id, RestoreOutcome::RestoredFromQuarantine)]
            );
            assert_eq!(fs::read(&restored).unwrap(), original);
            assert_eq!(hash_file(&restored), hash(&original));
        }
        assert_eq!(reopened.status().await.unwrap().backed_up(), 0);
    } else {
        assert_eq!(hash(&retained) == hash_file(&source), !corrupt_put);
        fixture.assert_backups(&[(id, name.as_str())]).await;
    }
    fixture.assert_no_temps().await;
}

#[tokio::test]
async fn proxy_status_rule_fires_on_exactly_the_requested_occurrence() {
    let fixture = Fixture::new("status-rule");
    let name = "raw.txt";
    let remote = format!("{}/{name}", fixture.folder());
    let raw = fixture.env.raw();
    raw.seed(&remote, b"unchanged by the forced status").await;
    let before = raw.snapshot(&fixture.folder()).await;
    let proxy = FaultProxy::start(
        &fixture.env,
        vec![Rule::new(
            "PROPFIND",
            format!("{TEST_DAV}{remote}"),
            2,
            Action::Status(503),
        )],
    )
    .await;
    let transport = fixture.env.transport(proxy.url(), &fixture.label, false);
    let path = RemotePath::parse(&remote).unwrap();
    assert!(transport.stat(&path).await.unwrap().is_some());
    assert_eq!(transport.stat(&path).await.unwrap_err().status, Some(503));
    assert!(transport.stat(&path).await.unwrap().is_some());
    assert_eq!(proxy.hits().len(), 1);
    assert_eq!(proxy.hits()[0].upstream_status, None);
    assert_eq!(raw.snapshot(&fixture.folder()).await, before);
}
