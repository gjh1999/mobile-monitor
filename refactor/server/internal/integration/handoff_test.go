package integration

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"lanxi/server/internal/protocol"
)

const handoffPath = "/api/v1/workspaces/" + workspaceID + "/handoff"

func newHandoffRequest(t *testing.T, handoffID, operationID, action, expected string, token int64, payload any) protocol.HandoffRequest {
	t.Helper()
	request := protocol.HandoffRequest{
		HandoffID:     handoffID,
		OperationID:   operationID,
		Action:        action,
		ExpectedState: expected,
		FencingToken:  token,
	}
	if payload != nil {
		body, err := json.Marshal(payload)
		if err != nil {
			t.Fatalf("encode handoff payload: %v", err)
		}
		request.Payload = body
	}
	return request
}

func (f *fixture) handoff(token string, request protocol.HandoffRequest) (int, protocol.HandoffReceipt, protocol.ErrorEnvelope, []byte) {
	f.t.Helper()
	status, body := f.postJSON(token, handoffPath, request)
	var success protocol.HandoffReceipt
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode handoff receipt: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode handoff error: %v\n%s", err, body)
		}
	}
	return status, success, failure, body
}

func (f *fixture) handoffQuery(token, handoffID string) (int, protocol.HandoffRecord, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.get(token, handoffPath+"/"+handoffID)
	var success protocol.HandoffRecord
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode handoff record: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode handoff record error: %v\n%s", err, body)
		}
	}
	return status, success, failure
}

func emptyHandoffInventory() protocol.HandoffInventory {
	return protocol.HandoffInventory{
		Tasks:          []protocol.HandoffTask{},
		Threads:        []protocol.HandoffThread{},
		IDEOccupancies: []protocol.HandoffIDEOccupancy{},
		Blockers:       []protocol.HandoffBlocker{},
	}
}

type handoffProgress struct {
	HandoffID       string
	Manifest        protocol.ManifestResponse
	ManifestSHA256  string
	InventorySHA256 string
}

func (f *fixture) snapshotAtHead(token string) (protocol.ManifestResponse, string) {
	f.t.Helper()
	status, manifest, failure := f.manifest(token, "")
	if status != http.StatusOK {
		f.t.Fatalf("manifest at head: status %d, failure %+v", status, failure)
	}
	hash, err := protocol.ManifestSHA256(manifest.Entries)
	if err != nil {
		f.t.Fatalf("hash manifest: %v", err)
	}
	return manifest, hash
}

// advanceToLeaseReleased drives one source handoff from ACTIVE to
// LEASE_RELEASED with an empty inventory and a stable snapshot at files head.
func (f *fixture) advanceToLeaseReleased(t *testing.T) handoffProgress {
	t.Helper()
	const handoffID = "h1"
	manifest, manifestHash := f.snapshotAtHead(tokenA)

	begin := newHandoffRequest(t, handoffID, "h1-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("a", 40),
		})
	status, receipt, failure, body := f.handoff(tokenA, begin)
	if status != http.StatusOK {
		t.Fatalf("begin handoff: status %d, failure %+v, body %s", status, failure, body)
	}
	if receipt.State != protocol.HandoffStateQuiescing || receipt.ExecutionAllowed {
		t.Fatalf("unexpected begin receipt: %+v", receipt)
	}

	inventory := emptyHandoffInventory()
	inventoryRequest := newHandoffRequest(t, handoffID, "h1-inventory", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, failure, body = f.handoff(tokenA, inventoryRequest)
	if status != http.StatusOK {
		t.Fatalf("inventory handoff: status %d, failure %+v, body %s", status, failure, body)
	}
	if receipt.State != protocol.HandoffStateSyncing || receipt.InventorySHA256 == "" {
		t.Fatalf("unexpected inventory receipt: %+v", receipt)
	}
	inventoryHash := receipt.InventorySHA256

	commit := newHandoffRequest(t, handoffID, "h1-commit", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq,
			ManifestSHA256:  manifestHash,
			InventorySHA256: inventoryHash,
		})
	status, receipt, failure, body = f.handoff(tokenA, commit)
	if status != http.StatusOK {
		t.Fatalf("commit handoff: status %d, failure %+v, body %s", status, failure, body)
	}
	if receipt.State != protocol.HandoffStateSnapshotCommitted || receipt.FileCursor == nil || *receipt.FileCursor != manifest.SnapshotSeq {
		t.Fatalf("unexpected commit receipt: %+v", receipt)
	}

	release := newHandoffRequest(t, handoffID, "h1-release", protocol.HandoffActionRelease,
		protocol.HandoffStateSnapshotCommitted, 17, protocol.HandoffReleasePayload{InventorySHA256: inventoryHash})
	status, receipt, failure, body = f.handoff(tokenA, release)
	if status != http.StatusOK {
		t.Fatalf("release handoff: status %d, failure %+v, body %s", status, failure, body)
	}
	if receipt.State != protocol.HandoffStateLeaseReleased || receipt.ExecutionAllowed {
		t.Fatalf("unexpected release receipt: %+v", receipt)
	}
	return handoffProgress{
		HandoffID:       handoffID,
		Manifest:        manifest,
		ManifestSHA256:  manifestHash,
		InventorySHA256: inventoryHash,
	}
}

