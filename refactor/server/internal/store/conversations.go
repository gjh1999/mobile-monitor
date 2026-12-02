package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

// conversationEventColumns is shared by the idempotent replay read and the
// event list read.
const conversationEventColumns = `event_id, workspace_id, thread_id, seq, device_id, source_event_id,
	turn_id, item_id, kind, role, content, status, timestamp, content_sha256, committed_at`

const conversationDeletionColumns = `workspace_id, thread_id, deletion_id, seq, summary_sha256,
	target_thread_id, target_item_id, source_device_id, created_at`

// AppendConversationResult is the durable receipt returned for a first write
// or an idempotent replay.
type AppendConversationResult struct {
	Event    protocol.ConversationEvent
	Replayed bool
}

// DeleteConversationResult carries the tombstone and the replay flag.
type DeleteConversationResult struct {
	Deletion protocol.ConversationDeletion
	Replayed bool
}

type storedConversationEvent struct {
	Event         protocol.ConversationEvent
	RequestDigest string
}

// AppendConversationEvent allocates the next per-thread sequence, stores the
// mirror event and advances the thread projection in one transaction. The
// thread row lock serializes concurrent writers and deletion.
func (s *Store) AppendConversationEvent(ctx context.Context, device *Device, req *protocol.ConversationEventRequest, digest string, now time.Time, sample bool) (*AppendConversationResult, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin conversation event transaction", err)
	}
	defer func() { _ = tx.Rollback() }()
	if sample {
		if err := lockDiagnosticQuota(ctx, tx, req.WorkspaceID); err != nil {
			return nil, err
		}
	}

	if _, err := tx.ExecContext(ctx,
		`INSERT INTO conversation_threads(workspace_id, thread_id, head_seq, created_at, updated_at)
		 VALUES ($1, $2, 0, $3, $3)
		 ON CONFLICT (workspace_id, thread_id) DO NOTHING`,
		req.WorkspaceID, req.ThreadID, unix(now),
	); err != nil {
		return nil, internalError("ensure conversation thread", err)
	}

	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq FROM conversation_threads
		  WHERE workspace_id = $1 AND thread_id = $2 FOR UPDATE`,
		req.WorkspaceID, req.ThreadID,
	).Scan(&headSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, internalError("lock conversation thread", fmt.Errorf("thread row missing after upsert"))
		}
		return nil, internalError("lock conversation thread", err)
	}

	tombstone, tombstoneErr := readConversationDeletionTx(ctx, tx, req.WorkspaceID, req.ThreadID)
	if tombstoneErr != nil {
		return nil, tombstoneErr
	}
	if tombstone != nil {
		return nil, conversationDeletedError(tombstone)
	}

	existing, existingErr := readConversationEventBySourceTx(ctx, tx, req.WorkspaceID, req.ThreadID, device.ID, req.SourceEventID)
	if existingErr != nil {
		return nil, existingErr
	}
	if existing != nil {
		if existing.RequestDigest == digest {
			return &AppendConversationResult{Event: existing.Event, Replayed: true}, nil
		}
		return nil, NewError("event_id_conflict",
			fmt.Sprintf("source_event_id %s is already bound to a different payload.", req.SourceEventID), false,
			map[string]any{
				"thread_id":                req.ThreadID,
				"source_event_id":          req.SourceEventID,
				"existing_request_digest":  existing.RequestDigest,
				"submitted_request_digest": digest,
				"receipt":                  existing.Event,
			})
	}

	event := protocol.ConversationEvent{
		EventID:       conversationEventID(req.WorkspaceID, req.ThreadID, headSeq+1),
		WorkspaceID:   req.WorkspaceID,
		ThreadID:      req.ThreadID,
		Seq:           headSeq + 1,
		DeviceID:      device.ID,
		SourceEventID: req.SourceEventID,
		TurnID:        req.TurnID,
		ItemID:        req.ItemID,
		Kind:          req.Kind,
		Role:          req.Role,
		Content:       req.Content,
		Status:        req.Status,
		Timestamp:     req.Timestamp,
		ContentSHA256: protocol.ContentSHA256(req.Content),
		CommittedAt:   unix(now),
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO conversation_events(
		     workspace_id, thread_id, seq, event_id, device_id, source_event_id, turn_id, item_id,
		     kind, role, content, status, timestamp, content_sha256, request_digest, committed_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)`,
		event.WorkspaceID, event.ThreadID, event.Seq, event.EventID, event.DeviceID,
		event.SourceEventID, event.TurnID, event.ItemID, event.Kind, event.Role,
		event.Content, event.Status, event.Timestamp, event.ContentSHA256, digest, event.CommittedAt,
	); err != nil {
		return nil, internalError("insert conversation event", err)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE conversation_threads SET head_seq = $3, updated_at = $4
		  WHERE workspace_id = $1 AND thread_id = $2`,
		event.WorkspaceID, event.ThreadID, event.Seq, unix(now),
	); err != nil {
		return nil, internalError("advance conversation thread", err)
	}
	if sample {
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO diagnostic_samples (workspace_id, thread_id, seq, kind, expires_at)
			 VALUES ($1, $2, $3, $4, $5)`,
			event.WorkspaceID, event.ThreadID, event.Seq, event.Kind, unix(now.Add(24*time.Hour)),
		); err != nil {
			return nil, internalError("record diagnostic sample", err)
		}
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit conversation event", err)
	}
	return &AppendConversationResult{Event: event}, nil
}

