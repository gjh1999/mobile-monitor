package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"sort"
	"time"

	"lanxi/server/internal/protocol"
)

// handoffRow is the persisted handoff record used inside transactions.
type handoffRow struct {
	WorkspaceID     string
	HandoffID       string
	SourceDeviceID  string
	TargetDeviceID  string
	Branch          string
	BaseCommit      string
	State           string
	FencingToken    int64
	LeaseID         sql.NullString
	LeaseExpiresAt  sql.NullInt64
	SnapshotID      sql.NullString
	FileCursor      sql.NullInt64
	ManifestSHA256  sql.NullString
	InventorySHA256 sql.NullString
	InventoryJSON   []byte
	BlockersJSON    []byte
	AbnormalReason  sql.NullString
	CreatedAt       int64
	UpdatedAt       int64
}

const handoffColumns = `workspace_id, handoff_id, source_device_id, target_device_id, branch, base_commit,
	state, fencing_token, lease_id, lease_expires_at, snapshot_id, file_cursor, manifest_sha256,
	inventory_sha256, inventory, blockers, abnormal_reason, created_at, updated_at`

const inProgressHandoffStates = `('QUIESCING','SYNCING','SNAPSHOT_COMMITTED','LEASE_RELEASED','TARGET_ACQUIRED','RECONCILING')`

// ApplyHandoff advances one handoff state machine step. The workspace row lock
// serializes handoff transitions with file operations, lease changes and other
// handoff steps. Only successful transitions persist an operation receipt, so a
// rejected verify can be retried with the same operation ID.
func (s *Store) ApplyHandoff(ctx context.Context, workspaceID string, device *Device, req *protocol.HandoffRequest, digest string, now time.Time) (*protocol.HandoffReceipt, *Error) {
	parsed, validation := protocol.ParseHandoffPayload(req.Action, req.Payload)
	if validation != nil {
		return nil, NewError("bad_request", validation.Message, false, validation.Details)
	}

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin handoff transaction", err)
	}
	defer func() { _ = tx.Rollback() }()

	workspaceToken, lockErr := lockWorkspaceForHandoffTx(ctx, tx, workspaceID)
	if lockErr != nil {
		return nil, lockErr
	}

	if req.Action == protocol.HandoffActionBegin {
		return s.beginHandoffTx(ctx, tx, workspaceID, device, req, parsed, digest, workspaceToken, now)
	}

	row, rowErr := loadHandoffTx(ctx, tx, workspaceID, req.HandoffID, true)
	if rowErr != nil {
		return nil, rowErr
	}
	if row == nil {
		return nil, handoffNotFoundError(req.HandoffID)
	}
	if problem := checkHandoffActor(row, device.ID, req.Action); problem != nil {
		return nil, problem
	}

	existing, existingErr := readHandoffOperationTx(ctx, tx, workspaceID, req.HandoffID, req.OperationID)
	if existingErr != nil {
		return nil, existingErr
	}
	if existing != nil {
		return replayHandoffOperation(existing, digest)
	}
	if row.State == protocol.HandoffStateLeaseExpired {
		return nil, handoffLeaseExpiredError(row, "lease_expired")
	}
	if req.ExpectedState != row.State {
		return nil, handoffStateConflictError(row, req.ExpectedState)
	}

	var receipt *protocol.HandoffReceipt
	var actionErr *Error
	switch req.Action {
	case protocol.HandoffActionInventory:
		receipt, actionErr = s.inventoryHandoffTx(ctx, tx, row, parsed.Inventory, now)
	case protocol.HandoffActionCommitSnapshot:
		receipt, actionErr = s.commitHandoffSnapshotTx(ctx, tx, row, parsed.Commit, now)
	case protocol.HandoffActionRelease:
		receipt, actionErr = s.releaseHandoffTx(ctx, tx, row, parsed.Release, now)
	case protocol.HandoffActionAcquire:
		receipt, actionErr = s.acquireHandoffTx(ctx, tx, row, workspaceToken, now)
	case protocol.HandoffActionReconcile:
		receipt, actionErr = s.reconcileHandoffTx(ctx, tx, row, now)
	case protocol.HandoffActionVerify:
		receipt, actionErr = s.verifyHandoffTx(ctx, tx, row, parsed.Verify, now)
	default:
		return nil, NewError("bad_request", "Unsupported handoff action.", false, nil)
	}
	if actionErr != nil {
		return nil, actionErr
	}
	receipt.OperationID = req.OperationID
	receipt.Action = req.Action
	if err := insertHandoffOperationTx(ctx, tx, row, req.OperationID, req.Action, digest, receipt, now); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit handoff operation", err)
	}
	return receipt, nil
}

