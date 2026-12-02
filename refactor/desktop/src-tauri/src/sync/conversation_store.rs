//! P2 会话同步的 SQLite 表访问。
//!
//! 与 P1 文件同步共用 `.lanxi-sync/state.sqlite3`。这里只保存协议允许的
//! 结构化字段（线程、序号、来源事件 ID、轮次、条目、类型、角色、内容、状态、
//! 时间），不保存原始事件、环境值或完整命令输出。
//!
//! 会话事件的应用顺序由 `conversation_threads.last_applied_seq` 保证：
//! `insert_conversation_event` 与 `advance_conversation_cursor` 必须由调用方
//! 放在同一个 SQLite 事务中（见 `ConversationEngine::apply_remote_event`）。

use crate::error::{Result, SyncError};
use crate::sqlite::SqlValue;
use crate::store::{now_epoch, Store};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutboxKey {
    pub device_id: String,
    pub thread_id: String,
    pub source_event_id: String,
}

#[derive(Clone, Debug)]
pub struct ConversationThreadRow {
    pub thread_id: String,
    pub workspace_id: String,
    pub head_seq: i64,
    pub last_applied_seq: i64,
    pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectedEventRow {
    pub thread_id: String,
    pub seq: i64,
    pub workspace_id: String,
    pub device_id: String,
    pub source_event_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub kind: String,
    pub role: String,
    pub content: String,
    pub status: String,
    pub timestamp: i64,
}

#[derive(Clone, Debug)]
pub struct ConversationOutboxRow {
    pub workspace_id: String,
    pub device_id: String,
    pub thread_id: String,
    pub source_event_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub kind: String,
    pub role: String,
    pub content: String,
    pub status: String,
    pub timestamp: i64,
    pub request_digest: String,
    pub mirror_status: String,
    pub mirror_seq: Option<i64>,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub adapter_receipt: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ConversationOutboxRow {
    pub fn key(&self) -> OutboxKey {
        OutboxKey {
            device_id: self.device_id.clone(),
            thread_id: self.thread_id.clone(),
            source_event_id: self.source_event_id.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversationTombstoneRow {
    pub workspace_id: String,
    pub thread_id: String,
    pub deletion_id: String,
    pub seq: i64,
    pub summary_sha256: String,
    pub target_thread_id: String,
    pub target_item_id: String,
    pub applied: bool,
    pub acked: bool,
    pub ack_json: Option<String>,
    pub received_at: i64,
}

#[derive(Clone, Debug)]
pub struct ConversationDeletionRow {
    pub workspace_id: String,
    pub thread_id: String,
    pub deletion_id: String,
    pub summary_sha256: String,
    pub target_thread_id: String,
    pub target_item_id: String,
    pub summary_path: String,
    pub status: String,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub response_json: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn bool_int(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

fn text(value: Option<&String>) -> SqlValue {
    SqlValue::from(value.cloned())
}

impl Store {
    // ------------------------------------------------------------------
    // 线程与投影
    // ------------------------------------------------------------------

    pub fn conversation_thread(&self, thread_id: &str) -> Result<Option<ConversationThreadRow>> {
        self.connection().query_one(
            "SELECT thread_id, workspace_id, head_seq, last_applied_seq, deleted
             FROM conversation_threads WHERE thread_id = ?1",
            &[SqlValue::from(thread_id)],
            |row| {
                Ok(ConversationThreadRow {
                    thread_id: row.required_text(0)?,
                    workspace_id: row.required_text(1)?,
                    head_seq: row.int64(2),
                    last_applied_seq: row.int64(3),
                    deleted: row.int64(4) != 0,
                })
            },
        )
    }

    pub fn list_conversation_threads(&self) -> Result<Vec<ConversationThreadRow>> {
        self.connection().query(
            "SELECT thread_id, workspace_id, head_seq, last_applied_seq, deleted
             FROM conversation_threads WHERE deleted = 0 ORDER BY thread_id",
            &[],
            |row| {
                Ok(ConversationThreadRow {
                    thread_id: row.required_text(0)?,
                    workspace_id: row.required_text(1)?,
                    head_seq: row.int64(2),
                    last_applied_seq: row.int64(3),
                    deleted: row.int64(4) != 0,
                })
            },
        )
    }

    /// 拉取到服务端线程头后更新本机已知的 head；不会回退游标。
    pub fn upsert_conversation_thread_head(
        &self,
        workspace_id: &str,
        thread_id: &str,
        head_seq: i64,
    ) -> Result<()> {
        self.connection().execute(
            "INSERT INTO conversation_threads(
               thread_id, workspace_id, head_seq, last_applied_seq, deleted, updated_at)
             VALUES(?1, ?2, ?3, 0, 0, ?4)
             ON CONFLICT(thread_id) DO UPDATE SET
               workspace_id = excluded.workspace_id,
               head_seq = CASE
                 WHEN excluded.head_seq > conversation_threads.head_seq
                 THEN excluded.head_seq ELSE conversation_threads.head_seq END,
               deleted = 0,
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(thread_id),
                SqlValue::from(workspace_id),
                SqlValue::from(head_seq),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn advance_conversation_cursor(&self, thread_id: &str, seq: i64) -> Result<()> {
        let changed = self.connection().execute(
            "UPDATE conversation_threads
             SET last_applied_seq = ?1, updated_at = ?2
             WHERE thread_id = ?3 AND last_applied_seq = ?4",
            &[
                SqlValue::from(seq),
                SqlValue::from(now_epoch()),
                SqlValue::from(thread_id),
                SqlValue::from(seq - 1),
            ],
        )?;
        if changed != 1 {
            let current = self.conversation_thread(thread_id)?;
            return Err(SyncError::Protocol(format!(
                "会话游标不连续：线程 {thread_id} 尝试从 {:?} 前进到 {seq}",
                current.map(|thread| thread.last_applied_seq)
            )));
        }
        Ok(())
    }

    /// 直接登记投影序号；仅用于服务端回执已确认的本地事件先落库，
    /// 游标仍按连续规则推进。若 seq 恰好是下一条，则同时推进游标。
    pub fn merge_confirmed_event_cursor(&self, thread_id: &str, seq: i64) -> Result<()> {
        let thread = self
            .conversation_thread(thread_id)?
            .ok_or_else(|| SyncError::Protocol(format!("线程 {thread_id} 不存在")))?;
        if seq == thread.last_applied_seq + 1 {
            self.advance_conversation_cursor(thread_id, seq)?;
        }
        Ok(())
    }

    pub fn conversation_event_by_source(
        &self,
        thread_id: &str,
        device_id: &str,
        source_event_id: &str,
    ) -> Result<Option<ProjectedEventRow>> {
        self.connection().query_one(
            "SELECT thread_id, seq, workspace_id, device_id, source_event_id, turn_id,
                    item_id, kind, role, content, status, timestamp
             FROM conversation_events
             WHERE thread_id = ?1 AND device_id = ?2 AND source_event_id = ?3",
            &[
                SqlValue::from(thread_id),
                SqlValue::from(device_id),
                SqlValue::from(source_event_id),
            ],
            map_projected_event,
        )
    }

    pub fn conversation_event_by_seq(
        &self,
        thread_id: &str,
        seq: i64,
    ) -> Result<Option<ProjectedEventRow>> {
        self.connection().query_one(
            "SELECT thread_id, seq, workspace_id, device_id, source_event_id, turn_id,
                    item_id, kind, role, content, status, timestamp
             FROM conversation_events WHERE thread_id = ?1 AND seq = ?2",
            &[SqlValue::from(thread_id), SqlValue::from(seq)],
            map_projected_event,
        )
    }

    pub fn list_conversation_events(&self, thread_id: &str) -> Result<Vec<ProjectedEventRow>> {
        self.connection().query(
            "SELECT thread_id, seq, workspace_id, device_id, source_event_id, turn_id,
                    item_id, kind, role, content, status, timestamp
             FROM conversation_events WHERE thread_id = ?1 ORDER BY seq",
            &[SqlValue::from(thread_id)],
            map_projected_event,
        )
    }

    pub fn count_conversation_events(&self) -> Result<usize> {
        let count = self.connection().query_one(
            "SELECT COUNT(*) FROM conversation_events",
            &[],
            |row| Ok(row.int64(0)),
        )?;
        Ok(count.unwrap_or(0) as usize)
    }

    pub fn count_conversation_events_for_thread(&self, thread_id: &str) -> Result<i64> {
        Ok(self
            .connection()
            .query_one(
                "SELECT COUNT(*) FROM conversation_events WHERE thread_id = ?1",
                &[SqlValue::from(thread_id)],
                |row| Ok(row.int64(0)),
            )?
            .unwrap_or(0))
    }

    pub fn insert_conversation_event(&self, event: &ProjectedEventRow) -> Result<()> {
        self.connection().execute(
            "INSERT INTO conversation_events(
               thread_id, seq, workspace_id, device_id, source_event_id, turn_id,
               item_id, kind, role, content, status, timestamp, applied_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            &[
                SqlValue::from(event.thread_id.as_str()),
                SqlValue::from(event.seq),
                SqlValue::from(event.workspace_id.as_str()),
                SqlValue::from(event.device_id.as_str()),
                SqlValue::from(event.source_event_id.as_str()),
                SqlValue::from(event.turn_id.as_str()),
                SqlValue::from(event.item_id.as_str()),
                SqlValue::from(event.kind.as_str()),
                SqlValue::from(event.role.as_str()),
                SqlValue::from(event.content.as_str()),
                SqlValue::from(event.status.as_str()),
                SqlValue::from(event.timestamp),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    /// 墓碑应用：删除线程投影与全部待传/待核对项。调用方负责事务。
    pub fn delete_conversation_thread_local(&self, thread_id: &str) -> Result<()> {
        self.connection().execute(
            "DELETE FROM conversation_events WHERE thread_id = ?1",
            &[SqlValue::from(thread_id)],
        )?;
        self.connection().execute(
            "DELETE FROM conversation_outbox WHERE thread_id = ?1",
            &[SqlValue::from(thread_id)],
        )?;
        self.connection().execute(
            "DELETE FROM conversation_threads WHERE thread_id = ?1",
            &[SqlValue::from(thread_id)],
        )?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // 本机发件箱
    // ------------------------------------------------------------------

    pub fn conversation_outbox_get(
        &self,
        key: &OutboxKey,
    ) -> Result<Option<ConversationOutboxRow>> {
        self.connection().query_one(
            "SELECT workspace_id, device_id, thread_id, source_event_id, turn_id, item_id,
                    kind, role, content, status, timestamp, request_digest, mirror_status,
                    mirror_seq, attempts, last_error, adapter_receipt, created_at, updated_at
             FROM conversation_outbox
             WHERE device_id = ?1 AND thread_id = ?2 AND source_event_id = ?3",
            &[
                SqlValue::from(key.device_id.as_str()),
                SqlValue::from(key.thread_id.as_str()),
                SqlValue::from(key.source_event_id.as_str()),
            ],
            map_conversation_outbox,
        )
    }

    pub fn list_conversation_outbox(&self) -> Result<Vec<ConversationOutboxRow>> {
        self.connection().query(
            "SELECT workspace_id, device_id, thread_id, source_event_id, turn_id, item_id,
                    kind, role, content, status, timestamp, request_digest, mirror_status,
                    mirror_seq, attempts, last_error, adapter_receipt, created_at, updated_at
             FROM conversation_outbox ORDER BY created_at, thread_id, source_event_id",
            &[],
            map_conversation_outbox,
        )
    }

    pub fn insert_conversation_outbox(
        &self,
        row: &ConversationOutboxRow,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "INSERT OR IGNORE INTO conversation_outbox(
               workspace_id, device_id, thread_id, source_event_id, turn_id, item_id,
               kind, role, content, status, timestamp, request_digest, mirror_status,
               mirror_seq, attempts, last_error, adapter_receipt, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                    ?16, ?17, ?18, ?19)",
            &[
                SqlValue::from(row.workspace_id.as_str()),
                SqlValue::from(row.device_id.as_str()),
                SqlValue::from(row.thread_id.as_str()),
                SqlValue::from(row.source_event_id.as_str()),
                SqlValue::from(row.turn_id.as_str()),
                SqlValue::from(row.item_id.as_str()),
                SqlValue::from(row.kind.as_str()),
                SqlValue::from(row.role.as_str()),
                SqlValue::from(row.content.as_str()),
                SqlValue::from(row.status.as_str()),
                SqlValue::from(row.timestamp),
                SqlValue::from(row.request_digest.as_str()),
                SqlValue::from(row.mirror_status.as_str()),
                row.mirror_seq.map(SqlValue::from).unwrap_or(SqlValue::Null),
                SqlValue::from(row.attempts),
                text(row.last_error.as_ref()),
                text(row.adapter_receipt.as_ref()),
                SqlValue::from(row.created_at),
                SqlValue::from(row.updated_at),
            ],
        )?;
        Ok(changed == 1)
    }

    pub fn update_conversation_outbox_status(
        &self,
        key: &OutboxKey,
        status: &str,
        receipt: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_outbox
             SET status = ?1, adapter_receipt = ?2, last_error = ?3, updated_at = ?4,
                 turn_id = CASE
                     WHEN ?1 = 'confirmed' AND ?2 IS NOT NULL
                       AND turn_id = 'turn-' || item_id AND mirror_status = 'waiting'
                     THEN ?2 ELSE turn_id END
             WHERE device_id = ?5 AND thread_id = ?6 AND source_event_id = ?7",
            &[
                SqlValue::from(status),
                SqlValue::from(receipt.map(|value| value.to_string())),
                SqlValue::from(error.map(|value| value.to_string())),
                SqlValue::from(now_epoch()),
                SqlValue::from(key.device_id.as_str()),
                SqlValue::from(key.thread_id.as_str()),
                SqlValue::from(key.source_event_id.as_str()),
            ],
        )?;
        Ok(())
    }

    pub fn update_conversation_outbox_mirror(
        &self,
        key: &OutboxKey,
        mirror_status: &str,
        mirror_seq: Option<i64>,
        error: Option<&str>,
    ) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_outbox
             SET mirror_status = ?1, mirror_seq = ?2, last_error = ?3, updated_at = ?4
             WHERE device_id = ?5 AND thread_id = ?6 AND source_event_id = ?7",
            &[
                SqlValue::from(mirror_status),
                mirror_seq.map(SqlValue::from).unwrap_or(SqlValue::Null),
                SqlValue::from(error.map(|value| value.to_string())),
                SqlValue::from(now_epoch()),
                SqlValue::from(key.device_id.as_str()),
                SqlValue::from(key.thread_id.as_str()),
                SqlValue::from(key.source_event_id.as_str()),
            ],
        )?;
        Ok(())
    }

    pub fn bump_conversation_outbox_attempts(&self, key: &OutboxKey) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_outbox
             SET attempts = attempts + 1, updated_at = ?1
             WHERE device_id = ?2 AND thread_id = ?3 AND source_event_id = ?4",
            &[
                SqlValue::from(now_epoch()),
                SqlValue::from(key.device_id.as_str()),
                SqlValue::from(key.thread_id.as_str()),
                SqlValue::from(key.source_event_id.as_str()),
            ],
        )?;
        Ok(())
    }

    /// 进程重启时，所有停在 dispatching 的调用都没有可确认的回执。
    pub fn recover_conversation_inflight(&self) -> Result<usize> {
        let changed = self.connection().execute(
            "UPDATE conversation_outbox
             SET status = CASE WHEN status = 'dispatching' THEN 'unknown' ELSE status END,
                 mirror_status = CASE
                   WHEN mirror_status = 'dispatching' THEN 'unknown' ELSE mirror_status END,
                 last_error = CASE
                   WHEN status = 'dispatching' AND mirror_status = 'dispatching'
                     THEN 'process_exit_during_call'
                   WHEN status = 'dispatching' THEN 'process_exit_during_adapter_call'
                   WHEN mirror_status = 'dispatching' THEN 'process_exit_during_mirror_call'
                   ELSE last_error END,
                 updated_at = ?1
             WHERE status = 'dispatching' OR mirror_status = 'dispatching'",
            &[SqlValue::from(now_epoch())],
        )?;
        Ok(changed)
    }

    // ------------------------------------------------------------------
    // 墓碑与本机删除
    // ------------------------------------------------------------------

    pub fn conversation_tombstone(
        &self,
        workspace_id: &str,
        thread_id: &str,
        deletion_id: &str,
    ) -> Result<Option<ConversationTombstoneRow>> {
        self.connection().query_one(
            "SELECT workspace_id, thread_id, deletion_id, seq, summary_sha256,
                    target_thread_id, target_item_id, applied, acked, ack_json, received_at
             FROM conversation_tombstones
             WHERE workspace_id = ?1 AND thread_id = ?2 AND deletion_id = ?3",
            &[
                SqlValue::from(workspace_id),
                SqlValue::from(thread_id),
                SqlValue::from(deletion_id),
            ],
            map_conversation_tombstone,
        )
    }

    pub fn list_conversation_tombstones(&self) -> Result<Vec<ConversationTombstoneRow>> {
        self.connection().query(
            "SELECT workspace_id, thread_id, deletion_id, seq, summary_sha256,
                    target_thread_id, target_item_id, applied, acked, ack_json, received_at
             FROM conversation_tombstones ORDER BY received_at, thread_id",
            &[],
            map_conversation_tombstone,
        )
    }

    pub fn upsert_conversation_tombstone(&self, row: &ConversationTombstoneRow) -> Result<()> {
        self.connection().execute(
            "INSERT INTO conversation_tombstones(
               workspace_id, thread_id, deletion_id, seq, summary_sha256, target_thread_id,
               target_item_id, applied, acked, ack_json, received_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
             ON CONFLICT(workspace_id, thread_id, deletion_id) DO UPDATE SET
               seq = excluded.seq,
               summary_sha256 = excluded.summary_sha256,
               target_thread_id = excluded.target_thread_id,
               target_item_id = excluded.target_item_id,
               applied = CASE
                 WHEN conversation_tombstones.applied = 1 THEN 1 ELSE excluded.applied END,
               acked = CASE
                 WHEN conversation_tombstones.acked = 1 THEN 1 ELSE excluded.acked END,
               ack_json = COALESCE(conversation_tombstones.ack_json, excluded.ack_json),
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(row.workspace_id.as_str()),
                SqlValue::from(row.thread_id.as_str()),
                SqlValue::from(row.deletion_id.as_str()),
                SqlValue::from(row.seq),
                SqlValue::from(row.summary_sha256.as_str()),
                SqlValue::from(row.target_thread_id.as_str()),
                SqlValue::from(row.target_item_id.as_str()),
                SqlValue::from(bool_int(row.applied)),
                SqlValue::from(bool_int(row.acked)),
                text(row.ack_json.as_ref()),
                SqlValue::from(row.received_at),
                SqlValue::from(now_epoch()),
            ],
        )?;
        Ok(())
    }

    pub fn mark_conversation_tombstone_applied(
        &self,
        workspace_id: &str,
        thread_id: &str,
        deletion_id: &str,
    ) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_tombstones SET applied = 1, updated_at = ?1
             WHERE workspace_id = ?2 AND thread_id = ?3 AND deletion_id = ?4",
            &[
                SqlValue::from(now_epoch()),
                SqlValue::from(workspace_id),
                SqlValue::from(thread_id),
                SqlValue::from(deletion_id),
            ],
        )?;
        Ok(())
    }

    pub fn mark_conversation_tombstone_acked(
        &self,
        workspace_id: &str,
        thread_id: &str,
        deletion_id: &str,
        ack_json: &str,
    ) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_tombstones
             SET acked = 1, ack_json = ?1, updated_at = ?2
             WHERE workspace_id = ?3 AND thread_id = ?4 AND deletion_id = ?5",
            &[
                SqlValue::from(ack_json),
                SqlValue::from(now_epoch()),
                SqlValue::from(workspace_id),
                SqlValue::from(thread_id),
                SqlValue::from(deletion_id),
            ],
        )?;
        Ok(())
    }

