package store

import (
	"context"
	"encoding/json"
	"fmt"
)

// DumpState returns a JSON-friendly snapshot of the durable database state for
// one workspace. It is used by tests and evidence collection.
func (s *Store) DumpState(ctx context.Context, workspaceID string) (map[string]any, error) {
	state := map[string]any{}

	workspace, err := s.queryRows(ctx,
		`SELECT workspace_id, tenant_id, branch, fencing_token, quota_bytes, used_bytes
		   FROM workspaces WHERE workspace_id = $1`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["workspace"] = workspace

	streams, err := s.queryRows(ctx,
		`SELECT workspace_id, stream, head_seq, history_floor_seq
		   FROM workspace_streams WHERE workspace_id = $1 ORDER BY stream`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["streams"] = streams

	files, err := s.queryRows(ctx,
		`SELECT path, version, sha256, size, deleted
		   FROM workspace_files WHERE workspace_id = $1 ORDER BY path COLLATE "C"`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["files"] = files

	objects, err := s.queryRows(ctx,
		`SELECT sha256, size, state, purged_at
		   FROM objects WHERE workspace_id = $1 ORDER BY sha256`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["objects"] = objects

	lease, err := s.queryRows(ctx,
		`SELECT lease_id, device_id, fencing_token, expires_at, ttl_seconds, released_at
		   FROM workspace_leases WHERE workspace_id = $1`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["lease"] = lease

	receipts, err := s.queryRows(ctx,
		`SELECT operation_id, device_id, branch, request_digest, status, result, event_id, stream, seq, committed_at
		   FROM operation_receipts WHERE workspace_id = $1 ORDER BY seq`, workspaceID)
	if err != nil {
		return nil, err
	}
	for _, receipt := range receipts {
		if raw, ok := receipt["result"].(string); ok {
			var decoded any
			if json.Unmarshal([]byte(raw), &decoded) == nil {
				receipt["result"] = decoded
			}
		}
	}
	state["receipts"] = receipts

	events, err := s.queryRows(ctx,
		`SELECT event_id, stream, seq, device_id, event_type, path, from_path,
		        base_version, new_version, from_base_version, from_new_version, sha256, size, deleted, timestamp
		   FROM sync_events WHERE workspace_id = $1 ORDER BY stream, seq`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["events"] = events

	cursors, err := s.queryRows(ctx,
		`SELECT device_id, stream, last_ack_seq FROM device_cursors
		  WHERE workspace_id = $1 ORDER BY device_id, stream`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["cursors"] = cursors

	snapshots, err := s.queryRows(ctx,
		`SELECT snapshot_id, snapshot_seq, head_seq, retention_until, created_at
		   FROM workspace_snapshots WHERE workspace_id = $1 ORDER BY snapshot_seq`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["snapshots"] = snapshots

	entries, err := s.queryRows(ctx,
		`SELECT snapshot_id, path, version, sha256, size, deleted
		   FROM snapshot_entries WHERE workspace_id = $1 ORDER BY snapshot_id, path COLLATE "C"`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["snapshot_entries"] = entries

	versions, err := s.queryRows(ctx,
		`SELECT path, version, sha256, size, deleted, event_seq
		   FROM file_versions WHERE workspace_id = $1 ORDER BY path COLLATE "C", version`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["file_versions"] = versions

	conversationThreads, err := s.queryRows(ctx,
		`SELECT workspace_id, thread_id, head_seq, created_at, updated_at
		   FROM conversation_threads WHERE workspace_id = $1 ORDER BY thread_id COLLATE "C"`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["conversation_threads"] = conversationThreads

	conversationEvents, err := s.queryRows(ctx,
		`SELECT event_id, thread_id, seq, device_id, source_event_id, turn_id, item_id,
		        kind, role, content, status, timestamp, content_sha256, committed_at
		   FROM conversation_events WHERE workspace_id = $1 ORDER BY thread_id COLLATE "C", seq`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["conversation_events"] = conversationEvents

	conversationDeletions, err := s.queryRows(ctx,
		`SELECT thread_id, deletion_id, seq, summary_sha256, target_thread_id, target_item_id,
		        source_device_id, created_at
		   FROM conversation_deletions WHERE workspace_id = $1 ORDER BY thread_id COLLATE "C"`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["conversation_deletions"] = conversationDeletions

	conversationAcks, err := s.queryRows(ctx,
		`SELECT thread_id, deletion_id, device_id, acked_at
		   FROM conversation_deletion_acks WHERE workspace_id = $1
		  ORDER BY thread_id COLLATE "C", device_id COLLATE "C"`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["conversation_deletion_acks"] = conversationAcks

	handoffs, err := s.queryRows(ctx,
		`SELECT handoff_id, source_device_id, target_device_id, branch, base_commit, state,
		        fencing_token, lease_id, lease_expires_at, snapshot_id, file_cursor,
		        manifest_sha256, inventory_sha256, inventory, blockers, abnormal_reason,
		        created_at, updated_at
		   FROM handoff_records WHERE workspace_id = $1 ORDER BY created_at, handoff_id`, workspaceID)
	if err != nil {
		return nil, err
	}
	for _, handoff := range handoffs {
		for _, column := range []string{"inventory", "blockers"} {
			if raw, ok := handoff[column].(string); ok {
				var decoded any
				if json.Unmarshal([]byte(raw), &decoded) == nil {
					handoff[column] = decoded
				}
			}
		}
	}
	state["handoffs"] = handoffs

	handoffOperations, err := s.queryRows(ctx,
		`SELECT handoff_id, operation_id, action, request_digest, response, created_at
		   FROM handoff_operations WHERE workspace_id = $1
		  ORDER BY created_at, handoff_id, operation_id`, workspaceID)
	if err != nil {
		return nil, err
	}
	for _, operation := range handoffOperations {
		if raw, ok := operation["response"].(string); ok {
			var decoded any
			if json.Unmarshal([]byte(raw), &decoded) == nil {
				operation["response"] = decoded
			}
		}
	}
	state["handoff_operations"] = handoffOperations

	approvalRequests, err := s.queryRows(ctx,
		`SELECT request_id, thread_id, source_device_id, expires_at, created_at
		   FROM approval_requests WHERE workspace_id = $1 ORDER BY created_at, request_id`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["approval_requests"] = approvalRequests

	approvalDecisions, err := s.queryRows(ctx,
		`SELECT request_id, decision_id, thread_id, source_device_id, fencing_token,
		        decision, execution, native_verified, decided_at, reported_at
		   FROM approval_decisions WHERE workspace_id = $1
		  ORDER BY decided_at, request_id, decision_id`, workspaceID)
	if err != nil {
		return nil, err
	}
	state["approval_decisions"] = approvalDecisions

	return state, nil
}

func (s *Store) queryRows(ctx context.Context, query string, args ...any) ([]map[string]any, error) {
	rows, err := s.db.QueryContext(ctx, query, args...)
	if err != nil {
		return nil, fmt.Errorf("query state: %w", err)
	}
	defer rows.Close()
	columns, err := rows.Columns()
	if err != nil {
		return nil, err
	}
	result := make([]map[string]any, 0)
	for rows.Next() {
		values := make([]any, len(columns))
		pointers := make([]any, len(columns))
		for i := range values {
			pointers[i] = &values[i]
		}
		if err := rows.Scan(pointers...); err != nil {
			return nil, err
		}
		row := make(map[string]any, len(columns))
		for i, column := range columns {
			switch value := values[i].(type) {
			case []byte:
				row[column] = string(value)
			default:
				row[column] = value
			}
		}
		result = append(result, row)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return result, nil
}