func (s *Store) beginHandoffTx(ctx context.Context, tx *sql.Tx, workspaceID string, device *Device, req *protocol.HandoffRequest, parsed *protocol.HandoffPayload, digest string, workspaceToken int64, now time.Time) (*protocol.HandoffReceipt, *Error) {
	existing, existingErr := readHandoffOperationTx(ctx, tx, workspaceID, req.HandoffID, req.OperationID)
	if existingErr != nil {
		return nil, existingErr
	}
	if existing != nil {
		row, rowErr := loadHandoffTx(ctx, tx, workspaceID, req.HandoffID, false)
		if rowErr != nil {
			return nil, rowErr
		}
		if row != nil && device.ID != row.SourceDeviceID {
			return nil, handoffNotSourceError(row, device.ID)
		}
		return replayHandoffOperation(existing, digest)
	}

	existingRow, rowErr := loadHandoffTx(ctx, tx, workspaceID, req.HandoffID, true)
	if rowErr != nil {
		return nil, rowErr
	}
	if existingRow != nil {
		return nil, handoffStateConflictError(existingRow, req.ExpectedState)
	}
	if req.ExpectedState != protocol.HandoffStateActive {
		return nil, handoffBeginStateConflictError(req.ExpectedState)
	}
	active, activeErr := readInProgressHandoffTx(ctx, tx, workspaceID)
	if activeErr != nil {
		return nil, activeErr
	}
	if active != nil {
		return nil, handoffActiveConflictError(active)
	}
	if req.FencingToken == 0 {
		return nil, staleHandoffTokenError(workspaceID, req.FencingToken, nil)
	}

	targetMember, memberErr := workspaceMemberTx(ctx, tx, workspaceID, parsed.Begin.TargetDeviceID)
	if memberErr != nil {
		return nil, memberErr
	}
	if !targetMember {
		return nil, NewError("forbidden", fmt.Sprintf("Target device %s is not a member of workspace %s.", parsed.Begin.TargetDeviceID, workspaceID), false, map[string]any{
			"workspace_id":     workspaceID,
			"target_device_id": parsed.Begin.TargetDeviceID,
		})
	}

	var branch string
	if err := tx.QueryRowContext(ctx, `SELECT branch FROM workspaces WHERE workspace_id = $1`, workspaceID).Scan(&branch); err != nil {
		return nil, internalError("read workspace branch", err)
	}
	if parsed.Begin.Branch != branch {
		return nil, NewError("branch_mismatch", fmt.Sprintf("Handoff branch %q does not match registered branch %q.", parsed.Begin.Branch, branch), false, map[string]any{
			"submitted_branch":  parsed.Begin.Branch,
			"registered_branch": branch,
		})
	}

	lease, leaseErr := readLeaseTx(ctx, tx, workspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if lease == nil || lease.ReleasedAt != nil || lease.DeviceID != device.ID || lease.FencingToken != req.FencingToken || lease.ExpiresAt <= unix(now) {
		return nil, staleHandoffTokenError(workspaceID, req.FencingToken, lease)
	}
	if workspaceToken != req.FencingToken {
		return nil, staleHandoffTokenError(workspaceID, req.FencingToken, lease)
	}

	row := &handoffRow{
		WorkspaceID:    workspaceID,
		HandoffID:      req.HandoffID,
		SourceDeviceID: device.ID,
		TargetDeviceID: parsed.Begin.TargetDeviceID,
		Branch:         parsed.Begin.Branch,
		BaseCommit:     parsed.Begin.BaseCommit,
		State:          protocol.HandoffStateQuiescing,
		FencingToken:   req.FencingToken,
		InventoryJSON:  []byte(`{}`),
		BlockersJSON:   []byte(`[]`),
		CreatedAt:      unix(now),
		UpdatedAt:      unix(now),
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO handoff_records(`+handoffColumns+`)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,NULL,NULL,NULL,NULL,NULL,NULL,'{}'::jsonb,'[]'::jsonb,NULL,$9,$9)`,
		row.WorkspaceID, row.HandoffID, row.SourceDeviceID, row.TargetDeviceID,
		row.Branch, row.BaseCommit, row.State, row.FencingToken, row.CreatedAt,
	); err != nil {
		return nil, internalError("insert handoff record", err)
	}
	receipt := handoffReceiptFromRow(row, req.OperationID, 0)
	receipt.Action = req.Action
	if err := insertHandoffOperationTx(ctx, tx, row, req.OperationID, req.Action, digest, receipt, now); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit handoff begin", err)
	}
	return receipt, nil
}

func (s *Store) inventoryHandoffTx(ctx context.Context, tx *sql.Tx, row *handoffRow, inventory *protocol.HandoffInventory, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateQuiescing {
		return nil, handoffStateConflictError(row, protocol.HandoffStateQuiescing)
	}
	if err := s.requireHandoffLeaseTx(ctx, tx, row, row.SourceDeviceID, row.FencingToken, now); err != nil {
		return nil, err
	}
	derived, derivedErr := s.derivedHandoffBlockersTx(ctx, tx, row, inventory)
	if derivedErr != nil {
		return nil, derivedErr
	}
	blockers := mergeHandoffBlockers(inventory.Blockers, derived)
	inventoryJSON, err := json.Marshal(inventory)
	if err != nil {
		return nil, internalError("encode handoff inventory", err)
	}
	blockersJSON, err := json.Marshal(blockers)
	if err != nil {
		return nil, internalError("encode handoff blockers", err)
	}
	inventoryHash, hashErr := protocol.InventorySHA256(inventory)
	if hashErr != nil {
		return nil, internalError("hash handoff inventory", hashErr)
	}
	nextState := protocol.HandoffStateQuiescing
	if len(blockers) == 0 {
		nextState = protocol.HandoffStateSyncing
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records
		    SET state = $3, inventory = $4, blockers = $5, inventory_sha256 = $6, updated_at = $7
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, nextState, string(inventoryJSON), string(blockersJSON), inventoryHash, unix(now),
	); err != nil {
		return nil, internalError("update handoff inventory", err)
	}
	row.State = nextState
	row.InventoryJSON = inventoryJSON
	row.BlockersJSON = blockersJSON
	row.InventorySHA256 = nullString(inventoryHash)
	row.UpdatedAt = unix(now)
	return handoffReceiptFromRow(row, "", 0), nil
}

func (s *Store) commitHandoffSnapshotTx(ctx context.Context, tx *sql.Tx, row *handoffRow, payload *protocol.HandoffCommitPayload, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateSyncing {
		return nil, handoffStateConflictError(row, protocol.HandoffStateSyncing)
	}
	if err := s.requireHandoffLeaseTx(ctx, tx, row, row.SourceDeviceID, row.FencingToken, now); err != nil {
		return nil, err
	}
	if !row.InventorySHA256.Valid || payload.InventorySHA256 != row.InventorySHA256.String {
		return nil, handoffInventoryMismatchError(row, payload.InventorySHA256)
	}
	var snapshotSeq, snapshotHead, retentionUntil int64
	err := tx.QueryRowContext(ctx,
		`SELECT snapshot_seq, head_seq, retention_until
		   FROM workspace_snapshots
		  WHERE workspace_id = $1 AND snapshot_id = $2`,
		row.WorkspaceID, payload.SnapshotID,
	).Scan(&snapshotSeq, &snapshotHead, &retentionUntil)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && retentionUntil <= unix(now)) {
		return nil, handoffSnapshotMismatchError(payload.SnapshotID, "snapshot_missing_or_expired", nil)
	}
	if err != nil {
		return nil, internalError("read handoff snapshot", err)
	}
	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2`,
		row.WorkspaceID, protocol.StreamFiles,
	).Scan(&headSeq); err != nil {
		return nil, internalError("read files head for handoff", err)
	}
	if payload.FileCursor != snapshotSeq || snapshotSeq != snapshotHead || payload.FileCursor != headSeq {
		return nil, handoffSnapshotMismatchError(payload.SnapshotID, "file_cursor_not_at_stable_head", map[string]any{
			"submitted_file_cursor": payload.FileCursor,
			"snapshot_seq":          snapshotSeq,
			"snapshot_head_seq":     snapshotHead,
			"current_head_seq":      headSeq,
		})
	}
	manifestHash, manifestErr := s.snapshotManifestSHA256Tx(ctx, tx, row.WorkspaceID, payload.SnapshotID)
	if manifestErr != nil {
		return nil, manifestErr
	}
	if payload.ManifestSHA256 != manifestHash {
		return nil, handoffManifestMismatchError(payload.ManifestSHA256, manifestHash)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records
		    SET state = $3, snapshot_id = $4, file_cursor = $5, manifest_sha256 = $6, updated_at = $7
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateSnapshotCommitted,
		payload.SnapshotID, payload.FileCursor, manifestHash, unix(now),
	); err != nil {
		return nil, internalError("update handoff snapshot", err)
	}
	row.State = protocol.HandoffStateSnapshotCommitted
	row.SnapshotID = nullString(payload.SnapshotID)
	row.FileCursor = sql.NullInt64{Int64: payload.FileCursor, Valid: true}
	row.ManifestSHA256 = nullString(manifestHash)
	row.UpdatedAt = unix(now)
	return handoffReceiptFromRow(row, "", 0), nil
}

