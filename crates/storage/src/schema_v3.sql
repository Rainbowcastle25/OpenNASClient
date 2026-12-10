ALTER TABLE items ADD COLUMN final_etag TEXT;
ALTER TABLE items ADD COLUMN orphaned_corrupt_path TEXT;
ALTER TABLE items ADD COLUMN claim_generation INTEGER NOT NULL DEFAULT 0 CHECK (claim_generation >= 0);
ALTER TABLE items ADD COLUMN final_write_pending INTEGER NOT NULL DEFAULT 0 CHECK (final_write_pending IN (0, 1));
ALTER TABLE items ADD COLUMN needs_rescan INTEGER NOT NULL DEFAULT 0 CHECK (needs_rescan IN (0, 1));
ALTER TABLE items ADD COLUMN quarantine_path TEXT;
ALTER TABLE items ADD COLUMN cleanup_failures INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_failures BETWEEN 0 AND 4294967295);

CREATE TABLE store_identity (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    device_id TEXT NOT NULL
) STRICT;

CREATE TABLE engine_lease (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    owner_id TEXT,
    generation INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0),
    heartbeat_at TEXT,
    CHECK ((owner_id IS NULL) = (heartbeat_at IS NULL))
) STRICT;

INSERT INTO engine_lease (id) VALUES (1);
