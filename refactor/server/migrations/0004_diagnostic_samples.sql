CREATE TABLE diagnostic_samples (
    workspace_id text NOT NULL,
    thread_id text NOT NULL,
    seq bigint NOT NULL,
    kind text NOT NULL CHECK (kind IN ('message', 'tool_call', 'tool_result', 'approval', 'turn_status')),
    expires_at bigint NOT NULL,
    PRIMARY KEY (workspace_id, thread_id, seq),
    FOREIGN KEY (workspace_id, thread_id, seq)
        REFERENCES conversation_events (workspace_id, thread_id, seq) ON DELETE CASCADE
);

CREATE INDEX diagnostic_samples_expiry ON diagnostic_samples (workspace_id, expires_at);
