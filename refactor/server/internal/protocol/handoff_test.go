package protocol

import (
	"encoding/json"
	"strings"
	"testing"
)

const fixtureContentV7 = "B0 fixture: path p version 7\n"

func fixtureInventory() HandoffInventory {
	return HandoffInventory{
		Tasks: []HandoffTask{
			{TaskID: "task-1", ThreadID: "T1", State: "idle"},
			{TaskID: "task-2", ThreadID: "T2", State: "completed"},
		},
		Threads: []HandoffThread{
			{ThreadID: "T1", LastCompletedTurnID: "turn-9", NativeSHA256: ContentSHA256("native-T1"), OwnerDeviceID: "device_A", PendingApprovalIDs: []string{}},
			{ThreadID: "T2", LastCompletedTurnID: "turn-3", NativeSHA256: ContentSHA256("native-T2"), OwnerDeviceID: "device_A", PendingApprovalIDs: []string{}},
		},
		IDEOccupancies: []HandoffIDEOccupancy{
			{OccupancyID: "ide-1", DeviceID: "device_A", PathID: "D:/Work/repo", State: "closed"},
		},
		Blockers: []HandoffBlocker{},
	}
}

func TestInventorySHA256Stable(t *testing.T) {
	inventory := fixtureInventory()
	hash, err := InventorySHA256(&inventory)
	if err != nil {
		t.Fatalf("inventory hash: %v", err)
	}
	// Frozen by the B3 evidence run; clients must reproduce these bytes.
	const expected = "ba5cdf9634b50c3f1d1230811e4e0f57e51f57235f3fd4a61119c7a87441ad36"
	if hash != expected {
		t.Fatalf("inventory hash = %s, want %s", hash, expected)
	}

	// Array order in the payload must not change the hash.
	permuted := fixtureInventory()
	permuted.Tasks[0], permuted.Tasks[1] = permuted.Tasks[1], permuted.Tasks[0]
	permuted.Threads[0], permuted.Threads[1] = permuted.Threads[1], permuted.Threads[0]
	permutedHash, err := InventorySHA256(&permuted)
	if err != nil {
		t.Fatalf("permuted inventory hash: %v", err)
	}
	if permutedHash != expected {
		t.Fatalf("permuted inventory hash = %s, want %s", permutedHash, expected)
	}
}

func TestManifestSHA256Stable(t *testing.T) {
	sha := ContentSHA256(fixtureContentV7)
	entries := []ManifestEntry{
		{Path: "q", Version: 2, SHA256: nil, Size: 0, Deleted: true},
		{Path: "p", Version: 7, SHA256: &sha, Size: int64(len(fixtureContentV7)), Deleted: false},
	}
	hash, err := ManifestSHA256(entries)
	if err != nil {
		t.Fatalf("manifest hash: %v", err)
	}
	const expected = "b626c3dae1a54dc4f0fc7edbd82fb2a8170bf4073bbbf929d251dc7798058ab7"
	if hash != expected {
		t.Fatalf("manifest hash = %s, want %s", hash, expected)
	}
}

func TestHandoffRequestDigestStable(t *testing.T) {
	inventory := fixtureInventory()
	payload, err := json.Marshal(inventory)
	if err != nil {
		t.Fatalf("encode inventory: %v", err)
	}
	request := HandoffRequest{
		HandoffID:     "h1",
		OperationID:   "h1-inventory",
		Action:        HandoffActionInventory,
		ExpectedState: HandoffStateQuiescing,
		FencingToken:  17,
		Payload:       payload,
	}
	digest, err := HandoffRequestDigest("workspace_W", &request)
	if err != nil {
		t.Fatalf("handoff digest: %v", err)
	}
	const expected = "6e648c9723fb6d601b0cd40d60f65c2d346af0034dcfdeeab8eb6f916454668e"
	if digest != expected {
		t.Fatalf("handoff digest = %s, want %s", digest, expected)
	}

	// Changing one payload field must change the digest.
	parsed, validation := ParseHandoffPayload(request.Action, request.Payload)
	if validation != nil {
		t.Fatalf("parse inventory: %v", validation)
	}
	changedInventory := *parsed.Inventory
	changedInventory.Tasks = append([]HandoffTask(nil), parsed.Inventory.Tasks...)
	changedInventory.Tasks[0].State = "active"
	changedPayload, err := json.Marshal(changedInventory)
	if err != nil {
		t.Fatalf("encode changed inventory: %v", err)
	}
	request.Payload = changedPayload
	changed, err := HandoffRequestDigest("workspace_W", &request)
	if err != nil {
		t.Fatalf("changed handoff digest: %v", err)
	}
	if changed == digest {
		t.Fatal("changing the inventory did not change the request digest")
	}
}

func TestHandoffRequestValidation(t *testing.T) {
	valid := HandoffRequest{
		HandoffID:     "h1",
		OperationID:   "h1-begin",
		Action:        HandoffActionBegin,
		ExpectedState: HandoffStateActive,
		FencingToken:  17,
		Payload:       json.RawMessage(`{"target_device_id":"device_B","branch":"main","base_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}`),
	}
	if validation := valid.Validate(); validation != nil {
		t.Fatalf("valid request rejected: %v", validation)
	}
	valid.ExpectedState = "BEGINNING"
	if validation := valid.Validate(); validation == nil {
		t.Fatal("invalid expected state accepted")
	}
	valid.ExpectedState = HandoffStateActive
	valid.Payload = json.RawMessage(`{"target_device_id":"device_B","branch":"main","base_commit":"not-a-commit"}`)
	if validation := valid.Validate(); validation == nil {
		t.Fatal("invalid base commit accepted")
	}
	valid.Action = HandoffActionAcquire
	valid.Payload = nil
	if validation := valid.Validate(); validation != nil {
		t.Fatalf("empty acquire payload rejected: %v", validation)
	}
	valid.Action = HandoffActionInventory
	valid.Payload = json.RawMessage(`{"tasks":[{"task_id":"t","thread_id":"T","state":"idle"}],"threads":[],"ide_occupancies":[],"blockers":[{"kind":"nope","id":"x"}]}`)
	if validation := valid.Validate(); validation == nil || !strings.Contains(validation.Message, "blockers.kind") {
		t.Fatalf("invalid blocker kind not rejected: %v", validation)
	}
}
