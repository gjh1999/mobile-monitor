package integration

import (
	"context"
	"database/sql"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"lanxi/server/internal/protocol"
	"lanxi/server/internal/store"
)

func TestObjectUploadAndDownload(t *testing.T) {
	f := newFixture(t)
	status, body := f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV7))
	requireStatus(t, status, http.StatusOK, body)
	if string(body) != contentV7 {
		t.Fatalf("download v7 = %q", body)
	}

	hashV8 := sha256Hex(contentV8)
	status, body, _ = f.do(http.MethodPut, "/api/v1/workspaces/"+workspaceID+"/objects/"+hashV8, tokenA, []byte(contentAlt), "application/octet-stream")
	requireStatus(t, status, http.StatusBadRequest, body)

	status, decoded := f.upload(tokenA, contentAlt)
	requireStatus(t, status, http.StatusCreated, nil)
	if decoded["sha256"] != sha256Hex(contentAlt) || decoded["status"] != "created" || decoded["durable"] != true {
		t.Fatalf("unexpected upload response: %v", decoded)
	}
	status, decoded = f.upload(tokenA, contentAlt)
	requireStatus(t, status, http.StatusOK, nil)
	if decoded["status"] != "existing" {
		t.Fatalf("second upload status = %v", decoded["status"])
	}

	status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+strings.Repeat("0", 64))
	requireStatus(t, status, http.StatusNotFound, body)
	var failure protocol.ErrorEnvelope
	_ = json.Unmarshal(body, &failure)
	if failure.Error.Code != "object_not_found" {
		t.Fatalf("unexpected error: %s", body)
	}
	f.record("object-upload-download", map[string]any{"downloaded_v7": string(body)})
}

func TestG2CommitReplayAndAck(t *testing.T) {
	f := newFixture(t)
	status, decoded := f.upload(tokenA, contentV8)
	requireStatus(t, status, http.StatusCreated, nil)
	if decoded["status"] != "created" {
		t.Fatalf("upload status = %v", decoded["status"])
	}

	status, success, failure, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)
	if success.Replayed {
		t.Fatal("first commit must not be a replay")
	}
	if success.Receipt.Seq != 41 || success.Receipt.Result.NewVersion != 8 {
		t.Fatalf("unexpected receipt: %+v", success.Receipt)
	}
	if success.Receipt.RequestDigest != "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59" {
		t.Fatalf("digest = %s", success.Receipt.RequestDigest)
	}
	_ = failure
	if got := f.eventCount(); got != 1 {
		t.Fatalf("event count = %d", got)
	}

	status, replay, _, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)
	if !replay.Replayed || replay.Receipt.Seq != 41 {
		t.Fatalf("replay = %+v", replay)
	}
	if got := f.eventCount(); got != 1 {
		t.Fatalf("event count after replay = %d", got)
	}

	status, receipt, _, body := f.receipt(tokenA, "op-1")
	requireStatus(t, status, http.StatusOK, body)
	if receipt.RequestDigest != success.Receipt.RequestDigest || receipt.Seq != 41 {
		t.Fatalf("receipt query = %+v", receipt)
	}

	status, ack, ackErr := f.ack(tokenB, 41)
	requireStatus(t, status, http.StatusOK, nil)
	if !ack.Advanced || ack.PreviousAckSeq != 40 || ack.HeadSeq != 41 {
		t.Fatalf("ack = %+v %+v", ack, ackErr)
	}
	status, ack, _ = f.ack(tokenB, 41)
	requireStatus(t, status, http.StatusOK, nil)
	if ack.Advanced {
		t.Fatal("duplicate ack advanced")
	}
	status, _, ackErr = f.ack(tokenB, 40)
	requireStatus(t, status, http.StatusConflict, nil)
	if ackErr.Error.Code != "ack_regression" {
		t.Fatalf("regression code = %s", ackErr.Error.Code)
	}
	status, _, ackErr = f.ack(tokenB, 99)
	requireStatus(t, status, http.StatusConflict, nil)
	if ackErr.Error.Code != "ack_ahead" {
		t.Fatalf("ahead code = %s", ackErr.Error.Code)
	}

	f.record("g2-commit-replay-ack", map[string]any{
		"receipt": receipt,
		"ack":     ack,
	})
}

