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
  - `UNIQUE(source_kind, source_id, local_sha256)` dedupes the same content from the same source.
  - Partial unique index on `remote_path` where `state NOT IN ('failed','cancelled')`, so two live items can never target the same remote path.
  - `item_events(id INTEGER PK, item_id, from_state, to_state, at, error_kind NULL)` is an append-only audit trail.
  - `queue_state(id INTEGER PK CHECK(id=1), paused_reason TEXT NULL)`.
- `Store::transition(id, expected_from, to, patch: TransitionPatch) -> Result<ItemRecord, StoreError>`:
  1. In one `IMMEDIATE` transaction it validates `expected_from.can_transition_to(to)`.
  2. It runs `UPDATE ... WHERE id=? AND state=?`. Zero rows gives `StoreError::Conflict { actual }`.
  3. It applies the patch fields and inserts an event.
  4. Required facts per state (see the state machine doc's table) are checked, and a missing fact returns `StoreError::MissingFact`. `Verified` requires `verified_sha256 == local_sha256`, and the check happens **inside SQL**.
- `Store::claim_next(executor, now, limit) -> Vec<ItemRecord>` atomically moves `Queued` items to `Transferring` (oldest first, where `next_attempt_at <= now`).
- `Store::recover_after_crash(now) -> RecoveryReport` follows the recovery steps in the state machine doc in one transaction and returns the temp paths to clean.
- Query helpers: `counts_by_state()`, `list_by_state(state, page)`, `find_by_source(...)`, `pending_external()`.
- Tests cover every transition through the store, CAS conflicts (two connections racing to claim the same item, where exactly one wins), recovery for each state, the partial unique index, migration idempotence, and that a `Verified` transition fails if the hashes differ.

## P1-3 `opennas-protocol`

- `#[async_trait]`-free async trait (native async fn in traits, Rust 2024) `Transport`:
  ```rust
  async fn stat(&self, p: &RemotePath) -> Result<Option<RemoteEntry>, TransportError>;
  async fn list(&self, dir: &RemotePath, limit: usize) -> Result<Vec<RemoteEntry>, TransportError>;
  async fn ensure_dir_all(&self, dir: &RemotePath) -> Result<(), TransportError>;
  async fn put_stream(&self, p: &RemotePath, body: ByteStream, len: u64, cond: PutCondition) -> Result<PutOutcome, TransportError>;
  async fn get_stream(&self, p: &RemotePath) -> Result<(RemoteEntry, ByteStream), TransportError>;
  async fn move_no_overwrite(&self, from: &RemotePath, to: &RemotePath) -> Result<MoveOutcome /*Moved|DestinationExists*/, TransportError>;
  async fn delete_owned(&self, obj: OwnedRemoteObject) -> Result<(), TransportError>;
  ```
- `RemoteEntry { path, is_dir, len: Option<u64>, etag: Option<String>, modified: Option<OffsetDateTime> }`.
- `OwnedRemoteObject` has private fields and is constructible only via `OwnedRemoteObject::temp(transfer_id)`, which maps to `.opennas/tmp/<uuid>.part`, and `OwnedRemoteObject::from_owned_record(path, transfer_id, owned: bool)`, which returns `None` if `!owned`. Quarantine is a `move_no_overwrite` into `.opennas/quarantine/`.
- `TransportError { kind: ErrorKind, status: Option<u16>, message: SanitizedString }`. Messages never include URLs with userinfo, auth headers or bodies.
- `WebDavTransport::new(ServerConfig, Credentials)` builds a reqwest client with rustls, timeouts (connect 10 s, read idle 60 s), no redirects across hosts (redirects disabled; a 3xx gives `Permanent`), and a TLS verifier per `TrustConfig`. Pinned mode uses a custom rustls `ServerCertVerifier` that compares the leaf SHA-256 in constant time (`subtle` or `ring`'s constant-time compare) and still verifies handshake signatures via the default crypto provider.
- The multistatus parser (quick-xml) caps the body at 8 MiB and 10,000 entries per listing. Namespace-aware (`DAV:`). Unknown props are ignored. Each `href` goes through `RemotePath::from_href`, and entries outside the base are dropped and counted (logged as a warning).
- Unit tests use crafted XML (namespace prefixes, encoded names, traversal hrefs, oversized bodies, entity declarations rejected or ignored). Integration tests run against the Docker server.

## P1-4 / P2 `opennas-backup`

- `Engine::new(store, transport, clock, rng, config)`.
- `enqueue_local_file(source_root, rel_path)`: hash it, plan the remote path (`<device>/Files/...`), then `Discovered` → `Queued`.
- `run_until_idle(cancel)`: run workers with bounded concurrency.
- Engine executor per item:
  1. Re-stat the source. If the size or mtime changed, `SourceChanged` → re-hash and re-plan as a new item.
  2. Run `ensure_dir_all`.
  3. Run `put_stream` to temp, hashing on the fly. If the on-the-fly hash differs from `local_sha256`, the source changed during the upload, so fail the item and delete the temp object.
  4. Run `move_no_overwrite`. `DestinationExists` → stat and compare: equal hash → verify existing; different → conflict suffix and re-plan (no attempt increment).
  5. `Uploaded`, `owned_remote = true`.
  6. Verify by streaming GET and hashing. Match → `Verified`. Mismatch → quarantine, then `Queued` with attempt + 1.
- Restore opens the selected root and each destination directory without following symlinks. It streams GET to a `.opennas-restore-<uuid>.part` sibling of the target. After checking the SHA-256, it publishes the file with a no-clobber hard link and removes the temp name. Both operations use the open directory handle. An equal existing file is skipped. A different file gets a conflict suffix. Directory restores preserve the remote hierarchy under the selected root and fetch each entry by its exact href. Each file requires a verified store hash or a trusted manifest hash keyed by exact href.
- External executor API: `plan_external(item_id, job_id) -> TransferPlan { transfer_id, url, method: "PUT", headers: [("If-None-Match","*"),("X-OpenNAS-Transfer-Id",..)] }`, plus `report_external_outcome(job_id, status, etag)` and `list_external_in_flight()`. Used job IDs stay reserved in SQLite so a late callback cannot attach to a new claim.
- Gate B tests map 1:1 to the project brief's Gate B list.

Call `recover()` before scheduling work. Pass cancelled tokens through the scheduler so it can settle its claims. `sweep_temp()` uses the current store's live temp references, so run it only when that store coordinates the remote temp namespace. Local file sources retain the selected root and the relative UTF-8 path in their source identity. Restore destinations need a filesystem that supports hard links.
