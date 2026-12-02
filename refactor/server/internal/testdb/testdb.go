// Package testdb starts a disposable PostgreSQL instance for integration tests
// when LANXI_TEST_DATABASE_URL is not supplied. Set LANXI_PGBIN to a directory
// containing initdb and postgres to use a portable PostgreSQL installation.
package testdb

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	_ "github.com/lib/pq"
)

var (
	adminURL string
	stopPG   func()
)

// Start prepares PostgreSQL for the integration test package. It must be
// called from TestMain. The returned function stops a private instance.
func Start() (func(), error) {
	if value := os.Getenv("LANXI_TEST_DATABASE_URL"); value != "" {
		adminURL = value
		return func() {}, nil
	}
	bin := os.Getenv("LANXI_PGBIN")
	if bin == "" {
		if path, err := exec.LookPath("initdb"); err == nil {
			bin = filepath.Dir(path)
		}
	}
	if bin == "" {
		return func() {}, nil
	}
	urlValue, stop, err := startPostgres(bin)
	if err != nil {
		return func() {}, err
	}
	adminURL = urlValue
	stopPG = stop
	return func() {
		if stopPG != nil {
			stopPG()
		}
	}, nil
}

// Available reports whether a test database source is configured.
func Available() bool { return adminURL != "" }

// DSN creates a fresh database and returns its connection string. The database
// is dropped when the test finishes.
func DSN(t *testing.T) string {
	t.Helper()
	if adminURL == "" {
		t.Skip("real PostgreSQL not configured; set LANXI_TEST_DATABASE_URL or LANXI_PGBIN")
	}
	name := "lanxi_test_" + randomHex(8)
	admin, err := sql.Open("postgres", adminURL)
	if err != nil {
		t.Fatalf("open admin database: %v", err)
	}
	defer admin.Close()
	if _, err := admin.Exec(`CREATE DATABASE ` + quoteIdentifier(name)); err != nil {
		t.Fatalf("create test database: %v", err)
	}
	t.Cleanup(func() {
		admin, err := sql.Open("postgres", adminURL)
		if err != nil {
			return
		}
		defer admin.Close()
		_, _ = admin.Exec(`DROP DATABASE IF EXISTS ` + quoteIdentifier(name) + ` WITH (FORCE)`)
	})
	dsn := replaceDatabase(adminURL, name)
	if dsn == adminURL || !strings.Contains(dsn, name) {
		t.Fatalf("LANXI_TEST_DATABASE_URL must be a postgres:// URL pointing at a disposable database")
	}
	return dsn
}

// AdminDSN returns the configured administrative connection string.
func AdminDSN() string { return adminURL }

// PostgresVersion returns the server version string.
func PostgresVersion() (string, error) {
	if adminURL == "" {
		return "", fmt.Errorf("no test database configured")
	}
	db, err := sql.Open("postgres", adminURL)
	if err != nil {
		return "", err
	}
	defer db.Close()
	var version string
	if err := db.QueryRow(`SELECT version()`).Scan(&version); err != nil {
		return "", err
	}
	return version, nil
}

// EvidenceDir returns the directory configured for test evidence.
func EvidenceDir() string { return os.Getenv("LANXI_EVIDENCE_DIR") }

// Record writes one JSON evidence document. Tests without an evidence directory
// simply skip the write.
func Record(t *testing.T, name string, value any) {
	t.Helper()
	dir := EvidenceDir()
	if dir == "" {
		return
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatalf("create evidence dir: %v", err)
	}
	body, err := json.MarshalIndent(value, "", "  ")
	if err != nil {
		t.Fatalf("encode evidence: %v", err)
	}
	body = append(body, '\n')
	if err := os.WriteFile(filepath.Join(dir, name+".json"), body, 0o644); err != nil {
		t.Fatalf("write evidence: %v", err)
	}
}

// RecordText writes a plain evidence file.
func RecordText(t *testing.T, name, body string) {
	t.Helper()
	dir := EvidenceDir()
	if dir == "" {
		return
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		t.Fatalf("create evidence dir: %v", err)
	}
	if err := os.WriteFile(filepath.Join(dir, name), []byte(body), 0o644); err != nil {
		t.Fatalf("write evidence: %v", err)
	}
}