func opUpdatedWithLease(t *testing.T, id, path string, base int64, content, leaseID string, token int64) protocol.FileOperationRequest {
	t.Helper()
	size := int64(len(content))
	return protocol.FileOperationRequest{
		OperationID: id,
		Branch:      branchName,
		Lease:       lease(leaseID, token),
		Operation: protocol.Operation{
			Type:        protocol.TypeUpdated,
			Path:        path,
			BaseVersion: int64Ptr(base),
			SHA256:      sha256Hex(content),
			Size:        &size,
		},
	}
}

func (f *fixture) rawRequest(method, path, token string, body []byte) (int, []byte, error) {
	request, err := http.NewRequest(method, f.url(path), bytes.NewReader(body))
	if err != nil {
		return 0, nil, err
	}
	if token != "" {
		request.Header.Set("Authorization", "Bearer "+token)
	}
	request.Header.Set("Content-Type", "application/json")
	response, err := f.client.Do(request)
	if err != nil {
		return 0, nil, err
	}
	defer response.Body.Close()
	payload, err := io.ReadAll(response.Body)
	if err != nil {
		return response.StatusCode, nil, err
	}
	return response.StatusCode, payload, nil
}

func TestHandoffHappyPathAndExecutionGate(t *testing.T) {
	f := newFixture(t)
	manifest, manifestHash := f.snapshotAtHead(tokenA)
	responses := map[string]any{}

	begin := newHandoffRequest(t, "h1", "h1-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("a", 40),
		})
	status, receipt, failure, body := f.handoff(tokenA, begin)
	requireStatus(t, status, http.StatusOK, body)
	responses["begin"] = receipt
	if receipt.State != protocol.HandoffStateQuiescing || receipt.SourceDeviceID != "device_A" ||
		receipt.TargetDeviceID != "device_B" || receipt.ExecutionAllowed || receipt.Replayed {
		t.Fatalf("unexpected begin receipt: %+v", receipt)
	}

	inventory := protocol.HandoffInventory{
		Tasks: []protocol.HandoffTask{
			{TaskID: "task-1", ThreadID: "T1", State: "idle"},
			{TaskID: "task-2", ThreadID: "T2", State: "completed"},
		},
		Threads: []protocol.HandoffThread{
			{ThreadID: "T1", LastCompletedTurnID: "turn-9", NativeSHA256: sha256Hex("native-T1"), OwnerDeviceID: "device_A", PendingApprovalIDs: []string{}},
			{ThreadID: "T2", LastCompletedTurnID: "turn-3", NativeSHA256: sha256Hex("native-T2"), OwnerDeviceID: "device_A", PendingApprovalIDs: []string{}},
		},
		IDEOccupancies: []protocol.HandoffIDEOccupancy{
			{OccupancyID: "ide-1", DeviceID: "device_A", PathID: "D:/Work/repo", State: "closed"},
		},
		Blockers: []protocol.HandoffBlocker{},
	}
	inventoryRequest := newHandoffRequest(t, "h1", "h1-inventory", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, failure, body = f.handoff(tokenA, inventoryRequest)
	requireStatus(t, status, http.StatusOK, body)
	responses["inventory"] = receipt
	if receipt.State != protocol.HandoffStateSyncing || receipt.InventorySHA256 == "" ||
		len(receipt.Blockers) != 0 || receipt.ExecutionAllowed {
		t.Fatalf("unexpected inventory receipt: %+v", receipt)
	}
	inventoryHash := receipt.InventorySHA256

	commit := newHandoffRequest(t, "h1", "h1-commit", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq,
			ManifestSHA256:  manifestHash,
			InventorySHA256: inventoryHash,
		})
	status, receipt, failure, body = f.handoff(tokenA, commit)
	requireStatus(t, status, http.StatusOK, body)
	responses["commit_snapshot"] = receipt
	if receipt.State != protocol.HandoffStateSnapshotCommitted || receipt.SnapshotID != manifest.SnapshotID ||
		receipt.FileCursor == nil || *receipt.FileCursor != manifest.SnapshotSeq {
		t.Fatalf("unexpected commit receipt: %+v", receipt)
	}

	// The source lease is still active, but the frozen checkpoint rejects writes.
	if status, decoded := f.upload(tokenA, contentV9); status != http.StatusCreated {
		t.Fatalf("upload contentV9: status %d, response %+v", status, decoded)
	}
	status, _, failure, body = f.submit(tokenA, opUpdatedWithLease(t, "op-frozen", "p", 7, contentV9, "lease-A-17", 17))
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_snapshot_frozen" {
		t.Fatalf("source write during frozen checkpoint: %+v", failure)
	}
	responses["source_write_after_commit"] = failure

	release := newHandoffRequest(t, "h1", "h1-release", protocol.HandoffActionRelease,
		protocol.HandoffStateSnapshotCommitted, 17, protocol.HandoffReleasePayload{InventorySHA256: inventoryHash})
	status, receipt, failure, body = f.handoff(tokenA, release)
	requireStatus(t, status, http.StatusOK, body)
	responses["release"] = receipt
	if receipt.State != protocol.HandoffStateLeaseReleased || receipt.ExecutionAllowed {
		t.Fatalf("unexpected release receipt: %+v", receipt)
	}

	// Normal lease endpoints must not bypass the handoff reservation.
	status, body = f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusConflict, body)
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/release", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusConflict, body)

	acquire := newHandoffRequest(t, "h1", "h1-acquire", protocol.HandoffActionAcquire,
		protocol.HandoffStateLeaseReleased, 17, map[string]any{})
	status, receipt, failure, body = f.handoff(tokenB, acquire)
	requireStatus(t, status, http.StatusOK, body)
	responses["acquire"] = receipt
	if receipt.State != protocol.HandoffStateTargetAcquired || receipt.FencingToken != 18 ||
		receipt.LeaseID != "lease-B-18" || receipt.ExecutionAllowed {
		t.Fatalf("unexpected acquire receipt: %+v", receipt)
	}
	if receipt.LeaseExpiresAt == nil || *receipt.LeaseExpiresAt != t0Unix+30 {
		t.Fatalf("unexpected acquire lease expiry: %+v", receipt)
	}

	// The old source generation is fenced, and the target may not execute yet.
	status, _, failure, body = f.submit(tokenA, opUpdatedWithLease(t, "op-old-writer", "p", 7, contentV9, "lease-A-17", 17))
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "lease_fenced" {
		t.Fatalf("old source lease was not fenced: %+v", failure)
	}
	responses["old_writer_rejected"] = failure

	status, body = f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/files/operations",
		opUpdatedWithLease(t, "op-target-early", "p", 7, contentV9, "lease-B-18", 18))
	requireStatus(t, status, http.StatusConflict, body)
	var earlyFailure protocol.ErrorEnvelope
	if err := json.Unmarshal(body, &earlyFailure); err != nil || earlyFailure.Error.Code != "target_unverified" {
		t.Fatalf("target write before verify: %s", body)
	}
	responses["target_write_before_verify"] = earlyFailure

	reconcile := newHandoffRequest(t, "h1", "h1-reconcile", protocol.HandoffActionReconcile,
		protocol.HandoffStateTargetAcquired, 18, map[string]any{})
	status, receipt, failure, body = f.handoff(tokenB, reconcile)
	requireStatus(t, status, http.StatusOK, body)
	responses["reconcile"] = receipt
	if receipt.State != protocol.HandoffStateReconciling || receipt.ExecutionAllowed {
		t.Fatalf("unexpected reconcile receipt: %+v", receipt)
	}

	incomplete := newHandoffRequest(t, "h1", "h1-verify-incomplete", protocol.HandoffActionVerify,
		protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
			SnapshotID:          manifest.SnapshotID,
			FileCursor:          manifest.SnapshotSeq,
			ManifestSHA256:      manifestHash,
			InventorySHA256:     inventoryHash,
			PathMappingVerified: true,
			ThreadsVerified:     false,
		})
	status, _, failure, body = f.handoff(tokenB, incomplete)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "target_unverified" {
		t.Fatalf("incomplete verify: %+v", failure)
	}
	responses["verify_incomplete"] = failure
	status, record, queryFailure := f.handoffQuery(tokenB, "h1")
	if status != http.StatusOK || record.State != protocol.HandoffStateReconciling || queryFailure.Error.Code != "" {
		t.Fatalf("record after incomplete verify: status %d, record %+v, failure %+v", status, record, queryFailure)
	}

	verify := newHandoffRequest(t, "h1", "h1-verify", protocol.HandoffActionVerify,
		protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
			SnapshotID:          manifest.SnapshotID,
			FileCursor:          manifest.SnapshotSeq,
			ManifestSHA256:      manifestHash,
			InventorySHA256:     inventoryHash,
			PathMappingVerified: true,
			ThreadsVerified:     true,
		})
	status, receipt, failure, body = f.handoff(tokenB, verify)
	requireStatus(t, status, http.StatusOK, body)
	responses["verify"] = receipt
	if receipt.State != protocol.HandoffStateActive || !receipt.ExecutionAllowed {
		t.Fatalf("unexpected verify receipt: %+v", receipt)
	}

	// Execution is open only after verify.
	status, success, failure, body := f.submit(tokenB, opUpdatedWithLease(t, "op-after-handoff", "p", 7, contentV9, "lease-B-18", 18))
	requireStatus(t, status, http.StatusOK, body)
	responses["target_write_after_verify"] = success
	if success.Receipt.Result.NewVersion != 8 || success.Receipt.Seq != 41 {
		t.Fatalf("unexpected post-handoff receipt: %+v", success.Receipt)
	}

	// Both participants can read the final record; a third member cannot.
	mustStore(t, f.store.CreateDevice(context.Background(), "tenant_default", "device_C", "token-C", f.clock.Now()))
	mustStore(t, f.store.AddMember(context.Background(), workspaceID, "device_C", "writer"))
	status, record, failure = f.handoffQuery(tokenA, "h1")
	requireStatus(t, status, http.StatusOK, nil)
	responses["query_source"] = record
	if record.State != protocol.HandoffStateActive || !record.ExecutionAllowed ||
		record.FileCheckpoint.SnapshotID != manifest.SnapshotID ||
		record.FileCheckpoint.FileCursor == nil || *record.FileCheckpoint.FileCursor != manifest.SnapshotSeq ||
		record.FileCheckpoint.ManifestSHA256 != manifestHash ||
		record.FileCheckpoint.InventorySHA256 != inventoryHash ||
		len(record.Inventory.Tasks) != 2 || len(record.Blockers) != 0 {
		t.Fatalf("unexpected final record: %+v", record)
	}
	status, _, failure = f.handoffQuery("token-C", "h1")
	requireStatus(t, status, http.StatusForbidden, nil)
	responses["third_member_query"] = failure

	f.record("handoff-happy-path", map[string]any{"responses": responses})
}

