package integration

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"sort"
	"strconv"
	"sync"
	"testing"
	"time"

	"lanxi/server/internal/api"
	"lanxi/server/internal/protocol"
	"lanxi/server/internal/store"
)

const conversationEndpoint = "/api/v1/conversations"

func conversationEventRequest(threadID, sourceEventID, itemID, content string) protocol.ConversationEventRequest {
	return protocol.ConversationEventRequest{
		WorkspaceID:   workspaceID,
		ThreadID:      threadID,
		SourceEventID: sourceEventID,
		TurnID:        "turn-1",
		ItemID:        itemID,
		Kind:          protocol.ConversationKindMessage,
		Role:          "user",
		Content:       content,
		Status:        "confirmed",
		Timestamp:     t0Unix,
	}
}

func conversationDeletionRequest(deletionID, targetThreadID, targetItemID, summaryContent string) protocol.ConversationDeletionRequest {
	return protocol.ConversationDeletionRequest{
		WorkspaceID:    workspaceID,
		DeletionID:     deletionID,
		SummarySHA256:  sha256Hex(summaryContent),
		TargetThreadID: targetThreadID,
		TargetItemID:   targetItemID,
	}
}

func decodeSuccessOrFailure[T any](t *testing.T, status int, body []byte) (T, protocol.ErrorEnvelope) {
	t.Helper()
	var success T
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			t.Fatalf("decode success response: %v\n%s", err, body)
		}
		return success, failure
	}
	if err := json.Unmarshal(body, &failure); err != nil {
		t.Fatalf("decode error response: %v\n%s", err, body)
	}
	return success, failure
}

func (f *fixture) appendConversationEvent(token string, request protocol.ConversationEventRequest) (int, protocol.ConversationEventResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.postJSON(token, conversationEndpoint+"/events", request)
	success, failure := decodeSuccessOrFailure[protocol.ConversationEventResponse](f.t, status, body)
	return status, success, failure
}

func (f *fixture) conversationList(token string) (int, protocol.ConversationListResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.get(token, conversationEndpoint+"?workspace_id="+url.QueryEscape(workspaceID))
	success, failure := decodeSuccessOrFailure[protocol.ConversationListResponse](f.t, status, body)
	return status, success, failure
}

func (f *fixture) conversationDetail(token, threadID string) (int, protocol.ConversationSummary, protocol.ErrorEnvelope) {
	f.t.Helper()
	path := conversationEndpoint + "/" + url.PathEscape(threadID) + "?workspace_id=" + url.QueryEscape(workspaceID)
	status, body := f.get(token, path)
	success, failure := decodeSuccessOrFailure[protocol.ConversationSummary](f.t, status, body)
	return status, success, failure
}

func (f *fixture) conversationEvents(token, threadID string, afterSeq int64, limit int) (int, protocol.ConversationEventsResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	path := conversationEndpoint + "/" + url.PathEscape(threadID) + "/events?workspace_id=" +
		url.QueryEscape(workspaceID) + "&after_seq=" + url.QueryEscape(intToString(afterSeq)) +
		"&limit=" + url.QueryEscape(intToString(int64(limit)))
	status, body := f.get(token, path)
	success, failure := decodeSuccessOrFailure[protocol.ConversationEventsResponse](f.t, status, body)
	return status, success, failure
}

func (f *fixture) deleteConversation(token, threadID string, request protocol.ConversationDeletionRequest) (int, protocol.ConversationDeletionResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	path := conversationEndpoint + "/" + url.PathEscape(threadID) + "/deletions"
	status, body := f.postJSON(token, path, request)
	success, failure := decodeSuccessOrFailure[protocol.ConversationDeletionResponse](f.t, status, body)
	return status, success, failure
}

func (f *fixture) ackConversationDeletion(token, threadID, deletionID string) (int, protocol.DeletionAckResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	path := conversationEndpoint + "/" + url.PathEscape(threadID) + "/deletions/" +
		url.PathEscape(deletionID) + "/ack"
	status, body := f.postJSON(token, path, protocol.DeletionAckRequest{WorkspaceID: workspaceID})
	success, failure := decodeSuccessOrFailure[protocol.DeletionAckResponse](f.t, status, body)
	return status, success, failure
}

func (f *fixture) conversationDeletionProgress(token, threadID, deletionID string) (int, protocol.DeletionProgressResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	path := conversationEndpoint + "/" + url.PathEscape(threadID) + "/deletions/" +
		url.PathEscape(deletionID) + "?workspace_id=" + url.QueryEscape(workspaceID)
	status, body := f.get(token, path)
	success, failure := decodeSuccessOrFailure[protocol.DeletionProgressResponse](f.t, status, body)
	return status, success, failure
}

func intToString(value int64) string {
	return strconv.FormatInt(value, 10)
}

func conversationCount(t *testing.T, f *fixture, query string, args ...any) int {
	t.Helper()
	var count int
	if err := f.store.DB().QueryRowContext(context.Background(), query, args...).Scan(&count); err != nil {
		t.Fatalf("count query failed: %v\n%s", err, query)
	}
	return count
}

