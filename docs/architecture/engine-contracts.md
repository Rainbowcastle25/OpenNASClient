# Engine module contracts (Phase 1–2)

These are binding interface contracts for the Phase 1–2 tasks. Signatures are indicative Rust. Workers may adjust naming and generics, but **not** the invariants. Any invariant change needs an ADR.

## P1-1 `opennas-core`

### `RemotePath` (validated, relative to the configured base)
- `RemotePath::parse(&str) -> Result<RemotePath, PathError>` takes a `/`-separated relative path.
- It rejects: an empty path; empty, `.` or `..` segments; a leading `/`; NUL, any `\`, and C0/C1 control characters. It also rejects segments over 255 UTF-8 bytes, paths over 4096 bytes, and segments that are only spaces or end with `.` or a space (Windows restore safety). Windows reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1-9`, `LPT1-9`, case-insensitive, with or without an extension) are rejected for **restore targets** via `RemotePath::to_local_relative()`, not for remote paths.
- It normalizes to Unicode NFC.
- `segments()`, `parent()`, `join(segment: &PathSegment)`, `file_name()`, `with_conflict_suffix(n: u32)`. The last turns `IMG_1.HEIC` into `IMG_1 (n).HEIC`, and `archive.tar.gz` into `archive.tar (n).gz` (only the last extension).
- `to_url(base: &Url) -> Url` percent-encodes each segment (RFC 3986 path-segment set). `RemotePath::from_href(base: &Url, href: &str)` decodes a server href (absolute URL or absolute path), requires it to be at or under the base path **after** percent-decoding and dot-segment checking, rejects encoded `/` (`%2F`) inside segments, and returns `None` for the base itself.
- `PathSegment` is a newtype for a single validated segment.
- Property tests (proptest, dev-dep) check that `parse(to_string(p)) == p` and `from_href(base, to_url(base).as_str()) == p`, and that no output ever contains `..`.

### `ContentHash` and `StreamingHasher`
- `ContentHash([u8; 32])` has a lowercase hex `Display`, `FromStr`, and serde as a hex string.
- `StreamingHasher::new()`, `update(&[u8])`, `finalize() -> (ContentHash, u64 /*bytes*/)`.
- `hash_reader<R: Read>(r, buf_size) -> io::Result<(ContentHash, u64)>` and the async `hash_async_reader<R: AsyncRead + Unpin>` (behind a `tokio` feature) use a fixed 256 KiB buffer and never allocate proportionally to the input.
- Tests use known SHA-256 vectors (empty, "abc", and 1 MiB of a deterministic pattern).

### `Secret<T>`
- `Debug` and `Display` print `Secret(***)`. It is not `Serialize`. `expose(&self) -> &T`. `Clone` only if `T: Clone`. Zeroize on drop via `zeroize` (dep justified: memory hygiene for passwords).
- `Credentials { username: String, password: Secret<String> }`. Its `Debug` shows the username only.

### `ErrorKind` (retry classification)
`Transient, AuthRequired, Forbidden, StorageFull, Conflict, Integrity, SourceChanged, NotFound, InvalidInput, Permanent, Cancelled, CrashRecovery`. Each has `is_retryable()` and `pauses_queue()` (`AuthRequired`, `StorageFull`). Use `from_http_status(u16) -> ErrorKind` with the mapping in `backup-state-machine.md`.

### `Clock`, `Rng`
- `trait Clock: Send + Sync { fn now(&self) -> OffsetDateTime; }` with `SystemClock` and `ManualClock` (test util, behind `test-util` feature).
- `trait JitterRng: Send + Sync { fn jitter(&self, max: Duration) -> Duration; }` with `ZeroJitter` and `RandomJitter` (`rand` dep).
- `RetryPolicy::next_delay(attempt) -> Option<Duration>`. Returns `None` when attempts are exhausted (max 8).

### Config
- `ServerConfig { base_url: Url, trust: TrustConfig, device_label: String }`.
- `ServerConfig::validate()` requires the `https` scheme, a host, no userinfo, no query or fragment, and normalizes a trailing slash.
- `TrustConfig::{SystemRoots, PinnedLeafSha256(ContentHash), CustomCaPem(String)}`.

## P1-2 `opennas-storage`