func TestG3OperationIDConflict(t *testing.T) {
	f := newFixture(t)
	f.upload(tokenA, contentV8)
	status, _, _, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)

	alt := opUpdated("op-1", "p", 7, contentAlt)
	status, _, failure, body := f.submit(tokenA, alt)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "operation_id_conflict" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	if got := fmt.Sprint(failure.Error.Details["existing_request_digest"]); got != "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59" {
		t.Fatalf("existing digest = %s", got)
	}
	if got := fmt.Sprint(failure.Error.Details["submitted_request_digest"]); got != "ff533c3520a7dc2fb260e512b603ef115ed2d2eb31ec99d6c43123d0090002eb" {
		t.Fatalf("submitted digest = %s", got)
	}

	altBase := opUpdated("op-1", "p", 8, contentV8)
	status, _, failure, body = f.submit(tokenA, altBase)
	requireStatus(t, status, http.StatusConflict, body)
	if got := fmt.Sprint(failure.Error.Details["submitted_request_digest"]); got != "494acda2dc18c0937bb82fccc710a691c82a87ce6f9634587369adcf12d11659" {
		t.Fatalf("alt base digest = %s", got)
	}
	if version, deleted, _, _ := f.fileState("p"); version != 8 || deleted {
		t.Fatalf("p state changed: v%d deleted=%v", version, deleted)
	}
	if head := f.head(); head != 41 {
		t.Fatalf("head = %d", head)
	}
	f.record("g3-operation-id-conflict", map[string]any{"error": failure})
}

func TestG4LeaseChangeoverRejectsOldToken(t *testing.T) {
	f := newFixture(t)
	status, body := f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusConflict, body)
	var failure protocol.ErrorEnvelope
	_ = json.Unmarshal(body, &failure)
	if failure.Error.Code != "lease_held" {
		t.Fatalf("code = %s", failure.Error.Code)
	}

	f.clock.Advance(35 * time.Second)
	status, body = f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusOK, body)
	var leaseB protocol.LeaseResponse
	_ = json.Unmarshal(body, &leaseB)
	if leaseB.LeaseID != "lease-B-18" || leaseB.FencingToken != 18 {
		t.Fatalf("B lease = %+v", leaseB)
	}

	status, _, failure, body = f.submit(tokenA, opUpdated("op-4", "p", 7, contentStale))
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "lease_fenced" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	if version, deleted, _, _ := f.fileState("p"); version != 7 || deleted {
		t.Fatalf("p changed before valid write: v%d deleted=%v", version, deleted)
	}
	if head := f.head(); head != 40 {
		t.Fatalf("head = %d", head)
	}

	status, decoded := f.upload(tokenB, contentV8)
	requireStatus(t, status, http.StatusCreated, nil)
	_ = decoded
	request := opUpdated("op-b-1", "p", 7, contentV8)
	request.Lease = lease("lease-B-18", 18)
	status, success, _, body := f.submit(tokenB, request)
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.Seq != 41 || success.Receipt.DeviceID != "device_B" {
		t.Fatalf("B receipt = %+v", success.Receipt)
	}

	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/renew", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusForbidden, body)
	_ = json.Unmarshal(body, &failure)
	if failure.Error.Code != "lease_fenced" {
		t.Fatalf("renew code = %s", failure.Error.Code)
	}
	f.record("g4-changeover", map[string]any{"lease_b": leaseB})
}

func TestS1TombstoneRecreationAndObjectFreeDelete(t *testing.T) {
	f := newFixture(t)
	status, _ := f.upload(tokenA, contentQ3)
	requireStatus(t, status, http.StatusCreated, nil)

	status, _, failure, body := f.submit(tokenA, opCreated("op-6", "q", 0, contentQ3))
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "base_version_mismatch" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	current, _ := failure.Error.Details["current"].(map[string]any)
	if number(current["version"]) != 2 || current["deleted"] != true {
		t.Fatalf("current = %v", current)
	}
	if head := f.head(); head != 40 {
		t.Fatalf("head after rejected create = %d", head)
	}

	status, success, _, body := f.submit(tokenA, opCreated("op-5", "q", 2, contentQ3))
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.Result.NewVersion != 3 || success.Receipt.Seq != 41 {
		t.Fatalf("recreate receipt = %+v", success.Receipt)
	}

	status, success, _, body = f.submit(tokenA, opDeleted("op-9", "q", 3))
	requireStatus(t, status, http.StatusOK, body)
	result := success.Receipt.Result
	if result.NewVersion != 4 || !result.Deleted || result.SHA256 != nil || result.Size != 0 {
		t.Fatalf("delete result = %+v", result)
	}
	version, deleted, sha, _ := f.fileState("q")
	if version != 4 || !deleted || sha != nil {
		t.Fatalf("q tombstone = v%d deleted=%v sha=%v", version, deleted, sha)
	}
	if got := f.eventCount(); got != 2 {
		t.Fatalf("event count = %d", got)
	}
	f.record("s1-tombstone-recreate-delete", map[string]any{"result": result})
}

