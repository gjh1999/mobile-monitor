package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

const (
	defaultEventLimit = 100
	maxEventLimit     = 1000
)

// ListEvents returns events after afterSeq from the retained history. When the
// requested range cannot be replayed, it returns history_expired with a fixed
// snapshot whose snapshot_seq is at least afterSeq.
func (s *Store) ListEvents(ctx context.Context, workspaceID, stream string, afterSeq int64, limit int, now time.Time, retention time.Duration) (*protocol.EventsResponse, *Error) {
	if err := protocol.ValidateStream(stream); err != nil {
		return nil, NewError("bad_request", err.Message, false, err.Details)
	}
	if afterSeq < 0 {
		return nil, NewError("bad_request", "after_seq must not be negative.", false, nil)
	}
	if limit <= 0 {
		limit = defaultEventLimit
	}
	if limit > maxEventLimit {
		limit = maxEventLimit
	}

	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin event read", err)
	}
	defer func() { _ = tx.Rollback() }()
	var one int
	if err := tx.QueryRowContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR SHARE`, workspaceID).Scan(&one); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for event read", err)
	}

	var headSeq, floorSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq, history_floor_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2`,
		workspaceID, stream,
	).Scan(&headSeq, &floorSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("bad_request", fmt.Sprintf("Stream %s is not registered for workspace %s.", stream, workspaceID), false, nil)
		}
		return nil, internalError("read stream head", err)
	}
	if afterSeq > headSeq {
		return nil, NewError("bad_request", fmt.Sprintf("after_seq %d is ahead of head_seq %d.", afterSeq, headSeq), false, map[string]any{"after_seq": afterSeq, "head_seq": headSeq})
	}
	if afterSeq < floorSeq {
		_ = tx.Rollback()
		snapshot, snapErr := s.EnsureSnapshotAtOrAfter(ctx, workspaceID, afterSeq, now, retention)
		if snapErr != nil {
			return nil, snapErr
		}
		headForDetails := headSeq
		if snapshot.SnapshotSeq > headForDetails {
			headForDetails = snapshot.SnapshotSeq
		}
		return nil, NewError("history_expired", fmt.Sprintf("Events after %d can no longer be replayed from retained history.", afterSeq), false, map[string]any{
			"stream":    stream,
			"after_seq": afterSeq,
			"head_seq":  headForDetails,
			"snapshot":  snapshot,
		})
	}

	rows, err := tx.QueryContext(ctx,
		`SELECT event_id, workspace_id, stream, seq, device_id, event_type, path, from_path,
		        base_version, new_version, from_base_version, from_new_version, sha256, size, deleted, timestamp
		   FROM sync_events
		  WHERE workspace_id = $1 AND stream = $2 AND seq > $3
		  ORDER BY seq
		  LIMIT $4`,
		workspaceID, stream, afterSeq, limit+1,
	)
	if err != nil {
		return nil, internalError("read events", err)
	}
	defer rows.Close()

	events := make([]protocol.Event, 0, limit)
	hasMore := false
	for rows.Next() {
		if len(events) == limit {
			hasMore = true
			break
		}
		event, err := scanEvent(rows)
		if err != nil {
			return nil, internalError("scan event", err)
		}
		events = append(events, event)
	}
	if err := rows.Err(); err != nil {
		return nil, internalError("iterate events", err)
	}
	if err := rows.Close(); err != nil {
		return nil, internalError("close events", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit event read", err)
	}
	return &protocol.EventsResponse{
		WorkspaceID: workspaceID,
		Stream:      stream,
		AfterSeq:    afterSeq,
		HeadSeq:     headSeq,
		Events:      events,
		HasMore:     hasMore,
	}, nil
}

type eventScanner interface {
	Scan(dest ...any) error
}

