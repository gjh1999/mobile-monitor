package integration

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"io"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sync"
	"testing"
	"time"

	_ "github.com/lib/pq"

	"lanxi/server/internal/protocol"
	"lanxi/server/internal/store"
	"lanxi/server/internal/testdb"
)

type lockedBuffer struct {
	mu     sync.Mutex
	buffer bytes.Buffer
}

func (b *lockedBuffer) Write(payload []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buffer.Write(payload)
}

func (b *lockedBuffer) String() string {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.buffer.String()
}

type serverProcess struct {
	baseURL string
	address string
	cmd     *exec.Cmd
	waitCh  chan error
	logs    *lockedBuffer
	logFile string
	stopped bool
}

func TestCrashAfterObjectBeforeCommit(t *testing.T) {
	dsn := testdb.DSN(t)
	objectDir := t.TempDir()
	binary := buildServer(t)
	now := time.Now().UTC().Truncate(time.Second)
	seedProcessFixture(t, dsn, objectDir, now, 600, 40, 1<<30)

	faulty := startServerProcess(t, binary, dsn, objectDir, "after_object_before_tx")
	defer faulty.stop()
	status, body, err := rawUpload(faulty.baseURL, tokenA, contentV8)
	if err != nil || status != http.StatusCreated {
		t.Fatalf("object upload before crash: status=%d err=%v body=%s", status, err, body)
	}
	_, _, submitErr := rawSubmit(faulty.baseURL, tokenA, opUpdated("op-1", "p", 7, contentV8))
	if submitErr == nil {
		t.Fatal("expected the fault process to drop the response")
	}
	exitErr := faulty.waitForExit(t, 15*time.Second)
	if exitErr == nil {
		t.Fatal("fault process exited successfully; expected fault exit")
	}
	faulty.stopped = true

	clean := startServerProcess(t, binary, dsn, objectDir, "")
	defer clean.stop()
	status, body, err = rawGet(clean.baseURL, tokenA, "/api/v1/workspaces/"+workspaceID+"/operations/op-1")
	if err != nil {
		t.Fatalf("receipt query after restart: %v", err)
	}
	if status != http.StatusNotFound {
		t.Fatalf("receipt after crash status = %d body=%s", status, body)
	}
	stateBefore := dumpState(t, dsn, objectDir)
	if got := streamHeadFromState(t, stateBefore); got != 40 {
		t.Fatalf("head after crash = %d", got)
	}
	if size, objectState, found, err := objectState(t, dsn, objectDir, sha256Hex(contentV8)); err != nil || !found || objectState != "ready" || size != int64(len(contentV8)) {
		t.Fatalf("v8 object after crash: size=%d state=%s found=%v err=%v", size, objectState, found, err)
	}

	status, body, err = rawSubmit(clean.baseURL, tokenA, opUpdated("op-1", "p", 7, contentV8))
	if err != nil {
		t.Fatalf("retry after restart: %v", err)
	}
	requireStatus(t, status, http.StatusOK, body)
	var success protocol.FileOperationResponse
	if err := json.Unmarshal(body, &success); err != nil {
		t.Fatalf("decode retry response: %v", err)
	}
	if success.Replayed || success.Receipt.Seq != 41 || success.Receipt.Result.NewVersion != 8 {
		t.Fatalf("retry receipt = %+v", success)
	}
	stateAfter := dumpState(t, dsn, objectDir)
	if got := eventCountFromState(t, stateAfter); got != 1 {
		t.Fatalf("event count after retry = %d", got)
	}
	testdb.Record(t, "g1-crash-before-commit", map[string]any{
		"addresses":          map[string]string{"faulty": faulty.baseURL, "clean": clean.baseURL},
		"logs":               faulty.logs.String(),
		"state_before_retry": stateBefore,
		"state_after_retry":  stateAfter,
		"receipt":            success.Receipt,
	})
}

