package store

import (
	"context"
	"database/sql"
	"encoding/base64"
	"errors"
	"fmt"
	"net/url"
	"strings"
	"time"

	"lanxi/server/internal/protocol"
)

const (
	defaultManifestPageSize = 1000
	maxManifestPageSize     = 5000
)

type snapshotInfo struct {
	ID             string
	Seq            int64
	HeadSeq        int64
	RetentionUntil int64
}

// Manifest returns a page of a fixed snapshot. An empty snapshot_id creates or
// reuses a snapshot at the current files head.
func (s *Store) Manifest(ctx context.Context, workspaceID, branch, snapshotID, cursor string, pageSize int, now time.Time, retention time.Duration) (*protocol.ManifestResponse, *Error) {
	if pageSize <= 0 {
		pageSize = defaultManifestPageSize
	}
	if pageSize > maxManifestPageSize {
		pageSize = maxManifestPageSize
	}
	afterPath, err := decodeCursor(cursor)
	if err != nil {
		return nil, NewError("bad_request", "cursor is not a valid opaque snapshot cursor.", false, nil)
	}

	if snapshotID == "" {
		created, snapshotErr := s.createOrReuseSnapshotAtHead(ctx, workspaceID, now, retention)
		if snapshotErr != nil {
			return nil, snapshotErr
		}
		snapshotID = created.ID
	}

	// Serialize the page read with cleanup. The workspace share lock makes a
	// concurrent cleanup (which takes FOR UPDATE) wait until this read commits.
	tx, err := s.db.BeginTx(ctx, &sql.TxOptions{Isolation: sql.LevelRepeatableRead})
	if err != nil {
		return nil, internalError("begin manifest read", err)
	}
	defer func() { _ = tx.Rollback() }()
	var one int
	if err := tx.QueryRowContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR SHARE`, workspaceID).Scan(&one); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for manifest read", err)
	}
	snapshot, snapshotErr := s.loadSnapshot(ctx, tx, workspaceID, snapshotID, now)
	if snapshotErr != nil {
		return nil, snapshotErr
	}
	entries, hasMore, nextPath, pageErr := s.readSnapshotPage(ctx, tx, workspaceID, snapshot.ID, afterPath, pageSize)
	if pageErr != nil {
		return nil, pageErr
	}
	var nextCursor *string
	if hasMore {
		encoded := base64.RawURLEncoding.EncodeToString([]byte(nextPath))
		nextCursor = &encoded
	}
	headSeq, headErr := s.currentHead(ctx, tx, workspaceID, protocol.StreamFiles)
	if headErr != nil {
		return nil, headErr
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit manifest read", err)
	}
	return &protocol.ManifestResponse{
		WorkspaceID:    workspaceID,
		Branch:         branch,
		SnapshotID:     snapshot.ID,
		SnapshotSeq:    snapshot.Seq,
		HeadSeq:        headSeq,
		RetentionUntil: snapshot.RetentionUntil,
		Entries:        entries,
		NextCursor:     nextCursor,
	}, nil
}

type sqlQueryer interface {
	QueryRowContext(ctx context.Context, query string, args ...any) *sql.Row
	QueryContext(ctx context.Context, query string, args ...any) (*sql.Rows, error)
}

// SnapshotAtHead returns an unexpired snapshot of the current manifest. It is
// used as the recovery pointer when an object has been purged.
func (s *Store) SnapshotAtHead(ctx context.Context, workspaceID string, now time.Time, retention time.Duration) (*protocol.SnapshotRef, *Error) {
	snapshot, err := s.createOrReuseSnapshotAtHead(ctx, workspaceID, now, retention)
	if err != nil {
		return nil, err
	}
	return &protocol.SnapshotRef{
		SnapshotID:     snapshot.ID,
		SnapshotSeq:    snapshot.Seq,
		RetentionUntil: snapshot.RetentionUntil,
		ManifestURL:    manifestURL(workspaceID),
	}, nil
}

// EnsureSnapshotAtOrAfter returns an unexpired snapshot with
// snapshot_seq >= afterSeq, creating one at the current head when necessary.
func (s *Store) EnsureSnapshotAtOrAfter(ctx context.Context, workspaceID string, afterSeq int64, now time.Time, retention time.Duration) (*protocol.SnapshotRef, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin snapshot", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID); err != nil {
		return nil, internalError("lock workspace for snapshot", err)
	}
	var snapshot snapshotInfo
	err = tx.QueryRowContext(ctx,
		`SELECT snapshot_id, snapshot_seq, head_seq, retention_until
		   FROM workspace_snapshots
		  WHERE workspace_id = $1 AND snapshot_seq >= $2 AND retention_until > $3
		  ORDER BY snapshot_seq DESC LIMIT 1`,
		workspaceID, afterSeq, unix(now),
	).Scan(&snapshot.ID, &snapshot.Seq, &snapshot.HeadSeq, &snapshot.RetentionUntil)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return nil, internalError("find snapshot", err)
	}
	if errors.Is(err, sql.ErrNoRows) {
		created, createErr := s.createSnapshotAtHeadTx(ctx, tx, workspaceID, now, retention)
		if createErr != nil {
			return nil, createErr
		}
		snapshot = *created
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit snapshot", err)
	}
	return &protocol.SnapshotRef{
		SnapshotID:     snapshot.ID,
		SnapshotSeq:    snapshot.Seq,
		RetentionUntil: snapshot.RetentionUntil,
		ManifestURL:    manifestURL(workspaceID),
	}, nil
}

func (s *Store) createOrReuseSnapshotAtHead(ctx context.Context, workspaceID string, now time.Time, retention time.Duration) (*snapshotInfo, *Error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin manifest snapshot", err)
	}
	defer func() { _ = tx.Rollback() }()
	if _, err := tx.ExecContext(ctx, `SELECT 1 FROM workspaces WHERE workspace_id = $1 FOR UPDATE`, workspaceID); err != nil {
		return nil, internalError("lock workspace for manifest", err)
	}
	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2`,
		workspaceID, protocol.StreamFiles,
	).Scan(&headSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("bad_request", fmt.Sprintf("Workspace %s has no files stream.", workspaceID), false, nil)
		}
		return nil, internalError("read head for manifest", err)
	}
	var snapshot snapshotInfo
	err = tx.QueryRowContext(ctx,
		`SELECT snapshot_id, snapshot_seq, head_seq, retention_until
		   FROM workspace_snapshots WHERE workspace_id = $1 AND snapshot_seq = $2`,
		workspaceID, headSeq,
	).Scan(&snapshot.ID, &snapshot.Seq, &snapshot.HeadSeq, &snapshot.RetentionUntil)
	if err == nil && snapshot.RetentionUntil > unix(now) {
		return &snapshot, nil
	}
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return nil, internalError("read existing snapshot", err)
	}
	if err == nil {
		if _, err := tx.ExecContext(ctx,
			`DELETE FROM workspace_snapshots WHERE workspace_id = $1 AND snapshot_id = $2`,
			workspaceID, snapshot.ID,
		); err != nil {
			return nil, internalError("remove expired snapshot", err)
		}
	}
	created, createErr := s.createSnapshotAtHeadTx(ctx, tx, workspaceID, now, retention)
	if createErr != nil {
		return nil, createErr
	}
	if err := tx.Commit(); err != nil {
		return nil, internalError("commit manifest snapshot", err)
	}
	return created, nil
}

