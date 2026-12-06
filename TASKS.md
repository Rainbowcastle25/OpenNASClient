# TASKS

Actionable, self-contained tasks for GPT Sol workers. Opus writes and reviews them. Status values: `todo`, `in-progress (<agent>)`, `review`, `done`, `blocked (<reason>)`.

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

## P1-1: opennas-core domain types (status: in-progress (Sol))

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

## Upcoming (specs written by Opus after Gate A review)
- **P1-1** `opennas-core`: `RemotePath`, `ContentHash` + `StreamingHasher`, `Secret<T>`, `ErrorKind`, `Clock`/`Rng`, config validation (https-only).
- **P1-2** `opennas-storage`: schema v1, migrations, compare-and-set transitions, recovery query.
- **P1-3** `opennas-protocol`: `Transport` trait, `WebDavTransport` (TLS modes per ADR-0003), multistatus parser with limits.
- **P1-4** `opennas-backup`: planner, conflict resolution, engine executor, retry, recovery, verification, quarantine, restore, external-executor API.
- **P2-1** Gate B suite (tests/integration, tests/backup-restore, tests/security) with fault-injection proxy.
