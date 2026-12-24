-- An app comes from an image or from a repository on GitHub.
ALTER TABLE apps ADD COLUMN repo TEXT;
ALTER TABLE apps ADD COLUMN branch TEXT;
ALTER TABLE apps ADD COLUMN installation_id INTEGER;
ALTER TABLE apps ADD COLUMN root_dir TEXT NOT NULL DEFAULT '';
ALTER TABLE apps ADD COLUMN dockerfile TEXT;
ALTER TABLE apps ADD COLUMN auto_deploy INTEGER NOT NULL DEFAULT 1;

-- SQLite cannot change a CHECK, and 'canceled' is new.
CREATE TABLE new_deploys (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id         INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    kind           TEXT    NOT NULL DEFAULT 'deploy'
                   CHECK (kind IN ('deploy', 'restart', 'rollback')),
    image          TEXT    NOT NULL,
    -- What was really run. A tag can move, and this cannot. NULL once the
    -- image was removed to free space.
    image_id       TEXT,
    -- Whether Plainship brought the image here, and so can remove it.
    own_image      INTEGER NOT NULL DEFAULT 0,
    commit_sha     TEXT,
    commit_message TEXT,
    status         TEXT    NOT NULL
                   CHECK (status IN ('active', 'succeeded', 'failed', 'canceled')),
    error          TEXT,
    started_at     INTEGER NOT NULL,
    finished_at    INTEGER,
    port           INTEGER
) STRICT;
INSERT INTO new_deploys (id, app_id, image, status, error, started_at, finished_at, port)
    SELECT id, app_id, image, status, error, started_at, finished_at, port FROM deploys;
DROP TABLE deploys;
ALTER TABLE new_deploys RENAME TO deploys;
CREATE INDEX deploys_by_app ON deploys (app_id, id DESC);
CREATE UNIQUE INDEX one_active_deploy ON deploys (app_id) WHERE status = 'active';

-- Settings that hold secrets, encrypted like env.
CREATE TABLE sealed_settings (
    key   TEXT PRIMARY KEY,
    value BLOB NOT NULL
) STRICT;
