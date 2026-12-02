package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

// SubmitResult is the committed receipt plus the replay flag.
type SubmitResult struct {
	Receipt  protocol.Receipt
	Replayed bool
}

type pathState struct {
	Exists  bool
	Version int64
	SHA256  *string
	Size    int64
	Deleted bool
}

// SubmitOperation validates and commits one file operation in a single
// PostgreSQL transaction. The workspace row lock serializes lease changes,
// version allocation, receipt insertion and cleanup.
func (s *Store) SubmitOperation(ctx context.Context, workspaceID string, device *Device, req *protocol.FileOperationRequest, digest string, now time.Time) (*SubmitResult, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin operation transaction", err)
	}
	defer func() { _ = tx.Rollback() }()

	var branch string
	if err := tx.QueryRowContext(ctx,
		`SELECT branch FROM workspaces WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&branch); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for operation", err)
	}

	// Idempotency is checked before branch and lease validation and again after
	// the workspace lock, so a concurrent retry cannot double-commit.
	if existing, err := readReceiptTx(ctx, tx, workspaceID, req.OperationID); err != nil {
		return nil, err
	} else if existing != nil {
		if existing.RequestDigest == digest {
			return &SubmitResult{Receipt: *existing, Replayed: true}, nil
		}
		return nil, NewError("operation_id_conflict", fmt.Sprintf("operation_id %s is already bound to a different request.", req.OperationID), false, map[string]any{
			"operation_id":             req.OperationID,
			"existing_request_digest":  existing.RequestDigest,
			"submitted_request_digest": digest,
			"receipt":                  *existing,
		})
	}

	if req.Branch != branch {
		return nil, NewError("branch_mismatch", fmt.Sprintf("Request branch %q does not match registered branch %q.", req.Branch, branch), false, map[string]any{
			"submitted_branch":  req.Branch,
			"registered_branch": branch,
		})
	}

	lease, leaseErr := readLeaseTx(ctx, tx, workspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if problem := validateWriteLease(workspaceID, device.ID, req.Lease, lease, unix(now)); problem != nil {
		return nil, problem
	}
	guard, guardErr := readInProgressHandoffTx(ctx, tx, workspaceID)
	if guardErr != nil {
		return nil, guardErr
	}
	if guard != nil {
		switch guard.State {
		case protocol.HandoffStateSnapshotCommitted:
			// The checkpoint is frozen; further source writes would invalidate it.
			return nil, handoffSnapshotFrozenError(guard)
		case protocol.HandoffStateLeaseReleased:
			return nil, handoffReservedError(guard, "file_operation")
		case protocol.HandoffStateTargetAcquired, protocol.HandoffStateReconciling:
			// The target holds the new lease but must finish recovery and
			// verification before it may execute.
			return nil, targetUnverifiedForWriteError(guard)
		}
	}

	op := req.Operation
	baseVersion := *op.BaseVersion
	var source *pathState
	var target *pathState
	var pathErr *Error
	switch op.Type {
	case protocol.TypeCreated, protocol.TypeUpdated, protocol.TypeDeleted:
		target, pathErr = loadPathTx(ctx, tx, workspaceID, op.Path)
		if pathErr != nil {
			return nil, pathErr
		}
	case protocol.TypeRenamed:
		source, pathErr = loadPathTx(ctx, tx, workspaceID, op.FromPath)
		if pathErr != nil {
			return nil, pathErr
		}
		target, pathErr = loadPathTx(ctx, tx, workspaceID, op.Path)
		if pathErr != nil {
			return nil, pathErr
		}
	}

	if op.Type != protocol.TypeDeleted {
		if problem := s.requireObjectTx(ctx, tx, workspaceID, op.SHA256, *op.Size); problem != nil {
			return nil, problem
		}
	}

	if problem := validateBaseVersion(req.OperationID, op, source, target); problem != nil {
		return nil, problem
	}

	var seq int64
	if err := tx.QueryRowContext(ctx,
		`UPDATE workspace_streams SET head_seq = head_seq + 1
		  WHERE workspace_id = $1 AND stream = $2
		  RETURNING head_seq`,
		workspaceID, protocol.StreamFiles,
	).Scan(&seq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, internalError("allocate event sequence", fmt.Errorf("workspace %s has no files stream", workspaceID))
		}
		return nil, internalError("allocate event sequence", err)
	}

	timestamp := unix(now)
	eventID := fmt.Sprintf("evt_%s_%s_%d", workspaceID, protocol.StreamFiles, seq)
	result, event, applyErr := s.applyPathsTx(ctx, tx, workspaceID, device.ID, op, baseVersion, seq, timestamp, source, target)
	if applyErr != nil {
		return nil, applyErr
	}

	if _, err := tx.ExecContext(ctx,
		`INSERT INTO sync_events(workspace_id, stream, seq, event_id, device_id, event_type, path, from_path,
		        base_version, new_version, from_base_version, from_new_version, sha256, size, deleted, timestamp)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,NULLIF($8,''),$9,$10,$11,$12,$13,$14,$15,$16)`,
		workspaceID, protocol.StreamFiles, seq, eventID, device.ID, event.EventType,
		event.Path, event.FromPath, event.BaseVersion, event.NewVersion,
		event.FromBaseVersion, event.FromNewVersion, event.SHA256, event.Size, event.Deleted, timestamp,
	); err != nil {
		return nil, internalError("insert event", err)
	}

	resultJSON, err := json.Marshal(result)
	if err != nil {
		return nil, internalError("encode receipt result", err)
	}
	committedAt := unix(now)
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO operation_receipts(workspace_id, operation_id, device_id, branch, request_digest, status, result, event_id, stream, seq, committed_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,$8,$9,$10,$11)`,
		workspaceID, req.OperationID, device.ID, branch, digest, protocol.StatusCommitted,
		string(resultJSON), eventID, protocol.StreamFiles, seq, committedAt,
	); err != nil {
		return nil, internalError("insert operation receipt", err)
	}

	if err := tx.Commit(); err != nil {
		return nil, internalError("commit operation", err)
	}
	return &SubmitResult{
		Receipt: protocol.Receipt{
			WorkspaceID:   workspaceID,
			OperationID:   req.OperationID,
			DeviceID:      device.ID,
			Branch:        branch,
			RequestDigest: digest,
			Status:        protocol.StatusCommitted,
			Result:        result,
			EventID:       eventID,
			Stream:        protocol.StreamFiles,
			Seq:           seq,
			CommittedAt:   committedAt,
		},
		Replayed: false,
	}, nil
}

