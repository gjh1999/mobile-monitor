// Command lanxi-server runs the LANXI P1 coordination service and its local
// administrative commands.
package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"flag"
	"fmt"
	"log"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/signal"
	"runtime"
	"syscall"
	"time"

	"lanxi/server/internal/api"
	"lanxi/server/internal/store"
)

const defaultQuotaBytes int64 = 15 << 30

func main() {
	if len(os.Args) < 2 {
		usage()
		os.Exit(2)
	}
	ctx := context.Background()
	var err error
	switch os.Args[1] {
	case "serve":
		err = runServe(ctx, os.Args[2:])
	case "migrate":
		err = runMigrate(ctx, os.Args[2:])
	case "admin":
		err = runAdmin(ctx, os.Args[2:])
	case "cleanup":
		err = runCleanup(ctx, os.Args[2:])
	case "version":
		fmt.Printf("lanxi-server p1 (%s)\n", runtime.Version())
	case "-h", "--help", "help":
		usage()
	default:
		usage()
		os.Exit(2)
	}
	if err != nil {
		log.Printf("error: %v", err)
		os.Exit(1)
	}
}

func usage() {
	fmt.Fprintln(os.Stderr, `lanxi-server p1

Usage:
  lanxi-server serve    -database-url URL -objects-dir DIR [-listen 127.0.0.1:0]
  lanxi-server migrate  -database-url URL
  lanxi-server admin create-tenant    -database-url URL -tenant ID
  lanxi-server admin create-workspace -database-url URL -tenant ID -workspace ID [-branch main] [-quota-bytes N]
  lanxi-server admin create-device    -database-url URL -tenant ID -device ID [-token T] [-workspace ID]
  lanxi-server admin add-member       -database-url URL -workspace ID -device ID
  lanxi-server cleanup  -database-url URL -objects-dir DIR -workspace ID [-keep-events -1] [-min-object-age 1h] [-temp-max-age 1h]
  lanxi-server version

Environment fallbacks: LANXI_DATABASE_URL, LANXI_OBJECTS_DIR, LANXI_LISTEN, LANXI_ADDRESS_FILE.`)
}

