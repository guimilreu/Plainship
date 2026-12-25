-- What is left to do after the panel came back from a backup on another server.
-- An app stays stopped until its data is here.
CREATE TABLE recovery (
    app_id    INTEGER PRIMARY KEY REFERENCES apps (id) ON DELETE CASCADE,
    status    TEXT    NOT NULL DEFAULT 'waiting'
              CHECK (status IN ('waiting', 'active', 'succeeded', 'failed')),
    -- Whether it was running on the other server.
    starts    INTEGER NOT NULL,
    -- The version that ran there. A newer one means that the app is back.
    deploy_id INTEGER NOT NULL,
    -- The good backup to bring back, which can be missing.
    backup    TEXT,
    backup_at INTEGER,
    -- Whether it can start with nothing in the folders that have no backup.
    empty     INTEGER NOT NULL DEFAULT 0,
    error     TEXT
) STRICT;
