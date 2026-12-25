-- Conversations with the assistant. What was said is encrypted, because logs
-- and names of apps end up in there.
CREATE TABLE conversations (
    -- Never used again, because the encrypted values depend on it.
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    title      BLOB    NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE conversation_items (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    conversation_id INTEGER NOT NULL REFERENCES conversations (id) ON DELETE CASCADE,
    -- A message, a step of the model, or a request to the panel, as JSON.
    content         BLOB    NOT NULL
) STRICT;
CREATE INDEX conversation_items_by_conversation ON conversation_items (conversation_id, id);

-- What other programs use to reach the panel through MCP.
CREATE TABLE access_tokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    name         TEXT    NOT NULL,
    token_hash   BLOB    NOT NULL UNIQUE,
    created_at   INTEGER NOT NULL,
    last_used_at INTEGER
) STRICT;

-- Requests that wait for a person, exactly as they will run.
CREATE TABLE approvals (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Who asked: a conversation, or a program with a token.
    conversation_id INTEGER REFERENCES conversations (id) ON DELETE CASCADE,
    token_id        INTEGER REFERENCES access_tokens (id) ON DELETE CASCADE,
    request         BLOB    NOT NULL,
    status          TEXT    NOT NULL DEFAULT 'pending'
                    CHECK (status IN ('pending', 'running', 'done', 'failed', 'canceled')),
    answer          BLOB,
    expires_at      INTEGER NOT NULL,
    CHECK ((conversation_id IS NULL) <> (token_id IS NULL))
) STRICT;
CREATE INDEX approvals_by_status ON approvals (status, expires_at);

-- What the models used, by month like '2026-12'.
CREATE TABLE assistant_usage (
    month         TEXT    NOT NULL,
    provider      TEXT    NOT NULL,
    model         TEXT    NOT NULL,
    input_tokens  INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    -- In dollars, without the calls whose price nobody knew.
    cost          REAL    NOT NULL,
    unpriced      INTEGER NOT NULL,
    PRIMARY KEY (month, provider, model)
) STRICT;
