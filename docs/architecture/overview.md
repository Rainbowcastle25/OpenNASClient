# Architecture overview

Provisional name: **OpenNAS Client** (crate prefix `opennas-`).

## Goals

The client backs up photos and videos from iOS/iPadOS and desktop machines to a NAS the user owns, using standard WebDAV over HTTPS. It also offers file browsing and restore. It has no vendor lock-in, no telemetry and no mandatory cloud. The first test target is a UGREEN NAS, but the client only relies on behaviour that any standards-compliant WebDAV server provides.

## Layers

```text
┌──────────────────────────┐   ┌──────────────────────────────┐
│ apps/desktop (Tauri 2)   │   │ apps/ios (SwiftUI)           │
│ Svelte 5 + TS strict UI  │   │ PhotoKit, Keychain, BG tasks │
│ OS credential manager    │   │ URLSession / PhotoKit upload │
└───────────┬──────────────┘   └──────────────┬───────────────┘
            │ Tauri commands (Rust)           │ UniFFI (Swift)
            │                                 │
            │          crates/mobile-bindings ┘  (Phase 3)
            ▼                ▼
      ┌──────────────────────────────────────────┐
      │ crates/backup  (opennas-backup)          │
      │ coordinator, queue, retry, recovery,     │
      │ verification, restore, external-executor │
      │ reconciliation                           │
      └──────┬──────────────────────┬────────────┘
             ▼                      ▼
┌───────────────────────┐  ┌────────────────────────┐
│ crates/protocol       │  │ crates/storage         │
│ Transport trait,      │  │ SQLite (rusqlite),     │
│ WebDAV client (HTTPS) │  │ migrations, durable    │
│                       │  │ transfer records       │
└──────────┬────────────┘  └──────────┬─────────────┘
           ▼                          ▼
      ┌──────────────────────────────────────────┐
      │ crates/core (opennas-core)               │
      │ domain types, state machine, errors,     │
      │ RemotePath validation, hashing, config   │
      └──────────────────────────────────────────┘
```

Dependencies only point downward. `core` depends on no other workspace crate. `protocol` and `storage` depend only on `core`. `backup` depends on all three. The app shells and `mobile-bindings` depend on `backup` (and `core` types).

## Crate responsibilities

| Crate | Owns | Must not |
| --- | --- | --- |
| `opennas-core` | `BackupState` + transition table, `TransferId`, `ContentHash` (SHA-256), streaming hasher, `RemotePath` (validated, normalized, traversal-free), `LocalSource` descriptors, error taxonomy (`ErrorKind`: transient / permanent / auth / storage-full / conflict / integrity), config types | do I/O beyond hashing a `Read`/`AsyncRead` |
| `opennas-protocol` | `Transport` trait; `WebDavTransport` (reqwest + rustls): PROPFIND, MKCOL, streaming PUT/GET, MOVE with `Overwrite: F`, DELETE (temp/quarantine only, enforced by type), conditional headers, multistatus XML parsing with size limits, TLS trust config (OS roots + optional pinned leaf fingerprint) | persist state; know about backup policy |
| `opennas-storage` | SQLite schema + forward-only migrations, transactional state transitions (`UPDATE ... WHERE state = ?` compare-and-set), queries for queue/recovery/reporting, backup manifest records | talk to the network |
| `opennas-backup` | backup coordinator, deterministic retry/backoff, cancellation, crash recovery, conflict resolution, read-after-write verification, restore, reconciliation API for externally executed transfers (iOS) | contain UI or OS-specific code |
| `mobile-bindings` (Phase 3) | UniFFI facade: narrow, value-typed API; no raw credentials or file handles cross FFI | duplicate business logic |

## Companion pairing

`opennas-core::pairing` owns the v1 link format, wire types and version compatibility rules shared by native clients and the NAS companion. The companion validates each decoded `ClaimRequest` before consuming a token. The native client calls `opennas-protocol::pair::fetch_info` to verify the companion identity and protocol version over pinned TLS, then checks software compatibility before calling `claim` with the same link.

The device generates its credential in Rust. A successful claim supplies the WebDAV username and same-origin collection configuration for the OS credential profile. See [ADR-0011](../decisions/0011-nas-companion-pairing.md) for the companion service and trust model.

## Execution models

The engine supports two transfer executors for the same durable state machine.

1. **Engine executor (desktop, iOS foreground):** Rust reads the local file through a streaming reader, uploads it via `Transport`, verifies it and records each state transition.
2. **External executor (iOS background).** Rust plans the destination and expected SHA-256. Swift journals the plan, asks Rust to mark that generation submitted, then hands the conditional PUT to PhotoKit or background URLSession. An unsubmitted plan can return to the queue without an attempt. Swift journals terminal callbacks, and Rust checks the submitted generation before applying them. An ambiguous outcome triggers stat and hash readback at the planned path. A byte match qualifies for verification without ownership. Submitted jobs remain active across restarts until completion, OS reconciliation, or timeout.

See [backup-state-machine.md](backup-state-machine.md) for states and recovery, and [ADR-0002](../decisions/0002-webdav-safe-write-protocol.md) for the write protocol.

## Remote layout

```text
<user-configured base>/                     e.g. /dav/OpenNAS
  <device-label>-<device-id-short>/
    Photos/YYYY/MM/<original filename>      human-readable, conflict-suffixed
    Files/<mirrored relative path>          desktop folder backups
  .opennas/
    tmp/<device-id>/<transfer-uuid>.part                engine-owned temp uploads
    quarantine/<transfer-uuid>-<name>       our own uploads that failed verification
    manifests/<device-id>/<timestamp>.json  exported backup manifests (Phase 2)
```

Filenames are preserved where possible. When a name collides with an existing remote object whose content differs, the engine picks `name (2).ext`, `name (3).ext`, and so on, and records the chosen name durably *before* uploading. It never overwrites a remote object it did not create in the current transfer.

## Concurrency model

- SQLite is accessed through `rusqlite` on a dedicated blocking thread/connection pool (WAL mode, `synchronous=FULL` for state tables). Worker state changes compare the expected state and claim generation in one transaction. An OS advisory lock held by the engine gives recovery and scheduling one coordinator per store. External completion reporting uses a job-scoped SQLite transaction under [ADR-0009 Amendment 1](../decisions/0009-remote-ownership-and-engine-lease.md#amendment-1-2026-12-06-after-review-round-2).
- Network I/O runs on Tokio. The scheduler claims and drains bounded batches (default 2, max 8).
- Cancellation uses `tokio_util::sync::CancellationToken`. A cancelled transfer becomes `Interrupted` (retryable) or `Cancelled` (user intent). It is never left in `Transferring`.

## What lives in native layers

- Credentials: Apple Keychain (iOS) and Windows Credential Manager or Secret Service (Linux, via the `keyring` crate in the Tauri host process). The engine receives a `Credentials` value only for the duration of a session object and never persists it. Logs redact it via a `Secret<T>` wrapper whose `Debug` prints `***`.
- Photo library enumeration (PhotoKit), permissions, notifications, background scheduling (`BGProcessingTask`, background `URLSession`, PhotoKit background upload extension).