func (s *Store) releaseHandoffTx(ctx context.Context, tx *sql.Tx, row *handoffRow, payload *protocol.HandoffReleasePayload, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateSnapshotCommitted {
		return nil, handoffStateConflictError(row, protocol.HandoffStateSnapshotCommitted)
	}
	if err := s.requireHandoffLeaseTx(ctx, tx, row, row.SourceDeviceID, row.FencingToken, now); err != nil {
		return nil, err
	}
	if !row.InventorySHA256.Valid || payload.InventorySHA256 != row.InventorySHA256.String {
		return nil, handoffInventoryMismatchError(row, payload.InventorySHA256)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE workspace_leases
		    SET released_at = $2, expires_at = $2, updated_at = $2
		  WHERE workspace_id = $1 AND fencing_token = $3 AND released_at IS NULL`,
		row.WorkspaceID, unix(now), row.FencingToken,
	); err != nil {
		return nil, internalError("release handoff lease", err)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records SET state = $3, updated_at = $4
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateLeaseReleased, unix(now),
	); err != nil {
		return nil, internalError("update handoff release", err)
	}
	row.State = protocol.HandoffStateLeaseReleased
	row.UpdatedAt = unix(now)
	return handoffReceiptFromRow(row, "", 0), nil
}

func (s *Store) acquireHandoffTx(ctx context.Context, tx *sql.Tx, row *handoffRow, workspaceToken int64, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateLeaseReleased {
		return nil, handoffStateConflictError(row, protocol.HandoffStateLeaseReleased)
	}
	current, leaseErr := readLeaseTx(ctx, tx, row.WorkspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if current != nil && current.ReleasedAt == nil {
		return nil, handoffStateConflictWithReason(row, protocol.HandoffStateLeaseReleased, "source_lease_not_released")
	}
	if current != nil && current.FencingToken != row.FencingToken {
		return nil, handoffStateConflictWithReason(row, protocol.HandoffStateLeaseReleased, "workspace_generation_changed")
	}
	if workspaceToken != row.FencingToken {
		return nil, handoffStateConflictWithReason(row, protocol.HandoffStateLeaseReleased, "workspace_generation_changed")
	}
	nextToken := workspaceToken + 1
	ttl := defaultLeaseTTL
	expires := unix(now) + int64(ttl)
	leaseID := leaseIDForDevice(row.TargetDeviceID, nextToken)
	if _, err := tx.ExecContext(ctx,
		`UPDATE workspaces SET fencing_token = $2 WHERE workspace_id = $1`,
		row.WorkspaceID, nextToken,
	); err != nil {
		return nil, internalError("advance handoff fencing token", err)
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO workspace_leases(workspace_id, lease_id, device_id, fencing_token, expires_at, ttl_seconds, released_at, updated_at)
		 VALUES ($1, $2, $3, $4, $5, $6, NULL, $7)
		 ON CONFLICT (workspace_id) DO UPDATE
		 SET lease_id = EXCLUDED.lease_id,
		     device_id = EXCLUDED.device_id,
		     fencing_token = EXCLUDED.fencing_token,
		     expires_at = EXCLUDED.expires_at,
		     ttl_seconds = EXCLUDED.ttl_seconds,
		     released_at = NULL,
		     updated_at = EXCLUDED.updated_at`,
		row.WorkspaceID, leaseID, row.TargetDeviceID, nextToken, expires, ttl, unix(now),
	); err != nil {
		return nil, internalError("grant handoff lease", err)
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records
		    SET state = $3, fencing_token = $4, lease_id = $5, lease_expires_at = $6, updated_at = $7
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateTargetAcquired,
		nextToken, leaseID, expires, unix(now),
	); err != nil {
		return nil, internalError("update handoff acquire", err)
	}
	row.State = protocol.HandoffStateTargetAcquired
	row.FencingToken = nextToken
	row.LeaseID = nullString(leaseID)
	row.LeaseExpiresAt = sql.NullInt64{Int64: expires, Valid: true}
	row.UpdatedAt = unix(now)
	receipt := handoffReceiptFromRow(row, "", ttl)
	return receipt, nil
}

