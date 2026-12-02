//! P3 本机交接核心：源端任务/线程/IDE 占用清单、稳定检查点、目标文件恢复
//! 与交接协议客户端。
//!
//! 输入为 `refactor/docs/P3项目交接协议.md`（`73bf8f0d`）。本模块只负责本机侧：
//! - 归一化清单（按各自 ID 排序的 UTF-8 JSON）与 `inventory_sha256`；
//! - `begin → inventory → commit_snapshot → release → acquire → reconcile →
//!   verify` 的稳定 `operation_id`、断线重试与结果持久化；
//! - 稳定检查点复核：待传/冲突/未提交修改存在时不推进，清单变化时重新
//!   `inventory`；
//! - 按固定快照恢复到空目录并逐文件核对哈希；
//! - 来源端审批回执的本地落盘（执行由负责人接入的原生适配器完成）。
//!
//! 真实 Codex 原生恢复与来源端审批执行不属于本模块；这里预留
//! `threads_verified`/`--target-inventory` 证据边界。

use crate::branch;
use crate::error::{Result, SyncError};
use crate::handoff_store::{
    new_handoff_record, ApprovalReceiptRecord, HandoffOperationRecord, HandoffRecord,
};
use crate::http::{encode_segment, HttpClient};
use crate::json::Value;
use crate::protocol::Lease;
use crate::scan::{self, STATE_DIR_NAME};
use crate::sha256::{sha256_file, sha256_hex};
use crate::store::{now_epoch, Cursor, PendingUpload, Store, STREAM_FILES};
use crate::SyncEngine;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const ACTION_BEGIN: &str = "begin";
pub const ACTION_INVENTORY: &str = "inventory";
pub const ACTION_COMMIT_SNAPSHOT: &str = "commit_snapshot";
pub const ACTION_RELEASE: &str = "release";
pub const ACTION_ACQUIRE: &str = "acquire";
pub const ACTION_RECONCILE: &str = "reconcile";
pub const ACTION_VERIFY: &str = "verify";

pub const STATE_ACTIVE: &str = "ACTIVE";
pub const STATE_QUIESCING: &str = "QUIESCING";
pub const STATE_SYNCING: &str = "SYNCING";
pub const STATE_SNAPSHOT_COMMITTED: &str = "SNAPSHOT_COMMITTED";
pub const STATE_LEASE_RELEASED: &str = "LEASE_RELEASED";
pub const STATE_TARGET_ACQUIRED: &str = "TARGET_ACQUIRED";
pub const STATE_RECONCILING: &str = "RECONCILING";

pub const BLOCKER_NEW_WRITER: &str = "new_writer";
pub const BLOCKER_ACTIVE_TASK: &str = "active_task";
pub const BLOCKER_IDE_OCCUPIED: &str = "ide_occupied";
pub const BLOCKER_APPROVAL_UNKNOWN: &str = "approval_unknown";
pub const BLOCKER_SOURCE_UNAVAILABLE: &str = "source_unavailable";

const KNOWN_BLOCKERS: &[&str] = &[
    BLOCKER_NEW_WRITER,
    BLOCKER_ACTIVE_TASK,
    BLOCKER_IDE_OCCUPIED,
    BLOCKER_APPROVAL_UNKNOWN,
    BLOCKER_SOURCE_UNAVAILABLE,
];

pub fn is_known_state(state: &str) -> bool {
    matches!(
        state,
        STATE_ACTIVE
            | STATE_QUIESCING
            | STATE_SYNCING
            | STATE_SNAPSHOT_COMMITTED
            | STATE_LEASE_RELEASED
            | STATE_TARGET_ACQUIRED
            | STATE_RECONCILING
    )
}

// ----------------------------------------------------------------------
// 清单
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRow {
    pub task_id: String,
    pub thread_id: String,
    pub state: String,
}