func TestFailedRequestDoesNotBindOperationID(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	if _, err := f.store.DB().ExecContext(ctx,
		`INSERT INTO workspace_files(workspace_id, path, version, sha256, size, deleted, updated_at)
		 VALUES ($1, 'r', 2, NULL, 0, true, $2)`,
		workspaceID, f.clock.Now().Unix()); err != nil {
		t.Fatalf("seed tombstone r: %v", err)
	}
	f.upload(tokenA, contentQ3)

	stale := opCreated("op-retry", "r", 1, contentQ3)
	status, _, failure, body := f.submit(tokenA, stale)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "base_version_mismatch" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	corrected := opCreated("op-retry", "r", 2, contentQ3)
	status, success, _, body := f.submit(tokenA, corrected)
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.OperationID != "op-retry" || success.Receipt.Result.NewVersion != 3 {
		t.Fatalf("corrected receipt = %+v", success.Receipt)
	}
	f.record("failed-request-unbound", map[string]any{"receipt": success.Receipt})
}

func TestS2SameDeviceReacquireAndRestart(t *testing.T) {
	f := newFixture(t)
	f.clock.Advance(31 * time.Second)

	status, body := f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusOK, body)
	var leaseB protocol.LeaseResponse
	_ = json.Unmarshal(body, &leaseB)
	if leaseB.FencingToken != 18 {
		t.Fatalf("B token = %d", leaseB.FencingToken)
	}
	status, body = f.postJSON(tokenB, "/api/v1/workspaces/"+workspaceID+"/lease/release", protocol.LeaseRequest{LeaseID: leaseB.LeaseID, FencingToken: leaseB.FencingToken})
	requireStatus(t, status, http.StatusOK, body)

	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusOK, body)
	var leaseA protocol.LeaseResponse
	_ = json.Unmarshal(body, &leaseA)
	if leaseA.LeaseID != "lease-A-19" || leaseA.FencingToken != 19 {
		t.Fatalf("A reacquire = %+v", leaseA)
	}

	f.upload(tokenA, contentV8)
	status, _, failure, body := f.submit(tokenA, opUpdated("op-8", "p", 7, contentStale))
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "lease_fenced" {
		t.Fatalf("old lease code = %s", failure.Error.Code)
	}
	request := opUpdated("op-7", "p", 7, contentV8)
	request.Lease = lease(leaseA.LeaseID, leaseA.FencingToken)
	status, success, _, body := f.submit(tokenA, request)
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.Seq != 41 || success.Receipt.RequestDigest != "bc15731870d212b4a8bb5109501f1fd2158e15d8f176e573f51127c2ca33259f" {
		t.Fatalf("op-7 receipt = %+v", success.Receipt)
	}

	stateBeforeRestart := f.state()
	f.restart()
	status, receipt, _, body := f.receipt(tokenA, "op-7")
	requireStatus(t, status, http.StatusOK, body)
	if receipt.Seq != 41 {
		t.Fatalf("receipt after restart = %+v", receipt)
	}
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/renew", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusForbidden, body)
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/renew", protocol.LeaseRequest{LeaseID: "lease-A-19", FencingToken: 19})
	requireStatus(t, status, http.StatusOK, body)
	var renewed protocol.LeaseResponse
	_ = json.Unmarshal(body, &renewed)
	if renewed.FencingToken != 19 {
		t.Fatalf("renew changed token: %+v", renewed)
	}
	status, events, _, body := f.events(tokenB, 40)
	requireStatus(t, status, http.StatusOK, body)
	if len(events.Events) != 1 || events.Events[0].Seq != 41 || events.Events[0].SHA256 == nil || *events.Events[0].SHA256 != sha256Hex(contentV8) {
		t.Fatalf("events after restart = %+v", events)
	}
	if version, deleted, sha, _ := f.fileState("p"); version != 8 || deleted || sha == nil || *sha != sha256Hex(contentV8) {
		t.Fatalf("p after restart = v%d deleted=%v", version, deleted)
	}
	f.record("s2-same-device-reacquire-restart", map[string]any{
		"lease":                renewed,
		"state_before_restart": stateBeforeRestart,
	})
}