func (s *Store) reconcileHandoffTx(ctx context.Context, tx *sql.Tx, row *handoffRow, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateTargetAcquired {
		return nil, handoffStateConflictError(row, protocol.HandoffStateTargetAcquired)
	}
	if err := s.requireHandoffLeaseTx(ctx, tx, row, row.TargetDeviceID, row.FencingToken, now); err != nil {
		return nil, err
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records SET state = $3, updated_at = $4
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateReconciling, unix(now),
	); err != nil {
		return nil, internalError("update handoff reconcile", err)
	}
	row.State = protocol.HandoffStateReconciling
	row.UpdatedAt = unix(now)
	return handoffReceiptFromRow(row, "", 0), nil
}

func (s *Store) verifyHandoffTx(ctx context.Context, tx *sql.Tx, row *handoffRow, payload *protocol.HandoffVerifyPayload, now time.Time) (*protocol.HandoffReceipt, *Error) {
	if row.State != protocol.HandoffStateReconciling {
		return nil, handoffStateConflictError(row, protocol.HandoffStateReconciling)
	}
	if err := s.requireHandoffLeaseTx(ctx, tx, row, row.TargetDeviceID, row.FencingToken, now); err != nil {
		return nil, err
	}
	checks := map[string]bool{
		"snapshot_id":           payload.SnapshotID == row.SnapshotID.String && row.SnapshotID.Valid,
		"file_cursor":           row.FileCursor.Valid && payload.FileCursor == row.FileCursor.Int64,
		"manifest_sha256":       row.ManifestSHA256.Valid && payload.ManifestSHA256 == row.ManifestSHA256.String,
		"inventory_sha256":      row.InventorySHA256.Valid && payload.InventorySHA256 == row.InventorySHA256.String,
		"path_mapping_verified": payload.PathMappingVerified,
		"threads_verified":      payload.ThreadsVerified,
	}
	// Re-check that the frozen snapshot still exists, is retained and still
	// hashes to the checkpoint. The target may verify long after a crash.
	checks["snapshot_available"] = false
	if row.SnapshotID.Valid {
		var retentionUntil int64
		retentionErr := tx.QueryRowContext(ctx,
			`SELECT retention_until FROM workspace_snapshots
			  WHERE workspace_id = $1 AND snapshot_id = $2`,
			row.WorkspaceID, row.SnapshotID.String,
		).Scan(&retentionUntil)
		if retentionErr != nil && !errors.Is(retentionErr, sql.ErrNoRows) {
			return nil, internalError("read handoff snapshot retention", retentionErr)
		}
		if retentionErr == nil && retentionUntil > unix(now) {
			manifestHash, manifestErr := s.snapshotManifestSHA256Tx(ctx, tx, row.WorkspaceID, row.SnapshotID.String)
			if manifestErr != nil {
				return nil, manifestErr
			}
			checks["snapshot_available"] = row.ManifestSHA256.Valid && manifestHash == row.ManifestSHA256.String
		}
	}
	failed := make([]string, 0)
	for name, passed := range checks {
		if !passed {
			failed = append(failed, name)
		}
	}
	if len(failed) != 0 {
		sort.Strings(failed)
		return nil, NewError("target_unverified",
			"Target verification is incomplete; the handoff remains in RECONCILING.", false,
			map[string]any{
				"handoff_id":        row.HandoffID,
				"state":             row.State,
				"failed_checks":     failed,
				"checks":            checks,
				"execution_allowed": false,
			})
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records SET state = $3, updated_at = $4
		  WHERE workspace_id = $1 AND handoff_id = $2`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateActive, unix(now),
	); err != nil {
		return nil, internalError("update handoff verify", err)
	}
	row.State = protocol.HandoffStateActive
	row.UpdatedAt = unix(now)
	return handoffReceiptFromRow(row, "", 0), nil
}

// GetHandoff returns the durable record. A source or target lease that has
// expired turns the record into the terminal LEASE_EXPIRED state while keeping
// the original checkpoint and inventory queryable.
func (s *Store) GetHandoff(ctx context.Context, workspaceID, handoffID, deviceID string, now time.Time) (*protocol.HandoffRecord, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin handoff read", err)
	}
	defer func() { _ = tx.Rollback() }()
	row, rowErr := loadHandoffTx(ctx, tx, workspaceID, handoffID, true)
	if rowErr != nil {
		return nil, rowErr
	}
	if row == nil {
		return nil, handoffNotFoundError(handoffID)
	}
	if deviceID != row.SourceDeviceID && deviceID != row.TargetDeviceID {
		return nil, handoffNotParticipantError(row, deviceID)
	}
	if handoffStateNeedsActiveLease(row.State) {
		expected := row.SourceDeviceID
		if row.State == protocol.HandoffStateTargetAcquired || row.State == protocol.HandoffStateReconciling {
			expected = row.TargetDeviceID
		}
		reason, failureErr := s.handoffLeaseFailureTx(ctx, tx, row, expected, now)
		if failureErr != nil {
			return nil, failureErr
		}
		if reason != "" {
			if _, err := tx.ExecContext(ctx,
				`UPDATE handoff_records SET state = $3, abnormal_reason = $4, updated_at = $5
				  WHERE workspace_id = $1 AND handoff_id = $2`,
				row.WorkspaceID, row.HandoffID, protocol.HandoffStateLeaseExpired, reason, unix(now),
			); err != nil {
				return nil, internalError("record handoff lease expiry", err)
			}
			row.State = protocol.HandoffStateLeaseExpired
			row.AbnormalReason = nullString(reason)
			row.UpdatedAt = unix(now)
		}
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit handoff read", err)
	}
	return handoffRecordFromRow(row)
}

func (s *Store) requireHandoffLeaseTx(ctx context.Context, tx *sql.Tx, row *handoffRow, deviceID string, requestedToken int64, now time.Time) *Error {
	if requestedToken != row.FencingToken {
		return staleHandoffTokenForRecordError(row, requestedToken)
	}
	reason, failureErr := s.handoffLeaseFailureTx(ctx, tx, row, deviceID, now)
	if failureErr != nil {
		return failureErr
	}
	if reason == "" {
		return nil
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE handoff_records SET state = $3, abnormal_reason = $4, updated_at = $5
		  WHERE workspace_id = $1 AND handoff_id = $2 AND state = $6`,
		row.WorkspaceID, row.HandoffID, protocol.HandoffStateLeaseExpired, reason, unix(now), row.State,
	); err != nil {
		return internalError("record handoff lease expiry", err)
	}
	row.State = protocol.HandoffStateLeaseExpired
	row.AbnormalReason = nullString(reason)
	row.UpdatedAt = unix(now)
	if err := tx.Commit(); err != nil {
		return internalError("commit handoff lease expiry", err)
	}
	return handoffLeaseExpiredError(row, reason)
}

