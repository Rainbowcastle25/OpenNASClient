# Progress log

Record **actual** command output summaries. Never record expected results as actual.

## Environment and verification status
| Item | Status |
| --- | --- |
| Local Linux build/tests | Gate B suite passing (46/46, 2 consecutive runs, 2026-12-06) |
| Hosted GitHub Actions CI | **Unverified**. Nothing pushed (pushing needs owner authorization) |
| iOS simulator | Not started (Phase 3) |
| Physical device / real NAS | Not started (Gate D) |

## 2026-12-06: Phase 0 (Opus)
- Inspected the repo: it had only an initial README. Public GitHub repo, so standard hosted runners are free.
- Wrote the architecture overview, backup state machine, threat model v0, ADRs 0001–0008, AGENTS.md, README, SECURITY.md, APPLE_SETUP.md, ROADMAP, TASKS (GA-1) and the tech-debt register.
- iOS feasibility (ADR-0005): the PhotoKit background upload (`PHAssetResourceUploadJob`, iOS 26.1+, new extension protocol in iOS 27) accepts an arbitrary runtime `URLRequest`, and Nextcloud already uses it for WebDAV PUT. Bytes can't be transformed. The jobs must be acknowledged. The `BackgroundUploadURLBase` key was **not found** in public sources (open question). Self-signed TLS pinning won't apply to OS-managed transfers (major Gate D risk).
- Gate A delegated to GPT Sol (GA-1).

## 2026-12-06: GA-1 implementation (Sol)

Local verification used Rust 1.100.0 through mise and Docker Compose 5.8.1.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `cargo test --locked` | 6 unit tests passed, including all 81 state pairs. 0 failed, 0 ignored. 0 doctests. |
| `cargo deny check` | Advisories, bans, licenses and sources passed with development dependencies included. Warnings for duplicate `base64` and `windows-sys` versions and unused `BSD-2-Clause` and `Zlib` allowances. |
| `scripts/webdav-test-env.sh test` | 8 passed, 0 failed, 0 ignored. Apache httpd 2.4.71 reported healthy on `127.0.0.1:8443`. |
| `scripts/webdav-test-env.sh down` | Passed. The WebDAV container and network were removed. |
| `actionlint` (1.7.8) | Passed. |
| `bash -n scripts/webdav-test-env.sh` and `docker compose config -q` | Passed. |
| `git status --short` after the implementation commits | Only the unrelated untracked `docs/architecture/engine-contracts.md` was present. |

Apache returned HTTP 412 for `MOVE` with `Overwrite: F` and for `PUT` with `If-None-Match: *` when the target already existed. GET verified the original destination bytes after both requests and the original source bytes after MOVE. The second user could access its own DAV root and Apache returned 401 for `opennas-test` on that root. OpenSSL verified the server certificate for both `localhost` and `127.0.0.1`.

CI prints Apache logs on every integration failure. In keeping with ADR-0008, only manual runs upload them as a three-day artifact. Hosted Linux and Windows jobs and Gate A sign-off are pending.

## 2026-12-06: Gate A sign-off (Opus review)
- Reviewed GA-1 commits dd064c5..d012f58. All four action SHAs match their tags through the GitHub API. No TLS bypass and no ignored tests.
- Re-ran independently: clippy `-D warnings` was clean. `cargo test --locked`: 6 passed. `scripts/webdav-test-env.sh test`: 8 passed, 0 ignored.
- **Gate A: PASSED locally.** Hosted CI is still unverified (TD-1).
- P1-1 (core domain types) delegated to Sol.

## 2026-12-06: P1-1 implementation (Sol)

Local verification used Rust 1.100.0 through mise and cargo-deny 0.22.3.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed. |
| `cargo check -p opennas-core --all-features` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed without warnings. |
| `cargo test --locked` | 28 unit tests and 1 compile-fail doctest passed. 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-core --all-features` | 30 unit tests and 1 compile-fail doctest passed. 0 failed, 0 ignored. The feature tests exercise async hashing and the manual clock. |
| `cargo deny check` and `cargo deny --all-features check` | Advisories, bans, licenses and sources passed. Warnings covered duplicate `base64`, `getrandom`, and `windows-sys` versions and the unused `BSD-2-Clause` allowance. The `--all-features` flag required placement before `check`. |
| `git diff --check` | Passed. |

The two seeded path properties each ran 512 cases. Adversarial unit cases cover literal and encoded dot segments, encoded separators, malformed UTF-8, mismatched origins, prefix siblings, Unicode expansion, and Windows device and drive names. The WebDAV integration suite is outside this core-only task's scope.

`RemotePath::from_href` decodes each segment once, compares the decoded base before NFC normalization, and accepts one trailing slash on a collection href. `ServerConfig` checks the parsed base path for encoded separators and malformed escapes. Local restore rejects Windows-invalid names across platforms. HTTP 404 maps to `Permanent` under the state machine's fallback rule. The synchronous hash reader uses `buf_size` to limit each read within its fixed 256 KiB buffer. Retry jitter is additive up to the base delay, with a 15-minute cap on the result. The eight-attempt limit is reached first with the current constants.

## 2026-12-06: P1-1 review (Opus)
- Reviewed dd3cae0..1997a6b. Href containment, encoded separators, dot segments and the prefix-sibling base are correctly rejected. Secret redaction is tested. Re-ran `cargo test --locked`: passing.
- Design gap found: NFC normalization means foreign NFD names can't be fetched by reconstructed URL. Fix scheduled in P1-3 (keep the raw href).
- P1-2 (storage) and P1-3 (protocol) delegated in parallel.

## 2026-12-06: P1-2 review (Opus)
- Merged p1-2-storage (5618f29) fast-forward. Reviewed the schema CHECK constraints (required facts per state, `verified_sha256 = local_sha256` enforced in SQL), CAS transition SQL, IMMEDIATE-transaction claim and recovery, and the append-only event triggers.
- Re-ran `cargo test --locked`: 28 core + 20 storage unit tests + 1 doctest passed, 0 ignored.
- Notes carried into P1-4: (a) `Interrupted → Queued` clears `temp_path`, so the backup crate must delete the temp object (or record it) before re-queueing, and must also run a periodic sweep of `.opennas/tmp/` for orphaned `.part` files not referenced by any live item; (b) a late external OS callback must be matched by `external_job_id`, not just the item id.

## 2026-12-06: P1-3 review and merge (Opus)
- Reviewed the pinned-leaf verifier (constant-time fingerprint check, validity dates, TLS 1.2/1.3 handshake signatures verified via ring provider algorithms), redirects disabled, multistatus body cap, exact-href preservation, `OwnedRemoteObject` restriction.
- Merged p1-3-protocol (resolved Cargo.toml conflict, regenerated lockfile). Verification on the merged tree: fmt ok; clippy `-D warnings` clean; unit tests 28 core + 9 protocol + 20 storage + 1 doctest passed; `cargo deny check`: advisories/bans/licenses/sources ok; `scripts/webdav-test-env.sh test`: 8 smoke + 5 transport passed, 0 ignored (507 storage-full confirmed).
- **Phase 1 foundations complete.** P1-4 (backup engine) delegated.

## 2026-12-06: P1-4 backup engine implementation (Sol)

Local verification used Rust 1.100.0 through mise, cargo-deny 0.22.3, and the loopback Apache 2.4.71 Docker fixture.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings, including a second run with `--all-features`. |
| `cargo test --locked` | 86 unit tests passed (26 backup, 29 core, 9 protocol, 22 storage) and 1 compile-fail doctest passed. 0 failed, 0 ignored. |
| `cargo deny check` and `cargo deny --all-features check` | Advisories, bans, licenses and sources passed. Warnings covered duplicate `base64`, `getrandom`, `io-lifetimes`, `syn`, and `windows-sys` versions and the unused `BSD-2-Clause` allowance. |
| `scripts/webdav-test-env.sh test` | 18 passed (5 backup, 8 smoke, 5 protocol), 0 failed, 0 ignored. The backup suite verified byte equality after restoring 5 MiB, distinct destinations, identical-file deduplication, bad-credential pause, and the quarantine source precondition. |
| `scripts/webdav-test-env.sh down` | Passed. Removed the test container and network. |

The expanded Docker suite initially exposed Apache returning 403 for two concurrent MKCOLs when the second filesystem create hit EEXIST. The transport now confirms the collection with PROPFIND after that response. The full suite passed after the fix.

Storage v2 persists the original destination and conflict index, remembers used external job IDs, and commits duplicate resolution through the allowed state edges in one transaction. A migration regression exercises v1 records, including ambiguous legacy job IDs. Quarantine requires durable ownership, uses the exact href, and sends a source precondition when a strong ETag is available.

Restore uses a directory-relative no-clobber hard link after hash verification. The destination filesystem must support hard links. Local source paths are UTF-8. A directory restore needs a trusted manifest hash or a verified SQLite hash for each file. The temp sweep uses the coordinating store's live references. Verification here was on Linux. Windows, actual NAS behavior, and Gate B sign-off remain pending.

`cap-std` and `cap-fs-ext` provide no-follow filesystem operations with directory handles. `tokio-util` supplies cancellation tokens and streaming reads. `tempfile` is a development dependency for isolated local fixtures. The cargo-deny exception is scoped to the Windows dependency `winx` and its Apache-2.0 license with LLVM exception.

## 2026-12-06 P1-5 review fixes (Sol)

Local verification used Rust 1.100.0 through mise, cargo-deny, and the loopback Apache 2.4.71 Docker fixture.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `cargo test --locked` | 103 unit tests passed (40 backup, 29 core, 10 protocol, 24 storage), plus 1 compile-fail doctest. 0 failed, 0 ignored. |
| `cargo deny check` | Advisories, bans, licenses and sources passed. Warnings covered duplicate `base64`, `getrandom`, `io-lifetimes`, `syn`, and `windows-sys` versions and the unused `BSD-2-Clause` allowance. |
| `scripts/webdav-test-env.sh test` | 19 passed (6 backup, 8 smoke, 5 protocol), 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh down` | Passed. The fixture container and network were removed. `docker compose ps` showed no running fixture. |