impl TaskRow {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("task_id", Value::str(self.task_id.clone())),
            ("thread_id", Value::str(self.thread_id.clone())),
            ("state", Value::str(self.state.clone())),
        ])
    }

    fn from_value(value: &Value) -> Result<TaskRow> {
        Ok(TaskRow {
            task_id: required_text(value, "task_id")?,
            thread_id: required_text(value, "thread_id")?,
            state: required_text(value, "state")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRow {
    pub thread_id: String,
    pub last_completed_turn_id: String,
    pub native_sha256: String,
    pub owner_device_id: String,
    pub pending_approval_ids: Vec<String>,
    pub mapped_cwd: Option<String>,
}

impl ThreadRow {
    pub fn to_json(&self) -> Value {
        let mut fields = vec![
            ("thread_id", Value::str(self.thread_id.clone())),
            (
                "last_completed_turn_id",
                Value::str(self.last_completed_turn_id.clone()),
            ),
            ("native_sha256", Value::str(self.native_sha256.clone())),
            (
                "owner_device_id",
                Value::str(self.owner_device_id.clone()),
            ),
            (
                "pending_approval_ids",
                Value::Array(
                    self.pending_approval_ids
                        .iter()
                        .cloned()
                        .map(Value::str)
                        .collect(),
                ),
            ),
        ];
        if let Some(cwd) = &self.mapped_cwd {
            fields.push(("mapped_cwd", Value::str(cwd.clone())));
        }
        Value::object(fields)
    }

    fn from_value(value: &Value) -> Result<ThreadRow> {
        let approvals = match value.get("pending_approval_ids") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(|text| text.to_string())
                        .ok_or_else(|| SyncError::Protocol("pending_approval_ids 含非字符串".to_string()))
                })
                .collect::<Result<Vec<_>>>()?,
            _ => {
                return Err(SyncError::Protocol(
                    "pending_approval_ids 不是数组".to_string(),
                ))
            }
        };
        let mapped_cwd = value.string_field("mapped_cwd");
        if let Some(cwd) = &mapped_cwd {
            if cwd != "." {
                scan::validate_rel_path(cwd)?;
            }
        }
        Ok(ThreadRow {
            thread_id: required_text(value, "thread_id")?,
            last_completed_turn_id: value
                .string_field("last_completed_turn_id")
                .unwrap_or_default(),
            native_sha256: required_text(value, "native_sha256")?,
            owner_device_id: required_text(value, "owner_device_id")?,
            pending_approval_ids: approvals,
            mapped_cwd,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeOccupancyRow {
    pub occupancy_id: String,
    pub device_id: String,
    pub path_id: String,
    pub state: String,
}

impl IdeOccupancyRow {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("occupancy_id", Value::str(self.occupancy_id.clone())),
            ("device_id", Value::str(self.device_id.clone())),
            ("path_id", Value::str(self.path_id.clone())),
            ("state", Value::str(self.state.clone())),
        ])
    }

    fn from_value(value: &Value) -> Result<IdeOccupancyRow> {
        Ok(IdeOccupancyRow {
            occupancy_id: required_text(value, "occupancy_id")?,
            device_id: required_text(value, "device_id")?,
            path_id: required_text(value, "path_id")?,
            state: required_text(value, "state")?,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Blocker {
    pub kind: String,
    pub id: String,
}

impl Blocker {
    pub fn new(kind: &str, id: &str) -> Blocker {
        Blocker {
            kind: kind.to_string(),
            id: id.to_string(),
        }
    }

    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("kind", Value::str(self.kind.clone())),
            ("id", Value::str(self.id.clone())),
        ])
    }

    fn from_value(value: &Value) -> Result<Blocker> {
        let kind = required_text(value, "kind")?;
        if !KNOWN_BLOCKERS.contains(&kind.as_str()) {
            return Err(SyncError::Protocol(format!("未知阻塞类型 {kind}")));
        }
        Ok(Blocker {
            kind,
            id: required_text(value, "id")?,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inventory {
    pub tasks: Vec<TaskRow>,
    pub threads: Vec<ThreadRow>,
    pub ide_occupancies: Vec<IdeOccupancyRow>,
    pub blockers: Vec<Blocker>,
}

impl Inventory {
    pub fn from_value(value: &Value) -> Result<Inventory> {
        let tasks = parse_array(value, "tasks", TaskRow::from_value)?;
        let threads = parse_array(value, "threads", ThreadRow::from_value)?;
        let ide = parse_array(value, "ide_occupancies", IdeOccupancyRow::from_value)?;
        let blockers = match value.get("blockers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(Blocker::from_value)
                .collect::<Result<Vec<_>>>()?,
            _ => return Err(SyncError::Protocol("blockers 不是数组".to_string())),
        };
        let inventory = Inventory {
            tasks,
            threads,
            ide_occupancies: ide,
            blockers,
        };
        inventory.validate()?;
        Ok(inventory)
    }

    pub fn validate(&self) -> Result<()> {
        unique_ids(self.tasks.iter().map(|row| row.task_id.as_str()), "task_id")?;
        unique_ids(
            self.threads.iter().map(|row| row.thread_id.as_str()),
            "thread_id",
        )?;
        unique_ids(
            self.ide_occupancies.iter().map(|row| row.occupancy_id.as_str()),
            "occupancy_id",
        )?;
        for task in &self.tasks {
            if task.thread_id.is_empty() {
                return Err(SyncError::Protocol(format!(
                    "任务 {} 缺少 thread_id",
                    task.task_id
                )));
            }
        }
        for thread in &self.threads {
            unique_ids(
                thread.pending_approval_ids.iter().map(String::as_str),
                "pending_approval_ids",
            )?;
        }
        for blocker in &self.blockers {
            if !KNOWN_BLOCKERS.contains(&blocker.kind.as_str()) {
                return Err(SyncError::Protocol(format!(
                    "未知阻塞类型 {}",
                    blocker.kind
                )));
            }
        }
        Ok(())
    }

    /// 按协议排序：各数组按自身 ID 排序，审批 ID 与阻塞项也固定顺序。
    pub fn canonical(&self) -> Inventory {
        let mut tasks = self.tasks.clone();
        tasks.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        let mut threads = self.threads.clone();
        threads.sort_by(|a, b| a.thread_id.cmp(&b.thread_id));
        for thread in &mut threads {
            thread.pending_approval_ids.sort();
        }
        let mut ide = self.ide_occupancies.clone();
        ide.sort_by(|a, b| a.occupancy_id.cmp(&b.occupancy_id));
        let mut blockers = self.blockers.clone();
        blockers.sort();
        blockers.dedup();
        Inventory {
            tasks,
            threads,
            ide_occupancies: ide,
            blockers,
        }
    }

    pub fn to_payload_json(&self) -> Value {
        let canonical = self.canonical();
        Value::object(vec![
            (
                "tasks",
                Value::Array(canonical.tasks.iter().map(TaskRow::to_json).collect()),
            ),
            (
                "threads",
                Value::Array(canonical.threads.iter().map(ThreadRow::to_json).collect()),
            ),
            (
                "ide_occupancies",
                Value::Array(
                    canonical
                        .ide_occupancies
                        .iter()
                        .map(IdeOccupancyRow::to_json)
                        .collect(),
                ),
            ),
            (
                "blockers",
                Value::Array(canonical.blockers.iter().map(Blocker::to_json).collect()),
            ),
        ])
    }

    pub fn sha256(&self) -> String {
        sha256_hex(self.to_payload_json().serialize().as_bytes())
    }

    pub fn has_blockers(&self) -> bool {
        !self.blockers.is_empty()
    }
}

fn parse_array<T>(
    value: &Value,
    key: &str,
    parse: impl Fn(&Value) -> Result<T>,
) -> Result<Vec<T>> {
    match value.get(key) {
        None | Some(Value::Null) => Err(SyncError::Protocol(format!(
            "清单缺少 {key} 数组"
        ))),
        Some(Value::Array(items)) => items.iter().map(parse).collect(),
        _ => Err(SyncError::Protocol(format!("{key} 不是数组"))),
    }
}

fn unique_ids<'a>(mut ids: impl Iterator<Item = &'a str>, label: &str) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids.by_ref() {
        if id.is_empty() {
            return Err(SyncError::Protocol(format!("{label} 为空")));
        }
        if !seen.insert(id.to_string()) {
            return Err(SyncError::Protocol(format!("{label} 重复: {id}")));
        }
    }
    Ok(())
}

fn required_text(value: &Value, key: &str) -> Result<String> {
    value
        .string_field(key)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| SyncError::Protocol(format!("缺少字符串字段 {key}")))
}

pub fn parse_inventory_file(path: &Path) -> Result<Inventory> {
    let text = fs::read_to_string(path).map_err(|error| {
        SyncError::Config(format!("读取清单 {} 失败: {error}", path.display()))
    })?;
    let value = Value::parse(&text).map_err(SyncError::Json)?;
    Inventory::from_value(&value)
}

fn task_is_active(state: &str) -> bool {
    !matches!(
        state.to_ascii_lowercase().as_str(),
        "idle" | "completed" | "closed" | "done" | "released"
    )
}

fn ide_is_occupied(state: &str) -> bool {
    !matches!(
        state.to_ascii_lowercase().as_str(),
        "closed" | "released"
    )
}

/// 从任务/线程/IDE 行推导协议阻塞项。
///
/// 冻结协议只有 `approval_unknown` 一种审批阻塞类型；这里把
/// `pending_approval_ids` 中尚未决定或结果未知的请求都登记为该类型，
/// 与“未决审批时保持等待”一致。
pub fn derive_blockers(inventory: &Inventory) -> Vec<Blocker> {
    let mut blockers = Vec::new();
    for task in &inventory.tasks {
        if task_is_active(&task.state) {
            blockers.push(Blocker::new(BLOCKER_ACTIVE_TASK, &task.task_id));
        }
    }
    for thread in &inventory.threads {
        for request_id in &thread.pending_approval_ids {
            blockers.push(Blocker::new(BLOCKER_APPROVAL_UNKNOWN, request_id));
        }
    }
    for ide in &inventory.ide_occupancies {
        if ide_is_occupied(&ide.state) {
            blockers.push(Blocker::new(BLOCKER_IDE_OCCUPIED, &ide.occupancy_id));
        }
    }
    blockers.sort();
    blockers.dedup();
    blockers
}

pub fn merge_blockers(left: &[Blocker], right: &[Blocker]) -> Vec<Blocker> {
    let mut all = left.to_vec();
    all.extend(right.iter().cloned());
    all.sort();
    all.dedup();
    all
}

/// 交接冻结后新增的写入者或占用。已释放的行不算新增写入者。
pub fn new_writer_blockers(frozen: &Inventory, current: &Inventory) -> Vec<Blocker> {
    let frozen_tasks = frozen
        .tasks
        .iter()
        .map(|row| row.task_id.as_str())
        .collect::<BTreeSet<_>>();
    let frozen_threads = frozen
        .threads
        .iter()
        .map(|row| row.thread_id.as_str())
        .collect::<BTreeSet<_>>();
    let frozen_ide = frozen
        .ide_occupancies
        .iter()
        .map(|row| row.occupancy_id.as_str())
        .collect::<BTreeSet<_>>();
    let mut blockers = Vec::new();
    for task in &current.tasks {
        if !frozen_tasks.contains(task.task_id.as_str()) && task_is_active(&task.state) {
            blockers.push(Blocker::new(BLOCKER_NEW_WRITER, &task.task_id));
        }
    }
    for thread in &current.threads {
        if !frozen_threads.contains(thread.thread_id.as_str()) {
            blockers.push(Blocker::new(BLOCKER_NEW_WRITER, &thread.thread_id));
            continue;
        }
        if let Some(previous) = frozen
            .threads
            .iter()
            .find(|row| row.thread_id == thread.thread_id)
        {
            if previous.owner_device_id != thread.owner_device_id {
                blockers.push(Blocker::new(BLOCKER_NEW_WRITER, &thread.thread_id));
            }
        }
    }
    for ide in &current.ide_occupancies {
        if !frozen_ide.contains(ide.occupancy_id.as_str()) && ide_is_occupied(&ide.state) {
            blockers.push(Blocker::new(BLOCKER_NEW_WRITER, &ide.occupancy_id));
        }
    }
    blockers.sort();
    blockers.dedup();
    blockers
}

// ----------------------------------------------------------------------
// 固定快照与规范化哈希
// ----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEntry {
    pub path: String,
    pub version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
}

impl ManifestEntry {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("path", Value::str(self.path.clone())),
            ("version", Value::Int(self.version)),
            ("sha256", option_string(&self.sha256)),
            ("size", Value::Int(self.size)),
            ("deleted", Value::Bool(self.deleted)),
        ])
    }

    fn from_value(value: &Value) -> Result<ManifestEntry> {
        Ok(ManifestEntry {
            path: required_text(value, "path")?,
            version: value
                .int_field("version")
                .ok_or_else(|| SyncError::Protocol("清单条目缺少 version".to_string()))?,
            sha256: value.string_field("sha256"),
            size: value.int_field("size").unwrap_or(0),
            deleted: value.bool_field("deleted").unwrap_or(false),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixedSnapshot {
    pub workspace_id: String,
    pub branch: String,
    pub snapshot_id: String,
    pub snapshot_seq: i64,
    pub head_seq: i64,
    pub entries: Vec<ManifestEntry>,
}

impl FixedSnapshot {
    pub fn parse(value: &Value, expected_workspace: &str, expected_branch: &str) -> Result<FixedSnapshot> {
        let workspace_id = value
            .string_field("workspace_id")
            .unwrap_or_else(|| expected_workspace.to_string());
        if workspace_id != expected_workspace {
            return Err(SyncError::Protocol(format!(
                "清单工作区 {workspace_id} 与 {expected_workspace} 不符"
            )));
        }
        let branch = required_text(value, "branch")?;
        if branch != expected_branch {
            return Err(SyncError::Protocol(format!(
                "清单分支 {branch} 与 {expected_branch} 不符"
            )));
        }
        let entries = match value.get("entries") {
            Some(Value::Array(items)) => items
                .iter()
                .map(ManifestEntry::from_value)
                .collect::<Result<Vec<_>>>()?,
            _ => return Err(SyncError::Protocol("清单缺少 entries 数组".to_string())),
        };
        let mut snapshot = FixedSnapshot {
            workspace_id,
            branch,
            snapshot_id: required_text(value, "snapshot_id")?,
            snapshot_seq: value
                .int_field("snapshot_seq")
                .ok_or_else(|| SyncError::Protocol("清单缺少 snapshot_seq".to_string()))?,
            head_seq: value.int_field("head_seq").unwrap_or(0),
            entries,
        };
        snapshot
            .entries
            .sort_by(|left, right| left.path.cmp(&right.path));
        validate_manifest_entries(&snapshot.entries)?;
        Ok(snapshot)
    }

    fn canonical_entries(&self) -> Value {
        let mut entries = self.entries.clone();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Value::Array(entries.iter().map(ManifestEntry::to_json).collect())
    }

    pub fn canonical_json(&self) -> Value {
        Value::object(vec![
            ("branch", Value::str(self.branch.clone())),
            ("entries", self.canonical_entries()),
            ("snapshot_id", Value::str(self.snapshot_id.clone())),
            ("snapshot_seq", Value::Int(self.snapshot_seq)),
        ])
    }

    pub fn sha256(&self) -> String {
        sha256_hex(self.canonical_entries().serialize().as_bytes())
    }

    pub fn entry_map(&self) -> BTreeMap<String, &ManifestEntry> {
        self.entries
            .iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect()
    }
}

fn validate_manifest_entries(entries: &[ManifestEntry]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for entry in entries {
        scan::validate_rel_path(&entry.path)?;
        if !seen.insert(entry.path.clone()) {
            return Err(SyncError::Protocol(format!(
                "清单路径重复: {}",
                entry.path
            )));
        }
        if !entry.deleted {
            let sha = entry
                .sha256
                .as_deref()
                .ok_or_else(|| SyncError::Protocol(format!("清单 {} 缺少 sha256", entry.path)))?;
            if sha.len() != 64 || !sha.chars().all(|ch| ch.is_ascii_hexdigit()) {
                return Err(SyncError::Protocol(format!(
                    "清单 {} 的 sha256 格式错误",
                    entry.path
                )));
            }
        }
    }
    Ok(())
}

pub fn parse_snapshot_value(
    value: &Value,
    expected_workspace: &str,
    expected_branch: &str,
) -> Result<FixedSnapshot> {
    FixedSnapshot::parse(value, expected_workspace, expected_branch)
}

/// 解析回滚基线清单：接受 `{"entries":[...]}` 或条目数组。
pub fn parse_manifest_entries(value: &Value) -> Result<Vec<ManifestEntry>> {
    let items = match value {
        Value::Array(items) => items.as_slice(),
        Value::Object(_) => match value.get("entries") {
            Some(Value::Array(items)) => items.as_slice(),
            _ => return Err(SyncError::Protocol("基线清单缺少 entries 数组".to_string())),
        },
        _ => return Err(SyncError::Protocol("基线清单不是对象或数组".to_string())),
    };
    let mut entries = items
        .iter()
        .map(ManifestEntry::from_value)
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|left, right| left.path.cmp(&right.path));
    validate_manifest_entries(&entries)?;
    Ok(entries)
}

// ----------------------------------------------------------------------
// 交接协议客户端
// ----------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct HandoffReceipt {
    pub handoff_id: String,
    pub operation_id: String,
    pub state: String,
    pub source_device_id: String,
    pub target_device_id: String,
    pub fencing_token: i64,
    pub execution_allowed: bool,
    pub blockers: Vec<Blocker>,
    pub replayed: bool,
    pub snapshot_id: Option<String>,
    pub file_cursor: Option<i64>,
    pub manifest_sha256: Option<String>,
    pub inventory_sha256: Option<String>,
}

impl HandoffReceipt {
    pub fn parse(value: &Value) -> Result<HandoffReceipt> {
        let state = required_text(value, "state")?;
        if !is_known_state(&state) {
            return Err(SyncError::Protocol(format!("未知交接状态 {state}")));
        }
        let blockers = match value.get("blockers") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(Blocker::from_value)
                .collect::<Result<Vec<_>>>()?,
            _ => return Err(SyncError::Protocol("回执 blockers 不是数组".to_string())),
        };
        Ok(HandoffReceipt {
            handoff_id: required_text(value, "handoff_id")?,
            operation_id: required_text(value, "operation_id")?,
            state,
            source_device_id: required_text(value, "source_device_id")?,
            target_device_id: required_text(value, "target_device_id")?,
            fencing_token: value
                .int_field("fencing_token")
                .ok_or_else(|| SyncError::Protocol("回执缺少 fencing_token".to_string()))?,
            execution_allowed: value.bool_field("execution_allowed").unwrap_or(false),
            blockers,
            replayed: value.bool_field("replayed").unwrap_or(false),
            snapshot_id: value.string_field("snapshot_id"),
            file_cursor: value.int_field("file_cursor"),
            manifest_sha256: value.string_field("manifest_sha256"),
            inventory_sha256: value.string_field("inventory_sha256"),
        })
    }

    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("handoff_id", Value::str(self.handoff_id.clone())),
            ("operation_id", Value::str(self.operation_id.clone())),
            ("state", Value::str(self.state.clone())),
            (
                "source_device_id",
                Value::str(self.source_device_id.clone()),
            ),
            (
                "target_device_id",
                Value::str(self.target_device_id.clone()),
            ),
            ("fencing_token", Value::Int(self.fencing_token)),
            (
                "execution_allowed",
                Value::Bool(self.execution_allowed),
            ),
            (
                "blockers",
                Value::Array(self.blockers.iter().map(Blocker::to_json).collect()),
            ),
            ("replayed", Value::Bool(self.replayed)),
            ("snapshot_id", option_string(&self.snapshot_id)),
            ("file_cursor", option_int(self.file_cursor)),
            (
                "manifest_sha256",
                option_string(&self.manifest_sha256),
            ),
            (
                "inventory_sha256",
                option_string(&self.inventory_sha256),
            ),
        ])
    }
}

