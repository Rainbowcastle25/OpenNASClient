# Backup state machine

The state machine is the contract for every backup item, meaning one local resource (file, photo resource, Live Photo video component) going to one remote path. It is implemented in `opennas-core::state` and enforced by the storage layer, where every transition is a compare-and-set `UPDATE`.

## States

| State | Meaning | Durable facts required |
| --- | --- | --- |
| `Discovered` | Source seen; not yet hashed or planned | source id, size, mtime |
| `Queued` | Local SHA-256 known and remote path planned; waiting for a worker | + `local_sha256`, `remote_path`, `attempt` |
| `Transferring` | A worker or external job owns the transfer | + `executor` (`Engine`/`External`), `claim_generation`, `claimed_at`, `temp_path` (engine) or `external_job_id` and the submission flag |
| `Interrupted` | Transfer stopped for a retryable reason | + `last_error_kind`, `next_attempt_at` |
| `Uploaded` | Server acknowledged the write (2xx); **not yet trusted** | + `uploaded_at`, optional strong `final_etag` |
| `Verifying` | Read-after-write verification in progress | + `claim_generation` |
| `Verified` | Remote bytes hashed and equal to `local_sha256`. **The only "backed up" state** | + `verified_at`, `verified_sha256` |
| `Failed` | Permanent failure, or retries exhausted; needs user action | + `last_error_kind`, `last_error_message` (sanitized) |
| `Cancelled` | User cancelled; never retried automatically | |

UI rule: only `Verified` may be shown as "Backed up". `Uploaded` and `Verifying` are shown as "Verifying".