func (s *Store) applyPathsTx(ctx context.Context, tx *sql.Tx, workspaceID, deviceID string, op protocol.Operation, baseVersion, seq, timestamp int64, source, target *pathState) (protocol.Result, protocol.Event, *Error) {
	event := protocol.Event{
		WorkspaceID: workspaceID,
		Stream:      protocol.StreamFiles,
		Seq:         seq,
		DeviceID:    deviceID,
		Timestamp:   timestamp,
	}
	result := protocol.Result{}
	sha := op.SHA256
	size := int64(0)
	if op.Size != nil {
		size = *op.Size
	}

	switch op.Type {
	case protocol.TypeCreated, protocol.TypeUpdated:
		newVersion := baseVersion + 1
		if err := writePathTx(ctx, tx, workspaceID, op.Path, newVersion, &sha, size, false, seq, timestamp); err != nil {
			return result, event, err
		}
		result = protocol.Result{Path: op.Path, BaseVersion: baseVersion, NewVersion: newVersion, SHA256: &sha, Size: size, Deleted: false}
		event.EventType = op.Type
		event.Path = op.Path
		event.BaseVersion = baseVersion
		event.NewVersion = newVersion
		event.SHA256 = &sha
		event.Size = size
	case protocol.TypeDeleted:
		newVersion := baseVersion + 1
		if err := writePathTx(ctx, tx, workspaceID, op.Path, newVersion, nil, 0, true, seq, timestamp); err != nil {
			return result, event, err
		}
		result = protocol.Result{Path: op.Path, BaseVersion: baseVersion, NewVersion: newVersion, SHA256: nil, Size: 0, Deleted: true}
		event.EventType = protocol.TypeDeleted
		event.Path = op.Path
		event.BaseVersion = baseVersion
		event.NewVersion = newVersion
		event.SHA256 = nil
		event.Size = 0
		event.Deleted = true
	case protocol.TypeRenamed:
		if source == nil {
			return result, event, internalError("apply rename", errors.New("missing source path state"))
		}
		fromNewVersion := *op.FromBaseVersion + 1
		newVersion := baseVersion + 1
		if err := writePathTx(ctx, tx, workspaceID, op.FromPath, fromNewVersion, nil, 0, true, seq, timestamp); err != nil {
			return result, event, err
		}
		if err := writePathTx(ctx, tx, workspaceID, op.Path, newVersion, &sha, size, false, seq, timestamp); err != nil {
			return result, event, err
		}
		fromBase := *op.FromBaseVersion
		result = protocol.Result{
			Path: op.Path, BaseVersion: baseVersion, NewVersion: newVersion, SHA256: &sha, Size: size, Deleted: false,
			FromPath: op.FromPath, FromBaseVersion: &fromBase, FromNewVersion: &fromNewVersion,
		}
		event.EventType = protocol.TypeRenamed
		event.Path = op.Path
		event.FromPath = op.FromPath
		event.BaseVersion = baseVersion
		event.NewVersion = newVersion
		event.FromBaseVersion = &fromBase
		event.FromNewVersion = &fromNewVersion
		event.SHA256 = &sha
		event.Size = size
	default:
		return result, event, NewError("bad_request", "unsupported operation type", false, nil)
	}
	return result, event, nil
}

