package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

type approvalRequestRow struct {
	WorkspaceID    string
	RequestID      string
	ThreadID       string
	SourceDeviceID string
	ExpiresAt      int64
	CreatedAt      int64
}

type approvalDecisionRow struct {
	WorkspaceID    string
	RequestID      string
	DecisionID     string
	ThreadID       string
	SourceDeviceID string
	FencingToken   int64
	Decision       string
	Execution      string
	NativeVerified bool
	DecidedAt      int64
	ReportedAt     sql.NullInt64
}

const approvalRequestColumns = `workspace_id, request_id, thread_id, source_device_id, expires_at, created_at`

const approvalDecisionColumns = `workspace_id, request_id, decision_id, thread_id, source_device_id,
	fencing_token, decision, execution, native_verified, decided_at, reported_at`

// RegisterApproval persists one source-side approval request. Request creation
// is an extension beyond the frozen decision endpoint; it is the durable record
// that decisions bind to (source device, thread, request ID and validity).
func (s *Store) RegisterApproval(ctx context.Context, workspaceID string, device *Device, req *protocol.ApprovalRequestCreate, now time.Time) (*protocol.ApprovalRequestRecord, *Error) {
	if device.ID != req.SourceDeviceID {
		return nil, NewError("approval_not_source", "Only the source device may register its approval request.", false, map[string]any{
			"request_id":       req.RequestID,
			"source_device_id": req.SourceDeviceID,
			"caller_device_id": device.ID,
		})
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin approval request transaction", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx,
		`SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID,
	); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for approval request", err)
	}

	result, err := tx.ExecContext(ctx,
		`INSERT INTO approval_requests(workspace_id, request_id, thread_id, source_device_id, expires_at, created_at)
		 VALUES ($1, $2, $3, $4, $5, $6)
		 ON CONFLICT (workspace_id, request_id) DO NOTHING`,
		workspaceID, req.RequestID, req.ThreadID, req.SourceDeviceID, req.ExpiresAt, unix(now),
	)
	if err != nil {
		return nil, internalError("insert approval request", err)
	}
	inserted, err := result.RowsAffected()
	if err != nil {
		return nil, internalError("read approval request insert result", err)
	}
	row, rowErr := readApprovalRequestTx(ctx, tx, workspaceID, req.RequestID, true)
	if rowErr != nil {
		return nil, rowErr
	}
	if row == nil {
		return nil, internalError("read approval request after insert", fmt.Errorf("request row missing"))
	}
	replayed := inserted == 0
	if row.ThreadID != req.ThreadID || row.SourceDeviceID != req.SourceDeviceID || row.ExpiresAt != req.ExpiresAt {
		return nil, NewError("approval_request_conflict",
			fmt.Sprintf("request_id %s is already bound to a different approval request.", req.RequestID), false,
			map[string]any{
				"request_id": req.RequestID,
				"existing": map[string]any{
					"thread_id":        row.ThreadID,
					"source_device_id": row.SourceDeviceID,
					"expires_at":       row.ExpiresAt,
				},
				"submitted": map[string]any{
					"thread_id":        req.ThreadID,
					"source_device_id": req.SourceDeviceID,
					"expires_at":       req.ExpiresAt,
				},
			})
	}
	status, statusErr := approvalRequestStatusTx(ctx, tx, workspaceID, req.RequestID)
	if statusErr != nil {
		return nil, statusErr
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit approval request", err)
	}
	return &protocol.ApprovalRequestRecord{
		WorkspaceID:    workspaceID,
		RequestID:      row.RequestID,
		ThreadID:       row.ThreadID,
		SourceDeviceID: row.SourceDeviceID,
		ExpiresAt:      row.ExpiresAt,
		Status:         status,
		CreatedAt:      row.CreatedAt,
		Replayed:       replayed,
	}, nil
}

// SubmitApprovalDecision persists an accept_once or deny decision. The
// decision binds the source device, thread, request ID, current write lease
// generation and request validity. Identical retries return the original
// record; changing the decision or reusing a different decision ID conflicts.
func (s *Store) SubmitApprovalDecision(ctx context.Context, workspaceID string, device *Device, requestID string, req *protocol.ApprovalDecisionRequest, now time.Time) (*protocol.ApprovalDecisionRecord, *Error) {
	if device.ID != req.SourceDeviceID {
		return nil, NewError("approval_not_source", "Only the source device holding the original request may decide it.", false, map[string]any{
			"request_id":       requestID,
			"source_device_id": req.SourceDeviceID,
			"caller_device_id": device.ID,
		})
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin approval decision transaction", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx,
		`SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID,
	); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for approval decision", err)
	}
	request, requestErr := readApprovalRequestTx(ctx, tx, workspaceID, requestID, true)
	if requestErr != nil {
		return nil, requestErr
	}
	if request == nil {
		return nil, approvalNotFoundError(requestID)
	}
	if request.SourceDeviceID != device.ID {
		return nil, NewError("approval_not_source", "Only the source device holding the original request may decide it.", false, map[string]any{
			"request_id":            requestID,
			"request_source_device": request.SourceDeviceID,
			"caller_device_id":      device.ID,
		})
	}
	if request.ThreadID != req.ThreadID {
		return nil, approvalRequestMismatchError(request, req.ThreadID)
	}

	existing, existingErr := readApprovalDecisionForRequestTx(ctx, tx, workspaceID, requestID, true)
	if existingErr != nil {
		return nil, existingErr
	}
	if existing != nil {
		if existing.DecisionID == req.DecisionID {
			if existing.Decision != req.Decision || existing.ThreadID != req.ThreadID ||
				existing.SourceDeviceID != req.SourceDeviceID || existing.FencingToken != req.FencingToken {
				return nil, decisionConflictError(existing, req)
			}
			record, recordErr := approvalDecisionRecordFromRow(request, existing, true)
			if recordErr != nil {
				return nil, recordErr
			}
			return record, nil
		}
		record, recordErr := approvalDecisionRecordFromRow(request, existing, false)
		if recordErr != nil {
			return nil, recordErr
		}
		return nil, NewError("approval_already_decided",
			fmt.Sprintf("Approval request %s already has decision %s.", requestID, existing.DecisionID), false,
			map[string]any{
				"request_id": requestID,
				"decision":   record,
			})
	}
	if request.ExpiresAt <= unix(now) {
		return nil, approvalExpiredError(request)
	}

	lease, leaseErr := readLeaseTx(ctx, tx, workspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if lease == nil || lease.ReleasedAt != nil || lease.DeviceID != device.ID ||
		lease.FencingToken != req.FencingToken || lease.ExpiresAt <= unix(now) {
		return nil, approvalStaleTokenError(workspaceID, req.FencingToken, lease)
	}

	if _, err := tx.ExecContext(ctx,
		`INSERT INTO approval_decisions(
		     workspace_id, request_id, decision_id, thread_id, source_device_id,
		     fencing_token, decision, execution, native_verified, decided_at)
		 VALUES ($1,$2,$3,$4,$5,$6,$7,'pending',false,$8)`,
		workspaceID, requestID, req.DecisionID, req.ThreadID, req.SourceDeviceID,
		req.FencingToken, req.Decision, unix(now),
	); err != nil {
		return nil, internalError("insert approval decision", err)
	}
	created, createdErr := readApprovalDecisionTx(ctx, tx, workspaceID, requestID, req.DecisionID, true)
	if createdErr != nil {
		return nil, createdErr
	}
	if created == nil {
		return nil, internalError("read approval decision after insert", fmt.Errorf("decision row missing"))
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit approval decision", err)
	}
	return approvalDecisionRecordFromRow(request, created, false)
}

