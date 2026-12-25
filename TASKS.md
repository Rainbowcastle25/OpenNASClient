# TASKS

Actionable, self-contained tasks. The coder writes and implements them, and the reviewer reviews them; the owner's global policy names the models. Status values: `todo`, `in-progress (<agent>)`, `review`, `done`, `blocked (<reason>)`.

Before starting any task, read `AGENTS.md`.

---

## GA-1: Gate A Rust infrastructure (status: done, reviewed by Opus 2026-12-06)

**Goal:** a clean, compiling Cargo workspace with lint, test and dependency-scan tooling, an isolated HTTPS WebDAV test server, a smoke integration test, and CI. This is infrastructure only. The one piece of domain logic is the `BackupState` transition table, which is fully specified below so the unit-test harness has real tests.

**Branch:** work on the current branch (`phase0-foundation`). Commit in small steps.

### 1. Workspace
- Root `Cargo.toml`: `[workspace]`, `resolver = "3"`, members `crates/core`, `crates/protocol`, `crates/storage`, `crates/backup`, `tests/integration`. Set `default-members` to the four crates only, so the integration crate is excluded from a bare `cargo test`.
- `[workspace.package]`: `edition = "2024"`, `rust-version = "1.100"`, `license = "Apache-2.0"`, `publish = false`, and a repository URL.
- `[workspace.lints.rust]`: `unsafe_code = "forbid"`, `missing_debug_implementations = "warn"`. `[workspace.lints.clippy]`: `all = { level = "deny", priority = -1 }`, `unwrap_used = "deny"`, `expect_used = "warn"`, `dbg_macro = "deny"`, `print_stdout = "deny"`. Each crate sets `[lints] workspace = true`. Tests may `#[allow(clippy::unwrap_used)]` at module level.
- `[workspace.dependencies]`: declare only what Gate A uses (`thiserror`, `serde` with derive, `tokio` with minimal features for the integration crate, `reqwest` with `default-features = false` and features `rustls-tls`, `stream` for the integration crate). Don't add Phase 1 deps yet.
- `rust-toolchain.toml`: `channel = "1.100.0"`, `components = ["rustfmt", "clippy"]`, `profile = "minimal"`.
- `rustfmt.toml`: `edition = "2024"` and nothing exotic.
- `.gitignore`: `target/`, `node_modules/`, `.DS_Store`, `*.swp`, `/.env*`.
- Commit `Cargo.lock`.

### 2. Crates (names `opennas-core`, `opennas-protocol`, `opennas-storage`, `opennas-backup`)
- Each `lib.rs` has a crate-level `//!` doc that states the crate's responsibility and its forbidden responsibilities (copy them from `docs/architecture/overview.md`), plus `#![forbid(unsafe_code)]`.
- `protocol`, `storage` and `backup` depend on `opennas-core` (path dep) to wire up the dependency graph, but contain **no placeholder logic or fake functions**. A doc comment only is fine.
- `opennas-core` contains `pub mod state` implementing **exactly** the state machine in `docs/architecture/backup-state-machine.md`:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
  #[serde(rename_all = "snake_case")]
  pub enum BackupState { Discovered, Queued, Transferring, Interrupted, Uploaded, Verifying, Verified, Failed, Cancelled }

  impl BackupState {
      pub const ALL: [BackupState; 9];
      pub fn can_transition_to(self, to: BackupState) -> bool;          // table lookup via exhaustive match
      pub fn transition(self, to: BackupState) -> Result<BackupState, StateError>;
      pub fn is_backed_up(self) -> bool;                                 // true ONLY for Verified
      pub fn as_str(self) -> &'static str;                               // stable snake_case DB representation
      pub fn from_db_str(s: &str) -> Result<BackupState, StateError>;    // inverse; unknown -> error
  }

  #[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
  pub enum StateError {
      #[error("invalid backup state transition from {from:?} to {to:?}")]
      InvalidTransition { from: BackupState, to: BackupState },
      #[error("unknown backup state {0:?}")]
      Unknown(String),
  }
  ```
  - `can_transition_to` must be an exhaustive `match (self, to)` listing the valid pairs explicitly, with a final `_ => false`. Self-transitions are invalid.
  - Tests: (a) an explicit expected-valid set of exactly the 20 edges in the doc, asserted against all 81 pairs; (b) `as_str` and `from_db_str` round-trip for all states, and an unknown string errors; (c) `is_backed_up` is true only for `Verified`; (d) `Verified` has no outgoing transitions; (e) serde JSON uses the same strings as `as_str`.
  - Recovery logic is **not** in this task.

### 3. Dependency scanning
- `deny.toml` for cargo-deny: advisories `version = 2` (deny vulnerabilities, unmaintained = "workspace"), licenses allowlist (`Apache-2.0`, `MIT`, `BSD-2-Clause`, `BSD-3-Clause`, `ISC`, `Unicode-3.0`, `Zlib`, `CDLA-Permissive-2.0`, `MPL-2.0` only if actually needed, plus any others actually required, each justified in a comment), `confidence-threshold = 0.9`, bans `multiple-versions = "warn"`, `wildcards = "deny"` (allow path deps), sources `unknown-registry = "deny"`, `unknown-git = "deny"`.
- Install cargo-deny locally if missing (`cargo install --locked cargo-deny`) and run `cargo deny check`.

### 4. Isolated WebDAV test server (ADR-0007)
- `compose.yaml` at the repo root. Service `webdav`: image `httpd:2.4` **pinned by digest** (resolve with `docker buildx imagetools inspect httpd:2.4` or `docker pull` + `docker inspect`, and record the tag in a comment). Ports `127.0.0.1:8443:443` only. Volumes: read-only config from `tests/fixtures/webdav/`, read-only TLS material from `target/webdav-test/tls/`, generated htpasswd from `target/webdav-test/htpasswd`, and a `tmpfs` mounted at `/srv/dav` with `size=64m`, owned by the httpd user (uid/gid `www-data`/`daemon`; check which user `httpd:2.4` runs as and make the DAV dirs writable by it, for example with a command wrapper or tmpfs `uid`/`mode` options). A healthcheck that the server answers on 443.
- `tests/fixtures/webdav/httpd.conf` (minimal, explicit modules): `mod_ssl`, `mod_dav`, `mod_dav_fs`, `mod_dav_lock`, `mod_auth_basic`, `mod_authn_file`, `mod_authz_user`, `mod_authz_core`, `mod_setenvif`, `mod_headers`, `mod_mime`, `mod_log_config`, `mod_unixd`, `mod_mpm_event`. TLS 1.2+ only. `DAVLockDB` under `/srv/dav/.locks` or another writable place. Locations:
  - `/dav/test/` → `/srv/dav/test`, `Require user opennas-test`
  - `/dav/other/` → `/srv/dav/other`, `Require user opennas-other`
  - `AuthType Basic`. No listing outside these locations. `LimitRequestBody 0` is not required. Leave the default unless a test needs otherwise, and document it.
  - Make sure the per-user directories are created at container start. A small entrypoint script in `tests/fixtures/webdav/` is fine.
- `scripts/webdav-test-env.sh` (bash, `set -euo pipefail`, no `rm -rf` of anything outside `target/webdav-test`) with subcommands:
  - `certs`: generate into `target/webdav-test/tls/` a throwaway CA (EC P-256, 1-day validity is fine) and a server cert for `localhost` and `127.0.0.1` SANs signed by it, using `openssl`. Regenerate if missing or expired.
  - `htpasswd`: generate `target/webdav-test/htpasswd` for users `opennas-test` / `opennas-test-password` and `opennas-other` / `opennas-other-password` (bcrypt, via `docker run --rm httpd:2.4@<digest> htpasswd -nbB ...` or `openssl passwd -apr1`). Add a comment that these are synthetic, non-secret test credentials.
  - `up`: certs + htpasswd + `docker compose up -d --wait`.
  - `down`: `docker compose down -v`.
  - `env`: print `export` lines for `OPENNAS_TEST_WEBDAV_URL=https://127.0.0.1:8443/dav/test/`, `OPENNAS_TEST_WEBDAV_OTHER_URL=...`, `OPENNAS_TEST_CA=<abs path to ca.pem>`, and the user and password vars.
  - `test`: `up`, then `eval` env, then `cargo test -p opennas-integration-tests --locked`.
- Works with Docker Compose v2 (local is 5.x). Don't require podman.

### 5. Smoke integration test (`tests/integration`, crate `opennas-integration-tests`, `publish = false`)
- `tests/integration/tests/webdav_smoke.rs` (async, tokio). Read the env vars above. If they are **missing, panic** with a message pointing to `scripts/webdav-test-env.sh test`. Never skip silently.
- The reqwest client trusts **only** the generated CA (`add_root_certificate` + `tls_built_in_root_certs(false)`). Never disable validation.
- Tests:
  1. PROPFIND Depth 0 on `/dav/test/` with correct creds returns 207, and the body contains `multistatus` (a string check is fine for the smoke test).
  2. No credentials returns 401. A wrong password returns 401.
  3. `opennas-test` accessing `/dav/other/` returns 401 or 403.
  4. A client that does **not** trust the test CA fails the TLS handshake. Assert it's a connect/TLS error, not an HTTP status.
  5. PUT a small synthetic file to `/dav/test/smoke-<uuid or fixed name>.txt`, GET it back, compare bytes, then DELETE it (this is test cleanup on the isolated server only).
  6. `MOVE` with `Overwrite: F` onto an existing destination returns 412. `PUT` with `If-None-Match: *` onto an existing file returns 412. These verify the server properties ADR-0002 relies on, so record the results in PROGRESS.md.
- Tests must be independent and safe to run concurrently (unique names per test).

### 6. CI (`.github/workflows/rust.yml`)
- Triggers: `push` to `main`, and `pull_request`, with `paths` filters (`crates/**`, `tests/**`, `Cargo.*`, `deny.toml`, `rust-toolchain.toml`, `compose.yaml`, `scripts/webdav-test-env.sh`, `.github/workflows/rust.yml`), plus `workflow_dispatch`.
- `permissions: contents: read`. `concurrency: { group: ${{ github.workflow }}-${{ github.ref }}, cancel-in-progress: true }`. `env: CARGO_TERM_COLOR: always`.
- Jobs (all `ubuntu-24.04` unless stated, each with `timeout-minutes`):
  - `fmt-clippy`: fmt check, clippy `-D warnings`.
  - `test`: `cargo test --locked`.
  - `deny`: `EmbarkStudios/cargo-deny-action` pinned to a commit SHA.
  - `integration`: `scripts/webdav-test-env.sh test`, then always `down`. On failure, upload `docker compose logs` as an artifact with `retention-days: 3`.
  - `test-windows` (`windows-2025`): `cargo test --locked` for the default members. Not required. It only checks that the core crates compile and pass on Windows.
- Use `actions/checkout` and `Swatinem/rust-cache`, **pinned to full commit SHAs** with a `# vX.Y.Z` comment. Resolve real SHAs with `gh api repos/<owner>/<repo>/git/ref/tags/<tag>` (dereference annotated tags). Install the toolchain via `rust-toolchain.toml` (`rustup show` or `dtolnay/rust-toolchain` pinned by SHA).
- `.github/dependabot.yml`: `cargo` and `github-actions`, monthly, grouped.
- Validate workflow syntax locally with `actionlint` if it's available, otherwise note that it wasn't run. Don't push.

