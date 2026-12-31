-- The companion an account was linked to. A later link to the same companion
-- can then take over the files this account still had waiting.
ALTER TABLE store_identity ADD COLUMN companion_id TEXT;
ALTER TABLE store_identity ADD COLUMN companion_pin TEXT CHECK (
    companion_pin IS NULL OR (
        length(companion_pin) = 64 AND companion_pin NOT GLOB '*[^0-9a-f]*'
    )
);

-- What the user answered about an earlier account whose NAS certificate differs.
CREATE TABLE earlier_links (
    account TEXT PRIMARY KEY CHECK (
        length(account) = 64 AND account NOT GLOB '*[^0-9a-f]*'
    ),
    same_companion INTEGER NOT NULL CHECK (same_companion IN (0, 1))
) STRICT;
