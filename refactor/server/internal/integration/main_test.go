package integration

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"lanxi/server/internal/api"
	"lanxi/server/internal/protocol"
	"lanxi/server/internal/store"
	"lanxi/server/internal/testdb"
)

const (
	workspaceID = "workspace_W"
	branchName  = "main"
	tokenA      = "token-A"
	tokenB      = "token-B"
	t0Unix      = int64(1795350000)
)

var (
	contentV7    = "B0 fixture: path p version 7\n"
	contentV8    = "B0 fixture: path p version 8 from op-1\n"
	contentAlt   = "B0 fixture: path p alt bytes under op-1\n"
	contentV9    = "B0 fixture: path p version 9 from op-2\n"
	contentV10   = "B0 fixture: path p version 10 from op-3\n"
	contentStale = "B0 fixture: path p stale edit from A\n"
	contentQ3    = "B0 fixture: path q version 3 recreated\n"
)

func TestMain(m *testing.M) {
	cleanup, err := testdb.Start()
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	code := m.Run()
	if testdb.Available() && testdb.EvidenceDir() != "" {
		if version, err := testdb.PostgresVersion(); err == nil {
			_ = writeEvidence("postgres-version.txt", version+"\n")
		}
	}
	cleanup()
	os.Exit(code)
}

func writeEvidence(name, body string) error {
	dir := testdb.EvidenceDir()
	if dir == "" {
		return nil
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	return os.WriteFile(filepath.Join(dir, name), []byte(body), 0o644)
}

type fakeClock struct {
	mu sync.Mutex
	at time.Time
}

func (c *fakeClock) Now() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.at
}

func (c *fakeClock) Set(value time.Time) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.at = value
}

func (c *fakeClock) Advance(delta time.Duration) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.at = c.at.Add(delta)
}

type fixtureOptions struct {
	ManifestPageSize  int
	SnapshotRetention time.Duration
	QuotaBytes        int64
}

type fixture struct {
	t         *testing.T
	store     *store.Store
	server    *httptest.Server
	client    *http.Client
	clock     *fakeClock
	objectDir string
	dsn       string
}

func newDiscardLogger() *slog.Logger {
	return slog.New(slog.NewTextHandler(io.Discard, nil))
}

func apiNewHandler(st *store.Store, clock *fakeClock) http.Handler {
	return api.New(api.Options{
		Store:             st,
		Now:               clock.Now,
		SnapshotRetention: time.Hour,
		ManifestPageSize:  1000,
		Logger:            newDiscardLogger(),
	}).Handler()
}

func httptestNewServer(handler http.Handler) *httptest.Server {
	return httptest.NewServer(handler)
}

func newFixture(t *testing.T, configure ...func(*fixtureOptions)) *fixture {
	t.Helper()
	dsn := testdb.DSN(t)
	objectDir := t.TempDir()
	logger := newDiscardLogger()
	if os.Getenv("LANXI_TEST_LOG") != "" {
		logger = slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: slog.LevelDebug}))
	}
	st, err := store.Open(context.Background(), dsn, store.Options{ObjectRoot: objectDir, Logger: logger})
	if err != nil {
		t.Fatalf("open store: %v", err)
	}
	t.Cleanup(func() { _ = st.Close() })

	opts := fixtureOptions{
		ManifestPageSize:  1000,
		SnapshotRetention: time.Hour,
		QuotaBytes:        1 << 30,
	}
	for _, configureOption := range configure {
		configureOption(&opts)
	}
	clock := &fakeClock{at: time.Unix(t0Unix, 0).UTC()}
	seedFixture(t, st, clock.Now(), 30, 40, opts.QuotaBytes)

	handler := api.New(api.Options{
		Store:             st,
		Now:               clock.Now,
		SnapshotRetention: opts.SnapshotRetention,
		ManifestPageSize:  opts.ManifestPageSize,
		Logger:            logger,
	}).Handler()
	server := httptest.NewServer(handler)
	t.Cleanup(server.Close)

	return &fixture{
		t:         t,
		store:     st,
		server:    server,
		client:    &http.Client{Timeout: 15 * time.Second},
		clock:     clock,
		objectDir: objectDir,
		dsn:       dsn,
	}
}

