# Backup state machine

The state machine is the contract for every backup item, meaning one local resource (file, photo resource, Live Photo video component) going to one remote path. It is implemented in `opennas-core::state` and enforced by the storage layer, where every transition is a compare-and-set `UPDATE`.

## States

| State | Meaning | Durable facts required |
| --- | --- | --- |
| `Discovered` | Source seen; not yet hashed or planned | source id, size, mtime |
| `Queued` | Local SHA-256 known and remote path planned; waiting for a worker | + `local_sha256`, `remote_path`, `attempt` |
| `Transferring` | A worker or external job owns the transfer | + `executor` (`Engine`/`External`), `claim_generation`, `claimed_at`, `temp_path` (engine) or `external_job_id` |
| `Interrupted` | Transfer stopped for a retryable reason | + `last_error_kind`, `next_attempt_at` |
| `Uploaded` | Server acknowledged the write (2xx); **not yet trusted** | + `uploaded_at`, optional strong `final_etag` |
| `Verifying` | Read-after-write verification in progress | + `claim_generation` |
| `Verified` | Remote bytes hashed and equal to `local_sha256`. **The only "backed up" state** | + `verified_at`, `verified_sha256` |
| `Failed` | Permanent failure, or retries exhausted; needs user action | + `last_error_kind`, `last_error_message` (sanitized) |
| `Cancelled` | User cancelled; never retried automatically | |

UI rule: only `Verified` may be shown as "Backed up". `Uploaded` and `Verifying` are shown as "Verifying".

## Valid transitions

```text
Discovered   -> Queued         (hashed + planned)
Discovered   -> Failed         (source unreadable / vanished — permanent)
Discovered   -> Cancelled
Queued       -> Transferring   (claimed by worker or external job)
Queued       -> Verifying      (identical-candidate found remotely: verify instead of upload)
Queued       -> Cancelled
Transferring -> Uploaded       (2xx from final write / MOVE)
Transferring -> Interrupted    (transient error, cancellation-for-retry, crash recovery [Engine only])
Transferring -> Failed         (permanent error, e.g. source changed during upload, 403)
Transferring -> Cancelled      (user cancel; temp cleanup scheduled)
Interrupted  -> Queued         (backoff elapsed; re-plan, attempt += 1)
Interrupted  -> Failed         (attempt limit reached)
Interrupted  -> Cancelled
Uploaded     -> Verifying
Verifying    -> Verified       (hash match)
Verifying    -> Uploaded       (transient error during verification; retry verify later)
Verifying    -> Queued         (hash mismatch: settle any quarantine intent and re-plan the upload)
Verifying    -> Failed         (mismatch and attempt limit reached)
Failed       -> Queued         (explicit user retry or rescan obligation; attempt reset)
Cancelled    -> Queued         (explicit user re-enable only)
```

Every other transition is invalid and returns `StateError::InvalidTransition { from, to }`. `Verified` is terminal for that item. If the source changes later, the engine creates a new item and new version, and never rewrites a `Verified` record.

The transition table is exhaustive and tested. Every `(from, to)` pair among the 9×9 = 81 is asserted valid or invalid.

## Crash recovery (on engine start)

`Engine::start` takes the SQLite engine lease and runs recovery before any worker starts. A heartbeat updates the lease every 30 seconds using the injected clock. A heartbeat older than two minutes permits another engine to take the lease and advance its generation. Every claim into `Transferring` or `Verifying` increments the item's claim generation. Transitions by a worker compare the item, previous state and claim generation. External outcomes also compare the OS job ID.

Recovery resets the active states in one transaction:

1. Engine `Transferring` items become `Interrupted` with `CrashRecovery` and an immediate retry. Recovery reports their temp paths for cleanup. Failed temp deletes leave the references in place and schedule per-item cleanup with backoff.
2. External `Transferring` items stay active unless older than the seven-day timeout. Each scheduler pass expires timed-out jobs. Reconciliation against an OS job list also expires missing jobs. Both operations preserve job ID and generation through the transition to `Interrupted`.
3. `Verifying` becomes `Uploaded` while preserving any quarantine intent and its charged attempt.
4. All other states remain as stored. Startup and scheduler passes process pending source rescans. A changed hash gets a fresh version. An unchanged hash refreshes size and mtime and moves the same failed item back to `Queued`.

The engine records final-write intent before a MOVE. If the outcome is unknown, it stats and hashes the destination before failing an exhausted attempt or planning another upload. A match takes the unowned verify route. A different object remains in place. A retry that still has an attempt available moves to a conflict suffix.

## Ownership rule for remote objects

- The engine deletes only canonical UUID temp files in its own `.opennas/tmp/<device-id>/` directory. A sweep skips paths referenced by active transfers and pending cleanup in that store. Temp paths from schema v2 lack a device namespace and stay untouched.
- A successful final MOVE or external 2xx records `owned_remote` and triggers an immediate PROPFIND for a strong `final_etag`. A final object is eligible for quarantine only through a no-overwrite MOVE with that stored ETag in `If-Match`.
- Before a quarantine MOVE, the engine persists the intended destination and increments the integrity attempt. Retrying a lost response uses the same intent and charge. An absent source can settle the previous MOVE without issuing another.
- If the write validator is missing or the quarantine MOVE gets 412, the object stays in place. The item records `orphaned_corrupt_path` and re-plans with a suffix when it has attempts left. Unowned verification candidates never qualify for quarantine.

## Retry policy (deterministic)

- Error classes: `Transient` (network, timeout, 5xx except 507, 408, 429), `AuthRequired` (401), `Forbidden` (403, permanent), `StorageFull` (507 / ENOSPC), `Conflict` (412 / 409), `Integrity` (hash mismatch), `SourceChanged`, `Permanent` (anything else 4xx, malformed responses).
- Backoff for `Transient`: `min(2s × 2^attempt, 15 min)`. Jitter comes from an injectable RNG, which is the zero RNG in tests. The maximum is 8 attempts, after which the item goes to `Failed`.
- `AuthRequired` and `StorageFull` **pause the whole queue** (a queue-level `PausedReason`) instead of burning per-item attempts. Items go back to `Interrupted` with the attempt count unchanged.
- `Conflict` triggers re-planning (a new name) without counting as an attempt. It is capped at 100 suffixes, after which the item goes to `Failed`.
- Time comes from an injectable `Clock` trait so tests are deterministic.

Transient readback errors retain `Uploaded` and schedule the next verification using the same attempt budget. A cancellation token interrupts a transfer without consuming an attempt. An explicit per-item cancellation leaves any recorded temp scheduled for cleanup.