// ListConversations returns active thread projections and durable tombstones
// from one committed snapshot.
func (s *Store) ListConversations(ctx context.Context, workspaceID string) (*protocol.ConversationListResponse, *Error) {
	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin conversation list", err)
	}
	defer func() { _ = tx.Rollback() }()

	rows, err := tx.QueryContext(ctx,
		`SELECT t.workspace_id, t.thread_id, t.head_seq, t.created_at, t.updated_at
		   FROM conversation_threads t
		  WHERE t.workspace_id = $1
		    AND NOT EXISTS (
		        SELECT 1 FROM conversation_deletions d
		         WHERE d.workspace_id = t.workspace_id AND d.thread_id = t.thread_id)
		  ORDER BY t.thread_id COLLATE "C"`,
		workspaceID,
	)
	if err != nil {
		return nil, internalError("list conversation threads", err)
	}
	conversations := make([]protocol.ConversationSummary, 0)
	for rows.Next() {
		var item protocol.ConversationSummary
		if err := rows.Scan(&item.WorkspaceID, &item.ThreadID, &item.HeadSeq, &item.CreatedAt, &item.UpdatedAt); err != nil {
			_ = rows.Close()
			return nil, internalError("scan conversation thread", err)
		}
		conversations = append(conversations, item)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return nil, internalError("iterate conversation threads", err)
	}
	if err := rows.Close(); err != nil {
		return nil, internalError("close conversation threads", err)
	}

	tombstoneRows, err := tx.QueryContext(ctx,
		`SELECT thread_id, deletion_id, seq, summary_sha256, target_thread_id, target_item_id
		   FROM conversation_deletions
		  WHERE workspace_id = $1
		  ORDER BY thread_id COLLATE "C"`,
		workspaceID,
	)
	if err != nil {
		return nil, internalError("list conversation tombstones", err)
	}
	tombstones := make([]protocol.Tombstone, 0)
	for tombstoneRows.Next() {
		var tombstone protocol.Tombstone
		if err := tombstoneRows.Scan(&tombstone.ThreadID, &tombstone.DeletionID, &tombstone.Seq,
			&tombstone.SummarySHA256, &tombstone.TargetThreadID, &tombstone.TargetItemID); err != nil {
			_ = tombstoneRows.Close()
			return nil, internalError("scan conversation tombstone", err)
		}
		tombstones = append(tombstones, tombstone)
	}
	if err := tombstoneRows.Err(); err != nil {
		_ = tombstoneRows.Close()
		return nil, internalError("iterate conversation tombstones", err)
	}
	if err := tombstoneRows.Close(); err != nil {
		return nil, internalError("close conversation tombstones", err)
	}

	if err := tx.Commit(); err != nil {
		return nil, internalError("commit conversation list", err)
	}
	return &protocol.ConversationListResponse{Conversations: conversations, Tombstones: tombstones}, nil
}