func handoffStateNeedsActiveLease(state string) bool {
	switch state {
	case protocol.HandoffStateQuiescing, protocol.HandoffStateSyncing,
		protocol.HandoffStateSnapshotCommitted, protocol.HandoffStateTargetAcquired,
		protocol.HandoffStateReconciling:
		return true
	default:
		return false
	}
}

func (s *Store) handoffLeaseFailureTx(ctx context.Context, tx *sql.Tx, row *handoffRow, deviceID string, now time.Time) (string, *Error) {
	lease, err := readLeaseTx(ctx, tx, row.WorkspaceID)
	if err != nil {
		return "", err
	}
	switch {
	case lease == nil:
		return "lease_missing", nil
	case lease.ReleasedAt != nil:
		return "lease_released", nil
	case lease.ExpiresAt <= unix(now):
		return "lease_expired", nil
	case lease.DeviceID != deviceID:
		return "lease_owner_mismatch", nil
	case lease.FencingToken != row.FencingToken:
		return "lease_fenced", nil
	default:
		return "", nil
	}
}

func (s *Store) derivedHandoffBlockersTx(ctx context.Context, tx *sql.Tx, row *handoffRow, inventory *protocol.HandoffInventory) ([]protocol.HandoffBlocker, *Error) {
	blockers := make([]protocol.HandoffBlocker, 0)
	for _, task := range inventory.Tasks {
		if !handoffTaskIdle(task.State) {
			blockers = append(blockers, protocol.HandoffBlocker{Kind: protocol.HandoffBlockerActiveTask, ID: task.TaskID})
		}
	}
	for _, thread := range inventory.Threads {
		if thread.OwnerDeviceID != row.SourceDeviceID {
			blockers = append(blockers, protocol.HandoffBlocker{Kind: protocol.HandoffBlockerNewWriter, ID: thread.ThreadID})
		}
		for _, requestID := range thread.PendingApprovalIDs {
			blockers = append(blockers, protocol.HandoffBlocker{Kind: protocol.HandoffBlockerApprovalUnknown, ID: requestID})
		}
	}
	for _, occupancy := range inventory.IDEOccupancies {
		if occupancy.State != "closed" {
			blockers = append(blockers, protocol.HandoffBlocker{Kind: protocol.HandoffBlockerIDEOccupied, ID: occupancy.OccupancyID})
		}
	}
	// The server is authoritative about approvals: any request without a
	// terminal executed/rejected receipt still blocks the handover even if the
	// client forgot to list its request ID.
	rows, err := tx.QueryContext(ctx,
		`SELECT r.request_id
		   FROM approval_requests r
		   LEFT JOIN approval_decisions d
		     ON d.workspace_id = r.workspace_id AND d.request_id = r.request_id
		  WHERE r.workspace_id = $1
		    AND (d.decision_id IS NULL OR d.execution NOT IN ('executed', 'rejected'))
		  ORDER BY r.request_id COLLATE "C"`,
		row.WorkspaceID,
	)
	if err != nil {
		return nil, internalError("read unresolved approvals for handoff", err)
	}
	defer rows.Close()
	for rows.Next() {
		var requestID string
		if err := rows.Scan(&requestID); err != nil {
			return nil, internalError("scan unresolved approval", err)
		}
		blockers = append(blockers, protocol.HandoffBlocker{Kind: protocol.HandoffBlockerApprovalUnknown, ID: requestID})
	}
	if err := rows.Err(); err != nil {
		return nil, internalError("iterate unresolved approvals", err)
	}
	return mergeHandoffBlockers(nil, blockers), nil
}

func handoffTaskIdle(state string) bool {
	switch state {
	case "idle", "IDLE", "completed", "COMPLETED", "done", "DONE", "closed", "CLOSED", "stopped", "STOPPED":
		return true
	default:
		return false
	}
}

func mergeHandoffBlockers(groups ...[]protocol.HandoffBlocker) []protocol.HandoffBlocker {
	seen := map[string]bool{}
	merged := make([]protocol.HandoffBlocker, 0)
	for _, group := range groups {
		for _, blocker := range group {
			key := blocker.Kind + "\x00" + blocker.ID
			if seen[key] {
				continue
			}
			seen[key] = true
			merged = append(merged, blocker)
		}
	}
	sort.Slice(merged, func(i, j int) bool {
		if merged[i].Kind == merged[j].Kind {
			return merged[i].ID < merged[j].ID
		}
		return merged[i].Kind < merged[j].Kind
	})
	return merged
}