func runServe(ctx context.Context, args []string) error {
	fs := flag.NewFlagSet("serve", flag.ExitOnError)
	dsn := fs.String("database-url", os.Getenv("LANXI_DATABASE_URL"), "PostgreSQL connection string")
	objectsDir := fs.String("objects-dir", os.Getenv("LANXI_OBJECTS_DIR"), "immutable object root")
	listen := fs.String("listen", envOr("LANXI_LISTEN", "127.0.0.1:0"), "listen address; port 0 picks a free port")
	addressFile := fs.String("address-file", os.Getenv("LANXI_ADDRESS_FILE"), "write the bound base URL to this file")
	snapshotRetention := fs.Duration("snapshot-retention", 24*time.Hour, "fixed snapshot retention")
	manifestPageSize := fs.Int("manifest-page-size", 1000, "manifest entries per page")
	maxObjectBytes := fs.Int64("max-object-bytes", 512<<20, "maximum object size in bytes")
	diagnosticWorkspace := fs.String("diagnostic-workspace", "", "workspace for structural diagnostic samples")
	diagnosticEnd := fs.String("diagnostic-until", "", "RFC3339 deadline for diagnostic sampling")
	testFault := fs.String("test-fault", os.Getenv("LANXI_TEST_FAULT"), "test-only fault: after_object_before_tx or after_commit_before_response")
	holdBeforeObjectTx := fs.String("test-hold-object-before-tx", os.Getenv("LANXI_TEST_HOLD_OBJECT_BEFORE_TX"), "test-only: hold object upload before metadata commit until <path>.release exists")
	logLevel := fs.String("log-level", "info", "debug, info, warn or error")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *dsn == "" || *objectsDir == "" {
		return fmt.Errorf("serve requires -database-url and -objects-dir")
	}
	var diagnosticUntil time.Time
	if *diagnosticWorkspace != "" || *diagnosticEnd != "" {
		var err error
		diagnosticUntil, err = time.Parse(time.RFC3339, *diagnosticEnd)
		if err != nil || *diagnosticWorkspace == "" {
			return fmt.Errorf("diagnostic sampling requires -diagnostic-workspace and an RFC3339 -diagnostic-until")
		}
	}
	level := slog.LevelInfo
	switch *logLevel {
	case "debug":
		level = slog.LevelDebug
	case "warn":
		level = slog.LevelWarn
	case "error":
		level = slog.LevelError
	}
	logger := slog.New(slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: level}))

	db, err := store.Open(ctx, *dsn, store.Options{
		ObjectRoot:         *objectsDir,
		Logger:             logger,
		HoldBeforeObjectTx: *holdBeforeObjectTx,
	})
	if err != nil {
		return err
	}
	defer db.Close()

	var faultAfterObject, faultAfterCommit bool
	switch *testFault {
	case "":
	case "after_object_before_tx":
		faultAfterObject = true
	case "after_commit_before_response":
		faultAfterCommit = true
	default:
		return fmt.Errorf("unknown -test-fault %q", *testFault)
	}
	if faultAfterObject || faultAfterCommit {
		logger.Warn("TEST FAULT INJECTION ENABLED", "fault", *testFault)
	}
	if *holdBeforeObjectTx != "" {
		logger.Warn("TEST OBJECT HOLD ENABLED", "marker", *holdBeforeObjectTx)
	}

	handler := api.New(api.Options{
		Store:                          db,
		SnapshotRetention:              *snapshotRetention,
		ManifestPageSize:               *manifestPageSize,
		MaxObjectBytes:                 *maxObjectBytes,
		DiagnosticWorkspace:            *diagnosticWorkspace,
		DiagnosticUntil:                diagnosticUntil,
		Logger:                         logger,
		FaultAfterObjectBeforeTx:       faultAfterObject,
		FaultAfterCommitBeforeResponse: faultAfterCommit,
	}).Handler()

	listener, err := net.Listen("tcp", *listen)
	if err != nil {
		return err
	}
	baseURL := "http://" + listener.Addr().String()
	if *addressFile != "" {
		if err := os.WriteFile(*addressFile, []byte(baseURL+"\n"), 0o644); err != nil {
			_ = listener.Close()
			return fmt.Errorf("write address file: %w", err)
		}
	}
	fmt.Printf("lanxi-server listening on %s\n", baseURL)
	logger.Info("server listening", "address", listener.Addr().String(), "objects", *objectsDir)

	server := &http.Server{
		Handler:           handler,
		ReadHeaderTimeout: 10 * time.Second,
		ReadTimeout:       10 * time.Minute,
		WriteTimeout:      10 * time.Minute,
		IdleTimeout:       2 * time.Minute,
	}
	shutdownCtx, stop := signal.NotifyContext(ctx, os.Interrupt, syscall.SIGTERM)
	defer stop()

	serveErr := make(chan error, 1)
	go func() { serveErr <- server.Serve(listener) }()
	select {
	case err := <-serveErr:
		if err == http.ErrServerClosed {
			return nil
		}
		return err
	case <-shutdownCtx.Done():
		logger.Info("shutting down")
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		if err := server.Shutdown(ctx); err != nil {
			return err
		}
		return nil
	}
}

func runMigrate(ctx context.Context, args []string) error {
	fs := flag.NewFlagSet("migrate", flag.ExitOnError)
	dsn := fs.String("database-url", os.Getenv("LANXI_DATABASE_URL"), "PostgreSQL connection string")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *dsn == "" {
		return fmt.Errorf("migrate requires -database-url")
	}
	if err := store.MigrateURL(ctx, *dsn); err != nil {
		return err
	}
	fmt.Println("migrations applied")
	return nil
}

