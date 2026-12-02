package integration

import (
	"encoding/json"
	"net/http"
	"net/url"
	"strings"
	"testing"
	"time"

	"lanxi/server/internal/protocol"
)

const approvalPath = "/api/v1/workspaces/" + workspaceID + "/approvals"

func approvalDecisionPath(requestID, decisionID string) string {
	return approvalPath + "/" + url.PathEscape(requestID) + "/decision/" + url.PathEscape(decisionID)
}

func (f *fixture) registerApproval(token string, request protocol.ApprovalRequestCreate) (int, protocol.ApprovalRequestRecord, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.postJSON(token, approvalPath, request)
	var success protocol.ApprovalRequestRecord
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode approval request: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode approval request error: %v\n%s", err, body)
		}
	}
	return status, success, failure
}

func (f *fixture) decideApproval(token, requestID string, request protocol.ApprovalDecisionRequest) (int, protocol.ApprovalDecisionRecord, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.postJSON(token, approvalPath+"/"+url.PathEscape(requestID)+"/decision", request)
	var success protocol.ApprovalDecisionRecord
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode approval decision: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode approval decision error: %v\n%s", err, body)
		}
	}
	return status, success, failure
}

func (f *fixture) reportApproval(token, requestID, decisionID string, request protocol.ApprovalExecutionRequest) (int, protocol.ApprovalDecisionRecord, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.postJSON(token, approvalDecisionPath(requestID, decisionID)+"/receipt", request)
	var success protocol.ApprovalDecisionRecord
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode approval receipt: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode approval receipt error: %v\n%s", err, body)
		}
	}
	return status, success, failure
}

func (f *fixture) approvalDecisionQuery(token, requestID, decisionID string) (int, protocol.ApprovalDecisionRecord, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.get(token, approvalDecisionPath(requestID, decisionID))
	var success protocol.ApprovalDecisionRecord
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode approval decision query: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode approval decision query error: %v\n%s", err, body)
		}
	}
	return status, success, failure
}

func approvalRequest(requestID, threadID, sourceDeviceID string, expiresAt int64) protocol.ApprovalRequestCreate {
	return protocol.ApprovalRequestCreate{
		RequestID:      requestID,
		ThreadID:       threadID,
		SourceDeviceID: sourceDeviceID,
		ExpiresAt:      expiresAt,
	}
}

func approvalDecision(decisionID, sourceDeviceID, threadID string, token int64, decision string) protocol.ApprovalDecisionRequest {
	return protocol.ApprovalDecisionRequest{
		DecisionID:     decisionID,
		SourceDeviceID: sourceDeviceID,
		ThreadID:       threadID,
		FencingToken:   token,
		Decision:       decision,
	}
}