// GetConversation returns one active thread projection. A deleted thread
// returns 410 with its tombstone.
func (s *Store) GetConversation(ctx context.Context, workspaceID, threadID string) (*protocol.ConversationSummary, *Error) {
	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin conversation detail", err)
	}
	defer func() { _ = tx.Rollback() }()

	tombstone, tombstoneErr := readConversationDeletionTx(ctx, tx, workspaceID, threadID)
	if tombstoneErr != nil {
		return nil, tombstoneErr
	}
	if tombstone != nil {
		return nil, conversationDeletedError(tombstone)
	}

	var item protocol.ConversationSummary
	err = tx.QueryRowContext(ctx,
		`SELECT workspace_id, thread_id, head_seq, created_at, updated_at
		   FROM conversation_threads
		  WHERE workspace_id = $1 AND thread_id = $2`,
		workspaceID, threadID,
	).Scan(&item.WorkspaceID, &item.ThreadID, &item.HeadSeq, &item.CreatedAt, &item.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("thread_not_found", fmt.Sprintf("Conversation %s does not exist.", threadID), false, map[string]any{
			"workspace_id": workspaceID,
			"thread_id":    threadID,
		})
	}
	if err != nil {
		return nil, internalError("read conversation thread", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit conversation detail", err)
	}
	return &item, nil
}

// ListConversationEvents returns a continuous, ascending page of mirror
// events. head_seq and the page come from one snapshot; a deleted thread
// returns 410 with its tombstone.
func (s *Store) ListConversationEvents(ctx context.Context, workspaceID, threadID string, afterSeq int64, limit int) (*protocol.ConversationEventsResponse, *Error) {
	if afterSeq < 0 {
		return nil, NewError("bad_request", "after_seq must not be negative.", false, nil)
	}
	if limit <= 0 {
		limit = protocol.DefaultConversationEventLimit
	}
	if limit > protocol.MaxConversationEventLimit {
		limit = protocol.MaxConversationEventLimit
	}

	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin conversation event read", err)
	}
	defer func() { _ = tx.Rollback() }()

	tombstone, tombstoneErr := readConversationDeletionTx(ctx, tx, workspaceID, threadID)
	if tombstoneErr != nil {
		return nil, tombstoneErr
	}
	if tombstone != nil {
		return nil, conversationDeletedError(tombstone)
	}

	var headSeq int64
	err = tx.QueryRowContext(ctx,
		`SELECT head_seq FROM conversation_threads WHERE workspace_id = $1 AND thread_id = $2`,
		workspaceID, threadID,
	).Scan(&headSeq)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("thread_not_found", fmt.Sprintf("Conversation %s does not exist.", threadID), false, map[string]any{
			"workspace_id": workspaceID,
			"thread_id":    threadID,
		})
	}
	if err != nil {
		return nil, internalError("read conversation head", err)
	}
	if afterSeq > headSeq {
		return nil, NewError("bad_request", fmt.Sprintf("after_seq %d is ahead of head_seq %d.", afterSeq, headSeq), false,
			map[string]any{"after_seq": afterSeq, "head_seq": headSeq})
	}

	rows, err := tx.QueryContext(ctx,
		`SELECT `+conversationEventColumns+`
		   FROM conversation_events
		  WHERE workspace_id = $1 AND thread_id = $2 AND seq > $3
		  ORDER BY seq
		  LIMIT $4`,
		workspaceID, threadID, afterSeq, limit+1,
	)
	if err != nil {
		return nil, internalError("read conversation events", err)
	}
	events := make([]protocol.ConversationEvent, 0, limit)
	hasMore := false
	for rows.Next() {
		if len(events) == limit {
			hasMore = true
			break
		}
		event, scanErr := scanConversationEvent(rows)
		if scanErr != nil {
			_ = rows.Close()
			return nil, internalError("scan conversation event", scanErr)
		}
		events = append(events, event)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return nil, internalError("iterate conversation events", err)
	}
	if err := rows.Close(); err != nil {
		return nil, internalError("close conversation events", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit conversation event read", err)
	}
	return &protocol.ConversationEventsResponse{
		WorkspaceID: workspaceID,
		ThreadID:    threadID,
		AfterSeq:    afterSeq,
		HeadSeq:     headSeq,
		Events:      events,
		HasMore:     hasMore,
	}, nil
}