/// 规范化交接请求摘要。字段与 B3 共用；数组内容由调用方先按协议排序。
pub fn handoff_request_digest(
    handoff_id: &str,
    device_id: &str,
    action: &str,
    expected_state: &str,
    fencing_token: i64,
    payload: &Value,
) -> String {
    let canonical = Value::object(vec![
        ("action", Value::str(action)),
        ("device_id", Value::str(device_id)),
        ("expected_state", Value::str(expected_state)),
        ("fencing_token", Value::Int(fencing_token)),
        ("handoff_id", Value::str(handoff_id)),
        ("payload", payload.clone()),
    ]);
    sha256_hex(canonical.serialize().as_bytes())
}

pub fn operation_id_for(handoff_id: &str, action: &str, digest: &str) -> String {
    let prefix = digest.get(..12).unwrap_or(digest);
    format!("{handoff_id}-{action}-{prefix}")
}

#[derive(Clone, Debug)]
pub struct HandoffOutcome {
    pub receipt: HandoffReceipt,
    pub record: HandoffRecord,
}

impl HandoffOutcome {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("handoff", self.receipt.to_json()),
            ("record", self.record.to_json()),
            (
                "blockers",
                Value::Array(self.receipt.blockers.iter().map(Blocker::to_json).collect()),
            ),
            (
                "inventory_sha256",
                option_string(&self.record.inventory_sha256),
            ),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct CheckpointOptions {
    pub sync: bool,
    pub refresh: bool,
}

impl Default for CheckpointOptions {
    fn default() -> Self {
        CheckpointOptions {
            sync: true,
            refresh: false,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct CheckpointReport {
    pub committed: bool,
    pub stable: bool,
    pub inventory_changed: bool,
    pub reasons: Vec<String>,
    pub pending: Vec<PendingUpload>,
    pub confirmed_files: usize,
    pub local_files: usize,
    pub snapshot_id: Option<String>,
    pub file_cursor: Option<i64>,
    pub manifest_sha256: Option<String>,
    pub inventory_sha256: Option<String>,
    pub record: Option<HandoffRecord>,
    pub receipt: Option<HandoffReceipt>,
}

impl CheckpointReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("committed", Value::Bool(self.committed)),
            ("stable", Value::Bool(self.stable)),
            (
                "inventory_changed",
                Value::Bool(self.inventory_changed),
            ),
            (
                "reasons",
                Value::Array(self.reasons.iter().cloned().map(Value::str).collect()),
            ),
            (
                "pending",
                Value::Array(self.pending.iter().map(pending_json).collect()),
            ),
            ("pending_count", Value::Int(self.pending.len() as i64)),
            ("confirmed_files", Value::Int(self.confirmed_files as i64)),
            ("local_files", Value::Int(self.local_files as i64)),
            ("snapshot_id", option_string(&self.snapshot_id)),
            ("file_cursor", option_int(self.file_cursor)),
            (
                "manifest_sha256",
                option_string(&self.manifest_sha256),
            ),
            (
                "inventory_sha256",
                option_string(&self.inventory_sha256),
            ),
            (
                "state",
                Value::str(
                    self.record
                        .as_ref()
                        .map(|record| record.state.clone())
                        .unwrap_or_default(),
                ),
            ),
            (
                "receipt",
                match &self.receipt {
                    Some(receipt) => receipt.to_json(),
                    None => Value::Null,
                },
            ),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct RecoveryVerification {
    pub path_mapping_verified: bool,
    pub files_checked: usize,
    pub bytes_checked: u64,
    pub missing: Vec<String>,
    pub mismatched: Vec<String>,
    pub extra: Vec<String>,
    pub deleted_present: Vec<String>,
}

impl RecoveryVerification {
    pub fn is_ok(&self) -> bool {
        self.path_mapping_verified
            && self.missing.is_empty()
            && self.mismatched.is_empty()
            && self.extra.is_empty()
            && self.deleted_present.is_empty()
    }

    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "path_mapping_verified",
                Value::Bool(self.path_mapping_verified),
            ),
            ("files_checked", Value::Int(self.files_checked as i64)),
            ("bytes_checked", Value::Int(self.bytes_checked as i64)),
            ("missing", string_array(&self.missing)),
            ("mismatched", string_array(&self.mismatched)),
            ("extra", string_array(&self.extra)),
            (
                "deleted_present",
                string_array(&self.deleted_present),
            ),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct RecoveryReport {
    pub target_dir: String,
    pub empty_before: bool,
    pub snapshot_id: String,
    pub file_cursor: i64,
    pub manifest_sha256: String,
    pub files_expected: usize,
    pub files_written: usize,
    pub deleted_paths: usize,
    pub bytes_written: u64,
    pub verification: RecoveryVerification,
}

impl RecoveryReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("recovered", Value::Bool(self.verification.is_ok())),
            ("target_dir", Value::str(self.target_dir.clone())),
            ("empty_before", Value::Bool(self.empty_before)),
            ("snapshot_id", Value::str(self.snapshot_id.clone())),
            ("file_cursor", Value::Int(self.file_cursor)),
            (
                "manifest_sha256",
                Value::str(self.manifest_sha256.clone()),
            ),
            ("files_expected", Value::Int(self.files_expected as i64)),
            ("files_written", Value::Int(self.files_written as i64)),
            ("deleted_paths", Value::Int(self.deleted_paths as i64)),
            ("bytes_written", Value::Int(self.bytes_written as i64)),
            ("verification", self.verification.to_json()),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct VerifyReport {
    pub sent: bool,
    pub verified: bool,
    pub reasons: Vec<String>,
    pub path_mapping_verified: bool,
    pub threads_verified: bool,
    pub record: Option<HandoffRecord>,
    pub receipt: Option<HandoffReceipt>,
}

impl VerifyReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("sent", Value::Bool(self.sent)),
            ("verified", Value::Bool(self.verified)),
            (
                "reasons",
                Value::Array(self.reasons.iter().cloned().map(Value::str).collect()),
            ),
            (
                "path_mapping_verified",
                Value::Bool(self.path_mapping_verified),
            ),
            ("threads_verified", Value::Bool(self.threads_verified)),
            (
                "state",
                Value::str(
                    self.record
                        .as_ref()
                        .map(|record| record.state.clone())
                        .unwrap_or_default(),
                ),
            ),
            (
                "receipt",
                match &self.receipt {
                    Some(receipt) => receipt.to_json(),
                    None => Value::Null,
                },
            ),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct HandoffStatus {
    pub records: Vec<HandoffRecord>,
    pub operations: Vec<HandoffOperationRecord>,
}

impl HandoffStatus {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "handoffs",
                Value::Array(
                    self.records
                        .iter()
                        .map(HandoffRecord::to_json)
                        .collect(),
                ),
            ),
            (
                "operations",
                Value::Array(
                    self.operations
                        .iter()
                        .map(HandoffOperationRecord::to_json)
                        .collect(),
                ),
            ),
        ])
    }
}