func TestCrashAfterCommitBeforeResponse(t *testing.T) {
	dsn := testdb.DSN(t)
	objectDir := t.TempDir()
	binary := buildServer(t)
	now := time.Now().UTC().Truncate(time.Second)
	seedProcessFixture(t, dsn, objectDir, now, 600, 40, 1<<30)

	faulty := startServerProcess(t, binary, dsn, objectDir, "after_commit_before_response")
	defer faulty.stop()
	status, body, err := rawUpload(faulty.baseURL, tokenA, contentV8)
	if err != nil || status != http.StatusCreated {
		t.Fatalf("object upload before crash: status=%d err=%v body=%s", status, err, body)
	}
	_, _, submitErr := rawSubmit(faulty.baseURL, tokenA, opUpdated("op-1", "p", 7, contentV8))
	if submitErr == nil {
		t.Fatal("expected the fault process to drop the response after commit")
	}
	exitErr := faulty.waitForExit(t, 15*time.Second)
	if exitErr == nil {
		t.Fatal("fault process exited successfully; expected fault exit")
	}
	faulty.stopped = true

	clean := startServerProcess(t, binary, dsn, objectDir, "")
	defer clean.stop()
	status, body, err = rawGet(clean.baseURL, tokenA, "/api/v1/workspaces/"+workspaceID+"/operations/op-1")
	if err != nil {
		t.Fatalf("receipt query after restart: %v", err)
	}
	requireStatus(t, status, http.StatusOK, body)
	var receipt protocol.Receipt
	if err := json.Unmarshal(body, &receipt); err != nil {
		t.Fatalf("decode receipt: %v", err)
	}
	if receipt.Seq != 41 || receipt.Result.NewVersion != 8 {
		t.Fatalf("receipt after crash = %+v", receipt)
	}
	status, body, err = rawSubmit(clean.baseURL, tokenA, opUpdated("op-1", "p", 7, contentV8))
	if err != nil {
		t.Fatalf("retry after restart: %v", err)
	}
	requireStatus(t, status, http.StatusOK, body)
	var replay protocol.FileOperationResponse
	if err := json.Unmarshal(body, &replay); err != nil {
		t.Fatalf("decode replay: %v", err)
	}
	if !replay.Replayed || replay.Receipt.Seq != 41 {
		t.Fatalf("replay = %+v", replay)
	}
	clean.stop()

	second := startServerProcess(t, binary, dsn, objectDir, "")
	defer second.stop()
	status, body, err = rawGet(second.baseURL, tokenA, "/api/v1/workspaces/"+workspaceID+"/operations/op-1")
	if err != nil {
		t.Fatalf("second restart receipt query: %v", err)
	}
	requireStatus(t, status, http.StatusOK, body)
	status, body, err = rawGet(second.baseURL, tokenA, "/api/v1/workspaces/"+workspaceID+"/manifest")
	if err != nil {
		t.Fatalf("manifest after second restart: %v", err)
	}
	requireStatus(t, status, http.StatusOK, body)
	var manifest protocol.ManifestResponse
	if err := json.Unmarshal(body, &manifest); err != nil {
		t.Fatalf("decode manifest: %v", err)
	}
	if entryVersion(manifest, "p") != 8 {
		t.Fatalf("p version after restart = %d", entryVersion(manifest, "p"))
	}
	state := dumpState(t, dsn, objectDir)
	if got := eventCountFromState(t, state); got != 1 {
		t.Fatalf("event count = %d", got)
	}
	testdb.Record(t, "g2-crash-after-commit", map[string]any{
		"addresses": map[string]string{"faulty": faulty.baseURL, "clean": clean.baseURL, "second": second.baseURL},
		"logs":      faulty.logs.String(),
		"state":     state,
		"receipt":   receipt,
		"replay":    replay,
	})
}

func seedProcessFixture(t *testing.T, dsn, objectDir string, now time.Time, leaseTTL, bCursor, quota int64) {
	t.Helper()
	logger := newDiscardLogger()
	st, err := store.Open(context.Background(), dsn, store.Options{ObjectRoot: objectDir, Logger: logger})
	if err != nil {
		t.Fatalf("open seed store: %v", err)
	}
	defer st.Close()
	seedFixture(t, st, now, leaseTTL, bCursor, quota)
}

func buildServer(t *testing.T) string {
	t.Helper()
	goBinary := findGo(t)
	root, err := filepath.Abs("../..")
	if err != nil {
		t.Fatalf("module root: %v", err)
	}
	target := filepath.Join(t.TempDir(), executableName("lanxi-server"))
	cmd := exec.Command(goBinary, "build", "-o", target, "./cmd/lanxi-server")
	cmd.Dir = root
	cmd.Env = append(os.Environ(), "GOTOOLCHAIN=local", "GOWORK=off")
	output, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("go build server: %v\n%s", err, output)
	}
	return target
}

func findGo(t *testing.T) string {
	t.Helper()
	if value := os.Getenv("LANXI_GO"); value != "" {
		return value
	}
	if path, err := exec.LookPath("go"); err == nil {
		return path
	}
	candidate := filepath.Join(runtime.GOROOT(), "bin", executableName("go"))
	if _, err := os.Stat(candidate); err == nil {
		return candidate
	}
	t.Skip("go binary not found; set LANXI_GO")
	return ""
}

