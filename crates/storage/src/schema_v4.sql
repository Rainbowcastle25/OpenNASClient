ALTER TABLE engine_lease RENAME TO old_engine_lease;
CREATE TABLE engine_lease (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    owner_id TEXT,
    generation INTEGER NOT NULL DEFAULT 0 CHECK (generation >= 0)
) STRICT;
INSERT INTO engine_lease SELECT id, owner_id, generation FROM old_engine_lease;
DROP TABLE old_engine_lease;

ALTER TABLE items ADD COLUMN temp_etag TEXT;
ALTER TABLE items ADD COLUMN rescan_due_at TEXT;
ALTER TABLE items ADD COLUMN rescan_failures INTEGER NOT NULL DEFAULT 0
    CHECK (rescan_failures BETWEEN 0 AND 4294967295);
UPDATE items SET rescan_due_at = updated_at, rescan_failures = 1 WHERE needs_rescan = 1;

-- v3 captured external validators after the write. They cannot prove ownership.
UPDATE items SET final_etag = NULL WHERE executor = 'external';

CREATE TABLE temp_cleanup (
    path TEXT PRIMARY KEY,
    etag TEXT,
    due_at TEXT NOT NULL,
    failures INTEGER NOT NULL DEFAULT 0 CHECK (failures BETWEEN 0 AND 4294967295)
) STRICT;
