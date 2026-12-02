package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

// Device is an authenticated client.
type Device struct {
	ID       string
	TenantID string
}

// Workspace is a synchronized project.
type Workspace struct {
	ID           string
	TenantID     string
	Branch       string
	FencingToken int64
	UsedBytes    int64
	QuotaBytes   int64
}

// HashToken derives the stored token verifier. Plain tokens are never stored.
func HashToken(token string) string {
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:])
}

// Authenticate resolves a bearer token to a device.
func (s *Store) Authenticate(ctx context.Context, token string) (*Device, *Error) {
	if token == "" {
		return nil, NewError("unauthorized", "Missing device token.", false, nil)
	}
	var device Device
	err := s.db.QueryRowContext(ctx,
		`SELECT device_id, tenant_id FROM devices WHERE token_sha256 = $1`,
		HashToken(token),
	).Scan(&device.ID, &device.TenantID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("unauthorized", "Invalid device token.", false, nil)
	}
	if err != nil {
		return nil, internalError("authenticate device", err)
	}
	return &device, nil
}

// WorkspaceForMember loads a workspace after checking membership.
func (s *Store) WorkspaceForMember(ctx context.Context, workspaceID, deviceID string) (*Workspace, *Error) {
	var workspace Workspace
	err := s.db.QueryRowContext(ctx,
		`SELECT w.workspace_id, w.tenant_id, w.branch, w.fencing_token, w.used_bytes, w.quota_bytes
		   FROM workspaces w
		   JOIN workspace_members m ON m.workspace_id = w.workspace_id
		  WHERE w.workspace_id = $1 AND m.device_id = $2`,
		workspaceID, deviceID,
	).Scan(&workspace.ID, &workspace.TenantID, &workspace.Branch, &workspace.FencingToken, &workspace.UsedBytes, &workspace.QuotaBytes)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, NewError("forbidden", fmt.Sprintf("Device is not a member of workspace %s.", workspaceID), false, nil)
	}
	if err != nil {
		return nil, internalError("load workspace", err)
	}
	return &workspace, nil
}

// AuthenticateWorkspace authenticates a bearer token and checks membership in
// one call.
func (s *Store) AuthenticateWorkspace(ctx context.Context, token, workspaceID string) (*Device, *Workspace, *Error) {
	device, err := s.Authenticate(ctx, token)
	if err != nil {
		return nil, nil, err
	}
	workspace, err := s.WorkspaceForMember(ctx, workspaceID, device.ID)
	if err != nil {
		return nil, nil, err
	}
	return device, workspace, nil
}

// CreateTenant inserts a tenant if absent.
func (s *Store) CreateTenant(ctx context.Context, tenantID string, now time.Time) *Error {
	if err := protocol.ValidateIdentifier("tenant_id", tenantID); err != nil {
		return NewError("bad_request", err.Message, false, err.Details)
	}
	if _, err := s.db.ExecContext(ctx,
		`INSERT INTO tenants(tenant_id, created_at) VALUES ($1, $2) ON CONFLICT (tenant_id) DO NOTHING`,
		tenantID, unix(now),
	); err != nil {
		return internalError("create tenant", err)
	}
	return nil
}

// CreateWorkspace inserts a workspace and its files stream if absent.
func (s *Store) CreateWorkspace(ctx context.Context, tenantID, workspaceID, branch string, quotaBytes int64, now time.Time) *Error {
	if err := protocol.ValidateIdentifier("workspace_id", workspaceID); err != nil {
		return NewError("bad_request", err.Message, false, err.Details)
	}
	if branch == "" {
		return NewError("bad_request", "branch is required", false, nil)
	}
	if quotaBytes < 0 {
		return NewError("bad_request", "quota_bytes must not be negative", false, nil)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return internalError("create workspace", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO workspaces(workspace_id, tenant_id, branch, quota_bytes, created_at)
		 VALUES ($1, $2, $3, $4, $5) ON CONFLICT (workspace_id) DO NOTHING`,
		workspaceID, tenantID, branch, quotaBytes, unix(now),
	); err != nil {
		return internalError("insert workspace", err)
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO workspace_streams(workspace_id, stream, head_seq, history_floor_seq)
		 VALUES ($1, $2, 0, 0) ON CONFLICT (workspace_id, stream) DO NOTHING`,
		workspaceID, protocol.StreamFiles,
	); err != nil {
		return internalError("insert files stream", err)
	}
	if err := tx.Commit(); err != nil {
		return internalError("commit workspace", err)
	}
	return nil
}

// CreateDevice inserts a device if absent. The caller supplies the plain token;
// only its SHA-256 verifier is stored.
func (s *Store) CreateDevice(ctx context.Context, tenantID, deviceID, token string, now time.Time) *Error {
	if err := protocol.ValidateIdentifier("device_id", deviceID); err != nil {
		return NewError("bad_request", err.Message, false, err.Details)
	}
	if token == "" {
		return NewError("bad_request", "device token is required", false, nil)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return internalError("create device", err)
	}
	defer func() { _ = tx.Rollback() }()
	var existingTenant string
	scanErr := tx.QueryRowContext(ctx, `SELECT tenant_id FROM devices WHERE device_id = $1 FOR UPDATE`, deviceID).Scan(&existingTenant)
	switch {
	case errors.Is(scanErr, sql.ErrNoRows):
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO devices(device_id, tenant_id, token_sha256, created_at) VALUES ($1, $2, $3, $4)`,
			deviceID, tenantID, HashToken(token), unix(now),
		); err != nil {
			return internalError("insert device", err)
		}
	case scanErr != nil:
		return internalError("read existing device", scanErr)
	case existingTenant != tenantID:
		return NewError("bad_request", fmt.Sprintf("device %s belongs to another tenant", deviceID), false, nil)
	default:
		// Re-running create-device rotates the bearer token deliberately.
		if _, err := tx.ExecContext(ctx,
			`UPDATE devices SET token_sha256 = $2 WHERE device_id = $1`,
			deviceID, HashToken(token),
		); err != nil {
			return internalError("rotate device token", err)
		}
	}
	if err := tx.Commit(); err != nil {
		return internalError("commit device", err)
	}
	return nil
}

// AddMember grants a device access to a workspace.
func (s *Store) AddMember(ctx context.Context, workspaceID, deviceID, role string) *Error {
	if role == "" {
		role = "writer"
	}
	if _, err := s.db.ExecContext(ctx,
		`INSERT INTO workspace_members(workspace_id, device_id, role)
		 VALUES ($1, $2, $3) ON CONFLICT (workspace_id, device_id) DO NOTHING`,
		workspaceID, deviceID, role,
	); err != nil {
		return internalError("add workspace member", err)
	}
	return nil
}

// SetQuota changes the workspace quota. It is used by tests and operators.
func (s *Store) SetQuota(ctx context.Context, workspaceID string, quotaBytes int64) *Error {
	if _, err := s.db.ExecContext(ctx, `UPDATE workspaces SET quota_bytes = $2 WHERE workspace_id = $1`, workspaceID, quotaBytes); err != nil {
		return internalError("set quota", err)
	}
	return nil
}
