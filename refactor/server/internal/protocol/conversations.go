package protocol

import (
	"crypto/sha256"
	"encoding/hex"
	"strings"
	"unicode/utf8"
)

// P2 conversation mirror constants from refactor/docs/P2会话同步协议.md.
const (
	ConversationKindMessage    = "message"
	ConversationKindToolCall   = "tool_call"
	ConversationKindToolResult = "tool_result"
	ConversationKindApproval   = "approval"
	ConversationKindTurnStatus = "turn_status"

	DefaultConversationEventLimit = 100
	MaxConversationEventLimit     = 1000
	MaxConversationContentBytes   = 256 << 10
	maxConversationIDBytes        = 256
	maxConversationLabelBytes     = 128
)

// ConversationEventRequest is POST /api/v1/conversations/events. The
// authenticated device is the source device; it is not part of the body.
type ConversationEventRequest struct {
	WorkspaceID   string `json:"workspace_id"`
	ThreadID      string `json:"thread_id"`
	SourceEventID string `json:"source_event_id"`
	TurnID        string `json:"turn_id"`
	ItemID        string `json:"item_id"`
	Kind          string `json:"kind"`
	Role          string `json:"role"`
	Content       string `json:"content"`
	Status        string `json:"status"`
	Timestamp     int64  `json:"timestamp"`
}

// ConversationEvent is one committed mirror event. Only display, ordering and
// recovery fields are persisted; raw source events are never stored.
type ConversationEvent struct {
	EventID       string `json:"event_id"`
	WorkspaceID   string `json:"workspace_id"`
	ThreadID      string `json:"thread_id"`
	Seq           int64  `json:"seq"`
	DeviceID      string `json:"device_id"`
	SourceEventID string `json:"source_event_id"`
	TurnID        string `json:"turn_id"`
	ItemID        string `json:"item_id"`
	Kind          string `json:"kind"`
	Role          string `json:"role"`
	Content       string `json:"content"`
	Status        string `json:"status"`
	Timestamp     int64  `json:"timestamp"`
	ContentSHA256 string `json:"content_sha256"`
	CommittedAt   int64  `json:"committed_at"`
}

// ConversationEventResponse is the receipt for a first write or a replay.
type ConversationEventResponse struct {
	ThreadID      string            `json:"thread_id"`
	SourceEventID string            `json:"source_event_id"`
	Replayed      bool              `json:"replayed"`
	Event         ConversationEvent `json:"event"`
}

// ConversationSummary is one active thread projection.
type ConversationSummary struct {
	WorkspaceID string `json:"workspace_id"`
	ThreadID    string `json:"thread_id"`
	HeadSeq     int64  `json:"head_seq"`
	CreatedAt   int64  `json:"created_at"`
	UpdatedAt   int64  `json:"updated_at"`
}

// Tombstone is the durable deletion marker. It survives event cleanup and
// device acknowledgements.
type Tombstone struct {
	ThreadID       string `json:"thread_id"`
	DeletionID     string `json:"deletion_id"`
	Seq            int64  `json:"seq"`
	SummarySHA256  string `json:"summary_sha256"`
	TargetThreadID string `json:"target_thread_id"`
	TargetItemID   string `json:"target_item_id"`
}

// ConversationDeletion is a tombstone plus server-side audit metadata. The
// request digest is never serialized; it is used only for idempotent retries.
type ConversationDeletion struct {
	Tombstone
	WorkspaceID    string `json:"workspace_id"`
	SourceDeviceID string `json:"source_device_id"`
	CreatedAt      int64  `json:"created_at"`
	RequestDigest  string `json:"-"`
}

// ConversationListResponse is GET /api/v1/conversations.
type ConversationListResponse struct {
	Conversations []ConversationSummary `json:"conversations"`
	Tombstones    []Tombstone           `json:"tombstones"`
}