    pub fn conversation_deletion(
        &self,
        workspace_id: &str,
        thread_id: &str,
        deletion_id: &str,
    ) -> Result<Option<ConversationDeletionRow>> {
        self.connection().query_one(
            "SELECT workspace_id, thread_id, deletion_id, summary_sha256, target_thread_id,
                    target_item_id, summary_path, status, attempts, last_error,
                    response_json, created_at, updated_at
             FROM conversation_deletions
             WHERE workspace_id = ?1 AND thread_id = ?2 AND deletion_id = ?3",
            &[
                SqlValue::from(workspace_id),
                SqlValue::from(thread_id),
                SqlValue::from(deletion_id),
            ],
            map_conversation_deletion,
        )
    }

    pub fn list_conversation_deletions(&self) -> Result<Vec<ConversationDeletionRow>> {
        self.connection().query(
            "SELECT workspace_id, thread_id, deletion_id, summary_sha256, target_thread_id,
                    target_item_id, summary_path, status, attempts, last_error,
                    response_json, created_at, updated_at
             FROM conversation_deletions ORDER BY created_at, deletion_id",
            &[],
            map_conversation_deletion,
        )
    }

    pub fn upsert_conversation_deletion(&self, row: &ConversationDeletionRow) -> Result<()> {
        self.connection().execute(
            "INSERT INTO conversation_deletions(
               workspace_id, thread_id, deletion_id, summary_sha256, target_thread_id,
               target_item_id, summary_path, status, attempts, last_error, response_json,
               created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(workspace_id, thread_id, deletion_id) DO UPDATE SET
               summary_path = excluded.summary_path,
               status = excluded.status,
               attempts = excluded.attempts,
               last_error = excluded.last_error,
               response_json = COALESCE(excluded.response_json, conversation_deletions.response_json),
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(row.workspace_id.as_str()),
                SqlValue::from(row.thread_id.as_str()),
                SqlValue::from(row.deletion_id.as_str()),
                SqlValue::from(row.summary_sha256.as_str()),
                SqlValue::from(row.target_thread_id.as_str()),
                SqlValue::from(row.target_item_id.as_str()),
                SqlValue::from(row.summary_path.as_str()),
                SqlValue::from(row.status.as_str()),
                SqlValue::from(row.attempts),
                text(row.last_error.as_ref()),
                text(row.response_json.as_ref()),
                SqlValue::from(row.created_at),
                SqlValue::from(row.updated_at),
            ],
        )?;
        Ok(())
    }

    pub fn update_conversation_deletion(
        &self,
        workspace_id: &str,
        thread_id: &str,
        deletion_id: &str,
        status: &str,
        response_json: Option<&str>,
        error: Option<&str>,
    ) -> Result<()> {
        self.connection().execute(
            "UPDATE conversation_deletions
             SET status = ?1, response_json = ?2, last_error = ?3, updated_at = ?4
             WHERE workspace_id = ?5 AND thread_id = ?6 AND deletion_id = ?7",
            &[
                SqlValue::from(status),
                SqlValue::from(response_json.map(|value| value.to_string())),
                SqlValue::from(error.map(|value| value.to_string())),
                SqlValue::from(now_epoch()),
                SqlValue::from(workspace_id),
                SqlValue::from(thread_id),
                SqlValue::from(deletion_id),
            ],
        )?;
        Ok(())
    }
}

