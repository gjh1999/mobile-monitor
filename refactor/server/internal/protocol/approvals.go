package protocol

import "strings"

// P3 approval decisions and source execution receipts.
const (
	ApprovalDecisionAcceptOnce = "accept_once"
	ApprovalDecisionDeny       = "deny"

	ApprovalExecutionPending  = "pending"
	ApprovalExecutionExecuted = "executed"
	ApprovalExecutionRejected = "rejected"
	ApprovalExecutionUnknown  = "unknown"
)

// ApprovalRequestCreate registers one source-side pending approval request.
// The protocol freezes the decision endpoint but not request creation; this
// extension is documented in refactor/server/README.md for the reviewer.
type ApprovalRequestCreate struct {
	RequestID      string `json:"request_id"`
	ThreadID       string `json:"thread_id"`
	SourceDeviceID string `json:"source_device_id"`
	ExpiresAt      int64  `json:"expires_at"`
}

// ApprovalRequestRecord is the persisted request identity and validity.
type ApprovalRequestRecord struct {
	WorkspaceID    string `json:"workspace_id"`
	RequestID      string `json:"request_id"`
	ThreadID       string `json:"thread_id"`
	SourceDeviceID string `json:"source_device_id"`
	ExpiresAt      int64  `json:"expires_at"`
	Status         string `json:"status"`
	CreatedAt      int64  `json:"created_at"`
	Replayed       bool   `json:"replayed"`
}

// ApprovalDecisionRequest is POST
// /api/v1/workspaces/{id}/approvals/{request_id}/decision.
type ApprovalDecisionRequest struct {
	DecisionID     string `json:"decision_id"`
	SourceDeviceID string `json:"source_device_id"`
	ThreadID       string `json:"thread_id"`
	FencingToken   int64  `json:"fencing_token"`
	Decision       string `json:"decision"`
}

// ApprovalExecutionRequest reports the source-side native execution result for
// one decision. unknown may later be promoted to executed or rejected only
// when native_verified is true.
type ApprovalExecutionRequest struct {
	SourceDeviceID string `json:"source_device_id"`
	Execution      string `json:"execution"`
	NativeVerified bool   `json:"native_verified"`
}

// ApprovalDecisionRecord is the durable decision plus its execution receipt.
type ApprovalDecisionRecord struct {
	WorkspaceID    string `json:"workspace_id"`
	RequestID      string `json:"request_id"`
	DecisionID     string `json:"decision_id"`
	ThreadID       string `json:"thread_id"`
	SourceDeviceID string `json:"source_device_id"`
	FencingToken   int64  `json:"fencing_token"`
	Decision       string `json:"decision"`
	Execution      string `json:"execution"`
	NativeVerified bool   `json:"native_verified"`
	ExpiresAt      int64  `json:"expires_at"`
	DecidedAt      int64  `json:"decided_at"`
	ReportedAt     *int64 `json:"reported_at,omitempty"`
	Replayed       bool   `json:"replayed"`
}

// Validate checks one approval request registration.
func (r *ApprovalRequestCreate) Validate(now int64) *ValidationError {
	if err := validateOpaqueID("request_id", r.RequestID); err != nil {
		return err
	}
	if err := validateOpaqueID("thread_id", r.ThreadID); err != nil {
		return err
	}
	if err := validateOpaqueID("source_device_id", r.SourceDeviceID); err != nil {
		return err
	}
	if r.ExpiresAt <= now {
		return invalid("expires_at must be in the future")
	}
	return nil
}

// Validate checks one decision submission.
func (r *ApprovalDecisionRequest) Validate() *ValidationError {
	if err := validateOpaqueID("decision_id", r.DecisionID); err != nil {
		return err
	}
	if err := validateOpaqueID("source_device_id", r.SourceDeviceID); err != nil {
		return err
	}
	if err := validateOpaqueID("thread_id", r.ThreadID); err != nil {
		return err
	}
	if r.FencingToken < 0 {
		return invalid("fencing_token must not be negative")
	}
	if r.Decision != ApprovalDecisionAcceptOnce && r.Decision != ApprovalDecisionDeny {
		return invalid("decision must be accept_once or deny")
	}
	return nil
}

// Validate checks one execution receipt report.
func (r *ApprovalExecutionRequest) Validate() *ValidationError {
	if err := validateOpaqueID("source_device_id", r.SourceDeviceID); err != nil {
		return err
	}
	switch strings.ToLower(r.Execution) {
	case ApprovalExecutionExecuted, ApprovalExecutionRejected, ApprovalExecutionUnknown:
		r.Execution = strings.ToLower(r.Execution)
		return nil
	default:
		return invalid("execution must be executed, rejected or unknown")
	}
}