func TestApprovalDecisionIdempotencyAndBinding(t *testing.T) {
	f := newFixture(t)
	responses := map[string]any{}

	request := approvalRequest("AP-1", "T2", "device_A", t0Unix+600)
	status, created, failure := f.registerApproval(tokenA, request)
	requireStatus(t, status, http.StatusOK, nil)
	responses["register"] = created
	if created.Status != "pending" || created.Replayed || created.CreatedAt != t0Unix {
		t.Fatalf("unexpected approval request: %+v", created)
	}

	status, replayed, failure := f.registerApproval(tokenA, request)
	requireStatus(t, status, http.StatusOK, nil)
	responses["register_replay"] = replayed
	if !replayed.Replayed || replayed.CreatedAt != created.CreatedAt {
		t.Fatalf("approval request replay: %+v", replayed)
	}

	changed := request
	changed.ExpiresAt = t0Unix + 700
	status, _, failure = f.registerApproval(tokenA, changed)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "approval_request_conflict" {
		t.Fatalf("approval request conflict: %+v", failure)
	}
	responses["register_conflict"] = failure

	impostor := request
	impostor.RequestID = "AP-2"
	impostor.SourceDeviceID = "device_A"
	status, _, failure = f.registerApproval(tokenB, impostor)
	requireStatus(t, status, http.StatusForbidden, nil)
	if failure.Error.Code != "approval_not_source" {
		t.Fatalf("impostor register: %+v", failure)
	}
	responses["register_impostor"] = failure

	wrongThread := approvalDecision("d-wrong-thread", "device_A", "T9", 17, protocol.ApprovalDecisionAcceptOnce)
	status, _, failure = f.decideApproval(tokenA, "AP-1", wrongThread)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "approval_request_mismatch" {
		t.Fatalf("wrong thread: %+v", failure)
	}
	responses["wrong_thread"] = failure

	wrongToken := approvalDecision("d-wrong-token", "device_A", "T2", 16, protocol.ApprovalDecisionAcceptOnce)
	status, _, failure = f.decideApproval(tokenA, "AP-1", wrongToken)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "stale_fencing_token" {
		t.Fatalf("wrong token: %+v", failure)
	}
	responses["wrong_token"] = failure

	impostorDecision := approvalDecision("d-impostor", "device_B", "T2", 17, protocol.ApprovalDecisionDeny)
	status, _, failure = f.decideApproval(tokenB, "AP-1", impostorDecision)
	requireStatus(t, status, http.StatusForbidden, nil)
	if failure.Error.Code != "approval_not_source" {
		t.Fatalf("impostor decision: %+v", failure)
	}
	responses["impostor_decision"] = failure

	decision := approvalDecision("d1", "device_A", "T2", 17, protocol.ApprovalDecisionAcceptOnce)
	status, accepted, failure := f.decideApproval(tokenA, "AP-1", decision)
	requireStatus(t, status, http.StatusOK, nil)
	responses["decision"] = accepted
	if accepted.Decision != protocol.ApprovalDecisionAcceptOnce ||
		accepted.Execution != protocol.ApprovalExecutionPending ||
		accepted.FencingToken != 17 || accepted.ExpiresAt != t0Unix+600 ||
		accepted.DecidedAt != t0Unix || accepted.Replayed {
		t.Fatalf("unexpected decision: %+v", accepted)
	}

	status, replayDecision, failure := f.decideApproval(tokenA, "AP-1", decision)
	requireStatus(t, status, http.StatusOK, nil)
	responses["decision_replay"] = replayDecision
	if !replayDecision.Replayed || replayDecision.DecidedAt != accepted.DecidedAt {
		t.Fatalf("decision replay: %+v", replayDecision)
	}

	changedDecision := decision
	changedDecision.Decision = protocol.ApprovalDecisionDeny
	status, _, failure = f.decideApproval(tokenA, "AP-1", changedDecision)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "decision_conflict" {
		t.Fatalf("changed decision: %+v", failure)
	}
	responses["decision_conflict"] = failure

	otherDecision := approvalDecision("d2", "device_A", "T2", 17, protocol.ApprovalDecisionAcceptOnce)
	status, _, failure = f.decideApproval(tokenA, "AP-1", otherDecision)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "approval_already_decided" {
		t.Fatalf("second decision id: %+v", failure)
	}
	responses["already_decided"] = failure

	status, queried, failure := f.approvalDecisionQuery(tokenA, "AP-1", "d1")
	requireStatus(t, status, http.StatusOK, nil)
	responses["query"] = queried
	if queried.Decision != protocol.ApprovalDecisionAcceptOnce || queried.Execution != protocol.ApprovalExecutionPending {
		t.Fatalf("unexpected decision query: %+v", queried)
	}

	status, _, failure = f.approvalDecisionQuery(tokenA, "AP-1", "missing")
	requireStatus(t, status, http.StatusNotFound, nil)
	if failure.Error.Code != "decision_not_found" {
		t.Fatalf("missing decision: %+v", failure)
	}
	responses["missing_decision"] = failure

	status, _, failure = f.approvalDecisionQuery(tokenA, "missing", "d1")
	requireStatus(t, status, http.StatusNotFound, nil)
	if failure.Error.Code != "approval_not_found" {
		t.Fatalf("missing approval: %+v", failure)
	}
	responses["missing_approval"] = failure

	f.record("approval-decisions", map[string]any{"responses": responses})
}