func (s *Store) snapshotManifestSHA256Tx(ctx context.Context, tx *sql.Tx, workspaceID, snapshotID string) (string, *Error) {
	rows, err := tx.QueryContext(ctx,
		`SELECT path, version, sha256, size, deleted
		   FROM snapshot_entries
		  WHERE workspace_id = $1 AND snapshot_id = $2
		  ORDER BY path COLLATE "C"`,
		workspaceID, snapshotID,
	)
	if err != nil {
		return "", internalError("read handoff manifest entries", err)
	}
	defer rows.Close()
	entries := make([]protocol.ManifestEntry, 0)
	for rows.Next() {
		var entry protocol.ManifestEntry
		var sha sql.NullString
		if err := rows.Scan(&entry.Path, &entry.Version, &sha, &entry.Size, &entry.Deleted); err != nil {
			return "", internalError("scan handoff manifest entry", err)
		}
		if sha.Valid {
			value := sha.String
			entry.SHA256 = &value
		}
		entries = append(entries, entry)
	}
	if err := rows.Err(); err != nil {
		return "", internalError("iterate handoff manifest entries", err)
	}
	hash, err := protocol.ManifestSHA256(entries)
	if err != nil {
		return "", internalError("hash handoff manifest", err)
	}
	return hash, nil
}

func insertHandoffOperationTx(ctx context.Context, tx *sql.Tx, row *handoffRow, operationID, action, digest string, receipt *protocol.HandoffReceipt, now time.Time) *Error {
	receipt.Replayed = false
	body, err := json.Marshal(receipt)
	if err != nil {
		return internalError("encode handoff receipt", err)
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO handoff_operations(workspace_id, handoff_id, operation_id, request_digest, action, response, created_at)
		 VALUES ($1, $2, $3, $4, $5, $6, $7)`,
		row.WorkspaceID, row.HandoffID, operationID, digest, action, string(body), unix(now),
	); err != nil {
		return internalError("insert handoff operation receipt", err)
	}
	return nil
}

type storedHandoffOperation struct {
	RequestDigest string
	Response      []byte
}

func readHandoffOperationTx(ctx context.Context, tx *sql.Tx, workspaceID, handoffID, operationID string) (*storedHandoffOperation, *Error) {
	var operation storedHandoffOperation
	err := tx.QueryRowContext(ctx,
		`SELECT request_digest, response
		   FROM handoff_operations
		  WHERE workspace_id = $1 AND handoff_id = $2 AND operation_id = $3`,
		workspaceID, handoffID, operationID,
	).Scan(&operation.RequestDigest, &operation.Response)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read handoff operation receipt", err)
	}
	return &operation, nil
}

func replayHandoffOperation(operation *storedHandoffOperation, digest string) (*protocol.HandoffReceipt, *Error) {
	if operation.RequestDigest != digest {
		return nil, NewError("operation_conflict",
			"The operation ID is already bound to a different handoff request.", false,
			map[string]any{
				"existing_request_digest":  operation.RequestDigest,
				"submitted_request_digest": digest,
			})
	}
	var receipt protocol.HandoffReceipt
	if err := json.Unmarshal(operation.Response, &receipt); err != nil {
		return nil, internalError("decode stored handoff receipt", err)
	}
	receipt.Replayed = true
	return &receipt, nil
}

func loadHandoffTx(ctx context.Context, tx *sql.Tx, workspaceID, handoffID string, forUpdate bool) (*handoffRow, *Error) {
	query := `SELECT ` + handoffColumns + ` FROM handoff_records WHERE workspace_id = $1 AND handoff_id = $2`
	if forUpdate {
		query += ` FOR UPDATE`
	}
	var row handoffRow
	var leaseID, snapshotID, manifestHash, inventoryHash, abnormalReason sql.NullString
	var leaseExpiresInt, fileCursorInt sql.NullInt64
	err := tx.QueryRowContext(ctx, query, workspaceID, handoffID).Scan(
		&row.WorkspaceID, &row.HandoffID, &row.SourceDeviceID, &row.TargetDeviceID,
		&row.Branch, &row.BaseCommit, &row.State, &row.FencingToken,
		&leaseID, &leaseExpiresInt, &snapshotID, &fileCursorInt, &manifestHash,
		&inventoryHash, &row.InventoryJSON, &row.BlockersJSON, &abnormalReason,
		&row.CreatedAt, &row.UpdatedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read handoff record", err)
	}
	row.LeaseID = leaseID
	row.LeaseExpiresAt = leaseExpiresInt
	row.SnapshotID = snapshotID
	row.FileCursor = fileCursorInt
	row.ManifestSHA256 = manifestHash
	row.InventorySHA256 = inventoryHash
	row.AbnormalReason = abnormalReason
	return &row, nil
}

type handoffGuard struct {
	HandoffID      string
	State          string
	SourceDeviceID string
	TargetDeviceID string
	FencingToken   int64
}

func readInProgressHandoffTx(ctx context.Context, tx *sql.Tx, workspaceID string) (*handoffGuard, *Error) {
	var guard handoffGuard
	err := tx.QueryRowContext(ctx,
		`SELECT handoff_id, state, source_device_id, target_device_id, fencing_token
		   FROM handoff_records
		  WHERE workspace_id = $1 AND state IN `+inProgressHandoffStates+`
		  ORDER BY created_at DESC, handoff_id
		  LIMIT 1`,
		workspaceID,
	).Scan(&guard.HandoffID, &guard.State, &guard.SourceDeviceID, &guard.TargetDeviceID, &guard.FencingToken)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read in-progress handoff", err)
	}
	return &guard, nil
}

func lockWorkspaceForHandoffTx(ctx context.Context, tx *sql.Tx, workspaceID string) (int64, *Error) {
	var fencingToken int64
	if err := tx.QueryRowContext(ctx,
		`SELECT fencing_token FROM workspaces WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&fencingToken); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return 0, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return 0, internalError("lock workspace for handoff", err)
	}
	return fencingToken, nil
}