- `Store::open(path) -> Result<Store>` applies the pragmas from ADR-0004, runs migrations and `PRAGMA quick_check`, and fails closed.
- `Store::open_in_memory()` exists for tests.
- Schema v1:
  - `items(id TEXT PK /*uuid*/, source_kind TEXT, source_id TEXT, source_size INTEGER, source_mtime TEXT, local_sha256 TEXT NULL, remote_path TEXT NULL, state TEXT NOT NULL, executor TEXT NULL, attempt INTEGER NOT NULL DEFAULT 0, temp_path TEXT NULL, external_job_id TEXT NULL, owned_remote INTEGER NOT NULL DEFAULT 0, etag TEXT NULL, last_error_kind TEXT NULL, last_error_message TEXT NULL, next_attempt_at TEXT NULL, claimed_at TEXT NULL, uploaded_at TEXT NULL, verified_at TEXT NULL, verified_sha256 TEXT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL)`
  - `UNIQUE(source_kind, source_id, local_sha256)` dedupes the same content from the same source. A local file's `source_id` is its root and relative path separated by a NUL. A record made because the verified copy was deleted from the NAS and the user added the file again has a further NUL and a number, so the verified record can stay as it is. `find_latest_by_source` returns the newest one.
  - Partial unique index on `remote_path` where `state NOT IN ('failed','cancelled')`, so two live items can never target the same remote path.
  - `item_events(id INTEGER PK, item_id, from_state, to_state, at, error_kind NULL)` is an append-only audit trail.
  - `queue_state(id INTEGER PK CHECK(id=1), paused_reason TEXT NULL)`.