| Finding | Regression evidence on the P1-4 baseline |
| --- | --- |
| 1 | The fake transport and Docker regressions both saw the replacement moved and the original bytes written at its former path. The passing tests cover a missing validator in the fake transport and strong and weak Apache validators. Apache fixture mtimes are set explicitly for deterministic ETags. |
| 2 | The second store swept one live temp belonging to the first store. The v2 migration regression also confirmed the baseline stayed at schema 2. |
| 3 | The late upload commit succeeded against the new claim. The passing tests exercise an actual second lease holder, recovery and re-claim, and renewal through the timeout boundary. |
| 4 | Publishing succeeded after the staged file entry was substituted. |
| 5 | The lost final MOVE at the retry limit produced `Failed`. The passing tests also cover cancellation after placement and crash recovery with an outstanding final-write intent. |
| 6 | The expired job stayed `Transferring` during a scheduler pass. The passing tests also reconcile the OS job set and exercise job and generation guards from a non-holder. |
| 7 | An mtime-only change left the existing version `Failed`. The passing tests also restart with a persisted rescan obligation. |
| 8 | A listing with another valid child gave no truncation indication. The passing tests also check the explicit directory-restore error. |
| 9 | A failed temp DELETE returned a transport error from the scheduler before the unrelated item could run. |
| 10 | The attempt count was zero when the quarantine MOVE started. The passing tests also restart after a lost quarantine response and confirm that the count stays at one. |

The v3 migration adds the store identity and engine lease, item claim generations, write and quarantine intent, final and orphan metadata, rescan obligations and temp cleanup backoff. The tests reopen a v2 store and exercise all 81 state pairs. The config-supplied ID still controls the final destination prefix. The SQLite-generated UUID scopes temporary files, and legacy unscoped files are preserved. Existing tests now take a second store lease for simulated restarts and check removal of temp bytes using their actual uploaded path after the reference is cleared. No tests were skipped. The state machine, module contracts, architecture overview, threat model and tech-debt register describe the changed behavior and accepted residual risks.

The write validator follows ADR-0009 and comes from a separate PROPFIND. The tests verify protection against replacement after that observation. A replacement between the final write and its PROPFIND would require a validator tied to the write response to distinguish. Windows and physical devices were outside the local verification.

## 2026-12-06: P1-4/P1-5 review rounds (Opus + Sol High reviewers)
- Round 1 (independent Sol High review of P1-4) found 10 defects, including quarantine of foreign files, a cross-device temp sweep, stale-worker commits and a restore staging race. ADR-0009 was written and P1-5 fixed all 10 (each with a regression test that failed before the fix). Opus re-ran: 103 unit + 1 doctest + 19 integration passed.
- Round 2: the first attempt was blocked by the provider content filter and re-run with correctness-focused wording. It found 8 more defects (a delayed external callback validator, lease takeover under a live worker, rescan loops, a reconcile snapshot race, an integrity budget bypass, restore across mounts). ADR-0009 Amendment 1 replaces the heartbeat lease with an OS file lock. P1-6 delegated.
- Gate B remains blocked on P1-6.

## 2026-12-06: P1-6 round-two correctness fixes

Verified locally through mise with Rust 1.100.0 and the loopback Apache WebDAV fixture.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passed. |
| `cargo test --locked` | 115 unit tests passed (50 backup, 29 core, 10 protocol, 26 storage) plus 1 compile-fail doctest. 0 failed, 0 ignored. Both exhaustive state-pair tests passed. |
| `cargo deny check` | Advisories, bans, licenses and sources passed. Six warnings covered duplicate versions of `base64`, `getrandom`, `io-lifetimes`, `syn` and `windows-sys`, and the unused `BSD-2-Clause` allowance. |
| `scripts/webdav-test-env.sh test` | 19 passed (6 backup, 8 smoke, 5 protocol). 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh down` | Passed. The fixture container and network were removed. |

| Finding | Regression and result before the fix |
| --- | --- |
| 1 | `r2_1_delayed_external_callback_preserves_the_foreign_replacement` failed because the callback recorded the replacement's validator and quarantine moved it. The callback now uses only a strong validator from the original PUT response. |
| 2 | `r2_2_live_engine_excludes_takeover_across_clock_jumps_then_releases_on_drop` failed on live takeover. `r2_2_non_holder_can_only_report_external_outcomes` first failed on cancellation and later exposed unguarded reconciliation. `r2_2_cleanup_preserves_a_replacement_of_the_validated_temp` failed because DELETE removed the replacement. The OS lock fences recovery and cancellation, callback writes are job-scoped, and temp DELETE honors a known strong validator. `r2_2_engine_lock_requires_ownership_and_persists_diagnostic_generation` also checks drop, reacquisition and generation in SQLite. |
| 3 | `r2_3_duplicate_verifies_while_temp_cleanup_retries_across_restart` and `r2_3_lost_move_duplicate_verifies_despite_failed_temp_cleanup` failed with the matching item still `Interrupted`. The duplicate enters unowned verification with an independent durable temp cleanup obligation. |
| 4 | `r2_4_rescan_refreshes_historical_failed_hash_and_preserves_cancellation` failed because the historical version stayed `Failed`. Rescan settlement re-queues eligible failed versions and refreshes source facts atomically. Cancelled versions stay cancelled. |
| 5 | `r2_5_twelve_source_changes_back_off_and_each_scheduler_run_terminates` failed because one run chased all twelve changes. Repeated source changes persist their next due time and carry their backoff across versions. `r2_4_r2_5_v3_upgrade_preserves_pending_rescans_and_engine_generation` failed on the missing schema columns before v4. |
| 6 | `r2_6_reconcile_does_not_expire_jobs_planned_after_the_snapshot` failed by expiring both jobs. Reconciliation now matches only missing job ID and generation pairs from the pre-query snapshot. |
| 7 | `r2_7_corrupt_placements_without_a_validator_exhaust_the_integrity_budget` failed with `Verified` and attempt 0 after eight corrupt placements. A suffix re-plan charges the integrity failure and the eighth attempt ends in `Failed(Integrity)`. |
| 8 | `r2_8_stages_beside_the_target_to_avoid_cross_device_publish` failed with injected `CrossesDevices`. Staging and publish now share the target parent directory and cleanup still uses the open handle. |
| 9 | The strengthened baseline run at `aaff9eb` had two failures and three passes. F3 failed on live takeover and F6 failed by expiring the post-snapshot job. Fake F1, trusted-hash F8 and the second-retry F9 already passed. Docker F1 ran separately and failed because it moved the replacement before re-uploading the original. All six pass with the fixes. |

Schema v4 preserves diagnostic engine and item claim generations, removes the heartbeat, makes existing rescan obligations due, and adds rescan backoff, validated temp metadata and independent duplicate cleanup records. It clears old external quarantine validators captured after the write. The state machine, engine contracts, overview and ADR-0009 cross-references document the changes. The obsolete heartbeat-renewal test now exercises lock ownership and generation. The lost-MOVE cleanup fixture keeps the original temp content so it still matches the persisted PUT validator. The restore mount regression uses a publish seam that returns the cross-device error. Gate B sign-off remains with P2-1.

## 2026-12-06: P1-6 verification (Opus)
- Re-ran on 8879532: clippy `-D warnings` clean; unit tests 50 backup + 29 core + 10 protocol + 26 storage + 1 doctest passed; integration 6 backup + 8 smoke + 5 transport passed; 0 ignored. The engine lock uses `File::try_lock` (storage/src/lease.rs).
- Review round 3 is deferred to the Gate B sign-off review, which covers the engine and the Gate B suite together. P2-1 delegated.

## 2026-12-06 P2-1 Gate B integration suite (Sol)

The suite covers every Gate B item with independent raw GET and recursive remote snapshots, persistent SQLite assertions, real tmpfs exhaustion and pipe-signalled child-process crashes. See the [Gate B test map](docs/development/gate-b.md).

| Command | Result |
| --- | --- |
| `mise x rust@1.100.0 -- cargo fmt --all --check` | Passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `mise x rust@1.100.0 -- cargo test --locked` | 115 unit tests and 1 compile-fail doctest passed. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo deny check` | Advisories, bans, licenses and sources passed. Warnings for duplicate base64, getrandom, io-lifetimes, syn and windows-sys versions and the unused BSD-2-Clause allowance. |
| `scripts/webdav-test-env.sh test`, run 1 | 42 passed, 0 failed, 0 ignored, 0 filtered out. Wall time 75.157 s. |
| `scripts/webdav-test-env.sh test`, run 2 | 42 passed, 0 failed, 0 ignored, 0 filtered out. Wall time 68.212 s. |
| `scripts/webdav-test-env.sh down` | Passed. The fixture container and network were removed. |

