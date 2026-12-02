package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"

	"lanxi/server/internal/protocol"
)

// CleanupPolicy controls retention reclamation. KeepEvents < 0 leaves the
// event history untouched; otherwise the newest KeepEvents events are kept and
// older events are removed.
type CleanupPolicy struct {
	KeepEvents int64
	Now        time.Time
	TempMaxAge time.Duration
	// MinObjectAge protects recently uploaded objects from reclamation. It
	// covers the interval between a successful upload and the following
	// manifest/receipt reference. Zero means no age protection.
	MinObjectAge time.Duration
}

// CleanupResult records the effects of one cleanup pass.
type CleanupResult struct {
	ExpiredSnapshots   int      `json:"expired_snapshots"`
	DeletedEvents      int64    `json:"deleted_events"`
	DeletedVersions    int64    `json:"deleted_versions"`
	PurgedObjects      []string `json:"purged_objects"`
	PurgedBytes        int64    `json:"purged_bytes"`
	RemovedOrphanFiles int      `json:"removed_orphan_files"`
	RemovedTempFiles   int      `json:"removed_temp_files"`
}

// Cleanup expires old snapshots, trims replay history, and purges objects that
// are no longer referenced by the manifest, a retained event, or a live
// snapshot. Object file deletion happens after the metadata transaction commits.
func (s *Store) Cleanup(ctx context.Context, workspaceID string, policy CleanupPolicy) (*CleanupResult, *Error) {
	if policy.KeepEvents < -1 {
		return nil, NewError("bad_request", "keep_events must be -1 or greater.", false, nil)
	}
	unlock := s.objects.Lock(workspaceID)
	defer unlock()

	conn, releaseFileLock, lockErr := s.lockWorkspaceFiles(ctx, workspaceID)
	if lockErr != nil {
		return nil, lockErr
	}
	defer releaseFileLock()

	tx, err := conn.BeginTx(ctx, nil)
	if err != nil {
		return nil, internalError("begin cleanup", err)
	}
	defer func() { _ = tx.Rollback() }()

	var usedBytes int64
	if err := tx.QueryRowContext(ctx,
		`SELECT used_bytes FROM workspaces WHERE workspace_id = $1 FOR UPDATE`,
		workspaceID,
	).Scan(&usedBytes); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("forbidden", fmt.Sprintf("Workspace %s does not exist.", workspaceID), false, nil)
		}
		return nil, internalError("lock workspace for cleanup", err)
	}

	result := &CleanupResult{PurgedObjects: []string{}}
	nowUnix := unix(policy.Now)
	if _, err := tx.ExecContext(ctx,
		`DELETE FROM diagnostic_samples WHERE workspace_id = $1 AND expires_at <= $2`,
		workspaceID, nowUnix,
	); err != nil {
		return nil, internalError("expire diagnostic samples", err)
	}
	minCreated := nowUnix
	if policy.MinObjectAge > 0 {
		minCreated = nowUnix - int64(policy.MinObjectAge/time.Second)
	}

	expired, err := tx.ExecContext(ctx,
		`DELETE FROM workspace_snapshots WHERE workspace_id = $1 AND retention_until <= $2`,
		workspaceID, nowUnix,
	)
	if err != nil {
		return nil, internalError("expire snapshots", err)
	}
	if affected, _ := expired.RowsAffected(); affected > 0 {
		result.ExpiredSnapshots = int(affected)
	}

	floorSeq := int64(0)
	var headSeq int64
	if err := tx.QueryRowContext(ctx,
		`SELECT head_seq, history_floor_seq FROM workspace_streams WHERE workspace_id = $1 AND stream = $2 FOR UPDATE`,
		workspaceID, protocol.StreamFiles,
	).Scan(&headSeq, &floorSeq); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, NewError("bad_request", fmt.Sprintf("Workspace %s has no files stream.", workspaceID), false, nil)
		}
		return nil, internalError("read stream for cleanup", err)
	}

	if policy.KeepEvents >= 0 {
		cutoff := headSeq - policy.KeepEvents
		if cutoff < 0 {
			cutoff = 0
		}
		if cutoff > floorSeq {
			deletedEvents, err := tx.ExecContext(ctx,
				`DELETE FROM sync_events WHERE workspace_id = $1 AND stream = $2 AND seq <= $3`,
				workspaceID, protocol.StreamFiles, cutoff,
			)
			if err != nil {
				return nil, internalError("delete event history", err)
			}
			if affected, _ := deletedEvents.RowsAffected(); affected > 0 {
				result.DeletedEvents = affected
			}
			deletedVersions, err := tx.ExecContext(ctx,
				`DELETE FROM file_versions fv
				  WHERE fv.workspace_id = $1 AND fv.event_seq <= $2
				    AND NOT EXISTS (
				        SELECT 1 FROM workspace_files wf
				         WHERE wf.workspace_id = fv.workspace_id AND wf.path = fv.path AND wf.version = fv.version
				    )`,
				workspaceID, cutoff,
			)
			if err != nil {
				return nil, internalError("delete old file versions", err)
			}
			if affected, _ := deletedVersions.RowsAffected(); affected > 0 {
				result.DeletedVersions = affected
			}
			if _, err := tx.ExecContext(ctx,
				`UPDATE workspace_streams SET history_floor_seq = $3 WHERE workspace_id = $1 AND stream = $2`,
				workspaceID, protocol.StreamFiles, cutoff,
			); err != nil {
				return nil, internalError("advance history floor", err)
			}
			floorSeq = cutoff
		}
	}

	rows, err := tx.QueryContext(ctx,
		`SELECT o.sha256, o.size
		   FROM objects o
		  WHERE o.workspace_id = $1 AND o.state = 'ready'
		    AND o.created_at <= $5
		    AND NOT EXISTS (
		        SELECT 1 FROM workspace_files wf
		         WHERE wf.workspace_id = o.workspace_id AND wf.sha256 = o.sha256 AND wf.deleted = false
		    )
		    AND NOT EXISTS (
		        SELECT 1 FROM sync_events e
		         WHERE e.workspace_id = o.workspace_id AND e.stream = $2
		           AND e.seq > $3 AND e.deleted = false AND e.sha256 = o.sha256
		    )
		    AND NOT EXISTS (
		        SELECT 1
		          FROM snapshot_entries se
		          JOIN workspace_snapshots ss
		            ON ss.workspace_id = se.workspace_id AND ss.snapshot_id = se.snapshot_id
		         WHERE se.workspace_id = o.workspace_id AND se.sha256 = o.sha256
		           AND se.deleted = false AND ss.retention_until > $4
		    )`,
		workspaceID, protocol.StreamFiles, floorSeq, nowUnix, minCreated,
	)
	if err != nil {
		return nil, internalError("find reclaimable objects", err)
	}
	type purge struct {
		sha  string
		size int64
	}
	var purgeList []purge
	for rows.Next() {
		var item purge
		if err := rows.Scan(&item.sha, &item.size); err != nil {
			_ = rows.Close()
			return nil, internalError("scan reclaimable object", err)
		}
		purgeList = append(purgeList, item)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return nil, internalError("iterate reclaimable objects", err)
	}
	_ = rows.Close()

	var purgedBytes int64
	for _, item := range purgeList {
		if _, err := tx.ExecContext(ctx,
			`UPDATE objects SET state = 'purged', purged_at = $3 WHERE workspace_id = $1 AND sha256 = $2 AND state = 'ready'`,
			workspaceID, item.sha, nowUnix,
		); err != nil {
			return nil, internalError("mark object purged", err)
		}
		result.PurgedObjects = append(result.PurgedObjects, item.sha)
		purgedBytes += item.size
	}
	if purgedBytes > 0 {
		if _, err := tx.ExecContext(ctx,
			`UPDATE workspaces SET used_bytes = GREATEST(used_bytes - $2, 0) WHERE workspace_id = $1`,
			workspaceID, purgedBytes,
		); err != nil {
			return nil, internalError("release purged bytes", err)
		}
	}
	result.PurgedBytes = purgedBytes

	if err := tx.Commit(); err != nil {
		return nil, internalError("commit cleanup", err)
	}

	// File deletion is best effort after the authoritative metadata change.
	purgedSet := make(map[string]bool, len(purgeList))
	for _, item := range purgeList {
		purgedSet[item.sha] = true
		if err := s.objects.Delete(workspaceID, item.sha); err != nil {
			s.log.Warn("failed to delete purged object file", "workspace", workspaceID, "sha256", item.sha, "error", err)
		}
	}
	// Reclaim object files with no ready metadata row. The workspace lock held
	// for this call prevents an upload from being in flight.
	readyRows, err := conn.QueryContext(ctx,
		`SELECT sha256 FROM objects WHERE workspace_id = $1 AND state = 'ready'`, workspaceID)
	if err == nil {
		ready := map[string]bool{}
		for readyRows.Next() {
			var hash string
			if scanErr := readyRows.Scan(&hash); scanErr == nil {
				ready[hash] = true
			}
		}
		_ = readyRows.Close()
		if files, listErr := s.objects.ListHashes(workspaceID); listErr == nil {
			for _, file := range files {
				if ready[file] || purgedSet[file] {
					continue
				}
				if deleteErr := s.objects.Delete(workspaceID, file); deleteErr == nil {
					result.RemovedOrphanFiles++
				}
			}
		}
	} else {
		s.log.Warn("failed to list ready objects for orphan cleanup", "error", err)
	}
	if policy.TempMaxAge > 0 {
		removed, err := s.objects.CleanTemp(policy.TempMaxAge, policy.Now)
		if err != nil {
			s.log.Warn("failed to clean temporary uploads", "error", err)
		} else {
			result.RemovedTempFiles = removed
		}
	}
	return result, nil
}

// SnapshotExists reports whether an unexpired snapshot exists. Used by tests.
func (s *Store) SnapshotExists(ctx context.Context, workspaceID, snapshotID string, now time.Time) (bool, error) {
	var count int
	err := s.db.QueryRowContext(ctx,
		`SELECT COUNT(*) FROM workspace_snapshots WHERE workspace_id = $1 AND snapshot_id = $2 AND retention_until > $3`,
		workspaceID, snapshotID, unix(now),
	).Scan(&count)
	return count > 0, err
}
