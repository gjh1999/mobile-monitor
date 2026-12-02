package protocol

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"sort"
	"strings"
	"unicode/utf8"
)

// P3 handoff states and actions from refactor/docs/P3项目交接协议.md.
const (
	HandoffStateActive            = "ACTIVE"
	HandoffStateQuiescing         = "QUIESCING"
	HandoffStateSyncing           = "SYNCING"
	HandoffStateSnapshotCommitted = "SNAPSHOT_COMMITTED"
	HandoffStateLeaseReleased     = "LEASE_RELEASED"
	HandoffStateTargetAcquired    = "TARGET_ACQUIRED"
	HandoffStateReconciling       = "RECONCILING"
	// HandoffStateLeaseExpired is the terminal abnormal state required by the
	// protocol: an expired lease must stay queryable with the original
	// checkpoint and must never progress like a normal handover.
	HandoffStateLeaseExpired = "LEASE_EXPIRED"

	HandoffActionBegin          = "begin"
	HandoffActionInventory      = "inventory"
	HandoffActionCommitSnapshot = "commit_snapshot"
	HandoffActionRelease        = "release"
	HandoffActionAcquire        = "acquire"
	HandoffActionReconcile      = "reconcile"
	HandoffActionVerify         = "verify"

	HandoffBlockerNewWriter         = "new_writer"
	HandoffBlockerActiveTask        = "active_task"
	HandoffBlockerIDEOccupied       = "ide_occupied"
	HandoffBlockerApprovalUnknown   = "approval_unknown"
	HandoffBlockerSourceUnavailable = "source_unavailable"
)

var commitPattern = regexp.MustCompile(`^(?:[0-9a-fA-F]{40}|[0-9a-fA-F]{64})$`)

// HandoffRequest is POST /api/v1/workspaces/{id}/handoff. The source device is
// taken from the authenticated identity, not from the body.
type HandoffRequest struct {
	HandoffID     string          `json:"handoff_id"`
	OperationID   string          `json:"operation_id"`
	Action        string          `json:"action"`
	ExpectedState string          `json:"expected_state"`
	FencingToken  int64           `json:"fencing_token"`
	Payload       json.RawMessage `json:"payload"`
}

// HandoffTask is one managed task row.
type HandoffTask struct {
	TaskID   string `json:"task_id"`
	ThreadID string `json:"thread_id"`
	State    string `json:"state"`
}

// HandoffThread is one managed thread checkpoint row.
type HandoffThread struct {
	ThreadID            string   `json:"thread_id"`
	LastCompletedTurnID string   `json:"last_completed_turn_id"`
	NativeSHA256        string   `json:"native_sha256"`
	OwnerDeviceID       string   `json:"owner_device_id"`
	PendingApprovalIDs  []string `json:"pending_approval_ids"`
	MappedCWD           string   `json:"mapped_cwd,omitempty"`
}

// HandoffIDEOccupancy is one registered IDE window.
type HandoffIDEOccupancy struct {
	OccupancyID string `json:"occupancy_id"`
	DeviceID    string `json:"device_id"`
	PathID      string `json:"path_id"`
	State       string `json:"state"`
}

// HandoffBlocker is one concrete wait condition. The server merges the caller
// supplied blockers with blockers derived from tasks, threads, IDE rows and
// unresolved approval requests.
type HandoffBlocker struct {
	Kind string `json:"kind"`
	ID   string `json:"id"`
}

// HandoffInventory is the frozen source inventory.
type HandoffInventory struct {
	Tasks          []HandoffTask         `json:"tasks"`
	Threads        []HandoffThread       `json:"threads"`
	IDEOccupancies []HandoffIDEOccupancy `json:"ide_occupancies"`
	Blockers       []HandoffBlocker      `json:"blockers"`
}

// HandoffBeginPayload is the begin action payload.
type HandoffBeginPayload struct {
	TargetDeviceID string `json:"target_device_id"`
	Branch         string `json:"branch"`
	BaseCommit     string `json:"base_commit"`
}

// HandoffCommitPayload is the commit_snapshot action payload.
type HandoffCommitPayload struct {
	SnapshotID      string `json:"snapshot_id"`
	FileCursor      int64  `json:"file_cursor"`
	ManifestSHA256  string `json:"manifest_sha256"`
	InventorySHA256 string `json:"inventory_sha256"`
}

// HandoffReleasePayload is the release action payload.
type HandoffReleasePayload struct {
	InventorySHA256 string `json:"inventory_sha256"`
}

