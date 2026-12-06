ALTER TABLE store_identity ADD COLUMN destination_fingerprint TEXT CHECK (
    destination_fingerprint IS NULL OR (
        length(destination_fingerprint) = 64
        AND destination_fingerprint NOT GLOB '*[^0-9a-f]*'
    )
);
