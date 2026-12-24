-- Usage over time. Target 0 is the server, and the others are apps.
CREATE TABLE samples (
    target       INTEGER NOT NULL,
    -- Seconds that this row describes. Old rows describe longer periods.
    resolution   INTEGER NOT NULL,
    at           INTEGER NOT NULL,
    -- Thousandths of a CPU core. The highest value is kept next to the
    -- average, because a short peak is often what explains a crash.
    cpu          INTEGER NOT NULL,
    cpu_peak     INTEGER NOT NULL,
    cpu_limit    INTEGER NOT NULL,
    -- Bytes.
    memory       INTEGER NOT NULL,
    memory_peak  INTEGER NOT NULL,
    memory_limit INTEGER NOT NULL,
    disk         INTEGER NOT NULL,
    disk_limit   INTEGER NOT NULL,
    -- Bytes per second.
    received     INTEGER NOT NULL,
    sent         INTEGER NOT NULL,
    read         INTEGER NOT NULL,
    written      INTEGER NOT NULL,
    PRIMARY KEY (target, resolution, at)
) STRICT, WITHOUT ROWID;

-- One row each time that an app changes state.
CREATE TABLE states (
    app_id INTEGER NOT NULL,
    at     INTEGER NOT NULL,
    state  TEXT    NOT NULL,
    up     INTEGER NOT NULL,
    reason TEXT,
    PRIMARY KEY (app_id, at)
) STRICT, WITHOUT ROWID;

-- Problems that someone was told about. The row goes when the problem does.
CREATE TABLE open_alerts (
    key   TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    at    INTEGER NOT NULL
) STRICT;