func TestHandoffBlockedInventoryAndStateConflicts(t *testing.T) {
	f := newFixture(t)
	responses := map[string]any{}

	begin := newHandoffRequest(t, "h1", "h1-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("b", 40),
		})
	status, receipt, failure, body := f.handoff(tokenA, begin)
	requireStatus(t, status, http.StatusOK, body)
	responses["begin"] = receipt

	blocked := protocol.HandoffInventory{
		Tasks:          []protocol.HandoffTask{{TaskID: "task-1", ThreadID: "T2", State: "active"}},
		Threads:        []protocol.HandoffThread{{ThreadID: "T2", LastCompletedTurnID: "turn-3", NativeSHA256: sha256Hex("native-T2"), OwnerDeviceID: "device_A", PendingApprovalIDs: []string{"AP-1"}}},
		IDEOccupancies: []protocol.HandoffIDEOccupancy{{OccupancyID: "ide-1", DeviceID: "device_A", PathID: "D:/Work/repo", State: "open"}},
		Blockers:       []protocol.HandoffBlocker{},
	}
	blockedRequest := newHandoffRequest(t, "h1", "h1-inventory-blocked", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, blocked)
	status, receipt, failure, body = f.handoff(tokenA, blockedRequest)
	requireStatus(t, status, http.StatusOK, body)
	responses["blocked_inventory"] = receipt
	if receipt.State != protocol.HandoffStateQuiescing || receipt.ExecutionAllowed {
		t.Fatalf("blocked inventory advanced: %+v", receipt)
	}
	wantBlockers := map[string]bool{"active_task/task-1": true, "approval_unknown/AP-1": true, "ide_occupied/ide-1": true}
	for _, blocker := range receipt.Blockers {
		delete(wantBlockers, blocker.Kind+"/"+blocker.ID)
	}
	if len(wantBlockers) != 0 {
		t.Fatalf("missing derived blockers %v in %+v", wantBlockers, receipt.Blockers)
	}

	// Non-source and non-target devices are rejected.
	status, _, failure, body = f.handoff(tokenB, blockedRequest)
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "handoff_not_source" {
		t.Fatalf("target inventory: %+v", failure)
	}
	responses["target_inventory"] = failure
	acquireBySource := newHandoffRequest(t, "h1", "h1-acquire-source", protocol.HandoffActionAcquire,
		protocol.HandoffStateQuiescing, 17, map[string]any{})
	status, _, failure, body = f.handoff(tokenA, acquireBySource)
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "handoff_not_target" {
		t.Fatalf("source acquire: %+v", failure)
	}
	responses["source_acquire"] = failure

	// Wrong expected state and actions outside their state are conflicts.
	wrongState := newHandoffRequest(t, "h1", "h1-inventory-wrong-state", protocol.HandoffActionInventory,
		protocol.HandoffStateActive, 17, blocked)
	status, _, failure, body = f.handoff(tokenA, wrongState)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_state_conflict" {
		t.Fatalf("wrong expected state: %+v", failure)
	}
	responses["wrong_expected_state"] = failure

	commitEarly := newHandoffRequest(t, "h1", "h1-commit-early", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateQuiescing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      "snap_W_40",
			FileCursor:      40,
			ManifestSHA256:  strings.Repeat("c", 64),
			InventorySHA256: strings.Repeat("d", 64),
		})
	status, _, failure, body = f.handoff(tokenA, commitEarly)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_state_conflict" {
		t.Fatalf("commit before sync: %+v", failure)
	}
	responses["commit_early"] = failure

	// A second begin cannot start while one handoff is in flight.
	secondBegin := newHandoffRequest(t, "h2", "h2-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("e", 40),
		})
	status, _, failure, body = f.handoff(tokenA, secondBegin)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_state_conflict" {
		t.Fatalf("second begin: %+v", failure)
	}
	responses["second_begin"] = failure

	// Same operation and payload replays the persisted receipt.
	status, replayed, failure, body := f.handoff(tokenA, blockedRequest)
	requireStatus(t, status, http.StatusOK, body)
	responses["inventory_replay"] = replayed
	if !replayed.Replayed || replayed.State != protocol.HandoffStateQuiescing ||
		len(replayed.Blockers) != len(receipt.Blockers) {
		t.Fatalf("inventory replay: %+v", replayed)
	}

	// Same operation ID with a different payload conflicts.
	changed := blockedRequest
	changed.Payload = mustRawJSON(t, emptyHandoffInventory())
	status, _, failure, body = f.handoff(tokenA, changed)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "operation_conflict" {
		t.Fatalf("operation conflict: %+v", failure)
	}
	responses["operation_conflict"] = failure

	// Removing every blocker advances to SYNCING.
	empty := newHandoffRequest(t, "h1", "h1-inventory-empty", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, emptyHandoffInventory())
	status, receipt, failure, body = f.handoff(tokenA, empty)
	requireStatus(t, status, http.StatusOK, body)
	responses["empty_inventory"] = receipt
	if receipt.State != protocol.HandoffStateSyncing || len(receipt.Blockers) != 0 {
		t.Fatalf("empty inventory: %+v", receipt)
	}

	// Inventory is only accepted while QUIESCING.
	inventoryAgain := newHandoffRequest(t, "h1", "h1-inventory-again", protocol.HandoffActionInventory,
		protocol.HandoffStateSyncing, 17, emptyHandoffInventory())
	status, _, failure, body = f.handoff(tokenA, inventoryAgain)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_state_conflict" {
		t.Fatalf("inventory after sync: %+v", failure)
	}
	responses["inventory_after_sync"] = failure

	status, _, failure = f.handoffQuery(tokenA, "missing")
	requireStatus(t, status, http.StatusNotFound, nil)
	if failure.Error.Code != "handoff_not_found" {
		t.Fatalf("missing handoff: %+v", failure)
	}
	responses["missing_handoff"] = failure

	f.record("handoff-blocked-inventory", map[string]any{"responses": responses})
}

