use std::process::Stdio;

use opennas_backup::BackupError;
use opennas_core::{ErrorKind, state::BackupState};
use opennas_integration_tests::{DEADLINE, Fixture, Snapshot, generate, hash_file, run};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};

use crate::{
    fault_proxy::{Action, FaultProxy, Rule},
    transfer::TEMP_PART,
};

#[tokio::test]
async fn sigkill_after_temp_put_retries_the_upload_and_cleans_the_temp() {
    assert_crash("put", BackupState::Transferring, 1, 1).await;
}

#[tokio::test]
async fn sigkill_after_move_recovers_committed_bytes_without_reuploading() {
    assert_crash("move", BackupState::Transferring, 0, 1).await;
}

#[tokio::test]
async fn sigkill_during_verify_resets_verification_without_reuploading() {
    assert_crash("verify", BackupState::Verifying, 0, 0).await;
}

async fn assert_crash(checkpoint: &str, at_state: BackupState, uploads: usize, attempts: u32) {
    let fixture = Fixture::new(checkpoint);
    let name = "crash.bin";
    let file = fixture.source.join(name);
    generate(&file, 1024 * 1024);
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let id = fixture.enqueue(&engine, name).await;
    let queued = fixture.item(id);
    let final_path = queued.remote_path.unwrap().to_string();
    drop(engine);

    let mut child = Command::new(env!("CARGO_BIN_EXE_gate_b_crash_child"))
        .arg(&fixture.db)
        .arg(&fixture.label)
        .arg(checkpoint)
        .stdout(Stdio::piped())
        .stdin(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    // Keep the write end alive. The checkpoint blocks in the child until SIGKILL.
    let _input = child.stdin.take().unwrap();
    let mut ready = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    tokio::time::timeout(DEADLINE, ready.read_line(&mut line))
        .await
        .unwrap_or_else(|_| panic!("child did not reach checkpoint {checkpoint}"))
        .unwrap();
    assert_eq!(line, format!("{checkpoint}\n"));

    let contender = fixture.engine();
    assert!(matches!(
        contender.start().await,
        Err(BackupError::EngineBusy)
    ));
    drop(contender);
    let interrupted = fixture.item(id);
    assert_eq!(interrupted.state, at_state);
    assert_eq!(interrupted.attempt, 0);
    assert_eq!(interrupted.final_write_pending, checkpoint == "move");
    assert_eq!(interrupted.verified_sha256, None);
    let temp_path = interrupted.temp_path.unwrap();
    let raw = fixture.env.raw();
    let expected_hash = hash_file(&file);
    if checkpoint == "put" {
        assert_eq!(
            raw.snapshot(&fixture.temp_folder()).await,
            Snapshot::from([(temp_path.to_string(), expected_hash)])
        );
        assert!(raw.snapshot(&fixture.folder()).await.is_empty());
    } else {
        assert_eq!(
            raw.snapshot(&fixture.folder()).await,
            Snapshot::from([(final_path, expected_hash)])
        );
        fixture.assert_no_temps().await;
    }

    child.start_kill().unwrap();
    let status = tokio::time::timeout(DEADLINE, child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(!status.success());
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(9));
    }

    let restarted = fixture.engine();
    let report = restarted.start().await.unwrap();
    let recovered = fixture.item(id);
    if checkpoint == "verify" {
        assert_eq!(report.verification_reset, 1);
        assert!(report.temp_paths.is_empty());
        assert_eq!(recovered.state, BackupState::Uploaded);
    } else {
        assert_eq!(report.verification_reset, 0);
        assert_eq!(report.temp_paths, vec![temp_path]);
        assert_eq!(recovered.state, BackupState::Interrupted);
        assert_eq!(recovered.last_error_kind, Some(ErrorKind::CrashRecovery));
    }
    assert_eq!(recovered.attempt, 0);
    let finished = run(&restarted).await;
    assert_eq!((finished.uploaded, finished.verified), (uploads, 1));
    assert_eq!(fixture.item(id).attempt, attempts);
    assert_eq!(fixture.item(id).owned_remote, checkpoint != "move");
    restarted.sweep_temp().await.unwrap();
    fixture.assert_no_temps().await;
    fixture.assert_backups(&[(id, name)]).await;
}

#[tokio::test]
async fn lost_successful_move_response_verifies_existing_bytes_without_reuploading() {
    let fixture = Fixture::new("lost-move");
    let proxy = FaultProxy::start(
        &fixture.env,
        vec![Rule::new(
            "MOVE",
            TEMP_PART,
            1,
            Action::DropResponseAfterUpstreamCompletes,
        )],
    )
    .await;
    let name = "only-one-remote-object.bin";
    fixture.seed(name, b"one committed final object from the first MOVE");
    let engine = fixture.engine_to(proxy.url(), false);
    engine.start().await.unwrap();
    let id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.interrupted, 1);
    let interrupted = fixture.item(id);
    assert_eq!(interrupted.state, BackupState::Interrupted);
    assert_eq!(interrupted.last_error_kind, Some(ErrorKind::Transient));
    assert!(interrupted.final_write_pending);
    assert_eq!(interrupted.attempt, 0);
    let raw = fixture.env.raw();
    let expected = Snapshot::from([(
        interrupted.remote_path.unwrap().to_string(),
        hash_file(&fixture.source.join(name)),
    )]);
    assert_eq!(raw.snapshot(&fixture.folder()).await, expected);
    let hits = proxy.hits();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].method, "MOVE");
    assert!(
        hits[0]
            .upstream_status
            .is_some_and(|status| (200..300).contains(&status))
    );

    fixture.clock.advance(time::Duration::seconds(2));
    let recovered = run(&engine).await;
    assert_eq!((recovered.uploaded, recovered.verified), (0, 1));
    let verified = fixture.item(id);
    // Interrupted -> Queued charges the retry before the unowned verify claim.
    assert_eq!(verified.attempt, 1);
    assert!(!verified.owned_remote);
    assert!(!verified.final_write_pending);
    engine.sweep_temp().await.unwrap();
    fixture.assert_no_temps().await;
    assert_eq!(fixture.assert_backups(&[(id, name)]).await, expected);
}