func TestConversationEventDedupSequence(t *testing.T) {
	f := newFixture(t)

	first := conversationEventRequest("t1", "src-1", "item-1", "first message")
	status, created, failure := f.appendConversationEvent(tokenA, first)
	if status != http.StatusOK {
		t.Fatalf("first event: status %d, failure %+v", status, failure)
	}
	if created.Replayed || created.Event.Seq != 1 || created.Event.DeviceID != "device_A" {
		t.Fatalf("unexpected first receipt: %+v", created)
	}
	if created.Event.ContentSHA256 != sha256Hex(first.Content) {
		t.Fatalf("content hash mismatch: %s", created.Event.ContentSHA256)
	}

	status, replayed, failure := f.appendConversationEvent(tokenA, first)
	if status != http.StatusOK {
		t.Fatalf("replay: status %d, failure %+v", status, failure)
	}
	if !replayed.Replayed || replayed.Event.EventID != created.Event.EventID || replayed.Event.Seq != 1 {
		t.Fatalf("replay did not return the original receipt: %+v", replayed)
	}

	conflicting := first
	conflicting.Content = "different payload"
	status, _, failure = f.appendConversationEvent(tokenA, conflicting)
	if status != http.StatusConflict || failure.Error.Code != "event_id_conflict" {
		t.Fatalf("conflicting replay: status %d, failure %+v", status, failure)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID); count != 1 {
		t.Fatalf("conflicting replay stored extra events: %d", count)
	}

	second := conversationEventRequest("t1", "src-2", "item-2", "tool result")
	second.Kind = protocol.ConversationKindToolResult
	second.Role = "tool"
	status, toolResult, failure := f.appendConversationEvent(tokenA, second)
	if status != http.StatusOK || toolResult.Event.Seq != 2 {
		t.Fatalf("second event: status %d, response %+v, failure %+v", status, toolResult, failure)
	}

	// Dedup is scoped by source device, so device B may reuse the same source
	// event ID in the same thread.
	fromB := conversationEventRequest("t1", "src-1", "item-1", "same source id from B")
	status, bEvent, failure := f.appendConversationEvent(tokenB, fromB)
	if status != http.StatusOK || bEvent.Event.Seq != 3 || bEvent.Replayed {
		t.Fatalf("device B event: status %d, response %+v, failure %+v", status, bEvent, failure)
	}

	// Sequences are per thread and begin at 1.
	other := conversationEventRequest("t2", "src-1", "item-1", "other thread")
	status, t2Event, failure := f.appendConversationEvent(tokenA, other)
	if status != http.StatusOK || t2Event.Event.Seq != 1 {
		t.Fatalf("other thread event: status %d, response %+v, failure %+v", status, t2Event, failure)
	}

	status, list, failure := f.conversationList(tokenB)
	if status != http.StatusOK {
		t.Fatalf("list: status %d, failure %+v", status, failure)
	}
	if len(list.Tombstones) != 0 {
		t.Fatalf("unexpected tombstones: %+v", list.Tombstones)
	}
	heads := map[string]int64{}
	for _, conversation := range list.Conversations {
		heads[conversation.ThreadID] = conversation.HeadSeq
	}
	if heads["t1"] != 3 || heads["t2"] != 1 || len(heads) != 2 {
		t.Fatalf("unexpected conversation heads: %+v", heads)
	}

	status, detail, failure := f.conversationDetail(tokenB, "t1")
	if status != http.StatusOK || detail.HeadSeq != 3 {
		t.Fatalf("detail: status %d, detail %+v, failure %+v", status, detail, failure)
	}

	status, page, failure := f.conversationEvents(tokenB, "t1", 0, 2)
	if status != http.StatusOK || !page.HasMore || page.HeadSeq != 3 || len(page.Events) != 2 {
		t.Fatalf("first page: status %d, page %+v, failure %+v", status, page, failure)
	}
	if page.Events[0].Seq != 1 || page.Events[1].Seq != 2 {
		t.Fatalf("events not ascending: %+v", page.Events)
	}
	status, page, failure = f.conversationEvents(tokenB, "t1", 2, 2)
	if status != http.StatusOK || page.HasMore || len(page.Events) != 1 || page.Events[0].Seq != 3 {
		t.Fatalf("second page: status %d, page %+v, failure %+v", status, page, failure)
	}
	status, _, failure = f.conversationEvents(tokenB, "t1", 99, 2)
	if status != http.StatusBadRequest {
		t.Fatalf("ahead cursor: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.conversationDetail(tokenB, "missing")
	if status != http.StatusNotFound || failure.Error.Code != "thread_not_found" {
		t.Fatalf("missing detail: status %d, failure %+v", status, failure)
	}

	f.record("p2-event-dedup-sequence", map[string]any{
		"first":      created,
		"replay":     replayed,
		"tool":       toolResult,
		"other":      t2Event,
		"list":       list,
		"first_page": page,
	})
}

type rawResponse struct {
	index  int
	status int
	body   []byte
	err    error
}

func (f *fixture) rawPostTo(path, token string, payload []byte) (int, []byte, error) {
	request, err := http.NewRequest(http.MethodPost, f.url(path), bytes.NewReader(payload))
	if err != nil {
		return 0, nil, err
	}
	request.Header.Set("Authorization", "Bearer "+token)
	request.Header.Set("Content-Type", "application/json")
	response, err := f.client.Do(request)
	if err != nil {
		return 0, nil, err
	}
	defer response.Body.Close()
	body, err := io.ReadAll(response.Body)
	return response.StatusCode, body, err
}

func (f *fixture) rawConversationPost(token string, payload []byte) (int, []byte, error) {
	return f.rawPostTo(conversationEndpoint+"/events", token, payload)
}

func TestConversationEventConcurrency(t *testing.T) {
	f := newFixture(t)
	const writers = 24

	payloads := make([][]byte, writers)
	for index := 0; index < writers; index++ {
		request := conversationEventRequest("t-concurrent", "src-"+intToString(int64(index)), "item-"+intToString(int64(index)), "message "+intToString(int64(index)))
		body, err := json.Marshal(request)
		if err != nil {
			t.Fatalf("encode payload: %v", err)
		}
		payloads[index] = body
	}

	results := make(chan rawResponse, writers)
	var wait sync.WaitGroup
	for index := 0; index < writers; index++ {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			status, body, err := f.rawConversationPost(tokenA, payloads[index])
			results <- rawResponse{index: index, status: status, body: body, err: err}
		}(index)
	}
	wait.Wait()
	close(results)

	seqs := make([]int64, 0, writers)
	eventIDs := map[string]bool{}
	for result := range results {
		if result.err != nil {
			t.Fatalf("concurrent write %d failed: %v", result.index, result.err)
		}
		if result.status != http.StatusOK {
			t.Fatalf("concurrent write %d status %d: %s", result.index, result.status, result.body)
		}
		var response protocol.ConversationEventResponse
		if err := json.Unmarshal(result.body, &response); err != nil {
			t.Fatalf("decode concurrent receipt: %v", err)
		}
		if response.Replayed {
			t.Fatalf("distinct concurrent writes should not replay: %+v", response)
		}
		seqs = append(seqs, response.Event.Seq)
		eventIDs[response.Event.EventID] = true
	}
	sort.Slice(seqs, func(left, right int) bool { return seqs[left] < seqs[right] })
	for index, seq := range seqs {
		if seq != int64(index+1) {
			t.Fatalf("sequences are not continuous 1..%d: %v", writers, seqs)
		}
	}
	if len(eventIDs) != writers {
		t.Fatalf("expected %d distinct event IDs, got %d", writers, len(eventIDs))
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't-concurrent'`,
		workspaceID); count != writers {
		t.Fatalf("expected %d stored events, got %d", writers, count)
	}
	var head int64
	if err := f.store.DB().QueryRowContext(context.Background(),
		`SELECT head_seq FROM conversation_threads WHERE workspace_id = $1 AND thread_id = 't-concurrent'`,
		workspaceID).Scan(&head); err != nil {
		t.Fatalf("read concurrent head: %v", err)
	}
	if head != writers {
		t.Fatalf("head_seq = %d, want %d", head, writers)
	}

	// The same payload delivered concurrently commits once and replays for
	// every other caller.
	const duplicates = 8
	duplicatePayload, err := json.Marshal(conversationEventRequest("t-duplicate", "src-same", "item-same", "same payload"))
	if err != nil {
		t.Fatalf("encode duplicate payload: %v", err)
	}
	duplicateResults := make(chan rawResponse, duplicates)
	for index := 0; index < duplicates; index++ {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			status, body, err := f.rawConversationPost(tokenA, duplicatePayload)
			duplicateResults <- rawResponse{index: index, status: status, body: body, err: err}
		}(index)
	}
	wait.Wait()
	close(duplicateResults)
	committed := 0
	var duplicateSeq int64
	var duplicateEventID string
	for result := range duplicateResults {
		if result.err != nil || result.status != http.StatusOK {
			t.Fatalf("duplicate write %d: status %d err %v body %s", result.index, result.status, result.err, result.body)
		}
		var response protocol.ConversationEventResponse
		if err := json.Unmarshal(result.body, &response); err != nil {
			t.Fatalf("decode duplicate receipt: %v", err)
		}
		if !response.Replayed {
			committed++
		}
		if duplicateSeq == 0 {
			duplicateSeq = response.Event.Seq
			duplicateEventID = response.Event.EventID
		} else if response.Event.Seq != duplicateSeq || response.Event.EventID != duplicateEventID {
			t.Fatalf("duplicate receipts disagree: %+v", response)
		}
	}
	if committed != 1 {
		t.Fatalf("expected exactly one committed duplicate write, got %d", committed)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't-duplicate'`,
		workspaceID); count != 1 {
		t.Fatalf("duplicate payload stored %d events", count)
	}

	// Concurrent reuse of one source event ID with different payloads: one
	// commits and the rest receive 409.
	const conflicting = 8
	conflictPayloads := make([][]byte, conflicting)
	for index := 0; index < conflicting; index++ {
		body, err := json.Marshal(conversationEventRequest("t-conflict", "src-race", "item-race", "variant "+intToString(int64(index))))
		if err != nil {
			t.Fatalf("encode conflict payload: %v", err)
		}
		conflictPayloads[index] = body
	}
	conflictResults := make(chan rawResponse, conflicting)
	for index := 0; index < conflicting; index++ {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			status, body, err := f.rawConversationPost(tokenA, conflictPayloads[index])
			conflictResults <- rawResponse{index: index, status: status, body: body, err: err}
		}(index)
	}
	wait.Wait()
	close(conflictResults)
	successes := 0
	conflicts := 0
	for result := range conflictResults {
		if result.err != nil {
			t.Fatalf("conflicting write %d failed: %v", result.index, result.err)
		}
		switch result.status {
		case http.StatusOK:
			successes++
		case http.StatusConflict:
			var failure protocol.ErrorEnvelope
			if err := json.Unmarshal(result.body, &failure); err != nil {
				t.Fatalf("decode conflict: %v", err)
			}
			if failure.Error.Code != "event_id_conflict" {
				t.Fatalf("unexpected conflict code: %+v", failure)
			}
			conflicts++
		default:
			t.Fatalf("conflicting write %d status %d: %s", result.index, result.status, result.body)
		}
	}
	if successes != 1 || conflicts != conflicting-1 {
		t.Fatalf("expected one success and %d conflicts, got %d/%d", conflicting-1, successes, conflicts)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't-conflict'`,
		workspaceID); count != 1 {
		t.Fatalf("conflicting source ID stored %d events", count)
	}

	f.record("p2-event-concurrency", map[string]any{
		"writers":           writers,
		"sequences":         seqs,
		"duplicate_commits": committed,
		"conflict_success":  successes,
		"conflict_rejected": conflicts,
	})
}

func TestConversationDeletionTombstone(t *testing.T) {
	f := newFixture(t)

	sourceOne := conversationEventRequest("t1", "src-1", "item-1", "source secret body")
	sourceTwo := conversationEventRequest("t1", "src-2", "item-2", "tool output body")
	sourceTwo.Kind = protocol.ConversationKindToolResult
	sourceTwo.Role = "tool"
	summaryContent := "# summary\n\nmoved to t2\n"
	summary := conversationEventRequest("t2", "summary-src", "item-summary", summaryContent)

	for _, request := range []protocol.ConversationEventRequest{sourceOne, sourceTwo, summary} {
		status, response, failure := f.appendConversationEvent(tokenA, request)
		if status != http.StatusOK {
			t.Fatalf("seed event %s: status %d, response %+v, failure %+v", request.SourceEventID, status, response, failure)
		}
	}

	badSummary := conversationDeletionRequest("del-bad", "t2", "item-summary", "not the committed summary")
	status, _, failure := f.deleteConversation(tokenA, "t1", badSummary)
	if status != http.StatusConflict || failure.Error.Code != "summary_mismatch" {
		t.Fatalf("bad summary: status %d, failure %+v", status, failure)
	}
	if status, _, _ := f.conversationDetail(tokenA, "t1"); status != http.StatusOK {
		t.Fatalf("failed deletion changed source availability: status %d", status)
	}

	deletion := conversationDeletionRequest("del-1", "t2", "item-summary", summaryContent)
	status, deleted, failure := f.deleteConversation(tokenA, "t1", deletion)
	if status != http.StatusOK {
		t.Fatalf("deletion: status %d, failure %+v", status, failure)
	}
	if deleted.Replayed || deleted.Deletion.DeletionID != "del-1" || deleted.Deletion.ThreadID != "t1" {
		t.Fatalf("unexpected deletion receipt: %+v", deleted)
	}
	if deleted.Deletion.Seq != 3 {
		t.Fatalf("deletion seq = %d, want 3", deleted.Deletion.Seq)
	}
	if deleted.Deletion.SummarySHA256 != sha256Hex(summaryContent) ||
		deleted.Deletion.TargetThreadID != "t2" || deleted.Deletion.TargetItemID != "item-summary" {
		t.Fatalf("tombstone fields do not match the request: %+v", deleted.Deletion)
	}

	status, replayed, failure := f.deleteConversation(tokenA, "t1", deletion)
	if status != http.StatusOK || !replayed.Replayed || replayed.Deletion.Seq != deleted.Deletion.Seq {
		t.Fatalf("deletion replay: status %d, response %+v, failure %+v", status, replayed, failure)
	}

	changedSummary := deletion
	changedSummary.SummarySHA256 = sha256Hex("changed summary")
	status, _, failure = f.deleteConversation(tokenA, "t1", changedSummary)
	if status != http.StatusConflict || failure.Error.Code != "deletion_id_conflict" {
		t.Fatalf("changed summary retry: status %d, failure %+v", status, failure)
	}
	changedTarget := deletion
	changedTarget.TargetItemID = "another-item"
	status, _, failure = f.deleteConversation(tokenA, "t1", changedTarget)
	if status != http.StatusConflict || failure.Error.Code != "deletion_id_conflict" {
		t.Fatalf("changed target retry: status %d, failure %+v", status, failure)
	}
	otherDeletion := deletion
	otherDeletion.DeletionID = "del-2"
	status, _, failure = f.deleteConversation(tokenA, "t1", otherDeletion)
	if status != http.StatusConflict || failure.Error.Code != "thread_already_deleted" {
		t.Fatalf("different deletion ID: status %d, failure %+v", status, failure)
	}

	status, list, failure := f.conversationList(tokenB)
	if status != http.StatusOK {
		t.Fatalf("list after deletion: status %d, failure %+v", status, failure)
	}
	if len(list.Conversations) != 1 || list.Conversations[0].ThreadID != "t2" {
		t.Fatalf("deleted thread still listed: %+v", list.Conversations)
	}
	if len(list.Tombstones) != 1 {
		t.Fatalf("expected one tombstone, got %+v", list.Tombstones)
	}
	tombstone := list.Tombstones[0]
	if tombstone.ThreadID != "t1" || tombstone.DeletionID != "del-1" || tombstone.Seq != 3 ||
		tombstone.SummarySHA256 != sha256Hex(summaryContent) ||
		tombstone.TargetThreadID != "t2" || tombstone.TargetItemID != "item-summary" {
		t.Fatalf("unexpected tombstone: %+v", tombstone)
	}

	for name, call := range map[string]func() (int, protocol.ErrorEnvelope){
		"detail": func() (int, protocol.ErrorEnvelope) {
			status, _, failure := f.conversationDetail(tokenB, "t1")
			return status, failure
		},
		"events": func() (int, protocol.ErrorEnvelope) {
			status, _, failure := f.conversationEvents(tokenB, "t1", 0, 100)
			return status, failure
		},
	} {
		status, failure := call()
		if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
			t.Fatalf("%s after deletion: status %d, failure %+v", name, status, failure)
		}
		details, ok := failure.Error.Details["tombstone"].(map[string]any)
		if !ok || details["deletion_id"] != "del-1" {
			t.Fatalf("%s 410 missing tombstone details: %+v", name, failure.Error.Details)
		}
	}

	late := conversationEventRequest("t1", "late-1", "late-item", "late message")
	status, _, failure = f.appendConversationEvent(tokenB, late)
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("late event: status %d, failure %+v", status, failure)
	}
	// An exact replay of a pre-deletion event must not resurrect deleted
	// content either.
	status, _, failure = f.appendConversationEvent(tokenA, sourceOne)
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("deleted event replay: status %d, failure %+v", status, failure)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID); count != 0 {
		t.Fatalf("source events were not cleaned up: %d remain", count)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND content LIKE '%source secret%'`,
		workspaceID); count != 0 {
		t.Fatalf("attributable source content remains: %d", count)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't2'`,
		workspaceID); count != 1 {
		t.Fatalf("target summary event was removed: %d remain", count)
	}

	status, ack, failure := f.ackConversationDeletion(tokenB, "t1", "del-1")
	if status != http.StatusOK {
		t.Fatalf("device B ack: status %d, failure %+v", status, failure)
	}
	if ack.Replayed || ack.DeviceID != "device_B" || ack.MemberCount != 2 ||
		ack.AckedDeviceCount != 1 || len(ack.PendingDeviceIDs) != 1 || ack.PendingDeviceIDs[0] != "device_A" {
		t.Fatalf("unexpected device B ack: %+v", ack)
	}
	status, repeated, failure := f.ackConversationDeletion(tokenB, "t1", "del-1")
	if status != http.StatusOK || !repeated.Replayed || repeated.AckedAt != ack.AckedAt {
		t.Fatalf("idempotent ack: status %d, response %+v, failure %+v", status, repeated, failure)
	}

	status, progress, failure := f.conversationDeletionProgress(tokenA, "t1", "del-1")
	if status != http.StatusOK {
		t.Fatalf("progress: status %d, failure %+v", status, failure)
	}
	if progress.Deletion.DeletionID != "del-1" || progress.AckedDeviceCount != 1 ||
		len(progress.PendingDeviceIDs) != 1 || progress.PendingDeviceIDs[0] != "device_A" {
		t.Fatalf("unexpected progress: %+v", progress)
	}
	status, ackA, failure := f.ackConversationDeletion(tokenA, "t1", "del-1")
	if status != http.StatusOK || ackA.AckedDeviceCount != 2 || len(ackA.PendingDeviceIDs) != 0 {
		t.Fatalf("device A ack: status %d, response %+v, failure %+v", status, ackA, failure)
	}

	// The tombstone must survive removing all device receipts.
	if _, err := f.store.DB().ExecContext(context.Background(),
		`DELETE FROM conversation_deletion_acks WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID); err != nil {
		t.Fatalf("remove device receipts: %v", err)
	}
	status, progress, failure = f.conversationDeletionProgress(tokenA, "t1", "del-1")
	if status != http.StatusOK || progress.Deletion.DeletionID != "del-1" || progress.AckedDeviceCount != 0 {
		t.Fatalf("tombstone did not survive ack cleanup: status %d, response %+v, failure %+v", status, progress, failure)
	}

	status, _, failure = f.ackConversationDeletion(tokenA, "t1", "missing")
	if status != http.StatusNotFound || failure.Error.Code != "deletion_not_found" {
		t.Fatalf("missing deletion ack: status %d, failure %+v", status, failure)
	}

	sameThread := conversationDeletionRequest("del-3", "t1", "item-1", "anything")
	status, _, failure = f.deleteConversation(tokenB, "t1", sameThread)
	if status != http.StatusBadRequest {
		t.Fatalf("same source and target: status %d, failure %+v", status, failure)
	}

	// An existing source cannot be deleted when the target has no committed
	// event for the referenced item.
	if status, _, failure := f.appendConversationEvent(tokenA,
		conversationEventRequest("t5", "src-5", "item-5", "source five")); status != http.StatusOK {
		t.Fatalf("seed t5: status %d, failure %+v", status, failure)
	}
	missingSummary := conversationDeletionRequest("del-missing-summary", "t2", "item-missing", summaryContent)
	status, _, failure = f.deleteConversation(tokenA, "t5", missingSummary)
	if status != http.StatusConflict || failure.Error.Code != "summary_target_not_found" {
		t.Fatalf("missing summary target: status %d, failure %+v", status, failure)
	}

	// A deleted target cannot anchor a new summary.
	anchorContent := "anchor content for t3\n"
	if status, _, failure := f.appendConversationEvent(tokenA,
		conversationEventRequest("t3", "src-3", "anchor-item", anchorContent)); status != http.StatusOK {
		t.Fatalf("seed t3: status %d, failure %+v", status, failure)
	}
	secondSummaryContent := "# summary for t4\n"
	if status, _, failure := f.appendConversationEvent(tokenA,
		conversationEventRequest("t4", "src-4", "item-summary-4", secondSummaryContent)); status != http.StatusOK {
		t.Fatalf("seed t4: status %d, failure %+v", status, failure)
	}
	deleteT4 := conversationDeletionRequest("del-t4", "t3", "anchor-item", anchorContent)
	if status, _, failure := f.deleteConversation(tokenA, "t4", deleteT4); status != http.StatusOK {
		t.Fatalf("delete t4: status %d, failure %+v", status, failure)
	}
	deleteT3 := conversationDeletionRequest("del-t3", "t4", "item-summary-4", secondSummaryContent)
	status, _, failure = f.deleteConversation(tokenA, "t3", deleteT3)
	if status != http.StatusConflict || failure.Error.Code != "target_thread_deleted" {
		t.Fatalf("deleted target thread: status %d, failure %+v", status, failure)
	}

	f.record("p2-deletion-tombstone", map[string]any{
		"deletion": deleted,
		"list":     list,
		"ack_b":    ack,
		"progress": progress,
	})
}