func (s *Store) createSnapshotAtHeadTx(ctx context.Context, tx *sql.Tx, workspaceID string, now time.Time, retention time.Duration) (*snapshotInfo, *Error) {
	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2 FOR UPDATE`,
		workspaceID, protocol.StreamFiles,
	).Scan(&headSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("bad_request", fmt.Sprintf("Workspace %s has no files stream.", workspaceID), false, nil)
		}
		return nil, internalError("read head for snapshot", err)
	}
	snapshotID := snapshotIDFor(workspaceID, headSeq)
	retentionUntil := unix(now) + int64(retention/time.Second)
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO workspace_snapshots(workspace_id, snapshot_id, snapshot_seq, head_seq, retention_until, created_at)
		 VALUES ($1,$2,$3,$4,$5,$6)
		 ON CONFLICT (workspace_id, snapshot_id) DO UPDATE
		 SET snapshot_seq = EXCLUDED.snapshot_seq,
		     head_seq = EXCLUDED.head_seq,
		     retention_until = EXCLUDED.retention_until,
		     created_at = EXCLUDED.created_at`,
		workspaceID, snapshotID, headSeq, headSeq, retentionUntil, unix(now),
	); err != nil {
		return nil, internalError("insert snapshot", err)
	}
	if _, err := tx.ExecContext(ctx,
		`DELETE FROM snapshot_entries WHERE workspace_id = $1 AND snapshot_id = $2`,
		workspaceID, snapshotID,
	); err != nil {
		return nil, internalError("reset snapshot entries", err)
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO snapshot_entries(workspace_id, snapshot_id, path, version, sha256, size, deleted)
		 SELECT workspace_id, $2, path, version, sha256, size, deleted
		   FROM workspace_files WHERE workspace_id = $1`,
		workspaceID, snapshotID,
	); err != nil {
		return nil, internalError("copy snapshot entries", err)
	}
	return &snapshotInfo{ID: snapshotID, Seq: headSeq, HeadSeq: headSeq, RetentionUntil: retentionUntil}, nil
}

func (s *Store) loadSnapshot(ctx context.Context, q sqlQueryer, workspaceID, snapshotID string, now time.Time) (*snapshotInfo, *Error) {
	var snapshot snapshotInfo
	err := q.QueryRowContext(ctx,
		`SELECT snapshot_id, snapshot_seq, head_seq, retention_until
		   FROM workspace_snapshots WHERE workspace_id = $1 AND snapshot_id = $2`,
		workspaceID, snapshotID,
	).Scan(&snapshot.ID, &snapshot.Seq, &snapshot.HeadSeq, &snapshot.RetentionUntil)
	if errors.Is(err, sql.ErrNoRows) || (err == nil && snapshot.RetentionUntil <= unix(now)) {
		headSeq, headErr := s.currentHead(ctx, q, workspaceID, protocol.StreamFiles)
		if headErr != nil {
			return nil, headErr
		}
		return nil, NewError("snapshot_expired", fmt.Sprintf("Snapshot %s is no longer retained.", snapshotID), false, map[string]any{
			"head_seq":     headSeq,
			"manifest_url": manifestURL(workspaceID),
		})
	}
	if err != nil {
		return nil, internalError("read snapshot", err)
	}
	return &snapshot, nil
}

func (s *Store) readSnapshotPage(ctx context.Context, q sqlQueryer, workspaceID, snapshotID, afterPath string, pageSize int) ([]protocol.ManifestEntry, bool, string, *Error) {
	rows, err := q.QueryContext(ctx,
		`SELECT path, version, sha256, size, deleted
		   FROM snapshot_entries
		  WHERE workspace_id = $1 AND snapshot_id = $2 AND path COLLATE "C" > $3
		  ORDER BY path COLLATE "C"
		  LIMIT $4`,
		workspaceID, snapshotID, afterPath, pageSize+1,
	)
	if err != nil {
		return nil, false, "", internalError("read snapshot entries", err)
	}
	defer rows.Close()
	entries := make([]protocol.ManifestEntry, 0, pageSize)
	var lastPath string
	hasMore := false
	for rows.Next() {
		if len(entries) == pageSize {
			hasMore = true
			break
		}
		var entry protocol.ManifestEntry
		var sha sql.NullString
		if err := rows.Scan(&entry.Path, &entry.Version, &sha, &entry.Size, &entry.Deleted); err != nil {
			return nil, false, "", internalError("scan snapshot entry", err)
		}
		if sha.Valid {
			value := sha.String
			entry.SHA256 = &value
		}
		lastPath = entry.Path
		entries = append(entries, entry)
	}
	if err := rows.Err(); err != nil {
		return nil, false, "", internalError("iterate snapshot entries", err)
	}
	return entries, hasMore, lastPath, nil
}

func (s *Store) currentHead(ctx context.Context, q sqlQueryer, workspaceID, stream string) (int64, *Error) {
	var head int64
	err := q.QueryRowContext(ctx,
		`SELECT head_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2`,
		workspaceID, stream,
	).Scan(&head)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, NewError("bad_request", fmt.Sprintf("Workspace %s has no %s stream.", workspaceID, stream), false, nil)
	}
	if err != nil {
		return 0, internalError("read head", err)
	}
	return head, nil
}

func decodeCursor(cursor string) (string, error) {
	if cursor == "" {
		return "", nil
	}
	decoded, err := base64.RawURLEncoding.DecodeString(cursor)
	if err != nil {
		return "", err
	}
	return string(decoded), nil
}

func manifestURL(workspaceID string) string {
	return "/api/v1/workspaces/" + url.PathEscape(workspaceID) + "/manifest"
}

func snapshotIDFor(workspaceID string, seq int64) string {
	short := strings.TrimPrefix(workspaceID, "workspace_")
	if short == "" {
		short = workspaceID
	}
	return fmt.Sprintf("snap_%s_%d", short, seq)
}