pub struct HandoffEngine {
    config: crate::Config,
    store: Store,
    client: HttpClient,
}

impl HandoffEngine {
    pub fn new(config: crate::Config) -> Result<HandoffEngine> {
        let store = Store::open(&config.state_dir())?;
        let client = HttpClient::new(&config.server_url, &config.token)?;
        Ok(HandoffEngine {
            config,
            store,
            client,
        })
    }

    pub fn config(&self) -> &crate::Config {
        &self.config
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn status(&self, handoff_id: Option<&str>) -> Result<HandoffStatus> {
        if let Some(handoff_id) = handoff_id {
            let record = self
                .store
                .get_handoff_record(handoff_id)?
                .ok_or_else(|| SyncError::Protocol(format!("本机没有交接记录 {handoff_id}")))?;
            let operations = self.store.list_handoff_operations(handoff_id)?;
            Ok(HandoffStatus {
                records: vec![record],
                operations,
            })
        } else {
            Ok(HandoffStatus {
                records: self.store.list_handoff_records()?,
                operations: Vec::new(),
            })
        }
    }

    /// 从服务端读取交接记录并落盘。目标端首次取得、核对和恢复前使用。
    pub fn pull_record(&self, handoff_id: &str) -> Result<HandoffRecord> {
        let path = format!(
            "/api/v1/workspaces/{}/handoff/{}",
            encode_segment(&self.config.workspace_id),
            encode_segment(handoff_id)
        );
        let value = self.client.get_json(&path)?;
        let checkpoint = value.get("file_checkpoint").unwrap_or(&value);
        let now = now_epoch();
        let existing = self.store.get_handoff_record(handoff_id)?;
        let mut record = HandoffRecord {
            handoff_id: value
                .string_field("handoff_id")
                .unwrap_or_else(|| handoff_id.to_string()),
            workspace_id: self.config.workspace_id.clone(),
            source_device_id: required_text(&value, "source_device_id")?,
            target_device_id: required_text(&value, "target_device_id")?,
            branch: value
                .string_field("branch")
                .unwrap_or_else(|| self.config.branch.clone()),
            base_commit: value.string_field("base_commit").unwrap_or_default(),
            state: required_text(&value, "state")?,
            fencing_token: value.int_field("fencing_token").unwrap_or(0),
            execution_allowed: value.bool_field("execution_allowed").unwrap_or(false),
            inventory_json: value.get("inventory").map(Value::serialize),
            inventory_sha256: checkpoint.string_field("inventory_sha256"),
            inventory_source: existing
                .as_ref()
                .and_then(|row| row.inventory_source.clone()),
            snapshot_id: checkpoint.string_field("snapshot_id"),
            file_cursor: checkpoint.int_field("file_cursor"),
            manifest_sha256: checkpoint.string_field("manifest_sha256"),
            manifest_json: None,
            last_operation_id: None,
            created_at: existing.as_ref().map(|row| row.created_at).unwrap_or(now),
            updated_at: now,
        };
        if let Some(snapshot_id) = record.snapshot_id.clone() {
            let snapshot = self.fetch_fixed_snapshot(Some(&snapshot_id))?;
            if let Some(expected) = &record.manifest_sha256 {
                if &snapshot.sha256() != expected {
                    return Err(SyncError::Protocol(
                        "服务端固定快照与交接记录哈希不符".to_string(),
                    ));
                }
            }
            record.manifest_json = Some(snapshot.canonical_json().serialize());
        }
        self.store.save_handoff_record(&record)?;
        Ok(record)
    }

    fn fetch_fixed_snapshot(&self, expected_id: Option<&str>) -> Result<FixedSnapshot> {
        let endpoint = format!(
            "/api/v1/workspaces/{}/manifest",
            encode_segment(&self.config.workspace_id),
        );
        let first_path = match expected_id {
            Some(id) => format!("{endpoint}?snapshot_id={}", encode_segment(id)),
            None => endpoint.clone(),
        };
        let mut value = self.client.get_json(&first_path)?;
        let mut snapshot = parse_snapshot_value(&value, &self.config.workspace_id, &self.config.branch)?;
        if expected_id.is_some_and(|id| id != snapshot.snapshot_id) {
            return Err(SyncError::Protocol("返回了不同的固定快照".to_string()));
        }
        let fixed_path = format!("{endpoint}?snapshot_id={}", encode_segment(&snapshot.snapshot_id));
        let mut seen = BTreeSet::new();
        while let Some(cursor) = value.string_field("next_cursor").filter(|cursor| !cursor.is_empty()) {
            if !seen.insert(cursor.clone()) {
                return Err(SyncError::Protocol("快照分页游标重复".to_string()));
            }
            value = self.client.get_json(&format!("{fixed_path}&cursor={}", encode_segment(&cursor)))?;
            let page = parse_snapshot_value(&value, &self.config.workspace_id, &self.config.branch)?;
            if page.snapshot_id != snapshot.snapshot_id || page.snapshot_seq != snapshot.snapshot_seq {
                return Err(SyncError::Protocol("快照分页的标识或序号不一致".to_string()));
            }
            snapshot.entries.extend(page.entries);
        }
        snapshot.entries.sort_by(|left, right| left.path.cmp(&right.path));
        validate_manifest_entries(&snapshot.entries)?;
        Ok(snapshot)
    }

    pub fn begin(
        &self,
        handoff_id: &str,
        target_device_id: &str,
        base_commit: Option<&str>,
    ) -> Result<HandoffOutcome> {
        if handoff_id.is_empty() || target_device_id.is_empty() {
            return Err(SyncError::Config(
                "需要 --handoff-id 与 --target-device-id".to_string(),
            ));
        }
        if target_device_id == self.config.device_id {
            return Err(SyncError::Config(
                "源端与目标设备不能相同".to_string(),
            ));
        }
        if let Some(existing) = self.store.get_handoff_record(handoff_id)? {
            return Err(SyncError::Config(format!(
                "本机已有交接记录 {}（状态 {}），请先查询或完成该交接",
                existing.handoff_id, existing.state
            )));
        }
        let branch_state = branch::inspect(&self.config.project_dir, &self.config.branch);
        if !branch_state.is_ok() {
            return Err(SyncError::Protocol(format!(
                "开始交接前 Git 状态不满足: {}",
                branch_state
                    .paused_reason()
                    .unwrap_or_else(|| branch_state.as_text())
            )));
        }
        let base_commit = base_commit
            .map(|text| text.to_string())
            .or_else(|| branch::head_commit(&self.config.project_dir))
            .unwrap_or_default();
        let existing_lease = self
            .store
            .load_lease()?
            .filter(|lease| lease.device_id == self.config.device_id);
        let acquired_lease = existing_lease.is_none();
        let lease = self.ensure_source_lease()?;
        let fencing_token = lease.fencing_token;
        let record = new_handoff_record(
            handoff_id,
            &self.config.workspace_id,
            &self.config.device_id,
            target_device_id,
            &self.config.branch,
            &base_commit,
            STATE_ACTIVE,
            fencing_token,
        );
        let payload = Value::object(vec![
            ("target_device_id", Value::str(target_device_id)),
            ("branch", Value::str(self.config.branch.clone())),
            ("base_commit", Value::str(base_commit)),
        ]);
        match self.advance(&record, ACTION_BEGIN, payload) {
            Ok((receipt, updated)) => {
                self.store.save_handoff_record(&updated)?;
                Ok(HandoffOutcome {
                    receipt,
                    record: updated,
                })
            }
            Err(error) => {
                if acquired_lease {
                    self.release_source_lease_best_effort();
                }
                Err(error)
            }
        }
    }

    pub fn send_inventory(
        &self,
        handoff_id: &str,
        inventory_source: &Path,
    ) -> Result<HandoffOutcome> {
        let record = self.require_source(handoff_id)?;
        let inventory = self.load_inventory(inventory_source, &record)?;
        self.send_inventory_value(&record, inventory_source, inventory)
    }

    fn send_inventory_value(
        &self,
        record: &HandoffRecord,
        inventory_source: &Path,
        inventory: Inventory,
    ) -> Result<HandoffOutcome> {
        let inventory = inventory.canonical();
        let inventory_sha256 = inventory.sha256();
        let payload = inventory.to_payload_json();
        let (receipt, mut updated) = self.advance(record, ACTION_INVENTORY, payload)?;
        updated.inventory_json = Some(inventory.to_payload_json().serialize());
        updated.inventory_sha256 = Some(inventory_sha256.clone());
        updated.inventory_source = Some(inventory_source.to_string_lossy().to_string());
        if record.inventory_sha256.as_deref() != Some(inventory_sha256.as_str()) {
            // 清单内容变化后旧快照不再代表同一交接点。
            updated.snapshot_id = None;
            updated.file_cursor = None;
            updated.manifest_sha256 = None;
            updated.manifest_json = None;
        }
        self.store.save_handoff_record(&updated)?;
        Ok(HandoffOutcome {
            receipt,
            record: updated,
        })
    }

    fn load_inventory(
        &self,
        inventory_source: &Path,
        record: &HandoffRecord,
    ) -> Result<Inventory> {
        let mut inventory = parse_inventory_file(inventory_source)?;
        let derived = derive_blockers(&inventory);
        let mut blockers = merge_blockers(&inventory.blockers, &derived);
        if let Some(frozen_json) = &record.inventory_json {
            let frozen = Inventory::from_value(
                &Value::parse(frozen_json).map_err(SyncError::Json)?,
            )?;
            blockers = merge_blockers(&blockers, &new_writer_blockers(&frozen, &inventory));
        }
        inventory.blockers = blockers;
        inventory.validate()?;
        Ok(inventory)
    }

    pub fn checkpoint(
        &self,
        handoff_id: &str,
        options: &CheckpointOptions,
    ) -> Result<CheckpointReport> {
        let mut record = self.require_source(handoff_id)?;
        if record.state != STATE_QUIESCING && record.state != STATE_SYNCING {
            return Err(SyncError::Protocol(format!(
                "交接 {} 当前状态 {} 不允许提交检查点",
                handoff_id, record.state
            )));
        }
        let inventory_source_text = record
            .inventory_source
            .clone()
            .ok_or_else(|| SyncError::Config("尚未执行 inventory，缺少占用清单来源".to_string()))?;
        let inventory_source = PathBuf::from(&inventory_source_text);

        // 1. 重新核对完整占用清单；来源不可读时用冻结清单加阻塞项等待。
        let recheck = self.recheck_inventory(&record, &inventory_source);
        let mut report = CheckpointReport::default();
        match recheck {
            Ok(inventory) => {
                let sha = inventory.sha256();
                if record.inventory_sha256.as_deref() != Some(sha.as_str()) {
                    let outcome =
                        self.send_inventory_value(&record, &inventory_source, inventory)?;
                    report.inventory_changed = true;
                    report.stable = false;
                    report.reasons.push("inventory_changed".to_string());
                    report.reasons.extend(
                        outcome
                            .receipt
                            .blockers
                            .iter()
                            .map(|blocker| format!("blocker:{}:{}", blocker.kind, blocker.id)),
                    );
                    report.inventory_sha256 = outcome.record.inventory_sha256.clone();
                    report.record = Some(outcome.record);
                    report.receipt = Some(outcome.receipt);
                    return Ok(report);
                }
                if inventory.has_blockers() {
                    report.stable = false;
                    report.reasons.extend(
                        inventory
                            .blockers
                            .iter()
                            .map(|blocker| format!("blocker:{}:{}", blocker.kind, blocker.id)),
                    );
                    report.record = Some(record);
                    return Ok(report);
                }
            }
            Err(_) => {
                let frozen = parse_frozen_inventory(&record)?;
                let mut inventory = frozen.clone();
                inventory
                    .blockers
                    .push(Blocker::new(BLOCKER_SOURCE_UNAVAILABLE, handoff_id));
                let outcome =
                    self.send_inventory_value(&record, &inventory_source, inventory)?;
                report.stable = false;
                report.inventory_changed = true;
                report.reasons.push(format!(
                    "source_unavailable:{}",
                    inventory_source.display()
                ));
                report.record = Some(outcome.record);
                report.receipt = Some(outcome.receipt);
                return Ok(report);
            }
        }

        // 2. 尝试排空待传并拉取事件；失败或仍有待传项时保持等待。
        if options.sync {
            if let Err(error) = self.flush_sync(&mut report) {
                report.stable = false;
                report.reasons.push(format!("sync:{error}"));
                report.record = Some(record);
                return Ok(report);
            }
            // 同步过程中租约可能被续租或重新取得；后续推进使用最新代次。
            if let Some(lease) = self.store.load_lease()? {
                if lease.device_id == self.config.device_id
                    && lease.fencing_token != record.fencing_token
                {
                    record.fencing_token = lease.fencing_token;
                    record.updated_at = now_epoch();
                    self.store.save_handoff_record(&record)?;
                }
            }
        }
        self.collect_unstable_reasons(&mut report)?;
        if !report.reasons.is_empty() {
            report.stable = false;
            report.record = Some(record);
            return Ok(report);
        }

        // 3. 固定快照：同一次重试复用已落盘的快照，避免响应丢失后换快照。
        let cursor = self
            .store
            .get_cursor(STREAM_FILES)?
            .map(|value: Cursor| value.last_applied_seq)
            .unwrap_or(0);
        let reused = !options.refresh
            && record.snapshot_id.is_some()
            && record.manifest_sha256.is_some()
            && record.file_cursor == Some(cursor)
            && record.manifest_json.is_some();
        let (snapshot, snapshot_json) = if reused {
            let text = record.manifest_json.clone().unwrap_or_default();
            let value = Value::parse(&text).map_err(SyncError::Json)?;
            let snapshot =
                parse_snapshot_value(&value, &self.config.workspace_id, &self.config.branch)?;
            if snapshot.sha256() != record.manifest_sha256.clone().unwrap_or_default() {
                report.stable = false;
                report.reasons.push("checkpoint_hash_mismatch".to_string());
                report.record = Some(record);
                return Ok(report);
            }
            (snapshot, text)
        } else {
            let snapshot = self.fetch_fixed_snapshot(None)?;
            let text = snapshot.canonical_json().serialize();
            (snapshot, text)
        };
        if let Err(reason) = self.snapshot_matches_local(&snapshot, cursor)? {
            report.stable = false;
            report.reasons.push(reason);
            report.record = Some(record);
            return Ok(report);
        }

        let manifest_sha256 = snapshot.sha256();
        let inventory_sha256 = record
            .inventory_sha256
            .clone()
            .ok_or_else(|| SyncError::Protocol("缺少 inventory_sha256".to_string()))?;

        // 4. 先落盘检查点，再发送 commit_snapshot；断线重试复用同一快照与操作 ID。
        record.snapshot_id = Some(snapshot.snapshot_id.clone());
        record.file_cursor = Some(snapshot.snapshot_seq);
        record.manifest_sha256 = Some(manifest_sha256.clone());
        record.manifest_json = Some(snapshot_json);
        record.updated_at = now_epoch();
        self.store.save_handoff_record(&record)?;

        report.stable = true;
        report.local_files = snapshot
            .entries
            .iter()
            .filter(|entry| !entry.deleted)
            .count();
        report.confirmed_files = report.local_files;
        report.snapshot_id = Some(snapshot.snapshot_id.clone());
        report.file_cursor = Some(snapshot.snapshot_seq);
        report.manifest_sha256 = Some(manifest_sha256.clone());
        report.inventory_sha256 = Some(inventory_sha256.clone());
        let payload = Value::object(vec![
            ("snapshot_id", Value::str(snapshot.snapshot_id)),
            ("file_cursor", Value::Int(snapshot.snapshot_seq)),
            ("manifest_sha256", Value::str(manifest_sha256)),
            ("inventory_sha256", Value::str(inventory_sha256)),
        ]);
        match self.advance(&record, ACTION_COMMIT_SNAPSHOT, payload) {
            Ok((receipt, updated)) => {
                self.store.save_handoff_record(&updated)?;
                report.committed = true;
                report.record = Some(updated);
                report.receipt = Some(receipt);
            }
            Err(error) => {
                // 响应可能丢失而服务端已经提交：先按 handoff_id 查询，若服务端
                // 已持久化同一快照则直接采用，避免下一次换快照后被状态冲突卡住。
                report.reasons.push(format!("commit_snapshot:{error}"));
                let local_snapshot = report.snapshot_id.clone();
                match self.pull_record(handoff_id) {
                    Ok(remote)
                        if remote.state == STATE_SNAPSHOT_COMMITTED
                            && remote.snapshot_id == local_snapshot =>
                    {
                        report.committed = true;
                        report.stable = true;
                        report.reasons.clear();
                        report.snapshot_id = remote.snapshot_id.clone();
                        report.file_cursor = remote.file_cursor;
                        report.manifest_sha256 = remote.manifest_sha256.clone();
                        report.inventory_sha256 = remote.inventory_sha256.clone();
                        self.mark_commit_recovered_by_query(handoff_id)?;
                        report.record = Some(remote);
                    }
                    Ok(remote) => {
                        report.record = Some(remote);
                    }
                    Err(_) => {
                        report.record = Some(record);
                    }
                }
            }
        }
        Ok(report)
    }

    fn recheck_inventory(
        &self,
        record: &HandoffRecord,
        inventory_source: &Path,
    ) -> Result<Inventory> {
        let mut inventory = parse_inventory_file(inventory_source)?;
        let derived = derive_blockers(&inventory);
        let mut blockers = merge_blockers(&inventory.blockers, &derived);
        if let Some(frozen_json) = &record.inventory_json {
            let frozen =
                Inventory::from_value(&Value::parse(frozen_json).map_err(SyncError::Json)?)?;
            blockers = merge_blockers(&blockers, &new_writer_blockers(&frozen, &inventory));
        }
        inventory.blockers = blockers;
        inventory.validate()?;
        Ok(inventory)
    }

    fn flush_sync(&self, report: &mut CheckpointReport) -> Result<()> {
        let mut engine = SyncEngine::new(self.config.clone())?;
        let sync_report = engine.sync_once()?;
        if sync_report.paused {
            report
                .reasons
                .push(format!("sync_paused:{}", sync_report.paused_reason.unwrap_or_default()));
        }
        for error in &sync_report.errors {
            report.reasons.push(format!("sync_error:{error}"));
        }
        for warning in &sync_report.warnings {
            // 警告不阻止检查点，但留在报告中供复核。
            report.reasons.push(format!("sync_warning:{warning}"));
        }
        Ok(())
    }

    fn collect_unstable_reasons(&self, report: &mut CheckpointReport) -> Result<()> {
        let pending = self.store.list_pending()?;
        for item in &pending {
            report.reasons.push(format!(
                "pending_upload:{}:{}",
                item.status, item.path
            ));
        }
        report.pending = pending;
        for conflict in self.store.unresolved_conflicts()? {
            report.reasons.push(format!("unresolved_conflict:{}", conflict.path));
        }
        let branch_state = branch::inspect(&self.config.project_dir, &self.config.branch);
        if !branch_state.is_ok() {
            report.reasons.push(format!(
                "branch:{}",
                branch_state
                    .paused_reason()
                    .unwrap_or_else(|| branch_state.as_text())
            ));
        }
        let scan_report =
            scan::scan_project(&self.config.project_dir, self.store.state_dir())?;
        report.local_files = scan_report.files.len();
        let baselines = self.store.all_path_states()?;
        for path in scan_report.files.keys() {
            match baselines.get(path) {
                None => report.reasons.push(format!("uncommitted:{path}")),
                Some(state) => {
                    if state.deleted
                        || state.sha256.as_deref()
                            != Some(scan_report.files[path].sha256.as_str())
                    {
                        report.reasons.push(format!("uncommitted:{path}"));
                    }
                }
            }
        }
        for (path, state) in &baselines {
            if !state.deleted && !scan_report.files.contains_key(path) {
                report.reasons.push(format!("uncommitted_delete:{path}"));
            }
        }
        report
            .reasons
            .dedup();
        report.confirmed_files = report
            .local_files
            .saturating_sub(report.pending.len());
        Ok(())
    }

    fn snapshot_matches_local(
        &self,
        snapshot: &FixedSnapshot,
        cursor: i64,
    ) -> Result<std::result::Result<(), String>> {
        if snapshot.snapshot_seq != cursor {
            return Ok(Err(format!(
                "cursor_behind_snapshot:cursor={cursor},snapshot={}",
                snapshot.snapshot_seq
            )));
        }
        let scan_report =
            scan::scan_project(&self.config.project_dir, self.store.state_dir())?;
        let entries = snapshot.entry_map();
        for (path, entry) in &entries {
            if entry.deleted {
                if scan_report.files.contains_key(path) {
                    return Ok(Err(format!("checkpoint_file_present:{path}")));
                }
            } else {
                match scan_report.files.get(path) {
                    None => return Ok(Err(format!("checkpoint_file_missing:{path}"))),
                    Some(file) => {
                        if entry.sha256.as_deref() != Some(file.sha256.as_str())
                            || entry.size != file.size as i64
                        {
                            return Ok(Err(format!("checkpoint_file_changed:{path}")));
                        }
                    }
                }
            }
        }
        for path in scan_report.files.keys() {
            if !entries.contains_key(path) {
                return Ok(Err(format!("checkpoint_file_extra:{path}")));
            }
        }
        Ok(Ok(()))
    }

    pub fn release(&self, handoff_id: &str) -> Result<HandoffOutcome> {
        let record = self.require_source(handoff_id)?;
        let inventory_sha256 = record
            .inventory_sha256
            .clone()
            .ok_or_else(|| SyncError::Protocol("缺少 inventory_sha256".to_string()))?;
        let payload = Value::object(vec![(
            "inventory_sha256",
            Value::str(inventory_sha256),
        )]);
        let (receipt, updated) = self.advance(&record, ACTION_RELEASE, payload)?;
        self.store.save_handoff_record(&updated)?;
        // 服务端已在同一事务撤销旧写权；本机不再保留该租约。
        self.store.clear_lease()?;
        Ok(HandoffOutcome {
            receipt,
            record: updated,
        })
    }

    fn ensure_source_lease(&self) -> Result<Lease> {
        if let Some(lease) = self.store.load_lease()? {
            if lease.device_id == self.config.device_id && lease.expires_at > now_epoch() {
                return Ok(lease);
            }
        }
        let path = format!(
            "/api/v1/workspaces/{}/lease/acquire",
            encode_segment(&self.config.workspace_id)
        );
        let body = Value::object(vec![
            ("branch", Value::str(self.config.branch.clone())),
            ("ttl_seconds", Value::Int(30)),
        ]);
        let value = self.client.post_json(&path, &body)?;
        let lease = Lease::parse(&value)?;
        self.store.save_lease(&lease)?;
        Ok(lease)
    }

    fn release_source_lease_best_effort(&self) {
        if let Ok(Some(lease)) = self.store.load_lease() {
            let path = format!(
                "/api/v1/workspaces/{}/lease/release",
                encode_segment(&self.config.workspace_id)
            );
            let body = Value::object(vec![
                ("lease_id", Value::str(lease.lease_id)),
                ("fencing_token", Value::Int(lease.fencing_token)),
            ]);
            let _ = self.client.post_json(&path, &body);
        }
        let _ = self.store.clear_lease();
    }

    pub fn acquire(&self, handoff_id: &str) -> Result<HandoffOutcome> {
        let record = self.require_target(handoff_id)?;
        let (receipt, updated) =
            self.advance(&record, ACTION_ACQUIRE, empty_payload())?;
        self.store.save_handoff_record(&updated)?;
        Ok(HandoffOutcome {
            receipt,
            record: updated,
        })
    }

    pub fn reconcile(&self, handoff_id: &str) -> Result<HandoffOutcome> {
        let record = self.require_target(handoff_id)?;
        let (receipt, updated) =
            self.advance(&record, ACTION_RECONCILE, empty_payload())?;
        self.store.save_handoff_record(&updated)?;
        Ok(HandoffOutcome {
            receipt,
            record: updated,
        })
    }

    pub fn recover(&self, handoff_id: &str, target_dir: &Path) -> Result<RecoveryReport> {
        let record = self.require_target(handoff_id)?;
        if !matches!(
            record.state.as_str(),
            STATE_SNAPSHOT_COMMITTED
                | STATE_LEASE_RELEASED
                | STATE_TARGET_ACQUIRED
                | STATE_RECONCILING
                | STATE_ACTIVE
        ) {
            return Err(SyncError::Protocol(format!(
                "交接 {} 当前状态 {} 尚无固定快照，不能恢复",
                handoff_id, record.state
            )));
        }
        let snapshot_id = record
            .snapshot_id
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 snapshot_id".to_string()))?;
        let expected_hash = record
            .manifest_sha256
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 manifest_sha256".to_string()))?;
        let file_cursor = record
            .file_cursor
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 file_cursor".to_string()))?;
        let empty_before = ensure_empty_dir(target_dir)?;
        let snapshot = self.fetch_fixed_snapshot(Some(&snapshot_id))?;
        if snapshot.snapshot_id != snapshot_id || snapshot.snapshot_seq != file_cursor {
            return Err(SyncError::Protocol(format!(
                "固定快照不符: 期望 {}@{}，实际 {}@{}",
                snapshot_id, file_cursor, snapshot.snapshot_id, snapshot.snapshot_seq
            )));
        }
        let actual_hash = snapshot.sha256();
        if actual_hash != expected_hash {
            return Err(SyncError::Protocol(format!(
                "快照清单哈希不符: 期望 {expected_hash}，实际 {actual_hash}"
            )));
        }
        verify_snapshot_against_record(&record, &snapshot)?;

        let mut files_expected = 0usize;
        let mut files_written = 0usize;
        let mut deleted_paths = 0usize;
        let mut bytes_written = 0u64;
        for entry in &snapshot.entries {
            if entry.deleted {
                deleted_paths += 1;
                continue;
            }
            files_expected += 1;
            let sha = entry
                .sha256
                .as_deref()
                .ok_or_else(|| SyncError::Protocol("快照条目缺少 sha256".to_string()))?;
            let bytes = self.load_object(sha, entry.size)?;
            write_target_file(target_dir, &entry.path, &bytes, sha)?;
            files_written += 1;
            bytes_written += bytes.len() as u64;
        }
        let verification = verify_target_tree(target_dir, &snapshot)?;
        Ok(RecoveryReport {
            target_dir: target_dir.to_string_lossy().to_string(),
            empty_before,
            snapshot_id,
            file_cursor,
            manifest_sha256: expected_hash,
            files_expected,
            files_written,
            deleted_paths,
            bytes_written,
            verification,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn verify(
        &self,
        handoff_id: &str,
        recovered_dir: Option<&Path>,
        target_inventory: Option<&Path>,
        threads_verified_claim: bool,
    ) -> Result<VerifyReport> {
        let record = self.require_target(handoff_id)?;
        let mut reasons = Vec::new();
        let mut path_mapping_verified = false;
        if let Some(dir) = recovered_dir {
            match self.stored_snapshot(&record) {
                Ok(snapshot) => {
                    let verification = verify_target_tree(dir, &snapshot)?;
                    path_mapping_verified = verification.is_ok();
                    if !verification.is_ok() {
                        reasons.push("target_files_unverified".to_string());
                        if !verification.missing.is_empty() {
                            reasons.push(format!(
                                "missing:{}",
                                verification.missing.join(",")
                            ));
                        }
                        if !verification.mismatched.is_empty() {
                            reasons.push(format!(
                                "mismatched:{}",
                                verification.mismatched.join(",")
                            ));
                        }
                        if !verification.extra.is_empty() {
                            reasons.push(format!("extra:{}", verification.extra.join(",")));
                        }
                    }
                }
                Err(error) => {
                    reasons.push(format!("snapshot_unreadable:{error}"));
                }
            }
        } else {
            reasons.push("recovered_dir_required".to_string());
        }

        let frozen = parse_frozen_inventory(&record)?;
        let mut threads_verified = false;
        if let Some(path) = target_inventory {
            let target = parse_inventory_file(path)?;
            let thread_reasons = verify_target_threads(&frozen, &target, &self.config.device_id);
            if thread_reasons.is_empty() {
                threads_verified = true;
            } else {
                reasons.extend(thread_reasons);
            }
        } else if threads_verified_claim {
            threads_verified = true;
        } else {
            reasons.push("threads_unverified".to_string());
        }

        if !path_mapping_verified || !threads_verified {
            return Ok(VerifyReport {
                sent: false,
                verified: false,
                reasons,
                path_mapping_verified,
                threads_verified,
                record: Some(record),
                receipt: None,
            });
        }
        let snapshot_id = record
            .snapshot_id
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 snapshot_id".to_string()))?;
        let file_cursor = record
            .file_cursor
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 file_cursor".to_string()))?;
        let manifest_sha256 = record
            .manifest_sha256
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 manifest_sha256".to_string()))?;
        let inventory_sha256 = record
            .inventory_sha256
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少 inventory_sha256".to_string()))?;
        let payload = Value::object(vec![
            ("snapshot_id", Value::str(snapshot_id)),
            ("file_cursor", Value::Int(file_cursor)),
            ("manifest_sha256", Value::str(manifest_sha256)),
            ("inventory_sha256", Value::str(inventory_sha256)),
            ("path_mapping_verified", Value::Bool(true)),
            ("threads_verified", Value::Bool(true)),
        ]);
        let (receipt, updated) = self.advance(&record, ACTION_VERIFY, payload)?;
        self.store.save_handoff_record(&updated)?;
        Ok(VerifyReport {
            sent: true,
            verified: true,
            reasons,
            path_mapping_verified,
            threads_verified,
            record: Some(updated),
            receipt: Some(receipt),
        })
    }

    pub fn import_approval_receipts(
        &self,
        receipts: &[ApprovalReceiptRecord],
    ) -> Result<usize> {
        self.store.record_approval_receipts(receipts)
    }

    fn stored_snapshot(&self, record: &HandoffRecord) -> Result<FixedSnapshot> {
        let text = record
            .manifest_json
            .clone()
            .ok_or_else(|| SyncError::Protocol("交接记录缺少固定清单".to_string()))?;
        let value = Value::parse(&text).map_err(SyncError::Json)?;
        let snapshot =
            parse_snapshot_value(&value, &self.config.workspace_id, &self.config.branch)?;
        if snapshot.sha256() != record.manifest_sha256.clone().unwrap_or_default() {
            return Err(SyncError::Protocol("固定清单哈希不符".to_string()));
        }
        Ok(snapshot)
    }

    fn load_object(&self, sha: &str, size: i64) -> Result<Vec<u8>> {
        let cache = self.store.state_dir().join("objects").join(sha);
        if cache.is_file() {
            if let Ok(bytes) = fs::read(&cache) {
                if sha256_hex(&bytes) == sha && bytes.len() as i64 == size {
                    return Ok(bytes);
                }
            }
        }
        let path = format!(
            "/api/v1/workspaces/{}/objects/{}",
            encode_segment(&self.config.workspace_id),
            encode_segment(sha)
        );
        let bytes = self.client.get_bytes(&path)?;
        if bytes.len() as i64 != size || sha256_hex(&bytes) != sha {
            return Err(SyncError::Protocol(format!(
                "对象 {sha} 下载后哈希或长度不符"
            )));
        }
        fs::create_dir_all(cache.parent().unwrap_or(&cache))?;
        let temp = cache.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&temp, &bytes)?;
        let (actual, _) = sha256_file(&temp)?;
        if actual != sha {
            let _ = fs::remove_file(&temp);
            return Err(SyncError::Protocol("对象缓存落盘后哈希不符".to_string()));
        }
        fs::rename(&temp, &cache)?;
        Ok(bytes)
    }

    fn require_source(&self, handoff_id: &str) -> Result<HandoffRecord> {
        let record = self.store.get_handoff_record(handoff_id)?.ok_or_else(|| {
            SyncError::Protocol(format!("本机没有交接记录 {handoff_id}"))
        })?;
        if record.source_device_id != self.config.device_id {
            return Err(SyncError::Server {
                status: 403,
                code: "not_source_device".to_string(),
                message: "只有源端可以推进该交接步骤".to_string(),
                retryable: false,
                details: Value::Null,
            });
        }
        Ok(record)
    }

    fn require_target(&self, handoff_id: &str) -> Result<HandoffRecord> {
        if self.store.get_handoff_record(handoff_id)?.is_none() {
            self.pull_record(handoff_id)?;
        }
        let record = self.store.get_handoff_record(handoff_id)?.ok_or_else(|| {
            SyncError::Protocol(format!("本机没有交接记录 {handoff_id}"))
        })?;
        if record.target_device_id != self.config.device_id {
            return Err(SyncError::Server {
                status: 403,
                code: "not_target_device".to_string(),
                message: "只有目标设备可以执行该步骤".to_string(),
                retryable: false,
                details: Value::Null,
            });
        }
        Ok(record)
    }

    /// 同一逻辑步骤的重试复用原 operation_id；已确认后再次执行同一动作
    /// 属于新的推进，使用带序号的 ID，避免服务端把旧回执当成当前状态。
    fn mark_commit_recovered_by_query(&self, handoff_id: &str) -> Result<()> {
        for mut operation in self.store.list_handoff_operations(handoff_id)? {
            if operation.action == ACTION_COMMIT_SNAPSHOT && operation.status == "sending" {
                operation.status = "acknowledged_by_query".to_string();
                operation.last_error = Some(
                    "response_lost_but_handoff_state_confirmed_by_query".to_string(),
                );
                operation.updated_at = now_epoch();
                self.store.save_handoff_operation(&operation)?;
            }
        }
        Ok(())
    }

    fn operation_id_for_invocation(
        &self,
        handoff_id: &str,
        action: &str,
        digest: &str,
    ) -> Result<String> {
        let base = operation_id_for(handoff_id, action, digest);
        let mut candidate = base.clone();
        let mut suffix = 1u32;
        loop {
            match self.store.get_handoff_operation(&candidate)? {
                None => return Ok(candidate),
                Some(existing)
                    if existing.request_digest == digest
                        && existing.status != "acknowledged" =>
                {
                    // 断线或崩溃后重试同一请求。
                    return Ok(candidate);
                }
                Some(_) => {
                    suffix += 1;
                    candidate = format!("{base}-{suffix}");
                }
            }
        }
    }

    fn advance(
        &self,
        record: &HandoffRecord,
        action: &str,
        payload: Value,
    ) -> Result<(HandoffReceipt, HandoffRecord)> {
        let expected_state = record.state.clone();
        let digest = handoff_request_digest(
            &record.handoff_id,
            &self.config.device_id,
            action,
            &expected_state,
            record.fencing_token,
            &payload,
        );
        let operation_id = self.operation_id_for_invocation(&record.handoff_id, action, &digest)?;
        let existing = self.store.get_handoff_operation(&operation_id)?;
        if let Some(existing) = &existing {
            if existing.request_digest != digest {
                return Err(SyncError::Protocol(format!(
                    "操作 {operation_id} 的请求内容与已持久化摘要不符"
                )));
            }
            if existing.status == "acknowledged" {
                if let Some(text) = &existing.response_json {
                    let value = Value::parse(text).map_err(SyncError::Json)?;
                    let receipt = HandoffReceipt::parse(&value)?;
                    validate_receipt(record, action, &receipt)?;
                    let updated = apply_receipt(record, action, &receipt)?;
                    return Ok((receipt, updated));
                }
            }
        }
        let now = now_epoch();
        let mut operation = HandoffOperationRecord {
            operation_id: operation_id.clone(),
            handoff_id: record.handoff_id.clone(),
            workspace_id: record.workspace_id.clone(),
            device_id: self.config.device_id.clone(),
            action: action.to_string(),
            request_digest: digest.clone(),
            request_json: payload.serialize(),
            expected_state: expected_state.clone(),
            fencing_token: record.fencing_token,
            status: "sending".to_string(),
            response_json: None,
            attempts: existing.as_ref().map(|row| row.attempts).unwrap_or(0) + 1,
            last_error: None,
            created_at: existing.as_ref().map(|row| row.created_at).unwrap_or(now),
            updated_at: now,
        };
        self.store.save_handoff_operation(&operation)?;

        let body = Value::object(vec![
            ("handoff_id", Value::str(record.handoff_id.clone())),
            ("operation_id", Value::str(operation_id.clone())),
            ("action", Value::str(action)),
            ("expected_state", Value::str(expected_state)),
            ("fencing_token", Value::Int(record.fencing_token)),
            ("payload", payload),
        ]);
        let path = format!(
            "/api/v1/workspaces/{}/handoff",
            encode_segment(&self.config.workspace_id)
        );
        match self.client.post_json(&path, &body) {
            Ok(value) => {
                let receipt = HandoffReceipt::parse(&value)?;
                if receipt.handoff_id != record.handoff_id
                    || receipt.operation_id != operation_id
                {
                    return Err(SyncError::Protocol(
                        "交接回执的 handoff_id 或 operation_id 不符".to_string(),
                    ));
                }
                validate_receipt(record, action, &receipt)?;
                let updated = apply_receipt(record, action, &receipt)?;
                operation.status = "acknowledged".to_string();
                operation.response_json = Some(value.serialize());
                operation.updated_at = now_epoch();
                // 回执与本机状态在同一事务落盘，避免崩溃后重复推进。
                self.store.transaction(|store| {
                    store.save_handoff_operation(&operation)?;
                    store.save_handoff_record(&updated)?;
                    Ok(())
                })?;
                Ok((receipt, updated))
            }
            Err(error) => {
                operation.attempts = operation.attempts.max(1);
                operation.last_error = Some(error.to_string());
                operation.status = if is_transient(&error) {
                    "sending".to_string()
                } else {
                    "failed".to_string()
                };
                operation.updated_at = now_epoch();
                let _ = self.store.save_handoff_operation(&operation);
                Err(error)
            }
        }
    }
}

fn parse_frozen_inventory(record: &HandoffRecord) -> Result<Inventory> {
    let text = record
        .inventory_json
        .clone()
        .ok_or_else(|| SyncError::Protocol("交接记录缺少冻结清单".to_string()))?;
    Inventory::from_value(&Value::parse(&text).map_err(SyncError::Json)?)
}

fn empty_payload() -> Value {
    Value::Object(BTreeMap::new())
}

fn validate_receipt(
    record: &HandoffRecord,
    action: &str,
    receipt: &HandoffReceipt,
) -> Result<()> {
    if receipt.handoff_id != record.handoff_id {
        return Err(SyncError::Protocol(format!(
            "回执 handoff_id {} 与 {} 不符",
            receipt.handoff_id, record.handoff_id
        )));
    }
    if receipt.source_device_id != record.source_device_id {
        return Err(SyncError::Protocol("回执源设备不符".to_string()));
    }
    if receipt.target_device_id != record.target_device_id {
        return Err(SyncError::Protocol("回执目标设备不符".to_string()));
    }
    let allowed: &[&str] = match action {
        ACTION_BEGIN => &[STATE_QUIESCING],
        ACTION_INVENTORY => &[STATE_QUIESCING, STATE_SYNCING],
        ACTION_COMMIT_SNAPSHOT => &[STATE_SNAPSHOT_COMMITTED],
        ACTION_RELEASE => &[STATE_LEASE_RELEASED],
        ACTION_ACQUIRE => &[STATE_TARGET_ACQUIRED],
        ACTION_RECONCILE => &[STATE_RECONCILING],
        ACTION_VERIFY => &[STATE_ACTIVE],
        _ => return Err(SyncError::Protocol(format!("未知交接动作 {action}"))),
    };
    if !allowed.contains(&receipt.state.as_str()) {
        return Err(SyncError::Protocol(format!(
            "动作 {action} 返回了意外状态 {}",
            receipt.state
        )));
    }
    let should_allow_execution = receipt.state == STATE_ACTIVE;
    if receipt.execution_allowed != should_allow_execution {
        return Err(SyncError::Protocol(
            "回执 execution_allowed 与状态不符".to_string(),
        ));
    }
    if action == ACTION_VERIFY && !receipt.execution_allowed {
        return Err(SyncError::Protocol("核验通过后仍未开放执行".to_string()));
    }
    Ok(())
}

fn apply_receipt(
    record: &HandoffRecord,
    _action: &str,
    receipt: &HandoffReceipt,
) -> Result<HandoffRecord> {
    let mut updated = record.clone();
    updated.state = receipt.state.clone();
    updated.fencing_token = receipt.fencing_token;
    updated.execution_allowed = receipt.execution_allowed;
    updated.last_operation_id = Some(receipt.operation_id.clone());
    updated.updated_at = now_epoch();
    Ok(updated)
}

fn verify_snapshot_against_record(
    record: &HandoffRecord,
    snapshot: &FixedSnapshot,
) -> Result<()> {
    if let Some(text) = &record.manifest_json {
        let stored =
            parse_snapshot_value(&Value::parse(text).map_err(SyncError::Json)?, &record.workspace_id, &record.branch)?;
        if stored.sha256() != snapshot.sha256() {
            return Err(SyncError::Protocol(
                "服务端固定快照与交接记录中的清单不一致".to_string(),
            ));
        }
    }
    Ok(())
}

fn verify_target_tree(
    target_dir: &Path,
    snapshot: &FixedSnapshot,
) -> Result<RecoveryVerification> {
    let state_dir = target_dir.join(STATE_DIR_NAME);
    let scan_report = scan::scan_project(target_dir, &state_dir)?;
    let entries = snapshot.entry_map();
    let mut verification = RecoveryVerification {
        path_mapping_verified: true,
        ..RecoveryVerification::default()
    };
    for entry in snapshot.entries.iter().filter(|entry| !entry.deleted) {
        verification.files_checked += 1;
        match scan_report.files.get(&entry.path) {
            None => verification.missing.push(entry.path.clone()),
            Some(file) => {
                verification.bytes_checked += file.size;
                if entry.sha256.as_deref() != Some(file.sha256.as_str())
                    || entry.size != file.size as i64
                {
                    verification.mismatched.push(entry.path.clone());
                }
            }
        }
    }
    for entry in snapshot.entries.iter().filter(|entry| entry.deleted) {
        if scan_report.files.contains_key(&entry.path) {
            verification.deleted_present.push(entry.path.clone());
        }
    }
    for path in scan_report.files.keys() {
        match entries.get(path) {
            Some(entry) if !entry.deleted => {}
            _ => verification.extra.push(path.clone()),
        }
    }
    verification.path_mapping_verified = verification.missing.is_empty()
        && verification.mismatched.is_empty()
        && verification.extra.is_empty()
        && verification.deleted_present.is_empty();
    Ok(verification)
}

fn verify_target_threads(
    frozen: &Inventory,
    target: &Inventory,
    target_device_id: &str,
) -> Vec<String> {
    let mut reasons = Vec::new();
    let target_threads = target
        .threads
        .iter()
        .map(|row| (row.thread_id.clone(), row))
        .collect::<BTreeMap<_, _>>();
    for thread in &frozen.threads {
        match target_threads.get(&thread.thread_id) {
            None => reasons.push(format!("thread_missing:{}", thread.thread_id)),
            Some(found) => {
                if found.last_completed_turn_id != thread.last_completed_turn_id {
                    reasons.push(format!("thread_turn_mismatch:{}", thread.thread_id));
                }
                if found.native_sha256 != thread.native_sha256 {
                    reasons.push(format!("thread_native_hash_mismatch:{}", thread.thread_id));
                }
                if found.mapped_cwd != thread.mapped_cwd {
                    reasons.push(format!("thread_mapped_cwd_mismatch:{}", thread.thread_id));
                }
                for request_id in &found.pending_approval_ids {
                    reasons.push(format!(
                        "thread_approval_pending:{}:{}",
                        thread.thread_id, request_id
                    ));
                }
                if found.owner_device_id != thread.owner_device_id
                    && found.owner_device_id != target_device_id
                {
                    reasons.push(format!(
                        "thread_owner_unexpected:{}:{}",
                        thread.thread_id, found.owner_device_id
                    ));
                }
            }
        }
    }
    let frozen_tasks = frozen
        .tasks
        .iter()
        .map(|row| row.task_id.as_str())
        .collect::<BTreeSet<_>>();
    for task in &target.tasks {
        if !frozen_tasks.contains(task.task_id.as_str()) && task_is_active(&task.state) {
            reasons.push(format!("new_active_task:{}", task.task_id));
        }
    }
    for ide in &target.ide_occupancies {
        if ide_is_occupied(&ide.state) {
            reasons.push(format!("new_ide_occupancy:{}", ide.occupancy_id));
        }
    }
    reasons
}

pub(crate) fn ensure_empty_dir(target_dir: &Path) -> Result<bool> {
    if target_dir.exists() {
        if !target_dir.is_dir() {
            return Err(SyncError::Config(format!(
                "目标路径不是目录: {}",
                target_dir.display()
            )));
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(target_dir)? {
            let entry = entry?;
            entries.push(entry.file_name().to_string_lossy().to_string());
        }
        entries.sort();
        if !entries.is_empty() {
            return Err(SyncError::Config(format!(
                "目标目录非空，拒绝恢复: {}（{}）",
                target_dir.display(),
                entries.join(", ")
            )));
        }
        Ok(false)
    } else {
        fs::create_dir_all(target_dir)?;
        Ok(true)
    }
}

pub(crate) fn write_target_file(
    target_dir: &Path,
    relative: &str,
    bytes: &[u8],
    expected_sha256: &str,
) -> Result<()> {
    scan::validate_rel_path(relative)?;
    let target = scan::local_path(target_dir, relative)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = target.with_file_name(format!(
        ".lanxi-recover-{}-{}",
        std::process::id(),
        now_epoch()
    ));
    {
        let mut file = fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    let (actual, _) = sha256_file(&temp)?;
    if actual != expected_sha256 {
        let _ = fs::remove_file(&temp);
        return Err(SyncError::Protocol(format!(
            "恢复临时文件哈希不符: {relative}"
        )));
    }
    fs::rename(&temp, &target)?;
    let (verified, _) = sha256_file(&target)?;
    if verified != expected_sha256 {
        return Err(SyncError::Protocol(format!(
            "恢复落盘后哈希不符: {relative}"
        )));
    }
    Ok(())
}

fn pending_json(pending: &PendingUpload) -> Value {
    Value::object(vec![
        ("operation_id", Value::str(pending.operation_id.clone())),
        ("path", Value::str(pending.path.clone())),
        ("type", Value::str(pending.op_type.clone())),
        ("status", Value::str(pending.status.clone())),
        ("base_version", Value::Int(pending.base_version)),
        ("sha256", option_string(&pending.sha256)),
        ("size", Value::Int(pending.size)),
        ("attempts", Value::Int(pending.attempts)),
        ("last_error", option_string(&pending.last_error)),
    ])
}

fn is_transient(error: &SyncError) -> bool {
    match error {
        SyncError::Io(_) | SyncError::Http(_) => true,
        SyncError::Server { retryable, .. } => *retryable,
        _ => false,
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

fn string_array(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::str).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> Inventory {
        Inventory {
            tasks: vec![
                TaskRow {
                    task_id: "task-2".to_string(),
                    thread_id: "thread-2".to_string(),
                    state: "completed".to_string(),
                },
                TaskRow {
                    task_id: "task-1".to_string(),
                    thread_id: "thread-1".to_string(),
                    state: "completed".to_string(),
                },
            ],
            threads: vec![
                ThreadRow {
                    thread_id: "thread-2".to_string(),
                    last_completed_turn_id: "turn-3".to_string(),
                    native_sha256: "b".repeat(64),
                    owner_device_id: "device_A".to_string(),
                    pending_approval_ids: vec!["AP-2".to_string()],
                    mapped_cwd: Some("nested".to_string()),
                },
                ThreadRow {
                    thread_id: "thread-1".to_string(),
                    last_completed_turn_id: "turn-9".to_string(),
                    native_sha256: "a".repeat(64),
                    owner_device_id: "device_A".to_string(),
                    pending_approval_ids: Vec::new(),
                    mapped_cwd: Some(".".to_string()),
                },
            ],
            ide_occupancies: vec![IdeOccupancyRow {
                occupancy_id: "ide-1".to_string(),
                device_id: "device_A".to_string(),
                path_id: "path-1".to_string(),
                state: "open".to_string(),
            }],
            blockers: Vec::new(),
        }
    }

    #[test]
    fn canonical_inventory_sorts_and_hashes_stably() {
        let value = inventory();
        let canonical = value.canonical();
        assert_eq!(canonical.tasks[0].task_id, "task-1");
        assert_eq!(canonical.threads[0].thread_id, "thread-1");
        assert_eq!(canonical.threads[1].pending_approval_ids, vec!["AP-2"]);
        let mut reversed = value.clone();
        reversed.tasks.reverse();
        reversed.threads.reverse();
        assert_eq!(value.sha256(), reversed.sha256());
        assert_eq!(value.sha256().len(), 64);
    }

    #[test]
    fn derives_all_blockers() {
        let mut value = inventory();
        value.tasks[0].state = "running".to_string();
        let blockers = derive_blockers(&value);
        assert!(blockers.contains(&Blocker::new(BLOCKER_ACTIVE_TASK, "task-2")));
        assert!(blockers.contains(&Blocker::new(BLOCKER_APPROVAL_UNKNOWN, "AP-2")));
        assert!(blockers.contains(&Blocker::new(BLOCKER_IDE_OCCUPIED, "ide-1")));
    }

    #[test]
    fn new_writer_detects_added_rows_and_owner_change() {
        let frozen = inventory();
        let mut current = frozen.clone();
        current.tasks.push(TaskRow {
            task_id: "task-3".to_string(),
            thread_id: "thread-3".to_string(),
            state: "running".to_string(),
        });
        current.threads[0].owner_device_id = "device_C".to_string();
        let blockers = new_writer_blockers(&frozen, &current);
        assert!(blockers.contains(&Blocker::new(BLOCKER_NEW_WRITER, "task-3")));
        assert!(blockers.contains(&Blocker::new(BLOCKER_NEW_WRITER, "thread-2")));
    }

    #[test]
    fn operation_ids_are_stable_for_same_digest() {
        let payload = Value::object(vec![("a", Value::str("b"))]);
        let digest = handoff_request_digest("h1", "device_A", "inventory", "QUIESCING", 7, &payload);
        assert_eq!(
            operation_id_for("h1", "inventory", &digest),
            operation_id_for("h1", "inventory", &digest)
        );
        let other = handoff_request_digest("h1", "device_A", "inventory", "QUIESCING", 8, &payload);
        assert_ne!(
            operation_id_for("h1", "inventory", &digest),
            operation_id_for("h1", "inventory", &other)
        );
    }
}