func workspaceMemberTx(ctx context.Context, tx *sql.Tx, workspaceID, deviceID string) (bool, *Error) {
	var one int
	err := tx.QueryRowContext(ctx,
		`SELECT 1 FROM workspace_members WHERE workspace_id = $1 AND device_id = $2`,
		workspaceID, deviceID,
	).Scan(&one)
	if errors.Is(err, sql.ErrNoRows) {
		return false, nil
	}
	if err != nil {
		return false, internalError("read workspace member", err)
	}
	return true, nil
}

func checkHandoffActor(row *handoffRow, deviceID, action string) *Error {
	switch action {
	case protocol.HandoffActionInventory, protocol.HandoffActionCommitSnapshot, protocol.HandoffActionRelease:
		if deviceID != row.SourceDeviceID {
			return handoffNotSourceError(row, deviceID)
		}
	case protocol.HandoffActionAcquire, protocol.HandoffActionReconcile, protocol.HandoffActionVerify:
		if deviceID != row.TargetDeviceID {
			return handoffNotTargetError(row, deviceID)
		}
	}
	return nil
}

func handoffReceiptFromRow(row *handoffRow, operationID string, ttl int) *protocol.HandoffReceipt {
	blockers := decodeHandoffBlockers(row.BlockersJSON)
	receipt := &protocol.HandoffReceipt{
		HandoffID:        row.HandoffID,
		OperationID:      operationID,
		State:            row.State,
		SourceDeviceID:   row.SourceDeviceID,
		TargetDeviceID:   row.TargetDeviceID,
		FencingToken:     row.FencingToken,
		ExecutionAllowed: row.State == protocol.HandoffStateActive,
		Blockers:         blockers,
		CreatedAt:        row.CreatedAt,
		UpdatedAt:        row.UpdatedAt,
		Replayed:         false,
	}
	if row.SnapshotID.Valid {
		receipt.SnapshotID = row.SnapshotID.String
	}
	if row.FileCursor.Valid {
		value := row.FileCursor.Int64
		receipt.FileCursor = &value
	}
	if row.ManifestSHA256.Valid {
		receipt.ManifestSHA256 = row.ManifestSHA256.String
	}
	if row.InventorySHA256.Valid {
		receipt.InventorySHA256 = row.InventorySHA256.String
	}
	if row.LeaseID.Valid {
		receipt.LeaseID = row.LeaseID.String
	}
	if row.LeaseExpiresAt.Valid {
		value := row.LeaseExpiresAt.Int64
		receipt.LeaseExpiresAt = &value
	}
	if ttl > 0 {
		receipt.RenewAfterSeconds = renewAfter(ttl)
	}
	if row.AbnormalReason.Valid {
		receipt.AbnormalReason = row.AbnormalReason.String
	}
	return receipt
}

func handoffRecordFromRow(row *handoffRow) (*protocol.HandoffRecord, *Error) {
	inventory := protocol.HandoffInventory{}
	if len(row.InventoryJSON) != 0 {
		if err := json.Unmarshal(row.InventoryJSON, &inventory); err != nil {
			return nil, internalError("decode handoff inventory", err)
		}
	}
	inventory = normalizeHandoffInventoryForRead(inventory)
	record := &protocol.HandoffRecord{
		HandoffID:        row.HandoffID,
		WorkspaceID:      row.WorkspaceID,
		State:            row.State,
		SourceDeviceID:   row.SourceDeviceID,
		TargetDeviceID:   row.TargetDeviceID,
		Branch:           row.Branch,
		BaseCommit:       row.BaseCommit,
		FencingToken:     row.FencingToken,
		ExecutionAllowed: row.State == protocol.HandoffStateActive,
		Inventory:        inventory,
		Blockers:         decodeHandoffBlockers(row.BlockersJSON),
		CreatedAt:        row.CreatedAt,
		UpdatedAt:        row.UpdatedAt,
	}
	if row.SnapshotID.Valid {
		record.FileCheckpoint.SnapshotID = row.SnapshotID.String
	}
	if row.FileCursor.Valid {
		value := row.FileCursor.Int64
		record.FileCheckpoint.FileCursor = &value
	}
	if row.ManifestSHA256.Valid {
		record.FileCheckpoint.ManifestSHA256 = row.ManifestSHA256.String
	}
	if row.InventorySHA256.Valid {
		record.FileCheckpoint.InventorySHA256 = row.InventorySHA256.String
	}
	if row.LeaseID.Valid {
		record.LeaseID = row.LeaseID.String
	}
	if row.LeaseExpiresAt.Valid {
		value := row.LeaseExpiresAt.Int64
		record.LeaseExpiresAt = &value
	}
	if row.AbnormalReason.Valid {
		record.AbnormalReason = row.AbnormalReason.String
	}
	return record, nil
}

func normalizeHandoffInventoryForRead(inventory protocol.HandoffInventory) protocol.HandoffInventory {
	if inventory.Tasks == nil {
		inventory.Tasks = []protocol.HandoffTask{}
	}
	if inventory.Threads == nil {
		inventory.Threads = []protocol.HandoffThread{}
	}
	if inventory.IDEOccupancies == nil {
		inventory.IDEOccupancies = []protocol.HandoffIDEOccupancy{}
	}
	if inventory.Blockers == nil {
		inventory.Blockers = []protocol.HandoffBlocker{}
	}
	return inventory
}

func decodeHandoffBlockers(raw []byte) []protocol.HandoffBlocker {
	blockers := make([]protocol.HandoffBlocker, 0)
	if len(raw) == 0 {
		return blockers
	}
	if err := json.Unmarshal(raw, &blockers); err != nil {
		return []protocol.HandoffBlocker{}
	}
	if blockers == nil {
		blockers = []protocol.HandoffBlocker{}
	}
	return blockers
}

func nullString(value string) sql.NullString {
	return sql.NullString{String: value, Valid: value != ""}
}

func handoffNotFoundError(handoffID string) *Error {
	return NewError("handoff_not_found", fmt.Sprintf("Handoff %s does not exist.", handoffID), false, map[string]any{
		"handoff_id": handoffID,
	})
}

