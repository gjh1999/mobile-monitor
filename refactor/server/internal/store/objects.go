package store

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	"lanxi/server/internal/objectstore"
)

// PutObject persists content and records its metadata. The file is durable
// before the metadata transaction commits. Uploads and reclamation are
// serialized per workspace both in-process and across processes.
func (s *Store) PutObject(ctx context.Context, workspaceID, hash string, size int64, reader io.Reader, now time.Time) (bool, *Error) {
	unlock := s.objects.Lock(workspaceID)
	defer unlock()

	conn, releaseFileLock, lockErr := s.lockWorkspaceFiles(ctx, workspaceID)
	if lockErr != nil {
		return false, lockErr
	}
	defer releaseFileLock()

	created, err := s.objects.Put(workspaceID, hash, size, reader)
	if errors.Is(err, objectstore.ErrHashMismatch) {
		return false, NewError("object_hash_mismatch", "Uploaded bytes do not match the SHA-256 in the request path.", false, map[string]any{"sha256": hash})
	}
	if errors.Is(err, objectstore.ErrSizeMismatch) {
		return false, NewError("object_hash_mismatch", "Uploaded bytes do not match the declared length.", false, map[string]any{"sha256": hash, "size": size})
	}
	if err != nil {
		return false, internalError("store object", err)
	}

	if s.holdBeforeObjectTx != "" {
		if err := s.holdBeforeObjectMetadata(ctx); err != nil {
			return false, internalError("test hold before object metadata", err)
		}
	}

	tx, err := conn.BeginTx(ctx, nil)
	if err != nil {
		return false, internalError("begin object transaction", err)
	}
	defer func() { _ = tx.Rollback() }()

	var usedBytes, quotaBytes int64
	if err := tx.QueryRowContext(ctx,
		`SELECT used_bytes, quota_bytes FROM workspaces WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&usedBytes, &quotaBytes); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return false, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return false, internalError("lock workspace for object", err)
	}

	var storedSize int64
	var state string
	err = tx.QueryRowContext(ctx,
		`SELECT size, state FROM objects WHERE workspace_id = $1 AND sha256 = $2 FOR UPDATE`,
		workspaceID, hash,
	).Scan(&storedSize, &state)
	switch {
	case errors.Is(err, sql.ErrNoRows):
		if size > quotaBytes-usedBytes {
			_ = s.objects.Delete(workspaceID, hash)
			return false, storageExhausted(usedBytes, quotaBytes, size, hash)
		}
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO objects(workspace_id, sha256, size, state, created_at) VALUES ($1, $2, $3, 'ready', $4)`,
			workspaceID, hash, size, unix(now),
		); err != nil {
			return false, internalError("insert object metadata", err)
		}
		if _, err := tx.ExecContext(ctx,
			`UPDATE workspaces SET used_bytes = used_bytes + $2 WHERE workspace_id = $1`,
			workspaceID, size,
		); err != nil {
			return false, internalError("reserve object bytes", err)
		}
		created = true
	case err != nil:
		return false, internalError("read object metadata", err)
	case state == "ready":
		if storedSize != size {
			return false, NewError("object_hash_mismatch", "Stored object length differs from the declared length.", false, map[string]any{"sha256": hash, "stored_size": storedSize, "size": size})
		}
		created = false
	default: // purged, now durable again
		if size > quotaBytes-usedBytes {
			_ = s.objects.Delete(workspaceID, hash)
			return false, storageExhausted(usedBytes, quotaBytes, size, hash)
		}
		if _, err := tx.ExecContext(ctx,
			`UPDATE objects SET state = 'ready', purged_at = NULL, size = $3, created_at = $4 WHERE workspace_id = $1 AND sha256 = $2`,
			workspaceID, hash, size, unix(now),
		); err != nil {
			return false, internalError("reactivate object metadata", err)
		}
		if _, err := tx.ExecContext(ctx,
			`UPDATE workspaces SET used_bytes = used_bytes + $2 WHERE workspace_id = $1`,
			workspaceID, size,
		); err != nil {
			return false, internalError("reserve reactivated object bytes", err)
		}
		created = true
	}

	if err := tx.Commit(); err != nil {
		return false, internalError("commit object metadata", err)
	}
	return created, nil
}