func TestApprovalExecutionUnknownAndTerminal(t *testing.T) {
	f := newFixture(t)
	responses := map[string]any{}

	status, _, failure := f.registerApproval(tokenA, approvalRequest("AP-1", "T2", "device_A", t0Unix+600))
	requireStatus(t, status, http.StatusOK, nil)
	status, decision, failure := f.decideApproval(tokenA, "AP-1",
		approvalDecision("d1", "device_A", "T2", 17, protocol.ApprovalDecisionDeny))
	requireStatus(t, status, http.StatusOK, nil)
	responses["decision"] = decision

	unknown := protocol.ApprovalExecutionRequest{SourceDeviceID: "device_A", Execution: protocol.ApprovalExecutionUnknown}
	status, reported, failure := f.reportApproval(tokenA, "AP-1", "d1", unknown)
	requireStatus(t, status, http.StatusOK, nil)
	responses["unknown"] = reported
	if reported.Execution != protocol.ApprovalExecutionUnknown || reported.ReportedAt == nil {
		t.Fatalf("unexpected unknown receipt: %+v", reported)
	}

	executedWithoutNative := protocol.ApprovalExecutionRequest{SourceDeviceID: "device_A", Execution: protocol.ApprovalExecutionExecuted}
	status, _, failure = f.reportApproval(tokenA, "AP-1", "d1", executedWithoutNative)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "native_verification_required" {
		t.Fatalf("unknown to executed without native verification: %+v", failure)
	}
	responses["native_required"] = failure

	executed := executedWithoutNative
	executed.NativeVerified = true
	status, resolved, failure := f.reportApproval(tokenA, "AP-1", "d1", executed)
	requireStatus(t, status, http.StatusOK, nil)
	responses["executed"] = resolved
	if resolved.Execution != protocol.ApprovalExecutionExecuted || !resolved.NativeVerified {
		t.Fatalf("unexpected executed receipt: %+v", resolved)
	}

	rejected := protocol.ApprovalExecutionRequest{SourceDeviceID: "device_A", Execution: protocol.ApprovalExecutionRejected, NativeVerified: true}
	status, _, failure = f.reportApproval(tokenA, "AP-1", "d1", rejected)
	requireStatus(t, status, http.StatusConflict, nil)
	if failure.Error.Code != "decision_execution_conflict" {
		t.Fatalf("executed to rejected: %+v", failure)
	}
	responses["terminal_conflict"] = failure

	status, replay, failure := f.reportApproval(tokenA, "AP-1", "d1", executed)
	requireStatus(t, status, http.StatusOK, nil)
	responses["executed_replay"] = replay
	if !replay.Replayed || replay.Execution != protocol.ApprovalExecutionExecuted {
		t.Fatalf("execution replay: %+v", replay)
	}

	impostor := protocol.ApprovalExecutionRequest{SourceDeviceID: "device_B", Execution: protocol.ApprovalExecutionExecuted}
	status, _, failure = f.reportApproval(tokenB, "AP-1", "d1", impostor)
	requireStatus(t, status, http.StatusForbidden, nil)
	if failure.Error.Code != "approval_not_source" {
		t.Fatalf("impostor receipt: %+v", failure)
	}
	responses["impostor_receipt"] = failure

	status, queried, failure := f.approvalDecisionQuery(tokenA, "AP-1", "d1")
	requireStatus(t, status, http.StatusOK, nil)
	responses["query"] = queried
	if queried.Execution != protocol.ApprovalExecutionExecuted {
		t.Fatalf("unexpected query: %+v", queried)
	}

	// A direct pending -> executed report is valid without an unknown stage.
	status, _, failure = f.registerApproval(tokenA, approvalRequest("AP-2", "T3", "device_A", t0Unix+600))
	requireStatus(t, status, http.StatusOK, nil)
	status, _, failure = f.decideApproval(tokenA, "AP-2",
		approvalDecision("d2", "device_A", "T3", 17, protocol.ApprovalDecisionAcceptOnce))
	requireStatus(t, status, http.StatusOK, nil)
	status, direct, failure := f.reportApproval(tokenA, "AP-2", "d2", executedWithoutNative)
	requireStatus(t, status, http.StatusOK, nil)
	responses["direct_executed"] = direct
	if direct.Execution != protocol.ApprovalExecutionExecuted {
		t.Fatalf("direct execution: %+v", direct)
	}

	f.record("approval-execution", map[string]any{"responses": responses})
}