Each integration run included 23 new tests and the 19 existing tests. Wall times include fixture startup.

The source traversal regression initially failed with `assertion left == right failed: left: Permanent, right: InvalidInput`. The engine already refused the path. The fix maps local invalid-input errors to `InvalidInput`.

Apache returned a weak ETag immediately after a fresh MOVE, causing both initial corruption tests to report `Elapsed(())` while waiting for quarantine. The tests now backdate their fixture temp objects before MOVE so Apache emits the strong ETag required by the contract. The initial MOVE recovery assertions expected zero attempts and reported `left: 1, right: 0`. Both now assert the documented one-attempt charge on Interrupted → Queued and independently assert zero re-uploads and exactly one remote copy.

The concurrent test stages both real uploads before controlling delivery order of the two final MOVE requests. The child recovery tests use actual SIGKILL at all three requested points on Linux. Gate B sign-off remains with Opus. Hosted CI remains unverified.

## 2026-12-06: Gate B suite and review round 3 (Opus)
- P2-1 is at dfa90d6. Opus re-ran it independently: fmt ok, clippy clean; 115 unit tests + 1 doctest; cargo deny ok; `scripts/webdav-test-env.sh test` gave 42 passed, 0 ignored, in 66.7 s.
- Round 3 (Sol High) considers items 1–6, 7a–c, 7e, 7f, 7h and 7i adequately proven. Its confirmed findings: destination change falsely reports items as backed up (High); a partial upload persists until resume after a 507 (7g); a quarantined intact copy isn't restorable after a false mismatch; direct restore of an NFD directory returns 404; and 7d doesn't prove temp cleanup. **Gate B is held.** P2-2 delegated.

## 2026-12-06 P2-2 round-three fixes (Sol)

| Item | Regression evidence and fix |
| --- | --- |
| 1 | `r3_1_verified_store_refuses_a_different_destination_root` initially started and reported one backed-up item against the other DAV root. The store now binds the normalized HTTPS collection and device folder under the OS lock before recovery. The v4 migration regression initially failed on the missing fingerprint column and now checks adoption and reopening. A core test covers default ports, host case and URL encoding while preserving distinct collection names. |
| 2 | `r3_2_real_tmpfs_exhaustion_cleans_the_partial_before_resume` initially returned 207 for the seeded partial where 404 was required. `r3_2_paused_cleanup_keeps_a_failed_delete_pending_with_backoff` initially observed zero cleanup failures because the engine had never attempted cleanup. The engine attempts DELETE while paused and keeps failed cleanup pending with backoff. After the fix, temporarily bypassing the engine's DELETE call reproduced the 207 in 7g. |
| 3 | `r3_3_restore_recovers_an_intact_quarantine_after_the_source_disappears` initially returned `ItemUnavailable`. The engine now persists the quarantine path and expected hash and publishes item restores only after a matching readback. The corrupt-copy companion checks `Integrity` and an empty restore target. The v5 migration regression initially failed on the missing intent column and now checks that an existing pending move and its attempt charge survive the migration. |
| 4 | `r3_4_restores_a_listed_nfd_directory_directly` initially returned HTTP 404. The directory restore API now takes the listed entry and uses its exact href at every level. |
| 5 | `r3_5_reset_mid_put_retries_once_and_sweep_leaves_no_partial_upload` passed with the existing engine. The test writes and reads the cut body prefix at the recorded temp path before retry. Temporarily bypassing the shared engine DELETE call made it fail with 207 at that path after retry and sweep, where 404 was required. |

Both DELETE mutations were reverted. Schema v5 adds destination binding for legacy and new stores. Schema v6 preserves pending quarantine intent and adds retained-copy metadata. The [engine contracts](docs/architecture/engine-contracts.md), [state machine](docs/architecture/backup-state-machine.md) and [Gate B test map](docs/development/gate-b.md) describe the changes. The lease and concurrency fixtures now preserve the configured device folder and proxy URL respectively when reopening stores. Their initial full checks exposed these fixture mismatches after destination binding was enabled.

| Command | Result |
| --- | --- |
| `mise x rust@1.100.0 -- cargo fmt --all --check` and `git diff --check` | Passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings, including a separate run with `--all-features`. |
| `mise x rust@1.100.0 -- cargo test --locked` | 119 unit tests passed (51 backup, 30 core, 10 protocol, 28 storage), plus 1 compile-fail doctest. 0 failed and 0 ignored. |
| `mise x rust@1.100.0 -- cargo deny check` | Advisories, bans, licenses and sources passed. Existing warnings cover five duplicate dependency versions and the unused BSD-2-Clause allowance. |
| `scripts/webdav-test-env.sh test`, final run 1 | 46 passed, 0 failed, 0 ignored and 0 filtered out. Wall time 74.347 s. |
| `scripts/webdav-test-env.sh test`, final run 2 | 46 passed, 0 failed, 0 ignored and 0 filtered out. Wall time 69.837 s. |
| `scripts/webdav-test-env.sh down` | Passed after the consecutive runs. Docker removed the fixture container and network. |

## 2026-12-06: **Gate B: PASSED locally** (Opus sign-off)
- HEAD ca70c7f. Independent Opus run: `cargo fmt --check` ok; clippy `--all-features -D warnings` clean; `cargo test --locked` gave 51 backup + 30 core + 10 protocol + 28 storage + 1 doctest = 120 passed, 0 ignored; `cargo deny check`: advisories, bans, licenses and sources ok; `scripts/webdav-test-env.sh test` **run 1: 46 passed / 0 failed / 0 ignored; run 2: 46 passed / 0 failed / 0 ignored**. No `#[ignore]`, `continue-on-error` or TLS bypass anywhere.
- Review history: 3 independent Sol High rounds (10 + 8 + 5 confirmed findings, all fixed with regression tests that failed first). ADR-0009 and its amendment were written along the way.
- Every Gate B item 1–7i is mapped in `docs/development/gate-b.md`.
- **Unverified:** hosted GitHub Actions (nothing pushed; TD-1), Windows runtime behaviour, and real UGREEN WebDAV behaviour (Gate D).

## 2026-12-06: Phase 3 started (Opus)
- P3-1 UniFFI bindings merged (4ab12b1). Opus re-ran on the merged tree: clippy `--all-features -D warnings` clean; 127 unit tests passed; `scripts/webdav-test-env.sh test` 47 passed; 0 ignored. Swift sources generate on Linux. **Swift compile, XCFramework and simulator: unverified** (no macOS here, nothing pushed).
- P3-0 mockup `design-mockups/opennas-v1.html` (icon-first, Blueprint) is waiting on Rain's approval. No production UI code until approved (Rain's design rule).

## 2026-12-06: P3-2 Desktop File Workspace

The approved text-led File Workspace is implemented in Tauri 2 and Svelte 5. The Rust host uses the system credential store, existing HTTPS WebDAV transport, and backup engine for file browsing, bounded previews, backups, and verified restores. The desktop workspace also filters the open folder by media type and displays queue status and engine alerts.

