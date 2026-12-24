CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

CREATE TABLE users (
    id            INTEGER PRIMARY KEY,
    email         TEXT    NOT NULL UNIQUE,
    password_hash TEXT    NOT NULL,
    created_at    INTEGER NOT NULL
) STRICT;

-- Only a hash of the token is stored, so a leaked database does not leak
-- sessions that can be used.
CREATE TABLE sessions (
    token_hash BLOB    PRIMARY KEY,
    user_id    INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
) STRICT;

CREATE TABLE apps (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT    NOT NULL UNIQUE,
    image      TEXT    NOT NULL,
    memory_mb  INTEGER NOT NULL,
    -- What the administrator asked for. What is really happening comes from
    -- Docker and is never stored here.
    stopped    INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE deploys (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id      INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    image       TEXT    NOT NULL,
    status      TEXT    NOT NULL CHECK (status IN ('active', 'succeeded', 'failed')),
    error       TEXT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;

CREATE INDEX deploys_by_app ON deploys (app_id, id DESC);

-- Two deploys of the same app at the same time would fight over its container.
CREATE UNIQUE INDEX one_active_deploy ON deploys (app_id) WHERE status = 'active';
