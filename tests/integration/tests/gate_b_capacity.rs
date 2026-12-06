#![allow(clippy::unwrap_used)]

use opennas_core::{ErrorKind, state::BackupState};
use opennas_integration_tests::{Fixture, docker_webdav, generate, run};
use reqwest::StatusCode;

// Cargo runs this test binary separately from the other WebDAV tests. Its
// filler occupies the mount shared by both authenticated DAV roots.
struct FullTmpfs(bool);

impl FullTmpfs {
    fn fill() -> Self {
        let guard = Self(true);
        let output = docker_webdav(&[
            "sh",
            "-ec",
            r#"
            free_kib=$(df -k /srv/dav | awk 'NR==2 { print $4 }')
            test "$free_kib" -gt 256
            dd if=/dev/zero of=/srv/dav/.gate-b-fill bs=1024 count=$((free_kib - 256))
            test "$(df -k /srv/dav | awk 'NR==2 { print $4 }')" -eq 256
            "#,
        ])
        .unwrap();
        assert!(
            output.status.success(),
            "fill fixture tmpfs: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        guard
    }

    fn free(mut self) {
        let output = docker_webdav(&["truncate", "-s", "0", "/srv/dav/.gate-b-fill"]).unwrap();
        assert!(
            output.status.success(),
            "free fixture tmpfs: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.0 = false;
    }
}

impl Drop for FullTmpfs {
    fn drop(&mut self) {
        if self.0 {
            let _ = docker_webdav(&["truncate", "-s", "0", "/srv/dav/.gate-b-fill"]);
        }
    }
}

#[tokio::test]
async fn real_tmpfs_exhaustion_returns_507_preserves_backups_and_resumes() {
    let fixture = Fixture::new("full");
    let raw = fixture.env.raw();
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let original = "already-verified.bin";
    fixture.seed(original, b"remote bytes that must survive ENOSPC");
    let original_id = fixture.enqueue(&engine, original).await;
    assert_eq!(run(&engine).await.verified, 1);
    let verified_before = fixture.item(original_id);
    let before = fixture.assert_backups(&[(original_id, original)]).await;

    let name = "larger-than-free-space.bin";
    generate(&fixture.source.join(name), 1024 * 1024);
    let id = fixture.enqueue(&engine, name).await;
    let full = FullTmpfs::fill();
    let probe = format!("{}/http-status-probe.bin", fixture.folder());
    let response = raw
        .put_request(&probe)
        .body(vec![0; 1024 * 1024])
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(run(&engine).await.interrupted, 1);
    assert_eq!(
        engine.status().await.unwrap().paused_reason,
        Some(ErrorKind::StorageFull)
    );
    let interrupted = fixture.item(id);
    assert_eq!(interrupted.state, BackupState::Interrupted);
    assert_eq!(interrupted.last_error_kind, Some(ErrorKind::StorageFull));
    assert_eq!(interrupted.attempt, 0);
    assert!(interrupted.temp_path.is_some());
    fixture.assert_no_temps().await;
    assert_eq!(raw.snapshot(&fixture.folder()).await, before);
    assert_eq!(fixture.item(original_id), verified_before);

    full.free();
    engine.resume().await.unwrap();
    assert_eq!(run(&engine).await.verified, 1);
    assert_eq!(engine.status().await.unwrap().paused_reason, None);
    assert_eq!(fixture.item(id).attempt, 0);
    assert_eq!(fixture.item(original_id), verified_before);
    engine.sweep_temp().await.unwrap();
    fixture.assert_no_temps().await;
    fixture
        .assert_backups(&[(original_id, original), (id, name)])
        .await;
}