// HandoffVerifyPayload is the verify action payload.
type HandoffVerifyPayload struct {
	SnapshotID          string `json:"snapshot_id"`
	FileCursor          int64  `json:"file_cursor"`
	ManifestSHA256      string `json:"manifest_sha256"`
	InventorySHA256     string `json:"inventory_sha256"`
	PathMappingVerified bool   `json:"path_mapping_verified"`
	ThreadsVerified     bool   `json:"threads_verified"`
}

// HandoffPayload is the parsed action payload. Exactly one field is set
// according to the action.
type HandoffPayload struct {
	Begin     *HandoffBeginPayload
	Inventory *HandoffInventory
	Commit    *HandoffCommitPayload
	Release   *HandoffReleasePayload
	Verify    *HandoffVerifyPayload
}

// HandoffFileCheckpoint is the frozen file checkpoint returned by a handoff
// query. Nullable fields are absent until commit_snapshot persists them.
type HandoffFileCheckpoint struct {
	SnapshotID      string `json:"snapshot_id,omitempty"`
	FileCursor      *int64 `json:"file_cursor,omitempty"`
	ManifestSHA256  string `json:"manifest_sha256,omitempty"`
	InventorySHA256 string `json:"inventory_sha256,omitempty"`
}

// HandoffReceipt is the durable result of one successful handoff operation.
type HandoffReceipt struct {
	HandoffID         string           `json:"handoff_id"`
	OperationID       string           `json:"operation_id"`
	Action            string           `json:"action"`
	State             string           `json:"state"`
	SourceDeviceID    string           `json:"source_device_id"`
	TargetDeviceID    string           `json:"target_device_id"`
	FencingToken      int64            `json:"fencing_token"`
	ExecutionAllowed  bool             `json:"execution_allowed"`
	Blockers          []HandoffBlocker `json:"blockers"`
	SnapshotID        string           `json:"snapshot_id,omitempty"`
	FileCursor        *int64           `json:"file_cursor,omitempty"`
	ManifestSHA256    string           `json:"manifest_sha256,omitempty"`
	InventorySHA256   string           `json:"inventory_sha256,omitempty"`
	LeaseID           string           `json:"lease_id,omitempty"`
	LeaseExpiresAt    *int64           `json:"lease_expires_at,omitempty"`
	RenewAfterSeconds int              `json:"renew_after_seconds,omitempty"`
	Replayed          bool             `json:"replayed"`
	CreatedAt         int64            `json:"created_at"`
	UpdatedAt         int64            `json:"updated_at"`
	AbnormalReason    string           `json:"abnormal_reason,omitempty"`
}

// HandoffRecord is GET /api/v1/workspaces/{id}/handoff/{handoff_id}. It keeps
// the original checkpoint and inventory after an abnormal lease expiry.
type HandoffRecord struct {
	HandoffID        string                `json:"handoff_id"`
	WorkspaceID      string                `json:"workspace_id"`
	State            string                `json:"state"`
	SourceDeviceID   string                `json:"source_device_id"`
	TargetDeviceID   string                `json:"target_device_id"`
	Branch           string                `json:"branch"`
	BaseCommit       string                `json:"base_commit"`
	FencingToken     int64                 `json:"fencing_token"`
	ExecutionAllowed bool                  `json:"execution_allowed"`
	FileCheckpoint   HandoffFileCheckpoint `json:"file_checkpoint"`
	Inventory        HandoffInventory      `json:"inventory"`
	Blockers         []HandoffBlocker      `json:"blockers"`
	LeaseID          string                `json:"lease_id,omitempty"`
	LeaseExpiresAt   *int64                `json:"lease_expires_at,omitempty"`
	CreatedAt        int64                 `json:"created_at"`
	UpdatedAt        int64                 `json:"updated_at"`
	AbnormalReason   string                `json:"abnormal_reason,omitempty"`
}

