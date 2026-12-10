ALTER TABLE items ADD COLUMN source_locator TEXT CHECK (
    source_locator IS NULL OR length(CAST(source_locator AS BLOB)) BETWEEN 1 AND 16384
);
ALTER TABLE items ADD COLUMN external_submitted INTEGER NOT NULL DEFAULT 0 CHECK (
    external_submitted IN (0, 1) AND (external_submitted = 0 OR (
        state = 'transferring' AND executor IS 'external' AND external_job_id IS NOT NULL
    ))
);

-- Older clients could have handed any active external claim to the OS.
UPDATE items SET external_submitted = 1 WHERE state = 'transferring' AND executor = 'external';
