# ADR-0009: Remote ownership proof, engine lease, and claim generations

Status: Accepted (2026-12-06). It follows from the P1-4 adversarial review (findings 1–3).

## Context
The `owned_remote` flag alone isn't proof that the object now at a final path is the one we wrote. Another device or client can replace it before we verify it. Several devices share one WebDAV base, each with its own SQLite store. On iOS, the app and the extension share one store. A stale worker or process must never be able to commit against a newer claim.

## Decision
1. **Quarantine needs a write validator.** Right after a successful final MOVE (or an external 2xx), the engine does a PROPFIND on the final path and records its ETag as `final_etag`, but only if the ETag is strong. Quarantine is allowed only as a `MOVE` with `If-Match: <final_etag>`. If there's no strong `final_etag`, or the server reports a precondition failure, the engine **leaves the object where it is**. It re-plans the upload to a new suffixed name and records the corrupt object as `orphaned_corrupt_path` on the item so the UI can show it. The object is never moved or deleted.
2. **Temp files are scoped by device.** Temp objects live at `.opennas/tmp/<device-id>/<transfer-uuid>.part`. `sweep_temp` lists and deletes only inside its own `<device-id>` directory, and only UUIDs not referenced by a live item in its store. `device_id` is a UUID generated once per store and saved in it (the `store_identity` table).
3. **Engine lease.** One row in `engine_lease(owner_id, generation, heartbeat_at)`. `Engine::start` takes the lease if it's free or expired (heartbeat older than 2 minutes) and increments `generation`. Recovery runs only while holding the lease, and the holder renews it every 30 s. A non-holder (for example the iOS extension) may only call `report_external_outcome`, which is job-id scoped.
4. **Claim generation fences writes.** `items.claim_generation INTEGER` goes up by one on every `→ Transferring` and `→ Verifying` claim. Every worker transition out of `Transferring` or `Verifying` carries the expected `claim_generation` in its compare-and-set. A stale worker gets `Conflict` and abandons its result. External callbacks match `(external_job_id, claim_generation)`.

## Consequences
- Servers that don't give strong ETags (some do) never auto-quarantine. Corrupt uploads stay visible at their original path and are flagged in the UI. That is safe by default: nothing is lost, the user just sees some clutter.
- Schema v3 migration. No released databases exist yet, so v2 → v3 doesn't need a data migration beyond adding the new columns and tables.

## Residual risk (accepted 2026-12-06)
For engine-executed writes, the validator comes from a PROPFIND made *after* the MOVE. A foreign replacement that lands inside that sub-second window would be recorded as ours. Getting rid of the window would need the write response to return a validator, which WebDAV doesn't guarantee. If it happens, the worst case is that the foreign object is moved into `.opennas/quarantine/`. It is never deleted. Revisit if a target server returns an ETag on the MOVE response.

## Amendment 1 (2026-12-06, after review round 2)
- **§3 lease mechanism superseded.** A heartbeat lease based on wall-clock time can expire under a worker that is still alive (pauses, clock jumps). Exclusivity is now an **OS advisory lock** (`std::fs::File::try_lock`, stable since Rust 1.89) on `<db-path>.engine.lock`, held for the lifetime of the `Engine`. The OS releases it automatically when the process exits or crashes, so "lease expired" means exactly "the previous owner is dead". Schema v4 keeps the `engine_lease` row as a diagnostic record (owner id and generation) and removes its heartbeat. `generation` still increments on each acquisition and still fences claims (§4). Recovery and temp cleanup run only while holding the file lock. If the lock can't be taken, the result is `BackupError::EngineBusy`. The iOS extension never takes the lock and may only report outcomes.
- **§1 external validator.** For external (OS-executed) uploads, the validator is the strong ETag from the **PUT response** that the OS reports. A later PROPFIND isn't used, because the callback may arrive long after the PUT. With a weak or missing ETag, the object is never quarantined.
- **Temp DELETE** sends `If-Match` whenever a strong ETag for the temp object is known. See the [state machine ownership rule](../architecture/backup-state-machine.md#ownership-rule-for-remote-objects) for cleanup and quarantine.
