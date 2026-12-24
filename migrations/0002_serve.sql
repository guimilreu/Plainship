ALTER TABLE apps ADD COLUMN cpu_millis INTEGER;
-- Without a port here, the one that the image declares is used.
ALTER TABLE apps ADD COLUMN port INTEGER;
ALTER TABLE apps ADD COLUMN health_path TEXT;

-- The port this version answers on, once it is known.
ALTER TABLE deploys ADD COLUMN port INTEGER;

CREATE TABLE env (
    app_id INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    key    TEXT    NOT NULL,
    -- Encrypted with the key in the data directory.
    value  BLOB    NOT NULL,
    PRIMARY KEY (app_id, key)
) STRICT;

CREATE TABLE domains (
    name   TEXT PRIMARY KEY,
    -- NULL is the panel itself.
    app_id INTEGER REFERENCES apps (id) ON DELETE CASCADE
) STRICT;

CREATE INDEX domains_by_app ON domains (app_id);
