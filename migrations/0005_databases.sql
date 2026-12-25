-- no-transaction
-- SQLite cannot change a CHECK, and 'mysql', 'mariadb', and 'mongodb' are new.
-- Without the first line, sqlx would open a transaction, and foreign keys cannot
-- be turned off inside of one. With them on, removing the old table would
-- delete every deploy, domain, variable, folder, and backup.
--
-- If this stops halfway, all of it happens again, so it must be able to.
PRAGMA foreign_keys = OFF;
BEGIN IMMEDIATE;
CREATE TABLE new_apps (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    name            TEXT    NOT NULL UNIQUE,
    -- 'app' runs an image or a repository. The others are databases that
    -- Plainship knows how to run, back up, and restore.
    kind            TEXT    NOT NULL DEFAULT 'app'
                    CHECK (kind IN ('app', 'postgres', 'redis', 'mysql', 'mariadb', 'mongodb')),
    image           TEXT    NOT NULL,
    memory_mb       INTEGER NOT NULL,
    cpu_millis      INTEGER,
    -- Without a port here, the one that the image declares is used.
    port            INTEGER,
    health_path     TEXT,
    -- An app comes from an image or from a repository on GitHub.
    repo            TEXT,
    branch          TEXT,
    installation_id INTEGER,
    root_dir        TEXT    NOT NULL DEFAULT '',
    dockerfile      TEXT,
    auto_deploy     INTEGER NOT NULL DEFAULT 1,
    -- What the administrator asked for. What is really happening comes from
    -- Docker and is never stored here.
    stopped         INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL
) STRICT;
INSERT INTO new_apps (id, name, kind, image, memory_mb, cpu_millis, port, health_path, repo,
                      branch, installation_id, root_dir, dockerfile, auto_deploy, stopped,
                      created_at)
    SELECT id, name, kind, image, memory_mb, cpu_millis, port, health_path, repo,
           branch, installation_id, root_dir, dockerfile, auto_deploy, stopped,
           created_at FROM apps;
-- The number of an app that was deleted is never used again.
DELETE FROM sqlite_sequence WHERE name = 'new_apps';
INSERT INTO sqlite_sequence (name, seq)
    SELECT 'new_apps', seq FROM sqlite_sequence WHERE name = 'apps';
DROP TABLE apps;
ALTER TABLE new_apps RENAME TO apps;
COMMIT;
PRAGMA foreign_keys = ON;
