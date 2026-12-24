CREATE TABLE logs (
    id        INTEGER PRIMARY KEY,
    app_id    INTEGER NOT NULL,
    deploy_id INTEGER NOT NULL,
    -- Nanoseconds since the Unix epoch, as precise as Docker is, because this
    -- is how a line that was already stored is recognized.
    at        INTEGER NOT NULL,
    error     INTEGER NOT NULL,
    text      TEXT    NOT NULL
) STRICT;

CREATE INDEX logs_by_app ON logs (app_id, at);

-- Where reading continues after the panel starts again.
CREATE TABLE cursors (
    container TEXT    PRIMARY KEY,
    app_id    INTEGER NOT NULL,
    at        INTEGER NOT NULL
) STRICT;