// ParseHandoffPayload decodes and validates the action-specific payload.
func ParseHandoffPayload(action string, raw json.RawMessage) (*HandoffPayload, *ValidationError) {
	if len(bytes.TrimSpace(raw)) == 0 {
		if action == HandoffActionAcquire || action == HandoffActionReconcile {
			raw = json.RawMessage(`{}`)
		} else {
			return nil, invalid("payload is required for action %s", action)
		}
	}
	payload := &HandoffPayload{}
	switch action {
	case HandoffActionBegin:
		var value HandoffBeginPayload
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for begin is invalid: %v", err)
		}
		if err := validateOpaqueID("payload.target_device_id", value.TargetDeviceID); err != nil {
			return nil, err
		}
		if value.Branch == "" || len(value.Branch) > 200 {
			return nil, invalid("payload.branch must be 1-200 bytes")
		}
		if !commitPattern.MatchString(value.BaseCommit) {
			return nil, invalid("payload.base_commit must be a 40 or 64 character hexadecimal Git commit")
		}
		payload.Begin = &value
	case HandoffActionInventory:
		var value HandoffInventory
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for inventory is invalid: %v", err)
		}
		normalized, validation := normalizeInventory(value)
		if validation != nil {
			return nil, validation
		}
		payload.Inventory = normalized
	case HandoffActionCommitSnapshot:
		var value HandoffCommitPayload
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for commit_snapshot is invalid: %v", err)
		}
		if validation := validateCommitPayload(value); validation != nil {
			return nil, validation
		}
		payload.Commit = &value
	case HandoffActionRelease:
		var value HandoffReleasePayload
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for release is invalid: %v", err)
		}
		if err := ValidateSHA256(value.InventorySHA256); err != nil {
			return nil, invalid("payload.inventory_sha256 must be the frozen inventory hash")
		}
		payload.Release = &value
	case HandoffActionAcquire, HandoffActionReconcile:
		var value map[string]any
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for %s must be an empty JSON object", action)
		}
	case HandoffActionVerify:
		var value HandoffVerifyPayload
		if err := json.Unmarshal(raw, &value); err != nil {
			return nil, invalid("payload for verify is invalid: %v", err)
		}
		if err := validateOpaqueID("payload.snapshot_id", value.SnapshotID); err != nil {
			return nil, err
		}
		if value.FileCursor < 0 {
			return nil, invalid("payload.file_cursor must not be negative")
		}
		if err := ValidateSHA256(value.ManifestSHA256); err != nil {
			return nil, err
		}
		if err := ValidateSHA256(value.InventorySHA256); err != nil {
			return nil, err
		}
		payload.Verify = &value
	default:
		return nil, invalid("action must be begin, inventory, commit_snapshot, release, acquire, reconcile or verify")
	}
	return payload, nil
}

func validateCommitPayload(value HandoffCommitPayload) *ValidationError {
	if err := validateOpaqueID("payload.snapshot_id", value.SnapshotID); err != nil {
		return err
	}
	if value.FileCursor < 0 {
		return invalid("payload.file_cursor must not be negative")
	}
	if err := ValidateSHA256(value.ManifestSHA256); err != nil {
		return err
	}
	if err := ValidateSHA256(value.InventorySHA256); err != nil {
		return err
	}
	return nil
}

// Validate checks one handoff request envelope and its action payload.
func (r *HandoffRequest) Validate() *ValidationError {
	if err := validateOpaqueID("handoff_id", r.HandoffID); err != nil {
		return err
	}
	if err := validateOpaqueID("operation_id", r.OperationID); err != nil {
		return err
	}
	if !ValidHandoffState(r.ExpectedState) {
		return invalid("expected_state must be one of ACTIVE, QUIESCING, SYNCING, SNAPSHOT_COMMITTED, LEASE_RELEASED, TARGET_ACQUIRED, RECONCILING or LEASE_EXPIRED")
	}
	if r.FencingToken < 0 {
		return invalid("fencing_token must not be negative")
	}
	_, validation := ParseHandoffPayload(r.Action, r.Payload)
	return validation
}

// ValidHandoffState reports whether state is one of the persisted handoff
// states, including the terminal abnormal state.
func ValidHandoffState(state string) bool {
	switch state {
	case HandoffStateActive, HandoffStateQuiescing, HandoffStateSyncing,
		HandoffStateSnapshotCommitted, HandoffStateLeaseReleased,
		HandoffStateTargetAcquired, HandoffStateReconciling, HandoffStateLeaseExpired:
		return true
	default:
		return false
	}
}

// HandoffRequestDigest normalizes the request fields and payload and returns
// the SHA-256 digest used for idempotent operation replay.
func HandoffRequestDigest(workspaceID string, req *HandoffRequest) (string, error) {
	payload, err := normalizedPayload(req.Action, req.Payload)
	if err != nil {
		return "", err
	}
	obj := map[string]any{
		"workspace_id":   workspaceID,
		"handoff_id":     req.HandoffID,
		"operation_id":   req.OperationID,
		"action":         req.Action,
		"expected_state": req.ExpectedState,
		"fencing_token":  req.FencingToken,
		"payload":        payload,
	}
	text, err := CanonicalJSON(obj)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:]), nil
}