// DeleteConversation atomically verifies the target summary, allocates the
// deletion sequence, inserts the tombstone, removes attributable source body
// text and advances the thread projection. Repeating the same deletion ID and
// payload returns the original tombstone.
func (s *Store) DeleteConversation(ctx context.Context, device *Device, workspaceID, sourceThreadID string, req *protocol.ConversationDeletionRequest, digest string, now time.Time) (*DeleteConversationResult, *Error) {
	if req.TargetThreadID == sourceThreadID {
		return nil, NewError("bad_request", "target_thread_id must differ from the deleted thread.", false, nil)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin conversation deletion", err)
	}
	defer func() { _ = tx.Rollback() }()
	if err := lockDiagnosticQuota(ctx, tx, workspaceID); err != nil {
		return nil, err
	}

	// Lock both thread projections in a deterministic order so two opposite
	// deletions cannot deadlock.
	first, second := sourceThreadID, req.TargetThreadID
	if second < first {
		first, second = second, first
	}
	heads := make(map[string]int64, 2)
	for _, threadID := range []string{first, second} {
		var headSeq int64
		err := tx.QueryRowContext(ctx,
			`SELECT head_seq FROM conversation_threads
			  WHERE workspace_id = $1 AND thread_id = $2 FOR UPDATE`,
			workspaceID, threadID,
		).Scan(&headSeq)
		if errors.Is(err, sql.ErrNoRows) {
			if threadID == sourceThreadID {
				return nil, NewError("thread_not_found", fmt.Sprintf("Conversation %s does not exist.", sourceThreadID), false, map[string]any{
					"workspace_id": workspaceID,
					"thread_id":    sourceThreadID,
				})
			}
			return nil, NewError("target_thread_not_found", fmt.Sprintf("Target conversation %s does not exist.", req.TargetThreadID), false, map[string]any{
				"workspace_id":     workspaceID,
				"target_thread_id": req.TargetThreadID,
			})
		}
		if err != nil {
			return nil, internalError("lock conversation thread for deletion", err)
		}
		heads[threadID] = headSeq
	}

	existing, existingErr := readConversationDeletionTx(ctx, tx, workspaceID, sourceThreadID)
	if existingErr != nil {
		return nil, existingErr
	}
	if existing != nil {
		if existing.DeletionID == req.DeletionID {
			if existing.RequestDigest == digest {
				return &DeleteConversationResult{Deletion: *existing, Replayed: true}, nil
			}
			return nil, NewError("deletion_id_conflict",
				fmt.Sprintf("deletion_id %s is already bound to different deletion parameters.", req.DeletionID), false,
				map[string]any{
					"thread_id":                sourceThreadID,
					"deletion_id":              req.DeletionID,
					"existing_request_digest":  existing.RequestDigest,
					"submitted_request_digest": digest,
					"receipt":                  existing.Tombstone,
				})
		}
		return nil, NewError("thread_already_deleted",
			fmt.Sprintf("Conversation %s already has deletion %s.", sourceThreadID, existing.DeletionID), false,
			map[string]any{
				"thread_id":            sourceThreadID,
				"existing_deletion_id": existing.DeletionID,
				"tombstone":            existing.Tombstone,
			})
	}

	targetDeletion, targetErr := readConversationDeletionTx(ctx, tx, workspaceID, req.TargetThreadID)
	if targetErr != nil {
		return nil, targetErr
	}
	if targetDeletion != nil {
		return nil, NewError("target_thread_deleted",
			fmt.Sprintf("Target conversation %s has been deleted.", req.TargetThreadID), false,
			map[string]any{
				"target_thread_id": req.TargetThreadID,
				"tombstone":        targetDeletion.Tombstone,
			})
	}

	var committedContentSHA256 string
	err = tx.QueryRowContext(ctx,
		`SELECT content_sha256 FROM conversation_events
		  WHERE workspace_id = $1 AND thread_id = $2 AND item_id = $3
		  ORDER BY seq DESC LIMIT 1`,
		workspaceID, req.TargetThreadID, req.TargetItemID,
	).Scan(&committedContentSHA256)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("summary_target_not_found",
			fmt.Sprintf("Target conversation %s has no committed event for item %s.", req.TargetThreadID, req.TargetItemID), false,
			map[string]any{
				"target_thread_id": req.TargetThreadID,
				"target_item_id":   req.TargetItemID,
			})
	}
	if err != nil {
		return nil, internalError("read summary target event", err)
	}
	if committedContentSHA256 != req.SummarySHA256 {
		return nil, NewError("summary_mismatch",
			"The committed target content hash does not match summary_sha256.", false,
			map[string]any{
				"target_thread_id":         req.TargetThreadID,
				"target_item_id":           req.TargetItemID,
				"submitted_summary_sha256": req.SummarySHA256,
				"committed_content_sha256": committedContentSHA256,
			})
	}

	seq := heads[sourceThreadID] + 1
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO conversation_deletions(
		     workspace_id, thread_id, deletion_id, seq, summary_sha256, target_thread_id,
		     target_item_id, request_digest, source_device_id, created_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)`,
		workspaceID, sourceThreadID, req.DeletionID, seq, req.SummarySHA256,
		req.TargetThreadID, req.TargetItemID, digest, device.ID, unix(now),
	); err != nil {
		return nil, internalError("insert conversation tombstone", err)
	}
	// Stop serving source data and remove attributable body text in the same
	// transaction that commits the tombstone.
	if _, err := tx.ExecContext(ctx,
		`DELETE FROM conversation_events WHERE workspace_id = $1 AND thread_id = $2`,
		workspaceID, sourceThreadID,
	); err != nil {
		return nil, internalError("clean deleted conversation events", err)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE conversation_threads SET head_seq = $3, updated_at = $4
		  WHERE workspace_id = $1 AND thread_id = $2`,
		workspaceID, sourceThreadID, seq, unix(now),
	); err != nil {
		return nil, internalError("advance deleted conversation thread", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit conversation deletion", err)
	}
	return &DeleteConversationResult{Deletion: protocol.ConversationDeletion{
		Tombstone: protocol.Tombstone{
			ThreadID:       sourceThreadID,
			DeletionID:     req.DeletionID,
			Seq:            seq,
			SummarySHA256:  req.SummarySHA256,
			TargetThreadID: req.TargetThreadID,
			TargetItemID:   req.TargetItemID,
		},
		WorkspaceID:    workspaceID,
		SourceDeviceID: device.ID,
		CreatedAt:      unix(now),
		RequestDigest:  digest,
	}}, nil
}