func TestHandoffCommitSnapshotChecks(t *testing.T) {
	f := newFixture(t)
	manifest, manifestHash := f.snapshotAtHead(tokenA)
	responses := map[string]any{}

	begin := newHandoffRequest(t, "h1", "h1-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("f", 40),
		})
	status, _, failure, body := f.handoff(tokenA, begin)
	requireStatus(t, status, http.StatusOK, body)

	inventory := emptyHandoffInventory()
	inventoryRequest := newHandoffRequest(t, "h1", "h1-inventory", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, failure, body := f.handoff(tokenA, inventoryRequest)
	requireStatus(t, status, http.StatusOK, body)
	inventoryHash := receipt.InventorySHA256

	missing := newHandoffRequest(t, "h1", "h1-commit-missing", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      "snap_missing",
			FileCursor:      40,
			ManifestSHA256:  manifestHash,
			InventorySHA256: inventoryHash,
		})
	status, _, failure, body = f.handoff(tokenA, missing)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_snapshot_mismatch" {
		t.Fatalf("missing snapshot: %+v", failure)
	}
	responses["missing_snapshot"] = failure

	cursorMismatch := newHandoffRequest(t, "h1", "h1-commit-cursor", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq - 1,
			ManifestSHA256:  manifestHash,
			InventorySHA256: inventoryHash,
		})
	status, _, failure, body = f.handoff(tokenA, cursorMismatch)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_snapshot_mismatch" {
		t.Fatalf("cursor mismatch: %+v", failure)
	}
	responses["cursor_mismatch"] = failure

	wrongManifest := newHandoffRequest(t, "h1", "h1-commit-manifest", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq,
			ManifestSHA256:  strings.Repeat("0", 64),
			InventorySHA256: inventoryHash,
		})
	status, _, failure, body = f.handoff(tokenA, wrongManifest)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_manifest_mismatch" {
		t.Fatalf("wrong manifest: %+v", failure)
	}
	responses["wrong_manifest"] = failure

	wrongInventory := newHandoffRequest(t, "h1", "h1-commit-inventory", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq,
			ManifestSHA256:  manifestHash,
			InventorySHA256: strings.Repeat("1", 64),
		})
	status, _, failure, body = f.handoff(tokenA, wrongInventory)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "handoff_inventory_mismatch" {
		t.Fatalf("wrong inventory: %+v", failure)
	}
	responses["wrong_inventory"] = failure

	status, record, _ := f.handoffQuery(tokenA, "h1")
	if status != http.StatusOK || record.State != protocol.HandoffStateSyncing {
		t.Fatalf("state after rejected commits: status %d, record %+v", status, record)
	}

	correct := newHandoffRequest(t, "h1", "h1-commit", protocol.HandoffActionCommitSnapshot,
		protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
			SnapshotID:      manifest.SnapshotID,
			FileCursor:      manifest.SnapshotSeq,
			ManifestSHA256:  manifestHash,
			InventorySHA256: inventoryHash,
		})
	status, receipt, failure, body = f.handoff(tokenA, correct)
	requireStatus(t, status, http.StatusOK, body)
	responses["commit_snapshot"] = receipt
	if receipt.State != protocol.HandoffStateSnapshotCommitted {
		t.Fatalf("correct commit: %+v", receipt)
	}

	f.record("handoff-commit-checks", map[string]any{"responses": responses})
}