func normalizedPayload(action string, raw json.RawMessage) (any, error) {
	parsed, validation := ParseHandoffPayload(action, raw)
	if validation != nil {
		return nil, validation
	}
	switch action {
	case HandoffActionBegin:
		return map[string]any{
			"target_device_id": parsed.Begin.TargetDeviceID,
			"branch":           parsed.Begin.Branch,
			"base_commit":      parsed.Begin.BaseCommit,
		}, nil
	case HandoffActionInventory:
		return inventoryObject(parsed.Inventory), nil
	case HandoffActionCommitSnapshot:
		return map[string]any{
			"snapshot_id":      parsed.Commit.SnapshotID,
			"file_cursor":      parsed.Commit.FileCursor,
			"manifest_sha256":  parsed.Commit.ManifestSHA256,
			"inventory_sha256": parsed.Commit.InventorySHA256,
		}, nil
	case HandoffActionRelease:
		return map[string]any{"inventory_sha256": parsed.Release.InventorySHA256}, nil
	case HandoffActionAcquire, HandoffActionReconcile:
		return map[string]any{}, nil
	case HandoffActionVerify:
		return map[string]any{
			"snapshot_id":           parsed.Verify.SnapshotID,
			"file_cursor":           parsed.Verify.FileCursor,
			"manifest_sha256":       parsed.Verify.ManifestSHA256,
			"inventory_sha256":      parsed.Verify.InventorySHA256,
			"path_mapping_verified": parsed.Verify.PathMappingVerified,
			"threads_verified":      parsed.Verify.ThreadsVerified,
		}, nil
	default:
		return nil, fmt.Errorf("unsupported action %q", action)
	}
}

// InventorySHA256 hashes the normalized inventory exactly as the server
// freezes it. Callers sort each array by its own ID; the server also sorts
// pending approval IDs, so the same bytes can be reproduced by clients.
func InventorySHA256(inventory *HandoffInventory) (string, error) {
	text, err := CanonicalJSON(inventoryObject(inventory))
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:]), nil
}

// ManifestSHA256 hashes snapshot entries in path order. It is the value a
// source sends in commit_snapshot and a target rechecks during verify.
func ManifestSHA256(entries []ManifestEntry) (string, error) {
	sorted := make([]ManifestEntry, len(entries))
	copy(sorted, entries)
	sort.Slice(sorted, func(i, j int) bool { return sorted[i].Path < sorted[j].Path })
	items := make([]any, 0, len(sorted))
	for _, entry := range sorted {
		var sha any
		if entry.SHA256 != nil {
			sha = *entry.SHA256
		}
		items = append(items, map[string]any{
			"path":    entry.Path,
			"version": entry.Version,
			"sha256":  sha,
			"size":    entry.Size,
			"deleted": entry.Deleted,
		})
	}
	text, err := CanonicalJSON(items)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256([]byte(text))
	return hex.EncodeToString(sum[:]), nil
}

func inventoryObject(inventory *HandoffInventory) map[string]any {
	normalized := normalizeInventoryUnchecked(inventory)
	tasks := make([]any, 0, len(normalized.Tasks))
	for _, task := range normalized.Tasks {
		tasks = append(tasks, map[string]any{
			"task_id":   task.TaskID,
			"thread_id": task.ThreadID,
			"state":     task.State,
		})
	}
	threads := make([]any, 0, len(normalized.Threads))
	for _, thread := range normalized.Threads {
		pending := make([]any, 0, len(thread.PendingApprovalIDs))
		for _, id := range thread.PendingApprovalIDs {
			pending = append(pending, id)
		}
		item := map[string]any{
			"thread_id":              thread.ThreadID,
			"last_completed_turn_id": thread.LastCompletedTurnID,
			"native_sha256":          thread.NativeSHA256,
			"owner_device_id":        thread.OwnerDeviceID,
			"pending_approval_ids":   pending,
		}
		if thread.MappedCWD != "" {
			item["mapped_cwd"] = thread.MappedCWD
		}
		threads = append(threads, item)
	}
	occupancies := make([]any, 0, len(normalized.IDEOccupancies))
	for _, occupancy := range normalized.IDEOccupancies {
		occupancies = append(occupancies, map[string]any{
			"occupancy_id": occupancy.OccupancyID,
			"device_id":    occupancy.DeviceID,
			"path_id":      occupancy.PathID,
			"state":        occupancy.State,
		})
	}
	blockers := make([]any, 0, len(normalized.Blockers))
	for _, blocker := range normalized.Blockers {
		blockers = append(blockers, map[string]any{
			"kind": blocker.Kind,
			"id":   blocker.ID,
		})
	}
	return map[string]any{
		"tasks":           tasks,
		"threads":         threads,
		"ide_occupancies": occupancies,
		"blockers":        blockers,
	}
}