func writePathTx(ctx context.Context, tx *sql.Tx, workspaceID, path string, version int64, sha *string, size int64, deleted bool, seq, timestamp int64) *Error {
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO file_versions(workspace_id, path, version, sha256, size, deleted, event_seq, created_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,$8)`,
		workspaceID, path, version, sha, size, deleted, seq, timestamp,
	); err != nil {
		return internalError("insert file version", err)
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO workspace_files(workspace_id, path, version, sha256, size, deleted, updated_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7)
		 ON CONFLICT (workspace_id, path) DO UPDATE
		 SET version = EXCLUDED.version,
		     sha256 = EXCLUDED.sha256,
		     size = EXCLUDED.size,
		     deleted = EXCLUDED.deleted,
		     updated_at = EXCLUDED.updated_at`,
		workspaceID, path, version, sha, size, deleted, timestamp,
	); err != nil {
		return internalError("update manifest", err)
	}
	return nil
}

func loadPathTx(ctx context.Context, tx *sql.Tx, workspaceID, path string) (*pathState, *Error) {
	var state pathState
	var sha sql.NullString
	err := tx.QueryRowContext(ctx,
		`SELECT version, sha256, size, deleted FROM workspace_files WHERE workspace_id = $1 AND path = $2 FOR UPDATE`,
		workspaceID, path,
	).Scan(&state.Version, &sha, &state.Size, &state.Deleted)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read path state", err)
	}
	state.Exists = true
	if sha.Valid {
		value := sha.String
		state.SHA256 = &value
	}
	return &state, nil
}

func (s *Store) requireObjectTx(ctx context.Context, tx *sql.Tx, workspaceID, hash string, size int64) *Error {
	var storedSize int64
	var state string
	err := tx.QueryRowContext(ctx,
		`SELECT size, state FROM objects WHERE workspace_id = $1 AND sha256 = $2`,
		workspaceID, hash,
	).Scan(&storedSize, &state)
	if errors.Is(err, sql.ErrNoRows) {
		return NewError("object_missing", "The referenced object has not been uploaded.", false, map[string]any{"sha256": hash, "size": size})
	}
	if err != nil {
		return internalError("read object readiness", err)
	}
	if state != "ready" || storedSize != size || !s.objects.Exists(workspaceID, hash, size) {
		return NewError("object_missing", "The referenced object is not ready.", false, map[string]any{"sha256": hash, "size": size})
	}
	return nil
}

func validateBaseVersion(operationID string, op protocol.Operation, source, target *pathState) *Error {
	submitted := int64(0)
	if op.BaseVersion != nil {
		submitted = *op.BaseVersion
	}
	checkCreated := func(path string, current *pathState) *Error {
		switch {
		case current == nil:
			if submitted == 0 {
				return nil
			}
			return baseMismatch(operationID, path, submitted, current)
		case current.Deleted:
			if submitted == current.Version {
				return nil
			}
			return baseMismatch(operationID, path, submitted, current)
		default:
			return NewError("base_version_mismatch", fmt.Sprintf("Path %s is active at version %d and cannot be created.", path, current.Version), false, baseMismatchDetails(operationID, path, submitted, current))
		}
	}
	checkActive := func(path string, current *pathState, expected int64) *Error {
		if current == nil || current.Deleted {
			return baseMismatch(operationID, path, expected, current)
		}
		if current.Version != expected {
			return baseMismatch(operationID, path, expected, current)
		}
		return nil
	}

	switch op.Type {
	case protocol.TypeCreated:
		return checkCreated(op.Path, target)
	case protocol.TypeUpdated, protocol.TypeDeleted:
		return checkActive(op.Path, target, submitted)
	case protocol.TypeRenamed:
		if problem := checkActive(op.FromPath, source, *op.FromBaseVersion); problem != nil {
			return problem
		}
		return checkCreated(op.Path, target)
	default:
		return NewError("bad_request", "unsupported operation type", false, nil)
	}
}