func TestHandoffConcurrentAcquire(t *testing.T) {
	t.Run("different operation ids", func(t *testing.T) {
		f := newFixture(t)
		progress := f.advanceToLeaseReleased(t)
		responses := map[string]any{}
		const workers = 8

		type result struct {
			status int
			body   []byte
			err    error
		}
		results := make(chan result, workers)
		var wait sync.WaitGroup
		for index := 0; index < workers; index++ {
			request := newHandoffRequest(t, progress.HandoffID, fmt.Sprintf("h1-acquire-%d", index),
				protocol.HandoffActionAcquire, protocol.HandoffStateLeaseReleased, 17, map[string]any{})
			body, err := json.Marshal(request)
			if err != nil {
				t.Fatalf("encode acquire request: %v", err)
			}
			wait.Add(1)
			go func(body []byte) {
				defer wait.Done()
				status, payload, err := f.rawRequest(http.MethodPost, handoffPath, tokenB, body)
				results <- result{status: status, body: payload, err: err}
			}(body)
		}
		wait.Wait()
		close(results)

		winners := 0
		conflicts := 0
		var winner protocol.HandoffReceipt
		for item := range results {
			if item.err != nil {
				t.Fatalf("concurrent acquire: %v", item.err)
			}
			switch item.status {
			case http.StatusOK:
				winners++
				if err := json.Unmarshal(item.body, &winner); err != nil {
					t.Fatalf("decode winner: %v\n%s", err, item.body)
				}
			case http.StatusConflict:
				conflicts++
				var failure protocol.ErrorEnvelope
				if err := json.Unmarshal(item.body, &failure); err != nil {
					t.Fatalf("decode conflict: %v\n%s", err, item.body)
				}
				if failure.Error.Code != "handoff_state_conflict" {
					t.Fatalf("unexpected conflict: %+v", failure)
				}
			default:
				t.Fatalf("unexpected concurrent acquire status %d: %s", item.status, item.body)
			}
		}
		if winners != 1 || conflicts != workers-1 {
			t.Fatalf("acquire winners=%d conflicts=%d", winners, conflicts)
		}
		if winner.State != protocol.HandoffStateTargetAcquired || winner.FencingToken != 18 ||
			winner.LeaseID != "lease-B-18" {
			t.Fatalf("unexpected winner: %+v", winner)
		}
		responses["winner"] = winner
		responses["winner_count"] = winners
		responses["conflict_count"] = conflicts

		var leaseRows, operations, workspaceToken int
		if err := f.store.DB().QueryRow(`SELECT count(*) FROM workspace_leases WHERE workspace_id = $1 AND device_id = 'device_B' AND fencing_token = 18`, workspaceID).Scan(&leaseRows); err != nil {
			t.Fatalf("count lease rows: %v", err)
		}
		if err := f.store.DB().QueryRow(`SELECT count(*) FROM handoff_operations WHERE workspace_id = $1 AND action = 'acquire'`, workspaceID).Scan(&operations); err != nil {
			t.Fatalf("count acquire operations: %v", err)
		}
		if err := f.store.DB().QueryRow(`SELECT fencing_token FROM workspaces WHERE workspace_id = $1`, workspaceID).Scan(&workspaceToken); err != nil {
			t.Fatalf("read workspace token: %v", err)
		}
		if leaseRows != 1 || operations != 1 || workspaceToken != 18 {
			t.Fatalf("lease rows=%d operations=%d workspace_token=%d", leaseRows, operations, workspaceToken)
		}
		f.record("handoff-concurrent-acquire", map[string]any{"responses": responses})
	})

	t.Run("same operation id", func(t *testing.T) {
		f := newFixture(t)
		progress := f.advanceToLeaseReleased(t)
		request := newHandoffRequest(t, progress.HandoffID, "h1-acquire-same",
			protocol.HandoffActionAcquire, protocol.HandoffStateLeaseReleased, 17, map[string]any{})
		body, err := json.Marshal(request)
		if err != nil {
			t.Fatalf("encode acquire request: %v", err)
		}
		const workers = 8

		type result struct {
			status int
			body   []byte
			err    error
		}
		results := make(chan result, workers)
		var wait sync.WaitGroup
		for index := 0; index < workers; index++ {
			wait.Add(1)
			go func() {
				defer wait.Done()
				status, payload, err := f.rawRequest(http.MethodPost, handoffPath, tokenB, body)
				results <- result{status: status, body: payload, err: err}
			}()
		}
		wait.Wait()
		close(results)

		firstCommits := 0
		replays := 0
		for item := range results {
			if item.err != nil {
				t.Fatalf("concurrent same-id acquire: %v", item.err)
			}
			if item.status != http.StatusOK {
				t.Fatalf("same-id acquire status %d: %s", item.status, item.body)
			}
			var receipt protocol.HandoffReceipt
			if err := json.Unmarshal(item.body, &receipt); err != nil {
				t.Fatalf("decode receipt: %v\n%s", err, item.body)
			}
			if receipt.Replayed {
				replays++
			} else {
				firstCommits++
			}
			if receipt.FencingToken != 18 || receipt.LeaseID != "lease-B-18" {
				t.Fatalf("unexpected replay receipt: %+v", receipt)
			}
		}
		if firstCommits != 1 || replays != workers-1 {
			t.Fatalf("same-id first=%d replays=%d", firstCommits, replays)
		}
		var operations int
		if err := f.store.DB().QueryRow(`SELECT count(*) FROM handoff_operations WHERE workspace_id = $1 AND action = 'acquire'`, workspaceID).Scan(&operations); err != nil {
			t.Fatalf("count acquire operations: %v", err)
		}
		if operations != 1 {
			t.Fatalf("same-id acquire stored %d operations", operations)
		}
		f.record("handoff-concurrent-acquire-same-id", map[string]any{
			"first_commits": firstCommits,
			"replays":       replays,
			"operations":    operations,
		})
	})
}

