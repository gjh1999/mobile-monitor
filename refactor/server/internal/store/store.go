// Package store implements the PostgreSQL persistence layer for the P1 file
// synchronization protocol.
package store

import (
	"context"
	"database/sql"
	"fmt"
	"io"
	"log/slog"
	"sort"
	"strconv"
	"strings"
	"time"

	_ "github.com/lib/pq"

	"lanxi/server"
	"lanxi/server/internal/objectstore"
)

// Options configures a Store.
type Options struct {
	ObjectRoot   string
	Logger       *slog.Logger
	MaxOpenConns int
	// HoldBeforeObjectTx is a test-only marker path. After an object file is
	// durable and before its metadata transaction starts, PutObject writes the
	// marker and waits for "<marker>.release". The workspace file lock remains
	// held, so a concurrent cleanup in another process must wait.
	HoldBeforeObjectTx string
}

// Store holds the database pool and immutable object root.
type Store struct {
	db                 *sql.DB
	objects            *objectstore.Store
	log                *slog.Logger
	holdBeforeObjectTx string
}

// Open connects to PostgreSQL, verifies connectivity and applies migrations.
func Open(ctx context.Context, dsn string, opts Options) (*Store, error) {
	objects, err := objectstore.New(opts.ObjectRoot)
	if err != nil {
		return nil, fmt.Errorf("open object store: %w", err)
	}
	db, err := sql.Open("postgres", dsn)
	if err != nil {
		return nil, fmt.Errorf("open database: %w", err)
	}
	maxOpen := opts.MaxOpenConns
	if maxOpen <= 0 {
		maxOpen = 10
	}
	db.SetMaxOpenConns(maxOpen)
	db.SetMaxIdleConns(maxOpen)
	db.SetConnMaxLifetime(30 * time.Minute)
	if err := db.PingContext(ctx); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("ping database: %w", err)
	}
	logger := opts.Logger
	if logger == nil {
		logger = slog.New(slog.NewTextHandler(io.Discard, nil))
	}
	s := &Store{db: db, objects: objects, log: logger, holdBeforeObjectTx: opts.HoldBeforeObjectTx}
	if err := s.Migrate(ctx); err != nil {
		_ = db.Close()
		return nil, err
	}
	return s, nil
}

// MigrateURL applies migrations without opening an object root. It is used by
// the migrate subcommand.
func MigrateURL(ctx context.Context, dsn string) error {
	db, err := sql.Open("postgres", dsn)
	if err != nil {
		return err
	}
	defer db.Close()
	if err := db.PingContext(ctx); err != nil {
		return err
	}
	migrator := &Store{db: db, log: slog.New(slog.NewTextHandler(io.Discard, nil))}
	return migrator.Migrate(ctx)
}

// Close releases database connections.
func (s *Store) Close() error { return s.db.Close() }

// Ping verifies the database connection.
func (s *Store) Ping(ctx context.Context) error { return s.db.PingContext(ctx) }

// DB exposes the pool for admin tooling and integration fixtures.
func (s *Store) DB() *sql.DB { return s.db }

// Objects exposes the immutable object root.
func (s *Store) Objects() *objectstore.Store { return s.objects }

// Logger returns the store logger.
func (s *Store) Logger() *slog.Logger { return s.log }

// Migrate applies embedded SQL migrations in filename order. Each migration is
// recorded in schema_migrations and executed in its own transaction.
func (s *Store) Migrate(ctx context.Context) error {
	if _, err := s.db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS schema_migrations (version integer PRIMARY KEY, applied_at bigint NOT NULL)`); err != nil {
		return fmt.Errorf("create schema_migrations: %w", err)
	}
	applied := map[int]bool{}
	rows, err := s.db.QueryContext(ctx, `SELECT version FROM schema_migrations`)
	if err != nil {
		return fmt.Errorf("read schema_migrations: %w", err)
	}
	for rows.Next() {
		var version int
		if err := rows.Scan(&version); err != nil {
			_ = rows.Close()
			return err
		}
		applied[version] = true
	}
	if err := rows.Close(); err != nil {
		return err
	}

	entries, err := server.Migrations.ReadDir("migrations")
	if err != nil {
		return fmt.Errorf("read embedded migrations: %w", err)
	}
	names := make([]string, 0, len(entries))
	for _, entry := range entries {
		if !entry.IsDir() && strings.HasSuffix(entry.Name(), ".sql") {
			names = append(names, entry.Name())
		}
	}
	sort.Strings(names)
	for _, name := range names {
		version, err := migrationVersion(name)
		if err != nil {
			return err
		}
		if applied[version] {
			continue
		}
		body, err := server.Migrations.ReadFile("migrations/" + name)
		if err != nil {
			return err
		}
		tx, err := s.db.BeginTx(ctx, nil)
		if err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, string(body)); err != nil {
			_ = tx.Rollback()
			return fmt.Errorf("apply migration %s: %w", name, err)
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO schema_migrations(version, applied_at) VALUES ($1, $2)`, version, time.Now().Unix()); err != nil {
			_ = tx.Rollback()
			return fmt.Errorf("record migration %s: %w", name, err)
		}
		if err := tx.Commit(); err != nil {
			return fmt.Errorf("commit migration %s: %w", name, err)
		}
		s.log.Info("migration applied", "file", name, "version", version)
	}
	return nil
}

func migrationVersion(name string) (int, error) {
	prefix, _, ok := strings.Cut(name, "_")
	if !ok {
		return 0, fmt.Errorf("migration %q has no version prefix", name)
	}
	version, err := strconv.Atoi(prefix)
	if err != nil {
		return 0, fmt.Errorf("migration %q has invalid version: %w", name, err)
	}
	return version, nil
}

func unix(now time.Time) int64 { return now.UTC().Unix() }