### 7. Docs
- `docs/development/getting-started.md`: prerequisites (Rust via rustup or mise, Docker + Compose v2, openssl), the commands, and how the test env works.
- Update `PROGRESS.md` with the actual results of every verification command below.

### Verification (paste real output summaries into the final report)
```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked
cargo deny check
scripts/webdav-test-env.sh test
scripts/webdav-test-env.sh down
git status --short   # clean after commits
```

### Out of scope
WebDAV client implementation, SQLite, hashing, and any app or UI code. Don't create `crates/mobile-bindings`, `apps/`, Android or macOS folders.

---

## P1-1: opennas-core domain types (status: done, reviewed by Opus 2026-12-06)

**Spec:** `docs/architecture/engine-contracts.md`, section "P1-1 `opennas-core`". It's binding: implement every item and every invariant listed there.

**Files:** `crates/core/src/{path.rs,hash.rs,secret.rs,error.rs,time.rs,retry.rs,config.rs}`, plus re-exports in `lib.rs`. Add workspace deps only as needed (`sha2`, `hex` or hand-rolled hex, `zeroize`, `url`, `percent-encoding`, `unicode-normalization`, `time`, `rand`, `tokio` (optional, `io-util` only, behind the `tokio` feature), and `proptest` as a dev-dep). Justify each one in the commit message.

**Invariants to test explicitly:**
- No `RemotePath` can be constructed, by any constructor, that contains `..`, `.`, an empty segment, `\`, NUL or control characters.
- `from_href` rejects hrefs outside the base, including `%2e%2e`, `%2F` inside segments, `//` (double slashes), a different host or scheme, and a prefix-sibling base (base `/dav/test`, href `/dav/test2/x`).
- `Secret` never appears in `Debug` or `Display` output (a test formats `Credentials`).
- `ServerConfig::validate` rejects `http://`, userinfo, query and fragment.
- `RetryPolicy` is deterministic with `ZeroJitter`: delays are 2, 4, 8, ... seconds, capped at 15 min, and it returns `None` after 8 attempts.
- `ErrorKind::from_http_status` follows the table in `backup-state-machine.md`. 507 maps to StorageFull, 401 to AuthRequired, and 412 and 409 to Conflict.

**Verification:** fmt, clippy `-D warnings`, `cargo test --locked`, `cargo deny check`. Report the test counts.
**Out of scope:** storage, protocol and backup crates.

---

## P1-2: opennas-storage (status: done, reviewed by Opus 2026-12-06; merged 5618f29)

**Spec:** `docs/architecture/engine-contracts.md`, section "P1-2 `opennas-storage`", plus ADR-0004 and `backup-state-machine.md` (required facts table, crash recovery).
**Files:** `crates/storage/src/**`. Deps: `rusqlite` (`bundled`), `uuid` (v4 + serde), `time`, `thiserror`, `tracing`. Use only types from `opennas-core`. Don't touch other crates. If core truly needs a change, flag it in the report rather than editing core.
**Invariants to test explicitly:**
- Every one of the 20 valid transitions succeeds through `Store::transition` when the required facts are present. Every invalid pair is rejected before SQL runs.
- CAS: two `Store` handles on the same file DB race `claim_next` from separate threads. Each item is claimed exactly once, synchronized with a `Barrier` and not sleeps.
- `Verified` is rejected when `verified_sha256 != local_sha256` (checked in SQL).
- Recovery: an engine `Transferring` item becomes `Interrupted` with its temp path returned. An external `Transferring` item is untouched unless older than the timeout. `Verifying` becomes `Uploaded`. Every other state is untouched.
- The partial unique index on `remote_path` blocks two live items targeting the same path, but allows one if the other is failed or cancelled.
- Migrations are idempotent (opening twice is fine). A DB with a newer `schema_version` than the code fails closed.
- `last_error_message` is length-capped (512 chars) when stored.
**Verification:** fmt, clippy, `cargo test --locked`, `cargo deny check`.

---

## P1-3: opennas-protocol WebDAV transport (status: done, reviewed by Opus 2026-12-06; merged c471450)

**Spec:** `docs/architecture/engine-contracts.md`, section "P1-3", plus ADR-0002 and ADR-0003. Security-sensitive: TLS verifier, XML parsing, href validation.
**Files:** `crates/protocol/src/**`, and `tests/integration/tests/webdav_transport.rs`. Deps: `reqwest` (rustls, stream; no default features), `rustls`, `rustls-platform-verifier`, `quick-xml`, `bytes`, `futures-util`, `tokio`, `subtle` (or ring constant-time compare), `tracing`. Don't touch storage or backup.
**Opus review notes (must handle):**
- `RemotePath` NFC-normalizes names, but foreign files on the NAS may be NFD or otherwise unnormalized. `RemoteEntry` must therefore keep the **exact server href** (`raw_href: String`, validated to be under the base) and use it for GET and stat of listed entries. Otherwise restoring foreign files fails with 404. Our own uploads always use NFC.
- In `list`, an entry whose name fails `RemotePath` validation (e.g. trailing dot) is **skipped and counted** (`ListOutcome { entries, skipped_invalid: usize }`). It must not fail the whole listing.
- Pinned-leaf mode must still verify the TLS handshake signature with the default provider's algorithms. Test it with the Docker server: the right pin succeeds, a wrong pin fails, and system roots alone fail (the test CA isn't trusted). Use the leaf from `target/webdav-test/tls/server.pem`.
- No auth header goes over a redirect. Redirects are disabled.
- A 401 maps to `AuthRequired`, and a 507 (exhaust the 64 MiB tmpfs with a streamed body) maps to `StorageFull`.
**Integration tests** (Docker): stat, list, ensure_dir_all (nested, idempotent), streaming put/get of a 20 MiB deterministic body without buffering it whole, `move_no_overwrite` → `DestinationExists`, PUT `IfNoneMatch` → conflict, `delete_owned` limited to temp paths, auth failure, the TLS pin cases, and storage full. Clean up after each test, and make sure tests that fill the disk can't break others: run them serially in one test, or use the `opennas-other` root.
**Verification:** fmt, clippy, unit tests, deny, `scripts/webdav-test-env.sh test`.

---

## P1-4: opennas-backup engine (status: review: fixes required, see P1-5)

**Spec:** `docs/architecture/engine-contracts.md` (section "P1-4 / P2"), `backup-state-machine.md` (transitions, recovery, ownership rule, retry policy), and ADR-0002 (write protocol, verification). This is the data-integrity core, so correctness beats features.

**Files:** `crates/backup/src/**`, `tests/integration/tests/backup_*.rs`. Deps: `tokio` (rt, sync, fs, io-util, macros), `tokio-util` (CancellationToken), `tempfile` (restore, `persist_noclobber`), `futures-util`, `tracing`, `uuid`, `time`. The engine uses `Store` through `tokio::task::spawn_blocking` or a dedicated actor thread. Never hold a SQLite borrow across an `.await`.

**API (indicative):**
```rust
pub struct Engine<T: Transport, C: Clock, J: JitterRng> { .. }
impl Engine {
  pub fn new(store: Store, transport: T, clock: C, jitter: J, cfg: EngineConfig) -> Self; // cfg: device_id, device_label, concurrency (1..=8, default 2)
  pub async fn recover(&self) -> Result<RecoveryReport, BackupError>;          // MUST run before any worker; deletes reported temp objects (best effort, logged)
  pub async fn enqueue_file(&self, source_root: &Path, rel: &Path) -> Result<ItemId, BackupError>;
  pub async fn run_until_idle(&self, cancel: CancellationToken) -> Result<RunSummary, BackupError>;
  pub async fn verify_pending(&self, cancel: CancellationToken) -> Result<RunSummary, BackupError>;
  pub async fn restore(&self, req: RestoreRequest, cancel: CancellationToken) -> Result<RestoreSummary, BackupError>;
  pub async fn sweep_temp(&self) -> Result<usize, BackupError>;                // delete .opennas/tmp/*.part not referenced by a live item
  pub async fn status(&self) -> Result<StatusSnapshot, BackupError>;           // counts_by_state, paused_reason
  // external executor (iOS), see engine-contracts.md
  pub async fn plan_external(&self, item: ItemId, job_id: &str) -> Result<TransferPlan, BackupError>;
  pub async fn report_external_outcome(&self, job_id: &str, status: u16, etag: Option<String>) -> Result<(), BackupError>;
}
```
`Engine` must be `Send + Sync`, usable behind `Arc`, so Tauri and UniFFI can wrap it later.

**Invariants (each needs a unit test using an in-memory fake `Transport` in `crates/backup/src/testing.rs`, `#[cfg(any(test, feature = "test-util"))]`, which can inject failures per operation and per call count):**
1. Only `Verified` counts as backed up. A 2xx from MOVE gives `Uploaded`, and nothing more.
2. Never overwrite. Final placement uses only `move_no_overwrite`. On `DestinationExists`, stat the destination and stream-hash it. An equal hash means the item takes the identical-file route: `owned_remote` stays false, the item is `Verifying`, then `Verified`, and the temp object is deleted. A different hash means pick the next conflict suffix via `RemotePath::with_conflict_suffix`, persist the re-plan **before** retrying, and don't increment the attempt count. Stop at 100 suffixes and fail.
3. Before re-queueing out of `Interrupted` (and after crash recovery), delete the old temp object if one is known. The planner first stats the final path: if a matching hash is found, go to `Verifying`; if a different one is found, re-plan the suffix.
4. Source safety: re-stat before upload, hash on the fly during PUT, and compare with `local_sha256` after PUT and before MOVE. On mismatch, delete the temp object and mark the item `Failed(SourceChanged)`, then enqueue a new item for the new content. Never MOVE bytes that weren't verified locally. Desktop sources don't follow symlinks (`symlink_metadata`), and the canonical path must stay under `source_root`.
5. Verification streams a GET of the final path (the exact href) and hashes it. Mismatch on an owned object: `move_no_overwrite` it into `.opennas/quarantine/<transfer-uuid>-<name>`, then `Verifying → Queued` with attempt + 1. Mismatch on a non-owned object (the identical-candidate route) must **never** move or delete it: re-plan with a suffix instead.
6. Retry follows `backup-state-machine.md`. `AuthRequired` and `StorageFull` set the queue's paused reason and stop claiming (resuming needs an explicit `resume()` API call). Backoff uses the injected clock and jitter. Tests are deterministic, and nothing sleeps for synchronization (use a `ManualClock` plus an explicit "advance and run" loop).
7. Cancellation: after `cancel.cancel()`, every in-flight item ends up `Interrupted` (or `Cancelled` through the explicit `cancel_item` API). None is left in `Transferring` once `run_until_idle` returns.
8. Concurrency: N workers never process the same item (storage CAS), and two items targeting the same final name both end up `Verified` under distinct names.
9. Restore: write into `dest_root` through a temp file in the same directory, hash it, and compare with `verified_sha256`. On a match, `persist_noclobber`. If the target exists, skip it when the hash is equal, otherwise write `name (n).ext`. Refuse to traverse through symlinks in `dest_root` (`symlink_metadata` on each component). Only `Verified` items are restorable by item id. Remote directory restore uses `list` with exact hrefs and `to_local_relative()`.
10. External executor: `plan_external` claims the item with `ClaimExecutor::External` and returns `PUT` to the final URL with headers `If-None-Match: *` and `X-OpenNAS-Transfer-Id`. The plan never contains credentials (the Swift side adds auth). `report_external_outcome` matches by **job id**, and an unknown or stale job id is a no-op (logged). A 2xx gives `Uploaded` with `owned_remote = true`. A 412 means stat and hash: equal goes to `Verifying` (not owned), different re-plans. Other statuses map through `ErrorKind::from_http_status`.
11. Error messages persisted to the DB are sanitized: no URLs with credentials, no auth headers.