// ConversationEventsResponse is GET /api/v1/conversations/{id}/events.
type ConversationEventsResponse struct {
	WorkspaceID string              `json:"workspace_id"`
	ThreadID    string              `json:"thread_id"`
	AfterSeq    int64               `json:"after_seq"`
	HeadSeq     int64               `json:"head_seq"`
	Events      []ConversationEvent `json:"events"`
	HasMore     bool                `json:"has_more"`
}

// ConversationDeletionRequest is POST /api/v1/conversations/{id}/deletions.
type ConversationDeletionRequest struct {
	WorkspaceID    string `json:"workspace_id"`
	DeletionID     string `json:"deletion_id"`
	SummarySHA256  string `json:"summary_sha256"`
	TargetThreadID string `json:"target_thread_id"`
	TargetItemID   string `json:"target_item_id"`
}

// ConversationDeletionResponse returns the committed tombstone. Replayed is
// true when the same deletion ID and parameters were already committed.
type ConversationDeletionResponse struct {
	WorkspaceID string               `json:"workspace_id"`
	ThreadID    string               `json:"thread_id"`
	DeletionID  string               `json:"deletion_id"`
	Replayed    bool                 `json:"replayed"`
	Deletion    ConversationDeletion `json:"deletion"`
}

// DeletionAckRequest is POST /api/v1/conversations/{id}/deletions/{deletion_id}/ack.
type DeletionAckRequest struct {
	WorkspaceID string `json:"workspace_id"`
}

// DeletionAck is one device's durable cleanup receipt.
type DeletionAck struct {
	DeviceID string `json:"device_id"`
	AckedAt  int64  `json:"acked_at"`
}

// DeletionAckResponse is the idempotent per-device acknowledgement result.
type DeletionAckResponse struct {
	WorkspaceID      string        `json:"workspace_id"`
	ThreadID         string        `json:"thread_id"`
	DeletionID       string        `json:"deletion_id"`
	DeviceID         string        `json:"device_id"`
	Replayed         bool          `json:"replayed"`
	AckedAt          int64         `json:"acked_at"`
	MemberCount      int           `json:"member_count"`
	AckedDeviceCount int           `json:"acked_device_count"`
	PendingDeviceIDs []string      `json:"pending_device_ids"`
	Acks             []DeletionAck `json:"acks"`
}

// DeletionProgressResponse is GET /api/v1/conversations/{id}/deletions/{deletion_id}.
type DeletionProgressResponse struct {
	WorkspaceID      string               `json:"workspace_id"`
	Deletion         ConversationDeletion `json:"deletion"`
	MemberCount      int                  `json:"member_count"`
	AckedDeviceCount int                  `json:"acked_device_count"`
	PendingDeviceIDs []string             `json:"pending_device_ids"`
	Acks             []DeletionAck        `json:"acks"`
}

// ConversationEventDigest is the canonical digest used to tell an idempotent
// replay from a conflicting reuse of the same source event ID. Every request
// field except the authenticated device participates; the dedup key itself is
// scoped by (workspace, thread, device, source_event_id).
func ConversationEventDigest(req ConversationEventRequest) string {
	obj := canonObject{
		"workspace_id":    req.WorkspaceID,
		"thread_id":       req.ThreadID,
		"source_event_id": req.SourceEventID,
		"turn_id":         req.TurnID,
		"item_id":         req.ItemID,
		"kind":            req.Kind,
		"role":            req.Role,
		"content":         req.Content,
		"status":          req.Status,
		"timestamp":       req.Timestamp,
	}
	var b strings.Builder
	writeCanonical(&b, obj)
	sum := sha256.Sum256([]byte(b.String()))
	return hex.EncodeToString(sum[:])
}

// ConversationDeletionDigest is the canonical digest for idempotent deletion
// retries.
func ConversationDeletionDigest(workspaceID, sourceThreadID string, req ConversationDeletionRequest) string {
	obj := canonObject{
		"workspace_id":     workspaceID,
		"thread_id":        sourceThreadID,
		"deletion_id":      req.DeletionID,
		"summary_sha256":   req.SummarySHA256,
		"target_thread_id": req.TargetThreadID,
		"target_item_id":   req.TargetItemID,
	}
	var b strings.Builder
	writeCanonical(&b, obj)
	sum := sha256.Sum256([]byte(b.String()))
	return hex.EncodeToString(sum[:])
}