func TestG6HistoryExpiredAndFixedSnapshot(t *testing.T) {
	f := newFixture(t)
	f.upload(tokenA, contentV8)
	f.upload(tokenA, contentV9)
	f.upload(tokenA, contentV10)
	status, _, _, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)
	status, _, _, body = f.submit(tokenA, opUpdated("op-2", "p", 8, contentV9))
	requireStatus(t, status, http.StatusOK, body)

	status, snapshot, failure := f.manifest(tokenB, "")
	requireStatus(t, status, http.StatusOK, nil)
	if snapshot.SnapshotID != "snap_W_42" || snapshot.SnapshotSeq != 42 || snapshot.HeadSeq != 42 {
		t.Fatalf("snapshot = %+v", snapshot)
	}
	if len(snapshot.Entries) != 2 || snapshot.Entries[0].Path != "p" || snapshot.Entries[0].Version != 9 || !snapshot.Entries[1].Deleted {
		t.Fatalf("snapshot entries = %+v", snapshot.Entries)
	}
	_ = failure

	status, _, _, body = f.submit(tokenA, opUpdated("op-3", "p", 9, contentV10))
	requireStatus(t, status, http.StatusOK, body)
	if head := f.head(); head != 43 {
		t.Fatalf("head = %d", head)
	}

	cleanup, cleanupErr := f.store.Cleanup(context.Background(), workspaceID, store.CleanupPolicy{
		KeepEvents:   1,
		Now:          f.clock.Now(),
		TempMaxAge:   time.Hour,
		MinObjectAge: 0,
	})
	if cleanupErr != nil {
		t.Fatalf("cleanup: %v", cleanupErr)
	}
	if len(cleanup.PurgedObjects) == 0 {
		t.Fatalf("cleanup purged nothing: %+v", cleanup)
	}
	if size, state, found, err := f.store.ObjectState(context.Background(), workspaceID, sha256Hex(contentV8)); err != nil || !found || state != "purged" || size != int64(len(contentV8)) {
		t.Fatalf("v8 object state = %d %s %v %v", size, state, found, err)
	}

	status, events, failure, body := f.events(tokenB, 40)
	requireStatus(t, status, http.StatusGone, body)
	if failure.Error.Code != "history_expired" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	snapshotDetails, _ := failure.Error.Details["snapshot"].(map[string]any)
	if number(snapshotDetails["snapshot_seq"]) != 42 {
		t.Fatalf("snapshot details = %v", snapshotDetails)
	}
	if number(snapshotDetails["snapshot_seq"]) < 40 {
		t.Fatal("snapshot_seq is older than after_seq")
	}

	status, fixed, _ := f.manifest(tokenB, "?snapshot_id=snap_W_42")
	requireStatus(t, status, http.StatusOK, nil)
	if fixed.SnapshotSeq != 42 || fixed.HeadSeq != 43 || len(fixed.Entries) != 2 || fixed.Entries[0].Version != 9 || !fixed.Entries[1].Deleted {
		t.Fatalf("fixed snapshot = %+v", fixed)
	}

	status, events, failure, body = f.events(tokenB, 42)
	requireStatus(t, status, http.StatusOK, body)
	if len(events.Events) != 1 || events.Events[0].Seq != 43 {
		t.Fatalf("events after snapshot = %+v", events)
	}

	status, ack, _ := f.ack(tokenB, 42)
	requireStatus(t, status, http.StatusOK, nil)
	if !ack.Advanced {
		t.Fatal("ack 42 did not advance")
	}
	status, ack, _ = f.ack(tokenB, 43)
	requireStatus(t, status, http.StatusOK, nil)
	if !ack.Advanced {
		t.Fatal("ack 43 did not advance")
	}

	status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV8))
	requireStatus(t, status, http.StatusGone, body)
	var objectFailure protocol.ErrorEnvelope
	_ = json.Unmarshal(body, &objectFailure)
	if objectFailure.Error.Code != "object_expired" {
		t.Fatalf("object code = %s", objectFailure.Error.Code)
	}
	for _, content := range []string{contentV9, contentV10} {
		status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(content))
		requireStatus(t, status, http.StatusOK, body)
		if string(body) != content {
			t.Fatal("retained object bytes changed")
		}
	}
	f.record("g6-history-expired-snapshot", map[string]any{
		"cleanup":  cleanup,
		"snapshot": snapshot,
		"events":   events,
	})
}

func TestG5ClientNotAppliedDoesNotAck(t *testing.T) {
	f := newFixture(t)
	f.upload(tokenA, contentV8)
	status, _, _, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)

	cursor, err := f.store.Cursor(context.Background(), workspaceID, "device_B", protocol.StreamFiles)
	if err != nil || cursor != 40 {
		t.Fatalf("cursor before apply = %d %v", cursor, err)
	}
	status, events, _, body := f.events(tokenB, 40)
	requireStatus(t, status, http.StatusOK, body)
	if len(events.Events) != 1 || events.Events[0].Seq != 41 {
		t.Fatalf("events = %+v", events)
	}
	status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV8))
	requireStatus(t, status, http.StatusOK, body)
	status, ack, _ := f.ack(tokenB, 40)
	requireStatus(t, status, http.StatusOK, nil)
	if ack.Advanced {
		t.Fatal("ack 40 advanced without apply")
	}
	status, ack, _ = f.ack(tokenB, 41)
	requireStatus(t, status, http.StatusOK, nil)
	if !ack.Advanced {
		t.Fatal("ack 41 did not advance after apply")
	}
	cursor, err = f.store.Cursor(context.Background(), workspaceID, "device_B", protocol.StreamFiles)
	if err != nil || cursor != 41 {
		t.Fatalf("cursor after ack = %d %v", cursor, err)
	}
	f.record("g5-no-ack-before-apply", map[string]any{"cursor": cursor, "events": events})
}