| Command | Result |
|---|---|
| `npm ci` and `npm run check` in `apps/desktop` | Passed. Svelte reported 0 errors and 0 warnings. |
| `npm run tauri -- build --debug --no-bundle --ci -- --locked` | Frontend build and Linux desktop binary passed. |
| `cargo fmt --all --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| `cargo test --locked` | 127 passed including 1 doctest, 0 failed, 0 ignored. |
| `cargo deny check` | Advisories, bans, licenses and sources passed, with warnings for duplicate versions and an unused license allowance. |
| `scripts/webdav-test-env.sh test` | 47 passed, 0 failed, 0 ignored. |
| `actionlint .github/workflows/rust.yml` | Passed. |
| `npm audit` in `apps/desktop` | 0 vulnerabilities reported. |

The Linux desktop smoke used the native credential store and file pickers with the Docker fixture. It connected over HTTPS, browsed the collection, uploaded and verified a PNG, reopened the app with the persisted verified record, and restored the PNG. The restored SHA-256 matched both the original and verified hashes in SQLite. `scripts/webdav-test-env.sh down` stopped and removed the fixture.

The Linux CI job now builds the frontend and installs the native build dependencies before workspace clippy. Windows desktop, hosted CI, vendor-specific NAS integrations, and the SwiftUI app remain unverified or pending. See [desktop setup](docs/development/desktop.md).

## 2026-12-06: First hosted CI (PR #1)
- Branch `p3-file-workspace` pushed (owner authorized PRs). **Hosted CI, first run:** fmt-clippy, test, deny, integration (Docker WebDAV) and test-windows all **passed** on GitHub-hosted runners. The macOS `bindings` job was queued at the time of writing.
- P3-2R desktop review (Sol High) confirmed 6 findings (account-keyed store, restorable names, preview bounds, duplicate hrefs, certificate rotation UX, Windows IPC scheme) and 1 plausible one (webview-controlled pin). P3-2F delegated.

## 2026-12-06: P3-2F desktop review fixes (Sol)

| Finding | Regression evidence and fix |
| --- | --- |
| 1. Account scope | `usernames_at_the_same_collection_never_share_verified_records` initially found one verified row under both accounts. The system credential profile and SQLite filename now use the same URL-and-username digest. `native_profile_preserves_the_account_id_across_password_and_trust_changes` checks the profile format and stable ID. The iOS bindings guide records the same keying rule. |
| 2. Restore names | `verified_unix_name_with_a_colon_restores_unchanged` initially failed with `InvalidRestoreName`. Restore keeps valid Unix names, maps Windows-reserved names before suffixing, and returns the original and actual paths. `portable_restore_names_map_reserved_characters_and_windows_devices` and `portable_restore_applies_conflict_suffix_after_mapping_and_reports_the_name` exercise the mapping on any platform. |
| 3. Preview limits | `newer_preview_cancels_the_previous_transfer_before_starting` initially observed an overlapping transfer and `preview_rejects_a_small_png_with_excessive_dimensions` initially accepted the oversized PNG. Rust serializes cancellable requests, parses JPEG/PNG dimensions and returns binary IPC. Companion tests cover a stale request and an image at the pixel limit. |
| 4. Duplicate hrefs | `duplicate_hrefs_keep_first_metadata_and_leave_room_for_distinct_entries` initially returned the same href twice. The parser preserves the first entry, counts conflicting repetitions and applies the limit to unique hrefs. The desktop reports conflicts and keys rows by exact href. |
| 5. Trust | `connect_rejects_webview_supplied_pin` initially accepted the pin. The native profile owns trust. A rejected pinned handshake reports sanitized text and supplies certificate details for a native confirmation dialog. The existing `custom_ca_and_pinned_leaf_connect_but_wrong_pin_and_system_roots_fail` integration test now checks the changed leaf details and sanitized message. |
| 6. Windows IPC | `windows_webview_uses_the_ipc_scheme_allowed_by_csp` initially found HTTP selected with HTTPS allowed by CSP. The main window now uses the HTTPS scheme. A separate, non-required `desktop-windows` workflow builds changes under `apps/desktop/**` on `windows-2025`. |

| Command | Result |
| --- | --- |
| `npm ci` and `npm run check` in `apps/desktop` | Passed. Svelte reported 0 errors and 0 warnings. npm reported 0 vulnerabilities. |
| `mise x rust@1.100.0 -- npm run tauri -- build --debug --no-bundle --ci -- --locked` | Passed. Built the frontend and Linux debug desktop application. |
| `mise x rust@1.100.0 -- cargo fmt --all --check` and `git diff --check` | Passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| `mise x rust@1.100.0 -- cargo test --locked` | 130 unit tests passed (56 backup, 30 core, 5 mobile, 11 protocol, 28 storage) plus 1 compile-fail doctest. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo test --locked -p opennas-desktop` | 8 passed, 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo deny check` | Advisories, bans, licenses and sources passed. 29 duplicate dependency warnings and 5 unused license allowance or exception warnings. |
| `scripts/webdav-test-env.sh test`, then `down` | 47 passed, 0 failed, 0 ignored. The Docker fixture and network were removed. |
| `mise x actionlint@1.7.8 -- actionlint` | Passed. |
| `harness check` | Exit 0, UNWIRED. The repo has no `tools/playtest/` configuration. |

An automated Linux WebKit smoke with isolated Secret Service and the loopback Docker fixture verified that dismissing the native certificate prompt leaves the original pin set, confirming the prompt permits connection, and restarting uses the saved replacement. It also verified that an oversized PNG is rejected and that binary IPC renders a valid PNG. Windows runtime and the new hosted job remain unverified. The desktop adds `imagesize` for header-only image dimension checks, reuses `tempfile` for isolated database tests, and drops its direct `base64` dependency. Collection-only databases from earlier desktop builds stay in place. Save credentials again to open the new account-scoped store. Certificate changes during an open session require reconnecting from a fresh process.

## 2026-12-07: Phase 3 status (Opus)
- **Desktop (P3-2/P3-2F):** File Workspace (Tauri 2 + Svelte 5). The review findings are fixed (account-keyed stores, restorable names, preview bounds, native certificate trust). Hosted CI on PR #1 has all 7 checks green, including the Windows desktop build.
- **iOS (P3-3/P3-3F):** SwiftUI app plus the PhotoKit background-upload extension, Keychain, the URLSession fallback, and Rust-fenced handoffs (ADR-0005 Amendment 1). A Sol High review found 8 confirmed issues, all fixed. **Hosted macOS CI: the XCFramework builds, the app and extension compile, and 18/18 Swift tests pass on the iPhone simulator** (PR #2 at 34e13d2). Merged into `p3-file-workspace`.
- **Gate C (end-to-end desktop + simulator):** partial. The desktop end-to-end run against the Docker WebDAV server was done manually on Linux (connect, browse, upload, verify, restore). The iOS app is tested at the unit and logic level on the simulator. A simulator end-to-end run against WebDAV isn't automated yet (the next task). Windows desktop runtime is unverified.
- **Gate D (device + real UGREEN NAS):** pending the owner's Apple Developer account. See the `APPLE_SETUP.md` checklist.

## 2026-12-10 P4-1 pairing contract and pinned client (Sol)

Implemented the shared v1 link and wire types, credential generation, and version compatibility in core. The protocol client checks companion identity over pinned TLS and validates the returned WebDAV account before handing it to the native caller. The initial minimum companion version is `0.1.0`. The core and protocol crates add 18 tests, including property tests and loopback TLS tests.

| Command | Result |
| --- | --- |
| `npm ci && npm run build` in `apps/desktop` | Passed. Built the frontend assets required for workspace Clippy. |
| `mise x rust@1.100.0 -- cargo build -p opennas-protocol` | Passed after resolving dependencies and again after the serde_json update. |
| `mise x rust@1.100.0 -- cargo fmt --all --check` and `git diff --check` | Passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. Two earlier runs each found one lint that was fixed. |
| `mise x rust@1.100.0 -- cargo test --locked -p opennas-core -p opennas-protocol` | 59 unit tests and 1 compile-fail doctest passed. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo test --locked` | 157 unit tests passed (61 backup, 39 core, 7 mobile, 21 protocol, 29 storage), plus 1 compile-fail doctest. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo deny check` | Advisories, bans, licenses and sources passed. 29 duplicate-version warnings, 5 unused license allowance or exception warnings, and 3 yanked Serde package warnings. |
| `mise x rust@1.100.0 -- cargo test -p opennas-integration-tests --locked` with `scripts/webdav-test-env.sh env` and the rootless fixture | 47 passed, 0 failed, 0 ignored, 0 filtered out. |
| `scripts/webdav-test-env.sh down` | Passed. Removed the loopback fixture container. |

The Docker socket was inaccessible. Compose against rootless Podman rejected the `uid=33` mount option, so the fixture was started directly with Podman using the same pinned Apache image, test configuration, and 64 MiB tmpfs. The fixture initialization set the same ownership inside the container. An initial integration invocation that inherited the default Docker socket stopped after 4 passed and 2 fixture command failures. The complete rerun used the rootless socket for the suite's Compose exec calls.

The first cargo-deny invocation found the tool missing. Cargo-deny 0.22.3 then found two advisories in the previously locked serde_json 1.0.156 (RUSTSEC-2026-0649 and RUSTSEC-2026-0650). The final audit passed after updating serde_json to 1.0.157.

## 2026-12-10 P4-3 desktop paste-link pairing (Sol)

Add NAS opens at launch and from Settings → Connection. Rust reads the clipboard, verifies the companion over pinned TLS, and shows the verified name, address and fingerprint prefix. The mandatory native confirmation precedes credential generation and claim. Pairing and the manual CLI share the same account-scoped credential storage and selection. The app opens the new collection through the existing connect command and preserves the active session if the replacement fails.

The desktop paste action also runs inspection. The webview keeps the clipboard contents out of its input field, and Rust re-reads the link and checks the inspection digest before confirmation. The error notices use actual protocol results. The mockup's sample countdown, alternate fingerprint and copy-update button are omitted. The pairing API does not supply an expiry timestamp or an observed fingerprint, and update instructions depend on the NAS installation.

| Command | Result |
| --- | --- |
| `mise x rust@1.100.0 -- npm ci` and `mise x rust@1.100.0 -- npm run check` in `apps/desktop` | Passed. 47 packages installed, 0 vulnerabilities, 0 Svelte errors and 0 Svelte warnings. An earlier Svelte check reported three element-binding warnings that were fixed. |
| `mise x rust@1.100.0 -- npm run build` in `apps/desktop` | Passed. Built the frontend assets used by the Rust checks. |
| `mise x rust@1.100.0 -- npm run tauri -- build --debug --no-bundle --ci -- --locked` | Passed. Built the Linux debug application. |
| `mise x rust@1.100.0 -- cargo fmt --all --check` and `git diff --check` | Passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed without warnings. |
| `mise x rust@1.100.0 -- cargo test --locked` | 158 unit tests and 1 compile-fail doctest passed. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo test --locked -p opennas-desktop` | 13 passed, 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo deny check` | Advisories, bans, licenses and sources passed with cargo-deny 0.22.3. 29 duplicate-version warnings, 5 unused license allowance or exception warnings, and 3 yanked Serde package warnings. An earlier run rejected the Boost licenses for the two Windows clipboard packages. The final run used exceptions scoped to their locked versions. |
| `mise x rust@1.100.0 -- cargo check --locked --target x86_64-pc-windows-gnu -p opennas-desktop` | Passed. Windows runtime remains unverified. |
| `harness check` | Exit 0, UNWIRED in 0 seconds. No configured playtest scenarios. |
| `python /tmp/opennas-p4-3-frontend-smoke.py apps/desktop/dist` | 4 UI groups passed and 0 failed in headless Chromium with simulated IPC. Covered the first-run route, manual fallback, paste and cancellation, opening the linked workspace, Settings, certificate and expiry errors, and both update notices. |

The manual Linux smoke against a local companion remains pending P4-4. This checkout has no companion server for checking native confirmation, backup, restore and post-revocation authentication end to end.

## 2026-12-10 P4-2 NAS companion service and image (Sol)

Implemented the loopback Rust pairing and admin service, the approved NAS screens, and the unprivileged HTTPS Apache WebDAV image. Device hashes are persisted with the device records so startup can regenerate the Apache password file. The link page’s cancel action consumes the selected token. Apache serves devices’ files as attachments with a sandboxed content policy because WebDAV and the admin app share an origin.

| Command | Result |
| --- | --- |
| `npm ci` and `npm run build` in `apps/desktop` | Passed. Built the frontend assets required for workspace Clippy. |
| `mise x rust@1.100.0 -- cargo fmt --all --check` and `git diff --check` | Both passed. |
| `mise x rust@1.100.0 -- cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed with 0 warnings. |
| `mise x rust@1.100.0 -- cargo test --locked` | 177 unit tests passed (61 backup, 19 companion, 40 core, 7 mobile, 21 protocol, 29 storage), plus 1 compile-fail doctest. 0 failed, 0 ignored. |
| `mise x rust@1.100.0 -- cargo check --locked --target x86_64-pc-windows-gnu --tests -p opennas-companion` | Passed. Cross-compiled the Windows test target for checking. Windows test execution remains unverified. |
| `mise x rust@1.100.0 -- cargo deny check` with cargo-deny 0.22.3 on PATH | Advisories, bans, licenses and sources passed. 29 duplicate-version warnings, 5 unused license allowance or exception warnings, and 3 yanked Serde package warnings. |
| `podman build --format=docker --layers -f companion/Dockerfile -t opennas-companion:p4-2 .` | Passed. Docker socket access was denied, so the build and run used rootless Podman. Docker image format preserved the healthcheck. |
| `podman healthcheck run`, `curl --cacert … --resolve localhost:18443:127.0.0.1 https://localhost:18443/pair/v1/info`, and verified `openssl s_client` piped to `openssl x509 -noout -fingerprint -sha256` | Passed. The internal healthcheck exited 0, HTTPS info returned 200, and the TLS leaf’s SHA-256 matched the admin dashboard. |
| `uv run --no-project --with /home/rain/dev/fleet/vendor/playtest-harness harness check` | Exit 0, UNWIRED. This checkout has no `tools/playtest/` configuration. |
| Headless Chromium and curl smoke against the loopback container | 5 groups passed, 0 failed. Covered the source-header replacement, setup and CSS, fingerprint, clipboard, claim and replay, device polling, authenticated WebDAV PROPFIND and PUT/GET, immediate revocation, logout, login, and credential-free logs. |
| `podman stop`, restart with the same mounts, child shutdown via `podman exec`, and a run with read-only data | 4 checks passed. SIGTERM yielded exit 0, restart kept the leaf and instance ID and rebuilt the revoked device’s empty password file, unexpected Apache exit yielded exit 1, and unwritable data yielded exit 1 with the path and Compose ownership guidance. All test containers were removed. |

An initial image run inherited Apache’s SIGWINCH stop signal. The image now sets SIGTERM explicitly and forwards it to Apache. The first authenticated DAV request returned 401 because the SHA-crypt library encoded the salt to 22 characters. The salt is now 16 encoded characters, with a regression assertion alongside SHA-crypt verification. Gate P remains the P4-4 follow-up.

## 2026-12-10 P4-4 Gate P integration suite + CI (Sol, finished by Opus)

Sol wrote most of P4-4: the fixture script, the HTTPS admin harness, the pairing and expiry tests, the companion mode for `webdav_transport`, the `test-ttl` image stage and the CI job. Sol stopped twice on Codex rate limits (429). The owner chose to have Opus finish it. Opus added an injectable TTL lookup so a unit test proves release builds ignore `OPENNAS_TOKEN_TTL_SECS` (Rust 2024's `set_var` is `unsafe`, which the workspace forbids). Opus also ran every verification below.

- `scripts/companion-test-env.sh` builds the release image and runs it on `127.0.0.1:18443` with tmpfs data and state. It drives the real HTTPS admin flow and runs `gate_p_pairing` and `webdav_transport` against the companion. It then rebuilds the `test-ttl` target for `gate_p_expiry`. It picks Docker, falls back to Podman, and honours a `CONTAINER_ENGINE` override.
- The release image receives `OPENNAS_TOKEN_TTL_SECS=0` too, and `release_image_ignores_zero_token_ttl_override` confirms the link still lasts 300 s and can be claimed.

| Command | Result |
| --- | --- |
| `scripts/companion-test-env.sh test`, run 1 (rootless Podman; the Docker socket is inaccessible here) | `gate_p_pairing` 7 passed, `webdav_transport` against the companion 5 passed, `gate_p_expiry` 1 passed. 13 passed, 0 failed, 0 ignored. Wall time 40.6 s. |
| `scripts/companion-test-env.sh test`, run 2, consecutive | 13 passed, 0 failed, 0 ignored. Wall time 8.5 s. |
| `scripts/companion-test-env.sh down` | Passed. No fixture container remains. |
| `scripts/webdav-test-env.sh test` via a temporary rootless Podman API socket | 47 passed, 0 failed, 0 ignored (6 + 10 + 1 + 16 + 1 + 8 + 5). Podman rejects the tmpfs `uid=33` option, so for this local run only `compose.yaml` dropped that option and chowned `/srv/dav` inside the container. The file was restored unchanged afterwards. A first attempt without the chown failed 5 tests because Apache could not create its lock DB, which is a fixture permission artifact. Hosted CI runs the unmodified fixture on Docker. |
| `cargo fmt --all --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings`, plus `-p opennas-companion --features test-ttl` and `-p opennas-integration-tests --features companion-tests` | All passed with 0 warnings. |
| `cargo test --locked` | 179 unit tests passed, 0 failed, 0 ignored. |
| `cargo test -p opennas-companion ttl`, with and without `--features test-ttl` | 1 passed each. |
| `cargo deny check` (0.22.3) | Advisories, bans, licenses and sources all ok. |
| `mise x actionlint@1.7.8 -- actionlint` | Passed. |
| Grep for `danger_accept_invalid_certs`, `curl -k`, `--insecure`, `#[ignore]`, `continue-on-error` | No matches. |

**Gate P: passed locally (two consecutive green runs).** Hosted CI is still to run on the PR. The manual desktop GUI smoke (paste link, native confirm, back up, restore, revoke) is still pending. The integration suite covers the same protocol path through `opennas_protocol::pair` and the engine.

## 2026-12-10 Gate P: PASSED (Opus sign-off, pending Sol review)
- PR #7 (draft) at 7b4d53d, rebased on main 7e19132 (includes the pinned X.509 v1 fix). **Hosted CI: all 8 checks passed**: `companion` (Gate P on hosted Docker, 3m26s), `integration` (Gate B with the unmodified fixture), `fmt-clippy`, `test`, `deny`, `test-windows`, `desktop-windows`, and macOS `bindings`.
- Local: Gate P 13/13 in two consecutive runs plus one run after the rebase. 182 unit tests passed, 0 ignored.
- At this point, Sol review, desktop runtime checks and real UGREEN NAS validation were pending.

## 2026-12-10 Phase 4 review fixes

- Apache DAV accepts request bodies over 1 GiB. The Gate P regression checks for `100 Continue` on an authenticated PUT whose declared length exceeds 1 GiB, without streaming that fixture payload. The pre-fix run returned 413.
- Desktop startup opens the remembered companion account and retains its paired certificate policy. Opening that profile through **Other WebDAV** also requires re-pairing if its certificate changes. Pairing commands accept an empty IPC request and validate the native clipboard digest before claiming a link.
- Claiming a link only completes the admin page that created it. Other outstanding links stay visible and cancellable.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, clippy with `test-ttl` and `companion-tests`, and `cargo deny check` passed. `cargo test --locked` passed 183 tests, `cargo test --locked -p opennas-desktop` passed 16, and `cargo test --locked -p opennas-companion --features test-ttl` passed 21. No tests were ignored.
- `CONTAINER_ENGINE=podman scripts/companion-test-env.sh test` passed 14/14 twice consecutively on loopback. The original integration suite passed 47/47 with a temporary Podman API socket and equivalent test-only fixture. Earlier attempts without the socket failed the two cases that call `docker compose exec`.
- `npm run check` and the embedded Linux debug build passed. In a private Xvfb display and Secret Service session with a loopback companion, the desktop passed first launch, native clipboard and confirmation, automatic reconnect after restart, backup and verification, byte-for-byte restore, and denial on relaunch after revocation.
- Sol High approved in round 3. Two rounds verified the five findings after the initial review.
- Windows runtime and real UGREEN NAS validation (Gate D) remain open.

## 2026-12-10 AND-2 Android Tauri shell (Sol)

The Android host uses private document imports, verified import cleanup, and verified single-file restore through the Android save picker. The two AND-1 credential and clipboard placeholders remain. Pairing sends `Android device` with the v1 `linux` platform value because the current companion contract has no Android value.

| Command | Result |
| --- | --- |
| `npm ci` and `npm run check` | 47 packages installed, 0 npm audit vulnerabilities, and 0 Svelte errors or warnings. |
| `npm run tauri android init -- --ci` | Android project generated successfully. |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| `cargo test --locked -p opennas-desktop` | 18 passed, 0 failed, 0 ignored, including filename sanitization and verified import cleanup. |
| `cargo test --locked` | 182 unit tests and 1 doctest passed, 0 failed, 0 ignored after moving `TMPDIR` to `target/android-tmp`. The first completed attempt hit `/tmp` quota errors and stopped in the backup crate with 2 passed and 59 failed. |
| `cargo clippy -p opennas-desktop --target x86_64-linux-android --locked -- -D warnings` | Passed with NDK 30's x86_64 API 24 clang and `llvm-ar`. |
| `cargo deny check` | Advisories, bans, licenses and sources all ok. Duplicate-version warnings remained. |
| `npm run tauri android build -- --debug --apk --target x86_64` | Built one APK after moving `TMPDIR` and Java temporary files out of `/tmp`. The original packaging attempt failed on the tmpfs quota. The first emulator launch exposed a 16-bit window icon incompatibility, fixed by using the generated 8-bit Android icon in Tauri's Android config. |
| `aapt2 dump permissions` and `aapt2 dump xmltree` on the APK | `org.opennas.client`, API 24 minimum, API 37 target and compile, and `INTERNET` only. Cleartext and Android backups disabled. Cloud backup and device transfer both exclude all nine domains. |
| `harness check` | Exit 0, `UNWIRED` since this repo has no `tools/playtest/`. |
| `adb install`, `adb shell am start -W`, UI Automator and `adb exec-out screencap -p` | API 35 x86_64 emulator installed and cold-launched the final APK. First run, Settings → Add NAS, and Paste link displayed the expected credential store and clipboard placeholder responses. The Paste link target measured 44 × 45 dp and the WebView fit between the system bars. Screenshots are in `target/android-smoke/first-run.png` and `target/android-smoke/add-nas.png`. |
| Android WebView DevTools via `adb forward` | The 360 × 800 screen had no horizontal overflow. The page origin was `https://tauri.localhost`. The channel request reached `https://ipc.localhost` and returned the expected `data not found` for an unused ID. The WebView was denied `fs.exists` and `dialog.message`. |

Pairing, document import, backup and restore export still need an end-to-end emulator check once the AND-1 plugin is connected.

Android 17 direct LAN access at target SDK 37 requires the local-network runtime permission. AND-2 specifies an INTERNET-only manifest, so the release integration needs a permission decision before Android 17 direct LAN pairing can work. [Android local network permissions](https://developer.android.com/privacy-and-security/local-network-permission)

## 2026-12-10 AND-3 Android review fixes (Sol)

The Rust-only Android bridge streams picked documents, handles a missing Keystore alias, and reads at most 8192 characters of plain clipboard text. Session startup reclaims unused private copies and checks references across NAS accounts before deleting imports. The Android host removed its direct filesystem plugin dependency and registration. The dialog crate still depends on it for its file path type.

Failed exports preserve the picker destination because Android returns the same URI result for a newly created document and a replacement. A failed export may leave an empty or partial document. [Android DocumentsUI save result](https://android.googlesource.com/platform/packages/apps/DocumentsUI/+/refs/heads/main/src/com/android/documentsui/picker/ActionHandler.java)

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed with 0 warnings. |
| `cargo test --locked -p opennas-desktop -p tauri-plugin-opennas-android` | Desktop 21 passed, Android plugin 2 passed, 0 failed, 0 ignored. Covers restore staging cleanup and import retention across accounts and states. The first run had 20 passed and 1 failed because the fixture lacked the failed record's required error message. A retry and Clippy caught an incorrect import for the message type. Both commands passed after fixing the import. |
| `cargo test --locked` | 183 unit tests and 1 compile-fail doctest passed, 0 failed, 0 ignored. |
| `cargo deny check` | Advisories, bans, licenses and sources all OK. 32 duplicate-version, 5 unused license allowance or exception, and 3 yanked-package warnings. |
| `npm run check` | 0 errors and 0 warnings. |
| `npm run tauri android build -- --debug --apk --target x86_64` | Exit 0. Built one `app-universal-debug.apk` in an isolated source copy using NDK 30, JDK 21, and a temporary directory under `~/.cache/tmp`. Gradle reported legacy DSL and Java 8 target warnings. |
| `apksigner verify --verbose`, `aapt2 dump badging`, `aapt2 dump xmltree`, and `unzip -Z1` | Verified one APK v2 signer, package `org.opennas.client`, x86_64 native library, and min/target/compile SDKs 30/36/37. Backup and cleartext traffic are disabled. The merged manifest requests `INTERNET` and declares an AndroidX-generated app-local signature permission. The first `apksigner` invocation hit the unset Java mise shim and passed after the JDK was added to `PATH`. |

The orchestrator owns the emulator smoke for picker transfers, Keystore recovery, and clipboard handling.

## 2026-12-10 Android end-to-end emulator runs (Opus)

Environment: API 35 x86_64 emulator, debug APK, the locally built companion (`scripts/companion-test-env.sh up`, 127.0.0.1:18443 via `adb reverse`), synthetic admin password. UI driven with `adb input` and WebView DevTools. Test files were random bytes.

**Run 1 (after AND-1 integration, 5f0af0f):** native clipboard read, pinned `/pair/v1/info`, native confirm dialog, claim, Keystore save, connect. Backup of a 300,000-byte file through the system picker reached Verified. The NAS copy and the original had the same SHA-256 (`29070a29…76eb`), and the import copy was removed. `opennas_secrets.xml` held only IV:ciphertext entries (no URL, username or `system` marker). The first restore failed with `Permanent`. Logcat showed an SELinux `link` denial, so a885e81 publishes with `RENAME_NOREPLACE` on Android. After that, a reinstall reconnected from the Keystore, and restore and export wrote a copy with the same SHA-256. `restored/` and `imports/` were empty afterwards.

**Run 2 (after AND-3, 0b4aedc, fresh data):** pairing with the text-only clipboard read worked once a stuck System UI ANR dialog (emulator) released window focus. A 200,000-byte file was imported through the native document stream, backed up and verified, with NAS SHA-256 `1452edb6…a0ce` equal to the original. Restore then save into Downloads, next to a longer 400,000-byte file of the same name: DocumentsUI created `smoke2.bin (1)` (200,000 bytes, same SHA-256), and the existing file was untouched. The replace-in-place path (`"wt"` truncation) wasn't reachable through this DocumentsUI flow, so it's covered by review only. `restored/` and `imports/` were empty.

Not verified: a physical Android device, a real NAS, Android 11–14, ARM builds at runtime.

## 2026-12-10 AND-4 Android release smoke (Sol)

Build environment: Rust 1.100.0 via mise, Temurin 21, NDK 30.0.16248370, and `CARGO_BUILD_JOBS=8`. The app and the local Android plugin target JVM 17. Tauri 2.13.0 exports consumer keep rules for annotated plugin classes, constructors, commands and invoke arguments. OpenNAS uses keyed JSON arguments in its Android bridge, so the plugin has no `@InvokeArg` types.

| Command | Result |
| --- | --- |
| `npm ci` and `npm run check` | Installed 47 packages. npm reported 0 vulnerabilities, and Svelte reported 0 errors and 0 warnings. |
| `cargo fmt --all --check` | Exit 0. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Exit 0. |
| `cargo test --locked` | 183 unit tests and 1 compile-fail doctest passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop -p tauri-plugin-opennas-android` | 21 desktop tests and 2 Android plugin tests passed, 0 failed, 0 ignored. |
| `cargo deny check` | Advisories, bans, licenses and sources all OK. 32 duplicate-version, 5 unused license allowance or exception, and 3 yanked-package warnings. |
| `npm run tauri android build -- --apk --target x86_64` | Exit 0. Produced `app-universal-release-unsigned.apk`. Gradle ran `minifyUniversalReleaseWithR8`. Its merged configuration, seeds and mapping preserved the Android bridge class, the activity constructor and all six command names. |
| `npm run tauri android build -- --debug --apk --target x86_64` | Exit 0. Produced `app-universal-debug.apk`. Both builds reported legacy Gradle DSL and upstream Java 8 deprecation warnings. |
| `javap -verbose` on the release `MainActivity.class` and `OpennasAndroidPlugin.class` | Both reported class-file major version 61 (Java 17). |
| `keytool`, `zipalign -f -P 16 4`, `apksigner sign`, `zipalign -c -P 16 4` and `apksigner verify --verbose` | The unsigned release failed signature verification as expected. A throwaway test key under ignored `target/android-release-smoke/` signed the aligned APK. Verification passed with one v3 signer for release and one v2 signer for debug. |
| `aapt2 dump badging` and `aapt2 dump xmltree` | The release APK is `org.opennas.client` 0.1.0, versionCode 1000, x86_64, with min/target/compile SDKs 30/36/37. |
| `harness check` | Exit 0, `UNWIRED`. The repository has no `tools/playtest/`. |
| `scripts/companion-test-env.sh up` and `adb reverse tcp:18443 tcp:18443` | The first start exited 125 because Docker was still removing the previous fixture container. The retry reached healthy on `127.0.0.1:18443`, and ADB installed the reverse mapping. |
| `adb install`, `adb shell am start -W`, and UI Automator | The signed release installed on the x86_64 API 35 emulator. Native Paste link fetched the pinned companion identity, the native confirmation approved the claim, and OpenNAS reconnected after `am force-stop` and a cold start using the saved Keystore-backed profile. |
| `adb push`, native open/save pickers, `docker exec … sha256sum`, `adb shell sha256sum`, `adb pull` and `cmp` | OpenNAS imported the 300,000-byte `release-smoke.bin`, then the queue reached `1 file verified`. Restore saved `release-smoke-restored.bin` to Downloads and displayed `Saved a verified copy.` All copies had the same digest, and `cmp` exited 0. |
| `adb logcat` | Across both OpenNAS process IDs, there were 0 reflection, missing-method, R8 or fatal matches. The emulator had a System UI ANR before app installation, and UI Automator hit a bad file descriptor during startup. Android denied one clipboard read during a focus change. The first temporary clipboard helper hit a `NoSuchMethodError` for `Files.readString` and succeeded after switching to `Files.readAllBytes`. |
| `adb exec-out screencap -p`, `magick` and `magick identify` | Captured four 1080×1920 release screenshots and rendered the 512×512 RGBA icon from the 432×432 adaptive foreground on its white launcher background. Each PNG is under 1 MB. |
| `adb shell wm size reset`, `adb emu kill`, `adb devices -l`, and `scripts/companion-test-env.sh down` | Reset the display to its native 1080×2400 size and stopped the emulator and companion. The final ADB and Docker checks showed neither fixture running. |
| `git diff --check` and Play asset link, format and size validation | Exit 0. All five document links target the expected PNGs. |

The host fixture, emulator original, NAS copy and exported Android file shared SHA-256 `2656cf4217d01f095d56792e29b3292b5aabbbb2cab885478421131829408910`. The export went to a new filename, and the original still matched its pre-backup digest after export. [Play assets](docs/release/google-play.md#store-listing)

## 2026-12-11 Release-build end-to-end with review round 2 fixes (Opus)

Round 2 (Sol High re-review of AND-3) found 3 High and 1 Medium. 1eb0a01 fixes them: Keystore entries record their alias and a missing alias never wipes secrets, imports read the descriptor directly with offset, length and pipe EOF checks, and exports are read back and compared byte for byte before reporting success. AND-4 (b1b4e84) and AND-5 (79529ba) merged after review.

Release APK (R8, signed with the Play upload key), x86_64 API 35 emulator, fresh install, companion at 127.0.0.1:18443 via `adb reverse`, UI driven by UI Automator with the AND-4 clipboard helper:

| Step | Result |
| --- | --- |
| Paste link, native confirm, claim, Keystore save | Paired. Footer showed the verified count. |
| Back up a 250,000-byte random file through the picker | Verified. NAS SHA-256 `d0ecce41…c8fe` equals the original. |
| Restore and export through the save picker | "Saved a verified copy". `rel-smoke.bin (1)` has the same SHA-256. |
| Force-stop and cold start | Reconnected from the Keystore (new alias-tagged entries). |
| `logcat` for `ClassNotFound`/`NoSuchMethod`/`FATAL` in opennas/tauri | None. |

Emulator system ANR dialogs appeared under host memory pressure and were dismissed with "Wait". Not verified: physical devices, ARM at runtime, Android 11–14, a real NAS.

## 2026-12-11 Android release preparation

- Updated Android launcher art and the workspace header with the owner's supplied shield. The Play feature graphic uses the same shield and wordmark. The icon is a 512×512 RGBA PNG and the feature graphic is a 1024×500 RGB PNG.
- Added the offline Android privacy policy to Settings. The app bundles the public policy from `PRIVACY.md`. Settings can open while the startup reconnection is pending and stays selected after a successful reconnect.
- The release review found that a bounded file descriptor could be read from its inherited cursor, a nonzero pipe offset could fail, and export readback could miss a late provider error. Import and verification now share a bounded reader that handles absolute offsets, stream prefixes and physical EOF for pipes. The privacy follow-up covers files retained for retry.

| Check | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | Passed. |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| `cargo test --locked` | 183 unit tests and one doctest passed, 0 failed, 0 ignored. |
| `cargo deny check` | Advisories, bans, licenses and sources passed. Existing warnings for duplicate and yanked dependencies remain. |
| `npm --prefix apps/desktop run check` and `npm --prefix apps/desktop run build` | Passed with 0 Svelte errors or warnings. |
| `harness check` | Exit 0, `UNWIRED`. |
| `./gradlew --max-workers=2 :tauri-plugin-opennas-android:connectedDebugAndroidTest` | 3 passed, 0 failures, 0 skipped on the API 37 x86_64 emulator with 16,384-byte pages. Initial attempts encountered emulator boot, a missing test runner, and an uncached runner dependency in offline mode. |
| Headless Chromium, Android user agent, controlled reconnect response | The built UI opened Settings and the offline policy while reconnect was pending. Add NAS remained disabled during reconnect. Settings and the expanded policy stayed visible after the connection succeeded. The supplied logo loaded in the Android header. |
| `npm run tauri android build -- --aab`, `bundletool validate`, `jarsigner -verify`, ELF header check and `zipalign -c -P 16 -v 4` | Signed bundle built and validated. Package `org.opennas.client` 0.1.0, versionCode 1000, min SDK 30, target SDK 36. Four ABIs are included. Both 64-bit libraries and the x86_64 split APK pass 16 KB alignment checks. Bundle SHA-256 `9675a61f3852b07b0da5be3ff655fd2a4c3a3661eff0bab34fb6ddf7c0d22396`. |
| `bundletool build-apks`, `adb install-multiple`, UI Automator and the local companion fixture | Release splits installed on the API 37 x86_64 emulator with 16,384-byte pages. The privacy text opened in airplane mode. Paste-link pairing, picker import, backup verification, and export to a fresh filename passed. The original, NAS copy and exported copy shared SHA-256 `d2c80aa254fa6d7936694ad885737f149c7a2f1cd500102930c2582c986c7836`. The app reconnected after force-stop, and a subsequent refresh returned `WebDAV authentication required` after revocation. |
| `adb exec-out screencap -p` and ImageMagick dimension/format validation | Refreshed four 1080×1920 Play screenshots from the final bundle and validated the icon and feature graphic. |

Sol High approved after three rounds. The Android descriptor tests cover all three transfer findings. The offline policy and its description of retained import copies were checked after the final frontend changes.

Play Console upload, physical ARM64 validation, and reusable app access for Google Play review remain pending.

## 2026-12-12 Play internal release checks (PR #9)

The PR job checks the policy source, URL and bundle validation logic without signing access. The release job checks the published policy before signing and validates the built AAB before distribution. No Play or signing credentials were used for these checks.

- `python3 -B scripts/test_play_verify.py` passed 6 tests. `actionlint` 1.7.12, `bash -n scripts/play-upload.sh` and the three PR policy checks passed. PR #8's public policy matched the checkout byte for byte. The file is still absent on main.
- `python3 scripts/play_verify.py` with bundletool 1.18.3 passed on the existing signed 0.1.0 AAB, versionCode 1000, four ABIs and 16 KB alignment. It rejected the same AAB when asked for 1001. `jarsigner -verify` reported `jar verified.` with self-signed certificate, timestamp and archive warnings. `sha256sum -c SHA256SUMS` matched the December 11 digest. The local handoff folder under ignored `target/play-internal-0.1.0-1000/` includes the AAB, six graphics and listing text.
- `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` and `cargo test --locked` passed (183 unit tests and 1 doctest, 0 failed or ignored). `npm ci`, `npm run check` and `npm run build` passed in apps/desktop. `harness check` exited 0, UNWIRED.
- No release workflow was run. Play upload and physical ARM64 testing remain pending.
- Opus 5.5 approved the first change. The follow-up documents policy caching and reports missing bundle packaging settings as a validation error. `python3 -B scripts/test_play_verify.py` passed 7 tests, `actionlint` passed, and `python3 -B scripts/play_verify.py` passed again on the 0.1.0 AAB.

## 2026-12-18 — Agent workflow documentation

Use the owner's current model policy and keep project architecture, review,
phase sign-off, push, merge and release permissions explicit. No runtime change.

- `cargo fmt --all --check` passed with Rust 1.100.0 through mise.
- The initial Clippy run needed the desktop bundle. In `apps/desktop`,
  `npm ci --no-audit --no-fund`, `npm run check` (zero errors or warnings)
  and `npm run build` passed. Then
  `cargo clippy --workspace --all-targets --locked -- -D warnings` passed.
- `cargo test --locked` passed 141 unit tests and one doctest.
  `cargo test --locked -p opennas-desktop` passed eight tests.
- `cargo deny check` passed advisories, bans, licenses and sources with
  cargo-deny 0.22.3. No protocol, backup or integration fixture changes.

## 2026-12-25 REL-1 phone access and signed test builds (PR #13, Opus)

Design: ADR-0013. The usual reviewer model was unavailable, so with the owner's OK a separate Claude Opus 5.6 thread reviewed the design and the code. The design was approved after six changes. The first code review took two rounds. A separate read-only bug hunt then found three release blockers in the backup engine, and their fixes were approved after three more rounds.

**Bugs reproduced with failing tests before the fix**
- An upload over 60 seconds always failed. reqwest's read timeout covers the whole PUT.
- A `Failed` file could never be retried, and adding it again claimed it was queued.
- The 102nd resource with one filename in a month stopped the iOS library scan ("all 100 conflict suffixes are occupied" at asset 101).
- From review: a failed item whose names were all taken stayed stuck, and a retry uploaded every private Android copy of one file.
- From review round 2: a backup from before a repeated Android pick could remove that pick's only private copy, and two more ways to run out of names (a conflict below the last suffix, and a rescan).

| Check (at ffbb699 unless noted) | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --workspace --exclude opennas-integration-tests` | 233 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 47 passed. |
| `scripts/companion-test-env.sh test` | 15 passed. Includes `gate_p_phone`: link through the iOS bindings, browse a folder mounted read-only, save a copy, refuse PUT and DELETE there, and lose access after a revoke. |
| `npm run check`, `npm run build` | 0 errors, 0 warnings. |
| Hosted CI | 11 of 11 passed, including the Swift tests and the unsigned Release archive. |
| Emulator, API 35 x86_64, debug build of 2b79266, local companion | Linked, browsed an existing folder, opened a PNG in Google Photos, saved a 6,000,000-byte file with the same SHA-256 (`cb5a478c…f1e2`), and left no staged copy behind. Opening an unknown file type did nothing, because Google Play services claims it. Fixed in 18a7018. |
| Emulator again, debug build of ffbb699 installed over the earlier one | The app kept its data, reported the changed test certificate, and linked again. An unknown file type shows a message, and the file actions sit above the preview. A 6,000,000-byte backup through the picker was verified, matched by SHA-256 on the companion (`cb5a478c…f1e2`), and left no private copy. No crashes in the log. |
| Signed Play bundle built from e9d8c34 | `scripts/play_verify.py`: `org.opennas.client` 0.2.0 (2000), four ABIs, 16 KB alignment. `jarsigner`: verified, signer matches the upload key. SHA-256 `acb69f02265281c112f4cfe3b8ce23a0ce0a70da0163a8bfa0a59b69a89d42d7`. Kept outside the repo in `~/.local/share/opennas/android/releases/opennas-0.2.0.aab`. |

Not verified: a physical phone, a real NAS, a VPN, a signed iOS build, and how iOS names the extra files of edited photos.

## 2026-12-25 Bug hunt findings 4 to 8, and backing up deleted files again (Opus)

Follow-up on `release/mobile-ready` (5286c14), on `fix/bug-hunt-4-8`. Three reviews followed, recorded below. ADR-0014 is accepted.

**Reproduced with a failing test before the fix**
- A run that couldn't reach the NAS reported nothing. The count was written against a stub that returned zero, like the app did. The same tests showed that an old version of an edited file was retried on every run.
- A folder of 12,001 entries came back empty, and a caller's limit dropped the subfolder.
- Files waiting under a revoked link stayed behind (0 of 4 moved, against a stub).
- 30 wrong passwords from one address locked out the owner's browser (429), and so did a restart in the middle. 30 bad claims blocked a valid link (429).
- A new certificate wasn't valid a day earlier, and a certificate from the future was reported as an invalid pairing response.
- Adding a file that was deleted from the NAS queued nothing.

| Check | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --locked` | 241 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop` | 25 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 49 passed, 0 failed, 0 ignored. Includes folders of 12,001 and 50,001 entries on Apache. |
| `scripts/companion-test-env.sh test` | 16 passed, 0 failed, 0 ignored. A first run failed one test, because the new relink test pushed parallel tests over the companion's limit of five unclaimed links. It now runs in the separate `gate_p_phone` binary. |
| `npm run check`, `npm run build` | 0 errors, 0 warnings. |
| `cargo clippy --target aarch64-linux-android -p opennas-desktop --lib -- -D warnings` | Passed. |
| Sign-in through Apache in the companion container, one source address | Strangers got five 401s, then 429, also with the right password. The owner's browser still signed in. The certificate started one day before the container. |
| Desktop and Android screens in headless Chromium with a mocked host, 1100x760 and 390x844 | Failed-run message, alert count, big folder with Show more, search and the relink notice worked. No exceptions, no sideways scrolling. |

Not verified: the Swift changes (never compiled, only compared with the generated UniFFI interface), any phone or emulator, the native question about a changed certificate, and a real NAS.

### Review round 1 fixes (Opus)

The first review of fc38de5 asked for changes.

**Reproduced with a failing test before the fix**
- Two failed private copies of one file, plus another file with that name, moved as three items instead of two. A failed copy also stayed behind when its waiting twin had lost its private file.
- After a certificate replacement, a file that a later link had verified or cancelled was asked about and moved again. All four variants failed: verified and cancelled, each with that later account unconfirmed and declined.
- A dismissed question was followed by a second one.

The new test for an oversized answer to a single-object lookup fails when the check is switched off.

| Check | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --locked` | 247 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop` | 33 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 49 passed, 0 failed, 0 ignored, after fixing a test. The first run stopped at the big-folder test, which reused a connection just as Apache closed it after 5 idle seconds. The test now opens a new connection for each folder. The `gate_b_faults` binary then passed 14 of 14 runs from fresh containers under the same load. |
| `scripts/companion-test-env.sh test` | 16 passed, 0 failed, 0 ignored. |
| `npm run check`, `npm run build` | 0 errors, 0 warnings. |
| `cargo clippy --target aarch64-linux-android -p opennas-desktop --lib -- -D warnings` | Passed. |

Not verified: the three-button question on a phone, on Linux or on Windows, and the Swift wording change (not compiled).

### Review round 2 fixes (Opus)

The second review of 6d08557 confirmed the round 1 fixes and found two more problems in the relinking.

**Reproduced with a failing test before the fix**
- A file whose backup was deleted from the NAS, or that was cancelled, and that the user added again under the next link didn't move to the link after that (0 of 1 moved, both variants).
- An earlier database that another process kept locked was left out without an error, so the files it had settled no longer counted.

| Check (at 95b050c) | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --locked` | 247 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop` | 36 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 49 passed, 0 failed, 0 ignored. |
| `scripts/companion-test-env.sh test` | 16 passed, 0 failed, 0 ignored. |
| `cargo clippy --locked --target aarch64-linux-android -p opennas-desktop --lib -- -D warnings` | Passed. |

### Review round 3 fix (Opus)

The third review of 3bad075 confirmed the round 2 fixes and found one more problem. The extra round below reviewed the fix.

**Reproduced with failing tests before the fix:** a file that was backed up, deleted from the NAS, added again and still waiting was not recognised when the same file was also added under a later link. It moved as a second file (2 instead of 1), or came back after the later backup was deleted on purpose (1 instead of 0). Three tests cover the reviewer's five cases.

| Check (at 3478e82) | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --locked` | 247 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop` | 40 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 49 passed, 0 failed, 0 ignored. |
| `scripts/companion-test-env.sh test` | 16 passed, 0 failed, 0 ignored. |
| `cargo clippy --locked --target aarch64-linux-android -p opennas-desktop --lib -- -D warnings` | Passed. |
| `npm run check`, `npm run build` | Passed. |

### Extra review of the relink fix (Opus)

Rain approved one extra round for 3478e82. It approved the fix and listed four minor gaps. The changes below were made after it and had no separate review.

**Reproduced with a failing test before the fix**
- A file that was added again didn't move if the clock was ahead when its first backup was verified (0 instead of 1).
- A waiting version didn't move if the new link had only a replaced record of it (0 instead of 1).
- Found while testing: an edited file was uploaded again when its old version still waited under an earlier link (2 copies instead of 1).

The grouping by file had no test, and copies of one request were looked up once per account and copy. Both have a test now. Undoing each part of the change made at least one test fail (5 of 5).

| Check (at 92e0b06) | Result |
| --- | --- |
| `cargo fmt --all --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings`, `cargo deny check` | Passed. |
| `cargo test --locked` | 248 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p opennas-desktop` | 45 passed, 0 failed, 0 ignored. |
| `scripts/webdav-test-env.sh test` | 49 passed, 0 failed, 0 ignored. |
| `scripts/companion-test-env.sh test` | 16 passed, 0 failed, 0 ignored. |
| `cargo clippy --locked --target aarch64-linux-android -p opennas-desktop --lib -- -D warnings` | Passed. |
| `npm run check`, `npm run build` | Passed. |