func seedFixture(t *testing.T, st *store.Store, now time.Time, leaseTTLSeconds, bCursor int64, quota int64) {
	t.Helper()
	ctx := context.Background()
	if quota <= 0 {
		quota = 1 << 30
	}
	mustStore(t, st.CreateTenant(ctx, "tenant_default", now))
	mustStore(t, st.CreateWorkspace(ctx, "tenant_default", workspaceID, branchName, quota, now))
	mustStore(t, st.CreateDevice(ctx, "tenant_default", "device_A", tokenA, now))
	mustStore(t, st.CreateDevice(ctx, "tenant_default", "device_B", tokenB, now))
	mustStore(t, st.AddMember(ctx, workspaceID, "device_A", "writer"))
	mustStore(t, st.AddMember(ctx, workspaceID, "device_B", "writer"))

	v7 := contentV7
	created, putErr := st.PutObject(ctx, workspaceID, sha256Hex(v7), int64(len(v7)), strings.NewReader(v7), now)
	if putErr != nil {
		t.Fatalf("seed v7 object: %v", putErr)
	}
	if !created {
		t.Fatalf("seed v7 object was not created")
	}

	tx, err := st.DB().BeginTx(ctx, nil)
	if err != nil {
		t.Fatalf("seed transaction: %v", err)
	}
	defer func() { _ = tx.Rollback() }()
	v7sha := sha256Hex(v7)
	statements := []struct {
		query string
		args  []any
	}{
		{`UPDATE workspace_streams SET head_seq = 40, history_floor_seq = 0 WHERE workspace_id = $1 AND stream = 'files'`, []any{workspaceID}},
		{`UPDATE workspaces SET fencing_token = 17 WHERE workspace_id = $1`, []any{workspaceID}},
		{`INSERT INTO workspace_files(workspace_id, path, version, sha256, size, deleted, updated_at)
		  VALUES ($1, 'p', 7, $2, 29, false, $3)`, []any{workspaceID, v7sha, now.Unix()}},
		{`INSERT INTO workspace_files(workspace_id, path, version, sha256, size, deleted, updated_at)
		  VALUES ($1, 'q', 2, NULL, 0, true, $2)`, []any{workspaceID, now.Unix()}},
		{`INSERT INTO file_versions(workspace_id, path, version, sha256, size, deleted, event_seq, created_at)
		  VALUES ($1, 'p', 7, $2, 29, false, 0, $3)`, []any{workspaceID, v7sha, now.Unix()}},
		{`INSERT INTO file_versions(workspace_id, path, version, sha256, size, deleted, event_seq, created_at)
		  VALUES ($1, 'q', 2, NULL, 0, true, 0, $2)`, []any{workspaceID, now.Unix()}},
		{`INSERT INTO workspace_leases(workspace_id, lease_id, device_id, fencing_token, expires_at, ttl_seconds, released_at, updated_at)
		  VALUES ($1, 'lease-A-17', 'device_A', 17, $2, 30, NULL, $3)`, []any{workspaceID, now.Unix() + leaseTTLSeconds, now.Unix()}},
		{`INSERT INTO device_cursors(workspace_id, device_id, stream, last_ack_seq, updated_at)
		  VALUES ($1, 'device_B', 'files', $2, $3)`, []any{workspaceID, bCursor, now.Unix()}},
	}
	for _, statement := range statements {
		if _, err := tx.ExecContext(ctx, statement.query, statement.args...); err != nil {
			t.Fatalf("seed statement failed: %v\n%s", err, statement.query)
		}
	}
	if err := tx.Commit(); err != nil {
		t.Fatalf("commit seed: %v", err)
	}
}

func mustStore(t *testing.T, err *store.Error) {
	t.Helper()
	if err != nil {
		t.Fatalf("store setup: %v", err)
	}
}

func (f *fixture) url(path string) string { return f.server.URL + path }

func (f *fixture) do(method, path, token string, body []byte, contentType string) (int, []byte, http.Header) {
	f.t.Helper()
	request, err := http.NewRequest(method, f.url(path), bytes.NewReader(body))
	if err != nil {
		f.t.Fatalf("build request: %v", err)
	}
	if token != "" {
		request.Header.Set("Authorization", "Bearer "+token)
	}
	if contentType != "" {
		request.Header.Set("Content-Type", contentType)
	}
	response, err := f.client.Do(request)
	if err != nil {
		f.t.Fatalf("%s %s: %v", method, path, err)
	}
	defer response.Body.Close()
	payload, err := io.ReadAll(response.Body)
	if err != nil {
		f.t.Fatalf("read response: %v", err)
	}
	return response.StatusCode, payload, response.Header
}

func (f *fixture) upload(token, content string) (int, map[string]any) {
	f.t.Helper()
	hash := sha256Hex(content)
	status, body, _ := f.do(http.MethodPut, "/api/v1/workspaces/"+workspaceID+"/objects/"+hash, token, []byte(content), "application/octet-stream")
	var decoded map[string]any
	_ = json.Unmarshal(body, &decoded)
	return status, decoded
}

func (f *fixture) postJSON(token, path string, value any) (int, []byte) {
	f.t.Helper()
	payload, err := json.Marshal(value)
	if err != nil {
		f.t.Fatalf("encode request: %v", err)
	}
	status, body, _ := f.do(http.MethodPost, path, token, payload, "application/json")
	return status, body
}

func (f *fixture) get(token, path string) (int, []byte) {
	f.t.Helper()
	status, body, _ := f.do(http.MethodGet, path, token, nil, "")
	return status, body
}

