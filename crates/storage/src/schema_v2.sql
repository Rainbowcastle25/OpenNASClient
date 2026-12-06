ALTER TABLE items ADD COLUMN original_remote_path TEXT;
ALTER TABLE items ADD COLUMN conflict_index INTEGER NOT NULL DEFAULT 0
    CHECK (conflict_index BETWEEN 0 AND 100);
UPDATE items SET original_remote_path = remote_path;
CREATE INDEX items_live_temp_path ON items (temp_path)
    WHERE state IN ('transferring', 'interrupted', 'uploaded', 'verifying');

-- Remember used IDs after completion so an old callback cannot match a new claim.
CREATE TABLE external_jobs (
    job_id TEXT PRIMARY KEY,
    item_id TEXT REFERENCES items (id)
) STRICT;
INSERT INTO external_jobs (job_id, item_id)
    SELECT external_job_id, CASE WHEN count(*) = 1 THEN min(id) END
    FROM items WHERE external_job_id IS NOT NULL
    GROUP BY external_job_id;
