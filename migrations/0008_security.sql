-- The key that an authenticator app shares with the panel, encrypted.
CREATE TABLE two_factor (
    user_id   INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    secret    BLOB    NOT NULL,
    -- The moment of the last code that was used, counted in periods of 30
    -- seconds. No code up to it works again.
    last_step INTEGER NOT NULL
) STRICT;

-- Each one works once, and goes away with that. Only hashes are stored.
CREATE TABLE recovery_codes (
    code_hash BLOB    PRIMARY KEY,
    user_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE
) STRICT;

-- What was done, and by whom. The name of the app stays after the app is gone.
CREATE TABLE activity (
    id      INTEGER PRIMARY KEY AUTOINCREMENT,
    at      INTEGER NOT NULL,
    who     TEXT    NOT NULL
            CHECK (who IN ('person', 'assistant', 'mcp', 'plainship', 'visitor')),
    -- NULL when it did not come through the network.
    address TEXT,
    app     TEXT,
    text    TEXT    NOT NULL,
    worked  INTEGER NOT NULL,
    -- Failed sign-ins from the same address are one entry.
    times   INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE INDEX activity_by_who ON activity (who, id DESC);
