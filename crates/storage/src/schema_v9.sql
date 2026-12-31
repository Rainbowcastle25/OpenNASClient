-- Earlier accounts whose damaged database the user has been told about.
CREATE TABLE reported_damage (
    account TEXT PRIMARY KEY CHECK (
        length(account) = 64 AND account NOT GLOB '*[^0-9a-f]*'
    )
) STRICT;
