-- LANXI P3 handoff state machine, idempotent operation receipts and
-- source-side approval decisions with execution receipts.
-- Timestamps are UTC seconds since the Unix epoch.

CREATE TABLE IF NOT EXISTS handoff_records (
    workspace_id     text   NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    handoff_id       text   NOT NULL,
    source_device_id text   NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    target_device_id text   NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    branch           text   NOT NULL,
    base_commit      text   NOT NULL,
    state            text   NOT NULL,
    fencing_token    bigint NOT NULL,
    lease_id         text,
    lease_expires_at bigint,
    snapshot_id      text,
    file_cursor      bigint,
    manifest_sha256  text,
    inventory_sha256 text,
    inventory        jsonb  NOT NULL DEFAULT '{}'::jsonb,
    blockers         jsonb  NOT NULL DEFAULT '[]'::jsonb,
    abnormal_reason  text,
    created_at       bigint NOT NULL,
    updated_at       bigint NOT NULL,
    PRIMARY KEY (workspace_id, handoff_id),
    CHECK (state IN ('QUIESCING', 'SYNCING', 'SNAPSHOT_COMMITTED', 'LEASE_RELEASED',
                     'TARGET_ACQUIRED', 'RECONCILING', 'ACTIVE', 'LEASE_EXPIRED')),
    CHECK (fencing_token >= 0)
);

-- At most one handoff may be in flight. ACTIVE and LEASE_EXPIRED are terminal:
-- a new handoff may start only after the previous one completed or was
-- recorded as an abnormal interruption.
CREATE UNIQUE INDEX IF NOT EXISTS handoff_records_one_in_progress
    ON handoff_records (workspace_id)
    WHERE state IN ('QUIESCING', 'SYNCING', 'SNAPSHOT_COMMITTED', 'LEASE_RELEASED',
                    'TARGET_ACQUIRED', 'RECONCILING');

CREATE INDEX IF NOT EXISTS handoff_records_state_idx
    ON handoff_records (workspace_id, state);

CREATE TABLE IF NOT EXISTS handoff_operations (
    workspace_id   text   NOT NULL,
    handoff_id     text   NOT NULL,
    operation_id   text   NOT NULL,
    request_digest text   NOT NULL,
    action         text   NOT NULL,
    response       jsonb  NOT NULL,
    created_at     bigint NOT NULL,
    PRIMARY KEY (workspace_id, handoff_id, operation_id),
    FOREIGN KEY (workspace_id, handoff_id)
        REFERENCES handoff_records(workspace_id, handoff_id) ON DELETE CASCADE,
    CHECK (action IN ('begin', 'inventory', 'commit_snapshot', 'release',
                      'acquire', 'reconcile', 'verify'))
);

CREATE TABLE IF NOT EXISTS approval_requests (
    workspace_id     text   NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    request_id       text   NOT NULL,
    thread_id        text   NOT NULL,
    source_device_id text   NOT NULL,
    expires_at       bigint NOT NULL,
    created_at       bigint NOT NULL,
    PRIMARY KEY (workspace_id, request_id)
);

CREATE INDEX IF NOT EXISTS approval_requests_thread_idx
    ON approval_requests (workspace_id, thread_id);

CREATE TABLE IF NOT EXISTS approval_decisions (
    workspace_id     text   NOT NULL,
    request_id       text   NOT NULL,
    decision_id      text   NOT NULL,
    thread_id        text   NOT NULL,
    source_device_id text   NOT NULL,
    fencing_token    bigint NOT NULL,
    decision         text   NOT NULL,
    execution        text   NOT NULL DEFAULT 'pending',
    native_verified  boolean NOT NULL DEFAULT false,
    decided_at       bigint NOT NULL,
    reported_at      bigint,
    PRIMARY KEY (workspace_id, request_id, decision_id),
    -- One request has at most one decision. A retry with the same decision_id
    -- returns the original record; any other decision is a conflict.
    UNIQUE (workspace_id, request_id),
    FOREIGN KEY (workspace_id, request_id)
        REFERENCES approval_requests(workspace_id, request_id) ON DELETE CASCADE,
    CHECK (decision IN ('accept_once', 'deny')),
    CHECK (execution IN ('pending', 'executed', 'rejected', 'unknown')),
    CHECK (fencing_token >= 0)
);
