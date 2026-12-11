# AGENTS.md: OpenNAS Client

Read this first. These rules apply to every agent working in this repo: Opus orchestrator, GPT Sol workers and reviewers.

## Objective
Build a privacy-first, open-source NAS client that does verifiable photo, video and file backup to a user-owned NAS over WebDAV/HTTPS. Initial targets are Linux and Windows (Tauri 2), iOS/iPadOS (SwiftUI), Android (the Tauri app, ADR-0012), and the `opennas-companion` NAS container (pairing + Apache WebDAV, ADR-0011). Native Android (Kotlin) and background photo backup on Android, macOS packaging, SMB/SFTP, a custom file API and AI features are **deferred**. Do not scaffold them.

## Required reading
- `docs/architecture/overview.md`: layers, crate responsibilities, executors
- `docs/architecture/backup-state-machine.md`: states, transitions, recovery, ownership rule
- `docs/security/threat-model.md`
- `docs/decisions/`: the ADRs. Don't contradict an Accepted ADR. Propose a superseding ADR instead.
- `TASKS.md` (your task brief), `PROGRESS.md`, `ROADMAP.md`

## Phase gates (never bypass)
Phase 0 → **Gate A** (Rust infra) → Phase 1–2 engine → **Gate B** (full integration suite 100% green, no ignored/skipped tests) → Phase 3 platform apps → **Gate C** → Phase 4 companion + pairing → **Gate P** (pairing E2E green) → Gate D (physical device and real NAS, post-finals). No production UI before Gate B passes.

## Architecture boundaries
- Dependency direction: `core` ← `protocol`, `storage` ← `backup` ← apps / `mobile-bindings`. `core` has no workspace deps. `protocol` never touches SQLite. `storage` never touches the network. `companion` (the NAS service) depends only on `core`; clients never depend on `companion`.
- No backup business logic in Swift or TypeScript. UIs call engine APIs.
- Never pass raw credentials, file descriptors or OS handles across FFI. Pass values and byte chunks.
- Everything in the platform layer stays native: PhotoKit, Keychain/credential manager, background scheduling.

## Security rules (non-negotiable)
- Never disable TLS validation (`danger_accept_invalid_certs` must not appear anywhere). Never allow `http://`.
- Never store or log credentials. Wrap them in `Secret<T>`. Sanitize errors before persisting them or showing them in the UI.
- Never overwrite remote objects. Never delete anything except engine-owned temp or quarantine objects (`OwnedRemoteObject`). Never delete local originals.
- Validate all untrusted input (server hrefs, XML, filenames, metadata) via typed validators (`RemotePath`, etc.).
- `unsafe_code = "forbid"`. The only exception is generated UniFFI scaffolding, which needs an ADR.
- Client apps never expose network services. `opennas-companion` is the project's only network service: LAN-only, HTTPS-only (no HTTP listener), never given the Docker socket, and covered by the threat model (T16–T22). Its pairing and admin code is security-sensitive (Sol High review).
- Never connect to a real NAS or request personal credentials. Tests use the Docker WebDAV server and the locally built companion on `127.0.0.1` with synthetic credentials only.
- No custom crypto. SHA-256 comes from `sha2`. TLS comes from `rustls`.

## Coding conventions
- Rust 2024 edition, toolchain from `rust-toolchain.toml`. `cargo fmt` is the standard. `cargo clippy --workspace --all-targets -- -D warnings` must be clean.
- Errors: `thiserror` enums per crate, mapped to `opennas_core::ErrorKind` for retry classification. No `unwrap()`/`expect()` in non-test code unless an invariant is proved in a comment.
- Logging: `tracing` with structured fields. No `println!` in library code.
- Small modules, explicit types, no speculative abstraction. Traits only at real seams: `Transport`, `Clock`, `Rng`, the source reader.
- Stream large data. Never `read_to_end` a user file or response body except bounded metadata responses.
- Time and randomness are injected (`Clock`, `Rng`) so tests are deterministic.
- New dependencies need a justification line in the commit or PR (see ADR-0008).

## Testing conventions
- Unit tests live beside the code. Integration tests live in `tests/integration` (crate `opennas-integration-tests`, not a default member) and need the Docker server: `scripts/webdav-test-env.sh up`.
- Tests are deterministic. No sleeps for synchronization (use explicit signals). No network beyond 127.0.0.1.
- Never weaken, skip, `#[ignore]` or `allow-failure` a test to make CI green. Never fabricate results. Report actual command output.
- Bug fixes come with regression tests.

## Commands
```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked                      # default members (unit tests)
cargo deny check                         # advisories, licenses, sources, bans
scripts/webdav-test-env.sh up            # start isolated WebDAV (127.0.0.1:8443)
scripts/webdav-test-env.sh test          # run integration tests against it
scripts/webdav-test-env.sh down
scripts/companion-test-env.sh test       # build the companion image and run the Gate P pairing suite (127.0.0.1)
```
If `cargo` complains about no toolchain (mise shims), run it via `mise x rust@1.100.0 -- cargo ...`.

## Definition of done (per task)
1. Implements the task spec in `TASKS.md` exactly, or documents deviations with reasons.
2. fmt, clippy, unit tests and cargo-deny pass locally. Integration tests pass if the task touches protocol, backup or the test env.
3. Docs updated (ADRs, architecture, or `docs/development/`) where behaviour or decisions changed.
4. `PROGRESS.md` updated with the **actual** commands run and their results (pass/fail counts).
5. Small, descriptive commits on the task branch. Commit messages end with the attribution line the harness provides.

## Multi-agent workflow (T3 Code: Opus orchestrator + GPT Sol)
- **Opus** owns architecture, ADRs, the threat model, task specs in `TASKS.md`, reviews and gate sign-off. It codes directly only for hard architectural pieces or when Sol is blocked after 2 attempts.
- **GPT Sol** implements tasks from `TASKS.md`, runs every check, and reports real outputs.
- **Handoff protocol:**
  1. Opus writes a task in `TASKS.md` with id, scope, files, interfaces, invariants, verification commands and out-of-scope items.
  2. Opus delegates it (T3 `delegate_task`, Codex `gpt-6.2-sol`). The brief points at the task id. It doesn't restate it.
  3. Sol works on the current branch, commits, and ends with a report: files changed, commands run with pass/fail output, deviations, open questions.
  4. Opus reviews the diff with fresh eyes (state transitions, races, data loss, auth/path security, recovery, complexity) and sends verified findings back as a new task. Each fix needs a regression test.
  5. Opus marks the task done in `TASKS.md` and records the gate status in `PROGRESS.md`.
- **Codex worker rules:** don't put `rm` in shell commands (use `git rm`, `cargo clean`, or tell Opus). Don't start your own sub-delegates. Don't push to any remote. Don't edit `AGENTS.md`, ADRs or the threat model without an explicit task.
- Only one worker touches a given crate at a time. Run at most two workers concurrently.

## Modifying architecture
Write or supersede an ADR first, and get Opus review before implementing. Changes to the state machine need an updated `backup-state-machine.md` and an updated exhaustive transition test in the same commit.

## Git and remote
Work on feature branches. Since 2026-12-06 the owner has authorized Opus to push feature branches and open PRs so that hosted CI runs. **Merging to `main` and publishing releases still need the owner's explicit OK.** Workers (Sol) never push.