func executableName(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}

func startServerProcess(t *testing.T, binary, dsn, objectDir, fault string, extraArgs ...string) *serverProcess {
	t.Helper()
	runDir := t.TempDir()
	addressFile := filepath.Join(runDir, "address.txt")
	logFile := filepath.Join(runDir, "server.log")
	logs := &lockedBuffer{}
	args := []string{
		"serve",
		"-database-url", dsn,
		"-objects-dir", objectDir,
		"-listen", "127.0.0.1:0",
		"-address-file", addressFile,
		"-snapshot-retention", "24h",
		"-log-level", "info",
	}
	if fault != "" {
		args = append(args, "-test-fault", fault)
	}
	args = append(args, extraArgs...)
	cmd := exec.Command(binary, args...)
	cmd.Stdout = io.MultiWriter(logs)
	cmd.Stderr = io.MultiWriter(logs)
	process := &serverProcess{cmd: cmd, waitCh: make(chan error, 1), logs: logs, logFile: logFile}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start server: %v", err)
	}
	go func() { process.waitCh <- cmd.Wait() }()

	deadline := time.Now().Add(20 * time.Second)
	for time.Now().Before(deadline) {
		select {
		case err := <-process.waitCh:
			_ = os.WriteFile(logFile, []byte(logs.String()), 0o644)
			t.Fatalf("server exited before ready: %v\n%s", err, logs.String())
		default:
		}
		body, err := os.ReadFile(addressFile)
		if err == nil {
			baseURL := string(bytes.TrimSpace(body))
			if healthOK(baseURL) {
				process.baseURL = baseURL
				process.address = baseURL
				_ = os.WriteFile(logFile, []byte(logs.String()), 0o644)
				return process
			}
		}
		time.Sleep(50 * time.Millisecond)
	}
	_ = cmd.Process.Kill()
	_ = os.WriteFile(logFile, []byte(logs.String()), 0o644)
	t.Fatalf("server did not become ready\n%s", logs.String())
	return nil
}

func (p *serverProcess) waitForExit(t *testing.T, timeout time.Duration) error {
	t.Helper()
	select {
	case err := <-p.waitCh:
		_ = os.WriteFile(p.logFile, []byte(p.logs.String()), 0o644)
		return err
	case <-time.After(timeout):
		_ = p.cmd.Process.Kill()
		_ = os.WriteFile(p.logFile, []byte(p.logs.String()), 0o644)
		t.Fatalf("server did not exit within %s", timeout)
		return nil
	}
}

func (p *serverProcess) stop() {
	if p == nil || p.stopped {
		return
	}
	p.stopped = true
	select {
	case <-p.waitCh:
		_ = os.WriteFile(p.logFile, []byte(p.logs.String()), 0o644)
		return
	default:
	}
	_ = p.cmd.Process.Kill()
	select {
	case <-p.waitCh:
	case <-time.After(10 * time.Second):
	}
	_ = os.WriteFile(p.logFile, []byte(p.logs.String()), 0o644)
}

func healthOK(baseURL string) bool {
	client := &http.Client{Timeout: 2 * time.Second}
	response, err := client.Get(baseURL + "/healthz")
	if err != nil {
		return false
	}
	defer response.Body.Close()
	_, _ = io.Copy(io.Discard, response.Body)
	return response.StatusCode == http.StatusOK
}

func rawUpload(baseURL, token, content string) (int, []byte, error) {
	request, err := http.NewRequest(http.MethodPut, baseURL+"/api/v1/workspaces/"+workspaceID+"/objects/"+sha256Hex(content), bytes.NewReader([]byte(content)))
	if err != nil {
		return 0, nil, err
	}
	request.Header.Set("Authorization", "Bearer "+token)
	request.Header.Set("Content-Type", "application/octet-stream")
	response, err := (&http.Client{Timeout: 15 * time.Second}).Do(request)
	if err != nil {
		return 0, nil, err
	}
	defer response.Body.Close()
	body, err := io.ReadAll(response.Body)
	return response.StatusCode, body, err
}

func rawSubmit(baseURL, token string, operation protocol.FileOperationRequest) (int, []byte, error) {
	payload, err := json.Marshal(operation)
	if err != nil {
		return 0, nil, err
	}
	return rawJSON(baseURL, http.MethodPost, "/api/v1/workspaces/"+workspaceID+"/files/operations", token, payload)
}

func rawGet(baseURL, token, path string) (int, []byte, error) {
	return rawJSON(baseURL, http.MethodGet, path, token, nil)
}