func TestStorageExhaustedPreservesExistingFiles(t *testing.T) {
	f := newFixture(t)
	if err := f.store.SetQuota(context.Background(), workspaceID, 29); err != nil {
		t.Fatalf("set quota: %v", err)
	}
	status, body, _ := f.do(http.MethodPut, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV8), tokenA, []byte(contentV8), "application/octet-stream")
	requireStatus(t, status, http.StatusInsufficientStorage, body)
	var failure protocol.ErrorEnvelope
	_ = json.Unmarshal(body, &failure)
	if failure.Error.Code != "storage_exhausted" || !failure.Error.Retryable {
		t.Fatalf("storage error = %+v", failure.Error)
	}
	if head := f.head(); head != 40 {
		t.Fatalf("head = %d", head)
	}
	if version, deleted, _, _ := f.fileState("p"); version != 7 || deleted {
		t.Fatalf("p changed: v%d", version)
	}
	status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV7))
	requireStatus(t, status, http.StatusOK, body)
	if string(body) != contentV7 {
		t.Fatal("existing object unreadable")
	}
	status, body = f.get(tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(contentV8))
	requireStatus(t, status, http.StatusNotFound, body)

	if err := f.store.SetQuota(context.Background(), workspaceID, 1<<20); err != nil {
		t.Fatalf("raise quota: %v", err)
	}
	status, decoded := f.upload(tokenA, contentV8)
	requireStatus(t, status, http.StatusCreated, nil)
	_ = decoded
	status, _, _, body = f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)
	f.record("storage-exhausted", map[string]any{"error": failure})
}

func TestRenameSourceAndTargetTombstone(t *testing.T) {
	f := newFixture(t)
	source := "rename source bytes\n"
	status, _ := f.upload(tokenA, source)
	requireStatus(t, status, http.StatusCreated, nil)
	status, created, _, body := f.submit(tokenA, opCreated("op-src", "src", 0, source))
	requireStatus(t, status, http.StatusOK, body)
	if created.Receipt.Result.NewVersion != 1 {
		t.Fatalf("created = %+v", created.Receipt.Result)
	}

	rename := opRenamed("op-rename", "src", 1, "dst", 0, source)
	status, success, _, body := f.submit(tokenA, rename)
	requireStatus(t, status, http.StatusOK, body)
	result := success.Receipt.Result
	if result.Path != "dst" || result.NewVersion != 1 || result.FromPath != "src" || result.FromBaseVersion == nil || *result.FromBaseVersion != 1 || result.FromNewVersion == nil || *result.FromNewVersion != 2 {
		t.Fatalf("rename result = %+v", result)
	}
	srcVersion, srcDeleted, _, _ := f.fileState("src")
	dstVersion, dstDeleted, dstSHA, _ := f.fileState("dst")
	if srcVersion != 2 || !srcDeleted || dstVersion != 1 || dstDeleted || dstSHA == nil || *dstSHA != sha256Hex(source) {
		t.Fatalf("manifest after rename: src v%d d=%v dst v%d d=%v", srcVersion, srcDeleted, dstVersion, dstDeleted)
	}

	renameToTombstone := opRenamed("op-rename-2", "dst", 1, "q", 2, source)
	status, success, _, body = f.submit(tokenA, renameToTombstone)
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.Result.NewVersion != 3 || success.Receipt.Result.BaseVersion != 2 {
		t.Fatalf("target tombstone rename = %+v", success.Receipt.Result)
	}
	qVersion, qDeleted, qSHA, _ := f.fileState("q")
	dstVersion, dstDeleted, _, _ = f.fileState("dst")
	if qVersion != 3 || qDeleted || qSHA == nil || *qSHA != sha256Hex(source) || dstVersion != 2 || !dstDeleted {
		t.Fatalf("manifest after second rename: q v%d d=%v dst v%d d=%v", qVersion, qDeleted, dstVersion, dstDeleted)
	}

	stale := opRenamed("op-rename-stale", "q", 1, "dst2", 0, source)
	status, _, failure, body := f.submit(tokenA, stale)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "base_version_mismatch" {
		t.Fatalf("stale rename code = %s", failure.Error.Code)
	}
	f.record("rename-paths", map[string]any{"result": result})
}