func normalizeInventory(value HandoffInventory) (*HandoffInventory, *ValidationError) {
	normalized := normalizeInventoryUnchecked(&value)

	seenTasks := map[string]bool{}
	for _, task := range normalized.Tasks {
		if seenTasks[task.TaskID] {
			return nil, invalid("payload.tasks contains duplicate task_id %q", task.TaskID)
		}
		seenTasks[task.TaskID] = true
		if err := validateOpaqueID("payload.tasks.task_id", task.TaskID); err != nil {
			return nil, err
		}
		if err := validateOpaqueID("payload.tasks.thread_id", task.ThreadID); err != nil {
			return nil, err
		}
		if task.State == "" {
			return nil, invalid("payload.tasks.state is required")
		}
	}
	seenThreads := map[string]bool{}
	for _, thread := range normalized.Threads {
		if seenThreads[thread.ThreadID] {
			return nil, invalid("payload.threads contains duplicate thread_id %q", thread.ThreadID)
		}
		seenThreads[thread.ThreadID] = true
		if err := validateOpaqueID("payload.threads.thread_id", thread.ThreadID); err != nil {
			return nil, err
		}
		if err := validateOpaqueID("payload.threads.last_completed_turn_id", thread.LastCompletedTurnID); err != nil {
			return nil, err
		}
		if err := ValidateSHA256(thread.NativeSHA256); err != nil {
			return nil, invalid("payload.threads.native_sha256 must be a lowercase SHA-256")
		}
		if err := validateOpaqueID("payload.threads.owner_device_id", thread.OwnerDeviceID); err != nil {
			return nil, err
		}
		if thread.MappedCWD != "" && thread.MappedCWD != "." {
			if err := ValidatePath(thread.MappedCWD); err != nil {
				return nil, err
			}
		}
		seenApprovals := map[string]bool{}
		for _, requestID := range thread.PendingApprovalIDs {
			if seenApprovals[requestID] {
				return nil, invalid("payload.threads.pending_approval_ids contains duplicate %q", requestID)
			}
			seenApprovals[requestID] = true
			if err := validateOpaqueID("payload.threads.pending_approval_ids", requestID); err != nil {
				return nil, err
			}
		}
	}
	seenOccupancies := map[string]bool{}
	for index := range normalized.IDEOccupancies {
		occupancy := &normalized.IDEOccupancies[index]
		if seenOccupancies[occupancy.OccupancyID] {
			return nil, invalid("payload.ide_occupancies contains duplicate occupancy_id %q", occupancy.OccupancyID)
		}
		seenOccupancies[occupancy.OccupancyID] = true
		if err := validateOpaqueID("payload.ide_occupancies.occupancy_id", occupancy.OccupancyID); err != nil {
			return nil, err
		}
		if err := validateOpaqueID("payload.ide_occupancies.device_id", occupancy.DeviceID); err != nil {
			return nil, err
		}
		if err := validateOpaqueID("payload.ide_occupancies.path_id", occupancy.PathID); err != nil {
			return nil, err
		}
		switch strings.ToLower(occupancy.State) {
		case "open", "stale", "closed", "unverified":
			occupancy.State = strings.ToLower(occupancy.State)
		default:
			return nil, invalid("payload.ide_occupancies.state must be open, stale, closed or unverified")
		}
	}
	seenBlockers := map[string]bool{}
	for _, blocker := range normalized.Blockers {
		key := blocker.Kind + "\x00" + blocker.ID
		if seenBlockers[key] {
			return nil, invalid("payload.blockers contains duplicate kind/id %q/%q", blocker.Kind, blocker.ID)
		}
		seenBlockers[key] = true
		if !ValidHandoffBlockerKind(blocker.Kind) {
			return nil, invalid("payload.blockers.kind must be new_writer, active_task, ide_occupied, approval_unknown or source_unavailable")
		}
		if err := validateOpaqueID("payload.blockers.id", blocker.ID); err != nil {
			return nil, err
		}
	}
	return &normalized, nil
}