func TestHandoffLeaseExpiryIsAbnormal(t *testing.T) {
	t.Run("source lease expiry", func(t *testing.T) {
		f := newFixture(t)
		responses := map[string]any{}
		begin := newHandoffRequest(t, "h1", "h1-begin", protocol.HandoffActionBegin,
			protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
				TargetDeviceID: "device_B",
				Branch:         branchName,
				BaseCommit:     strings.Repeat("2", 40),
			})
		status, receipt, failure, body := f.handoff(tokenA, begin)
		requireStatus(t, status, http.StatusOK, body)
		responses["begin"] = receipt

		f.clock.Advance(31 * time.Second)
		inventory := newHandoffRequest(t, "h1", "h1-inventory", protocol.HandoffActionInventory,
			protocol.HandoffStateQuiescing, 17, emptyHandoffInventory())
		status, _, failure, body = f.handoff(tokenA, inventory)
		requireStatus(t, status, http.StatusConflict, body)
		if failure.Error.Code != "handoff_lease_expired" {
			t.Fatalf("expired inventory: %+v", failure)
		}
		responses["expired_inventory"] = failure

		status, record, queryFailure := f.handoffQuery(tokenA, "h1")
		requireStatus(t, status, http.StatusOK, nil)
		responses["expired_record"] = record
		if record.State != protocol.HandoffStateLeaseExpired || record.AbnormalReason != "lease_expired" ||
			record.ExecutionAllowed || queryFailure.Error.Code != "" {
			t.Fatalf("unexpected expired record: %+v", record)
		}

		commit := newHandoffRequest(t, "h1", "h1-commit", protocol.HandoffActionCommitSnapshot,
			protocol.HandoffStateSyncing, 17, protocol.HandoffCommitPayload{
				SnapshotID:      "snap_W_40",
				FileCursor:      40,
				ManifestSHA256:  strings.Repeat("3", 64),
				InventorySHA256: strings.Repeat("4", 64),
			})
		status, _, failure, body = f.handoff(tokenA, commit)
		requireStatus(t, status, http.StatusConflict, body)
		if failure.Error.Code != "handoff_lease_expired" {
			t.Fatalf("expired commit: %+v", failure)
		}
		responses["expired_commit"] = failure
		f.record("handoff-lease-expiry-source", map[string]any{"responses": responses})
	})

	t.Run("target lease expiry", func(t *testing.T) {
		f := newFixture(t)
		progress := f.advanceToLeaseReleased(t)
		acquire := newHandoffRequest(t, progress.HandoffID, "h1-acquire", protocol.HandoffActionAcquire,
			protocol.HandoffStateLeaseReleased, 17, map[string]any{})
		status, receipt, failure, body := f.handoff(tokenB, acquire)
		requireStatus(t, status, http.StatusOK, body)
		if receipt.FencingToken != 18 {
			t.Fatalf("unexpected acquire: %+v", receipt)
		}
		reconcile := newHandoffRequest(t, progress.HandoffID, "h1-reconcile", protocol.HandoffActionReconcile,
			protocol.HandoffStateTargetAcquired, 18, map[string]any{})
		status, receipt, failure, body = f.handoff(tokenB, reconcile)
		requireStatus(t, status, http.StatusOK, body)
		if receipt.State != protocol.HandoffStateReconciling {
			t.Fatalf("unexpected reconcile: %+v", receipt)
		}

		f.clock.Advance(31 * time.Second)
		verify := newHandoffRequest(t, progress.HandoffID, "h1-verify", protocol.HandoffActionVerify,
			protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
				SnapshotID:          progress.Manifest.SnapshotID,
				FileCursor:          progress.Manifest.SnapshotSeq,
				ManifestSHA256:      progress.ManifestSHA256,
				InventorySHA256:     progress.InventorySHA256,
				PathMappingVerified: true,
				ThreadsVerified:     true,
			})
		status, _, failure, body = f.handoff(tokenB, verify)
		requireStatus(t, status, http.StatusConflict, body)
		if failure.Error.Code != "handoff_lease_expired" {
			t.Fatalf("expired verify: %+v", failure)
		}
		status, record, _ := f.handoffQuery(tokenB, progress.HandoffID)
		if status != http.StatusOK || record.State != protocol.HandoffStateLeaseExpired ||
			record.AbnormalReason != "lease_expired" || record.ExecutionAllowed {
			t.Fatalf("unexpected target expiry record: status %d, record %+v", status, record)
		}
		f.record("handoff-lease-expiry-target", map[string]any{
			"expired_verify": failure,
			"record":         record,
		})
	})
}