func startPostgres(bin string) (string, func(), error) {
	initdb := filepath.Join(bin, exeName("initdb"))
	postgres := filepath.Join(bin, exeName("postgres"))
	pgCtl := filepath.Join(bin, exeName("pg_ctl"))
	if _, err := os.Stat(initdb); err != nil {
		return "", nil, fmt.Errorf("LANXI_PGBIN does not contain initdb: %w", err)
	}
	if _, err := os.Stat(postgres); err != nil {
		return "", nil, fmt.Errorf("LANXI_PGBIN does not contain postgres: %w", err)
	}
	if _, err := os.Stat(pgCtl); err != nil {
		return "", nil, fmt.Errorf("LANXI_PGBIN does not contain pg_ctl: %w", err)
	}
	root, err := os.MkdirTemp("", "lanxi-pg-")
	if err != nil {
		return "", nil, err
	}
	data := filepath.Join(root, "data")
	initCmd := exec.Command(initdb, "-D", data, "-U", "postgres", "-A", "trust", "--encoding=UTF8", "--no-locale")
	if output, err := initCmd.CombinedOutput(); err != nil {
		_ = os.RemoveAll(root)
		return "", nil, fmt.Errorf("initdb: %w\n%s", err, output)
	}

	var lastErr error
	for attempt := 0; attempt < 8; attempt++ {
		logPath := filepath.Join(root, fmt.Sprintf("postgres-%d.log", attempt))
		port, err := freePort()
		if err != nil {
			lastErr = err
			break
		}
		logFile, err := os.Create(logPath)
		if err != nil {
			lastErr = err
			break
		}
		// Start postgres directly. pg_ctl creates a Windows restricted token,
		// which is not available inside the ticket sandbox; the server itself
		// starts fine. Pick a new port when Windows rejects a bind.
		serverCmd := exec.Command(postgres, "-D", data, "-p", strconv.Itoa(port),
			"-c", "listen_addresses=127.0.0.1", "-c", "fsync=on",
			"-c", "shared_buffers=32MB", "-c", "max_connections=50")
		serverCmd.Stdout = logFile
		serverCmd.Stderr = logFile
		if err := serverCmd.Start(); err != nil {
			_ = logFile.Close()
			lastErr = fmt.Errorf("start postgres: %w", err)
			continue
		}
		value := fmt.Sprintf("postgres://postgres@127.0.0.1:%d/postgres?sslmode=disable&connect_timeout=10", port)
		readyErr := waitReadyOrFatal(value, 15*time.Second, logPath)
		if readyErr != nil {
			stopPostgresProcess(pgCtl, data, serverCmd)
			_ = logFile.Close()
			logBody, _ := os.ReadFile(logPath)
			lastErr = fmt.Errorf("%w\n%s", readyErr, logBody)
			time.Sleep(200 * time.Millisecond)
			continue
		}
		var stopOnce sync.Once
		stop := func() {
			stopOnce.Do(func() {
				stopPostgresProcess(pgCtl, data, serverCmd)
				_ = logFile.Close()
				_ = os.RemoveAll(root)
			})
		}
		return value, stop, nil
	}
	_ = os.RemoveAll(root)
	return "", nil, fmt.Errorf("could not start PostgreSQL after retries: %w", lastErr)
}

func stopPostgresProcess(pgCtl, data string, cmd *exec.Cmd) {
	if cmd == nil || cmd.Process == nil {
		return
	}
	// pg_ctl stop only reads postmaster.pid and signals the running server; it
	// does not need the restricted token that pg_ctl start requires here.
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	stop := exec.CommandContext(ctx, pgCtl, "-D", data, "-m", "immediate", "-w", "stop")
	stop.Stdout = io.Discard
	stop.Stderr = io.Discard
	stopErr := stop.Run()
	cancel()
	if stopErr == nil {
		_ = cmd.Wait()
		return
	}
	_ = cmd.Process.Kill()
	_ = cmd.Wait()
}

func waitReadyOrFatal(dsn string, timeout time.Duration, logPath string) error {
	deadline := time.Now().Add(timeout)
	var last error
	for time.Now().Before(deadline) {
		db, err := sql.Open("postgres", dsn)
		if err == nil {
			ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
			last = db.PingContext(ctx)
			cancel()
			_ = db.Close()
			if last == nil {
				return nil
			}
		} else {
			last = err
		}
		if body, readErr := os.ReadFile(logPath); readErr == nil {
			text := string(body)
			if strings.Contains(text, "could not bind") ||
				strings.Contains(text, "could not create any TCP/IP sockets") ||
				strings.Contains(text, "database system is shut down") {
				return fmt.Errorf("PostgreSQL failed to start: %w\n%s", last, tail(text, 2000))
			}
		}
		time.Sleep(200 * time.Millisecond)
	}
	return fmt.Errorf("PostgreSQL did not become ready: %w", last)
}

func tail(text string, limit int) string {
	if len(text) <= limit {
		return text
	}
	return text[len(text)-limit:]
}

func freePort() (int, error) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return 0, err
	}
	defer listener.Close()
	return listener.Addr().(*net.TCPAddr).Port, nil
}

func replaceDatabase(dsn, name string) string {
	parsed, err := url.Parse(dsn)
	if err != nil {
		return dsn
	}
	parsed.Path = "/" + name
	query := parsed.Query()
	if query.Get("connect_timeout") == "" {
		query.Set("connect_timeout", "10")
	}
	parsed.RawQuery = query.Encode()
	return parsed.String()
}

func quoteIdentifier(value string) string {
	return `"` + strings.ReplaceAll(value, `"`, `""`) + `"`
}

func randomHex(bytes int) string {
	buffer := make([]byte, bytes)
	if _, err := rand.Read(buffer); err != nil {
		return fmt.Sprintf("%d", time.Now().UnixNano())
	}
	return hex.EncodeToString(buffer)
}

func exeName(name string) string {
	if runtime.GOOS == "windows" {
		return name + ".exe"
	}
	return name
}