- Schema v3 adds the persistent `store_identity` and `engine_lease` rows. Item rows gain `claim_generation`, `final_etag`, `orphaned_corrupt_path`, `final_write_pending`, `quarantine_path`, `needs_rescan` and `cleanup_failures`.
- Schema v4 removes the diagnostic lease heartbeat, invalidates v3 external validators captured after the PUT, and adds `rescan_due_at`, `rescan_failures`, `temp_etag` and the independent `temp_cleanup` table. Existing rescan obligations start due at their last update time.
- Schema v7 stores the optional platform source locator with the item and tracks whether an external claim was submitted. Existing active external claims migrate as submitted because earlier clients could already have handed them to the OS.
- Schema v5 adds a destination fingerprint to `store_identity`. A pre-v5 store adopts the destination used at its first successful binding.
- Schema v6 renames the old quarantine field to `quarantine_intent_path`, preserving pending moves and their attempt charges. It adds `quarantine_path` and `quarantine_sha256` for retained copies. The stored digest is the expected local hash.
- Schema v8 adds the companion ID and certificate to `store_identity`, and the `earlier_links` table with the user's answers about earlier accounts (ADR-0014). Schema v9 adds `reported_damage`, the damaged earlier accounts the user has been told about. Neither changes an existing row.
- `Engine::carry_over` takes `EarlierAccounts { from, evidence }`. Files move only from `from`, and only those accounts can mark a private copy as covered. `evidence` can only stop a move. Databases it can't read come back in `unreadable`.
- `Store::transition_guarded(expected: &ItemRecord, to, patch: TransitionPatch) -> Result<ItemRecord, StoreError>`:
  1. It validates `expected.state.can_transition_to(to)` and checks engine ownership in the `IMMEDIATE` transaction.
  2. It runs an `UPDATE` comparing the ID, expected state and claim generation, plus the OS job ID for external work. Zero rows gives `StoreError::Conflict { actual }`.
  3. It applies the patch fields and inserts an event.
  4. Required facts per state (see the state machine doc's table) are checked, and a missing fact returns `StoreError::MissingFact`. `Verified` requires `verified_sha256 == local_sha256`, and the check happens **inside SQL**.
- `Store::claim_next(executor, now, limit) -> Vec<ItemRecord>` atomically moves `Queued` items to `Transferring` (oldest first, where `next_attempt_at <= now`).
- `Store::recover_after_crash(now) -> RecoveryReport` follows the recovery steps in the state machine doc in one transaction under the engine lease and returns the temp paths to clean.
- Query helpers: `counts_by_state()`, `list_by_state(state, page)`, `find_by_source(...)`, `pending_external()`.
- Tests cover every transition through the store, CAS conflicts (two connections racing to claim the same item, where exactly one wins), recovery for each state, the partial unique index, migration idempotence, and that a `Verified` transition fails if the hashes differ.

## P1-3 `opennas-protocol`

- `#[async_trait]`-free async trait (native async fn in traits, Rust 2024) `Transport`:
  ```rust
  async fn stat(&self, p: &RemotePath) -> Result<Option<RemoteEntry>, TransportError>;
  async fn list(&self, dir: &RemotePath, limit: usize) -> Result<ListOutcome, TransportError>;
  async fn ensure_dir_all(&self, dir: &RemotePath) -> Result<(), TransportError>;
  async fn put_stream(&self, p: &RemotePath, body: ByteStream, len: u64, cond: PutCondition) -> Result<PutOutcome, TransportError>;
  async fn get_stream(&self, p: &RemotePath) -> Result<(RemoteEntry, ByteStream), TransportError>;
  async fn move_no_overwrite(&self, from: &RemotePath, to: &RemotePath) -> Result<MoveOutcome /*Moved|DestinationExists*/, TransportError>;
  async fn delete_owned(&self, obj: OwnedRemoteObject) -> Result<(), TransportError>;
  ```
- `RemoteEntry { path, is_dir, len: Option<u64>, etag: Option<String>, modified: Option<OffsetDateTime> }`.
- `OwnedRemoteObject` has private fields and is constructible only via `OwnedRemoteObject::temp(device_id, transfer_id)`, which maps to `.opennas/tmp/<device-id>/<transfer-uuid>.part`, and `OwnedRemoteObject::from_owned_record(path, transfer_id, owned: bool)`, which returns `None` if `!owned`. Quarantine uses `Overwrite: F` and requires `If-Match` with the strong final-write validator. Temp DELETE uses the strong ETag supplied with the ownership record when available and otherwise falls back to a strong ETag from the safety stat.
- `TransportError { kind: ErrorKind, status: Option<u16>, message: SanitizedString }`. Messages never include URLs with userinfo, auth headers or bodies.
- `WebDavTransport::new(ServerConfig, Credentials)` builds a reqwest client with rustls, timeouts (connect 10 s, idle 60 s; an upload may take any time while its body keeps moving, then the server has 5 minutes to answer), no redirects across hosts (redirects disabled; a 3xx gives `Permanent`), and a TLS verifier per `TrustConfig`. Pinned mode uses a custom rustls `ServerCertVerifier` that compares the leaf SHA-256 in constant time (`subtle` or `ring`'s constant-time compare) and still verifies handshake signatures via the default crypto provider.
- The multistatus parser (quick-xml) reads the response as it arrives and never holds the whole body. A listing reads at most 32 MiB or 100,000 responses, and callers ask for at most 50,000 entries (`MAX_LISTED_ENTRIES`). Past a bound it returns the entries read so far with `truncated` set. When entries must be dropped to meet the caller's limit, folders are kept before files. A size bound can still cut off folders that come later in the response, so the apps don't promise that every folder is shown. A lost connection or malformed XML is still an error, never a short list. A single-object PROPFIND reads at most 8 MiB and fails past that. Namespace-aware (`DAV:`). Unknown props are ignored. Each `href` goes through `RemotePath::from_href`, and entries outside the base are dropped and counted (logged as a warning).
- Unit tests use crafted XML (namespace prefixes, encoded names, traversal hrefs, oversized bodies, entity declarations rejected or ignored). Integration tests run against the Docker server.

## P1-4 / P2 `opennas-backup`

- `Engine::new(store, transport, clock, rng, config)`.
- `enqueue_local_file(source_root, rel_path)`: hash it, plan the remote path (`<device>/Files/...`), then `Discovered` → `Queued`.
- `run_until_idle(cancel)`: run workers with bounded concurrency.
- Engine executor per item:
  1. Re-stat the source. If the size or mtime changed, persist `SourceChanged` and schedule a rescan. The rescan reuses an eligible version with matching bytes or queues a new version.
  2. Run `ensure_dir_all`.
  3. Run `put_stream` to temp, hashing on the fly. If the on-the-fly hash differs from `local_sha256`, the source changed during the upload, so fail the item with a durable rescan obligation and schedule cleanup of the temp object.
  4. Persist final-write intent and run `move_no_overwrite`. `DestinationExists` → stat and compare: equal hash → verify the existing object as unowned and persist separate temp cleanup; different → conflict suffix and re-plan (no attempt increment).
  5. `Uploaded`, `owned_remote = true`.
  6. Verify by streaming GET and hashing. A match gives `Verified`. On a mismatch, charge the attempt and persist quarantine intent before issuing a conditional MOVE. A missing validator or a rejected precondition preserves the object and records its path. The integrity charge applies even when the retry needs a new suffix. An unknown final-write result is checked by stat and hash before applying the retry limit.
- Restore opens the selected root and each destination directory without following symlinks. It stages each file in a private `.opennas-restore-<uuid>/` directory inside the target parent, so publishing stays on the same filesystem across mounts. The staging directory uses mode 0700 on Unix. It hashes the streamed GET and checks that the staging entry still identifies the verified file before publishing by no-clobber hard link (on Android, where SELinux denies app hard links: `renameat2(RENAME_NOREPLACE)` out of the private staging directory, which is equally atomic and never replaces an existing name or symlink). Cleanup removes the private directory through its open handle. An equal existing file is skipped. A different file gets a conflict suffix.
- Item restores use the final path for a `Verified` item. For other states, the engine can restore a retained quarantined copy to the item's normal local destination after its streamed SHA-256 matches `local_sha256`. A newly published copy has the per-item outcome `RestoredFromQuarantine`. Recovery from quarantine leaves the item's state and backed-up count unchanged.
- Directory restores take a listed `RemoteEntry` as the starting directory and use exact hrefs at each level, including for non-NFC server names. Every file requires a verified store hash or trusted manifest hash. A listing with omitted children returns `BackupError::ListingTruncated`. `ListOutcome::truncated` covers caller limits and bounded WebDAV metadata limits.
- `plan_external(item_id, job_id)` returns a conditional PUT plan and the claim generation. The executor journals that identity before calling `mark_submitted(job_id, generation)`. Rust checks the generation, expiry and pause in one write. `release_unsubmitted` returns unused plans to the queue without charging an attempt. Only submitted claims appear in `external_candidates()`, and `reconcile_external(candidates, active_job_ids)` matches that snapshot against OS work. Used job IDs stay reserved.
- A known HTTP outcome can settle the active job generation without the engine lock. Only a strong ETag returned by the original PUT can authorize quarantine. `report_external_indeterminate` uses authenticated stat and hash readback. It verifies matching bytes without ownership, pauses on authentication or storage errors, or applies transient retry. Redirect failures are permanent.
- `external_eligible(after, limit)` returns due external-source rows in item-ID order. The cursor is the last item ID returned, so removing a verified duplicate from an earlier page cannot shift a later row past the cursor.
- Gate B tests map 1:1 to the project brief's Gate B list.

Call `start()` before scheduling work. It takes the OS file lock and records its owner and generation in SQLite under [ADR-0009 Amendment 1](../decisions/0009-remote-ownership-and-engine-lease.md#amendment-1-2026-12-06-after-review-round-2). `recover()` is an alias. Pass cancelled tokens through the scheduler so it can settle its claims. `sweep_temp()` uses the current store's live temp references and the device UUID saved in that store. Cleanup failures schedule the affected item for another attempt while other items proceed. Local file sources retain the selected root and the relative UTF-8 path in their source identity. Restore destinations need a filesystem that supports hard links (Android: `RENAME_NOREPLACE`).

`start()` checks the fingerprint of the normalized HTTPS URL (scheme, host, port and exact decoded collection path) and the device folder before recovery can inspect item state or make a network request. A destination mismatch returns `BackupError::DestinationMismatch` and prevents the engine from acquiring its lease. A different destination URL or device folder requires a new store. Credentials and the TLS trust configuration can change with the same URL and device folder. Job-scoped callbacks check the same binding before handling an outstanding job.

An upload pause for `StorageFull` or `AuthRequired` still attempts to delete owned temporary objects. A failed DELETE keeps the reference, validator and cleanup backoff. Subsequent scheduler passes can process due cleanups during the pause, and `resume()` retries pause-related cleanup with the updated connection or storage conditions.