fn map_projected_event(row: &crate::sqlite::Statement<'_>) -> Result<ProjectedEventRow> {
    Ok(ProjectedEventRow {
        thread_id: row.required_text(0)?,
        seq: row.int64(1),
        workspace_id: row.required_text(2)?,
        device_id: row.required_text(3)?,
        source_event_id: row.required_text(4)?,
        turn_id: row.required_text(5)?,
        item_id: row.required_text(6)?,
        kind: row.required_text(7)?,
        role: row.required_text(8)?,
        content: row.required_text(9)?,
        status: row.required_text(10)?,
        timestamp: row.int64(11),
    })
}

fn map_conversation_outbox(
    row: &crate::sqlite::Statement<'_>,
) -> Result<ConversationOutboxRow> {
    Ok(ConversationOutboxRow {
        workspace_id: row.required_text(0)?,
        device_id: row.required_text(1)?,
        thread_id: row.required_text(2)?,
        source_event_id: row.required_text(3)?,
        turn_id: row.required_text(4)?,
        item_id: row.required_text(5)?,
        kind: row.required_text(6)?,
        role: row.required_text(7)?,
        content: row.required_text(8)?,
        status: row.required_text(9)?,
        timestamp: row.int64(10),
        request_digest: row.required_text(11)?,
        mirror_status: row.required_text(12)?,
        mirror_seq: if row.is_null(13) {
            None
        } else {
            Some(row.int64(13))
        },
        attempts: row.int64(14),
        last_error: row.text(15)?,
        adapter_receipt: row.text(16)?,
        created_at: row.int64(17),
        updated_at: row.int64(18),
    })
}