**Integration tests (Docker; one happy path per area, the full Gate B matrix is P2-1):** upload, verify and restore a 5 MiB deterministic file with byte equality. Two files with the same name and different content get distinct names. The identical file is deduplicated. Bad credentials pause the queue.

**Verification:** fmt, clippy, `cargo test --locked`, deny, `scripts/webdav-test-env.sh test`. Report the counts.
**Out of scope:** FFI and UI. Photo-library specifics (Live Photo pairing) come later, but don't preclude them: the source is identified by `(source_kind, source_id)`.

---

## P1-5: P1-4 review fixes (status: done; round-2 findings in P1-6)

These come from Opus plus the independent Sol High review of `a4f9c3e..7b0c1af`. Every item needs a regression test that fails on the current code and passes after the fix. Name each test after its finding (`f1_...` through `f10_...`). Read **ADR-0009** first, because it decides findings 1–3.

1. **Quarantine ownership (ADR-0009 §1).** Persist a strong `final_etag` from a PROPFIND right after the successful MOVE or external 2xx. Quarantine only via `MOVE` + `If-Match: final_etag`. With no validator, or on a 412, leave the object in place, set `orphaned_corrupt_path`, and re-plan with a suffix. Tests: a foreign replacement before verification (with and without ETags) is never moved, using both the fake transport and Docker.
2. **Device-scoped temp sweep (ADR-0009 §2).** Use `.opennas/tmp/<device-id>/`, sweep only your own directory, and keep `device_id` in a `store_identity` table. Test: two stores share one fake remote, and B's sweep never touches A's in-flight temp object, even when A's object has a UUID name.
3. **Engine lease and claim generation (ADR-0009 §3–4).** Add the lease (take on start, heartbeat via the injected clock, recover only while holding it) and add `claim_generation` to every worker CAS. Test: worker A's late `Uploaded` commit after B has recovered and reclaimed the item is rejected, and the item ends up in a correct state.
4. **Restore staging.** Stage inside a private directory `dest_root/.opennas-restore-<uuid>/`, created with mode 0700 on Unix and with no-follow, then publish from there. `Drop` cleanup removes only the private dir it created, by handle. Test: replacing the staging entry between verify and publish makes the restore fail, not publish. Same-user attackers are out of scope (threat model T3/T10), so document the residual risk.
5. **Unknown final-write outcome before the retry limit.** Before applying `MAX_ATTEMPTS` → `Failed` after an attempt whose MOVE outcome is unknown (transport error after sending, cancellation, or crash), stat and hash the final path. If it matches, take the unowned verify route.
6. **Runtime external expiry.** Add `expire_external(now)`, called on every scheduler pass, and `reconcile_external(active_job_ids: &[String])` for the Swift side, which expires claims whose job isn't in the OS list. Both CAS on job id and generation. Remove the test's private-flag reset.
7. **Source-change re-plan obligation.** Persist the obligation durably with the `Failed(SourceChanged)` transition: set `needs_rescan = 1` in the same transaction. Startup and each scheduler pass re-enqueue any rows flagged for rescan. If the content hash is unchanged (mtime-only change), re-queue the same row with refreshed source facts instead of failing it permanently. Allow `Failed → Queued` for this system path (the state machine already permits `Failed → Queued`; document it as "explicit user retry **or** rescan obligation").
8. **Listing truncation.** `ListOutcome` gets a `truncated: bool`. Directory restore returns an explicit `BackupError::ListingTruncated` (no silent partial success).
9. **Cleanup failure isolation.** A failed temp DELETE keeps the temp reference on that item, schedules that item's retry with backoff, and the scheduler carries on claiming other items.
10. **Quarantine attempt accounting.** Persist the integrity attempt increment and quarantine intent **before** the quarantine MOVE, so a lost response doesn't charge a second attempt.

**Accepted residual risks (document them in `docs/security/threat-model.md` under T3/T4 and in tech-debt, not as code):** concurrent directory relocation by a same-user process during source reads or restore, and pre-v2 external job id reuse (no released v1 databases exist).

Update `backup-state-machine.md` and `engine-contracts.md` wherever behaviour changes, and keep the exhaustive transition test in sync.
**Verification:** fmt, clippy, `cargo test --locked`, deny, `scripts/webdav-test-env.sh test`, then `down`. Report the counts and map each finding to its test.

---

## P1-6: Review round 2 fixes (status: done 8879532; Opus re-verified)

These come from the round-2 review of `1c77c9b..4689881`. Read the **ADR-0009 Amendment 1** first. Each item needs a regression test that fails on the current code (named `r2_<n>_...`). This is the final review round before Gate B.

1. **External validator:** store the strong ETag from the PUT response (`report_external_outcome`) as `final_etag`. Never take a fresh PROPFIND as the validator for external uploads. With a weak or missing ETag, leave the object and re-plan. Test: a foreign replacement after the PUT and before the delayed callback is never moved.
2. **OS lock instead of the heartbeat lease (Amendment 1):** `Engine::start` takes `try_lock` on `<db>.engine.lock` and holds it until drop. Recovery and temp cleanup only run while it's held. Remove expiry-based takeover. Tests: a second engine on the same DB gets `EngineBusy`; after the first engine is dropped, the second starts and recovers; an engine that was dropped and recreated in the same process works. Also: `cancel_item` validates ownership inside the cancellation transaction, and the storage exemption for external transitions is limited to `report_external_outcome`.
3. **Duplicate-path cleanup isolation:** when the destination already holds matching bytes, the item goes to unowned verification even if deleting the temp object fails. The temp cleanup is persisted as its own obligation with backoff and never pauses the queue or fails the item.
4. **Rescan settles correctly:** the rescan obligation is cleared only when the current source version is mapped to a `Verified`, `Queued` or in-flight row. A historical `Failed` row with the same hash is refreshed and re-queued atomically (but a `Cancelled` row stays cancelled).
5. **Rescan backoff:** persist `rescan_due_at`. Repeated `SourceChanged` on the same source backs off with the retry policy, so a single `run_until_idle` terminates while a source keeps changing. Test: 12 forced changes → `run_until_idle` returns, and the item is scheduled in the future.
6. **Snapshot-safe reconcile:** `reconcile_external` takes the candidate `(job_id, generation)` pairs captured **before** the OS query (`external_candidates()` → Swift queries the OS → `reconcile_external(candidates, active_ids)`), and expires only those. Test: a job planned after the snapshot isn't expired.
7. **Integrity budget is independent of suffix planning:** a corrupt readback charges an integrity attempt even when the object is left in place and the item is re-planned to a new suffix. Test: repeated corrupt placements without validators stop at `MAX_ATTEMPTS`, ending `Failed(Integrity)`.
8. **Restore across mounts:** stage in a private directory inside the **target's parent directory**, on the same filesystem as the target, keeping handle-based cleanup. Test: simulate `EXDEV` (inject the publish error through a test seam) or use a real tmpfs mount if one is available without root; otherwise use the seam.
9. **Strengthen existing tests per the review:** F1 must replace the bytes **before** validator capture is complete where possible (the fake transport hook). F3 must use two engines and the real lock. F6 must use a snapshot taken before planning. F8's restore fixture must have trusted hashes so the truncation is what triggers the error. F9 must show a second cleanup retry succeeding while other items finish.

Update the docs (state machine, engine contracts, ADR-0009 cross-references) where behaviour changed.
**Verification:** fmt, clippy (default and all-features), `cargo test --locked`, deny, and `scripts/webdav-test-env.sh test` then `down`. Report the counts and map each item to its test and to its failure before the fix.

---

## P2-1: Gate B integration suite (status: done dfa90d6; round-3 findings in P2-2)

**Goal:** the Gate B suite from the project brief, run as one command (`scripts/webdav-test-env.sh test`). It must be 100% green, with no ignored or skipped tests, no `allow-failure`, and no retries-until-green. Opus signs off Gate B only on this suite's real output.

**Layout:** `tests/integration/tests/gate_b_*.rs` (one file per area below). Shared helpers go in `tests/integration/src/lib.rs`: env loading (panic if missing), an engine factory with a temp SQLite store, a deterministic file generator (seeded ChaCha or xorshift, sizes 0 B, 1 B, 255 KiB, 256 KiB+1, 5 MiB, 20 MiB), and a recursive remote snapshot of (path → sha256) taken with an independent raw reqwest client, **not** the engine's transport.

**Fault-injection proxy** (`tests/integration/src/fault_proxy.rs`): an in-process TLS-terminating proxy on 127.0.0.1 with an ephemeral port. It uses its own cert signed by the per-run test CA (read `target/webdav-test/tls/ca.key`) and forwards to the Docker server, trusting the test CA. Scriptable rules match on method + path glob + nth occurrence. Actions: `ResetAfterRequestBodyBytes(n)` (the upload is cut mid-stream), `DropResponseAfterUpstreamCompletes` (the request succeeded but the response is lost), `CorruptResponseBody { offset }` (flip a byte on GET), `CorruptRequestBody { offset }` (flip a byte on PUT, so the server stores corrupt bytes), and `Status(u16)`. Deterministic: no timing-based faults. Use hyper + tokio-rustls (dev-only deps for the integration crate; justify them).

