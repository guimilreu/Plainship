-- 'app' runs an image or a repository. The others are databases that Plainship
-- knows how to run, back up, and restore.
ALTER TABLE apps ADD COLUMN kind TEXT NOT NULL DEFAULT 'app'
    CHECK (kind IN ('app', 'postgres', 'redis'));

-- SQLite cannot change a CHECK, and 'restore' and 'undo' are new.
CREATE TABLE new_deploys (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id         INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    kind           TEXT    NOT NULL DEFAULT 'deploy'
                   CHECK (kind IN ('deploy', 'restart', 'rollback', 'restore', 'undo')),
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
INSERT INTO new_deploys (id, app_id, kind, image, image_id, own_image, commit_sha,
                         commit_message, status, error, started_at, finished_at, port)
    SELECT id, app_id, kind, image, image_id, own_image, commit_sha,
           commit_message, status, error, started_at, finished_at, port FROM deploys;
DROP TABLE deploys;
ALTER TABLE new_deploys RENAME TO deploys;
CREATE INDEX deploys_by_app ON deploys (app_id, id DESC);
CREATE UNIQUE INDEX one_active_deploy ON deploys (app_id) WHERE status = 'active';

-- Folders that outlive the containers of an app.
CREATE TABLE volumes (
    -- What Docker calls it.
    name       TEXT    PRIMARY KEY,
    app_id     INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    path       TEXT    NOT NULL,
    -- The deploy that is trying to put it to use. NULL the rest of the time.
    deploy_id  INTEGER,
    -- Since when another one is used instead. It stays for a few days, in case
    -- the other one was a mistake.
    retired_at INTEGER
) STRICT;
CREATE UNIQUE INDEX one_volume_in_use ON volumes (app_id, path)
    WHERE deploy_id IS NULL AND retired_at IS NULL;

CREATE TABLE backup_schedules (
    app_id      INTEGER PRIMARY KEY REFERENCES apps (id) ON DELETE CASCADE,
    -- 0 means never.
    every_hours INTEGER NOT NULL,
    -- Minutes after midnight, in UTC.
    at_minute   INTEGER NOT NULL,
    keep        INTEGER NOT NULL,
    -- Whether an app waits while its folders are copied.
    pause       INTEGER NOT NULL
) STRICT;

CREATE TABLE backups (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id      INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    scheduled   INTEGER NOT NULL,
    status      TEXT    NOT NULL
                CHECK (status IN ('active', 'succeeded', 'failed', 'canceled')),
    -- Where it is in the storage. NULL until all of it is there.
    key         TEXT,
    size        INTEGER,
    -- What a test found inside, like "12 tables".
    contents    TEXT,
    tested_at   INTEGER,
    -- Why it could not be restored in the test.
    test_error  TEXT,
    error       TEXT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;
CREATE INDEX backups_by_app ON backups (app_id, id DESC);
CREATE UNIQUE INDEX one_active_backup ON backups (app_id) WHERE status = 'active';