func (f *fixture) submit(token string, request protocol.FileOperationRequest) (int, protocol.FileOperationResponse, protocol.ErrorEnvelope, []byte) {
	f.t.Helper()
	status, body := f.postJSON(token, "/api/v1/workspaces/"+workspaceID+"/files/operations", request)
	var success protocol.FileOperationResponse
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &success); err != nil {
			f.t.Fatalf("decode operation response: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode error response: %v\n%s", err, body)
		}
	}
	return status, success, failure, body
}

func (f *fixture) receipt(token, operationID string) (int, protocol.Receipt, protocol.ErrorEnvelope, []byte) {
	f.t.Helper()
	status, body := f.get(token, "/api/v1/workspaces/"+workspaceID+"/operations/"+operationID)
	var receipt protocol.Receipt
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &receipt); err != nil {
			f.t.Fatalf("decode receipt: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode receipt error: %v\n%s", err, body)
		}
	}
	return status, receipt, failure, body
}

func (f *fixture) events(token string, afterSeq int64) (int, protocol.EventsResponse, protocol.ErrorEnvelope, []byte) {
	f.t.Helper()
	path := fmt.Sprintf("/api/v1/workspaces/%s/events?stream=files&after_seq=%d", workspaceID, afterSeq)
	status, body := f.get(token, path)
	var response protocol.EventsResponse
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &response); err != nil {
			f.t.Fatalf("decode events: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode events error: %v\n%s", err, body)
		}
	}
	return status, response, failure, body
}

func (f *fixture) ack(token string, seq int64) (int, protocol.AckResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.postJSON(token, "/api/v1/workspaces/"+workspaceID+"/ack", protocol.AckRequest{Stream: protocol.StreamFiles, LastAckSeq: seq})
	var response protocol.AckResponse
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &response); err != nil {
			f.t.Fatalf("decode ack: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode ack error: %v\n%s", err, body)
		}
	}
	return status, response, failure
}

func (f *fixture) manifest(token, query string) (int, protocol.ManifestResponse, protocol.ErrorEnvelope) {
	f.t.Helper()
	status, body := f.get(token, "/api/v1/workspaces/"+workspaceID+"/manifest"+query)
	var response protocol.ManifestResponse
	var failure protocol.ErrorEnvelope
	if status == http.StatusOK {
		if err := json.Unmarshal(body, &response); err != nil {
			f.t.Fatalf("decode manifest: %v\n%s", err, body)
		}
	} else {
		if err := json.Unmarshal(body, &failure); err != nil {
			f.t.Fatalf("decode manifest error: %v\n%s", err, body)
		}
	}
	return status, response, failure
}

func (f *fixture) state() map[string]any {
	f.t.Helper()
	state, err := f.store.DumpState(context.Background(), workspaceID)
	if err != nil {
		f.t.Fatalf("dump state: %v", err)
	}
	return state
}

func (f *fixture) record(name string, extra map[string]any) {
	f.t.Helper()
	payload := map[string]any{"state": f.state()}
	for key, value := range extra {
		payload[key] = value
	}
	testdb.Record(f.t, name, payload)
}

func lease(leaseID string, token int64) *protocol.LeaseRef {
	return &protocol.LeaseRef{LeaseID: leaseID, FencingToken: token}
}

func int64Ptr(value int64) *int64 { return &value }

func opUpdated(id, path string, base int64, content string) protocol.FileOperationRequest {
	size := int64(len(content))
	return protocol.FileOperationRequest{
		OperationID: id,
		Branch:      branchName,
		Lease:       lease("lease-A-17", 17),
		Operation: protocol.Operation{
			Type:        protocol.TypeUpdated,
			Path:        path,
			BaseVersion: int64Ptr(base),
			SHA256:      sha256Hex(content),
			Size:        &size,
		},
	}
}

func opCreated(id, path string, base int64, content string) protocol.FileOperationRequest {
	size := int64(len(content))
	return protocol.FileOperationRequest{
		OperationID: id,
		Branch:      branchName,
		Lease:       lease("lease-A-17", 17),
		Operation: protocol.Operation{
			Type:        protocol.TypeCreated,
			Path:        path,
			BaseVersion: int64Ptr(base),
			SHA256:      sha256Hex(content),
			Size:        &size,
		},
	}
}

func opDeleted(id, path string, base int64) protocol.FileOperationRequest {
	return protocol.FileOperationRequest{
		OperationID: id,
		Branch:      branchName,
		Lease:       lease("lease-A-17", 17),
		Operation: protocol.Operation{
			Type:        protocol.TypeDeleted,
			Path:        path,
			BaseVersion: int64Ptr(base),
		},
	}
}

func sha256Hex(value string) string {
	sum := sha256.Sum256([]byte(value))
	return fmt.Sprintf("%x", sum)
}