func TestConversationDeletionLateEventConcurrency(t *testing.T) {
	f := newFixture(t)

	if status, _, failure := f.appendConversationEvent(tokenA,
		conversationEventRequest("t1", "seed-1", "item-seed", "seed")); status != http.StatusOK {
		t.Fatalf("seed source: status %d, failure %+v", status, failure)
	}
	summaryContent := "# summary concurrent\n"
	if status, _, failure := f.appendConversationEvent(tokenA,
		conversationEventRequest("t2", "summary-src", "item-summary", summaryContent)); status != http.StatusOK {
		t.Fatalf("seed summary: status %d, failure %+v", status, failure)
	}
	deletion := conversationDeletionRequest("del-race", "t2", "item-summary", summaryContent)

	const writers = 16
	payloads := make([][]byte, writers)
	for index := 0; index < writers; index++ {
		body, err := json.Marshal(conversationEventRequest("t1", "late-"+intToString(int64(index)), "late-item-"+intToString(int64(index)), "late "+intToString(int64(index))))
		if err != nil {
			t.Fatalf("encode late event: %v", err)
		}
		payloads[index] = body
	}
	deletionPayload, err := json.Marshal(deletion)
	if err != nil {
		t.Fatalf("encode deletion: %v", err)
	}

	type outcome struct {
		kind   string
		status int
		code   string
		err    error
	}
	outcomes := make(chan outcome, writers+1)
	var wait sync.WaitGroup
	wait.Add(1)
	go func() {
		defer wait.Done()
		status, body, err := f.rawPostTo(conversationEndpoint+"/t1/deletions", tokenA, deletionPayload)
		code := ""
		if status != http.StatusOK && err == nil {
			var failure protocol.ErrorEnvelope
			if json.Unmarshal(body, &failure) == nil {
				code = failure.Error.Code
			}
		}
		outcomes <- outcome{kind: "deletion", status: status, code: code, err: err}
	}()
	for index := 0; index < writers; index++ {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			status, body, err := f.rawConversationPost(tokenA, payloads[index])
			code := ""
			if status != http.StatusOK && err == nil {
				var failure protocol.ErrorEnvelope
				if json.Unmarshal(body, &failure) == nil {
					code = failure.Error.Code
				}
			}
			outcomes <- outcome{kind: "event", status: status, code: code, err: err}
		}(index)
	}
	wait.Wait()
	close(outcomes)

	successes := 0
	gone := 0
	deletionSeen := false
	for result := range outcomes {
		if result.err != nil {
			t.Fatalf("%s request failed: %v", result.kind, result.err)
		}
		if result.kind == "deletion" {
			if result.status != http.StatusOK {
				t.Fatalf("deletion lost the race unexpectedly: status %d code %s", result.status, result.code)
			}
			deletionSeen = true
			continue
		}
		switch result.status {
		case http.StatusOK:
			successes++
		case http.StatusGone:
			if result.code != "conversation_deleted" {
				t.Fatalf("late event returned the wrong 410 code: %s", result.code)
			}
			gone++
		default:
			t.Fatalf("late event returned status %d code %s", result.status, result.code)
		}
	}
	if !deletionSeen {
		t.Fatal("deletion did not commit")
	}
	if successes+gone != writers {
		t.Fatalf("event outcomes = %d success + %d gone, want %d", successes, gone, writers)
	}
	if count := conversationCount(t, f,
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID); count != 0 {
		t.Fatalf("deletion left %d source events", count)
	}
	status, list, failure := f.conversationList(tokenA)
	if status != http.StatusOK || len(list.Tombstones) != 1 || list.Tombstones[0].ThreadID != "t1" {
		t.Fatalf("tombstone missing after race: status %d, list %+v, failure %+v", status, list, failure)
	}
	late := conversationEventRequest("t1", "after-race", "after-item", "after race")
	if status, _, failure := f.appendConversationEvent(tokenA, late); status != http.StatusGone {
		t.Fatalf("late event after race: status %d, failure %+v", status, failure)
	}

	// Concurrent retries of the same deletion ID and payload must all replay
	// the single committed tombstone.
	const retries = 8
	retryResults := make(chan rawResponse, retries)
	for index := 0; index < retries; index++ {
		wait.Add(1)
		go func(index int) {
			defer wait.Done()
			status, body, err := f.rawPostTo(conversationEndpoint+"/t1/deletions", tokenA, deletionPayload)
			retryResults <- rawResponse{index: index, status: status, body: body, err: err}
		}(index)
	}
	wait.Wait()
	close(retryResults)
	var replaySeq int64
	for result := range retryResults {
		if result.err != nil || result.status != http.StatusOK {
			t.Fatalf("deletion retry %d: status %d err %v body %s", result.index, result.status, result.err, result.body)
		}
		var replayed protocol.ConversationDeletionResponse
		if err := json.Unmarshal(result.body, &replayed); err != nil {
			t.Fatalf("decode deletion retry: %v", err)
		}
		if !replayed.Replayed || replayed.DeletionID != "del-race" {
			t.Fatalf("deletion retry did not replay: %+v", replayed)
		}
		if replaySeq == 0 {
			replaySeq = replayed.Deletion.Seq
		} else if replayed.Deletion.Seq != replaySeq {
			t.Fatalf("deletion retries disagree on seq: %d vs %d", replayed.Deletion.Seq, replaySeq)
		}
	}
	if replaySeq != list.Tombstones[0].Seq {
		t.Fatalf("deletion retry seq %d does not match tombstone seq %d", replaySeq, list.Tombstones[0].Seq)
	}

	f.record("p2-deletion-late-event-concurrency", map[string]any{
		"writers":            writers,
		"events_committed":   successes,
		"events_gone":        gone,
		"idempotent_retries": retries,
		"retry_seq":          replaySeq,
		"list":               list,
	})
}