fn map_conversation_tombstone(
    row: &crate::sqlite::Statement<'_>,
) -> Result<ConversationTombstoneRow> {
    Ok(ConversationTombstoneRow {
        workspace_id: row.required_text(0)?,
        thread_id: row.required_text(1)?,
        deletion_id: row.required_text(2)?,
        seq: row.int64(3),
        summary_sha256: row.required_text(4)?,
        target_thread_id: row.required_text(5)?,
        target_item_id: row.required_text(6)?,
        applied: row.int64(7) != 0,
        acked: row.int64(8) != 0,
        ack_json: row.text(9)?,
        received_at: row.int64(10),
    })
}

fn map_conversation_deletion(
    row: &crate::sqlite::Statement<'_>,
) -> Result<ConversationDeletionRow> {
    Ok(ConversationDeletionRow {
        workspace_id: row.required_text(0)?,
        thread_id: row.required_text(1)?,
        deletion_id: row.required_text(2)?,
        summary_sha256: row.required_text(3)?,
        target_thread_id: row.required_text(4)?,
        target_item_id: row.required_text(5)?,
        summary_path: row.required_text(6)?,
        status: row.required_text(7)?,
        attempts: row.int64(8),
        last_error: row.text(9)?,
        response_json: row.text(10)?,
        created_at: row.int64(11),
        updated_at: row.int64(12),
    })
}