func runAdmin(ctx context.Context, args []string) error {
	if len(args) < 1 {
		return fmt.Errorf("admin requires a subcommand: create-tenant, create-workspace, create-device, add-member")
	}
	command, rest := args[0], args[1:]
	fs := flag.NewFlagSet("admin "+command, flag.ExitOnError)
	dsn := fs.String("database-url", os.Getenv("LANXI_DATABASE_URL"), "PostgreSQL connection string")
	tenant := fs.String("tenant", "tenant_default", "tenant ID")
	workspace := fs.String("workspace", "", "workspace ID")
	branch := fs.String("branch", "main", "registered branch")
	device := fs.String("device", "", "device ID")
	token := fs.String("token", "", "device bearer token (generated when empty)")
	quota := fs.Int64("quota-bytes", defaultQuotaBytes, "workspace quota in bytes")
	role := fs.String("role", "writer", "workspace member role")
	if err := fs.Parse(rest); err != nil {
		return err
	}
	if *dsn == "" {
		return fmt.Errorf("admin requires -database-url")
	}
	db, err := store.Open(ctx, *dsn, store.Options{ObjectRoot: os.TempDir() + string(os.PathSeparator) + "lanxi-admin-objects"})
	if err != nil {
		return err
	}
	defer db.Close()
	now := time.Now().UTC()

	switch command {
	case "create-tenant":
		if *tenant == "" {
			return fmt.Errorf("create-tenant requires -tenant")
		}
		if err := db.CreateTenant(ctx, *tenant, now); err != nil {
			return err
		}
		printJSON(map[string]any{"tenant_id": *tenant})
	case "create-workspace":
		if *workspace == "" {
			return fmt.Errorf("create-workspace requires -workspace")
		}
		if err := db.CreateTenant(ctx, *tenant, now); err != nil {
			return err
		}
		if err := db.CreateWorkspace(ctx, *tenant, *workspace, *branch, *quota, now); err != nil {
			return err
		}
		printJSON(map[string]any{"workspace_id": *workspace, "branch": *branch, "quota_bytes": *quota})
	case "create-device":
		if *device == "" {
			return fmt.Errorf("create-device requires -device")
		}
		tokenValue := *token
		if tokenValue == "" {
			generated, err := randomToken()
			if err != nil {
				return err
			}
			tokenValue = generated
		}
		if err := db.CreateTenant(ctx, *tenant, now); err != nil {
			return err
		}
		if err := db.CreateDevice(ctx, *tenant, *device, tokenValue, now); err != nil {
			return err
		}
		if *workspace != "" {
			if err := db.AddMember(ctx, *workspace, *device, *role); err != nil {
				return err
			}
		}
		output := map[string]any{"device_id": *device, "tenant_id": *tenant, "token": tokenValue}
		if *workspace != "" {
			output["workspace_id"] = *workspace
		}
		printJSON(output)
	case "add-member":
		if *workspace == "" || *device == "" {
			return fmt.Errorf("add-member requires -workspace and -device")
		}
		if err := db.AddMember(ctx, *workspace, *device, *role); err != nil {
			return err
		}
		printJSON(map[string]any{"workspace_id": *workspace, "device_id": *device, "role": *role})
	default:
		return fmt.Errorf("unknown admin subcommand %q", command)
	}
	return nil
}

func runCleanup(ctx context.Context, args []string) error {
	fs := flag.NewFlagSet("cleanup", flag.ExitOnError)
	dsn := fs.String("database-url", os.Getenv("LANXI_DATABASE_URL"), "PostgreSQL connection string")
	objectsDir := fs.String("objects-dir", os.Getenv("LANXI_OBJECTS_DIR"), "immutable object root")
	workspace := fs.String("workspace", "", "workspace ID")
	keepEvents := fs.Int64("keep-events", -1, "keep the newest N events; -1 keeps all")
	tempMaxAge := fs.Duration("temp-max-age", time.Hour, "remove upload temp files older than this")
	minObjectAge := fs.Duration("min-object-age", time.Hour, "do not purge objects uploaded within this window")
	if err := fs.Parse(args); err != nil {
		return err
	}
	if *dsn == "" || *objectsDir == "" || *workspace == "" {
		return fmt.Errorf("cleanup requires -database-url, -objects-dir and -workspace")
	}
	db, err := store.Open(ctx, *dsn, store.Options{ObjectRoot: *objectsDir})
	if err != nil {
		return err
	}
	defer db.Close()
	result, cleanupErr := db.Cleanup(ctx, *workspace, store.CleanupPolicy{
		KeepEvents:   *keepEvents,
		Now:          time.Now().UTC(),
		TempMaxAge:   *tempMaxAge,
		MinObjectAge: *minObjectAge,
	})
	if cleanupErr != nil {
		return cleanupErr
	}
	printJSON(result)
	return nil
}

func randomToken() (string, error) {
	buffer := make([]byte, 32)
	if _, err := rand.Read(buffer); err != nil {
		return "", err
	}
	return hex.EncodeToString(buffer), nil
}

func printJSON(value any) {
	encoder := json.NewEncoder(os.Stdout)
	encoder.SetIndent("", "  ")
	_ = encoder.Encode(value)
}

func envOr(key, fallback string) string {
	if value := os.Getenv(key); value != "" {
		return value
	}
	return fallback
}