After a run, the app says how many files have no verified backup (`Engine::unfinished`). `Failed` and `Interrupted` items, and uploads whose verification hit an error, also count as alerts. Two kinds of `Failed` item don't count, because something newer covers them: a version the user has since edited, and an Android private copy that another copy of the same file stands in for.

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
Cancelled    -> Queued         (explicit user re-enable only; attempt reset)
```

A user retry is one of these, and each needs any leftover temp object deleted first:

- `Engine::retry_failed`, which the apps call when the user starts a backup run. It queues every `Failed` item, except those with a pending source rescan and old versions a rescan has already replaced. Automatic and background passes never call it. On Android, where each pick of a file is its own private copy, it retries one copy and leaves the others while that one is in progress or once it is verified. A backup verified before a copy was picked never stands in for it, because the NAS file may have been deleted since. The comparison uses the phone's clock, so a clock that ran fast during the older backup can defeat it. The user's original file is never touched either way.
- Adding the same file version again. A picked file also re-enables a `Cancelled` item. A photo library scan doesn't, because it passes over every photo.

Adding a file whose backup is `Verified` asks the NAS whether the copy is still there:

- The NAS says "not found": someone deleted it, and the user wants it back. The engine records a **new item** for the same file version and queues it. The old item stays `Verified`. It also keeps its remote path, so the new copy gets a conflict suffix such as `photo (2).jpg`.
- The copy is there, something else has its name, or the NAS can't be reached or refuses to answer: nothing is queued. The app says which of these it was.

Only this explicit step does that. A rescan of a changed file, a photo library scan, `retry_failed` and a backup run never look for deleted backups, so a file someone deleted on purpose stays deleted.

Every other transition is invalid and returns `StateError::InvalidTransition { from, to }`. `Verified` is terminal for that item. If the source changes later, or its backup was deleted and the user adds the file again, the engine creates a new item and never rewrites a `Verified` record.

The transition table is exhaustive and tested. Every `(from, to)` pair among the 9×9 = 81 is asserted valid or invalid.

## Crash recovery (on engine start)

`Engine::start` acquires an exclusive OS advisory lock on `<db-path>.engine.lock` before recovery. The lock is held until the engine drops or the process exits. A competing engine gets `BackupError::EngineBusy`. The SQLite owner ID and engine generation record the acquisition. Every claim into `Transferring` or `Verifying` increments the item's claim generation. Worker transactions check engine ownership, the previous state and the claim generation, including when cancelling. External outcome reporting checks the submitted OS job ID and claim generation in its own transaction and can run without the engine lock. [ADR-0009 Amendment 1](../decisions/0009-remote-ownership-and-engine-lease.md#amendment-1-2026-12-06-after-review-round-2)

Recovery resets the active states in one transaction:

1. Engine `Transferring` items become `Interrupted` with `CrashRecovery` and an immediate retry. Recovery reports their temp paths for cleanup. Failed temp deletes leave the references in place and schedule per-item cleanup with backoff.
2. External `Transferring` items start as planned. Before handing a request to the OS, the executor records its submission and calls `mark_submitted`. The conditional write refuses a paused, expired, superseded or already submitted claim. Only submitted claims appear in the OS reconciliation snapshot. Releasing or expiring an unsubmitted plan moves it through `Interrupted` to `Queued` in one transaction without charging an attempt. Submitted jobs expire seven days after submission. Missing-job reconciliation interrupts only submitted jobs whose job ID and generation match the snapshot taken before querying the OS.
3. `Verifying` becomes `Uploaded` while preserving any quarantine intent and its charged attempt.
4. All other states remain as stored. Startup and scheduler passes process source rescans whose persisted due time has arrived. A new hash gets a fresh queued version. A historical failed version with the same hash is refreshed and re-queued atomically. An existing verified, queued or in-flight version settles the obligation. A cancelled version retains its state and the obligation stays pending.

The engine records final-write intent before a MOVE. If the outcome is unknown, it stats and hashes the destination before failing an exhausted attempt or planning another upload. A match takes the unowned verify route and moves any outstanding temp cleanup into a separate obligation with its own backoff. A different object remains in place. A retry that still has an attempt available moves to a conflict suffix.

## Ownership rule for remote objects

- The engine deletes only canonical UUID temp files in its own `.opennas/tmp/<device-id>/` directory. A sweep skips paths referenced by active transfers and pending cleanup in that store. Temp paths from schema v2 lack a device namespace and stay untouched. DELETE carries `If-Match` whenever a strong temp validator is known.
- A successful final write records `owned_remote`. After an engine MOVE, an immediate PROPFIND supplies a strong `final_etag` when available. For external writes, only the strong ETag reported from the original PUT response can supply `final_etag`. Quarantine requires a no-overwrite MOVE with that stored ETag in `If-Match`.
- Before a quarantine MOVE, the engine persists the intended destination and increments the integrity attempt. Retrying a lost response uses the same intent and charge. When the source is absent, the engine checks the intended quarantine path to settle the previous MOVE without issuing another.
- The retained quarantine path and expected local SHA-256 survive requeue, failure and verification. A later quarantine can supersede the retained path after its bytes match the expected hash. An item restore from quarantine also verifies the streamed bytes before publishing. The restore leaves the `Verified` count unchanged.
- If the write validator is missing or the quarantine MOVE gets 412, the object stays in place. The item records `orphaned_corrupt_path` and charges an integrity attempt if the mismatch has yet to be charged. It re-plans with a suffix while the attempt budget allows. The final charged attempt ends in `Failed(Integrity)`. Unowned verification candidates never qualify for quarantine.

## Moving to a new link

Linking a device to its companion again creates a new account and database. `Engine::carry_over` queues the files that earlier accounts on that same companion still had waiting: every local-file item that isn't `Verified` or `Cancelled`. It is a new `Discovered -> Queued` item in the new database with the same item ID, hash and remote path, and a fresh set of attempts. The old database's items keep their states. An item that is already in the new database is skipped. So is one that was verified or cancelled under any earlier account that names this companion, even one the user hasn't confirmed or has declined: such an account can stop a move but never cause one. A verified or cancelled record stops only the item with its ID, or one for the same file version created before the record was settled, so a file the user added again later still moves. A version that was replaced under an earlier account because the file changed doesn't move either. All of these checks treat every record of one file version as the same file, however often it was added again. Of several failed private copies of one file only one moves, after any copy that is still waiting. Repeating or interrupting this never uploads a file twice. [ADR-0014](../decisions/0014-carry-waiting-files-to-a-new-link.md) says which accounts count as the same companion.

## Retry policy (deterministic)

- Error classes: `Transient` (network, timeout, 5xx except 507, 408, 429), `AuthRequired` (401), `Forbidden` (403, permanent), `StorageFull` (507 / ENOSPC), `Conflict` (412 / 409), `Integrity` (hash mismatch), `SourceChanged`, `Permanent` (anything else 4xx, malformed responses).
- Backoff for `Transient`: `min(2s × 2^attempt, 15 min)`. Jitter comes from an injectable RNG, which is the zero RNG in tests. The maximum is 8 attempts, after which the item goes to `Failed`.
- `AuthRequired` and `StorageFull` **pause the whole queue** (a queue-level `PausedReason`) instead of burning per-item attempts. Interrupted uploads keep the same attempt count. Their owned temp cleanup still runs, including retries with backoff while paused.
- `Conflict` triggers re-planning (a new name) without counting as an attempt. It is capped at 100 suffixes, after which the item goes to `Failed`. Planning a new item never runs out of names: after 100 suffixes it uses the original stem plus a short digest of the source and content, because iOS gives the extra files of every edited photo the same name. A retried or rescanned item that finds every name taken, or that failed with `Conflict`, moves to such a name too, and later suffixes count from it.
- The first source-change rescan is due immediately. Repeated source changes back off across versions of the same source using the retry policy. The replacement version inherits the rescan failure count until it verifies.
- Time comes from an injectable `Clock` trait so tests are deterministic.

Transient readback errors retain `Uploaded` and schedule the next verification using the same attempt budget. A cancellation token interrupts a transfer without consuming an attempt. An explicit per-item cancellation leaves any recorded temp scheduled for cleanup.