func TestApprovalExpiryAndReceiptSurvival(t *testing.T) {
	f := newFixture(t)
	responses := map[string]any{}

	status, _, failure := f.registerApproval(tokenA, approvalRequest("AP-1", "T2", "device_A", t0Unix+10))
	requireStatus(t, status, http.StatusOK, nil)
	f.clock.Advance(11 * time.Second)
	status, _, failure = f.decideApproval(tokenA, "AP-1",
		approvalDecision("d1", "device_A", "T2", 17, protocol.ApprovalDecisionAcceptOnce))
	requireStatus(t, status, http.StatusGone, nil)
	if failure.Error.Code != "approval_expired" {
		t.Fatalf("expired decision: %+v", failure)
	}
	responses["expired_decision"] = failure
	var decisionCount int
	if err := f.store.DB().QueryRow(`SELECT count(*) FROM approval_decisions WHERE workspace_id = $1`, workspaceID).Scan(&decisionCount); err != nil {
		t.Fatalf("count decisions: %v", err)
	}
	if decisionCount != 0 {
		t.Fatalf("expired decision persisted %d rows", decisionCount)
	}
	if status, _, failure := f.approvalDecisionQuery(tokenA, "AP-1", "d1"); status != http.StatusNotFound || failure.Error.Code != "decision_not_found" {
		t.Fatalf("expired decision query: status %d, failure %+v", status, failure)
	}

	now := f.clock.Now().Unix()
	status, _, failure = f.registerApproval(tokenA, approvalRequest("AP-2", "T2", "device_A", now+600))
	requireStatus(t, status, http.StatusOK, nil)
	status, _, failure = f.decideApproval(tokenA, "AP-2",
		approvalDecision("d2", "device_A", "T2", 17, protocol.ApprovalDecisionAcceptOnce))
	requireStatus(t, status, http.StatusOK, nil)
	f.clock.Advance(700 * time.Second)
	status, reported, failure := f.reportApproval(tokenA, "AP-2", "d2",
		protocol.ApprovalExecutionRequest{SourceDeviceID: "device_A", Execution: protocol.ApprovalExecutionExecuted})
	requireStatus(t, status, http.StatusOK, nil)
	responses["receipt_after_expiry"] = reported
	if reported.Execution != protocol.ApprovalExecutionExecuted {
		t.Fatalf("receipt after expiry: %+v", reported)
	}
	status, queried, failure := f.approvalDecisionQuery(tokenA, "AP-2", "d2")
	requireStatus(t, status, http.StatusOK, nil)
	if queried.Execution != protocol.ApprovalExecutionExecuted {
		t.Fatalf("query after expiry: %+v", queried)
	}

	f.record("approval-expiry", map[string]any{"responses": responses})
}

func TestApprovalBlocksHandoffInventory(t *testing.T) {
	f := newFixture(t)
	responses := map[string]any{}

	status, _, _ := f.registerApproval(tokenA, approvalRequest("AP-1", "T2", "device_A", t0Unix+600))
	requireStatus(t, status, http.StatusOK, nil)

	begin := newHandoffRequest(t, "h1", "h1-begin", protocol.HandoffActionBegin,
		protocol.HandoffStateActive, 17, protocol.HandoffBeginPayload{
			TargetDeviceID: "device_B",
			Branch:         branchName,
			BaseCommit:     strings.Repeat("6", 40),
		})
	status, receipt, _, body := f.handoff(tokenA, begin)
	requireStatus(t, status, http.StatusOK, body)
	responses["begin"] = receipt

	// The client omits the pending approval ID and all blockers; the server
	// still derives approval_unknown from the persisted request.
	inventory := emptyHandoffInventory()
	inventoryRequest := newHandoffRequest(t, "h1", "h1-inventory-pending", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, _, body = f.handoff(tokenA, inventoryRequest)
	requireStatus(t, status, http.StatusOK, body)
	responses["pending_inventory"] = receipt
	if receipt.State != protocol.HandoffStateQuiescing || len(receipt.Blockers) != 1 ||
		receipt.Blockers[0].Kind != protocol.HandoffBlockerApprovalUnknown || receipt.Blockers[0].ID != "AP-1" {
		t.Fatalf("pending approval did not block handoff: %+v", receipt)
	}

	status, decision, _ := f.decideApproval(tokenA, "AP-1",
		approvalDecision("d1", "device_A", "T2", 17, protocol.ApprovalDecisionAcceptOnce))
	requireStatus(t, status, http.StatusOK, nil)
	responses["decision"] = decision

	// A decision without a terminal execution receipt still blocks.
	secondInventory := newHandoffRequest(t, "h1", "h1-inventory-decided", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, _, body = f.handoff(tokenA, secondInventory)
	requireStatus(t, status, http.StatusOK, body)
	responses["decided_inventory"] = receipt
	if receipt.State != protocol.HandoffStateQuiescing || len(receipt.Blockers) != 1 {
		t.Fatalf("pending execution did not block handoff: %+v", receipt)
	}

	status, reported, _ := f.reportApproval(tokenA, "AP-1", "d1",
		protocol.ApprovalExecutionRequest{SourceDeviceID: "device_A", Execution: protocol.ApprovalExecutionExecuted})
	requireStatus(t, status, http.StatusOK, nil)
	responses["receipt"] = reported

	thirdInventory := newHandoffRequest(t, "h1", "h1-inventory-resolved", protocol.HandoffActionInventory,
		protocol.HandoffStateQuiescing, 17, inventory)
	status, receipt, _, body = f.handoff(tokenA, thirdInventory)
	requireStatus(t, status, http.StatusOK, body)
	responses["resolved_inventory"] = receipt
	if receipt.State != protocol.HandoffStateSyncing || len(receipt.Blockers) != 0 {
		t.Fatalf("resolved approval still blocked handoff: %+v", receipt)
	}

	f.record("approval-blocks-handoff", map[string]any{"responses": responses})
}
