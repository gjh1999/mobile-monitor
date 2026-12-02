-- LANXI P2 conversation mirror, tombstone and device acknowledgement schema.
-- Timestamps are UTC seconds since the Unix epoch.
-- The tombstone is keyed by workspace and original thread ID and is kept after
-- the thread events and device acknowledgements are removed.

CREATE TABLE IF NOT EXISTS conversation_threads (
    workspace_id text   NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    thread_id    text   NOT NULL,
    head_seq     bigint NOT NULL DEFAULT 0,
    created_at   bigint NOT NULL,
    updated_at   bigint NOT NULL,
    PRIMARY KEY (workspace_id, thread_id),
    CHECK (head_seq >= 0)
);

CREATE TABLE IF NOT EXISTS conversation_events (
    workspace_id    text   NOT NULL,
    thread_id       text   NOT NULL,
    seq             bigint NOT NULL,
    event_id        text   NOT NULL UNIQUE,
    device_id       text   NOT NULL,
    source_event_id text   NOT NULL,
    turn_id         text   NOT NULL,
    item_id         text   NOT NULL,
    kind            text   NOT NULL,
    role            text   NOT NULL,
    content         text   NOT NULL,
    status          text   NOT NULL,
    timestamp       bigint NOT NULL,
    content_sha256  text   NOT NULL,
    request_digest  text   NOT NULL,
    committed_at    bigint NOT NULL,
    PRIMARY KEY (workspace_id, thread_id, seq),
    UNIQUE (workspace_id, thread_id, device_id, source_event_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    CHECK (seq >= 1),
    CHECK (timestamp >= 0),
    CHECK (kind IN ('message', 'tool_call', 'tool_result', 'approval', 'turn_status'))
);

CREATE INDEX IF NOT EXISTS conversation_events_item_idx
    ON conversation_events (workspace_id, thread_id, item_id, seq);

CREATE TABLE IF NOT EXISTS conversation_deletions (
    workspace_id     text   NOT NULL,
    thread_id        text   NOT NULL,
    deletion_id      text   NOT NULL,
    seq              bigint NOT NULL,
    summary_sha256   text   NOT NULL,
    target_thread_id text   NOT NULL,
    target_item_id   text   NOT NULL,
    request_digest   text   NOT NULL,
    source_device_id text   NOT NULL,
    created_at       bigint NOT NULL,
    PRIMARY KEY (workspace_id, thread_id),
    UNIQUE (workspace_id, thread_id, deletion_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES conversation_threads(workspace_id, thread_id) ON DELETE CASCADE,
    CHECK (seq >= 1),
    CHECK (target_thread_id <> thread_id)
);

CREATE TABLE IF NOT EXISTS conversation_deletion_acks (
    workspace_id text   NOT NULL,
    thread_id    text   NOT NULL,
    deletion_id  text   NOT NULL,
    device_id    text   NOT NULL,
    acked_at     bigint NOT NULL,
    PRIMARY KEY (workspace_id, thread_id, device_id),
    FOREIGN KEY (workspace_id, thread_id)
        REFERENCES conversation_deletions(workspace_id, thread_id) ON DELETE CASCADE,
    CHECK (acked_at >= 0)
);