// ReportApprovalExecution stores the source-side native execution receipt for
// one decision. A lost receipt is reported as unknown. unknown may be promoted
// to executed or rejected only when native_verified is true; a terminal result
// never changes.
func (s *Store) ReportApprovalExecution(ctx context.Context, workspaceID string, device *Device, requestID, decisionID string, req *protocol.ApprovalExecutionRequest, now time.Time) (*protocol.ApprovalDecisionRecord, *Error) {
	if device.ID != req.SourceDeviceID {
		return nil, NewError("approval_not_source", "Only the source device may report the execution receipt.", false, map[string]any{
			"request_id":       requestID,
			"decision_id":      decisionID,
			"source_device_id": req.SourceDeviceID,
			"caller_device_id": device.ID,
		})
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin approval receipt transaction", err)
	}
	defer func() { _ = tx.Rollback() }()
	request, requestErr := readApprovalRequestTx(ctx, tx, workspaceID, requestID, false)
	if requestErr != nil {
		return nil, requestErr
	}
	if request == nil {
		return nil, approvalNotFoundError(requestID)
	}
	decision, decisionErr := readApprovalDecisionTx(ctx, tx, workspaceID, requestID, decisionID, true)
	if decisionErr != nil {
		return nil, decisionErr
	}
	if decision == nil {
		return nil, decisionNotFoundError(requestID, decisionID)
	}
	if decision.SourceDeviceID != device.ID {
		return nil, NewError("approval_not_source", "Only the source device may report the execution receipt.", false, map[string]any{
			"request_id":             requestID,
			"decision_id":            decisionID,
			"decision_source_device": decision.SourceDeviceID,
			"caller_device_id":       device.ID,
		})
	}

	replayed := false
	switch {
	case decision.Execution == req.Execution:
		replayed = true
	case decision.Execution == protocol.ApprovalExecutionPending:
		// The first report may be executed, rejected or unknown.
	case decision.Execution == protocol.ApprovalExecutionUnknown:
		if !req.NativeVerified {
			return nil, NewError("native_verification_required",
				"An unknown receipt may only be advanced after native verification.", false,
				map[string]any{
					"request_id":  requestID,
					"decision_id": decisionID,
					"execution":   decision.Execution,
				})
		}
	default:
		return nil, decisionExecutionConflictError(decision, req.Execution)
	}
	if !replayed {
		if _, err := tx.ExecContext(ctx,
			`UPDATE approval_decisions
			    SET execution = $4, native_verified = $5, reported_at = $6
			  WHERE workspace_id = $1 AND request_id = $2 AND decision_id = $3`,
			workspaceID, requestID, decisionID, req.Execution, req.NativeVerified, unix(now),
		); err != nil {
			return nil, internalError("update approval execution receipt", err)
		}
		decision.Execution = req.Execution
		decision.NativeVerified = req.NativeVerified
		decision.ReportedAt = sql.NullInt64{Int64: unix(now), Valid: true}
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit approval execution receipt", err)
	}
	return approvalDecisionRecordFromRow(request, decision, replayed)
}

