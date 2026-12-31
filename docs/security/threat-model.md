# Threat model (v0, Phase 0)

Scope: the OpenNAS client (Rust engine, Tauri desktop app, iOS app and extension) talking WebDAV over HTTPS to a user-owned NAS, and the `opennas-companion` container on the NAS (ADR-0011), which serves WebDAV and device pairing. Review this model at every gate.

## Assets

1. The user's original photos, videos and files (local), whose **integrity and availability** matter most.
2. Backup copies on the NAS.
3. NAS credentials (username and password or app password).
4. Backup metadata: the SQLite DB, manifests and logs. These reveal filenames, locations, timestamps and EXIF-derived data.
5. Build and release pipeline integrity.
6. Companion secrets: the admin password hash, pairing tokens, device secret hashes and the TLS private key in the companion state volume.

## Trust boundaries

- App UI ↔ Rust engine (in-process; FFI/Tauri IPC boundary)
- Device ↔ network ↔ NAS
- Main iOS app ↔ PhotoKit background-upload extension ↔ Photos daemon (which persists job requests)
- Repository ↔ GitHub Actions ↔ third-party actions and crates
- LAN ↔ companion container (httpd TLS listener) ↔ companion service on container loopback ↔ NAS host volumes
- Admin browser ↔ companion admin UI (pairing links shown on screen)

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
| T12 | **CI secret exfiltration / workflow abuse** | `permissions: contents: read` by default. No `pull_request_target`. Signing runs only in the release workflows (T25). No secrets in ordinary CI. | Workflow review |
| T13 | **Malicious client on the same NAS share** (another device writing the same paths) | Per-device subdirectories. Conflict-safe writes. Restore verifies against the manifest hash. | Concurrent conflict test |
| T14 | **Resource exhaustion** (huge directory listings, giant files, storage full) | Streaming everywhere. A listing is parsed as it arrives and stops at 32 MiB, 100,000 responses or 32 levels of XML nesting, and at most 50,000 entries are kept. The app then shows what it read and says the list is incomplete. A 507 pauses the queue. | Storage exhaustion test; protocol tests at each bound |
| T15 | **Unsafe Rust / FFI memory bugs** | `#![forbid(unsafe_code)]` in all first-party crates except UniFFI-generated scaffolding, which is documented and audited in Phase 3. | Workspace lints |
| T16 | **Pairing link exposure** (shoulder-surfing, screenshots, clipboard history) | Tokens are 128-bit, single-use and expire after 5 minutes. Only a hash is stored. The payload is in the URL fragment, never sent to a server. The admin page lists paired devices with Revoke, so an unexpected device is visible. | Companion unit tests; Gate P E2E (expired, reused and wrong tokens rejected) |
| T17 | **LAN attacker against the companion admin page or claim API** | HTTPS-only listener. First-run setup window (15 minutes, first visitor). Argon2id admin password. Wrong passwords are limited to 5 per address and 20 in total per 15 minutes for browsers that never signed in, and 5 for each browser that did. A known browser holds a random cookie, stored on the NAS only as a hash. The cookie gives it its own share of attempts and is never a login. So nobody on the LAN can lock the owner's usual browser out, even when Docker NAT gives everyone one address, and an attacker gets no more guesses than before. After 10 failed claims in a minute, further failures get 429, but a valid link always works: its 128-bit, five-minute token can't be guessed at any request rate. `Secure; HttpOnly; SameSite=Strict` session cookie plus CSRF token on POSTs. Private-address source filter (best effort behind Docker NAT). **Accepted risk:** a LAN attacker can race the setup window; the owner notices because setup is already claimed and recreates the state volume. **Accepted risk:** while someone keeps guessing, a browser that never signed in before is limited together with them. Use a known browser, or restart the companion to clear the counters. | Companion unit tests; Gate P E2E |
| T18 | **Stolen device secret** | Each device has its own secret, scoped to the companion share (not a NAS account), revocable with immediate effect (htpasswd re-read per request). Stored only as a hash on the NAS and in the OS credential store on the client. **Accepted risk:** a device can read and write the whole share, which cross-device restore needs. | Gate P E2E (revoke then 401) |
| T19 | **Companion container compromise** | Runs non-root with a read-only root filesystem and `cap_drop: ALL`. Only the data and state volumes are mounted. Never mounts the Docker socket. httpd and the companion service run as unprivileged users. | Compose and Dockerfile review; CI image build |
| T20 | **Companion reachable from the internet** | LAN-only by default: no UPnP or NAT-PMP, docs warn against port forwarding, and the admin and pair routes reject non-private client addresses. | Docs; companion unit tests for the address filter |
| T21 | **Companion image supply chain** | The base image is pinned by digest. The Rust binary is built from the locked workspace with cargo-deny. Publishing (GHCR, signatures and SBOM) is a later phase and needs the owner's OK. | CI |
| T22 | **Pin substitution via a forged link** (attacker gets the user to paste a link pointing at their own server) | The link only pairs with the server it names. An attacker's server would receive backups only if the user pastes an attacker's link. The desktop shows the NAS name, address and fingerprint prefix and asks for confirmation before saving. | Desktop review; P4-3 tests |
| T23 | **Downloaded NAS files on the phone** (Open and Save a copy, ADR-0013) | Rust validates hrefs against the collection, refuses `.opennas` and collections, and publishes only complete downloads without overwriting. Rust or Swift picks every local path; the webview supplies none. Staged and opened copies live in private storage and are removed on failure, on the next open and at startup. Android shares one file through a non-exported `FileProvider` limited to `cache/opened/`, with a read-only grant. **Accepted risk:** the app the user opens a file with can keep a copy. | Rust unit tests; Gate P E2E; emulator run |
| T24 | **iOS pairing secret and pin** | Swift generates the secret with the system RNG and keeps it in the Keychain (this device only). Rust never returns it. A claim is possible only through the single-use object from the inspection the user confirmed. The pin is stored with the account and applied to every Rust connection. OS-managed uploads can't check the pin, so Rust refuses to plan or submit them for a pinned account, and Swift never starts them. | Rust and Swift unit tests; Gate P E2E |
| T25 | **Signing keys in CI** (`ios-beta`, `android-beta`) | The keys live in GitHub environments limited to `main` and `v*` tags. Release jobs use no caches and no pull request trigger, and write each key to the runner's temp directory only for the steps that need it. | Workflow review |
| T26 | **Waiting files sent to another NAS after a new link** (ADR-0014) | Files waiting under an earlier link move only to an account pinned to the same certificate, whose key the server proves it holds. If only the companion ID matches, which anyone on the network can read and repeat, the user must choose **Upload here** in a native dialog. Dismissing it is not an answer. Without that choice, such an account can only stop a file from moving. It never causes an upload, and never the removal of a private copy. Different IDs, unknown IDs with another certificate and manual accounts never match. The old login is never sent to the new server. | Rust unit tests; Gate P E2E (revoke, link again, upload) |

## Out of scope (for now)

- An attacker with full control of the unlocked device or user account.
- End-to-end encryption of backups at rest on the NAS. This is a future option (ADR needed). It would break compatibility with the PhotoKit background-upload path, because that path can't transform bytes.
- Multi-user administration.

## Test environment rule

Tests use only the isolated Docker WebDAV server and the locally built companion container, both bound to `127.0.0.1`, a test CA generated per run, and synthetic credentials (`opennas-test`), which are not secrets. Tests must never reference real hosts.
