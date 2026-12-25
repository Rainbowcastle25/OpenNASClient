# OpenNAS Client

A privacy-first, open-source client that backs up photos, videos and files to a user-owned NAS over WebDAV/HTTPS, and proves each copy arrived. Rust engine, Tauri desktop and Android app, SwiftUI iOS app, and the `opennas-companion` NAS container (pairing and WebDAV).

[ROADMAP.md](ROADMAP.md) says which platforms and features are in scope and which are deferred. Don't scaffold deferred ones. [TASKS.md](TASKS.md) holds task briefs, and [PROGRESS.md](PROGRESS.md) records gate evidence. Both are long: search for your task or gate and read only that section.

Read before changing the engine: [overview](docs/architecture/overview.md), [backup state machine](docs/architecture/backup-state-machine.md), [threat model](docs/security/threat-model.md). Don't contradict an accepted [ADR](docs/decisions/); propose one that supersedes it, and get the reviewer's approval before building on it.

## Merging and releases

Work on a feature branch and open a PR. **Merging to `main` and publishing a public release each need the owner's explicit OK.** Builds for TestFlight and Google Play internal testing don't: upload them when the work is ready to try. Workers never push.

Never bypass a phase gate. Gate B, the full integration suite passing with nothing skipped, comes before production UI. The reviewer signs off gates.

## Security and data safety

- Never disable TLS validation (`danger_accept_invalid_certs` must not appear anywhere) or allow `http://`.
- Never overwrite a remote object. Delete only engine-owned temp or quarantine objects (`OwnedRemoteObject`). Never delete local originals.
- Never store or log credentials. Wrap them in `Secret<T>`, and sanitize errors before saving or showing them.
- Validate server hrefs, XML, filenames and metadata through the typed validators (`RemotePath` and others).
- `opennas-companion` is the project's only network service: LAN-only, HTTPS-only (no HTTP listener), never given the Docker socket, and covered by the threat model (T16–T22). Client apps never expose one. Changes to its pairing or admin code get the security-level review.
- Never connect to a real NAS or ask for personal credentials. Tests use the Docker WebDAV server and the locally built companion on `127.0.0.1` with synthetic credentials.
- No custom crypto (`sha2`, `rustls`). `unsafe` is forbidden except in generated UniFFI scaffolding, which needs an ADR.

## Architecture

- `core` ← `protocol`, `storage` ← `backup` ← apps and `mobile-bindings`. `core` depends on no workspace crate, `protocol` never touches SQLite, and `storage` never touches the network. `companion` depends only on `core`, and clients never depend on it.
- Backup logic stays in Rust. Swift and TypeScript only call the engine. PhotoKit, credential storage and background scheduling stay native.
- Pass values and byte chunks across FFI, never raw credentials, file descriptors or OS handles.
- Stream large data. Never `read_to_end` a user file or an unbounded response.
- Map errors to `opennas_core::ErrorKind`, which decides retries. Inject time and randomness (`Clock`, `Rng`).
- A state machine change updates `backup-state-machine.md` and the exhaustive transition test in the same commit.
- Justify each new dependency in the commit or PR (ADR-0008).

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --locked                  # unit tests only (default members)
cargo deny check
scripts/webdav-test-env.sh up        # Docker WebDAV server on 127.0.0.1:8443
scripts/webdav-test-env.sh test      # integration tests; run for protocol, backup or test-env changes
scripts/webdav-test-env.sh down
scripts/companion-test-env.sh test   # builds the companion image and runs the Gate P pairing suite
```

If `cargo` reports no toolchain, use `mise x rust@1.100.0 -- cargo ...`.

- Never weaken, skip, `#[ignore]` or allow-fail a test to get CI green. Synchronize with explicit signals, not sleeps.
- When a gate or milestone is verified, record the actual commands and pass/fail counts in `PROGRESS.md`, never expected results. Everything else goes in the commit and PR description.
