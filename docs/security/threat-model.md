# Threat model (v0, Phase 0)

Scope: the OpenNAS client (Rust engine, Tauri desktop app, iOS app and extension) talking WebDAV over HTTPS to a user-owned NAS. Review this model at every gate.

## Assets

1. The user's original photos, videos and files (local), whose **integrity and availability** matter most.
2. Backup copies on the NAS.
3. NAS credentials (username and password or app password).
4. Backup metadata: the SQLite DB, manifests and logs. These reveal filenames, locations, timestamps and EXIF-derived data.
5. Build and release pipeline integrity.

## Trust boundaries

- App UI ↔ Rust engine (in-process; FFI/Tauri IPC boundary)
- Device ↔ network ↔ NAS
- Main iOS app ↔ PhotoKit background-upload extension ↔ Photos daemon (which persists job requests)
- Repository ↔ GitHub Actions ↔ third-party actions and crates

## Threats and mitigations

| # | Threat | Mitigation | Verified by |
| --- | --- | --- | --- |
| T1 | **Network interception / MITM** | HTTPS only. `http://` URLs are rejected at config validation. TLS is validated against OS roots, or against a user-confirmed pinned leaf-certificate SHA-256 fingerprint for self-signed NAS certs (ADR-0003). Validation is never disabled, and there is no "accept invalid certs" flag in any code path. | Unit tests on config validation; integration test that a wrong pin and an untrusted CA both fail |
| T2 | **Malicious or compromised NAS returns hostile data** | Multistatus XML is parsed with size and depth limits and no entity expansion (quick-xml has no DTD support). Server-supplied hrefs are decoded and validated into `RemotePath`, and anything outside the configured base is rejected. Content-Length is not trusted. Response bodies are size-limited except streaming downloads, which go to temp files. | Security test suite with crafted responses |
| T3 | **Path traversal** (remote hrefs, filenames from EXIF/asset names, restore targets) | `RemotePath` rejects `..`, `.`, empty segments, NUL, `\`, control characters, percent-encoded separators, and Windows reserved names and trailing dots/spaces for restore. Restore stages in a private directory within the selected root and publishes via a no-clobber hard link after checking the staged file identity. It refuses symlinks and cleans up via the open directory handle. Concurrent directory relocation by a same-user process remains outside scope. | Property tests + security fixtures |
| T4 | **Symlink attacks on local backup sources** | Desktop folder backup doesn't follow symlinks by default. Its canonical path must stay inside the selected source root. Concurrent relocation during a source read by a same-user process remains outside scope. Pre-v2 external job ID reuse is an accepted historical risk because no v1 databases were released. | Integration tests |
| T5 | **Credential leakage** | Credentials stay in the Keychain or OS credential manager. The Rust `Secret<T>` wrapper redacts `Debug` and `Display`. Credentials are never in SQLite, logs, crash reports, URLs or the iOS App Group container. A `tracing` field filter is applied. **Known risk:** PhotoKit background jobs and background URLSession persist the `Authorization` header in OS-managed storage (ADR-0005). The recommended mitigation is a NAS app-specific password. | Log-redaction unit test; grep-based CI check for credential fields in logs |
| T6 | **Data loss: overwrite** | Never overwrite: temp upload then `MOVE` with `Overwrite: F`, or `PUT` with `If-None-Match: *` (iOS). The engine never deletes local originals. A phone-side delete never propagates to the NAS. Remote objects can be deleted only if engine-owned (see the state machine's ownership rule). | Gate B tests 6, 7 (duplicates, concurrent conflicts) |
| T7 | **Data loss: false "backed up"** | Only `Verified` counts. Verification is read-after-write SHA-256 over the final path. | Gate B test 3 and corrupted-transfer test |
| T8 | **Corrupted or partial transfers** | Temp-then-MOVE (desktop). Hash verification. Quarantine our own corrupt uploads instead of deleting them. | Fault-injection proxy tests |
| T9 | **Malformed metadata** (EXIF, huge names, invalid UTF-8) | Metadata parsing is optional and bounded. Filenames are normalized to NFC with lossy-escape for invalid UTF-8. Names are capped at 255 bytes per segment. | Fuzz-style unit tests |
| T10 | **Local DB tampering / corruption** | SQLite in WAL mode, `PRAGMA integrity_check` on start, forward-only migrations in transactions. The DB is not a security boundary (same-user attacker is out of scope) but must fail safe: a corrupt DB stops backups and never marks items verified. | Unit tests |
| T11 | **Dependency / supply-chain compromise** | `Cargo.lock` committed, `cargo-deny` (advisories, licenses, sources, bans) in CI, actions pinned to commit SHAs, Dependabot, minimal dependency policy in AGENTS.md. | CI |
| T12 | **CI secret exfiltration / workflow abuse** | `permissions: contents: read` by default. No `pull_request_target`. Signing is manual-only and disabled. No secrets in ordinary CI. | Workflow review |
| T13 | **Malicious client on the same NAS share** (another device writing the same paths) | Per-device subdirectories. Conflict-safe writes. Restore verifies against the manifest hash. | Concurrent conflict test |
| T14 | **Resource exhaustion** (huge directory listings, giant files, storage full) | Streaming everywhere, bounded listing pages and response sizes, a 507 pauses the queue. | Storage exhaustion test |
| T15 | **Unsafe Rust / FFI memory bugs** | `#![forbid(unsafe_code)]` in all first-party crates except UniFFI-generated scaffolding, which is documented and audited in Phase 3. | Workspace lints |

## Out of scope (for now)

- An attacker with full control of the unlocked device or user account.
- End-to-end encryption of backups at rest on the NAS. This is a future option (ADR needed). It would break compatibility with the PhotoKit background-upload path, because that path can't transform bytes.
- Multi-user administration.

## Test environment rule

Tests use only the isolated Docker WebDAV server bound to `127.0.0.1`, a test CA generated per run, and synthetic credentials (`opennas-test`), which are not secrets. Tests must never reference real hosts.