func rawJSON(baseURL, method, path, token string, payload []byte) (int, []byte, error) {
	request, err := http.NewRequest(method, baseURL+path, bytes.NewReader(payload))
	if err != nil {
		return 0, nil, err
	}
	if token != "" {
		request.Header.Set("Authorization", "Bearer "+token)
	}
	if payload != nil {
		request.Header.Set("Content-Type", "application/json")
	}
	response, err := (&http.Client{Timeout: 15 * time.Second}).Do(request)
	if err != nil {
		return 0, nil, err
	}
	defer response.Body.Close()
	body, err := io.ReadAll(response.Body)
	return response.StatusCode, body, err
}

func dumpState(t *testing.T, dsn, objectDir string) map[string]any {
	t.Helper()
	st, err := store.Open(context.Background(), dsn, store.Options{ObjectRoot: objectDir, Logger: newDiscardLogger()})
	if err != nil {
		t.Fatalf("open store for state: %v", err)
	}
	defer st.Close()
	state, err := st.DumpState(context.Background(), workspaceID)
	if err != nil {
		t.Fatalf("dump state: %v", err)
	}
	return state
}

func objectState(t *testing.T, dsn, objectDir, hash string) (int64, string, bool, error) {
	t.Helper()
	st, err := store.Open(context.Background(), dsn, store.Options{ObjectRoot: objectDir, Logger: newDiscardLogger()})
	if err != nil {
		return 0, "", false, err
	}
	defer st.Close()
	return st.ObjectState(context.Background(), workspaceID, hash)
}

func streamHeadFromState(t *testing.T, state map[string]any) int64 {
	t.Helper()
	streams, _ := state["streams"].([]map[string]any)
	for _, stream := range streams {
		if stream["stream"] == "files" {
			return number(stream["head_seq"])
		}
	}
	t.Fatalf("files stream missing from state")
	return 0
}

func eventCountFromState(t *testing.T, state map[string]any) int {
	t.Helper()
	events, ok := state["events"].([]map[string]any)
	if !ok {
		t.Fatalf("events missing from state: %T", state["events"])
	}
	return len(events)
}

func entryVersion(manifest protocol.ManifestResponse, path string) int64 {
	for _, entry := range manifest.Entries {
		if entry.Path == path {
			return entry.Version
		}
	}
	return -1
}

type cleanupProcess struct {
	cmd      *exec.Cmd
	waitCh   chan error
	logs     *lockedBuffer
	started  time.Time
	finished time.Time
}

func startCleanupProcess(t *testing.T, binary, dsn, objectDir string) *cleanupProcess {
	t.Helper()
	logs := &lockedBuffer{}
	cmd := exec.Command(binary,
		"cleanup",
		"-database-url", dsn,
		"-objects-dir", objectDir,
		"-workspace", workspaceID,
		"-keep-events", "-1",
		"-min-object-age", "1h",
	)
	cmd.Stdout = logs
	cmd.Stderr = logs
	process := &cleanupProcess{cmd: cmd, waitCh: make(chan error, 1), logs: logs, started: time.Now()}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start cleanup process: %v", err)
	}
	go func() { process.waitCh <- cmd.Wait() }()
	return process
}

func (p *cleanupProcess) wait(t *testing.T, timeout time.Duration) error {
	t.Helper()
	select {
	case err := <-p.waitCh:
		p.finished = time.Now()
		return err
	case <-time.After(timeout):
		_ = p.cmd.Process.Kill()
		t.Fatalf("cleanup process did not exit within %s\n%s", timeout, p.logs.String())
		return nil
	}
}

func waitForFile(t *testing.T, path string, timeout time.Duration) {
	t.Helper()
	deadline := time.Now().Add(timeout)
	for time.Now().Before(deadline) {
		if _, err := os.Stat(path); err == nil {
			return
		}
		time.Sleep(25 * time.Millisecond)
	}
	t.Fatalf("file %s did not appear within %s", path, timeout)
}

func containsValue(values []string, target string) bool {
	for _, value := range values {
		if value == target {
			return true
		}
	}
	return false
}