func TestConcurrentSequenceContinuity(t *testing.T) {
	f := newFixture(t)
	contents := make([]string, 5)
	for i := range contents {
		contents[i] = fmt.Sprintf("concurrent object %d\n", i)
		status, _ := f.upload(tokenA, contents[i])
		requireStatus(t, status, http.StatusCreated, nil)
	}
	var wait sync.WaitGroup
	statuses := make([]int, len(contents))
	for i := range contents {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			request := opCreated(fmt.Sprintf("op-c-%d", index), fmt.Sprintf("c%d", index), 0, contents[index])
			status, _, _, _ := f.submit(tokenA, request)
			statuses[index] = status
		}(i)
	}
	wait.Wait()
	for i, status := range statuses {
		if status != http.StatusOK {
			t.Fatalf("operation %d status = %d", i, status)
		}
	}
	rows, err := f.store.DB().QueryContext(context.Background(),
		`SELECT seq FROM sync_events WHERE workspace_id = $1 ORDER BY seq`, workspaceID)
	if err != nil {
		t.Fatalf("query seqs: %v", err)
	}
	defer rows.Close()
	var seqs []int64
	for rows.Next() {
		var seq int64
		if err := rows.Scan(&seq); err != nil {
			t.Fatalf("scan seq: %v", err)
		}
		seqs = append(seqs, seq)
	}
	if len(seqs) != 5 {
		t.Fatalf("seqs = %v", seqs)
	}
	for index, seq := range seqs {
		if seq != int64(41+index) {
			t.Fatalf("sequence gap: %v", seqs)
		}
	}
	if head := f.head(); head != 45 {
		t.Fatalf("head = %d", head)
	}
	f.record("concurrent-sequence", map[string]any{"seqs": seqs})
}

func TestLeaseRenewReleaseReacquire(t *testing.T) {
	f := newFixture(t)
	status, body := f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/renew", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusOK, body)
	var renewed protocol.LeaseResponse
	_ = json.Unmarshal(body, &renewed)
	if renewed.FencingToken != 17 {
		t.Fatalf("renew changed token: %+v", renewed)
	}
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusOK, body)
	var acquired protocol.LeaseResponse
	_ = json.Unmarshal(body, &acquired)
	if acquired.FencingToken != 17 || acquired.LeaseID != "lease-A-17" {
		t.Fatalf("same-device active acquire = %+v", acquired)
	}
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/release", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusOK, body)
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/acquire", protocol.AcquireRequest{Branch: branchName, TTLSeconds: 30})
	requireStatus(t, status, http.StatusOK, body)
	var reacquired protocol.LeaseResponse
	_ = json.Unmarshal(body, &reacquired)
	if reacquired.FencingToken != 18 || reacquired.LeaseID != "lease-A-18" {
		t.Fatalf("reacquire after release = %+v", reacquired)
	}
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/renew", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusForbidden, body)
	f.record("lease-renew-release", map[string]any{"reacquired": reacquired})
}

func TestAuthAndBranchValidation(t *testing.T) {
	f := newFixture(t)
	status, body := f.get("", "/api/v1/workspaces/"+workspaceID+"/manifest")
	requireStatus(t, status, http.StatusUnauthorized, body)
	status, body = f.get("wrong-token", "/api/v1/workspaces/"+workspaceID+"/manifest")
	requireStatus(t, status, http.StatusUnauthorized, body)

	ctx := context.Background()
	mustStore(t, f.store.CreateDevice(ctx, "tenant_default", "device_C", "token-C", f.clock.Now()))
	status, body = f.get("token-C", "/api/v1/workspaces/"+workspaceID+"/manifest")
	requireStatus(t, status, http.StatusForbidden, body)

	request := opUpdated("op-branch", "p", 7, contentV8)
	request.Branch = "dev"
	status, _, failure, body := f.submit(tokenA, request)
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "branch_mismatch" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	f.record("auth-branch", map[string]any{"error": failure})
}

