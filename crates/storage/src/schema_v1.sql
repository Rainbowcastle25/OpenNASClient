CREATE TABLE schema_version (
    version INTEGER PRIMARY KEY CHECK (version > 0)
) STRICT;

CREATE TABLE items (
    id TEXT PRIMARY KEY,
    source_kind TEXT NOT NULL CHECK (source_kind <> ''),
    source_id TEXT NOT NULL CHECK (source_id <> ''),
    source_size INTEGER NOT NULL CHECK (source_size >= 0),
    source_mtime TEXT NOT NULL,
    local_sha256 TEXT,
    remote_path TEXT,
    state TEXT NOT NULL CHECK (state IN (
        'discovered', 'queued', 'transferring', 'interrupted', 'uploaded',
        'verifying', 'verified', 'failed', 'cancelled'
    )),
    executor TEXT CHECK (executor IN ('engine', 'external')),
    attempt INTEGER NOT NULL DEFAULT 0 CHECK (attempt BETWEEN 0 AND 4294967295),
    temp_path TEXT,
    external_job_id TEXT,
    owned_remote INTEGER NOT NULL DEFAULT 0 CHECK (owned_remote IN (0, 1)),
    etag TEXT,
    last_error_kind TEXT,
    last_error_message TEXT CHECK (length(last_error_message) <= 512),
    next_attempt_at TEXT,
    claimed_at TEXT,
    uploaded_at TEXT,
    verified_at TEXT,
    verified_sha256 TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (source_kind, source_id, local_sha256),
    CONSTRAINT local_sha256_required CHECK (
        state NOT IN ('queued', 'transferring', 'interrupted', 'uploaded', 'verifying', 'verified')
        OR local_sha256 IS NOT NULL
    ),
    CONSTRAINT remote_path_required CHECK (
        state NOT IN ('queued', 'transferring', 'interrupted', 'uploaded', 'verifying', 'verified')
        OR remote_path IS NOT NULL
    ),
    CONSTRAINT executor_required CHECK (state <> 'transferring' OR executor IS NOT NULL),
    CONSTRAINT claimed_at_required CHECK (state <> 'transferring' OR claimed_at IS NOT NULL),
    CONSTRAINT temp_path_required CHECK (
        state <> 'transferring' OR executor <> 'engine' OR temp_path IS NOT NULL
    ),
    CONSTRAINT external_job_id_required CHECK (
        state <> 'transferring' OR executor <> 'external'
        OR (external_job_id IS NOT NULL AND external_job_id <> '')
    ),
    CONSTRAINT last_error_kind_required CHECK (
        state NOT IN ('interrupted', 'failed') OR last_error_kind IS NOT NULL
    ),
    CONSTRAINT next_attempt_at_required CHECK (
        state <> 'interrupted' OR next_attempt_at IS NOT NULL
    ),
    CONSTRAINT uploaded_at_required CHECK (state <> 'uploaded' OR uploaded_at IS NOT NULL),
    CONSTRAINT verified_at_required CHECK (state <> 'verified' OR verified_at IS NOT NULL),
    CONSTRAINT verified_sha256_required CHECK (state <> 'verified' OR verified_sha256 IS NOT NULL),
    CONSTRAINT verified_hash_matches CHECK (
        state <> 'verified' OR verified_sha256 = local_sha256
    ),
    CONSTRAINT last_error_message_required CHECK (
        state <> 'failed' OR (last_error_message IS NOT NULL AND last_error_message <> '')
    )
) STRICT;

CREATE UNIQUE INDEX items_live_remote_path ON items (remote_path)
    WHERE state NOT IN ('failed', 'cancelled');
CREATE INDEX items_state_created ON items (state, created_at, id);

CREATE TABLE item_events (
    id INTEGER PRIMARY KEY,
    item_id TEXT NOT NULL REFERENCES items (id),
    from_state TEXT NOT NULL,
    to_state TEXT NOT NULL,
    at TEXT NOT NULL,
    error_kind TEXT
) STRICT;

CREATE TRIGGER item_events_no_update BEFORE UPDATE ON item_events
BEGIN
    SELECT RAISE(ABORT, 'item events are append-only');
END;

CREATE TRIGGER item_events_no_delete BEFORE DELETE ON item_events
BEGIN
    SELECT RAISE(ABORT, 'item events are append-only');
END;

CREATE TABLE queue_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    paused_reason TEXT CHECK (paused_reason IN ('auth_required', 'storage_full'))
) STRICT;

INSERT INTO queue_state (id) VALUES (1);
