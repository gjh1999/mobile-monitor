package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"

	"lanxi/server/internal/protocol"
)

const (
	defaultLeaseTTL = 30
	minLeaseTTL     = 5
	maxLeaseTTL     = 3600
)

type leaseRow struct {
	LeaseID      string
	DeviceID     string
	FencingToken int64
	ExpiresAt    int64
	TTLSeconds   int
	ReleasedAt   *int64
}

// AcquireLease creates a new lease epoch, or renews the caller's still-active
// lease without changing its fencing token.
func (s *Store) AcquireLease(ctx context.Context, workspaceID string, device *Device, req protocol.AcquireRequest, now time.Time) (*protocol.LeaseResponse, *Error) {
	ttl := normalizeTTL(req.TTLSeconds)
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin lease acquire", err)
	}
	defer func() { _ = tx.Rollback() }()

	var branch string
	var fencingToken int64
	if err := tx.QueryRowContext(ctx,
		`SELECT branch, fencing_token FROM workspaces WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&branch, &fencingToken); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for lease", err)
	}
	if req.Branch != branch {
		return nil, NewError("branch_mismatch", fmt.Sprintf("Request branch %q does not match registered branch %q.", req.Branch, branch), false, map[string]any{
			"submitted_branch":  req.Branch,
			"registered_branch": branch,
		})
	}

	current, currentErr := readLeaseTx(ctx, tx, workspaceID)
	if currentErr != nil {
		return nil, currentErr
	}
	nowUnix := unix(now)
	guard, guardErr := readInProgressHandoffTx(ctx, tx, workspaceID)
	if guardErr != nil {
		return nil, guardErr
	}
	if guard != nil {
		// While a handoff is in flight, only the source may extend its own
		// still-active lease during the source-controlled phases. All other
		// acquisitions must use the handoff acquire action.
		allowed := false
		if guard.State == protocol.HandoffStateQuiescing ||
			guard.State == protocol.HandoffStateSyncing ||
			guard.State == protocol.HandoffStateSnapshotCommitted {
			allowed = device.ID == guard.SourceDeviceID && current != nil &&
				current.ReleasedAt == nil && current.ExpiresAt > nowUnix &&
				current.DeviceID == device.ID && current.FencingToken == guard.FencingToken
		}
		if !allowed {
			return nil, handoffReservedError(guard, "lease_acquire")
		}
	}
	if current != nil && current.ReleasedAt == nil && current.ExpiresAt > nowUnix {
		if current.DeviceID != device.ID {
			return nil, NewError("lease_held", fmt.Sprintf("Workspace %s already has an active writer.", workspaceID), false, map[string]any{
				"holder": leaseHolder(current),
			})
		}
		// A retry of acquire while the same device still holds the lease is
		// idempotent: keep the epoch and extend the deadline.
		expires := nowUnix + int64(ttl)
		if _, err := tx.ExecContext(ctx,
			`UPDATE workspace_leases SET expires_at = $2, ttl_seconds = $3, updated_at = $4 WHERE workspace_id = $1`,
			workspaceID, expires, ttl, nowUnix,
		); err != nil {
			return nil, internalError("extend own lease", err)
		}
		if err := tx.Commit(); err != nil {
			return nil, internalError("commit own lease", err)
		}
		return s.leaseResponse(ctx, workspaceID, current.LeaseID, device.ID, current.FencingToken, expires, ttl)
	}

	nextToken := fencingToken + 1
	if _, err := tx.ExecContext(ctx,
		`UPDATE workspaces SET fencing_token = $2 WHERE workspace_id = $1`,
		workspaceID, nextToken,
	); err != nil {
		return nil, internalError("increment fencing token", err)
	}
	leaseID := leaseIDForDevice(device.ID, nextToken)
	expires := nowUnix + int64(ttl)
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
		workspaceID, leaseID, device.ID, nextToken, expires, ttl, nowUnix,
	); err != nil {
		return nil, internalError("write lease", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit lease acquire", err)
	}
	return s.leaseResponse(ctx, workspaceID, leaseID, device.ID, nextToken, expires, ttl)
}

// RenewLease extends a valid lease without changing its fencing token.
func (s *Store) RenewLease(ctx context.Context, workspaceID string, device *Device, req protocol.LeaseRequest, now time.Time) (*protocol.LeaseResponse, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin lease renew", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID); err != nil {
		return nil, internalError("lock workspace for renew", err)
	}
	current, leaseErr := readLeaseTx(ctx, tx, workspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if problem := checkLease(workspaceID, current, device.ID, req, unix(now), true); problem != nil {
		return nil, problem
	}
	expires := unix(now) + int64(current.TTLSeconds)
	if _, err := tx.ExecContext(ctx,
		`UPDATE workspace_leases SET expires_at = $2, updated_at = $3 WHERE workspace_id = $1`,
		workspaceID, expires, unix(now),
	); err != nil {
		return nil, internalError("extend lease", err)
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit lease renew", err)
	}
	return s.leaseResponse(ctx, workspaceID, current.LeaseID, current.DeviceID, current.FencingToken, expires, current.TTLSeconds)
}

// ReleaseLease surrenders the write lease and permanently invalidates its
// lease_id and fencing token.
func (s *Store) ReleaseLease(ctx context.Context, workspaceID string, device *Device, req protocol.LeaseRequest, now time.Time) (*protocol.ReleaseResponse, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin lease release", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID); err != nil {
		return nil, internalError("lock workspace for release", err)
	}
	guard, guardErr := readInProgressHandoffTx(ctx, tx, workspaceID)
	if guardErr != nil {
		return nil, guardErr
	}
	if guard != nil {
		return nil, handoffReservedError(guard, "lease_release")
	}
	current, leaseErr := readLeaseTx(ctx, tx, workspaceID)
	if leaseErr != nil {
		return nil, leaseErr
	}
	if current == nil || current.LeaseID != req.LeaseID || current.FencingToken != req.FencingToken {
		return nil, fenceError(workspaceID, req, current)
	}
	releasedAt := unix(now)
	if current.ReleasedAt == nil {
		if _, err := tx.ExecContext(ctx,
			`UPDATE workspace_leases SET released_at = $2, expires_at = $2, updated_at = $2 WHERE workspace_id = $1`,
			workspaceID, releasedAt,
		); err != nil {
			return nil, internalError("release lease", err)
		}
	} else {
		releasedAt = *current.ReleasedAt
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit lease release", err)
	}
	return &protocol.ReleaseResponse{
		WorkspaceID:  workspaceID,
		Released:     true,
		LeaseID:      req.LeaseID,
		FencingToken: req.FencingToken,
		ReleasedAt:   releasedAt,
	}, nil
}

func (s *Store) leaseResponse(ctx context.Context, workspaceID, leaseID, deviceID string, token, expires int64, ttl int) (*protocol.LeaseResponse, *Error) {
	heads, err := s.streamHeads(ctx, workspaceID)
	if err != nil {
		return nil, err
	}
	return &protocol.LeaseResponse{
		WorkspaceID:       workspaceID,
		LeaseID:           leaseID,
		DeviceID:          deviceID,
		FencingToken:      token,
		ExpiresAt:         expires,
		RenewAfterSeconds: renewAfter(ttl),
		StreamHeads:       heads,
	}, nil
}

func (s *Store) streamHeads(ctx context.Context, workspaceID string) (map[string]int64, *Error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT stream, head_seq FROM workspace_streams WHERE workspace_id = $1 ORDER BY stream`,
		workspaceID,
	)
	if err != nil {
		return nil, internalError("read stream heads", err)
	}
	defer rows.Close()
	heads := map[string]int64{}
	for rows.Next() {
		var stream string
		var head int64
		if err := rows.Scan(&stream, &head); err != nil {
			return nil, internalError("scan stream head", err)
		}
		heads[stream] = head
	}
	if err := rows.Err(); err != nil {
		return nil, internalError("iterate stream heads", err)
	}
	return heads, nil
}

