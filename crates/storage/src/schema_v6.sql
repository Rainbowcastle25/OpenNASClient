ALTER TABLE items RENAME COLUMN quarantine_path TO quarantine_intent_path;
ALTER TABLE items ADD COLUMN quarantine_path TEXT;
ALTER TABLE items ADD COLUMN quarantine_sha256 TEXT CHECK (
    (quarantine_sha256 IS NULL AND quarantine_path IS NULL) OR (
        quarantine_sha256 IS NOT NULL AND quarantine_path IS NOT NULL
        AND local_sha256 IS NOT NULL AND quarantine_sha256 = local_sha256
    )
);