func storageExhausted(used, quota, requested int64, hash string) *Error {
	return NewError("storage_exhausted", "Workspace quota or free space is insufficient for this object.", true, map[string]any{
		"sha256":          hash,
		"used_bytes":      used,
		"quota_bytes":     quota,
		"requested_bytes": requested,
	})
}

// GetObject checks metadata, verifies the stored bytes and returns an open file.
// A purged object yields 410 object_expired without the snapshot details; the
// HTTP layer adds the fixed snapshot pointer.
func (s *Store) GetObject(ctx context.Context, workspaceID, hash string) (*os.File, int64, *Error) {
	var size int64
	var state string
	err := s.db.QueryRowContext(ctx,
		`SELECT size, state FROM objects WHERE workspace_id = $1 AND sha256 = $2`,
		workspaceID, hash,
	).Scan(&size, &state)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, 0, NewError("object_not_found", "Object was never uploaded.", false, map[string]any{"sha256": hash})
	}
	if err != nil {
		return nil, 0, internalError("read object metadata", err)
	}
	if state != "ready" {
		return nil, 0, NewError("object_expired", "Object has been purged and is no longer served.", false, map[string]any{"sha256": hash})
	}
	file, actualSize, err := s.objects.Open(workspaceID, hash)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, 0, NewError("object_expired", "Object bytes are no longer available.", false, map[string]any{"sha256": hash})
		}
		return nil, 0, internalError("open object bytes", err)
	}
	if actualSize != size {
		_ = file.Close()
		return nil, 0, internalError("object size check", fmt.Errorf("stored size %d differs from metadata %d", actualSize, size))
	}
	return file, actualSize, nil
}

// ObjectState returns metadata for tests and evidence dumps.
func (s *Store) ObjectState(ctx context.Context, workspaceID, hash string) (size int64, state string, found bool, err error) {
	err = s.db.QueryRowContext(ctx,
		`SELECT size, state FROM objects WHERE workspace_id = $1 AND sha256 = $2`,
		workspaceID, hash,
	).Scan(&size, &state)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, "", false, nil
	}
	return size, state, err == nil, err
}

// lockWorkspaceFiles takes a PostgreSQL session advisory lock for one
// workspace. It is shared by every process that mutates the workspace object
// directory: uploads hold it from before the file write until after the
// metadata commit; cleanup holds it from before its reclamation transaction
// until physical deletions finish. The connection is closed on release, which
// also releases the lock if a process dies.
func (s *Store) lockWorkspaceFiles(ctx context.Context, workspaceID string) (*sql.Conn, func(), *Error) {
	conn, err := s.db.Conn(ctx)
	if err != nil {
		return nil, nil, internalError("acquire file lock connection", err)
	}
	if _, err := conn.ExecContext(ctx, `SELECT pg_advisory_lock(hashtext($1)::bigint)`, workspaceID); err != nil {
		// The lock state is unknown. Discard the physical session instead of
		// returning a possibly locked connection to the pool.
		discardConn(conn)
		return nil, nil, internalError("acquire workspace file lock", err)
	}
	release := func() {
		unlockCtx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		var unlocked bool
		err := conn.QueryRowContext(unlockCtx, `SELECT pg_advisory_unlock(hashtext($1)::bigint)`, workspaceID).Scan(&unlocked)
		if err != nil {
			// Conn.Close only returns the session to the pool; a failed or
			// canceled unlock must close the physical session so PostgreSQL
			// releases any advisory lock still held on it.
			discardConn(conn)
			return
		}
		_ = conn.Close()
	}
	return conn, release, nil
}

func discardConn(conn *sql.Conn) {
	_ = conn.Raw(func(any) error { return driver.ErrBadConn })
}

// holdBeforeObjectMetadata is a test-only pause between the durable object
// write and the metadata transaction. The file lock is still held.
func (s *Store) holdBeforeObjectMetadata(ctx context.Context) error {
	marker := s.holdBeforeObjectTx
	if err := os.WriteFile(marker, []byte("object-file-durable\n"), 0o644); err != nil {
		return err
	}
	releasePath := marker + ".release"
	ticker := time.NewTicker(25 * time.Millisecond)
	defer ticker.Stop()
	for {
		if _, err := os.Stat(releasePath); err == nil {
			return nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-ticker.C:
		}
	}
}