// Maintain the same workspace-first lock order as diagnostics cleanup before
// a conversation transaction inserts or cascade-deletes quota-charged samples.
func lockDiagnosticQuota(ctx context.Context, tx *sql.Tx, workspaceID string) *Error {
	if _, err := tx.ExecContext(ctx, `SELECT workspace_id FROM workspaces WHERE workspace_id = $1 FOR NO KEY UPDATE`, workspaceID); err != nil {
		return internalError("lock workspace for diagnostic quota", err)
	}
	return nil
}

// AckConversationDeletion stores one idempotent per-device cleanup receipt and
// returns current progress. The tombstone does not depend on these rows.
func (s *Store) AckConversationDeletion(ctx context.Context, device *Device, workspaceID, threadID, deletionID string, now time.Time) (*protocol.DeletionAckResponse, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin deletion acknowledgement", err)
	}
	defer func() { _ = tx.Rollback() }()

	deletion, deletionErr := readConversationDeletionTx(ctx, tx, workspaceID, threadID)
	if deletionErr != nil {
		return nil, deletionErr
	}
	if deletion == nil || deletion.DeletionID != deletionID {
		return nil, deletionNotFoundError(workspaceID, threadID, deletionID)
	}

	result, err := tx.ExecContext(ctx,
		`INSERT INTO conversation_deletion_acks(workspace_id, thread_id, deletion_id, device_id, acked_at)
		 VALUES ($1, $2, $3, $4, $5)
		 ON CONFLICT (workspace_id, thread_id, device_id) DO NOTHING`,
		workspaceID, threadID, deletionID, device.ID, unix(now),
	)
	if err != nil {
		return nil, internalError("insert deletion acknowledgement", err)
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return nil, internalError("read deletion acknowledgement result", err)
	}
	var ackedAt int64
	if err := tx.QueryRowContext(ctx,
		`SELECT acked_at FROM conversation_deletion_acks
		  WHERE workspace_id = $1 AND thread_id = $2 AND device_id = $3`,
		workspaceID, threadID, device.ID,
	).Scan(&ackedAt); err != nil {
		return nil, internalError("read deletion acknowledgement", err)
	}
	memberCount, acks, pending, progressErr := readDeletionProgressTx(ctx, tx, workspaceID, threadID)
	if progressErr != nil {
		return nil, progressErr
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit deletion acknowledgement", err)
	}
	return &protocol.DeletionAckResponse{
		WorkspaceID:      workspaceID,
		ThreadID:         threadID,
		DeletionID:       deletionID,
		DeviceID:         device.ID,
		Replayed:         affected == 0,
		AckedAt:          ackedAt,
		MemberCount:      memberCount,
		AckedDeviceCount: len(acks),
		PendingDeviceIDs: pending,
		Acks:             acks,
	}, nil
}