func baseMismatch(operationID, path string, submitted int64, current *pathState) *Error {
	version := int64(0)
	if current != nil {
		version = current.Version
	}
	return NewError("base_version_mismatch", fmt.Sprintf("Path %s is at version %d, not the submitted base_version %d.", path, version, submitted), false, baseMismatchDetails(operationID, path, submitted, current))
}

func baseMismatchDetails(operationID, path string, submitted int64, current *pathState) map[string]any {
	version := int64(0)
	var sha *string
	size := int64(0)
	deleted := true
	if current != nil {
		version = current.Version
		sha = current.SHA256
		size = current.Size
		deleted = current.Deleted
	}
	return map[string]any{
		"operation_id":           operationID,
		"path":                   path,
		"submitted_base_version": submitted,
		"current": map[string]any{
			"version": version,
			"sha256":  sha,
			"size":    size,
			"deleted": deleted,
		},
	}
}

func validateWriteLease(workspaceID, deviceID string, ref *protocol.LeaseRef, current *leaseRow, now int64) *Error {
	if ref == nil {
		return NewError("lease_required", "A write lease is required for a new operation.", false, nil)
	}
	req := protocol.LeaseRequest{LeaseID: ref.LeaseID, FencingToken: ref.FencingToken}
	if current == nil || current.LeaseID != ref.LeaseID || current.FencingToken != ref.FencingToken {
		return fenceError(workspaceID, req, current)
	}
	if current.ReleasedAt != nil {
		return fenceError(workspaceID, req, current)
	}
	if current.DeviceID != deviceID {
		return fenceError(workspaceID, req, current)
	}
	if current.ExpiresAt <= now {
		return NewError("lease_expired", fmt.Sprintf("Lease %s has expired.", ref.LeaseID), false, map[string]any{
			"submitted": map[string]any{"lease_id": ref.LeaseID, "fencing_token": ref.FencingToken},
			"current":   leaseHolder(current),
		})
	}
	return nil
}

// GetReceipt returns a committed receipt without checking the lease.
func (s *Store) GetReceipt(ctx context.Context, workspaceID, operationID string) (*protocol.Receipt, *Error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT workspace_id, operation_id, device_id, branch, request_digest, status, result, event_id, stream, seq, committed_at
		   FROM operation_receipts WHERE workspace_id = $1 AND operation_id = $2`,
		workspaceID, operationID,
	)
	receipt, err := scanReceipt(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("receipt_not_found", fmt.Sprintf("No committed receipt exists for operation_id %s.", operationID), false, map[string]any{"operation_id": operationID})
	}
	if err != nil {
		return nil, internalError("read receipt", err)
	}
	return receipt, nil
}

type rowScanner interface {
	Scan(dest ...any) error
}

func readReceiptTx(ctx context.Context, tx *sql.Tx, workspaceID, operationID string) (*protocol.Receipt, *Error) {
	row := tx.QueryRowContext(ctx,
		`SELECT workspace_id, operation_id, device_id, branch, request_digest, status, result, event_id, stream, seq, committed_at
		   FROM operation_receipts WHERE workspace_id = $1 AND operation_id = $2`,
		workspaceID, operationID,
	)
	receipt, err := scanReceipt(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read receipt in transaction", err)
	}
	return receipt, nil
}

func scanReceipt(row rowScanner) (*protocol.Receipt, error) {
	var receipt protocol.Receipt
	var resultJSON []byte
	if err := row.Scan(&receipt.WorkspaceID, &receipt.OperationID, &receipt.DeviceID, &receipt.Branch,
		&receipt.RequestDigest, &receipt.Status, &resultJSON, &receipt.EventID, &receipt.Stream,
		&receipt.Seq, &receipt.CommittedAt); err != nil {
		return nil, err
	}
	if err := json.Unmarshal(resultJSON, &receipt.Result); err != nil {
		return nil, err
	}
	return &receipt, nil
}
