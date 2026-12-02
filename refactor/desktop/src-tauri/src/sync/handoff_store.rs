//! P3 交接与回滚的 SQLite 表访问。
//!
//! 交接记录、逐步操作（用于断线后按同一 `operation_id` 重试）与来源端审批
//! 回执都保存在 `.lanxi-sync/state.sqlite3`。这里只保存协议字段和已校验的
//! 快照清单；不保存原始 Codex 事件或环境值。

use crate::error::Result;
use crate::json::Value;
use crate::sqlite::SqlValue;
use crate::store::{now_epoch, Store};

#[derive(Clone, Debug)]
pub struct HandoffRecord {
    pub handoff_id: String,
    pub workspace_id: String,
    pub source_device_id: String,
    pub target_device_id: String,
    pub branch: String,
    pub base_commit: String,
    pub state: String,
    pub fencing_token: i64,
    pub execution_allowed: bool,
    pub inventory_json: Option<String>,
    pub inventory_sha256: Option<String>,
    pub inventory_source: Option<String>,
    pub snapshot_id: Option<String>,
    pub file_cursor: Option<i64>,
    pub manifest_sha256: Option<String>,
    pub manifest_json: Option<String>,
    pub last_operation_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl HandoffRecord {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("handoff_id", Value::str(self.handoff_id.clone())),
            ("workspace_id", Value::str(self.workspace_id.clone())),
            ("source_device_id", Value::str(self.source_device_id.clone())),
            ("target_device_id", Value::str(self.target_device_id.clone())),
            ("branch", Value::str(self.branch.clone())),
            ("base_commit", Value::str(self.base_commit.clone())),
            ("state", Value::str(self.state.clone())),
            ("fencing_token", Value::Int(self.fencing_token)),
            (
                "execution_allowed",
                Value::Bool(self.execution_allowed),
            ),
            (
                "inventory_sha256",
                option_string(&self.inventory_sha256),
            ),
            ("snapshot_id", option_string(&self.snapshot_id)),
            ("file_cursor", option_int(self.file_cursor)),
            (
                "manifest_sha256",
                option_string(&self.manifest_sha256),
            ),
            ("last_operation_id", option_string(&self.last_operation_id)),
            ("created_at", Value::Int(self.created_at)),
            ("updated_at", Value::Int(self.updated_at)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct HandoffOperationRecord {
    pub operation_id: String,
    pub handoff_id: String,
    pub workspace_id: String,
    pub device_id: String,
    pub action: String,
    pub request_digest: String,
    pub request_json: String,
    pub expected_state: String,
    pub fencing_token: i64,
    pub status: String,
    pub response_json: Option<String>,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl HandoffOperationRecord {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("operation_id", Value::str(self.operation_id.clone())),
            ("handoff_id", Value::str(self.handoff_id.clone())),
            ("action", Value::str(self.action.clone())),
            ("device_id", Value::str(self.device_id.clone())),
            ("request_digest", Value::str(self.request_digest.clone())),
            ("expected_state", Value::str(self.expected_state.clone())),
            ("fencing_token", Value::Int(self.fencing_token)),
            ("status", Value::str(self.status.clone())),
            ("attempts", Value::Int(self.attempts)),
            ("last_error", option_string(&self.last_error)),
            ("created_at", Value::Int(self.created_at)),
            ("updated_at", Value::Int(self.updated_at)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ApprovalReceiptRecord {
    pub decision_id: String,
    pub request_id: String,
    pub thread_id: String,
    pub source_device_id: String,
    pub decision: String,
    pub status: String,
    pub receipt_json: String,
    pub recorded_at: i64,
}

impl ApprovalReceiptRecord {
    pub fn to_json(&self) -> Value {
        let mut fields = vec![
            ("decision_id", Value::str(self.decision_id.clone())),
            ("request_id", Value::str(self.request_id.clone())),
            ("thread_id", Value::str(self.thread_id.clone())),
            (
                "source_device_id",
                Value::str(self.source_device_id.clone()),
            ),
            ("decision", Value::str(self.decision.clone())),
            ("status", Value::str(self.status.clone())),
            ("recorded_at", Value::Int(self.recorded_at)),
        ];
        if let Ok(receipt) = Value::parse(&self.receipt_json) {
            for key in ["fencing_token", "native_verified", "decided_at", "reported_at"] {
                if let Some(value) = receipt.get(key) {
                    fields.push((key, value.clone()));
                }
            }
        }
        Value::object(fields)
    }
}

const HANDOFF_COLUMNS: &str = "handoff_id, workspace_id, source_device_id, target_device_id, \
     branch, base_commit, state, fencing_token, execution_allowed, inventory_json, \
     inventory_sha256, inventory_source, snapshot_id, file_cursor, manifest_sha256, \
     manifest_json, last_operation_id, created_at, updated_at";

impl Store {
    pub fn save_handoff_record(&self, record: &HandoffRecord) -> Result<()> {
        self.connection().execute(
            "INSERT INTO handoff_records(
               handoff_id, workspace_id, source_device_id, target_device_id, branch,
               base_commit, state, fencing_token, execution_allowed, inventory_json,
               inventory_sha256, inventory_source, snapshot_id, file_cursor,
               manifest_sha256, manifest_json, last_operation_id, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18, ?19)
             ON CONFLICT(handoff_id) DO UPDATE SET
               workspace_id = excluded.workspace_id,
               source_device_id = excluded.source_device_id,
               target_device_id = excluded.target_device_id,
               branch = excluded.branch,
               base_commit = excluded.base_commit,
               state = excluded.state,
               fencing_token = excluded.fencing_token,
               execution_allowed = excluded.execution_allowed,
               inventory_json = excluded.inventory_json,
               inventory_sha256 = excluded.inventory_sha256,
               inventory_source = excluded.inventory_source,
               snapshot_id = excluded.snapshot_id,
               file_cursor = excluded.file_cursor,
               manifest_sha256 = excluded.manifest_sha256,
               manifest_json = excluded.manifest_json,
               last_operation_id = excluded.last_operation_id,
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(record.handoff_id.as_str()),
                SqlValue::from(record.workspace_id.as_str()),
                SqlValue::from(record.source_device_id.as_str()),
                SqlValue::from(record.target_device_id.as_str()),
                SqlValue::from(record.branch.as_str()),
                SqlValue::from(record.base_commit.as_str()),
                SqlValue::from(record.state.as_str()),
                SqlValue::from(record.fencing_token),
                SqlValue::from(if record.execution_allowed { 1 } else { 0 }),
                SqlValue::from(record.inventory_json.clone()),
                SqlValue::from(record.inventory_sha256.clone()),
                SqlValue::from(record.inventory_source.clone()),
                SqlValue::from(record.snapshot_id.clone()),
                record
                    .file_cursor
                    .map(SqlValue::from)
                    .unwrap_or(SqlValue::Null),
                SqlValue::from(record.manifest_sha256.clone()),
                SqlValue::from(record.manifest_json.clone()),
                SqlValue::from(record.last_operation_id.clone()),
                SqlValue::from(record.created_at),
                SqlValue::from(record.updated_at),
            ],
        )?;
        Ok(())
    }

    pub fn get_handoff_record(&self, handoff_id: &str) -> Result<Option<HandoffRecord>> {
        self.connection().query_one(
            &format!("SELECT {HANDOFF_COLUMNS} FROM handoff_records WHERE handoff_id = ?1"),
            &[SqlValue::from(handoff_id)],
            map_handoff_record,
        )
    }

    pub fn list_handoff_records(&self) -> Result<Vec<HandoffRecord>> {
        self.connection().query(
            &format!("SELECT {HANDOFF_COLUMNS} FROM handoff_records ORDER BY created_at, handoff_id"),
            &[],
            map_handoff_record,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn save_handoff_operation(&self, operation: &HandoffOperationRecord) -> Result<()> {
        self.connection().execute(
            "INSERT INTO handoff_operations(
               operation_id, handoff_id, workspace_id, device_id, action, request_digest,
               request_json, expected_state, fencing_token, status, response_json,
               attempts, last_error, created_at, updated_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
             ON CONFLICT(operation_id) DO UPDATE SET
               handoff_id = excluded.handoff_id,
               workspace_id = excluded.workspace_id,
               device_id = excluded.device_id,
               action = excluded.action,
               request_digest = excluded.request_digest,
               request_json = excluded.request_json,
               expected_state = excluded.expected_state,
               fencing_token = excluded.fencing_token,
               status = excluded.status,
               response_json = excluded.response_json,
               attempts = excluded.attempts,
               last_error = excluded.last_error,
               updated_at = excluded.updated_at",
            &[
                SqlValue::from(operation.operation_id.as_str()),
                SqlValue::from(operation.handoff_id.as_str()),
                SqlValue::from(operation.workspace_id.as_str()),
                SqlValue::from(operation.device_id.as_str()),
                SqlValue::from(operation.action.as_str()),
                SqlValue::from(operation.request_digest.as_str()),
                SqlValue::from(operation.request_json.as_str()),
                SqlValue::from(operation.expected_state.as_str()),
                SqlValue::from(operation.fencing_token),
                SqlValue::from(operation.status.as_str()),
                SqlValue::from(operation.response_json.clone()),
                SqlValue::from(operation.attempts),
                SqlValue::from(operation.last_error.clone()),
                SqlValue::from(operation.created_at),
                SqlValue::from(operation.updated_at),
            ],
        )?;
        Ok(())
    }

    pub fn get_handoff_operation(
        &self,
        operation_id: &str,
    ) -> Result<Option<HandoffOperationRecord>> {
        self.connection().query_one(
            "SELECT operation_id, handoff_id, workspace_id, device_id, action,
                    request_digest, request_json, expected_state, fencing_token, status,
                    response_json, attempts, last_error, created_at, updated_at
             FROM handoff_operations WHERE operation_id = ?1",
            &[SqlValue::from(operation_id)],
            map_handoff_operation,
        )
    }

    pub fn list_handoff_operations(
        &self,
        handoff_id: &str,
    ) -> Result<Vec<HandoffOperationRecord>> {
        self.connection().query(
            "SELECT operation_id, handoff_id, workspace_id, device_id, action,
                    request_digest, request_json, expected_state, fencing_token, status,
                    response_json, attempts, last_error, created_at, updated_at
             FROM handoff_operations WHERE handoff_id = ?1 ORDER BY created_at, operation_id",
            &[SqlValue::from(handoff_id)],
            map_handoff_operation,
        )
    }

    pub fn save_approval_receipt(&self, receipt: &ApprovalReceiptRecord) -> Result<()> {
        self.connection().execute(
            "INSERT INTO handoff_approval_receipts(
               decision_id, request_id, thread_id, source_device_id, decision, status,
               receipt_json, recorded_at)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(decision_id) DO UPDATE SET
               status = excluded.status,
               receipt_json = excluded.receipt_json,
               recorded_at = excluded.recorded_at
             WHERE handoff_approval_receipts.request_id = excluded.request_id
               AND handoff_approval_receipts.thread_id = excluded.thread_id
               AND handoff_approval_receipts.source_device_id = excluded.source_device_id
               AND handoff_approval_receipts.decision = excluded.decision
               AND handoff_approval_receipts.status = 'unknown'
               AND excluded.status != 'unknown'",
            &[
                SqlValue::from(receipt.decision_id.as_str()),
                SqlValue::from(receipt.request_id.as_str()),
                SqlValue::from(receipt.thread_id.as_str()),
                SqlValue::from(receipt.source_device_id.as_str()),
                SqlValue::from(receipt.decision.as_str()),
                SqlValue::from(receipt.status.as_str()),
                SqlValue::from(receipt.receipt_json.as_str()),
                SqlValue::from(receipt.recorded_at),
            ],
        )?;
        Ok(())
    }

    pub fn list_approval_receipts(&self) -> Result<Vec<ApprovalReceiptRecord>> {
        self.connection().query(
            "SELECT decision_id, request_id, thread_id, source_device_id, decision,
                    status, receipt_json, recorded_at
             FROM handoff_approval_receipts ORDER BY request_id, decision_id",
            &[],
            |row| {
                Ok(ApprovalReceiptRecord {
                    decision_id: row.required_text(0)?,
                    request_id: row.required_text(1)?,
                    thread_id: row.required_text(2)?,
                    source_device_id: row.required_text(3)?,
                    decision: row.required_text(4)?,
                    status: row.required_text(5)?,
                    receipt_json: row.required_text(6)?,
                    recorded_at: row.int64(7),
                })
            },
        )
    }

    pub fn record_approval_receipts(&self, receipts: &[ApprovalReceiptRecord]) -> Result<usize> {
        self.transaction(|store| {
            for receipt in receipts {
                store.save_approval_receipt(receipt)?;
            }
            Ok(receipts.len())
        })
    }
}

fn map_handoff_record(row: &crate::sqlite::Statement<'_>) -> Result<HandoffRecord> {
    Ok(HandoffRecord {
        handoff_id: row.required_text(0)?,
        workspace_id: row.required_text(1)?,
        source_device_id: row.required_text(2)?,
        target_device_id: row.required_text(3)?,
        branch: row.required_text(4)?,
        base_commit: row.required_text(5)?,
        state: row.required_text(6)?,
        fencing_token: row.int64(7),
        execution_allowed: row.int64(8) != 0,
        inventory_json: row.text(9)?,
        inventory_sha256: row.text(10)?,
        inventory_source: row.text(11)?,
        snapshot_id: row.text(12)?,
        file_cursor: if row.is_null(13) {
            None
        } else {
            Some(row.int64(13))
        },
        manifest_sha256: row.text(14)?,
        manifest_json: row.text(15)?,
        last_operation_id: row.text(16)?,
        created_at: row.int64(17),
        updated_at: row.int64(18),
    })
}

fn map_handoff_operation(row: &crate::sqlite::Statement<'_>) -> Result<HandoffOperationRecord> {
    Ok(HandoffOperationRecord {
        operation_id: row.required_text(0)?,
        handoff_id: row.required_text(1)?,
        workspace_id: row.required_text(2)?,
        device_id: row.required_text(3)?,
        action: row.required_text(4)?,
        request_digest: row.required_text(5)?,
        request_json: row.required_text(6)?,
        expected_state: row.required_text(7)?,
        fencing_token: row.int64(8),
        status: row.required_text(9)?,
        response_json: row.text(10)?,
        attempts: row.int64(11),
        last_error: row.text(12)?,
        created_at: row.int64(13),
        updated_at: row.int64(14),
    })
}

pub fn new_handoff_record(
    handoff_id: &str,
    workspace_id: &str,
    source_device_id: &str,
    target_device_id: &str,
    branch: &str,
    base_commit: &str,
    state: &str,
    fencing_token: i64,
) -> HandoffRecord {
    let now = now_epoch();
    HandoffRecord {
        handoff_id: handoff_id.to_string(),
        workspace_id: workspace_id.to_string(),
        source_device_id: source_device_id.to_string(),
        target_device_id: target_device_id.to_string(),
        branch: branch.to_string(),
        base_commit: base_commit.to_string(),
        state: state.to_string(),
        fencing_token,
        execution_allowed: false,
        inventory_json: None,
        inventory_sha256: None,
        inventory_source: None,
        snapshot_id: None,
        file_cursor: None,
        manifest_sha256: None,
        manifest_json: None,
        last_operation_id: None,
        created_at: now,
        updated_at: now,
    }
}

fn option_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}

fn option_int(value: Option<i64>) -> Value {
    match value {
        Some(number) => Value::Int(number),
        None => Value::Null,
    }
}
