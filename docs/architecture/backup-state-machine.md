# Backup state machine

The state machine is the contract for every backup item, meaning one local resource (file, photo resource, Live Photo video component) going to one remote path. It is implemented in `opennas-core::state` and enforced by the storage layer, where every transition is a compare-and-set `UPDATE`.

## States

| State | Meaning | Durable facts required |
| --- | --- | --- |
| `Discovered` | Source seen; not yet hashed or planned | source id, size, mtime |
| `Queued` | Local SHA-256 known and remote path planned; waiting for a worker | + `local_sha256`, `remote_path`, `attempt` |
| `Transferring` | A worker or external job owns the transfer | + `executor` (`Engine`/`External`), `claimed_at`, `temp_path` (engine) or `external_job_id` |
| `Interrupted` | Transfer stopped for a retryable reason | + `last_error_kind`, `next_attempt_at` |
| `Uploaded` | Server acknowledged the write (2xx); **not yet trusted** | + `uploaded_at`, `etag?` |
| `Verifying` | Read-after-write verification in progress | |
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
Verifying    -> Queued         (hash mismatch on OUR upload: quarantine remote copy, re-upload, attempt += 1)
Verifying    -> Failed         (mismatch and attempt limit reached)
Failed       -> Queued         (explicit user retry only; attempt reset)
Cancelled    -> Queued         (explicit user re-enable only)
```

Every other transition is invalid and returns `StateError::InvalidTransition { from, to }`. `Verified` is terminal for that item. If the source changes later, the engine creates a new item and new version, and never rewrites a `Verified` record.

The transition table is exhaustive and tested. Every `(from, to)` pair among the 9×9 = 81 is asserted valid or invalid.

## Crash recovery (on engine start)

All of this runs in one transaction before any worker starts:

1. `Transferring` with `executor = Engine` becomes `Interrupted` (`last_error_kind = CrashRecovery`, `next_attempt_at = now`). Its temp path is recorded for cleanup. Temp files live only under `.opennas/tmp/<transfer-uuid>.part`, so deleting one can never touch user data.
2. `Transferring` with `executor = External` is left alone. Reconciliation with the OS job list decides. Jobs older than the external timeout (default 7 days) become `Interrupted`, and the plan is re-checked against the remote before any re-upload.
3. `Verifying` becomes `Uploaded`, because verification is idempotent.
4. `Queued`, `Uploaded`, `Interrupted`, `Verified`, `Failed`, `Cancelled` and `Discovered` are left unchanged.

Before re-uploading an item whose previous attempt had an **unknown outcome** (interrupted after the request was sent), the planner PROPFINDs the final path. If an object exists and its hash equals `local_sha256`, the item goes `Queued → Verifying` and the duplicate upload is avoided. If the object exists with different content, the engine treats it as a foreign object. It never deletes or overwrites it, and it picks a new conflict-suffixed name.

## Ownership rule for remote objects

The engine may DELETE or MOVE-to-quarantine only:

- its own temp objects under `.opennas/tmp/`, and
- a final-path object for which **this transfer's** MOVE/PUT returned 2xx (recorded as `owned_remote = true` in the same transaction as `→ Uploaded`).

This rule is enforced by a type in `opennas-protocol` (`OwnedRemoteObject`) that the backup crate can only construct from a durable record with `owned_remote = true` or from a temp path.

## Retry policy (deterministic)

- Error classes: `Transient` (network, timeout, 5xx except 507, 408, 429), `AuthRequired` (401), `Forbidden` (403, permanent), `StorageFull` (507 / ENOSPC), `Conflict` (412 / 409), `Integrity` (hash mismatch), `SourceChanged`, `Permanent` (anything else 4xx, malformed responses).
- Backoff for `Transient`: `min(2s × 2^attempt, 15 min)`. Jitter comes from an injectable RNG, which is the zero RNG in tests. The maximum is 8 attempts, after which the item goes to `Failed`.
- `AuthRequired` and `StorageFull` **pause the whole queue** (a queue-level `PausedReason`) instead of burning per-item attempts. Items go back to `Interrupted` with the attempt count unchanged.
- `Conflict` triggers re-planning (a new name) without counting as an attempt. It is capped at 100 suffixes, after which the item goes to `Failed`.
- Time comes from an injectable `Clock` trait so tests are deterministic.

Transient readback errors retain `Uploaded` and schedule the next verification using the same attempt budget. A cancellation token interrupts a transfer without consuming an attempt. An explicit per-item cancellation leaves any recorded temp eligible for cleanup by the sweep.