// GetConversationDeletion returns the tombstone and per-device cleanup
// progress. It works with zero acknowledgements.
func (s *Store) GetConversationDeletion(ctx context.Context, workspaceID, threadID, deletionID string) (*protocol.DeletionProgressResponse, *Error) {
	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin deletion progress", err)
	}
	defer func() { _ = tx.Rollback() }()

	deletion, deletionErr := readConversationDeletionTx(ctx, tx, workspaceID, threadID)
	if deletionErr != nil {
		return nil, deletionErr
	}
	if deletion == nil || deletion.DeletionID != deletionID {
		return nil, deletionNotFoundError(workspaceID, threadID, deletionID)
	}
	memberCount, acks, pending, progressErr := readDeletionProgressTx(ctx, tx, workspaceID, threadID)
	if progressErr != nil {
		return nil, progressErr
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit deletion progress", err)
	}
	return &protocol.DeletionProgressResponse{
		WorkspaceID:      workspaceID,
		Deletion:         *deletion,
		MemberCount:      memberCount,
		AckedDeviceCount: len(acks),
		PendingDeviceIDs: pending,
		Acks:             acks,
	}, nil
}

// conversationEventID is globally unique without depending on workspace or
// thread identifiers being delimiter-safe. Clients must not parse it.
func conversationEventID(workspaceID, threadID string, seq int64) string {
	sum := sha256.Sum256([]byte(workspaceID + "\x00" + threadID))
	return fmt.Sprintf("cev_%x_%d", sum[:16], seq)
}

func conversationDeletedError(deletion *protocol.ConversationDeletion) *Error {
	return NewError("conversation_deleted",
		fmt.Sprintf("Conversation %s has been deleted.", deletion.ThreadID), false,
		map[string]any{
			"thread_id":   deletion.ThreadID,
			"deletion_id": deletion.DeletionID,
			"tombstone":   deletion.Tombstone,
		})
}

func deletionNotFoundError(workspaceID, threadID, deletionID string) *Error {
	return NewError("deletion_not_found",
		fmt.Sprintf("Deletion %s does not exist for conversation %s.", deletionID, threadID), false,
		map[string]any{
			"workspace_id": workspaceID,
			"thread_id":    threadID,
			"deletion_id":  deletionID,
		})
}

func readConversationDeletionTx(ctx context.Context, tx *sql.Tx, workspaceID, threadID string) (*protocol.ConversationDeletion, *Error) {
	var deletion protocol.ConversationDeletion
	err := tx.QueryRowContext(ctx,
		`SELECT `+conversationDeletionColumns+`, request_digest
		   FROM conversation_deletions
		  WHERE workspace_id = $1 AND thread_id = $2`,
		workspaceID, threadID,
	).Scan(
		&deletion.WorkspaceID, &deletion.ThreadID, &deletion.DeletionID, &deletion.Seq,
		&deletion.SummarySHA256, &deletion.TargetThreadID, &deletion.TargetItemID,
		&deletion.SourceDeviceID, &deletion.CreatedAt, &deletion.RequestDigest,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read conversation tombstone", err)
	}
	return &deletion, nil
}

