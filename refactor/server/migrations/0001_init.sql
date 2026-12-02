-- LANXI P1 coordination schema.
-- Timestamps are UTC seconds since the Unix epoch.

CREATE TABLE IF NOT EXISTS schema_migrations (
    version    integer PRIMARY KEY,
    applied_at bigint  NOT NULL
);

CREATE TABLE IF NOT EXISTS tenants (
    tenant_id  text PRIMARY KEY,
    created_at bigint NOT NULL
);

CREATE TABLE IF NOT EXISTS devices (
    device_id    text PRIMARY KEY,
    tenant_id    text NOT NULL REFERENCES tenants(tenant_id) ON DELETE CASCADE,
    token_sha256 text NOT NULL UNIQUE,
    created_at   bigint NOT NULL
);

CREATE TABLE IF NOT EXISTS workspaces (
    workspace_id  text PRIMARY KEY,
    tenant_id     text NOT NULL REFERENCES tenants(tenant_id) ON DELETE CASCADE,
    branch        text NOT NULL,
    fencing_token bigint NOT NULL DEFAULT 0,
    quota_bytes   bigint NOT NULL,
    used_bytes    bigint NOT NULL DEFAULT 0,
    created_at    bigint NOT NULL,
    CHECK (fencing_token >= 0),
    CHECK (quota_bytes >= 0),
    CHECK (used_bytes >= 0)
);

CREATE TABLE IF NOT EXISTS workspace_members (
    workspace_id text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    device_id    text NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    role         text NOT NULL DEFAULT 'writer',
    PRIMARY KEY (workspace_id, device_id)
);

CREATE TABLE IF NOT EXISTS workspace_streams (
    workspace_id      text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    stream            text NOT NULL,
    head_seq          bigint NOT NULL DEFAULT 0,
    history_floor_seq bigint NOT NULL DEFAULT 0,
    PRIMARY KEY (workspace_id, stream),
    CHECK (head_seq >= 0),
    CHECK (history_floor_seq >= 0),
    CHECK (history_floor_seq <= head_seq)
);

CREATE TABLE IF NOT EXISTS workspace_files (
    workspace_id text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    path         text NOT NULL,
    version      bigint NOT NULL,
    sha256       text,
    size         bigint NOT NULL DEFAULT 0,
    deleted      boolean NOT NULL,
    updated_at   bigint NOT NULL,
    PRIMARY KEY (workspace_id, path),
    CHECK (version >= 1),
    CHECK (size >= 0)
);

CREATE TABLE IF NOT EXISTS file_versions (
    workspace_id text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    path         text NOT NULL,
    version      bigint NOT NULL,
    sha256       text,
    size         bigint NOT NULL DEFAULT 0,
    deleted      boolean NOT NULL,
    event_seq    bigint NOT NULL DEFAULT 0,
    created_at   bigint NOT NULL,
    PRIMARY KEY (workspace_id, path, version),
    CHECK (version >= 1),
    CHECK (size >= 0)
);

CREATE TABLE IF NOT EXISTS objects (
    workspace_id text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    sha256       text NOT NULL,
    size         bigint NOT NULL,
    state        text NOT NULL DEFAULT 'ready',
    created_at   bigint NOT NULL,
    purged_at    bigint,
    PRIMARY KEY (workspace_id, sha256),
    CHECK (state IN ('ready', 'purged')),
    CHECK (size >= 0)
);

CREATE TABLE IF NOT EXISTS workspace_leases (
    workspace_id  text PRIMARY KEY REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    lease_id      text NOT NULL,
    device_id     text NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    fencing_token bigint NOT NULL,
    expires_at    bigint NOT NULL,
    ttl_seconds   integer NOT NULL,
    released_at   bigint,
    updated_at    bigint NOT NULL,
    CHECK (fencing_token >= 0),
    CHECK (ttl_seconds > 0)
);

CREATE TABLE IF NOT EXISTS operation_receipts (
    workspace_id   text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    operation_id   text NOT NULL,
    device_id      text NOT NULL,
    branch         text NOT NULL,
    request_digest text NOT NULL,
    status         text NOT NULL,
    result         jsonb NOT NULL,
    event_id       text NOT NULL,
    stream         text NOT NULL,
    seq            bigint NOT NULL,
    committed_at   bigint NOT NULL,
    PRIMARY KEY (workspace_id, operation_id)
);

CREATE TABLE IF NOT EXISTS sync_events (
    workspace_id      text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    stream            text NOT NULL,
    seq               bigint NOT NULL,
    event_id          text NOT NULL UNIQUE,
    device_id         text NOT NULL,
    event_type        text NOT NULL,
    path              text,
    from_path         text,
    base_version      bigint,
    new_version       bigint,
    from_base_version bigint,
    from_new_version  bigint,
    sha256            text,
    size              bigint,
    deleted           boolean NOT NULL DEFAULT false,
    timestamp         bigint NOT NULL,
    PRIMARY KEY (workspace_id, stream, seq),
    CHECK (seq >= 1)
);

CREATE TABLE IF NOT EXISTS device_cursors (
    workspace_id text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    device_id    text NOT NULL REFERENCES devices(device_id) ON DELETE CASCADE,
    stream       text NOT NULL,
    last_ack_seq bigint NOT NULL DEFAULT 0,
    updated_at   bigint NOT NULL,
    PRIMARY KEY (workspace_id, device_id, stream),
    CHECK (last_ack_seq >= 0)
);

CREATE TABLE IF NOT EXISTS workspace_snapshots (
    workspace_id    text NOT NULL REFERENCES workspaces(workspace_id) ON DELETE CASCADE,
    snapshot_id     text NOT NULL,
    snapshot_seq    bigint NOT NULL,
    head_seq        bigint NOT NULL,
    retention_until bigint NOT NULL,
    created_at      bigint NOT NULL,
    PRIMARY KEY (workspace_id, snapshot_id),
    UNIQUE (workspace_id, snapshot_seq),
    CHECK (snapshot_seq >= 0),
    CHECK (head_seq >= snapshot_seq)
);

CREATE TABLE IF NOT EXISTS snapshot_entries (
    workspace_id text NOT NULL,
    snapshot_id  text NOT NULL,
    path         text NOT NULL,
    version      bigint NOT NULL,
    sha256       text,
    size         bigint NOT NULL DEFAULT 0,
    deleted      boolean NOT NULL,
    PRIMARY KEY (workspace_id, snapshot_id, path),
    FOREIGN KEY (workspace_id, snapshot_id)
        REFERENCES workspace_snapshots(workspace_id, snapshot_id) ON DELETE CASCADE,
    CHECK (version >= 0),
    CHECK (size >= 0)
);

CREATE INDEX IF NOT EXISTS sync_events_stream_idx
    ON sync_events (workspace_id, stream, seq);

CREATE INDEX IF NOT EXISTS file_versions_event_idx
    ON file_versions (workspace_id, event_seq);

CREATE INDEX IF NOT EXISTS operation_receipts_seq_idx
    ON operation_receipts (workspace_id, seq);

CREATE INDEX IF NOT EXISTS snapshot_entries_path_idx
    ON snapshot_entries (workspace_id, snapshot_id, path);

CREATE INDEX IF NOT EXISTS workspace_snapshots_retention_idx
    ON workspace_snapshots (workspace_id, retention_until);