func TestManifestPaginationAndExpiry(t *testing.T) {
	f := newFixture(t, func(options *fixtureOptions) {
		options.ManifestPageSize = 1
		options.SnapshotRetention = time.Hour
	})
	status, first, _ := f.manifest(tokenB, "")
	requireStatus(t, status, http.StatusOK, nil)
	if len(first.Entries) != 1 || first.Entries[0].Path != "p" || first.NextCursor == nil {
		t.Fatalf("first page = %+v", first)
	}
	status, second, _ := f.manifest(tokenB, "?snapshot_id="+first.SnapshotID+"&cursor="+*first.NextCursor)
	requireStatus(t, status, http.StatusOK, nil)
	if second.SnapshotID != first.SnapshotID || len(second.Entries) != 1 || second.Entries[0].Path != "q" || !second.Entries[0].Deleted || second.NextCursor != nil {
		t.Fatalf("second page = %+v", second)
	}
	status, again, _ := f.manifest(tokenB, "")
	requireStatus(t, status, http.StatusOK, nil)
	if again.SnapshotID != first.SnapshotID {
		t.Fatalf("same head did not reuse snapshot: %s vs %s", again.SnapshotID, first.SnapshotID)
	}

	f.clock.Advance(2 * time.Hour)
	status, _, failure := f.manifest(tokenB, "?snapshot_id="+first.SnapshotID)
	requireStatus(t, status, http.StatusGone, nil)
	if failure.Error.Code != "snapshot_expired" {
		t.Fatalf("code = %s", failure.Error.Code)
	}
	cleanup, cleanupErr := f.store.Cleanup(context.Background(), workspaceID, store.CleanupPolicy{
		KeepEvents: -1,
		Now:        f.clock.Now(),
	})
	if cleanupErr != nil {
		t.Fatalf("cleanup: %v", cleanupErr)
	}
	exists, err := f.store.SnapshotExists(context.Background(), workspaceID, first.SnapshotID, f.clock.Now())
	if err != nil || exists {
		t.Fatalf("expired snapshot still exists: %v %v", exists, err)
	}
	f.record("manifest-pagination-expiry", map[string]any{
		"first":   first,
		"second":  second,
		"cleanup": cleanup,
	})
}

func (f *fixture) eventCount() int {
	f.t.Helper()
	var count int
	if err := f.store.DB().QueryRow(`SELECT COUNT(*) FROM sync_events WHERE workspace_id = $1`, workspaceID).Scan(&count); err != nil {
		f.t.Fatalf("count events: %v", err)
	}
	return count
}

func (f *fixture) head() int64 {
	f.t.Helper()
	var head int64
	if err := f.store.DB().QueryRow(`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = 'files'`, workspaceID).Scan(&head); err != nil {
		f.t.Fatalf("read head: %v", err)
	}
	return head
}

func (f *fixture) fileState(path string) (version int64, deleted bool, sha *string, size int64) {
	f.t.Helper()
	var nullSHA sql.NullString
	err := f.store.DB().QueryRow(
		`SELECT version, deleted, sha256, size FROM workspace_files WHERE workspace_id = $1 AND path = $2`,
		workspaceID, path,
	).Scan(&version, &deleted, &nullSHA, &size)
	if err != nil {
		f.t.Fatalf("read file %s: %v", path, err)
	}
	if nullSHA.Valid {
		value := nullSHA.String
		sha = &value
	}
	return version, deleted, sha, size
}

func (f *fixture) restart() {
	f.t.Helper()
	dsn := f.dsn
	logger := newDiscardLogger()
	st, err := store.Open(context.Background(), dsn, store.Options{ObjectRoot: f.objectDir, Logger: logger})
	if err != nil {
		f.t.Fatalf("reopen store: %v", err)
	}
	handler := apiNewHandler(st, f.clock)
	server := httptestNewServer(handler)
	f.store = st
	f.server = server
	f.t.Cleanup(server.Close)
	f.t.Cleanup(func() { _ = st.Close() })
}

func opRenamed(id, from string, fromBase int64, to string, base int64, content string) protocol.FileOperationRequest {
	size := int64(len(content))
	return protocol.FileOperationRequest{
		OperationID: id,
		Branch:      branchName,
		Lease:       lease("lease-A-17", 17),
		Operation: protocol.Operation{
			Type:            protocol.TypeRenamed,
			Path:            to,
			BaseVersion:     int64Ptr(base),
			FromPath:        from,
			FromBaseVersion: int64Ptr(fromBase),
			SHA256:          sha256Hex(content),
			Size:            &size,
		},
	}
}

func requireStatus(t *testing.T, got, want int, body []byte) {
	t.Helper()
	if got != want {
		t.Fatalf("status = %d, want %d; body=%s", got, want, body)
	}
}

func number(value any) int64 {
	switch typed := value.(type) {
	case float64:
		return int64(typed)
	case int64:
		return typed
	case int:
		return int64(typed)
	case json.Number:
		result, _ := typed.Int64()
		return result
	default:
		return 0
	}
}