func readConversationEventBySourceTx(ctx context.Context, tx *sql.Tx, workspaceID, threadID, deviceID, sourceEventID string) (*storedConversationEvent, *Error) {
	row := tx.QueryRowContext(ctx,
		`SELECT `+conversationEventColumns+`, request_digest
		   FROM conversation_events
		  WHERE workspace_id = $1 AND thread_id = $2 AND device_id = $3 AND source_event_id = $4`,
		workspaceID, threadID, deviceID, sourceEventID,
	)
	var event protocol.ConversationEvent
	var digest string
	err := row.Scan(
		&event.EventID, &event.WorkspaceID, &event.ThreadID, &event.Seq, &event.DeviceID,
		&event.SourceEventID, &event.TurnID, &event.ItemID, &event.Kind, &event.Role,
		&event.Content, &event.Status, &event.Timestamp, &event.ContentSHA256, &event.CommittedAt,
		&digest,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read conversation receipt", err)
	}
	return &storedConversationEvent{Event: event, RequestDigest: digest}, nil
}

func scanConversationEvent(scanner eventScanner) (protocol.ConversationEvent, error) {
	var event protocol.ConversationEvent
	err := scanner.Scan(
		&event.EventID, &event.WorkspaceID, &event.ThreadID, &event.Seq, &event.DeviceID,
		&event.SourceEventID, &event.TurnID, &event.ItemID, &event.Kind, &event.Role,
		&event.Content, &event.Status, &event.Timestamp, &event.ContentSHA256, &event.CommittedAt,
	)
	return event, err
}

func readDeletionProgressTx(ctx context.Context, tx *sql.Tx, workspaceID, threadID string) (int, []protocol.DeletionAck, []string, *Error) {
	memberRows, err := tx.QueryContext(ctx,
		`SELECT device_id FROM workspace_members WHERE workspace_id = $1 ORDER BY device_id COLLATE "C"`,
		workspaceID,
	)
	if err != nil {
		return 0, nil, nil, internalError("list workspace members", err)
	}
	members := make([]string, 0)
	for memberRows.Next() {
		var deviceID string
		if err := memberRows.Scan(&deviceID); err != nil {
			_ = memberRows.Close()
			return 0, nil, nil, internalError("scan workspace member", err)
		}
		members = append(members, deviceID)
	}
	if err := memberRows.Err(); err != nil {
		_ = memberRows.Close()
		return 0, nil, nil, internalError("iterate workspace members", err)
	}
	if err := memberRows.Close(); err != nil {
		return 0, nil, nil, internalError("close workspace members", err)
	}

	ackRows, err := tx.QueryContext(ctx,
		`SELECT device_id, acked_at FROM conversation_deletion_acks
		  WHERE workspace_id = $1 AND thread_id = $2
		  ORDER BY device_id COLLATE "C"`,
		workspaceID, threadID,
	)
	if err != nil {
		return 0, nil, nil, internalError("list deletion acknowledgements", err)
	}
	acks := make([]protocol.DeletionAck, 0, len(members))
	acked := make(map[string]bool, len(members))
	for ackRows.Next() {
		var ack protocol.DeletionAck
		if err := ackRows.Scan(&ack.DeviceID, &ack.AckedAt); err != nil {
			_ = ackRows.Close()
			return 0, nil, nil, internalError("scan deletion acknowledgement", err)
		}
		acks = append(acks, ack)
		acked[ack.DeviceID] = true
	}
	if err := ackRows.Err(); err != nil {
		_ = ackRows.Close()
		return 0, nil, nil, internalError("iterate deletion acknowledgements", err)
	}
	if err := ackRows.Close(); err != nil {
		return 0, nil, nil, internalError("close deletion acknowledgements", err)
	}

	pending := make([]string, 0, len(members))
	for _, member := range members {
		if !acked[member] {
			pending = append(pending, member)
		}
	}
	return len(members), acks, pending, nil
}