func TestHandoffVerifyRequiresAllChecks(t *testing.T) {
	f := newFixture(t)
	progress := f.advanceToLeaseReleased(t)
	responses := map[string]any{}

	acquire := newHandoffRequest(t, progress.HandoffID, "h1-acquire", protocol.HandoffActionAcquire,
		protocol.HandoffStateLeaseReleased, 17, map[string]any{})
	status, receipt, failure, body := f.handoff(tokenB, acquire)
	requireStatus(t, status, http.StatusOK, body)
	responses["acquire"] = receipt

	reconcile := newHandoffRequest(t, progress.HandoffID, "h1-reconcile", protocol.HandoffActionReconcile,
		protocol.HandoffStateTargetAcquired, 18, map[string]any{})
	status, receipt, failure, body = f.handoff(tokenB, reconcile)
	requireStatus(t, status, http.StatusOK, body)
	responses["reconcile"] = receipt

	threadsOnly := newHandoffRequest(t, progress.HandoffID, "h1-verify-threads", protocol.HandoffActionVerify,
		protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
			SnapshotID:          progress.Manifest.SnapshotID,
			FileCursor:          progress.Manifest.SnapshotSeq,
			ManifestSHA256:      progress.ManifestSHA256,
			InventorySHA256:     progress.InventorySHA256,
			PathMappingVerified: false,
			ThreadsVerified:     true,
		})
	status, _, failure, body = f.handoff(tokenB, threadsOnly)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "target_unverified" {
		t.Fatalf("path mapping check: %+v", failure)
	}
	responses["path_mapping_missing"] = failure

	wrongInventory := newHandoffRequest(t, progress.HandoffID, "h1-verify-hash", protocol.HandoffActionVerify,
		protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
			SnapshotID:          progress.Manifest.SnapshotID,
			FileCursor:          progress.Manifest.SnapshotSeq,
			ManifestSHA256:      progress.ManifestSHA256,
			InventorySHA256:     strings.Repeat("5", 64),
			PathMappingVerified: true,
			ThreadsVerified:     true,
		})
	status, _, failure, body = f.handoff(tokenB, wrongInventory)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "target_unverified" {
		t.Fatalf("inventory check: %+v", failure)
	}
	details, _ := failure.Error.Details["failed_checks"].([]any)
	if len(details) == 0 {
		t.Fatalf("target_unverified did not report failed checks: %+v", failure)
	}
	responses["inventory_mismatch"] = failure

	status, record, _ := f.handoffQuery(tokenB, progress.HandoffID)
	if status != http.StatusOK || record.State != protocol.HandoffStateReconciling || record.ExecutionAllowed {
		t.Fatalf("state after failed verify: status %d, record %+v", status, record)
	}

	verify := newHandoffRequest(t, progress.HandoffID, "h1-verify", protocol.HandoffActionVerify,
		protocol.HandoffStateReconciling, 18, protocol.HandoffVerifyPayload{
			SnapshotID:          progress.Manifest.SnapshotID,
			FileCursor:          progress.Manifest.SnapshotSeq,
			ManifestSHA256:      progress.ManifestSHA256,
			InventorySHA256:     progress.InventorySHA256,
			PathMappingVerified: true,
			ThreadsVerified:     true,
		})
	status, receipt, failure, body = f.handoff(tokenB, verify)
	requireStatus(t, status, http.StatusOK, body)
	responses["verify"] = receipt
	if receipt.State != protocol.HandoffStateActive || !receipt.ExecutionAllowed {
		t.Fatalf("unexpected verify: %+v", receipt)
	}

	f.record("handoff-verify-checks", map[string]any{"responses": responses})
}

func mustRawJSON(t *testing.T, value any) json.RawMessage {
	t.Helper()
	body, err := json.Marshal(value)
	if err != nil {
		t.Fatalf("encode raw JSON: %v", err)
	}
	return body
}