// GetApprovalDecision returns one decision and its current execution receipt.
func (s *Store) GetApprovalDecision(ctx context.Context, workspaceID, requestID, decisionID string) (*protocol.ApprovalDecisionRecord, *Error) {
	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin approval decision read", err)
	}
	defer func() { _ = tx.Rollback() }()
	request, requestErr := readApprovalRequestTx(ctx, tx, workspaceID, requestID, false)
	if requestErr != nil {
		return nil, requestErr
	}
	if request == nil {
		return nil, approvalNotFoundError(requestID)
	}
	decision, decisionErr := readApprovalDecisionTx(ctx, tx, workspaceID, requestID, decisionID, false)
	if decisionErr != nil {
		return nil, decisionErr
	}
	if decision == nil {
		return nil, decisionNotFoundError(requestID, decisionID)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit approval decision read", err)
	}
	return approvalDecisionRecordFromRow(request, decision, false)
}

func readApprovalRequestTx(ctx context.Context, tx *sql.Tx, workspaceID, requestID string, forUpdate bool) (*approvalRequestRow, *Error) {
	query := `SELECT ` + approvalRequestColumns + ` FROM approval_requests WHERE workspace_id = $1 AND request_id = $2`
	if forUpdate {
		query += ` FOR UPDATE`
	}
	var row approvalRequestRow
	err := tx.QueryRowContext(ctx, query, workspaceID, requestID).Scan(
		&row.WorkspaceID, &row.RequestID, &row.ThreadID, &row.SourceDeviceID, &row.ExpiresAt, &row.CreatedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read approval request", err)
	}
	return &row, nil
}

func readApprovalDecisionTx(ctx context.Context, tx *sql.Tx, workspaceID, requestID, decisionID string, forUpdate bool) (*approvalDecisionRow, *Error) {
	query := `SELECT ` + approvalDecisionColumns + `
	           FROM approval_decisions
	          WHERE workspace_id = $1 AND request_id = $2 AND decision_id = $3`
	if forUpdate {
		query += ` FOR UPDATE`
	}
	return scanApprovalDecision(tx.QueryRowContext(ctx, query, workspaceID, requestID, decisionID))
}

func readApprovalDecisionForRequestTx(ctx context.Context, tx *sql.Tx, workspaceID, requestID string, forUpdate bool) (*approvalDecisionRow, *Error) {
	query := `SELECT ` + approvalDecisionColumns + `
	           FROM approval_decisions
	          WHERE workspace_id = $1 AND request_id = $2`
	if forUpdate {
		query += ` FOR UPDATE`
	}
	return scanApprovalDecision(tx.QueryRowContext(ctx, query, workspaceID, requestID))
}

