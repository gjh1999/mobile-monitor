// Package protocol contains the wire types and validation rules from
// refactor/docs/protocol-draft/protocol-v0.md (lanxi.v0-draft.1).
package protocol

const (
	StreamFiles = "files"

	TypeCreated = "file.created"
	TypeUpdated = "file.updated"
	TypeDeleted = "file.deleted"
	TypeRenamed = "file.renamed"

	StatusCommitted = "committed"
)

// LeaseRef identifies one acquisition of the workspace write lease.
type LeaseRef struct {
	LeaseID      string `json:"lease_id"`
	FencingToken int64  `json:"fencing_token"`
}

// Operation is the operation object inside a file operation request.
// Pointer fields distinguish "absent" from zero; base_version 0 is meaningful.
type Operation struct {
	Type            string `json:"type"`
	Path            string `json:"path,omitempty"`
	BaseVersion     *int64 `json:"base_version,omitempty"`
	SHA256          string `json:"sha256,omitempty"`
	Size            *int64 `json:"size,omitempty"`
	FromPath        string `json:"from_path,omitempty"`
	FromBaseVersion *int64 `json:"from_base_version,omitempty"`
}

// FileOperationRequest is POST /files/operations.
type FileOperationRequest struct {
	OperationID string    `json:"operation_id"`
	Branch      string    `json:"branch"`
	Lease       *LeaseRef `json:"lease"`
	Operation   Operation `json:"operation"`
}

// Result is the committed effect echoed by a receipt.
type Result struct {
	Path            string  `json:"path"`
	BaseVersion     int64   `json:"base_version"`
	NewVersion      int64   `json:"new_version"`
	SHA256          *string `json:"sha256"`
	Size            int64   `json:"size"`
	Deleted         bool    `json:"deleted"`
	FromPath        string  `json:"from_path,omitempty"`
	FromBaseVersion *int64  `json:"from_base_version,omitempty"`
	FromNewVersion  *int64  `json:"from_new_version,omitempty"`
}

// Receipt is the durable operation result. It is committed atomically with the
// path version, manifest update and event.
type Receipt struct {
	WorkspaceID   string `json:"workspace_id"`
	OperationID   string `json:"operation_id"`
	DeviceID      string `json:"device_id"`
	Branch        string `json:"branch"`
	RequestDigest string `json:"request_digest"`
	Status        string `json:"status"`
	Result        Result `json:"result"`
	EventID       string `json:"event_id"`
	Stream        string `json:"stream"`
	Seq           int64  `json:"seq"`
	CommittedAt   int64  `json:"committed_at"`
}

// FileOperationResponse is the success envelope for a first commit and replay.
type FileOperationResponse struct {
	OperationID string  `json:"operation_id"`
	Replayed    bool    `json:"replayed"`
	Receipt     Receipt `json:"receipt"`
}

// Event is one entry of GET /events.
type Event struct {
	EventID         string  `json:"event_id"`
	WorkspaceID     string  `json:"workspace_id"`
	Stream          string  `json:"stream"`
	Seq             int64   `json:"seq"`
	DeviceID        string  `json:"device_id"`
	EventType       string  `json:"event_type"`
	Path            string  `json:"path,omitempty"`
	FromPath        string  `json:"from_path,omitempty"`
	BaseVersion     int64   `json:"base_version"`
	NewVersion      int64   `json:"new_version"`
	FromBaseVersion *int64  `json:"from_base_version,omitempty"`
	FromNewVersion  *int64  `json:"from_new_version,omitempty"`
	SHA256          *string `json:"sha256"`
	Size            int64   `json:"size"`
	Deleted         bool    `json:"deleted,omitempty"`
	Timestamp       int64   `json:"timestamp"`
}

// EventsResponse is GET /events.
type EventsResponse struct {
	WorkspaceID string  `json:"workspace_id"`
	Stream      string  `json:"stream"`
	AfterSeq    int64   `json:"after_seq"`
	HeadSeq     int64   `json:"head_seq"`
	Events      []Event `json:"events"`
	HasMore     bool    `json:"has_more"`
}

// AckRequest is POST /ack.
type AckRequest struct {
	Stream     string `json:"stream"`
	LastAckSeq int64  `json:"last_ack_seq"`
}

// AckResponse is the successful ACK response.
type AckResponse struct {
	Stream         string `json:"stream"`
	PreviousAckSeq int64  `json:"previous_ack_seq"`
	LastAckSeq     int64  `json:"last_ack_seq"`
	Advanced       bool   `json:"advanced"`
	HeadSeq        int64  `json:"head_seq"`
}

// AcquireRequest is POST /lease/acquire.
type AcquireRequest struct {
	Branch     string `json:"branch"`
	TTLSeconds int    `json:"ttl_seconds"`
}

// LeaseResponse is returned by acquire, renew and referenced in docs.
type LeaseResponse struct {
	WorkspaceID       string           `json:"workspace_id"`
	LeaseID           string           `json:"lease_id"`
	DeviceID          string           `json:"device_id"`
	FencingToken      int64            `json:"fencing_token"`
	ExpiresAt         int64            `json:"expires_at"`
	RenewAfterSeconds int              `json:"renew_after_seconds"`
	StreamHeads       map[string]int64 `json:"stream_heads"`
}

// LeaseRequest is POST /lease/renew and /lease/release.
type LeaseRequest struct {
	LeaseID      string `json:"lease_id"`
	FencingToken int64  `json:"fencing_token"`
}

// ReleaseResponse is POST /lease/release.
type ReleaseResponse struct {
	WorkspaceID  string `json:"workspace_id"`
	Released     bool   `json:"released"`
	LeaseID      string `json:"lease_id"`
	FencingToken int64  `json:"fencing_token"`
	ReleasedAt   int64  `json:"released_at"`
}

// ManifestEntry is one path in a fixed snapshot. Deleted paths remain as
// tombstones with a null sha256.
type ManifestEntry struct {
	Path    string  `json:"path"`
	Version int64   `json:"version"`
	SHA256  *string `json:"sha256"`
	Size    int64   `json:"size"`
	Deleted bool    `json:"deleted"`
}

// ManifestResponse is GET /manifest.
type ManifestResponse struct {
	WorkspaceID    string          `json:"workspace_id"`
	Branch         string          `json:"branch"`
	SnapshotID     string          `json:"snapshot_id"`
	SnapshotSeq    int64           `json:"snapshot_seq"`
	HeadSeq        int64           `json:"head_seq"`
	RetentionUntil int64           `json:"retention_until"`
	Entries        []ManifestEntry `json:"entries"`
	NextCursor     *string         `json:"next_cursor"`
}

// ErrorEnvelope is the uniform error body.
type ErrorEnvelope struct {
	Error ErrorBody `json:"error"`
}

// ErrorBody carries the machine-readable error code and context.
type ErrorBody struct {
	Code        string         `json:"code"`
	Message     string         `json:"message"`
	Retryable   bool           `json:"retryable"`
	WorkspaceID string         `json:"workspace_id,omitempty"`
	Details     map[string]any `json:"details"`
}

// SnapshotRef is embedded in 410 responses.
type SnapshotRef struct {
	SnapshotID     string `json:"snapshot_id"`
	SnapshotSeq    int64  `json:"snapshot_seq"`
	RetentionUntil int64  `json:"retention_until"`
	ManifestURL    string `json:"manifest_url"`
}