func restartConversationFixture(t *testing.T, f *fixture) {
	t.Helper()
	f.server.Close()
	if err := f.store.Close(); err != nil {
		t.Fatalf("close store for restart: %v", err)
	}
	st, err := store.Open(context.Background(), f.dsn, store.Options{
		ObjectRoot: f.objectDir,
		Logger:     newDiscardLogger(),
	})
	if err != nil {
		t.Fatalf("reopen store: %v", err)
	}
	t.Cleanup(func() { _ = st.Close() })
	server := httptest.NewServer(api.New(api.Options{
		Store:             st,
		Now:               f.clock.Now,
		SnapshotRetention: time.Hour,
		ManifestPageSize:  1000,
		Logger:            newDiscardLogger(),
	}).Handler())
	t.Cleanup(server.Close)
	f.store = st
	f.server = server
}

func TestConversationRestartPersistence(t *testing.T) {
	f := newFixture(t)

	source := conversationEventRequest("t1", "src-1", "item-1", "source before restart")
	summaryContent := "# summary before restart\n"
	summary := conversationEventRequest("t2", "summary-src", "item-summary", summaryContent)
	for _, request := range []protocol.ConversationEventRequest{source, summary} {
		if status, _, failure := f.appendConversationEvent(tokenA, request); status != http.StatusOK {
			t.Fatalf("seed %s: status %d, failure %+v", request.SourceEventID, status, failure)
		}
	}
	deletion := conversationDeletionRequest("del-restart", "t2", "item-summary", summaryContent)
	status, deleted, failure := f.deleteConversation(tokenA, "t1", deletion)
	if status != http.StatusOK {
		t.Fatalf("delete before restart: status %d, failure %+v", status, failure)
	}
	status, ack, failure := f.ackConversationDeletion(tokenB, "t1", "del-restart")
	if status != http.StatusOK {
		t.Fatalf("ack before restart: status %d, failure %+v", status, failure)
	}

	restartConversationFixture(t, f)

	status, list, failure := f.conversationList(tokenA)
	if status != http.StatusOK || len(list.Tombstones) != 1 ||
		list.Tombstones[0].DeletionID != "del-restart" || list.Tombstones[0].Seq != deleted.Deletion.Seq {
		t.Fatalf("tombstone after restart: status %d, list %+v, failure %+v", status, list, failure)
	}
	if len(list.Conversations) != 1 || list.Conversations[0].ThreadID != "t2" {
		t.Fatalf("active conversations after restart: %+v", list.Conversations)
	}

	// The committed deletion retry survives the restart and returns the
	// original tombstone.
	status, replayedDeletion, failure := f.deleteConversation(tokenA, "t1", deletion)
	if status != http.StatusOK || !replayedDeletion.Replayed ||
		replayedDeletion.Deletion.Seq != deleted.Deletion.Seq ||
		replayedDeletion.Deletion.DeletionID != "del-restart" {
		t.Fatalf("deletion replay after restart: status %d, response %+v, failure %+v", status, replayedDeletion, failure)
	}
	// An active thread event replay also returns its original receipt.
	status, replayedEvent, failure := f.appendConversationEvent(tokenA, summary)
	if status != http.StatusOK || !replayedEvent.Replayed || replayedEvent.Event.Seq != 1 {
		t.Fatalf("event replay after restart: status %d, response %+v, failure %+v", status, replayedEvent, failure)
	}

	status, _, failure = f.conversationDetail(tokenB, "t1")
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("detail after restart: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.conversationEvents(tokenB, "t1", 0, 100)
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("events after restart: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.appendConversationEvent(tokenA,
		conversationEventRequest("t1", "late-restart", "late-item", "late"))
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("late event after restart: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.appendConversationEvent(tokenA, source)
	if status != http.StatusGone || failure.Error.Code != "conversation_deleted" {
		t.Fatalf("deleted event replay after restart: status %d, failure %+v", status, failure)
	}

	status, reack, failure := f.ackConversationDeletion(tokenB, "t1", "del-restart")
	if status != http.StatusOK || !reack.Replayed || reack.AckedAt != ack.AckedAt {
		t.Fatalf("ack after restart: status %d, response %+v, failure %+v", status, reack, failure)
	}
	status, progress, failure := f.conversationDeletionProgress(tokenA, "t1", "del-restart")
	if status != http.StatusOK || progress.AckedDeviceCount != 1 ||
		len(progress.Acks) != 1 || progress.Acks[0].DeviceID != "device_B" {
		t.Fatalf("progress after restart: status %d, response %+v, failure %+v", status, progress, failure)
	}

	status, events, failure := f.conversationEvents(tokenA, "t2", 0, 100)
	if status != http.StatusOK || len(events.Events) != 1 {
		t.Fatalf("target after restart: status %d, events %+v, failure %+v", status, events, failure)
	}
	if events.Events[0].Content != summaryContent || events.Events[0].ContentSHA256 != sha256Hex(summaryContent) {
		t.Fatalf("target summary changed after restart: %+v", events.Events[0])
	}

	var eventCount, threadHead int64
	if err := f.store.DB().QueryRowContext(context.Background(),
		`SELECT count(*) FROM conversation_events WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID).Scan(&eventCount); err != nil {
		t.Fatalf("count source events after restart: %v", err)
	}
	if err := f.store.DB().QueryRowContext(context.Background(),
		`SELECT head_seq FROM conversation_threads WHERE workspace_id = $1 AND thread_id = 't1'`,
		workspaceID).Scan(&threadHead); err != nil {
		t.Fatalf("read source head after restart: %v", err)
	}
	if eventCount != 0 || threadHead != deleted.Deletion.Seq {
		t.Fatalf("restored source state: events=%d head=%d, want events=0 head=%d", eventCount, threadHead, deleted.Deletion.Seq)
	}

	f.record("p2-restart-persistence", map[string]any{
		"deletion":           deleted,
		"list":               list,
		"ack":                reack,
		"progress":           progress,
		"target_events":      events,
		"source_event_count": eventCount,
		"source_thread_head": threadHead,
	})
}

func TestConversationAuthAndValidation(t *testing.T) {
	f := newFixture(t)

	valid := conversationEventRequest("t-auth", "src-1", "item-1", "authorized")
	if status, _, failure := f.appendConversationEvent(tokenA, valid); status != http.StatusOK {
		t.Fatalf("seed authorized event: status %d, failure %+v", status, failure)
	}

	status, body, _ := f.do(http.MethodGet, conversationEndpoint, "", nil, "")
	if status != http.StatusBadRequest {
		t.Fatalf("list without workspace_id: status %d, body %s", status, body)
	}
	status, _, failure := f.conversationList("invalid-token")
	if status != http.StatusUnauthorized {
		t.Fatalf("invalid token: status %d, failure %+v", status, failure)
	}

	if err := f.store.CreateDevice(context.Background(), "tenant_default", "device_C", "token-C", f.clock.Now()); err != nil {
		t.Fatalf("create non-member device: %v", err)
	}
	status, _, failure = f.conversationList("token-C")
	if status != http.StatusForbidden {
		t.Fatalf("non-member list: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.appendConversationEvent("token-C", conversationEventRequest("t-auth", "src-c", "item-c", "no"))
	if status != http.StatusForbidden {
		t.Fatalf("non-member event: status %d, failure %+v", status, failure)
	}

	badKind := valid
	badKind.SourceEventID = "src-bad-kind"
	badKind.Kind = "raw_event"
	status, _, failure = f.appendConversationEvent(tokenA, badKind)
	if status != http.StatusBadRequest {
		t.Fatalf("bad kind: status %d, failure %+v", status, failure)
	}
	emptySource := valid
	emptySource.SourceEventID = ""
	status, _, failure = f.appendConversationEvent(tokenA, emptySource)
	if status != http.StatusBadRequest {
		t.Fatalf("empty source ID: status %d, failure %+v", status, failure)
	}
	negativeTime := valid
	negativeTime.SourceEventID = "src-negative-time"
	negativeTime.Timestamp = -1
	status, _, failure = f.appendConversationEvent(tokenA, negativeTime)
	if status != http.StatusBadRequest {
		t.Fatalf("negative timestamp: status %d, failure %+v", status, failure)
	}

	status, _, failure = f.conversationEvents(tokenA, "t-auth", 5, 100)
	if status != http.StatusBadRequest {
		t.Fatalf("ahead cursor: status %d, failure %+v", status, failure)
	}
	status, _, failure = f.conversationEvents(tokenA, "missing", 0, 100)
	if status != http.StatusNotFound || failure.Error.Code != "thread_not_found" {
		t.Fatalf("missing thread events: status %d, failure %+v", status, failure)
	}

	badDeletion := conversationDeletionRequest("del-x", "t-auth", "item-1", "anything")
	status, _, failure = f.deleteConversation(tokenA, "t-auth", badDeletion)
	if status != http.StatusBadRequest {
		t.Fatalf("same source/target deletion: status %d, failure %+v", status, failure)
	}
	invalidHash := badDeletion
	invalidHash.TargetThreadID = "t-other"
	invalidHash.SummarySHA256 = "xyz"
	status, _, failure = f.deleteConversation(tokenA, "t-auth", invalidHash)
	if status != http.StatusBadRequest {
		t.Fatalf("invalid summary hash: status %d, failure %+v", status, failure)
	}
	missingTarget := conversationDeletionRequest("del-missing", "t-missing", "item-missing", "anything")
	status, _, failure = f.deleteConversation(tokenA, "t-auth", missingTarget)
	if status != http.StatusNotFound || failure.Error.Code != "target_thread_not_found" {
		t.Fatalf("missing target thread: status %d, failure %+v", status, failure)
	}

	f.record("p2-auth-validation", map[string]any{
		"missing_target_status": status,
		"missing_target_code":   failure.Error.Code,
		"non_member_token":      "token-C",
		"checked": []string{
			"missing workspace_id -> 400",
			"invalid token -> 401",
			"non-member device -> 403",
			"invalid kind, empty source_event_id, negative timestamp -> 400",
			"cursor ahead -> 400",
			"missing thread -> 404",
			"same source/target -> 400",
			"invalid summary hash -> 400",
			"missing target thread -> 404",
		},
	})
}
