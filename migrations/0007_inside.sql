-- Commands that run inside the container of an app, again and again.
CREATE TABLE tasks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    app_id     INTEGER NOT NULL REFERENCES apps (id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    command    TEXT    NOT NULL,
    -- The five fields of cron, in UTC.
    cron       TEXT    NOT NULL,
    -- How long a run can take.
    minutes    INTEGER NOT NULL,
    paused     INTEGER NOT NULL,
    -- When it runs next. It moves in the same step that writes down a run, so
    -- a panel that stops in between neither forgets one nor repeats it.
    next_at    INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;
CREATE UNIQUE INDEX one_task_with_a_name ON tasks (app_id, name);

CREATE TABLE task_runs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id     INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    scheduled   INTEGER NOT NULL,
    -- 'skipped' is for a time that came when it could not run.
    status      TEXT    NOT NULL
                CHECK (status IN ('active', 'succeeded', 'failed', 'canceled', 'skipped')),
    -- How many times in a row it was skipped for the same reason.
    times       INTEGER NOT NULL DEFAULT 1,
    -- Where it runs and what marks its programs, to find them after a restart.
    container   TEXT    NOT NULL,
    session     TEXT    NOT NULL,
    exit_code   INTEGER,
    output      TEXT    NOT NULL DEFAULT '',
    truncated   INTEGER NOT NULL DEFAULT 0,
    error       TEXT,
    started_at  INTEGER NOT NULL,
    finished_at INTEGER
) STRICT;
CREATE INDEX task_runs_by_task ON task_runs (task_id, id DESC);
CREATE UNIQUE INDEX one_active_run ON task_runs (task_id) WHERE status = 'active';