// ContentSHA256 hashes the exact UTF-8 bytes of an event's display content.
// The same function is used for the summary target verification.
func ContentSHA256(content string) string {
	sum := sha256.Sum256([]byte(content))
	return hex.EncodeToString(sum[:])
}

// ValidateConversationID accepts opaque thread, turn, item and source event
// identifiers. They are never used as filesystem paths.
func ValidateConversationID(field, value string) *ValidationError {
	if value == "" {
		return invalid("%s is required", field)
	}
	if len(value) > maxConversationIDBytes {
		return invalid("%s must be at most %d bytes", field, maxConversationIDBytes)
	}
	if !utf8.ValidString(value) {
		return invalid("%s is not valid UTF-8", field)
	}
	for _, r := range value {
		if r < 0x20 || r == 0x7f {
			return invalid("%s contains a control character", field)
		}
	}
	return nil
}

func validateConversationLabel(field, value string, required bool) *ValidationError {
	if value == "" {
		if required {
			return invalid("%s is required", field)
		}
		return nil
	}
	if len(value) > maxConversationLabelBytes {
		return invalid("%s must be at most %d bytes", field, maxConversationLabelBytes)
	}
	if !utf8.ValidString(value) {
		return invalid("%s is not valid UTF-8", field)
	}
	for _, r := range value {
		if r < 0x20 || r == 0x7f {
			return invalid("%s contains a control character", field)
		}
	}
	return nil
}

// ValidateConversationKind accepts the five mirror event kinds.
func ValidateConversationKind(kind string) *ValidationError {
	switch kind {
	case ConversationKindMessage, ConversationKindToolCall, ConversationKindToolResult,
		ConversationKindApproval, ConversationKindTurnStatus:
		return nil
	default:
		return invalid("kind must be one of message, tool_call, tool_result, approval or turn_status")
	}
}

// Validate checks one mirror event before it reaches the store.
func (r *ConversationEventRequest) Validate() *ValidationError {
	if err := ValidateIdentifier("workspace_id", r.WorkspaceID); err != nil {
		return err
	}
	if err := ValidateConversationID("thread_id", r.ThreadID); err != nil {
		return err
	}
	if err := ValidateConversationID("source_event_id", r.SourceEventID); err != nil {
		return err
	}
	if err := ValidateConversationID("turn_id", r.TurnID); err != nil {
		return err
	}
	if err := ValidateConversationID("item_id", r.ItemID); err != nil {
		return err
	}
	if err := ValidateConversationKind(r.Kind); err != nil {
		return err
	}
	if err := validateConversationLabel("role", r.Role, false); err != nil {
		return err
	}
	if err := validateConversationLabel("status", r.Status, false); err != nil {
		return err
	}
	if len(r.Content) > MaxConversationContentBytes {
		return invalid("content must be at most %d bytes", MaxConversationContentBytes)
	}
	if !utf8.ValidString(r.Content) {
		return invalid("content is not valid UTF-8")
	}
	if r.Timestamp < 0 {
		return invalid("timestamp must not be negative")
	}
	return nil
}

// Validate checks one deletion request. sourceThreadID comes from the URL.
func (r *ConversationDeletionRequest) Validate(sourceThreadID string) *ValidationError {
	if err := ValidateIdentifier("workspace_id", r.WorkspaceID); err != nil {
		return err
	}
	if err := validateConversationLabel("deletion_id", r.DeletionID, true); err != nil {
		return err
	}
	if err := ValidateSHA256(r.SummarySHA256); err != nil {
		return err
	}
	if err := ValidateConversationID("target_thread_id", r.TargetThreadID); err != nil {
		return err
	}
	if err := ValidateConversationID("target_item_id", r.TargetItemID); err != nil {
		return err
	}
	if r.TargetThreadID == sourceThreadID {
		return invalid("target_thread_id must differ from the deleted thread")
	}
	return nil
}
