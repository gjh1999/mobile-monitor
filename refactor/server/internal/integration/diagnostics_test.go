package integration

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"lanxi/server/internal/api"
	"lanxi/server/internal/store"
)

func TestDiagnosticSamplesAreOptInAndExpire(t *testing.T) {
	f := newFixture(t)
	ctx := context.Background()
	const marker = "synthetic-token-not-for-diagnostics"
	appendEvent := func(id string) {
		t.Helper()
		status, _, failure := f.appendConversationEvent(tokenA, conversationEventRequest("diagnostic-thread", id, id, marker))
		if status != http.StatusOK {
			t.Fatalf("append event %s returned %d: %+v", id, status, failure)
		}
	}
	samples := func() string {
		t.Helper()
		var rows string
		err := f.store.DB().QueryRowContext(ctx, `SELECT COALESCE(json_agg(d)::text, '[]') FROM diagnostic_samples d`).Scan(&rows)
		if err != nil {
			t.Fatal(err)
		}
		return rows
	}
	appendEvent("default")
	if got := samples(); got != "[]" {
		t.Fatalf("sampling enabled by default: %s", got)
	}

	server := httptest.NewServer(api.New(api.Options{
		Store: f.store, Now: f.clock.Now, DiagnosticWorkspace: workspaceID,
		DiagnosticUntil: f.clock.Now().Add(time.Minute),
	}).Handler())
	defer server.Close()
	f.server = server
	appendEvent("sampled")
	if got := samples(); strings.Contains(got, marker) || !strings.Contains(got, `"seq":2`) {
		t.Fatalf("unexpected diagnostic data: %s", got)
	}
	f.clock.Advance(24 * time.Hour)
	appendEvent("after-deadline")
	_, failure := f.store.Cleanup(ctx, workspaceID, store.CleanupPolicy{KeepEvents: -1, Now: f.clock.Now()})
	if failure != nil {
		t.Fatal(failure)
	}
	if got := samples(); got != "[]" {
		t.Fatalf("expired diagnostic data remained: %s", got)
	}
}