**Required tests (map 1:1 to the brief):**
1. The server starts. A test asserts the health PROPFIND succeeds.
2. Deterministic synthetic files: the generator's output hashes are pinned in the test as constants.
3. Authenticate, queue, upload and verify a set of files covering every size above, plus a nested directory tree and Unicode NFC/NFD names. All end up `Verified`.
4. The persisted state survives: drop the engine, reopen the store, and `status()` shows every item `Verified` with the hashes intact.
5. Restore into a fresh directory: byte-for-byte equality **and** SHA-256 equality for every file. Restoring into a directory that already has the same file skips it. A differing file gets ` (2)`.
6. Unrelated files are untouched: before the run, seed other files under `/dav/test/unrelated/` and in the other user's root, using the raw client. Snapshot before and after; the snapshots must be identical.
7. Failure and edge cases, each as its own test:
   a. Duplicate filenames with different content: distinct remote names, both verified, nothing overwritten (raw snapshot check).
   b. Identical files (same content, different source paths, and the same file enqueued twice): no duplicate remote bytes beyond the documented layout, and all items are `Verified`.
   c. Invalid credentials: the queue pauses with `AuthRequired`, no attempts are burned, and after a fix and `resume()` everything completes.
   d. Interrupted upload: proxy `ResetAfterRequestBodyBytes`, followed by a retry that verifies, with no orphan temp files after a sweep.
   e. Corrupted transfers: (i) `CorruptRequestBody` → verification mismatch → quarantine (strong ETag available on Apache) → re-upload → `Verified`, and the quarantined object exists; (ii) `CorruptResponseBody` on the verify GET → a mismatch, but the remote is actually fine. The documented behaviour must hold, and it must never result in the loss of a good copy.
   f. Crash recovery: run the engine in a **child process** (a small test-only bin target in the integration crate) and kill it (`SIGKILL`) at deterministic points signalled over a pipe: after the temp PUT, after the MOVE before the DB commit, and during verify. Restart in-process and assert all items reach `Verified`, no duplicates, no orphan temp objects after a sweep, and the attempt counts are as documented. Also `DropResponseAfterUpstreamCompletes` on the MOVE.
   g. Storage exhaustion: fill the tmpfs, which gives 507. The queue pauses with `StorageFull`, the partial temp object is cleaned up, existing verified files are intact, and after space is freed and `resume()` the backup completes.
   h. Path traversal attempts: (i) the proxy rewrites the PROPFIND response to inject hrefs with `..`, `%2e%2e`, `%2F`, absolute other-user paths and other hosts; none appear in listings or restores, and nothing is written outside the restore root. (ii) Restoring into a destination with a pre-planted symlink is refused. (iii) Source enqueue of `../` and symlinks is refused.
   i. Concurrent transfer conflicts: two engines (separate stores, separate device ids) back up to the **same** device folder name simultaneously, with conflicting names. Both sets verify, there are no overwrites, and each engine's sweep leaves the other's temp objects alone. Plus a raw client creating the destination between the engine's PUT and MOVE gives a suffix re-plan.

**CI:** the existing `integration` job runs this. Keep the total runtime under 10 minutes on ubuntu-24.04.
**Docs:** add `docs/development/gate-b.md`, which maps each brief item → its test name.
**Verification:** full fmt, clippy, unit, deny, then `scripts/webdav-test-env.sh test` twice in a row (to show determinism), then `down`. Report the counts from both runs.

---

## P2-2: Review round 3 fixes, the last blocker for Gate B (status: done ca70c7f; Opus re-verified)

These come from the round-3 review of `dfa90d6`. Each item needs a regression test that fails on the current code (named `r3_<n>_...`). Items 2 and 5 also strengthen the Gate B tests 7g and 7d.

1. **Bind the store to its destination (High).** `store_identity` records a destination fingerprint: the normalized `base_url` (scheme, host, port, path) and the device folder. `Engine::start` compares it **before** recovery, status, dedup or any network call. A mismatch returns `BackupError::DestinationMismatch`, and the engine refuses to run. Changing the destination requires a new store (document this in engine-contracts). A store created before this migration adopts the first destination it's opened with (no released stores exist). Test: a store verified against `/dav/test/` and reopened against another root is refused, and `backed_up()` is never reported for the wrong root.
2. **Clean up the partial upload while paused (7g).** When `StorageFull` or `AuthRequired` pauses the queue, the engine still tries to delete owned temp objects immediately: a 507 doesn't stop DELETE. If the delete fails, the cleanup obligation (with backoff) stays. Strengthen the Gate B 7g test: the fixture keeps a known partial `.part` at the item's actual temp path, and the test asserts it's gone **before** `resume()`.
3. **Keep the quarantined copy recoverable.** When an owned object is quarantined, persist `quarantine_path` and `quarantine_sha256` (= the expected `local_sha256`). Don't clear them on requeue or on failure. Restore by item id: for a `Verified` item, use the final path. Otherwise, if a quarantined copy exists, stream it, hash it, and restore it **only if** the hash equals `local_sha256`, reporting it as `RestoredFromQuarantine`. `status()` must still never count it as backed up. Test: corrupt the verify GET and make the source disappear; restore by item id recovers byte-identical data from quarantine.
4. **Direct NFD directory restore.** `RestoreRequest` accepts a `RemoteEntry` (from a listing) for the starting directory, so the exact href is used. Remove or validate any path that rebuilds the URL from an NFC `RemotePath` for foreign entries. Test: seed an NFD-named directory with the raw client, list it, then restore that entry directly. It succeeds.
5. **Prove temp cleanup in 7d.** The fixture keeps a known partial object at the interrupted item's actual temp path, through the proxy holding the cut request's body prefix or a raw PUT to that exact path. Assert it disappears after the retry and sweep. Also confirm by mutation that the test **fails** with temp deletion disabled, and say in the report how this was checked.

Update `docs/development/gate-b.md` (7d and 7g) and the engine contracts.
**Verification:** fmt, clippy (default and all-features), `cargo test --locked`, deny, and `scripts/webdav-test-env.sh test` **twice**, then `down`. Report the counts from both runs.

---

## P3-1: UniFFI Swift bindings (status: done 4ab12b1; Swift compile unverified (needs macOS CI))

**Spec:** ADR-0010, `docs/architecture/engine-contracts.md` (external executor), ADR-0005 (iOS paths).
**Files:** new `crates/mobile-bindings/` (add it to workspace members **and** default-members), `scripts/build-ios-bindings.sh`, `.github/workflows/ios.yml`, `docs/development/ios-bindings.md`. Don't modify the backup, storage or protocol crates except to make an already-public API usable from the facade. Flag any such change.
**FFI API (UniFFI objects and records):**
- `MobileEngine::open(db_path: String, config: FfiServerConfig, device_label: String) -> Result<Arc<MobileEngine>, FfiError>`, then `start_session(username: String, password: String)`. This takes the engine lock, runs recovery, and returns `EngineBusy` or `DestinationMismatch` as typed errors.
- Methods: `status() -> FfiStatus` (counts per state, `backed_up`, `paused_reason`), `resume()`, `cancel_item(id)`, `run_until_idle()` (async, cancellable via `cancel_run()`), `verify_pending()`, `sweep_temp()`.
- Photo sources: `begin_asset_hash() -> Arc<AssetHasher>` with `update(chunk: Vec<u8>)` and `finish() -> FfiHashResult`, then `enqueue_asset(source_kind, source_id, size, mtime_unix, sha256_hex, remote_name_hint)`. If the backup engine has no API for enqueueing a source that isn't a local file, add the **minimal** one in `opennas-backup` (`enqueue_prehashed`), keeping all planning and conflict logic in Rust, and test it there.
- External executor: `external_candidates()`, `plan_external(item_id, job_id) -> FfiTransferPlan { url, method, headers }` (no credentials), `report_external_outcome(job_id, generation, status, etag)`, `reconcile_external(candidates, active_job_ids)`.
- `ExternalReporter::open(db_path, config)` exposes only `report_external_outcome`, for the extension.
- Restore: `restore_items(ids, dest_dir)` for the Files-app or exported-folder destination. Saving to the Photos library is Swift's job, after restore to a temp dir.
**Tests (Rust, run on Linux):** facade unit tests with the backup crate's fake transport (`test-util`). The Docker integration test `tests/integration/tests/mobile_facade.rs` covers open → session → enqueue a prehashed asset (bytes provided through a test reader) → run → `Verified`. `uniffi-bindgen generate --language swift` produces Swift sources with no errors (output to `target/`, not committed).
**CI (`ios.yml`, unverified until pushed):** `macos-15`, path filters (`crates/**`, `apps/ios/**`, `scripts/build-ios-bindings.sh`, `.github/workflows/ios.yml`), timeout 30, concurrency group, `permissions: contents: read`, SHA-pinned actions. Steps: rustup targets, build the XCFramework, generate the Swift sources. No signing. `apps/ios` doesn't exist yet. Leave a commented TODO for the `xcodebuild` simulator test step to be added in P3-3.
**Verification:** fmt, clippy (all targets and features), `cargo test --locked`, deny, `scripts/webdav-test-env.sh test` then `down`, plus the bindgen generation command. Run `actionlint` on `ios.yml`.

---

## P3-0: UI mockups (status: approved)

Rain selected File Workspace with named destinations, a folder table, and a file inspector. The expanded File Workspace concept was approved for app implementation and supersedes the original icon-first mockup.

---

## P3-2: Desktop File Workspace

Build the approved layout in `apps/desktop` with Tauri 2 and Svelte 5 per ADR-0006. Wire HTTPS WebDAV browsing, bounded JPEG/PNG previews, file selection, queue status and verified restores to the existing Rust layers. Keep credentials in the desktop host and OS credential store. Display availability based on the connection. NAS administration and the iPad app remain separate work.

Verify the frontend type check and build, the Tauri build, the standard Rust checks, and the Docker-backed WebDAV integration suite.

---

## P3-2R: Desktop security review (status: done; fixes in P3-2F)
An independent review of `ff0163a` (the desktop File Workspace): credential flow, Tauri IPC commands, CSP and capabilities, path handling for pickers and restore, preview size limits.

---

## P3-2F: Desktop review fixes (status: done 257e9c9; Opus re-verified clippy + 131 unit)

