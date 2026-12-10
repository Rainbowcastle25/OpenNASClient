# ADR-0002: WebDAV over HTTPS and the safe write protocol

Status: Accepted (2026-12-06)

## Context
WebDAV (RFC 4918) is supported by UGREEN UGOS, Synology, QNAP, TrueNAS, Nextcloud and Apache/nginx. It has no standard server-side checksum, and servers differ on partial-PUT behaviour, `If-None-Match`, and `Overwrite` handling. The engine must never silently overwrite a different file and must never report unverified data as backed up.

## Decision
Transport operations (`opennas-protocol::Transport`): `stat` (PROPFIND Depth 0), `list` (PROPFIND Depth 1, paged by streaming parse with limits), `mkcol` (idempotent: 405 on an existing collection counts as success after a PROPFIND confirms it is a collection), `put_stream`, `get_stream`, `move_no_overwrite` (`Overwrite: F`), and `delete_owned` (only accepts `OwnedRemoteObject`).

**Engine write protocol (desktop and iOS foreground):**
1. Hash the local source (streaming SHA-256) and plan the remote path (conflict resolution against PROPFIND).
2. `PUT .opennas/tmp/<transfer-uuid>.part` with a streaming body.
3. `MOVE` temp → final with `Overwrite: F`. On 412 (exists), re-plan with a new suffix. On 2xx, the item is `Uploaded` with `owned_remote = true`.
4. Read-after-write verification: `GET` final, stream-hash, compare. A match means `Verified`. A mismatch means MOVE our object to `.opennas/quarantine/` and re-queue.

**External write protocol (iOS background, single request):** `PUT` the final path with `If-None-Match: *`. 412 means a foreign object exists: re-plan, and verify-as-duplicate if the hashes match. Verification happens later in the engine.

**Read-after-write trade-off:** verification downloads every uploaded byte once, doubling transfer volume (upload + download). On a LAN this is cheap and is the default. On metered or remote links, a later option may defer verification to Wi-Fi or charging, but items stay `Uploaded` (not backed up) until verified. ETags and `getcontentlength` are *not* accepted as integrity proof, though a size mismatch fails fast.

## Consequences
- Requires server support for `MOVE` + `Overwrite: F` (RFC 4918 mandatory) and, for the iOS background path, `If-None-Match: *` on PUT (RFC 9110). Gate B tests both against Apache mod_dav. UGREEN behaviour is unverified until Gate D, and the iOS path falls back to verify-and-quarantine semantics if the server ignores `If-None-Match`.
- `.opennas/` must sit on the same server filesystem as the final paths for MOVE to be an atomic rename.