func TestReplayDoesNotRequireLease(t *testing.T) {
	f := newFixture(t)
	f.upload(tokenA, contentV8)
	request := opUpdated("op-1", "p", 7, contentV8)
	status, success, _, body := f.submit(tokenA, request)
	requireStatus(t, status, http.StatusOK, body)
	if success.Replayed {
		t.Fatal("first commit replayed")
	}
	status, body = f.postJSON(tokenA, "/api/v1/workspaces/"+workspaceID+"/lease/release", protocol.LeaseRequest{LeaseID: "lease-A-17", FencingToken: 17})
	requireStatus(t, status, http.StatusOK, body)

	replayRequest := request
	replayRequest.Lease = nil
	status, replay, _, body := f.submit(tokenA, replayRequest)
	requireStatus(t, status, http.StatusOK, body)
	if !replay.Replayed || replay.Receipt.Seq != 41 {
		t.Fatalf("receipt replay after release = %+v", replay)
	}
	newRequest := opUpdated("op-after-release", "p", 8, contentV9)
	status, _, failure, body := f.submit(tokenA, newRequest)
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "lease_fenced" {
		t.Fatalf("new write code = %s", failure.Error.Code)
	}
	f.record("replay-without-lease", map[string]any{"replay": replay})
}

func TestConcurrentSameOperationID(t *testing.T) {
	f := newFixture(t)
	f.upload(tokenA, contentV8)
	request := opUpdated("op-1", "p", 7, contentV8)
	payload, err := json.Marshal(request)
	if err != nil {
		t.Fatalf("encode request: %v", err)
	}
	type result struct {
		status int
		body   []byte
		err    error
	}
	results := make([]result, 2)
	var wait sync.WaitGroup
	for index := range results {
		wait.Add(1)
		go func(slot int) {
			defer wait.Done()
			httpRequest, err := http.NewRequest(http.MethodPost, f.url("/api/v1/workspaces/"+workspaceID+"/files/operations"), strings.NewReader(string(payload)))
			if err != nil {
				results[slot] = result{err: err}
				return
			}
			httpRequest.Header.Set("Authorization", "Bearer "+tokenA)
			httpRequest.Header.Set("Content-Type", "application/json")
			response, err := f.client.Do(httpRequest)
			if err != nil {
				results[slot] = result{err: err}
				return
			}
			defer response.Body.Close()
			body, readErr := io.ReadAll(response.Body)
			results[slot] = result{status: response.StatusCode, body: body, err: readErr}
		}(index)
	}
	wait.Wait()
	var responses []protocol.FileOperationResponse
	for index, item := range results {
		if item.err != nil {
			t.Fatalf("concurrent request %d: %v", index, item.err)
		}
		requireStatus(t, item.status, http.StatusOK, item.body)
		var decoded protocol.FileOperationResponse
		if err := json.Unmarshal(item.body, &decoded); err != nil {
			t.Fatalf("decode concurrent response: %v", err)
		}
		responses = append(responses, decoded)
	}
	replayed := 0
	for _, response := range responses {
		if response.Receipt.Seq != 41 {
			t.Fatalf("concurrent seq = %d", response.Receipt.Seq)
		}
		if response.Replayed {
			replayed++
		}
	}
	if replayed != 1 {
		t.Fatalf("replayed count = %d; responses = %+v", replayed, responses)
	}
	if count := f.eventCount(); count != 1 {
		t.Fatalf("event count = %d", count)
	}
	f.record("concurrent-same-operation-id", map[string]any{"responses": responses})
}

func TestObjectMissingAndLeaseRequiredDoNotBind(t *testing.T) {
	f := newFixture(t)
	status, _, failure, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusConflict, body)
	if failure.Error.Code != "object_missing" {
		t.Fatalf("missing object code = %s", failure.Error.Code)
	}
	if head := f.head(); head != 40 {
		t.Fatalf("head after object_missing = %d", head)
	}
	f.upload(tokenA, contentV8)
	status, success, _, body := f.submit(tokenA, opUpdated("op-1", "p", 7, contentV8))
	requireStatus(t, status, http.StatusOK, body)
	if success.Receipt.Seq != 41 {
		t.Fatalf("retry seq = %d", success.Receipt.Seq)
	}

	f.upload(tokenA, contentV9)
	noLease := opUpdated("op-no-lease", "p", 8, contentV9)
	noLease.Lease = nil
	status, _, failure, body = f.submit(tokenA, noLease)
	requireStatus(t, status, http.StatusForbidden, body)
	if failure.Error.Code != "lease_required" {
		t.Fatalf("lease required code = %s", failure.Error.Code)
	}
	if head := f.head(); head != 41 {
		t.Fatalf("head after lease_required = %d", head)
	}
	f.record("object-missing-lease-required", map[string]any{"receipt": success.Receipt})
}