func scanApprovalDecision(row *sql.Row) (*approvalDecisionRow, *Error) {
	var value approvalDecisionRow
	err := row.Scan(
		&value.WorkspaceID, &value.RequestID, &value.DecisionID, &value.ThreadID,
		&value.SourceDeviceID, &value.FencingToken, &value.Decision, &value.Execution,
		&value.NativeVerified, &value.DecidedAt, &value.ReportedAt,
	)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read approval decision", err)
	}
	return &value, nil
}

func approvalRequestStatusTx(ctx context.Context, tx *sql.Tx, workspaceID, requestID string) (string, *Error) {
	var execution string
	err := tx.QueryRowContext(ctx,
		`SELECT execution FROM approval_decisions WHERE workspace_id = $1 AND request_id = $2`,
		workspaceID, requestID,
	).Scan(&execution)
	if errors.Is(err, sql.ErrNoRows) {
		return "pending", nil
	}
	if err != nil {
		return "", internalError("read approval request status", err)
	}
	if execution == protocol.ApprovalExecutionExecuted || execution == protocol.ApprovalExecutionRejected {
		return "resolved", nil
	}
	return "pending", nil
}

func approvalDecisionRecordFromRow(request *approvalRequestRow, decision *approvalDecisionRow, replayed bool) (*protocol.ApprovalDecisionRecord, *Error) {
	record := &protocol.ApprovalDecisionRecord{
		WorkspaceID:    decision.WorkspaceID,
		RequestID:      decision.RequestID,
		DecisionID:     decision.DecisionID,
		ThreadID:       decision.ThreadID,
		SourceDeviceID: decision.SourceDeviceID,
		FencingToken:   decision.FencingToken,
		Decision:       decision.Decision,
		Execution:      decision.Execution,
		NativeVerified: decision.NativeVerified,
		ExpiresAt:      request.ExpiresAt,
		DecidedAt:      decision.DecidedAt,
		Replayed:       replayed,
	}
	if decision.ReportedAt.Valid {
		value := decision.ReportedAt.Int64
		record.ReportedAt = &value
	}
	return record, nil
}

func approvalNotFoundError(requestID string) *Error {
	return NewError("approval_not_found", fmt.Sprintf("Approval request %s does not exist.", requestID), false, map[string]any{
		"request_id": requestID,
	})
}

func decisionNotFoundError(requestID, decisionID string) *Error {
	return NewError("decision_not_found", fmt.Sprintf("Decision %s does not exist for approval request %s.", decisionID, requestID), false, map[string]any{
		"request_id":  requestID,
		"decision_id": decisionID,
	})
}

func approvalRequestMismatchError(request *approvalRequestRow, submittedThread string) *Error {
	return NewError("approval_request_mismatch", "The decision does not match the request thread.", false, map[string]any{
		"request_id":          request.RequestID,
		"request_thread_id":   request.ThreadID,
		"submitted_thread_id": submittedThread,
	})
}

func decisionConflictError(existing *approvalDecisionRow, submitted *protocol.ApprovalDecisionRequest) *Error {
	return NewError("decision_conflict", "The decision ID is already bound to a different decision.", false, map[string]any{
		"request_id":  existing.RequestID,
		"decision_id": existing.DecisionID,
		"existing": map[string]any{
			"decision":         existing.Decision,
			"thread_id":        existing.ThreadID,
			"source_device_id": existing.SourceDeviceID,
			"fencing_token":    existing.FencingToken,
			"execution":        existing.Execution,
		},
		"submitted": map[string]any{
			"decision":         submitted.Decision,
			"thread_id":        submitted.ThreadID,
			"source_device_id": submitted.SourceDeviceID,
			"fencing_token":    submitted.FencingToken,
		},
	})
}

func approvalExpiredError(request *approvalRequestRow) *Error {
	return NewError("approval_expired", fmt.Sprintf("Approval request %s expired at %d.", request.RequestID, request.ExpiresAt), false, map[string]any{
		"request_id": request.RequestID,
		"expires_at": request.ExpiresAt,
	})
}

func approvalStaleTokenError(workspaceID string, submitted int64, current *leaseRow) *Error {
	details := map[string]any{
		"workspace_id":    workspaceID,
		"submitted_token": submitted,
	}
	if current != nil {
		details["current"] = leaseHolder(current)
	}
	return NewError("stale_fencing_token", "The decision fencing token is not the current source lease generation.", false, details)
}

func decisionExecutionConflictError(decision *approvalDecisionRow, submitted string) *Error {
	return NewError("decision_execution_conflict", "A terminal execution receipt cannot be changed.", false, map[string]any{
		"request_id":          decision.RequestID,
		"decision_id":         decision.DecisionID,
		"current_execution":   decision.Execution,
		"submitted_execution": submitted,
	})
}
