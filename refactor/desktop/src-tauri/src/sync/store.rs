//! 本机 SQLite 状态：待传队列、应用记录、路径基线、连续游标、ACK 与冲突。
//!
//! 所有会影响恢复判断的写入都在单个 SQLite 事务内完成；`synchronous=FULL`
//! 保证事务提交后才认为结果持久化。

use crate::error::{Result, SyncError};
use crate::json::Value;
use crate::protocol::Lease;
use crate::sqlite::{Connection, SqlValue};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const STREAM_FILES: &str = "files";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS path_state (
  path TEXT PRIMARY KEY,
  version INTEGER NOT NULL,
  sha256 TEXT,
  size INTEGER NOT NULL DEFAULT 0,
  deleted INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pending_uploads (
  operation_id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  device_id TEXT NOT NULL,
  branch TEXT NOT NULL,
  op_type TEXT NOT NULL,
  path TEXT NOT NULL,
  from_path TEXT,
  from_base_version INTEGER,
  base_version INTEGER NOT NULL,
  sha256 TEXT,
  size INTEGER NOT NULL DEFAULT 0,
  request_digest TEXT NOT NULL,
  status TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS pending_path_idx ON pending_uploads(path, status);
CREATE TABLE IF NOT EXISTS applications (
  event_key TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  stream TEXT NOT NULL,
  event_id TEXT NOT NULL,
  event_seq INTEGER NOT NULL,
  path TEXT NOT NULL,
  event_json TEXT NOT NULL,
  expected_exists INTEGER NOT NULL,
  expected_version INTEGER,
  expected_sha256 TEXT,
  target_exists INTEGER NOT NULL,
  target_version INTEGER NOT NULL,
  target_sha256 TEXT,
  target_size INTEGER NOT NULL,
  phase TEXT NOT NULL,
  local_copy TEXT,
  remote_copy TEXT,
  conflict_remote_deleted INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS applications_seq_idx ON applications(event_seq);
CREATE TABLE IF NOT EXISTS cursors (
  stream TEXT PRIMARY KEY,
  last_applied_seq INTEGER NOT NULL DEFAULT 0,
  last_ack_seq INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS conflicts (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  workspace_id TEXT NOT NULL,
  event_key TEXT,
  path TEXT NOT NULL,
  local_sha256 TEXT,
  remote_sha256 TEXT,
  local_copy TEXT,
  remote_copy TEXT,
  remote_deleted INTEGER NOT NULL DEFAULT 0,
  reason TEXT NOT NULL,
  resolved INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS conflicts_path_idx ON conflicts(path, resolved);
CREATE TABLE IF NOT EXISTS ack_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  stream TEXT NOT NULL,
  ack_seq INTEGER NOT NULL,
  previous_ack_seq INTEGER,
  advanced INTEGER NOT NULL,
  head_seq INTEGER,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS receipts (
  operation_id TEXT PRIMARY KEY,
  request_digest TEXT NOT NULL,
  stream TEXT NOT NULL,
  seq INTEGER NOT NULL,
  json TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS conversation_threads (
  thread_id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  head_seq INTEGER NOT NULL DEFAULT 0,
  last_applied_seq INTEGER NOT NULL DEFAULT 0,
  deleted INTEGER NOT NULL DEFAULT 0,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS conversation_events (
  thread_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  workspace_id TEXT NOT NULL,
  device_id TEXT NOT NULL,
  source_event_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  item_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  role TEXT NOT NULL,
  content TEXT NOT NULL,
  status TEXT NOT NULL,
  timestamp INTEGER NOT NULL,
  applied_at INTEGER NOT NULL,
  PRIMARY KEY(thread_id, seq),
  UNIQUE(thread_id, device_id, source_event_id)
);
CREATE INDEX IF NOT EXISTS conversation_events_thread_idx
  ON conversation_events(thread_id, seq);
CREATE TABLE IF NOT EXISTS conversation_outbox (
  workspace_id TEXT NOT NULL,
  device_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  source_event_id TEXT NOT NULL,
  turn_id TEXT NOT NULL,
  item_id TEXT NOT NULL,
  kind TEXT NOT NULL,
  role TEXT NOT NULL,
  content TEXT NOT NULL,
  status TEXT NOT NULL,
  timestamp INTEGER NOT NULL,
  request_digest TEXT NOT NULL,
  mirror_status TEXT NOT NULL,
  mirror_seq INTEGER,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  adapter_receipt TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(device_id, thread_id, source_event_id)
);
CREATE INDEX IF NOT EXISTS conversation_outbox_mirror_idx
  ON conversation_outbox(mirror_status, updated_at);
CREATE TABLE IF NOT EXISTS conversation_tombstones (
  workspace_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  deletion_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  summary_sha256 TEXT NOT NULL,
  target_thread_id TEXT NOT NULL,
  target_item_id TEXT NOT NULL,
  applied INTEGER NOT NULL DEFAULT 0,
  acked INTEGER NOT NULL DEFAULT 0,
  ack_json TEXT,
  received_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(workspace_id, thread_id, deletion_id)
);
CREATE TABLE IF NOT EXISTS conversation_deletions (
  workspace_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  deletion_id TEXT NOT NULL,
  summary_sha256 TEXT NOT NULL,
  target_thread_id TEXT NOT NULL,
  target_item_id TEXT NOT NULL,
  summary_path TEXT NOT NULL,
  status TEXT NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  response_json TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY(workspace_id, thread_id, deletion_id)
);
CREATE TABLE IF NOT EXISTS handoff_records (
  handoff_id TEXT PRIMARY KEY,
  workspace_id TEXT NOT NULL,
  source_device_id TEXT NOT NULL,
  target_device_id TEXT NOT NULL,
  branch TEXT NOT NULL,
  base_commit TEXT NOT NULL,
  state TEXT NOT NULL,
  fencing_token INTEGER NOT NULL DEFAULT 0,
  execution_allowed INTEGER NOT NULL DEFAULT 0,
  inventory_json TEXT,
  inventory_sha256 TEXT,
  inventory_source TEXT,
  snapshot_id TEXT,
  file_cursor INTEGER,
  manifest_sha256 TEXT,
  manifest_json TEXT,
  last_operation_id TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS handoff_operations (
  operation_id TEXT PRIMARY KEY,
  handoff_id TEXT NOT NULL,
  workspace_id TEXT NOT NULL,
  device_id TEXT NOT NULL,
  action TEXT NOT NULL,
  request_digest TEXT NOT NULL,
  request_json TEXT NOT NULL,
  expected_state TEXT NOT NULL,
  fencing_token INTEGER NOT NULL,
  status TEXT NOT NULL,
  response_json TEXT,
  attempts INTEGER NOT NULL DEFAULT 0,
  last_error TEXT,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS handoff_operations_handoff_idx
  ON handoff_operations(handoff_id, created_at);
CREATE TABLE IF NOT EXISTS handoff_approval_receipts (
  decision_id TEXT PRIMARY KEY,
  request_id TEXT NOT NULL,
  thread_id TEXT NOT NULL,
  source_device_id TEXT NOT NULL,
  decision TEXT NOT NULL,
  status TEXT NOT NULL,
  receipt_json TEXT NOT NULL,
  recorded_at INTEGER NOT NULL
);
PRAGMA user_version = 3;
"#;

pub fn now_epoch() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathState {
    pub path: String,
    pub version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
}

#[derive(Clone, Debug)]
pub struct PendingUpload {
    pub operation_id: String,
    pub workspace_id: String,
    pub device_id: String,
    pub branch: String,
    pub op_type: String,
    pub path: String,
    pub from_path: Option<String>,
    pub from_base_version: Option<i64>,
    pub base_version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub request_digest: String,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug)]
pub struct ApplicationRecord {
    pub event_key: String,
    pub workspace_id: String,
    pub stream: String,
    pub event_id: String,
    pub event_seq: i64,
    pub path: String,
    pub event_json: String,
    pub expected_exists: bool,
    pub expected_version: Option<i64>,
    pub expected_sha256: Option<String>,
    pub target_exists: bool,
    pub target_version: i64,
    pub target_sha256: Option<String>,
    pub target_size: i64,
    pub phase: String,
    pub local_copy: Option<String>,
    pub remote_copy: Option<String>,
    pub conflict_remote_deleted: bool,
}

#[derive(Clone, Debug)]
pub struct Cursor {
    pub stream: String,
    pub last_applied_seq: i64,
    pub last_ack_seq: i64,
}

#[derive(Clone, Debug)]
pub struct ConflictRecord {
    pub id: i64,
    pub workspace_id: String,
    pub event_key: Option<String>,
    pub path: String,
    pub local_sha256: Option<String>,
    pub remote_sha256: Option<String>,
    pub local_copy: Option<String>,
    pub remote_copy: Option<String>,
    pub remote_deleted: bool,
    pub reason: String,
    pub resolved: bool,
    pub created_at: i64,
}

#[derive(Clone, Debug)]
pub struct AckRecord {
    pub stream: String,
    pub ack_seq: i64,
    pub previous_ack_seq: Option<i64>,
    pub advanced: bool,
    pub head_seq: Option<i64>,
    pub created_at: i64,
}

pub struct Store {
    conn: Connection,
    state_dir: PathBuf,
}

impl Store {
    pub fn open(state_dir: &Path) -> Result<Store> {
        fs::create_dir_all(state_dir)?;
        let conn = Connection::open(&state_dir.join("state.sqlite3"))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store {
            conn,
            state_dir: state_dir.to_path_buf(),
        })
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// 会话同步模块与文件同步共用同一个 SQLite 文件；只暴露 crate 内的连接，
    /// 由 `conversation_store` 在自己的事务里写入会话表。
    pub(crate) fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn sqlite_version(&self) -> String {
        self.conn.sqlite_version()
    }

    pub fn transaction<T>(&self, body: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.conn.transaction(|_| body(self))
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        self.conn.query_one(
            "SELECT value FROM meta WHERE key = ?1",
            &[SqlValue::from(key)],
            |row| row.required_text(0),
        )
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO meta(key, value) VALUES(?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            &[SqlValue::from(key), SqlValue::from(value)],
        )?;
        Ok(())
    }

    pub fn delete_meta(&self, key: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM meta WHERE key = ?1",
            &[SqlValue::from(key)],
        )?;
        Ok(())
    }

    pub fn save_lease(&self, lease: &Lease) -> Result<()> {
        let value = Value::object(vec![
            ("lease_id", Value::str(lease.lease_id.clone())),
            ("device_id", Value::str(lease.device_id.clone())),
            ("fencing_token", Value::Int(lease.fencing_token)),
            ("expires_at", Value::Int(lease.expires_at)),
        ]);
        self.set_meta("lease", &value.serialize())
    }

    pub fn load_lease(&self) -> Result<Option<Lease>> {
        let Some(text) = self.get_meta("lease")? else {
            return Ok(None);
        };
        if text.trim().is_empty() {
            return Ok(None);
        }
        let value = Value::parse(&text).map_err(SyncError::Json)?;
        Ok(Some(Lease::parse(&value)?))
    }

    pub fn clear_lease(&self) -> Result<()> {
        self.delete_meta("lease")
    }

    pub fn get_path_state(&self, path: &str) -> Result<Option<PathState>> {
        self.conn.query_one(
            "SELECT path, version, sha256, size, deleted FROM path_state WHERE path = ?1",
            &[SqlValue::from(path)],
            map_path_state,
        )
    }

    pub fn all_path_states(&self) -> Result<BTreeMap<String, PathState>> {
        let states = self.conn.query(
            "SELECT path, version, sha256, size, deleted FROM path_state ORDER BY path",
            &[],
            map_path_state,
        )?;
        Ok(states
            .into_iter()
            .map(|state| (state.path.clone(), state))
            .collect())
    }

    pub fn upsert_path_state(&self, state: &PathState) -> Result<()> {
        self.conn.execute(
            "INSERT INTO path_state(path, version, sha256, size, deleted, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(path) DO UPDATE SET
               version = excluded.version,
               sha256 = excluded.sha256,
               size = excluded.size,
               deleted = excluded.deleted,
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(state.path.as_str()),
                SqlValue::from(state.version),
                SqlValue::from(state.sha256.clone()),
                SqlValue::from(state.size),
                SqlValue::from(if state.deleted { 1 } else { 0 }),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn list_pending(&self) -> Result<Vec<PendingUpload>> {
        self.conn.query(
            "SELECT operation_id, workspace_id, device_id, branch, op_type, path,
                    from_path, from_base_version, base_version, sha256, size,
                    request_digest, status, attempts, last_error, created_at, updated_at
             FROM pending_uploads
             WHERE status <> 'done'
             ORDER BY path, created_at",
            &[],
            map_pending,
        )
    }

    pub fn get_pending(&self, operation_id: &str) -> Result<Option<PendingUpload>> {
        self.conn.query_one(
            "SELECT operation_id, workspace_id, device_id, branch, op_type, path,
                    from_path, from_base_version, base_version, sha256, size,
                    request_digest, status, attempts, last_error, created_at, updated_at
             FROM pending_uploads WHERE operation_id = ?1",
            &[SqlValue::from(operation_id)],
            map_pending,
        )
    }

    pub fn pending_for_path(&self, path: &str) -> Result<Option<PendingUpload>> {
        self.conn.query_one(
            "SELECT operation_id, workspace_id, device_id, branch, op_type, path,
                    from_path, from_base_version, base_version, sha256, size,
                    request_digest, status, attempts, last_error, created_at, updated_at
             FROM pending_uploads
             WHERE path = ?1 AND status <> 'done'
             ORDER BY created_at DESC LIMIT 1",
            &[SqlValue::from(path)],
            map_pending,
        )
    }

    /// 队列化一次扫描结果。未发送过且仍为 pending 的旧任务可被更新内容替换；
    /// 已有发送尝试的任务保留原 operation_id 与内容，等待按原 ID 重试。
    pub fn queue_pending(&self, pending: &PendingUpload) -> Result<bool> {
        self.transaction(|store| {
            if store.get_pending(&pending.operation_id)?.is_some() {
                return Ok(false);
            }
            if let Some(existing) = store.pending_for_path(&pending.path)? {
                let replaceable = existing.status == "pending" && existing.attempts == 0;
                if !replaceable {
                    return Ok(false);
                }
                store.conn.execute(
                    "DELETE FROM pending_uploads WHERE operation_id = ?1",
                    &[SqlValue::from(existing.operation_id.as_str())],
                )?;
            }
            store.conn.execute(
                "INSERT INTO pending_uploads(
                   operation_id, workspace_id, device_id, branch, op_type, path,
                   from_path, from_base_version, base_version, sha256, size,
                   request_digest, status, attempts, last_error, created_at, updated_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 0, NULL, ?13, ?13)",
                &[
                    SqlValue::from(pending.operation_id.as_str()),
                    SqlValue::from(pending.workspace_id.as_str()),
                    SqlValue::from(pending.device_id.as_str()),
                    SqlValue::from(pending.branch.as_str()),
                    SqlValue::from(pending.op_type.as_str()),
                    SqlValue::from(pending.path.as_str()),
                    SqlValue::from(pending.from_path.clone()),
                    pending
                        .from_base_version
                        .map(SqlValue::from)
                        .unwrap_or(SqlValue::Null),
                    SqlValue::from(pending.base_version),
                    SqlValue::from(pending.sha256.clone()),
                    SqlValue::from(pending.size),
                    SqlValue::from(pending.request_digest.as_str()),
                    SqlValue::from(pending.created_at),
                ],
            )?;
            Ok(true)
        })
    }

    pub fn mark_pending_retry(&self, operation_id: &str, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE pending_uploads
             SET status = 'awaiting_receipt', attempts = attempts + 1,
                 last_error = ?1, updated_at = ?2
             WHERE operation_id = ?3",
            &[
                SqlValue::from(error),
                SqlValue::from(now_epoch()),
                SqlValue::from(operation_id),
            ],
        )?;
        Ok(())
    }

    pub fn mark_pending_status(
        &self,
        operation_id: &str,
        status: &str,
        error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE pending_uploads
             SET status = ?1, last_error = ?2, updated_at = ?3
             WHERE operation_id = ?4",
            &[
                SqlValue::from(status),
                SqlValue::from(error.map(|e| e.to_string())),
                SqlValue::from(now_epoch()),
                SqlValue::from(operation_id),
            ],
        )?;
        Ok(())
    }

    pub fn delete_pending(&self, operation_id: &str) -> Result<()> {
        self.conn.execute(
            "DELETE FROM pending_uploads WHERE operation_id = ?1",
            &[SqlValue::from(operation_id)],
        )?;
        Ok(())
    }

    pub fn get_application(&self, event_key: &str) -> Result<Option<ApplicationRecord>> {
        self.conn.query_one(
            "SELECT event_key, workspace_id, stream, event_id, event_seq, path,
                    event_json, expected_exists, expected_version, expected_sha256,
                    target_exists, target_version, target_sha256, target_size,
                    phase, local_copy, remote_copy, conflict_remote_deleted
             FROM applications WHERE event_key = ?1",
            &[SqlValue::from(event_key)],
            map_application,
        )
    }

    pub fn insert_application(&self, app: &ApplicationRecord) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO applications(
               event_key, workspace_id, stream, event_id, event_seq, path, event_json,
               expected_exists, expected_version, expected_sha256,
               target_exists, target_version, target_sha256, target_size,
               phase, local_copy, remote_copy, conflict_remote_deleted,
               created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18, ?19, ?19)",
            &[
                SqlValue::from(app.event_key.as_str()),
                SqlValue::from(app.workspace_id.as_str()),
                SqlValue::from(app.stream.as_str()),
                SqlValue::from(app.event_id.as_str()),
                SqlValue::from(app.event_seq),
                SqlValue::from(app.path.as_str()),
                SqlValue::from(app.event_json.as_str()),
                SqlValue::from(if app.expected_exists { 1 } else { 0 }),
                app.expected_version
                    .map(SqlValue::from)
                    .unwrap_or(SqlValue::Null),
                SqlValue::from(app.expected_sha256.clone()),
                SqlValue::from(if app.target_exists { 1 } else { 0 }),
                SqlValue::from(app.target_version),
                SqlValue::from(app.target_sha256.clone()),
                SqlValue::from(app.target_size),
                SqlValue::from(app.phase.as_str()),
                SqlValue::from(app.local_copy.clone()),
                SqlValue::from(app.remote_copy.clone()),
                SqlValue::from(if app.conflict_remote_deleted { 1 } else { 0 }),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn update_application_phase(
        &self,
        event_key: &str,
        phase: &str,
        local_copy: Option<&str>,
        remote_copy: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE applications
             SET phase = ?1, local_copy = ?2, remote_copy = ?3, updated_at = ?4
             WHERE event_key = ?5",
            &[
                SqlValue::from(phase),
                SqlValue::from(local_copy.map(|s| s.to_string())),
                SqlValue::from(remote_copy.map(|s| s.to_string())),
                SqlValue::from(now_epoch()),
                SqlValue::from(event_key),
            ],
        )?;
        Ok(())
    }

    pub fn list_unfinished_applications(&self) -> Result<Vec<ApplicationRecord>> {
        self.conn.query(
            "SELECT event_key, workspace_id, stream, event_id, event_seq, path,
                    event_json, expected_exists, expected_version, expected_sha256,
                    target_exists, target_version, target_sha256, target_size,
                    phase, local_copy, remote_copy, conflict_remote_deleted
             FROM applications
             WHERE phase NOT IN ('completed', 'conflicted')
             ORDER BY event_seq",
            &[],
            map_application,
        )
    }

    pub fn get_cursor(&self, stream: &str) -> Result<Option<Cursor>> {
        self.conn.query_one(
            "SELECT stream, last_applied_seq, last_ack_seq FROM cursors WHERE stream = ?1",
            &[SqlValue::from(stream)],
            |row| {
                Ok(Cursor {
                    stream: row.required_text(0)?,
                    last_applied_seq: row.int64(1),
                    last_ack_seq: row.int64(2),
                })
            },
        )
    }

    pub fn ensure_cursor(&self, stream: &str) -> Result<Cursor> {
        self.conn.execute(
            "INSERT OR IGNORE INTO cursors(stream, last_applied_seq, last_ack_seq, updated_at)
             VALUES(?1, 0, 0, ?2)",
            &[SqlValue::from(stream), SqlValue::from(now_epoch())],
        )?;
        self.get_cursor(stream)?
            .ok_or_else(|| SyncError::Sqlite("游标创建失败".to_string()))
    }

    /// 仅允许从 seq-1 前进到 seq，保证连续游标不被跳过。
    pub fn advance_cursor(&self, stream: &str, seq: i64) -> Result<()> {
        self.ensure_cursor(stream)?;
        let changed = self.conn.execute(
            "UPDATE cursors
             SET last_applied_seq = ?1, updated_at = ?2
             WHERE stream = ?3 AND last_applied_seq = ?4",
            &[
                SqlValue::from(seq),
                SqlValue::from(now_epoch()),
                SqlValue::from(stream),
                SqlValue::from(seq - 1),
            ],
        )?;
        if changed != 1 {
            let current = self.get_cursor(stream)?;
            return Err(SyncError::Protocol(format!(
                "游标不连续：尝试从 {:?} 前进到 {seq}",
                current.map(|c| c.last_applied_seq)
            )));
        }
        Ok(())
    }

    /// 快照对账完成后直接登记快照游标；快照是连续游标的合法起点。
    pub fn set_snapshot_cursor(&self, stream: &str, seq: i64) -> Result<()> {
        self.ensure_cursor(stream)?;
        self.conn.execute(
            "UPDATE cursors SET last_applied_seq = ?1, updated_at = ?2 WHERE stream = ?3",
            &[
                SqlValue::from(seq),
                SqlValue::from(now_epoch()),
                SqlValue::from(stream),
            ],
        )?;
        Ok(())
    }

    pub fn set_cursor_ack(&self, stream: &str, seq: i64) -> Result<()> {
        self.ensure_cursor(stream)?;
        self.conn.execute(
            "UPDATE cursors SET last_ack_seq = ?1, updated_at = ?2 WHERE stream = ?3",
            &[
                SqlValue::from(seq),
                SqlValue::from(now_epoch()),
                SqlValue::from(stream),
            ],
        )?;
        Ok(())
    }

    pub fn insert_conflict(&self, conflict: &ConflictRecord) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO conflicts(
               workspace_id, event_key, path, local_sha256, remote_sha256,
               local_copy, remote_copy, remote_deleted, reason, resolved, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            &[
                SqlValue::from(conflict.workspace_id.as_str()),
                SqlValue::from(conflict.event_key.clone()),
                SqlValue::from(conflict.path.as_str()),
                SqlValue::from(conflict.local_sha256.clone()),
                SqlValue::from(conflict.remote_sha256.clone()),
                SqlValue::from(conflict.local_copy.clone()),
                SqlValue::from(conflict.remote_copy.clone()),
                SqlValue::from(if conflict.remote_deleted { 1 } else { 0 }),
                SqlValue::from(conflict.reason.as_str()),
                SqlValue::from(if conflict.resolved { 1 } else { 0 }),
                SqlValue::from(conflict.created_at),
            ],
        )?;
        self.conn
            .query_one("SELECT last_insert_rowid()", &[], |row| Ok(row.int64(0)))?
            .ok_or_else(|| SyncError::Sqlite("读取冲突 ID 失败".to_string()))
    }

    pub fn unresolved_conflicts(&self) -> Result<Vec<ConflictRecord>> {
        self.conn.query(
            "SELECT id, workspace_id, event_key, path, local_sha256, remote_sha256,
                    local_copy, remote_copy, remote_deleted, reason, resolved, created_at
             FROM conflicts WHERE resolved = 0 ORDER BY id",
            &[],
            map_conflict,
        )
    }

    pub fn has_unresolved_conflict(&self, path: &str) -> Result<bool> {
        let count = self.conn.query_one(
            "SELECT COUNT(*) FROM conflicts WHERE path = ?1 AND resolved = 0",
            &[SqlValue::from(path)],
            |row| Ok(row.int64(0)),
        )?;
        Ok(count.unwrap_or(0) > 0)
    }

    pub fn get_conflict(&self, id: i64) -> Result<Option<ConflictRecord>> {
        self.conn.query_one(
            "SELECT id, workspace_id, event_key, path, local_sha256, remote_sha256,
                    local_copy, remote_copy, remote_deleted, reason, resolved, created_at
             FROM conflicts WHERE id = ?1",
            &[SqlValue::from(id)],
            map_conflict,
        )
    }

    pub fn mark_conflict_resolved(&self, id: i64) -> Result<bool> {
        let changed = self.conn.execute(
            "UPDATE conflicts SET resolved = 1 WHERE id = ?1 AND resolved = 0",
            &[SqlValue::from(id)],
        )?;
        Ok(changed > 0)
    }

    pub fn delete_pending_for_path(&self, path: &str) -> Result<usize> {
        self.conn.execute(
            "DELETE FROM pending_uploads WHERE path = ?1",
            &[SqlValue::from(path)],
        )
    }

    pub fn insert_ack_log(
        &self,
        stream: &str,
        ack_seq: i64,
        previous: Option<i64>,
        advanced: bool,
        head_seq: Option<i64>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO ack_log(stream, ack_seq, previous_ack_seq, advanced, head_seq, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            &[
                SqlValue::from(stream),
                SqlValue::from(ack_seq),
                previous.map(SqlValue::from).unwrap_or(SqlValue::Null),
                SqlValue::from(if advanced { 1 } else { 0 }),
                head_seq.map(SqlValue::from).unwrap_or(SqlValue::Null),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn ack_log(&self) -> Result<Vec<AckRecord>> {
        self.conn.query(
            "SELECT stream, ack_seq, previous_ack_seq, advanced, head_seq, created_at
             FROM ack_log ORDER BY id",
            &[],
            |row| {
                Ok(AckRecord {
                    stream: row.required_text(0)?,
                    ack_seq: row.int64(1),
                    previous_ack_seq: if row.is_null(2) {
                        None
                    } else {
                        Some(row.int64(2))
                    },
                    advanced: row.int64(3) != 0,
                    head_seq: if row.is_null(4) {
                        None
                    } else {
                        Some(row.int64(4))
                    },
                    created_at: row.int64(5),
                })
            },
        )
    }

    pub fn save_receipt(
        &self,
        operation_id: &str,
        request_digest: &str,
        stream: &str,
        seq: i64,
        json: &str,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO receipts(operation_id, request_digest, stream, seq, json, created_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(operation_id) DO UPDATE SET
               request_digest = excluded.request_digest,
               stream = excluded.stream,
               seq = excluded.seq,
               json = excluded.json",
            &[
                SqlValue::from(operation_id),
                SqlValue::from(request_digest),
                SqlValue::from(stream),
                SqlValue::from(seq),
                SqlValue::from(json),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn get_receipt(&self, operation_id: &str) -> Result<Option<(String, i64, String)>> {
        self.conn.query_one(
            "SELECT request_digest, seq, json FROM receipts WHERE operation_id = ?1",
            &[SqlValue::from(operation_id)],
            |row| Ok((row.required_text(0)?, row.int64(1), row.required_text(2)?)),
        )
    }
}

fn map_path_state(row: &crate::sqlite::Statement<'_>) -> Result<PathState> {
    Ok(PathState {
        path: row.required_text(0)?,
        version: row.int64(1),
        sha256: row.text(2)?,
        size: row.int64(3),
        deleted: row.int64(4) != 0,
    })
}

fn map_pending(row: &crate::sqlite::Statement<'_>) -> Result<PendingUpload> {
    Ok(PendingUpload {
        operation_id: row.required_text(0)?,
        workspace_id: row.required_text(1)?,
        device_id: row.required_text(2)?,
        branch: row.required_text(3)?,
        op_type: row.required_text(4)?,
        path: row.required_text(5)?,
        from_path: row.text(6)?,
        from_base_version: if row.is_null(7) {
            None
        } else {
            Some(row.int64(7))
        },
        base_version: row.int64(8),
        sha256: row.text(9)?,
        size: row.int64(10),
        request_digest: row.required_text(11)?,
        status: row.required_text(12)?,
        attempts: row.int64(13),
        last_error: row.text(14)?,
        created_at: row.int64(15),
        updated_at: row.int64(16),
    })
}

fn map_conflict(row: &crate::sqlite::Statement<'_>) -> Result<ConflictRecord> {
    Ok(ConflictRecord {
        id: row.int64(0),
        workspace_id: row.required_text(1)?,
        event_key: row.text(2)?,
        path: row.required_text(3)?,
        local_sha256: row.text(4)?,
        remote_sha256: row.text(5)?,
        local_copy: row.text(6)?,
        remote_copy: row.text(7)?,
        remote_deleted: row.int64(8) != 0,
        reason: row.required_text(9)?,
        resolved: row.int64(10) != 0,
        created_at: row.int64(11),
    })
}

fn map_application(row: &crate::sqlite::Statement<'_>) -> Result<ApplicationRecord> {
    Ok(ApplicationRecord {
        event_key: row.required_text(0)?,
        workspace_id: row.required_text(1)?,
        stream: row.required_text(2)?,
        event_id: row.required_text(3)?,
        event_seq: row.int64(4),
        path: row.required_text(5)?,
        event_json: row.required_text(6)?,
        expected_exists: row.int64(7) != 0,
        expected_version: if row.is_null(8) {
            None
        } else {
            Some(row.int64(8))
        },
        expected_sha256: row.text(9)?,
        target_exists: row.int64(10) != 0,
        target_version: row.int64(11),
        target_sha256: row.text(12)?,
        target_size: row.int64(13),
        phase: row.required_text(14)?,
        local_copy: row.text(15)?,
        remote_copy: row.text(16)?,
        conflict_remote_deleted: row.int64(17) != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(name: &str) -> Store {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-work")
            .join(format!(
                "store-{name}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        Store::open(&dir).unwrap()
    }

    fn pending(id: &str, path: &str, sha: &str, attempts: i64) -> PendingUpload {
        PendingUpload {
            operation_id: id.to_string(),
            workspace_id: "workspace_W".to_string(),
            device_id: "device_A".to_string(),
            branch: "main".to_string(),
            op_type: "file.updated".to_string(),
            path: path.to_string(),
            from_path: None,
            from_base_version: None,
            base_version: 7,
            sha256: Some(sha.to_string()),
            size: 1,
            request_digest: format!("digest-{id}"),
            status: if attempts == 0 {
                "pending".to_string()
            } else {
                "awaiting_receipt".to_string()
            },
            attempts,
            last_error: None,
            created_at: now_epoch(),
            updated_at: now_epoch(),
        }
    }

    #[test]
    fn queue_rules_preserve_inflight_operation() {
        let store = temp_store("queue");
        assert!(store
            .queue_pending(&pending("op-a", "p", "sha-a", 0))
            .unwrap());
        // 未发送的新内容可以替换旧 pending。
        assert!(store
            .queue_pending(&pending("op-b", "p", "sha-b", 0))
            .unwrap());
        assert!(store.get_pending("op-a").unwrap().is_none());
        assert!(store.get_pending("op-b").unwrap().is_some());
        // 已尝试发送后，不能用新内容替换。
        store.mark_pending_retry("op-b", "network").unwrap();
        assert!(!store
            .queue_pending(&pending("op-c", "p", "sha-c", 0))
            .unwrap());
        assert!(store.get_pending("op-b").unwrap().is_some());
        assert!(store.get_pending("op-c").unwrap().is_none());
    }

    #[test]
    fn cursor_must_be_continuous() {
        let store = temp_store("cursor");
        store.ensure_cursor(STREAM_FILES).unwrap();
        assert!(store.advance_cursor(STREAM_FILES, 2).is_err());
        store.advance_cursor(STREAM_FILES, 1).unwrap();
        store.advance_cursor(STREAM_FILES, 2).unwrap();
        let cursor = store.get_cursor(STREAM_FILES).unwrap().unwrap();
        assert_eq!(cursor.last_applied_seq, 2);
        store.set_snapshot_cursor(STREAM_FILES, 40).unwrap();
        assert_eq!(
            store
                .get_cursor(STREAM_FILES)
                .unwrap()
                .unwrap()
                .last_applied_seq,
            40
        );
    }
}