These come from the P3-2R review of `ff0163a`. Each item needs a regression test that fails first (Rust host tests, `crates/*` tests, or Svelte check plus a small Vitest test where it's UI logic).

1. **Bind the store to the account (High).** The keyring entry and the SQLite filename are keyed by `sha256(normalized_url + "\n" + username)`. A password rotation keeps the same store, and a different username gets a different store. Test: two usernames on the same URL never share verified records. Write down in `docs/development/ios-bindings.md` that iOS must use the same keying, so that the P3-3 worker or Opus picks it up.
2. **Every verified backup must be restorable (High).** Restore name validation becomes platform-specific. On Unix, any name `RemotePath` accepts is restorable. On Windows (and through a cfg-independent `portable_restore_name()` function that's unit tested on all platforms), reserved characters and device names map to a safe name: replace each reserved char with `_`, append `_` to device names, and apply the conflict-suffix logic if the mapped name collides. The restore summary reports any renamed items (original → restored name). Don't change backup planning. Test it in `crates/backup`, with `notes:today.txt` restoring on Linux as-is and via the portable mapping.
3. **Preview bounds.** At most one preview in flight, and a newer request cancels the older one (a request id, plus a token checked in Rust). Read the image dimensions from the header before sending anything (the `imagesize` crate). Reject anything above 40 megapixels. Return the bytes through `tauri::ipc::Response` (binary) instead of base64. Remove the `base64` dependency if it's no longer used.
4. **Duplicate hrefs in listings:** dedupe in `opennas-protocol` listing parsing. Keep the first entry, and count conflicting duplicates in a new `ListOutcome.duplicates` field. Protocol unit test. The desktop list keys by exact href.
5. **Certificate trust lives in the native layer.**
   - Save the trust policy (system roots or a pinned fingerprint) with the native credential profile at `--save-credentials` time.
   - `connect` from the webview can't supply or replace a pin.
   - On a TLS failure, show the sanitized transport message. For a certificate change, show a **native** `rfd` dialog with the new leaf SHA-256, subject and validity. The user must confirm there before the new pin is stored (per ADR-0003).
   - Tests cover the command validation: a webview-supplied pin is rejected.
6. **Windows IPC and CI:** set `app.windows[].useHttpsScheme: true` (or the Tauri 2 equivalent) so the CSP matches. Add a `desktop-windows` job (`windows-2025`, not required, path-filtered on `apps/desktop/**`) that runs `npm ci`, `npm run check` and `cargo build -p opennas-desktop --locked`.

**Verification:** `npm run check`; the debug Tauri build; fmt, clippy and `cargo test --locked`; deny; `scripts/webdav-test-env.sh test`, then `down`; and `actionlint`.

---

## P3-3F: iOS review fixes (status: done 34e13d2; macOS CI 18/18 simulator tests green)

These come from the Sol High review of `cbc023f`. Design: **ADR-0005 Amendment 1**. Rust-side changes need Rust tests. Swift-side changes need Swift Testing tests where they're logic, using fakes for the OS.
1. **Redirect detection:** report a `response.url` mismatch with the plan as a failure, and surface an alert. Document the residual risk. A test uses a fake completion with a redirected URL.
2. **Durable journaling:** journal the submission identity before `resume()` or job creation. Retry outcome writes, with no `try?`. Never sweep an export without a recorded outcome. Tests cover a fake storage that fails the first write, and the sweep keeping an unresolved export.
3. **Planned vs submitted claims (Rust + Swift):** add `mark_submitted` and `release_unsubmitted` in `opennas-backup`/storage, plus FFI, per the amendment. Swift releases unsubmitted plans when PhotoKit becomes unavailable or Photos access becomes Limited. Only submitted claims count toward capacity. Rust tests cover mark after expiry/pause/supersede (refused) and release.
4. **Extension submission fencing:** the extension calls `mark_submitted` (via `ExternalReporter`, which gets this one extra method) before creating each job, and skips refused ones. Test it with a fake job store.
5. **Indeterminate outcomes (Rust + Swift):** add `report_external_indeterminate`. Rust classifies it via readback (412 / present → verify; 507 → pause; else transient). Swift stops synthesizing 503. Rust tests cover each branch.
6. **Locator persistence:** `enqueue_asset` takes an opaque `source_locator` (the PHAsset local id plus the resource type), stored in Rust with the item. Swift reads it back from Rust. A crash between the two writes is no longer possible. Rust test plus migration test.
7. **Off-main SQLite:** open `ExternalReporter` off the main actor (`Task.detached` or a dedicated actor), and reuse one reporter per account per drain.
8. **Cursor pagination in Rust:** `external_eligible(after: Option<item_id>, limit)` with a stable order. Swift uses the cursor instead of an offset. Rust test: duplicates verified mid-page don't cause items to be skipped.
9. **Plausible items (device-only):** keep a durable task-to-claim mapping, and defer missing-job expiry until `handleEventsForBackgroundURLSession` has drained. Add a bounded re-wake fallback when PhotoKit returned `.completed` on an empty queue. Implement the conservative version and list it in APPLE_SETUP's Gate D checklist.
10. **Fix the coverage labels in APPLE_SETUP.md.**

**Verification:** Rust fmt, clippy, `cargo test --locked`, deny, and `scripts/webdav-test-env.sh test` then `down` (engine changes). Opus pushes and runs macOS CI.

---

## P3-3: iOS/iPadOS SwiftUI app (status: done; merged into p3-file-workspace; device behaviour is Gate D)

**Design:** adapt the approved **File Workspace** (the desktop `apps/desktop/src/App.svelte` and `workspace.css` are the reference for structure, naming and states). iPad uses `NavigationSplitView` (destinations sidebar | folder list | inspector). iPhone uses a `NavigationStack` with the same hierarchy. It adds a **Photos backup** screen: library permission state, counts by engine state, and run/pause. Dark mode, Dynamic Type, VoiceOver labels. Only `Verified` is ever shown as backed up.
**Specs:** ADR-0005 (background paths), ADR-0010 (FFI and credential boundary), `docs/development/ios-bindings.md`, `APPLE_SETUP.md`.
**Structure:** `apps/ios/project.yml` (XcodeGen, so no hand-edited pbxproj is committed), `apps/ios/OpenNAS/` (the app), `apps/ios/BackgroundUpload/` (the `com.apple.photos.background-upload` extension, using `PHBackgroundResourceUploadJobExtension` behind `if #available(iOS 27, *)`), `apps/ios/Shared/` (code shared by app and extension), and `apps/ios/OpenNASTests/` (Swift Testing). The deployment target is iOS 26.0. The Rust XCFramework and the generated Swift come from `scripts/build-ios-bindings.sh`.
**Native responsibilities (no backup logic in Swift):**
- `KeychainStore`: generic password, `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, with an access group placeholder for the extension (documented in APPLE_SETUP).
- `PhotoLibraryScanner`: PhotoKit enumeration of asset resources (all resource types, including Live Photo paired video and RAW). Streams each resource's bytes through `PHAssetResourceManager.requestData` into the Rust `AssetHasher` in chunks, then `enqueue_asset`. It's behind a protocol so tests can use a fake.
- `TransferPlanRequestBuilder`: `FfiTransferPlan` + Keychain credentials → `URLRequest` (adds `Authorization` here only). Unit tested: headers preserved, auth added, no credentials logged.
- `BackgroundUploadCoordinator`: on iOS 27+, the PhotoKit upload jobs (≤ 20 active, acknowledge only after `report_external_outcome` succeeds, transfer id from the header rather than `job.resource`). Fallback: a background `URLSession` upload-from-file of an exported resource, with exported temp files deleted after reconciliation. `reconcile_external` uses the candidate snapshot API.
- `BGProcessingTask` for `verify_pending`.
- Restore: `restore_items` to a temp dir, then save to the Photos library with `PHAssetCreationRequest`, preserving the creation date and location. That last part is unverified without a device.
- App Group container for the DB behind a build setting. The simulator/unsigned build falls back to the app container.
**Tests (Swift Testing, simulator):** request builder, Keychain wrapper (simulator Keychain), a view-model state mapping that shows Verified-only "backed up" counts, and a scanner using a fake library feeding a fake hasher.
**CI:** extend `.github/workflows/ios.yml`: `brew install xcodegen`, build the XCFramework, generate the bindings, `xcodegen generate`, then `xcodebuild test` on an available iPhone simulator, with `CODE_SIGNING_ALLOWED=NO`. Pick the simulator dynamically with `xcrun simctl list devices available -j`. Keep the path filters and the timeout. There's no macOS locally, so **the worker can't run any of this**. It must be written carefully, and Opus iterates via CI.
**Labeling:** update `APPLE_SETUP.md` with a feature table: implemented / compiled / simulator-tested / unverified (device).

---

## Phase 4: NAS companion + desktop pairing (ADR-0011)

Read ADR-0011, the threat model rows T16–T22, and ADR-0003/0010 first. Order: **P4-1** (shared contract) → **P4-2** and **P4-3** in parallel (different crates) → **P4-4** (Gate P). Every task: fmt, clippy `-D warnings`, `cargo test --locked`, `cargo deny check`, plus the task's own checks. Each new dependency gets a one-line justification in the commit message (ADR-0008). Never log tokens, secrets, passwords or cookies. Use `Secret<T>` for all of them.

## P4-1: Pairing contract in `opennas-core` + pinned pairing client in `opennas-protocol` (status: done f046822 + ae8b0e5; Opus reviewed)

**Files:** `crates/core/src/pairing.rs` (new, re-exported from `lib.rs`), `crates/protocol/src/pair.rs` (new), `crates/protocol/src/lib.rs`, and the `Cargo.toml` of both crates. **Don't edit `crates/protocol/src/tls.rs`** beyond making an existing function reachable (the `fix/pinned-v1-cert` branch is changing that file). If you need a shared `reqwest::Client` builder, add it in a new private helper that calls `tls::client_config`.

### Core (`opennas_core::pairing`), pure with no I/O
- `pub const PAIRING_PROTOCOL_VERSION: u32 = 1;`
- `PairingLink { origin: Url, leaf_sha256: ContentHash, token: PairingToken, companion_id: Uuid, name: String }`, with `parse(&str) -> Result<Self, PairingError>` and `encode(&self) -> String`.
  - Format: exactly `opennas://pair/v1#` followed by unpadded base64url (URL-safe alphabet) of compact JSON `{"v":1,"url":…,"fp":…,"tok":…,"cid":…,"name":…}`. Unknown keys are rejected (`deny_unknown_fields`), and so is `v != 1`.
  - `parse` trims surrounding ASCII whitespace only. The total input must be ≤ 1024 bytes.
  - `url` must be `https`, have a host, no userinfo, no query or fragment, and path exactly `/`. An optional port is allowed. Normalize through `Url`.
  - `fp` must be 64 lowercase hex characters (`ContentHash`).
  - `tok` must be base64url that decodes to exactly 16 bytes.
  - `cid` must be a UUID.
  - `name` must be 1–64 Unicode scalar values with no control characters.
  - `Debug` for `PairingLink` and `PairingToken` redacts the token. `PairingToken` wraps `Secret<String>` and compares in constant time (`subtle`) if it needs `PartialEq`.
- `PairingToken::generate(rng)` and `DeviceSecret::generate(rng)`. The token is 16 random bytes and the secret is 32 random bytes, both as unpadded base64url. Use `rand` through an injected `&mut impl rand::CryptoRng` (or the crate's existing RNG seam if one fits). `DeviceSecret` wraps `Secret<String>`.
- Wire types, `serde` with `deny_unknown_fields`, shared by companion and clients:
  - `CompanionInfo { v: u32, cid: Uuid, name: String, version: String, min_client_version: String }`
  - `ClaimRequest { v: u32, tok: PairingToken, device_name: String (1–64, no control chars), platform: Platform, client_version: String, secret: DeviceSecret }`, where `Platform` is a lowercase-serialized enum `Linux | Windows | Ios`.
  - `ClaimResponse { username: String, dav_path: String, companion_version: String, min_client_version: String }`
  - `username` must match `device-<lowercase hyphenated uuid>`. `dav_path` must be an absolute path ending in `/` that passes `validate_base_path`.
  - Serialization of the secret and token is explicit. Their `Debug` output stays redacted.
- Versions: `Version` parses strict `MAJOR.MINOR.PATCH` (`u32` each, no prefixes or suffixes). `pub const MIN_COMPANION_VERSION: &str`. `compatibility(client: &Version, info: &CompanionInfo) -> Compatibility { Compatible, UpdateClient, UpdateCompanion }`.
- `PairingError` is a `thiserror` enum with sanitized messages that never echo input.
- **Tests:**
  - Round-trip `encode`/`parse`.
  - Proptest: arbitrary strings never panic, and valid links round-trip.
  - One rejection test per rule: http, userinfo, a path, a query, an oversized link, a bad fp, a 15- or 17-byte token, an unknown key, `v: 2`, a control char in the name, and a wrong prefix.
  - `Debug` never contains the token or secret.
  - The compatibility matrix.

### Protocol (`opennas_protocol::pair`)
- `pub async fn fetch_info(link: &PairingLink) -> Result<CompanionInfo, PairError>`: `GET {origin}pair/v1/info`.
- `pub async fn claim(link: &PairingLink, request: &ClaimRequest) -> Result<PairedAccount, PairError>`: `POST {origin}pair/v1/claim` with a JSON body.
- `PairedAccount { config: ServerConfig, username: String, companion_version: String, min_client_version: String }`.
  - `config.base_url` is `origin` joined with `dav_path`, and must keep the same origin.
  - `trust` is `PinnedLeafSha256(link.leaf_sha256)`, and `device_label` is `"OpenNAS"`.
  - Call `validate()`.
- **Transport:** build the client with the same settings as `WebDavTransport::new` (pinned `tls::client_config`, `https_only`, `no_proxy`, no redirects, no retries, 10 s connect, 30 s read). Read the response body with a hard cap of 16 KiB and stream-count the bytes; don't trust Content-Length. Require `Content-Type: application/json`.
- `fetch_info` checks that `info.cid == link.companion_id` and `info.v == 1`. A mismatch returns `PairError::WrongCompanion`.
- **`PairError`** (sanitized `Display`, mapped to `ErrorKind`):

  | Variant | Cause |
  | --- | --- |
  | `CertificateMismatch` | The pin failed. Reuse the existing pinned-mode detection. |
  | `Unreachable` | Network failure |
  | `LinkRejected` | 401 or 410: invalid, expired or already used |
  | `RateLimited` | 429 |
  | `DeviceLimit` | 409 |
  | `WrongCompanion` | `cid` or version mismatch |
  | `Protocol` | Malformed or oversized response |
  | `Server` | 5xx |
- **Tests:** unit tests with a local `hyper` + `tokio-rustls` server on 127.0.0.1 (copy the pattern from `tests/integration` dev-deps, as protocol dev-dependencies). Cover:
  - The happy path for info and claim.
  - A wrong pin, which must fail before any request body is sent.
  - A redirect response, which must not be followed.
  - An oversized body, plus a body that has no Content-Length.
  - A wrong `cid`.
  - Each status mapping.
  - A `dav_path` that escapes or changes the origin, and a bad username.

**Out of scope:** the companion server, desktop UI, and iOS.

## P4-2: `opennas-companion` service + container image (status: done 5eb583b + 9d85589, merged 56b70c6; Opus reviewed)

**Files:** `crates/companion/` (new bin crate `opennas-companion`; workspace member **and** default member; depends only on `opennas-core`), `companion/Dockerfile`, `companion/httpd.conf`, `companion/compose.yaml`, `docs/development/companion.md`, and the root `Cargo.toml`. Unix-only code (process supervision, signals, file modes) goes behind `#[cfg(unix)]`. On Windows the crate must still compile, and its pure-logic unit tests must run, because the Windows CI job runs default members.

**Runtime layout:**
- One container. The companion binary is PID 1, running as a non-root user. It starts `httpd -DFOREGROUND -f /etc/opennas/httpd.conf` as the same user (httpd ignores `User`/`Group` when not root). It forwards SIGTERM and SIGINT to httpd, and exits non-zero if httpd exits.
- Root filesystem is read-only. `/tmp` is a tmpfs for the httpd pid file, mutex and logs, which go to stderr and stdout.
- Volumes:
  - `/data` is the WebDAV share root.
  - `/state` holds `companion.json`, `devices.htpasswd`, `tls/cert.pem`, `tls/key.pem` (0600) and `dav-locks/`.
- Environment:
  - `OPENNAS_NAME`, default `OpenNAS`.
  - `OPENNAS_PUBLIC_URL`, optional https origin.
  - `OPENNAS_STATE_DIR` (`/state`) and `OPENNAS_DATA_DIR` (`/data`).
  - `OPENNAS_INTERNAL_LISTEN`, default `127.0.0.1:8081`.
- At start, check that `/data` and `/state` are writable. If not, log one clear sanitized error naming the path and the `user:` compose setting, then exit 1.

**httpd (`companion/httpd.conf`, derived from `tests/fixtures/webdav/httpd.conf`):**
- `Listen 8443 https` only, TLS 1.2 and 1.3, using the cert and key from `/state/tls`.
- `/dav/`:
  - `DAV On` on `/data`.
  - `AuthType Basic` with `AuthBasicProvider file` and `AuthUserFile /state/devices.htpasswd`, plus `Require valid-user`.
  - `DAVLockDB /state/dav-locks/lockdb`.
  - No `Options Indexes`.
- `/admin/` and `/pair/`:
  - Proxy them with `ProxyPass http://127.0.0.1:8081/...` and `ProxyPreserveHost On`.
  - Send `RequestHeader set X-OpenNAS-Client-IP "%{REMOTE_ADDR}s"` and strip any client-supplied copy of that header.
- `/` redirects to `/admin/`.
- Everything else is denied.
- Load only the modules that are needed.

**State and crypto:**
- `companion.json` is written atomically (temp file in the same dir, fsync, rename, fsync the dir) and is versioned. It holds:
  - `cid` (UUID generated on first start).
  - `admin_hash` (argon2id PHC string, optional).
  - `setup_deadline` (first start + 15 min, fixed on first start).
  - `devices` (`[{id, name, platform, created_at}]`, max 64).
- The TLS leaf is generated on first start with `rcgen`: ECDSA P-256, valid for 825 days, CN `OpenNAS Companion`, SANs `localhost` plus the `OPENNAS_PUBLIC_URL` host if set. It's reused on every later start. Fingerprint is the SHA-256 of the DER, via the `ContentHash` hasher.
- `devices.htpasswd` is fully regenerated from state on every change and at start. Lines are `device-<uuid>:<sha512-crypt hash>` (RustCrypto `sha-crypt`, default rounds). Written atomically with mode 0600 (httpd runs as the same user).
- Pairing tokens live in memory only, as SHA-256 hashes, with expiry `now + 5 min`. At most 5 are active (issuing a sixth evicts the oldest). A restart invalidates them all.
- `Clock` and the RNG are injected for tests.

**HTTP API (axum or plain hyper on the internal listener):**
- **Source filter:** take the client IP from `X-OpenNAS-Client-IP`. Only trust it because the listener is loopback-only, and reject a request that lacks it. Allow loopback, 10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7, fe80::/10 and IPv4-mapped equivalents. Anything else gets 403.
- **Response headers on every response:**
  - `Cache-Control: no-store`
  - `X-Content-Type-Options: nosniff`
  - `Referrer-Policy: no-referrer`
  - `Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; form-action 'self'; base-uri 'none'`
- **Request size:** bodies are capped at 4 KiB.
- `GET /pair/v1/info` returns `CompanionInfo`. `version` is `CARGO_PKG_VERSION` and `min_client_version` is a crate constant.
- `POST /pair/v1/claim` takes `ClaimRequest` JSON:
  - Responses: 201 with `ClaimResponse`; 400 for malformed input; one generic 401 for an invalid, expired or used token; 409 at the device limit; 429 when rate-limited; 503 if writing state fails.
  - The token is consumed **before** any slow work and is never reusable, even if a later step fails.
  - On success:
    - Add the device and regenerate htpasswd.
    - Return `username = device-<id>` and `dav_path = "/dav/"`.
    - Mark the device "just paired" so the admin page can show it.
  - Rate limit: more than 10 failed claims in 60 s (global) returns 429 for 60 s.
- **Admin, server-rendered HTML (UTF-8, no external assets, one inline-free CSS file at `/admin/app.css`, no JS required except an optional small `/admin/app.js` for the countdown and paired-device polling):**
  - `GET /admin/`:
    - If no admin exists and the setup window is open, show the setup form.
    - If no admin exists and the window has closed, show the "setup window closed, recreate the state volume" page.
    - Otherwise show the login page, or the dashboard when there's a session.
  - `POST /admin/setup` (password ≥ 12 chars, confirmation must match), `POST /admin/login` and `POST /admin/logout`.
  - Session: 256-bit random ID stored as a hash in memory, 12 h idle expiry, cookie `opennas_session` with `Secure; HttpOnly; SameSite=Strict; Path=/admin/`. Every POST except setup and login needs a per-session CSRF token. Setup and login use a double-submit token.
  - Login rate limit: 5 failures per 15 min per client IP, and 20 globally. Argon2 verification runs in `spawn_blocking`.
  - Dashboard: NAS name, fingerprint grouped in blocks of 4, version, device list with a Revoke form (`POST /admin/devices/{id}/revoke`), and a "Link a device" form (`POST /admin/links`).
  - `POST /admin/links` renders the link page. The link sits in `<code id="pair-link" data-link="…">` with a copy button and a 5-minute expiry notice.
    - The link `url` is `OPENNAS_PUBLIC_URL` if set. Otherwise it's `https://{Host}/`, built from the request's `Host` header, which must parse as a host plus optional port. If it doesn't, the page shows an error explaining `OPENNAS_PUBLIC_URL`.
  - `GET /admin/status` (session required) returns JSON with a device count and recent pairings, for polling.
  - Styling: follow the **approved mockup** `design-mockups/opennas-pairing-v1.html` (NAS screens) and `design-mockups/APPLY-PLAN-pairing.md`. Copy the Blueprint dark tokens and component CSS into one `/admin/app.css`, use inline SVG symbols for icons, and load no external fonts or assets. Follow the word budget: icons with `aria-label` and `title`, and no helper paragraphs.
- **CLI:**
  - `opennas-companion` with no args runs the service.
  - `opennas-companion healthcheck` does a GET on `http://127.0.0.1:8081/pair/v1/info` with `X-OpenNAS-Client-IP: 127.0.0.1` and exits 0 or 1. Use a plain loopback TCP request with no TLS; it's inside the container.

**Image:**
- `companion/Dockerfile` is multi-stage.
  - Builder: `rust:1.100-<debian release matching httpd:2.4>`, pinned by digest, running `cargo build --locked --release -p opennas-companion`.
  - Runtime: `httpd:2.4`, pinned by the same digest as `compose.yaml` at the repo root.
- Copy in the binary and `httpd.conf`, create user `opennas` (uid 1000), and set `USER 1000:1000`.
- Add `EXPOSE 8443`, a `HEALTHCHECK` that runs the healthcheck subcommand, and `ENTRYPOINT ["/usr/local/bin/opennas-companion"]`.
- **`companion/compose.yaml` (UGOS example):**
  - `build: {context: .., dockerfile: companion/Dockerfile}` and `image: opennas-companion:local`.
  - `ports: ["8443:8443"]`.
  - Volumes `./data:/data` and `./state:/state`.
  - `read_only: true`, with a tmpfs at `/tmp`.
  - `cap_drop: [ALL]`, `security_opt: [no-new-privileges:true]`.
  - `user: "${OPENNAS_UID:-1000}:${OPENNAS_GID:-1000}"`.
  - `restart: unless-stopped`.

**Tests (unit, in the crate):**
- Token TTL, single use, eviction and constant-time lookup.
- The claim rate limit, using `ManualClock`.
- Device limit and revocation removing the htpasswd line.
- Htpasswd rendering, checked against a `sha-crypt` verify.
- Atomic state write and reload.
- The setup window opens and closes at the 15 min boundary and survives a restart.
- Login lockout, CSRF required, and cookie attributes.
- The source filter matrix, and rejection when the header is missing.
- Host header validation and the `OPENNAS_PUBLIC_URL` override.
- No secret, token or password appears in rendered HTML (except the link on its own page) or in any `Debug` or log output.

**Verification:**
- `docker build -f companion/Dockerfile .`
- Start it with `docker run` bound to `127.0.0.1:18443`. Check it with `curl --cacert <state>/tls/cert.pem --resolve localhost:18443:127.0.0.1 https://localhost:18443/pair/v1/info`. Never use `-k`/`--insecure`.
  - Read the fingerprint with `openssl s_client` + `openssl x509 -fingerprint -sha256`, and confirm it matches the admin page.

**Out of scope:** desktop, iOS, QR rendering, GHCR publishing, and update checks against the internet.

## P4-3: Desktop "Add NAS" paste-link pairing (status: done 55ec8f0 + e76c6c2, merged 0a657f0; Opus reviewed; E2E smoke in P4-4)

**Files:** `apps/desktop/src-tauri/src/{main.rs,profile.rs,session.rs,pairing.rs (new)}`, `apps/desktop/src/*` (Svelte), `docs/development/desktop.md`.

- **Tauri command `inspect_pairing_link() -> LinkSummary`:**
  - The Rust host reads and parses the native clipboard, calls `protocol::pair::fetch_info`, and retains the digest of the inspected text.
  - Return `{name, host (origin host[:port]), fingerprint_prefix (first 16 hex chars in groups of 4), compatibility}` with no token.
- **Tauri command `pair_with_link() -> PairedSummary`:**
  - Read and parse the native clipboard again. Require a match with the inspected digest before confirming.
  - Show a native `rfd` confirmation dialog: "Link this computer to *name* at *host*? Certificate begins *prefix*". The webview must not be able to skip it.
  - On confirmation:
    - Generate a `DeviceSecret` natively with the OS RNG. Use the hostname as `device_name` (sanitized, fallback `Desktop`), and `Platform::Linux` or `Windows`.
    - Call `claim`. Save a `Profile` with `id = account_id(base, username)`, pinned trust, and the credentials, then set the collection selection exactly as `save_credentials` does (factor out the shared save-and-select helper).
    - Return `{endpoint: <dav base URL string>, name, compatibility}`. The secret never reaches the webview.
  - Map `PairError` to user text: "This link expired or was already used. Create a new link on the NAS." and so on.
- **UI:** an "Add NAS" view with a paste field (the primary action), a Link button, a summary card after inspection, and progress and error states.
  - On success, call `connect` with the returned endpoint. Remember the opened companion profile and check its account and saved pin on launch.
  - Show compatibility notices: "Update the OpenNAS app on your NAS" or "Update this app".
  - Follow the **approved mockup** `design-mockups/opennas-pairing-v1.html` (desktop screens) and `design-mockups/APPLY-PLAN-pairing.md`. It's the first-run screen and is also reachable from Settings → Connection.
  - Keep `--save-credentials` working as the fallback for plain UGOS WebDAV.
- **Tests (Rust):**
  - The webview cannot supply a pin, secret or username (same pattern as `connect_rejects_webview_supplied_pin`).
  - The link summary never contains the token.
  - `PairError` to message mapping.
  - Hostname sanitizing.
  - The shared save-and-select helper produces the same `account_id` as `save_credentials`.
- **Verification:** `npm ci && npm run check`, then `mise x rust@1.100.0 -- npm run tauri -- build --debug --no-bundle --ci -- --locked`, plus a manual Linux smoke against a local companion. Paste the link, back up, restore, revoke on the admin page, and confirm the next desktop request shows an auth error.

## P4-4: Gate P integration suite + CI (status: done; Sol + Opus after Codex 429s; Gate P passed on PR #7 before review fixes)

- **`scripts/companion-test-env.sh up|test|down`** builds `companion/Dockerfile` and runs it bound to `127.0.0.1:18443` only, with tmpfs data and state.
  - `test` drives the real HTTPS admin flow with `reqwest` (cookie store, CSRF from the form) and a pinned client. Read the fingerprint from the admin dashboard's `data-fingerprint` attribute, then check it independently against the TLS handshake.
  - Pass the needed values to the tests through `OPENNAS_TEST_COMPANION_*` env vars (synthetic admin password).
- **`tests/integration/tests/gate_p_pairing.rs`:**
  - Happy pair via `protocol::pair`, then `WebDavTransport` with the issued credentials: backup, verify and restore a file through the engine.
  - Rejections:
    - Expired token (use a test-only env var `OPENNAS_TOKEN_TTL_SECS` honoured only when built with a `test-ttl` cargo feature that is **off** in the release image; or wait-free alternatives if you find one).
    - Reused token, wrong token, wrong pin and wrong `cid`.
  - Revoke via admin, after which the next WebDAV request returns 401.
  - Admin routes without a session give a redirect or 401. A POST without CSRF gives 403.
  - A non-private `X-OpenNAS-Client-IP` sent from outside is stripped and has no effect.
  - The existing `webdav_transport` tests also pass against the companion `/dav/`. Generalize the fixture env if it hardcodes `127.0.0.1:8443`, without weakening its assertions.
- **`tests/integration/tests/gate_p_large_upload.rs`:** use authenticated `Expect: 100-continue` to verify the DAV server accepts a declared upload over 1 GiB.
- **CI:** add a `companion` job (Docker build plus `scripts/companion-test-env.sh test`) to `.github/workflows/rust.yml`. Fleet check (2026-12-10): the repo is public, so GitHub-hosted `ubuntu-24.04` is free. Use it like the existing `integration` job and keep the workflow's `concurrency` block. Don't publish images.
- **Gate P passes when:** two consecutive local runs and one hosted run are 100% green, with 0 ignored, and the existing suites are still green. Record the numbers in `PROGRESS.md`.

---

## Phase 5: Android via Tauri (ADR-0012)

Shared environment for both tasks (this machine):
`export ANDROID_HOME=$HOME/Android/Sdk NDK_HOME=$HOME/Android/Sdk/ndk/30.0.16248370 JAVA_HOME=$(mise where java@temurin-21.0.13+9.0.LTS)`.
Rust Android targets are installed for toolchain 1.100.0. Run cargo via `mise x rust@1.100.0 -- ...`. Emulator AVDs exist (`$ANDROID_HOME/emulator/emulator -list-avds`); an x86_64 API 35 Play image is installed. KVM is available.

## AND-1: `opennas-android` Tauri plugin: Keystore secret store + clipboard (status: done bfdb2d2; integrated 5f0af0f)

- **Scope:** new crate `apps/desktop/plugins/opennas-android` (crate name `tauri-plugin-opennas-android`), added to workspace `members` (not `default-members`). Standard Tauri 2 mobile plugin layout: `build.rs` with `tauri_plugin::Builder::new(&[]).android_path("android")`, `android/` Kotlin library module, `src/lib.rs`, `src/mobile.rs`, `src/desktop.rs` (desktop impl returns `Error::Unsupported`).
- **No webview surface:** `COMMANDS = &[]`, no permissions/capabilities, nothing in `invoke_handler`. Kotlin methods are `@Command` only so Rust can call them through `PluginHandle::run_mobile_plugin`; document that the app grants no permission for them, so the webview can't call them.
- **Rust API** (exact):
  ```rust
  pub fn init<R: Runtime>() -> TauriPlugin<R>;
  pub trait OpennasAndroidExt<R: Runtime> { fn opennas_android(&self) -> &OpennasAndroid<R>; } // for any Manager<R>
  impl<R: Runtime> OpennasAndroid<R> {
      pub fn secret_get(&self, key: &str) -> Result<Option<Secret<String>>, Error>;
      pub fn secret_set(&self, key: &str, value: &Secret<String>) -> Result<(), Error>;
      pub fn secret_delete(&self, key: &str) -> Result<(), Error>; // absent key is Ok
      pub fn clipboard_text(&self) -> Result<Option<Secret<String>>, Error>;
  }
  pub enum Error { Unsupported, Unavailable } // thiserror; never carries secret text or raw Kotlin messages
  ```
  `Secret` is `opennas_core::Secret`. Keys are validated in Rust (1–200 chars, `[A-Za-z0-9 ._:-]`), reject others with `Unavailable`.
- **Kotlin secret store:** Android Keystore AES-256-GCM key alias `opennas.secrets.v1`, `setRandomizedEncryptionRequired(true)`, try `setIsStrongBoxBacked(true)` and fall back without it. Encrypt per value with a fresh IV from the cipher; store `base64(iv)`+`base64(ciphertext)` in a `SharedPreferences` file `opennas_secrets` (MODE_PRIVATE), key = SHA-256 hex of the logical key, using the logical key as GCM AAD. Use `commit()`, not `apply()`. If the Keystore key is lost/invalidated, decryption fails: return `Unavailable` (don't wipe silently). Never log values. minSdk 24.
- **Kotlin clipboard:** read the primary clip's first item via `coerceToText` on the main thread; return null when empty.
- **Tests:** Rust unit tests for key validation and error mapping (no secret text in `Display`/`Debug`). Kotlin JVM unit test isn't required; AND-2's emulator smoke exercises it.
- **Verification:** `cargo fmt --all --check`; `cargo clippy -p tauri-plugin-opennas-android --all-targets --locked -- -D warnings`; `cargo test -p tauri-plugin-opennas-android --locked`; `cargo build -p tauri-plugin-opennas-android --target aarch64-linux-android` (with NDK env/linker as Tauri expects, or via a cargo config only if needed; report what you used). `cargo deny check`.
- **Out of scope:** integrating into the app (Opus does it after AND-2), biometrics, the desktop crate, gen/android.

## AND-2: Android build of the Tauri app (status: done 60d2c47; restore fix a885e81; review findings in AND-3)

- **Scope:** `apps/desktop/**` except `apps/desktop/plugins/`. Do not touch other crates.
- `npm run tauri android init` (commit `src-tauri/gen/android`; keep build outputs, `local.properties` and keystores ignored). App id `org.opennas.client`, minSdk 24, target/compile SDK the newest installed (37). Manifest: `allowBackup="false"`, `fullBackupContent="false"`, `dataExtractionRules` excluding everything, `usesCleartextTraffic="false"`, only the `INTERNET` permission.
- **Make the crate compile for Android** with `cfg(target_os = "android")` paths; desktop behaviour unchanged (keep all desktop tests passing):
  - Secrets: introduce a small `secrets` module (`get/set/delete(service, account)` returning `Option<Secret<String>>`) used by `profile.rs`. Desktop: existing `keyring` code. Android: a placeholder that returns `KEYRING_ERROR` with a single `// AND-1 integration point` comment (Opus wires the plugin). Keep the mock-keyring tests working.
  - Clipboard (`pairing.rs`): Android placeholder likewise (`// AND-1 integration point`).
  - Dialogs: on Android replace `rfd` confirms (pairing confirm, certificate change) with `tauri-plugin-dialog` message dialogs (`blocking`/async ok-cancel). `rfd`, `rpassword`, `--save-credentials` CLI are desktop-only.
  - `hostname` fallback on Android: device name from `Build.MODEL` isn't reachable without Kotlin; use `"Android device"`.
  - File pick → **import copies** per ADR-0012 §4: `tauri-plugin-dialog` `pick_files` → for each `FilePath`, open with `tauri-plugin-fs` (content URI) and stream to `app_local_data_dir/imports/<uuid>/<sanitized name>` (reject empty/`.`/`..`/separators, cap 255 bytes), then `enqueue_file`. Bounded buffers, no `read_to_end`. Remove the import copy once the item is verified (`BackupState::Verified`); do it in the host after `run`/status (a simple sweep of imports whose item is verified is fine). Unit-test the name sanitizer and the sweep logic on Linux.
  - Restore: restore into `app_local_data_dir/restored/` (create), then ask the user with the dialog plugin's save dialog and stream the restored file to the chosen URI. Directory restore isn't needed on Android.
  - Register Android-only plugins only on Android (`#[cfg]` in the builder); capability file for the dialog/fs plugins scoped to Android and minimal. The webview must not gain fs access: call the fs/dialog plugin APIs from Rust, and don't grant `fs:*` or `dialog:*` permissions to the webview unless the Rust API requires it (document what you found).
  - CSP: keep it; on Android Tauri serves from `http(s)://tauri.localhost` — check the IPC URL works with `useHttpsScheme` and adjust CSP minimally if needed.
- **Mobile UI:** make `App.svelte`/`AddNas.svelte`/CSS usable at 360×800: single-column layout below 700px, ≥44px tap targets, safe-area insets. No new features, no redesign.
- **Build + emulator smoke:** `npm run tauri android build -- --debug --apk --target x86_64` (or `android dev`), install on an emulator with `adb`, launch, and take screenshots (`adb exec-out screencap -p`) of first run and the Add NAS screen into `target/android-smoke/` (not committed). Report what works; secrets/clipboard will show the placeholder error until AND-1 is integrated.
- **Verification:** `npm ci && npm run check`; `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --locked -p opennas-desktop`; `cargo clippy -p opennas-desktop --target x86_64-linux-android --locked -- -D warnings` (or the equivalent from `tauri android build`); the APK build; `cargo deny check`. New deps need a justification line in the commit.
- **Out of scope:** signing/AAB/release config (Opus), the plugin crate, Play listing, background backup.

## AND-3: Android review fixes (Sol High review of 96e7298..5f0af0f) (status: done 214bc20 + 0b4aedc; Opus emulator E2E)

Each fix needs a regression test where the platform allows it (Rust unit tests on Linux; Kotlin logic kept small and covered by the emulator smoke). Scope: `apps/desktop/plugins/opennas-android/**` and `apps/desktop/src-tauri/src/**`. Don't touch other crates.

1. **(High) Import must read the document, not its raw descriptor.** `tauri-plugin-fs` detaches the fd from `AssetFileDescriptor`, losing offset/length and the reliable-pipe error channel. Add a Rust-only plugin method `import_document(uri: &str, destination: &Path) -> Result<u64, Error>`: Kotlin opens `contentResolver.openAssetFileDescriptor(uri, "r")`, reads through `createInputStream()` (honours the declared start offset), stops at the declared length when it isn't `UNKNOWN_LENGTH`, fails if fewer bytes than the declared length arrive, writes with `FileOutputStream` + `fd.sync()` to `destination` (create-new; refuse if it exists), and closes the descriptor inside `use {}` so a reliable-pipe error surfaces as a failure. On any failure delete the partial destination. Kotlin must reject a destination whose canonical path isn't under `context.dataDir` canonical path. Returns bytes copied. Switch `android_files.rs` import to it and drop `tauri-plugin-fs` reads for import.
2. **(High) Export must truncate and must not report success on failure.** Add `export_document(source: &Path, uri: &str) -> Result<(), Error>`: open with mode `"wt"` (truncate), stream, `flush`, and for file-backed descriptors `fd.sync()`; on failure try `DocumentsContract.deleteDocument` only if the URI was created by this save (it was: the save picker creates or the user chose replace — on replace failure, leave it but report the error). Source path must be under `dataDir`. Rust reports success only after this returns Ok. If `tauri-plugin-fs` is then unused on Android, remove the dependency and its capability.
3. **(Medium) Keystore alias loss must not block re-pairing.** In `SecretStore.set`, if the alias is missing, the existing ciphertext is undecryptable: clear the preferences file (commit) and generate a new key, then write. `get` with a missing alias returns null (not an error) after clearing. Document this in ADR-0012? No: describe it in the plugin's lib.rs doc comment; Opus updates the ADR.
4. **(Medium) Clipboard read must not open provider streams.** Use `ClipData.Item.getText()` only (no `coerceToText`); return null for URI/intent items and for text longer than 8192 chars.
5. **(Medium) Reclaim orphaned private copies.** On session open (after the engine starts), (a) remove `restored/` staging directories entirely (no restore runs at that point), and (b) remove `imports/<uuid>/` directories that no item record references in a non-terminal or verified state (keep anything referenced by a Queued/Transferring/Uploaded/Verifying/Interrupted/Failed item; Verified is already swept). Unit-test both sweeps on Linux with a real `Store` in a tempdir.

**Verification:** `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; `cargo test --locked -p opennas-desktop -p tauri-plugin-opennas-android`; `cargo test --locked`; `cargo deny check`; `npm run check`; the debug APK build (`npm run tauri android build -- --debug --apk --target x86_64`). Opus runs the emulator smoke afterwards.

## AND-4: Release build with R8, verified on the emulator; Play screenshots and icon (status: done b1b4e84; Opus reviewed, re-verified with round-2 fixes)

Goal: a release (R8-optimized) build that provably works, so the signed AAB can go to Play Internal testing. Scope: `apps/desktop/src-tauri/gen/android/**`, `apps/desktop/plugins/opennas-android/android/**`, `apps/desktop/src-tauri/tauri.conf.json` (Android fields only), `docs/release/**`, `.gitignore` files. Don't touch Rust crates unless a release-only bug forces it (then report why).

1. **Keep rules.** The release build type enables R8 (`optimization { enable = true }`) and has never run. Check whether `proguard-tauri.pro` / `proguard-wry.pro` keep the `opennas-android` plugin class, its `@Command` methods and any `@InvokeArg` argument classes that Tauri reaches by reflection. If not, add a `consumer-rules.pro` to the plugin's Android module (`consumerProguardFiles`) with the narrowest rules that work. Don't disable R8 to make it pass.
2. **Release APK on the emulator.** Build `npm run tauri android build -- --apk --target x86_64` (release). The upload key is NOT for this: sign the unsigned release APK for local testing with a throwaway keystore you create under `target/android-release-smoke/` (`keytool` + `apksigner`; never commit it). Then repeat the AND-3 emulator end-to-end against the local companion (see PROGRESS.md "Android end-to-end emulator runs" for the exact flow: `scripts/companion-test-env.sh up`, `adb reverse`, paste-link pairing, native confirm, Keystore save, pick a random-bytes file, backup to Verified, compare SHA-256 with the NAS copy, restore + export). Check logcat for `ClassNotFoundException`/`NoSuchMethodException`/R8 issues. Synthetic credentials only; never a real NAS.
3. **Gradle warnings.** Raise Java/Kotlin JVM target from 1.8 to 17 if the build accepts it with no other change; otherwise leave it and say why.
4. **Ignore `apps/desktop/src-tauri/gen/android/.kotlin/`** (Kotlin compiler session data).
5. **Play assets** into `docs/release/play/`: 4 phone screenshots (1080×1920 or the emulator's native portrait size, PNG, synthetic data only: Add NAS screen, paired workspace with a folder, file inspector with a verified file, restore/export) taken from the release build with `adb exec-out screencap -p`, and a 512×512 32-bit PNG app icon rendered from the existing launcher artwork (same design as `apps/desktop/src-tauri/icons/icon.png`; upscale from the highest-resolution source available, e.g. the 432 px adaptive foreground over its background colour, not a blurry 128 px upscale). Keep each PNG under 1 MB. Update the Graphics line in `docs/release/google-play.md` to point at them.
6. **Docs:** add the release smoke to `PROGRESS.md` with real command results; note in `docs/release/google-play.md` any keep-rule or build caveat.

**Verification:** `npm run check`; `cargo fmt --all --check`; `cargo clippy --workspace --all-targets --locked -- -D warnings`; the debug APK build still passes; the release APK build; `apksigner verify`; `aapt2 dump badging` (package, versionCode, SDKs); the emulator E2E above with SHA-256 match. **Out of scope:** signing with the upload key and building the AAB (Opus), CI (AND-5), targetSdk 37 (TD-6), the pairing platform value (TD-7).

## AND-5: Android CI build job (status: done 79529ba; Opus reviewed; hosted run on the PR)

Scope: `.github/workflows/android.yml` (new) only, plus a line in `docs/development/` describing it. The repo is public, so GitHub-hosted `ubuntu-24.04` is free (fleet rule).

- Triggers like `rust.yml`: `push` to `main`, `pull_request` and `workflow_dispatch`, path-filtered to `apps/desktop/**`, `crates/**`, `Cargo.*`, `rust-toolchain.toml` and the workflow file. `permissions: contents: read`; `concurrency` group with `cancel-in-progress: true`; `timeout-minutes`.
- Pin every action by full commit SHA with a version comment, reusing the SHAs already in `rust.yml` where the action is the same (checkout, rust-cache, setup-node). Add `actions/setup-java` (Temurin 21, Gradle cache) pinned the same way.
- Steps: toolchain from `rust-toolchain.toml`; `rustup target add x86_64-linux-android aarch64-linux-android`; install the NDK version the repo uses locally (30.0.16248370) with the runner's `sdkmanager` if it isn't preinstalled, and export `NDK_HOME`; `npm ci` in `apps/desktop`; `cargo clippy -p opennas-desktop -p tauri-plugin-opennas-android --target aarch64-linux-android --locked -- -D warnings` (with the NDK linker env Tauri/cargo needs; report what you used); `npm run tauri android build -- --debug --apk --target x86_64`. No signing secrets, no artifact upload, no release builds.
- Validate locally with `actionlint` if available (else report it isn't) and by running the same build commands on this machine. Don't push (Opus pushes and watches the hosted run).
- **Out of scope:** making it a required check, release/AAB jobs, emulator tests in CI.

---

## REL-1: Reach NAS files from phones, and signed test builds (status: done, PR #13 awaits the owner's merge)

Design: [ADR-0013](docs/decisions/0013-mobile-file-access-and-ios-beta.md).

- **Files:** `crates/backup/src/download.rs`, `crates/mobile-bindings/src/pairing.rs`, `apps/desktop` (host, plugin, UI), `apps/ios`, `.github/workflows/{ios,ios-release,android-release}.yml`, `scripts/{archive-ios,ios-privacy-check}.sh`.
- **Invariants:** a download never overwrites a file or touches backup records. A pinned account never gets an OS-managed upload. Only the link the user confirmed can be claimed. Release keys exist only in protected environments.
- **Verification:** the commands in `AGENTS.md`, `scripts/companion-test-env.sh test` twice, hosted CI including `release-archive`, and an emulator pass over Open and Save a copy.
- **Out of scope:** QR pairing, built-in remote access, per-person permissions, streaming playback, iPhone photo backup to the companion.

---

## Upcoming (specs written by Opus after Gate A review)
- **P1-1** `opennas-core`: `RemotePath`, `ContentHash` + `StreamingHasher`, `Secret<T>`, `ErrorKind`, `Clock`/`Rng`, config validation (https-only).
- **P1-2** `opennas-storage`: schema v1, migrations, compare-and-set transitions, recovery query.
- **P1-3** `opennas-protocol`: `Transport` trait, `WebDavTransport` (TLS modes per ADR-0003), multistatus parser with limits.
- **P1-4** `opennas-backup`: planner, conflict resolution, engine executor, retry, recovery, verification, quarantine, restore, external-executor API.
- **P2-1** Gate B suite (tests/integration, tests/backup-restore, tests/security) with fault-injection proxy.