func handoffNotSourceError(row *handoffRow, deviceID string) *Error {
	return NewError("handoff_not_source", "Only the handoff source device may advance this stage.", false, map[string]any{
		"handoff_id":       row.HandoffID,
		"source_device_id": row.SourceDeviceID,
		"caller_device_id": deviceID,
	})
}

func handoffNotTargetError(row *handoffRow, deviceID string) *Error {
	return NewError("handoff_not_target", "Only the handoff target device may advance this stage.", false, map[string]any{
		"handoff_id":       row.HandoffID,
		"target_device_id": row.TargetDeviceID,
		"caller_device_id": deviceID,
	})
}

func handoffNotParticipantError(row *handoffRow, deviceID string) *Error {
	return NewError("handoff_not_participant", "Only the handoff source and target devices may query this handoff.", false, map[string]any{
		"handoff_id":       row.HandoffID,
		"source_device_id": row.SourceDeviceID,
		"target_device_id": row.TargetDeviceID,
		"caller_device_id": deviceID,
	})
}

func handoffStateConflictError(row *handoffRow, expected string) *Error {
	return NewError("handoff_state_conflict",
		fmt.Sprintf("Handoff %s is in state %s, not %s.", row.HandoffID, row.State, expected), false,
		map[string]any{
			"handoff_id":     row.HandoffID,
			"state":          row.State,
			"expected_state": expected,
		})
}

func handoffStateConflictWithReason(row *handoffRow, expected, reason string) *Error {
	value := handoffStateConflictError(row, expected)
	value.Details["reason"] = reason
	return value
}

func handoffReservedError(guard *handoffGuard, operation string) *Error {
	return NewError("handoff_reserved",
		"A handoff is in progress; this workspace operation must use the handoff state machine.", false,
		map[string]any{
			"handoff_id": guard.HandoffID,
			"state":      guard.State,
			"operation":  operation,
		})
}

func handoffSnapshotFrozenError(guard *handoffGuard) *Error {
	return NewError("handoff_snapshot_frozen",
		"The handoff checkpoint is frozen; source writes are rejected until the handoff finishes.", false,
		map[string]any{
			"handoff_id":        guard.HandoffID,
			"state":             guard.State,
			"execution_allowed": false,
		})
}

func targetUnverifiedForWriteError(guard *handoffGuard) *Error {
	return NewError("target_unverified",
		"The target has not finished reconciliation and verification; execution is locked.", false,
		map[string]any{
			"handoff_id":        guard.HandoffID,
			"state":             guard.State,
			"execution_allowed": false,
		})
}

func handoffBeginStateConflictError(expected string) *Error {
	return NewError("handoff_state_conflict", fmt.Sprintf("A new handoff requires expected_state ACTIVE, not %s.", expected), false, map[string]any{
		"state":          protocol.HandoffStateActive,
		"expected_state": expected,
	})
}

func handoffActiveConflictError(guard *handoffGuard) *Error {
	return NewError("handoff_state_conflict", "Another handoff is already in progress for this workspace.", false, map[string]any{
		"active_handoff_id": guard.HandoffID,
		"active_state":      guard.State,
	})
}

func staleHandoffTokenError(workspaceID string, submitted int64, current *leaseRow) *Error {
	details := map[string]any{
		"workspace_id":    workspaceID,
		"submitted_token": submitted,
	}
	if current != nil {
		details["current"] = leaseHolder(current)
	}
	return NewError("stale_fencing_token", "The handoff fencing token is not the current source lease generation.", false, details)
}

func staleHandoffTokenForRecordError(row *handoffRow, submitted int64) *Error {
	return NewError("stale_fencing_token", "The handoff fencing token does not match the current checkpoint generation.", false, map[string]any{
		"handoff_id":      row.HandoffID,
		"state":           row.State,
		"current_token":   row.FencingToken,
		"submitted_token": submitted,
	})
}

func handoffLeaseExpiredError(row *handoffRow, reason string) *Error {
	details := map[string]any{
		"handoff_id":      row.HandoffID,
		"state":           protocol.HandoffStateLeaseExpired,
		"abnormal_reason": reason,
		"checkpoint": map[string]any{
			"snapshot_id":      nullableString(row.SnapshotID),
			"file_cursor":      nullableInt64(row.FileCursor),
			"manifest_sha256":  nullableString(row.ManifestSHA256),
			"inventory_sha256": nullableString(row.InventorySHA256),
		},
		"execution_allowed": false,
	}
	return NewError("handoff_lease_expired", "The handoff lease expired; the record is kept as an abnormal interruption.", false, details)
}

func handoffInventoryMismatchError(row *handoffRow, submitted string) *Error {
	return NewError("handoff_inventory_mismatch", "inventory_sha256 does not match the frozen handoff inventory.", false, map[string]any{
		"handoff_id":                 row.HandoffID,
		"frozen_inventory_sha256":    nullableString(row.InventorySHA256),
		"submitted_inventory_sha256": submitted,
	})
}

func handoffSnapshotMismatchError(snapshotID, reason string, details map[string]any) *Error {
	if details == nil {
		details = map[string]any{}
	}
	details["snapshot_id"] = snapshotID
	details["reason"] = reason
	return NewError("handoff_snapshot_mismatch", "The handoff snapshot is not a stable, retained checkpoint.", false, details)
}

func handoffManifestMismatchError(submitted, actual string) *Error {
	return NewError("handoff_manifest_mismatch", "manifest_sha256 does not match the persisted snapshot manifest.", false, map[string]any{
		"submitted_manifest_sha256": submitted,
		"actual_manifest_sha256":    actual,
	})
}

func nullableString(value sql.NullString) any {
	if !value.Valid {
		return nil
	}
	return value.String
}

func nullableInt64(value sql.NullInt64) any {
	if !value.Valid {
		return nil
	}
	return value.Int64
}