func readLeaseTx(ctx context.Context, tx *sql.Tx, workspaceID string) (*leaseRow, *Error) {
	var row leaseRow
	var released sql.NullInt64
	err := tx.QueryRowContext(ctx,
		`SELECT lease_id, device_id, fencing_token, expires_at, ttl_seconds, released_at
		   FROM workspace_leases WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&row.LeaseID, &row.DeviceID, &row.FencingToken, &row.ExpiresAt, &row.TTLSeconds, &released)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, internalError("read lease", err)
	}
	if released.Valid {
		value := released.Int64
		row.ReleasedAt = &value
	}
	return &row, nil
}

// checkLease validates a lease for a new write. It is used by renew and file
// operations. When requireActive is true, a released row is fenced.
func checkLease(workspaceID string, current *leaseRow, deviceID string, req protocol.LeaseRequest, now int64, requireActive bool) *Error {
	if current == nil || current.LeaseID != req.LeaseID || current.FencingToken != req.FencingToken {
		return fenceError(workspaceID, req, current)
	}
	if current.ReleasedAt != nil {
		if requireActive {
			return fenceError(workspaceID, req, current)
		}
	}
	if current.DeviceID != deviceID {
		return fenceError(workspaceID, req, current)
	}
	if current.ExpiresAt <= now {
		return NewError("lease_expired", fmt.Sprintf("Lease %s has expired.", req.LeaseID), false, map[string]any{
			"submitted": map[string]any{"lease_id": req.LeaseID, "fencing_token": req.FencingToken},
			"current":   leaseHolder(current),
		})
	}
	return nil
}

func fenceError(workspaceID string, submitted protocol.LeaseRequest, current *leaseRow) *Error {
	details := map[string]any{
		"submitted": map[string]any{
			"lease_id":      submitted.LeaseID,
			"fencing_token": submitted.FencingToken,
		},
	}
	if current != nil {
		details["current"] = leaseHolder(current)
	}
	message := fmt.Sprintf("Fencing token %d is no longer current", submitted.FencingToken)
	if workspaceID != "" {
		message += " for " + workspaceID
	}
	message += "."
	return NewError("lease_fenced", message, false, details)
}

func leaseHolder(row *leaseRow) map[string]any {
	return map[string]any{
		"lease_id":      row.LeaseID,
		"device_id":     row.DeviceID,
		"fencing_token": row.FencingToken,
		"expires_at":    row.ExpiresAt,
	}
}

func normalizeTTL(ttl int) int {
	if ttl <= 0 {
		return defaultLeaseTTL
	}
	if ttl < minLeaseTTL {
		return minLeaseTTL
	}
	if ttl > maxLeaseTTL {
		return maxLeaseTTL
	}
	return ttl
}

func renewAfter(ttl int) int {
	value := ttl / 6
	if value < 1 {
		value = 1
	}
	return value
}

func leaseIDForDevice(deviceID string, token int64) string {
	short := strings.TrimPrefix(deviceID, "device_")
	short = strings.Map(func(r rune) rune {
		switch {
		case r >= 'A' && r <= 'Z', r >= 'a' && r <= 'z', r >= '0' && r <= '9', r == '-', r == '_':
			return r
		default:
			return '-'
		}
	}, short)
	if short == "" {
		short = "device"
	}
	return fmt.Sprintf("lease-%s-%d", short, token)
}