func normalizeInventoryUnchecked(inventory *HandoffInventory) HandoffInventory {
	if inventory == nil {
		inventory = &HandoffInventory{}
	}
	normalized := HandoffInventory{
		Tasks:          append([]HandoffTask(nil), inventory.Tasks...),
		Threads:        append([]HandoffThread(nil), inventory.Threads...),
		IDEOccupancies: append([]HandoffIDEOccupancy(nil), inventory.IDEOccupancies...),
		Blockers:       append([]HandoffBlocker(nil), inventory.Blockers...),
	}
	for index := range normalized.Threads {
		normalized.Threads[index].PendingApprovalIDs = append([]string(nil), normalized.Threads[index].PendingApprovalIDs...)
		sort.Strings(normalized.Threads[index].PendingApprovalIDs)
	}
	sort.Slice(normalized.Tasks, func(i, j int) bool { return normalized.Tasks[i].TaskID < normalized.Tasks[j].TaskID })
	sort.Slice(normalized.Threads, func(i, j int) bool { return normalized.Threads[i].ThreadID < normalized.Threads[j].ThreadID })
	sort.Slice(normalized.IDEOccupancies, func(i, j int) bool {
		return normalized.IDEOccupancies[i].OccupancyID < normalized.IDEOccupancies[j].OccupancyID
	})
	sort.Slice(normalized.Blockers, func(i, j int) bool {
		if normalized.Blockers[i].Kind == normalized.Blockers[j].Kind {
			return normalized.Blockers[i].ID < normalized.Blockers[j].ID
		}
		return normalized.Blockers[i].Kind < normalized.Blockers[j].Kind
	})
	if normalized.Tasks == nil {
		normalized.Tasks = []HandoffTask{}
	}
	if normalized.Threads == nil {
		normalized.Threads = []HandoffThread{}
	}
	if normalized.IDEOccupancies == nil {
		normalized.IDEOccupancies = []HandoffIDEOccupancy{}
	}
	if normalized.Blockers == nil {
		normalized.Blockers = []HandoffBlocker{}
	}
	return normalized
}

// ValidHandoffBlockerKind reports whether kind is one of the five wire values.
func ValidHandoffBlockerKind(kind string) bool {
	switch kind {
	case HandoffBlockerNewWriter, HandoffBlockerActiveTask, HandoffBlockerIDEOccupied,
		HandoffBlockerApprovalUnknown, HandoffBlockerSourceUnavailable:
		return true
	default:
		return false
	}
}

// CanonicalJSON returns compact UTF-8 JSON with object keys sorted by Unicode
// code point and no insignificant whitespace. Arrays keep their order.
func CanonicalJSON(value any) (string, error) {
	var builder strings.Builder
	if err := writeCanonicalAny(&builder, value); err != nil {
		return "", err
	}
	return builder.String(), nil
}

func writeCanonicalAny(builder *strings.Builder, value any) error {
	switch current := value.(type) {
	case nil:
		builder.WriteString("null")
	case bool:
		if current {
			builder.WriteString("true")
		} else {
			builder.WriteString("false")
		}
	case string:
		writeJSONString(builder, current)
	case int:
		builder.WriteString(fmt.Sprintf("%d", current))
	case int64:
		builder.WriteString(fmt.Sprintf("%d", current))
	case json.Number:
		builder.WriteString(current.String())
	case canonObject:
		return writeCanonicalMap(builder, map[string]any(current))
	case map[string]any:
		return writeCanonicalMap(builder, current)
	case []any:
		builder.WriteByte('[')
		for index, item := range current {
			if index > 0 {
				builder.WriteByte(',')
			}
			if err := writeCanonicalAny(builder, item); err != nil {
				return err
			}
		}
		builder.WriteByte(']')
	default:
		return fmt.Errorf("unsupported canonical value %T", value)
	}
	return nil
}

func writeCanonicalMap(builder *strings.Builder, value map[string]any) error {
	keys := make([]string, 0, len(value))
	for key := range value {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	builder.WriteByte('{')
	for index, key := range keys {
		if index > 0 {
			builder.WriteByte(',')
		}
		writeJSONString(builder, key)
		builder.WriteByte(':')
		if err := writeCanonicalAny(builder, value[key]); err != nil {
			return err
		}
	}
	builder.WriteByte('}')
	return nil
}

func validateOpaqueID(field, value string) *ValidationError {
	if value == "" {
		return invalid("%s is required", field)
	}
	if len(value) > 256 {
		return invalid("%s must be at most 256 bytes", field)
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