func scanEvent(scanner eventScanner) (protocol.Event, error) {
	var event protocol.Event
	var path, fromPath, sha sql.NullString
	var baseVersion, newVersion, fromBase, fromNew, size sql.NullInt64
	if err := scanner.Scan(&event.EventID, &event.WorkspaceID, &event.Stream, &event.Seq, &event.DeviceID,
		&event.EventType, &path, &fromPath, &baseVersion, &newVersion, &fromBase, &fromNew,
		&sha, &size, &event.Deleted, &event.Timestamp); err != nil {
		return event, err
	}
	if path.Valid {
		event.Path = path.String
	}
	if fromPath.Valid {
		event.FromPath = fromPath.String
	}
	if baseVersion.Valid {
		event.BaseVersion = baseVersion.Int64
	}
	if newVersion.Valid {
		event.NewVersion = newVersion.Int64
	}
	if fromBase.Valid {
		value := fromBase.Int64
		event.FromBaseVersion = &value
	}
	if fromNew.Valid {
		value := fromNew.Int64
		event.FromNewVersion = &value
	}
	if sha.Valid {
		value := sha.String
		event.SHA256 = &value
	}
	if size.Valid {
		event.Size = size.Int64
	}
	return event, nil
}

// Ack advances the authenticated device's contiguous cursor for one stream.
func (s *Store) Ack(ctx context.Context, workspaceID, deviceID, stream string, lastAckSeq int64, now time.Time) (*protocol.AckResponse, *Error) {
	if err := protocol.ValidateStream(stream); err != nil {
		return nil, NewError("bad_request", err.Message, false, err.Details)
	}
	if lastAckSeq < 0 {
		return nil, NewError("bad_request", "last_ack_seq must not be negative.", false, nil)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin ack", err)
	}
	defer func() { _ = tx.Rollback() }()

	var one int
	if err := tx.QueryRowContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR SHARE`, workspaceID).Scan(&one); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for ack", err)
	}
	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2`,
		workspaceID, stream,
	).Scan(&headSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("bad_request", fmt.Sprintf("Stream %s is not registered for workspace %s.", stream, workspaceID), false, nil)
		}
		return nil, internalError("read stream head for ack", err)
	}
	if lastAckSeq > headSeq {
		return nil, NewError("ack_ahead", fmt.Sprintf("last_ack_seq %d is ahead of head_seq %d.", lastAckSeq, headSeq), false, map[string]any{
			"last_ack_seq": lastAckSeq,
			"head_seq":     headSeq,
		})
	}

	var previous int64
	err = tx.QueryRowContext(ctx,
		`SELECT last_ack_seq FROM device_cursors WHERE workspace_id = $1 AND device_id = $2 AND stream = $3 FOR UPDATE`,
		workspaceID, deviceID, stream,
	).Scan(&previous)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return nil, internalError("read device cursor", err)
	}
	if lastAckSeq < previous {
		return nil, NewError("ack_regression", fmt.Sprintf("last_ack_seq %d is behind the saved cursor %d.", lastAckSeq, previous), false, map[string]any{
			"previous_ack_seq": previous,
			"last_ack_seq":     lastAckSeq,
		})
	}
	advanced := lastAckSeq > previous
	if advanced {
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO device_cursors(workspace_id, device_id, stream, last_ack_seq, updated_at)
			 VALUES ($1,$2,$3,$4,$5)
			 ON CONFLICT (workspace_id, device_id, stream) DO UPDATE
			 SET last_ack_seq = EXCLUDED.last_ack_seq, updated_at = EXCLUDED.updated_at`,
			workspaceID, deviceID, stream, lastAckSeq, unix(now),
		); err != nil {
			return nil, internalError("advance device cursor", err)
		}
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit ack", err)
	}
	return &protocol.AckResponse{
		Stream:         stream,
		PreviousAckSeq: previous,
		LastAckSeq:     lastAckSeq,
		Advanced:       advanced,
		HeadSeq:        headSeq,
	}, nil
}

// Cursor returns the saved cursor for tests and evidence dumps.
func (s *Store) Cursor(ctx context.Context, workspaceID, deviceID, stream string) (int64, error) {
	var value int64
	err := s.db.QueryRowContext(ctx,
		`SELECT last_ack_seq FROM device_cursors WHERE workspace_id = $1 AND device_id = $2 AND stream = $3`,
		workspaceID, deviceID, stream,
	).Scan(&value)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return value, err
}