// TestCrossProcessUploadCleanupOverlap holds an upload between its durable file
// write and its metadata transaction, starts cleanup as a separate process,
// and then releases the upload. The advisory workspace lock must keep cleanup
// blocked; the committed object must remain readable with matching bytes.
func TestCrossProcessUploadCleanupOverlap(t *testing.T) {
	dsn := testdb.DSN(t)
	objectDir := t.TempDir()
	binary := buildServer(t)
	now := time.Now().UTC().Truncate(time.Second)
	seedProcessFixture(t, dsn, objectDir, now, 600, 40, 1<<30)

	marker := filepath.Join(t.TempDir(), "upload-hold.marker")
	_ = os.Remove(marker)
	_ = os.Remove(marker + ".release")

	server := startServerProcess(t, binary, dsn, objectDir, "",
		"-test-hold-object-before-tx", marker)
	defer server.stop()

	type uploadResult struct {
		status   int
		body     []byte
		err      error
		finished time.Time
	}
	uploadCh := make(chan uploadResult, 1)
	go func() {
		status, body, err := rawUpload(server.baseURL, tokenA, contentV8)
		uploadCh <- uploadResult{status: status, body: body, err: err, finished: time.Now()}
	}()
	waitForFile(t, marker, 15*time.Second)

	cleanup := startCleanupProcess(t, binary, dsn, objectDir)
	select {
	case err := <-cleanup.waitCh:
		cleanup.finished = time.Now()
		t.Fatalf("cleanup exited before the upload was released: %v\n%s", err, cleanup.logs.String())
	case <-time.After(750 * time.Millisecond):
	}
	releasedAt := time.Now()
	if err := os.WriteFile(marker+".release", []byte("release\n"), 0o644); err != nil {
		t.Fatalf("release upload: %v", err)
	}

	var upload uploadResult
	select {
	case upload = <-uploadCh:
	case <-time.After(20 * time.Second):
		t.Fatalf("upload did not finish after release")
	}
	if upload.err != nil || upload.status != http.StatusCreated {
		t.Fatalf("upload after cleanup overlap: status=%d err=%v body=%s", upload.status, upload.err, upload.body)
	}
	if err := cleanup.wait(t, 20*time.Second); err != nil {
		t.Fatalf("cleanup failed: %v\n%s", err, cleanup.logs.String())
	}
	var cleanupResult struct {
		PurgedObjects []string `json:"purged_objects"`
	}
	if err := json.Unmarshal([]byte(cleanup.logs.String()), &cleanupResult); err != nil {
		t.Fatalf("decode cleanup result: %v\n%s", err, cleanup.logs.String())
	}
	hash := sha256Hex(contentV8)
	if containsValue(cleanupResult.PurgedObjects, hash) {
		t.Fatalf("cleanup purged the in-flight object %s", hash)
	}

	status, body, err := rawGet(server.baseURL, tokenB, "/api/v1/workspaces/"+workspaceID+"/objects/"+hash)
	if err != nil || status != http.StatusOK {
		t.Fatalf("uploaded object unreadable after cleanup: status=%d err=%v body=%s", status, err, body)
	}
	if string(body) != contentV8 || sha256Hex(string(body)) != hash {
		t.Fatalf("uploaded object bytes/hash mismatch: %q", body)
	}
	if _, objectStateValue, found, err := objectState(t, dsn, objectDir, hash); err != nil || !found || objectStateValue != "ready" {
		t.Fatalf("object metadata after cleanup: state=%s found=%v err=%v", objectStateValue, found, err)
	}
	var advisoryLocks int
	for deadline := time.Now().Add(3 * time.Second); time.Now().Before(deadline); {
		advisoryLocks = advisoryLockCount(t, dsn)
		if advisoryLocks == 0 {
			break
		}
		time.Sleep(50 * time.Millisecond)
	}
	if advisoryLocks != 0 {
		t.Fatalf("advisory locks leaked: %d", advisoryLocks)
	}
	testdb.Record(t, "cross-process-upload-cleanup", map[string]any{
		"server_address":   server.baseURL,
		"marker":           marker,
		"released_at":      releasedAt.Format(time.RFC3339Nano),
		"upload_finished":  upload.finished.Format(time.RFC3339Nano),
		"cleanup_started":  cleanup.started.Format(time.RFC3339Nano),
		"cleanup_finished": cleanup.finished.Format(time.RFC3339Nano),
		"cleanup_output":   cleanup.logs.String(),
		"object_sha256":    hash,
		"object_bytes":     len(body),
		"advisory_locks":   advisoryLocks,
		"state":            dumpState(t, dsn, objectDir),
	})
}

func advisoryLockCount(t *testing.T, dsn string) int {
	t.Helper()
	db, err := sql.Open("postgres", dsn)
	if err != nil {
		t.Fatalf("open advisory lock probe: %v", err)
	}
	defer db.Close()
	var count int
	if err := db.QueryRow(`SELECT COUNT(*) FROM pg_locks WHERE locktype = 'advisory'`).Scan(&count); err != nil {
		t.Fatalf("count advisory locks: %v", err)
	}
	return count
}
