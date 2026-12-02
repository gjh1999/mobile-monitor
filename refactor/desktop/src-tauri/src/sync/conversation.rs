//! P2 会话同步核心：本机发件箱、连续游标投影、墓碑应用与删除请求。
//!
//! 设计边界：
//! - 前端生成稳定 `item_id` 并立即显示气泡；本模块只在 SQLite 持久化成功后
//!   才调用 `ConversationAdapter`（来源 Codex 适配器）。
//! - 发件箱有两个独立状态：`status` 表示交给来源适配器的结果，
//!   `mirror_status` 表示镜像事件提交到协调服务的结果。状态只取
//!   `pending`、`dispatching`、`unknown`、`confirmed`，另加 `waiting`（尚未允许
//!   提交镜像）与 `blocked`（服务端永久拒绝）。
//! - 进程在调用过程中退出时，`dispatching` 在下次打开时恢复为 `unknown`；
//!   `unknown` 不会自动重发，必须先通过适配器回执/真实轮次或服务端事件列表
//!   确认“尚未投递”，才回到 `pending`。
//! - 会话事件按线程连续序号应用；投影与游标在同一个 SQLite 事务中提交。
//! - 墓碑先处理：本机持久化标记、清理投影和待传项后才发送删除 ACK。
//!
//! 该模块不包含真实 Codex 原生适配器；适配器由项目负责人接入。隔离自测使用
//! `NoopAdapter` 与样例服务。

use crate::error::{Result, SyncError};
use crate::http::HttpClient;
use crate::json::Value;
use crate::protocol;
use crate::sha256::{sha256_file, sha256_hex};
use crate::store::{now_epoch, Store};
use crate::Config;
use crate::conversation_store::{
    ConversationDeletionRow, ConversationOutboxRow, ConversationThreadRow,
    ConversationTombstoneRow, OutboxKey, ProjectedEventRow,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

pub const STREAM_CONVERSATIONS: &str = "conversations";

pub const STATUS_PENDING: &str = "pending";
pub const STATUS_DISPATCHING: &str = "dispatching";
pub const STATUS_UNKNOWN: &str = "unknown";
pub const STATUS_CONFIRMED: &str = "confirmed";
pub const STATUS_WAITING: &str = "waiting";
pub const STATUS_BLOCKED: &str = "blocked";
pub const STATUS_CONFLICT: &str = "conflict";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConversationKind {
    Message,
    ToolCall,
    ToolResult,
    Approval,
    TurnStatus,
}

impl ConversationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ConversationKind::Message => "message",
            ConversationKind::ToolCall => "tool_call",
            ConversationKind::ToolResult => "tool_result",
            ConversationKind::Approval => "approval",
            ConversationKind::TurnStatus => "turn_status",
        }
    }

    pub fn parse(value: &str) -> Option<ConversationKind> {
        match value {
            "message" => Some(ConversationKind::Message),
            "tool_call" => Some(ConversationKind::ToolCall),
            "tool_result" => Some(ConversationKind::ToolResult),
            "approval" => Some(ConversationKind::Approval),
            "turn_status" => Some(ConversationKind::TurnStatus),
            _ => None,
        }
    }
}

/// 一条会话事件。字段与 P2 协议 `POST /api/v1/conversations/events` 一致。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConversationEvent {
    pub workspace_id: String,
    pub thread_id: String,
    pub source_event_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub kind: ConversationKind,
    pub role: String,
    pub content: String,
    pub status: String,
    pub timestamp: i64,
}

impl ConversationEvent {
    pub fn request_value(&self) -> Value {
        Value::object(vec![
            ("workspace_id", Value::str(self.workspace_id.clone())),
            ("thread_id", Value::str(self.thread_id.clone())),
            (
                "source_event_id",
                Value::str(self.source_event_id.clone()),
            ),
            ("turn_id", Value::str(self.turn_id.clone())),
            ("item_id", Value::str(self.item_id.clone())),
            ("kind", Value::str(self.kind.as_str())),
            ("role", Value::str(self.role.clone())),
            ("content", Value::str(self.content.clone())),
            ("status", Value::str(self.status.clone())),
            ("timestamp", Value::Int(self.timestamp)),
        ])
    }

    pub fn request_digest(&self) -> String {
        sha256_hex(self.request_value().serialize().as_bytes())
    }

    pub fn content_sha256(&self) -> String {
        sha256_hex(self.content.as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteConversationEvent {
    pub thread_id: String,
    pub seq: i64,
    pub workspace_id: String,
    pub device_id: String,
    pub source_event_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub kind: ConversationKind,
    pub role: String,
    pub content: String,
    pub status: String,
    pub timestamp: i64,
}

impl RemoteConversationEvent {
    pub fn to_row(&self) -> ProjectedEventRow {
        ProjectedEventRow {
            thread_id: self.thread_id.clone(),
            seq: self.seq,
            workspace_id: self.workspace_id.clone(),
            device_id: self.device_id.clone(),
            source_event_id: self.source_event_id.clone(),
            turn_id: self.turn_id.clone(),
            item_id: self.item_id.clone(),
            kind: self.kind.as_str().to_string(),
            role: self.role.clone(),
            content: self.content.clone(),
            status: self.status.clone(),
            timestamp: self.timestamp,
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversationTombstone {
    pub workspace_id: String,
    pub thread_id: String,
    pub deletion_id: String,
    pub seq: i64,
    pub summary_sha256: String,
    pub target_thread_id: String,
    pub target_item_id: String,
}

impl ConversationTombstone {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("workspace_id", Value::str(self.workspace_id.clone())),
            ("thread_id", Value::str(self.thread_id.clone())),
            ("deletion_id", Value::str(self.deletion_id.clone())),
            ("seq", Value::Int(self.seq)),
            (
                "summary_sha256",
                Value::str(self.summary_sha256.clone()),
            ),
            (
                "target_thread_id",
                Value::str(self.target_thread_id.clone()),
            ),
            ("target_item_id", Value::str(self.target_item_id.clone())),
        ])
    }

    pub fn to_row(&self) -> ConversationTombstoneRow {
        let now = now_epoch();
        ConversationTombstoneRow {
            workspace_id: self.workspace_id.clone(),
            thread_id: self.thread_id.clone(),
            deletion_id: self.deletion_id.clone(),
            seq: self.seq,
            summary_sha256: self.summary_sha256.clone(),
            target_thread_id: self.target_thread_id.clone(),
            target_item_id: self.target_item_id.clone(),
            applied: false,
            acked: false,
            ack_json: None,
            received_at: now,
        }
    }

    pub fn from_row(row: &ConversationTombstoneRow) -> ConversationTombstone {
        ConversationTombstone {
            workspace_id: row.workspace_id.clone(),
            thread_id: row.thread_id.clone(),
            deletion_id: row.deletion_id.clone(),
            seq: row.seq,
            summary_sha256: row.summary_sha256.clone(),
            target_thread_id: row.target_thread_id.clone(),
            target_item_id: row.target_item_id.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversationThreadSummary {
    pub thread_id: String,
    pub head_seq: i64,
}

/// 来源适配器结果。只有 `NotDelivered` 是“已确认尚未投递”的证据。
#[derive(Clone, Debug)]
pub enum AdapterOutcome {
    Delivered { receipt: Option<String> },
    NotDelivered { reason: String },
    Unknown { reason: String },
}

#[derive(Clone, Debug)]
pub enum NativeDelete {
    Ready,
    NotReady { reason: String },
    Unknown { reason: String },
}

/// 负责人接入的原生 Codex 适配器边界。
///
/// `deliver` 必须按 `item_id` 幂等；`probe` 只在能核对真实轮次或原生回执时返回
/// `Delivered`/`NotDelivered`，其余情况返回 `Unknown`。远端事件应用不会调用本
/// trait，因此历史回放没有工具执行副作用。
pub trait ConversationAdapter {
    fn deliver(&mut self, event: &ConversationEvent) -> AdapterOutcome;

    fn probe(&mut self, event: &ConversationEvent) -> AdapterOutcome {
        let _ = event;
        AdapterOutcome::Unknown {
            reason: "probe_unsupported".to_string(),
        }
    }

    fn prepare_delete(&mut self, thread_id: &str, summary: &str) -> NativeDelete {
        let _ = (thread_id, summary);
        NativeDelete::NotReady {
            reason: "native_delete_check_unsupported".to_string(),
        }
    }

    /// 清理原生缓存必须由真实适配器确认；默认返回 unknown，避免未实现时误 ACK。
    fn clear_native(&mut self, thread_id: &str) -> AdapterOutcome {
        let _ = thread_id;
        AdapterOutcome::Unknown {
            reason: "clear_native_unsupported".to_string(),
        }
    }
}

/// 无原生副作用的适配器，仅供黑盒命令和同步/删除自测使用。
pub struct NoopAdapter;

impl ConversationAdapter for NoopAdapter {
    fn deliver(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        AdapterOutcome::Delivered { receipt: None }
    }

    fn probe(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        AdapterOutcome::Delivered { receipt: None }
    }

    fn prepare_delete(&mut self, _thread_id: &str, _summary: &str) -> NativeDelete {
        NativeDelete::Ready
    }

    fn clear_native(&mut self, _thread_id: &str) -> AdapterOutcome {
        AdapterOutcome::Delivered { receipt: None }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConversationFaults {
    /// 在写发件箱前注入持久化失败；输入由调用方保留，适配器不会被调用。
    pub persist_outbox_failure: bool,
    /// 在写删除请求/摘要前注入持久化失败。
    pub persist_deletion_failure: bool,
    /// 模拟进程在适配器调用过程中退出（记录停在 dispatching）。
    pub exit_during_adapter_call: bool,
    /// 模拟进程在镜像提交过程中退出（记录停在 dispatching）。
    pub exit_during_mirror_call: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SendReport {
    pub persisted: bool,
    pub retained_input: bool,
    pub adapter_called: bool,
    pub dispatched: bool,
    pub status: String,
    pub mirror_status: String,
    pub mirror_seq: Option<i64>,
    pub errors: Vec<String>,
}

impl SendReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("persisted", Value::Bool(self.persisted)),
            ("retained_input", Value::Bool(self.retained_input)),
            ("adapter_called", Value::Bool(self.adapter_called)),
            ("dispatched", Value::Bool(self.dispatched)),
            ("status", Value::str(self.status.clone())),
            ("mirror_status", Value::str(self.mirror_status.clone())),
            (
                "mirror_seq",
                match self.mirror_seq {
                    Some(seq) => Value::Int(seq),
                    None => Value::Null,
                },
            ),
            ("errors", string_array(&self.errors)),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConversationSyncReport {
    pub tombstones_applied: usize,
    pub tombstones_acked: usize,
    pub threads_pulled: usize,
    pub events_applied: usize,
    pub events_skipped: usize,
    pub mirror_sent: usize,
    pub mirror_confirmed: usize,
    pub mirror_pending: usize,
    pub mirror_unknown: usize,
    pub deletions_reconciled: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub complete: bool,
}

impl ConversationSyncReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "tombstones_applied",
                Value::Int(self.tombstones_applied as i64),
            ),
            (
                "tombstones_acked",
                Value::Int(self.tombstones_acked as i64),
            ),
            ("threads_pulled", Value::Int(self.threads_pulled as i64)),
            ("events_applied", Value::Int(self.events_applied as i64)),
            ("events_skipped", Value::Int(self.events_skipped as i64)),
            ("mirror_sent", Value::Int(self.mirror_sent as i64)),
            ("mirror_confirmed", Value::Int(self.mirror_confirmed as i64)),
            ("mirror_pending", Value::Int(self.mirror_pending as i64)),
            ("mirror_unknown", Value::Int(self.mirror_unknown as i64)),
            (
                "deletions_reconciled",
                Value::Int(self.deletions_reconciled as i64),
            ),
            ("errors", string_array(&self.errors)),
            ("warnings", string_array(&self.warnings)),
            ("complete", Value::Bool(self.complete)),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct DeletionReport {
    pub requested: bool,
    pub status: String,
    pub seq: Option<i64>,
    pub tombstone_applied: bool,
    pub acked: bool,
    pub errors: Vec<String>,
}

impl DeletionReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("requested", Value::Bool(self.requested)),
            ("status", Value::str(self.status.clone())),
            (
                "seq",
                match self.seq {
                    Some(seq) => Value::Int(seq),
                    None => Value::Null,
                },
            ),
            (
                "tombstone_applied",
                Value::Bool(self.tombstone_applied),
            ),
            ("acked", Value::Bool(self.acked)),
            ("errors", string_array(&self.errors)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ConversationStatusReport {
    pub config: Config,
    pub threads: Vec<ConversationThreadRow>,
    pub projection_counts: BTreeMap<String, i64>,
    pub outbox: Vec<ConversationOutboxRow>,
    pub tombstones: Vec<ConversationTombstoneRow>,
    pub deletions: Vec<ConversationDeletionRow>,
    pub sqlite_version: String,
}

impl ConversationStatusReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "project_dir",
                Value::str(self.config.project_dir.to_string_lossy().to_string()),
            ),
            ("workspace_id", Value::str(self.config.workspace_id.clone())),
            ("device_id", Value::str(self.config.device_id.clone())),
            ("server_url", Value::str(self.config.server_url.clone())),
            ("sqlite_version", Value::str(self.sqlite_version.clone())),
            (
                "threads",
                Value::Array(
                    self.threads
                        .iter()
                        .map(|thread| {
                            Value::object(vec![
                                ("thread_id", Value::str(thread.thread_id.clone())),
                                ("workspace_id", Value::str(thread.workspace_id.clone())),
                                ("head_seq", Value::Int(thread.head_seq)),
                                (
                                    "cursor",
                                    Value::Int(thread.last_applied_seq),
                                ),
                                ("deleted", Value::Bool(thread.deleted)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "projection_counts",
                Value::Object(
                    self.projection_counts
                        .iter()
                        .map(|(thread, count)| (thread.clone(), Value::Int(*count)))
                        .collect(),
                ),
            ),
            (
                "outbox",
                Value::Array(
                    self.outbox
                        .iter()
                        .map(|row| {
                            Value::object(vec![
                                ("thread_id", Value::str(row.thread_id.clone())),
                                (
                                    "source_event_id",
                                    Value::str(row.source_event_id.clone()),
                                ),
                                ("item_id", Value::str(row.item_id.clone())),
                                ("turn_id", Value::str(row.turn_id.clone())),
                                ("kind", Value::str(row.kind.clone())),
                                ("role", Value::str(row.role.clone())),
                                ("content", Value::str(row.content.clone())),
                                ("status", Value::str(row.status.clone())),
                                (
                                    "mirror_status",
                                    Value::str(row.mirror_status.clone()),
                                ),
                                (
                                    "mirror_seq",
                                    match row.mirror_seq {
                                        Some(seq) => Value::Int(seq),
                                        None => Value::Null,
                                    },
                                ),
                                ("attempts", Value::Int(row.attempts)),
                                (
                                    "last_error",
                                    option_string(&row.last_error),
                                ),
                                ("created_at", Value::Int(row.created_at)),
                                ("updated_at", Value::Int(row.updated_at)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "tombstones",
                Value::Array(
                    self.tombstones
                        .iter()
                        .map(|row| {
                            Value::object(vec![
                                ("thread_id", Value::str(row.thread_id.clone())),
                                (
                                    "deletion_id",
                                    Value::str(row.deletion_id.clone()),
                                ),
                                ("seq", Value::Int(row.seq)),
                                (
                                    "summary_sha256",
                                    Value::str(row.summary_sha256.clone()),
                                ),
                                (
                                    "target_thread_id",
                                    Value::str(row.target_thread_id.clone()),
                                ),
                                (
                                    "target_item_id",
                                    Value::str(row.target_item_id.clone()),
                                ),
                                ("applied", Value::Bool(row.applied)),
                                ("acked", Value::Bool(row.acked)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "deletions",
                Value::Array(
                    self.deletions
                        .iter()
                        .map(|row| {
                            Value::object(vec![
                                ("thread_id", Value::str(row.thread_id.clone())),
                                (
                                    "deletion_id",
                                    Value::str(row.deletion_id.clone()),
                                ),
                                ("status", Value::str(row.status.clone())),
                                (
                                    "summary_sha256",
                                    Value::str(row.summary_sha256.clone()),
                                ),
                                (
                                    "target_thread_id",
                                    Value::str(row.target_thread_id.clone()),
                                ),
                                (
                                    "target_item_id",
                                    Value::str(row.target_item_id.clone()),
                                ),
                                ("attempts", Value::Int(row.attempts)),
                                (
                                    "last_error",
                                    option_string(&row.last_error),
                                ),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "counts",
                Value::object(vec![
                    ("threads", Value::Int(self.threads.len() as i64)),
                    ("outbox", Value::Int(self.outbox.len() as i64)),
                    (
                        "pending_mirror",
                        Value::Int(
                            self.outbox
                                .iter()
                                .filter(|row| {
                                    row.status == STATUS_CONFIRMED
                                        && row.mirror_status == STATUS_PENDING
                                })
                                .count() as i64,
                        ),
                    ),
                    (
                        "unknown",
                        Value::Int(
                            self.outbox
                                .iter()
                                .filter(|row| row.status == STATUS_UNKNOWN)
                                .count() as i64,
                        ),
                    ),
                    ("tombstones", Value::Int(self.tombstones.len() as i64)),
                    ("deletions", Value::Int(self.deletions.len() as i64)),
                ]),
            ),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct ConversationMessageView {
    pub thread_id: String,
    pub seq: Option<i64>,
    pub source_event_id: String,
    pub turn_id: String,
    pub item_id: String,
    pub kind: String,
    pub role: String,
    pub content: String,
    pub status: String,
    pub timestamp: i64,
    pub device_id: String,
    pub local: bool,
}

impl ConversationMessageView {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("thread_id", Value::str(self.thread_id.clone())),
            (
                "seq",
                match self.seq {
                    Some(seq) => Value::Int(seq),
                    None => Value::Null,
                },
            ),
            (
                "source_event_id",
                Value::str(self.source_event_id.clone()),
            ),
            ("turn_id", Value::str(self.turn_id.clone())),
            ("item_id", Value::str(self.item_id.clone())),
            ("kind", Value::str(self.kind.clone())),
            ("role", Value::str(self.role.clone())),
            ("content", Value::str(self.content.clone())),
            ("status", Value::str(self.status.clone())),
            ("timestamp", Value::Int(self.timestamp)),
            ("device_id", Value::str(self.device_id.clone())),
            ("local", Value::Bool(self.local)),
        ])
    }
}

pub struct ConversationEngine {
    config: Config,
    store: Store,
    client: HttpClient,
    faults: ConversationFaults,
}

impl ConversationEngine {
    pub fn new(config: Config) -> Result<ConversationEngine> {
        let engine = Self::open_for_inspection(config)?;
        engine.store.recover_conversation_inflight()?;
        Ok(engine)
    }

    /// Load the persisted view without converting another process's active sends to unknown.
    pub fn open_for_inspection(config: Config) -> Result<ConversationEngine> {
        let store = Store::open(&config.state_dir())?;
        let client = HttpClient::new(&config.server_url, &config.token)?;
        Ok(ConversationEngine {
            config,
            store,
            client,
            faults: ConversationFaults::default(),
        })
    }

    pub fn with_faults(config: Config, faults: ConversationFaults) -> Result<ConversationEngine> {
        let mut engine = ConversationEngine::new(config)?;
        engine.faults = faults;
        Ok(engine)
    }

    pub fn set_faults(&mut self, faults: ConversationFaults) {
        self.faults = faults;
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn status(&self) -> Result<ConversationStatusReport> {
        let threads = self.store.list_conversation_threads()?;
        let mut projection_counts = BTreeMap::new();
        for thread in &threads {
            projection_counts.insert(
                thread.thread_id.clone(),
                self.store
                    .count_conversation_events_for_thread(&thread.thread_id)?,
            );
        }
        Ok(ConversationStatusReport {
            config: self.config.clone(),
            threads,
            projection_counts,
            outbox: self.store.list_conversation_outbox()?,
            tombstones: self.store.list_conversation_tombstones()?,
            deletions: self.store.list_conversation_deletions()?,
            sqlite_version: self.store.sqlite_version(),
        })
    }

    /// 查询线程消息。尚未进入服务端投影的本机消息（含 pending/unknown）
    /// 以 `local=true` 返回，前端据此立即显示气泡、保留未确认状态，并在后续
    /// 远端事件到达时按来源事件 ID 去重。
    pub fn list_messages(&self, thread_id: &str) -> Result<Vec<ConversationMessageView>> {
        let mut messages = self
            .store
            .list_conversation_events(thread_id)?
            .into_iter()
            .map(|row| ConversationMessageView {
                thread_id: row.thread_id,
                seq: Some(row.seq),
                source_event_id: row.source_event_id,
                turn_id: row.turn_id,
                item_id: row.item_id,
                kind: row.kind,
                role: row.role,
                content: row.content,
                status: row.status,
                timestamp: row.timestamp,
                device_id: row.device_id,
                local: false,
            })
            .collect::<Vec<_>>();
        let projected = messages
            .iter()
            .map(|message| message.source_event_id.clone())
            .collect::<BTreeSet<_>>();
        for row in self.store.list_conversation_outbox()? {
            if row.thread_id != thread_id || projected.contains(&row.source_event_id) {
                continue;
            }
            messages.push(ConversationMessageView {
                thread_id: row.thread_id,
                seq: row.mirror_seq,
                source_event_id: row.source_event_id,
                turn_id: row.turn_id,
                item_id: row.item_id,
                kind: row.kind,
                role: row.role,
                content: row.content,
                status: row.status,
                timestamp: row.timestamp,
                device_id: row.device_id,
                local: true,
            });
        }
        messages.sort_by(|left, right| {
            left.seq
                .unwrap_or(i64::MAX)
                .cmp(&right.seq.unwrap_or(i64::MAX))
                .then(left.timestamp.cmp(&right.timestamp))
                .then(left.source_event_id.cmp(&right.source_event_id))
        });
        Ok(messages)
    }

    // ------------------------------------------------------------------
    // 本机发送
    // ------------------------------------------------------------------

    /// 持久化并发起本机消息。
    ///
    /// 返回 `persisted=false` 表示 SQLite 写入失败；此时 `retained_input=true`，
    /// 适配器没有被调用，调用方应保留输入。
    pub fn send(
        &mut self,
        mut event: ConversationEvent,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<SendReport> {
        if event.workspace_id.is_empty() {
            event.workspace_id = self.config.workspace_id.clone();
        }
        validate_event(&event, &self.config.workspace_id)?;
        let mut report = SendReport {
            status: STATUS_PENDING.to_string(),
            mirror_status: STATUS_WAITING.to_string(),
            ..SendReport::default()
        };

        if self.faults.persist_outbox_failure {
            report.retained_input = true;
            report
                .errors
                .push("conversation_persist_failure：发件箱未写入，输入保留".to_string());
            return Ok(report);
        }

        let key = OutboxKey {
            device_id: self.config.device_id.clone(),
            thread_id: event.thread_id.clone(),
            source_event_id: event.source_event_id.clone(),
        };
        let digest = event.request_digest();
        let existing = self.store.conversation_outbox_get(&key)?;
        if let Some(row) = &existing {
            if row.request_digest != digest {
                return Err(SyncError::Protocol(format!(
                    "来源事件 {} 在同一线程已存在且内容不同",
                    event.source_event_id
                )));
            }
            report.status = row.status.clone();
            report.mirror_status = row.mirror_status.clone();
            report.mirror_seq = row.mirror_seq;
        } else {
            let row = outbox_row(&event, &self.config.device_id, &digest);
            if !self.store.insert_conversation_outbox(&row)? {
                let reloaded = self
                    .store
                    .conversation_outbox_get(&key)?
                    .ok_or_else(|| SyncError::Sqlite("发件箱写入后丢失".to_string()))?;
                if reloaded.request_digest != digest {
                    return Err(SyncError::Protocol(format!(
                        "来源事件 {} 并发写入内容不同",
                        event.source_event_id
                    )));
                }
                report.status = reloaded.status;
                report.mirror_status = reloaded.mirror_status;
                report.mirror_seq = reloaded.mirror_seq;
            }
        }
        report.persisted = true;

        // 已确认或结果未知的事件绝不自动重发。
        if matches!(
            report.status.as_str(),
            STATUS_CONFIRMED | STATUS_UNKNOWN | STATUS_DISPATCHING
        ) {
            if report.status == STATUS_CONFIRMED {
                self.flush_mirror_event(&key, &mut report)?;
                report.mirror_status = self.outbox_mirror_status(&key)?;
                report.mirror_seq = self.outbox_mirror_seq(&key)?;
            }
            return Ok(report);
        }

        // 在调用适配器前持久化 dispatching；进程退出后由此恢复为 unknown。
        self.store.update_conversation_outbox_status(
            &key,
            STATUS_DISPATCHING,
            None,
            None,
        )?;
        report.status = STATUS_DISPATCHING.to_string();
        report.dispatched = true;
        self.store.bump_conversation_outbox_attempts(&key)?;

        if self.faults.exit_during_adapter_call {
            report
                .errors
                .push("simulated_exit_during_adapter_call".to_string());
            return Ok(report);
        }

        report.adapter_called = true;
        match adapter.deliver(&event) {
            AdapterOutcome::Delivered { receipt } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_CONFIRMED,
                    receipt.as_deref(),
                    None,
                )?;
                self.store.update_conversation_outbox_mirror(
                    &key,
                    STATUS_PENDING,
                    None,
                    None,
                )?;
                report.status = STATUS_CONFIRMED.to_string();
                report.mirror_status = STATUS_PENDING.to_string();
                self.flush_mirror_event(&key, &mut report)?;
            }
            AdapterOutcome::NotDelivered { reason } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_PENDING,
                    None,
                    Some(&reason),
                )?;
                self.store.update_conversation_outbox_mirror(
                    &key,
                    STATUS_WAITING,
                    None,
                    None,
                )?;
                report.status = STATUS_PENDING.to_string();
                report.mirror_status = STATUS_WAITING.to_string();
                report.errors.push(reason);
            }
            AdapterOutcome::Unknown { reason } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_UNKNOWN,
                    None,
                    Some(&reason),
                )?;
                report.status = STATUS_UNKNOWN.to_string();
                report.mirror_status = STATUS_WAITING.to_string();
                report.errors.push(reason);
            }
        }
        report.mirror_status = self.outbox_mirror_status(&key)?;
        report.mirror_seq = self.outbox_mirror_seq(&key)?;
        Ok(report)
    }

    /// 只有拿到来源适配器“已投递/未投递”的核对结果，才允许离开 unknown。
    pub fn reconcile_send(
        &mut self,
        thread_id: &str,
        source_event_id: &str,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<SendReport> {
        let key = OutboxKey {
            device_id: self.config.device_id.clone(),
            thread_id: thread_id.to_string(),
            source_event_id: source_event_id.to_string(),
        };
        let row = self
            .store
            .conversation_outbox_get(&key)?
            .ok_or_else(|| SyncError::Config(format!("发件项 {source_event_id} 不存在")))?;
        let event = event_from_outbox(&row);
        let mut report = SendReport {
            persisted: true,
            status: row.status.clone(),
            mirror_status: row.mirror_status.clone(),
            mirror_seq: row.mirror_seq,
            ..SendReport::default()
        };
        if row.status == STATUS_CONFIRMED {
            self.flush_mirror_event(&key, &mut report)?;
            report.mirror_status = self.outbox_mirror_status(&key)?;
            report.mirror_seq = self.outbox_mirror_seq(&key)?;
            return Ok(report);
        }
        if row.status != STATUS_UNKNOWN && row.status != STATUS_DISPATCHING {
            return Ok(report);
        }
        report.adapter_called = true;
        match adapter.probe(&event) {
            AdapterOutcome::Delivered { receipt } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_CONFIRMED,
                    receipt.as_deref(),
                    None,
                )?;
                self.store.update_conversation_outbox_mirror(
                    &key,
                    STATUS_PENDING,
                    None,
                    None,
                )?;
                report.status = STATUS_CONFIRMED.to_string();
                report.mirror_status = STATUS_PENDING.to_string();
                self.flush_mirror_event(&key, &mut report)?;
            }
            AdapterOutcome::NotDelivered { reason } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_PENDING,
                    None,
                    Some(&reason),
                )?;
                report.status = STATUS_PENDING.to_string();
                report.errors.push(reason);
            }
            AdapterOutcome::Unknown { reason } => {
                self.store.update_conversation_outbox_status(
                    &key,
                    STATUS_UNKNOWN,
                    None,
                    Some(&reason),
                )?;
                report.status = STATUS_UNKNOWN.to_string();
                report.errors.push(reason);
            }
        }
        report.mirror_status = self.outbox_mirror_status(&key)?;
        report.mirror_seq = self.outbox_mirror_seq(&key)?;
        Ok(report)
    }

    // ------------------------------------------------------------------
    // 镜像提交
    // ------------------------------------------------------------------

    /// 提交所有已由适配器确认、镜像状态为 pending 的事件。
    pub fn flush_mirror(&mut self) -> Result<ConversationSyncReport> {
        let mut report = ConversationSyncReport::default();
        let keys = self
            .store
            .list_conversation_outbox()?
            .into_iter()
            .filter(|row| {
                row.status == STATUS_CONFIRMED && row.mirror_status == STATUS_PENDING
            })
            .map(|row| row.key())
            .collect::<Vec<_>>();
        for key in keys {
            let mut send_report = SendReport::default();
            self.flush_mirror_event(&key, &mut send_report)?;
            report.errors.extend(send_report.errors);
            match send_report.mirror_status.as_str() {
                STATUS_CONFIRMED => report.mirror_confirmed += 1,
                STATUS_PENDING => report.mirror_pending += 1,
                STATUS_UNKNOWN => report.mirror_unknown += 1,
                _ => {}
            }
        }
        report.mirror_sent = report.mirror_confirmed + report.mirror_pending + report.mirror_unknown;
        report.complete = report.errors.is_empty();
        Ok(report)
    }

    fn flush_mirror_event(
        &mut self,
        key: &OutboxKey,
        report: &mut SendReport,
    ) -> Result<()> {
        let Some(row) = self.store.conversation_outbox_get(key)? else {
            return Ok(());
        };
        if row.status != STATUS_CONFIRMED {
            report.mirror_status = row.mirror_status;
            return Ok(());
        }
        if row.mirror_status == STATUS_CONFIRMED {
            report.mirror_status = STATUS_CONFIRMED.to_string();
            report.mirror_seq = row.mirror_seq;
            return Ok(());
        }
        // unknown 必须先核对；blocked/conflict 不再自动重发。
        if row.mirror_status != STATUS_PENDING {
            report.mirror_status = row.mirror_status;
            report.mirror_seq = row.mirror_seq;
            return Ok(());
        }
        self.store.update_conversation_outbox_mirror(
            key,
            STATUS_DISPATCHING,
            None,
            None,
        )?;
        report.mirror_status = STATUS_DISPATCHING.to_string();
        if self.faults.exit_during_mirror_call {
            report
                .errors
                .push("simulated_exit_during_mirror_call".to_string());
            return Ok(());
        }
        let event = event_from_outbox(&row);
        match self.client.post_json("/api/v1/conversations/events", &event.request_value()) {
            Ok(value) => {
                let receipt = parse_conversation_receipt(
                    &value,
                    &event,
                    &self.config.device_id,
                )?;
                if receipt.thread_id != event.thread_id
                    || receipt.source_event_id != event.source_event_id
                {
                    return Err(SyncError::Protocol(
                        "会话事件回执与请求不一致".to_string(),
                    ));
                }
                let projected = receipt
                    .event
                    .unwrap_or_else(|| remote_from_local(&event, &self.config.device_id, receipt.seq));
                self.store.transaction(|store| {
                    store.upsert_conversation_thread_head(
                        &self.config.workspace_id,
                        &event.thread_id,
                        receipt.seq,
                    )?;
                    if let Some(existing) = store.conversation_event_by_source(
                        &event.thread_id,
                        &self.config.device_id,
                        &event.source_event_id,
                    )? {
                        if existing.seq != receipt.seq {
                            return Err(SyncError::Protocol(format!(
                                "同一来源事件 {} 已投影为序号 {}，回执为 {}",
                                event.source_event_id, existing.seq, receipt.seq
                            )));
                        }
                    } else {
                        store.insert_conversation_event(&projected.to_row())?;
                    }
                    store.merge_confirmed_event_cursor(&event.thread_id, receipt.seq)?;
                    Ok(())
                })?;
                self.store.update_conversation_outbox_mirror(
                    key,
                    STATUS_CONFIRMED,
                    Some(receipt.seq),
                    None,
                )?;
                report.mirror_status = STATUS_CONFIRMED.to_string();
                report.mirror_seq = Some(receipt.seq);
            }
            Err(error) if is_connect_failure(&error) => {
                self.store.update_conversation_outbox_mirror(
                    key,
                    STATUS_PENDING,
                    None,
                    Some(&error.to_string()),
                )?;
                report.mirror_status = STATUS_PENDING.to_string();
                report.errors.push(format!(
                    "协调服务不可达，镜像待重发 {}: {error}",
                    key.source_event_id
                ));
            }
            Err(error) => {
                let code = protocol::error_code(&error).unwrap_or("");
                if matches!(
                    code,
                    "source_event_conflict" | "deletion_id_conflict" | "workspace_not_found"
                ) || matches!(
                    error,
                    SyncError::Server { status, .. } if (400..500).contains(&status)
                ) {
                    self.store.update_conversation_outbox_mirror(
                        key,
                        STATUS_BLOCKED,
                        None,
                        Some(&error.to_string()),
                    )?;
                    report.mirror_status = STATUS_BLOCKED.to_string();
                } else if matches!(
                    error,
                    SyncError::Server { status, retryable, .. }
                        if retryable || status >= 500 || status == 429 || status == 507
                ) {
                    self.store.update_conversation_outbox_mirror(
                        key,
                        STATUS_PENDING,
                        None,
                        Some(&error.to_string()),
                    )?;
                    report.mirror_status = STATUS_PENDING.to_string();
                } else {
                    // 请求可能已经到达服务端，但没有可解析的成功回执。
                    self.store.update_conversation_outbox_mirror(
                        key,
                        STATUS_UNKNOWN,
                        None,
                        Some(&error.to_string()),
                    )?;
                    report.mirror_status = STATUS_UNKNOWN.to_string();
                }
                report.errors.push(format!(
                    "镜像提交 {} 未确认: {error}",
                    key.source_event_id
                ));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 同步：墓碑优先，再拉取活动线程
    // ------------------------------------------------------------------

    pub fn sync(&mut self, adapter: &mut dyn ConversationAdapter) -> Result<ConversationSyncReport> {
        let mut report = ConversationSyncReport::default();
        self.store.recover_conversation_inflight()?;

        let (summaries, remote_tombstones) = match self.fetch_conversations() {
            Ok(value) => value,
            Err(error) if is_transient(&error) => {
                report.errors.push(format!("读取会话列表失败: {error}"));
                report.complete = false;
                return Ok(report);
            }
            Err(error) => return Err(error),
        };
        for tombstone in &remote_tombstones {
            self.store.upsert_conversation_tombstone(&tombstone.to_row())?;
        }
        let tombstone_report = self.apply_tombstones(adapter)?;
        report.tombstones_applied += tombstone_report.applied;
        report.tombstones_acked += tombstone_report.acked;
        report.errors.extend(tombstone_report.errors);

        let deleted = self
            .store
            .list_conversation_tombstones()?
            .into_iter()
            .map(|row| row.thread_id)
            .collect::<BTreeSet<_>>();
        let mut thread_ids = summaries
            .iter()
            .map(|summary| summary.thread_id.clone())
            .collect::<BTreeSet<_>>();
        for thread in self.store.list_conversation_threads()? {
            if !deleted.contains(&thread.thread_id) {
                thread_ids.insert(thread.thread_id);
            }
        }
        // 镜像未提交过的线程可能还没有本地线程行；仍需主动查询服务端，
        // 才能把“服务端没有该事件”作为确认未投递的证据。
        for row in self.store.list_conversation_outbox()? {
            if !deleted.contains(&row.thread_id) {
                thread_ids.insert(row.thread_id);
            }
        }
        for summary in &summaries {
            if deleted.contains(&summary.thread_id) {
                continue;
            }
            self.store.upsert_conversation_thread_head(
                &self.config.workspace_id,
                &summary.thread_id,
                summary.head_seq,
            )?;
        }

        let mut completed_pulls = BTreeSet::new();
        for thread_id in thread_ids {
            if deleted.contains(&thread_id) {
                continue;
            }
            match self.pull_thread_internal(&thread_id, adapter) {
                Ok(pull) => {
                    report.threads_pulled += 1;
                    report.events_applied += pull.applied;
                    report.events_skipped += pull.skipped;
                    if !pull.complete && !pull.deleted {
                        report
                            .errors
                            .push(format!("会话 {thread_id} 事件未完整拉取"));
                    }
                    report.warnings.extend(pull.warnings);
                    if pull.complete && !pull.deleted {
                        completed_pulls.insert(thread_id);
                    }
                }
                Err(error) if is_transient(&error) => {
                    report.errors.push(format!(
                        "拉取会话 {thread_id} 失败: {error}"
                    ));
                }
                Err(error) => return Err(error),
            }
        }

        self.reconcile_mirror(&completed_pulls, &mut report)?;
        let deletion_report = self.reconcile_deletions(adapter)?;
        if deletion_report.status == STATUS_CONFIRMED
            && (deletion_report.tombstone_applied || deletion_report.acked)
        {
            report.deletions_reconciled += 1;
        }
        report.errors.extend(deletion_report.errors);
        let flush = self.flush_mirror()?;
        report.mirror_confirmed += flush.mirror_confirmed;
        report.mirror_pending += flush.mirror_pending;
        report.mirror_unknown += flush.mirror_unknown;
        report.errors.extend(flush.errors);

        let ack_report = self.apply_tombstones(adapter)?;
        report.tombstones_acked += ack_report.acked;
        report.errors.extend(ack_report.errors);

        report.complete = report.errors.is_empty();
        Ok(report)
    }

    pub fn pull_thread(
        &mut self,
        thread_id: &str,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<ConversationSyncReport> {
        let mut report = ConversationSyncReport::default();
        let pull = self.pull_thread_internal(thread_id, adapter)?;
        report.threads_pulled = 1;
        report.events_applied = pull.applied;
        report.events_skipped = pull.skipped;
        report.warnings = pull.warnings;
        report.complete = pull.complete;
        Ok(report)
    }

    fn pull_thread_internal(
        &mut self,
        thread_id: &str,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<PullOutcome> {
        let mut outcome = PullOutcome::default();
        if self
            .store
            .list_conversation_tombstones()?
            .iter()
            .any(|row| row.thread_id == thread_id)
        {
            outcome.complete = true;
            return Ok(outcome);
        }
        loop {
            let cursor = self
                .store
                .conversation_thread(thread_id)?
                .map(|thread| thread.last_applied_seq)
                .unwrap_or(0);
            let path = format!(
                "/api/v1/conversations/{}/events?workspace_id={}&after_seq={}&limit=100",
                crate::http::encode_segment(thread_id),
                crate::http::encode_segment(&self.config.workspace_id),
                cursor
            );
            let value = match self.client.get_json(&path) {
                Ok(value) => value,
                Err(error) if protocol::error_code(&error) == Some("conversation_deleted") => {
                    self.handle_deleted_thread(thread_id, &error, adapter)?;
                    outcome.deleted = true;
                    return Ok(outcome);
                }
                Err(error) if matches!(protocol::error_code(&error), Some("conversation_not_found" | "thread_not_found")) => {
                    // 服务端没有该线程；这是“事件不存在”的完整证据。
                    outcome.complete = true;
                    return Ok(outcome);
                }
                Err(error) if is_transient(&error) => {
                    outcome.warnings.push(format!(
                        "拉取线程 {thread_id} 事件失败: {error}"
                    ));
                    outcome.complete = false;
                    return Ok(outcome);
                }
                Err(error) => return Err(error),
            };
            let head_seq = value.int_field("head_seq").unwrap_or(0);
            self.store.upsert_conversation_thread_head(
                &self.config.workspace_id,
                thread_id,
                head_seq,
            )?;
            let events = value
                .get("events")
                .and_then(|events| events.as_array())
                .ok_or_else(|| SyncError::Protocol("会话事件响应缺少 events".to_string()))?;
            if events.is_empty() {
                break;
            }
            let mut progressed = false;
            for event_value in events {
                let event = parse_remote_event(
                    event_value,
                    &self.config.workspace_id,
                    &self.config.device_id,
                )?;
                if event.thread_id != thread_id {
                    return Err(SyncError::Protocol(format!(
                        "事件线程 {} 与请求 {thread_id} 不符",
                        event.thread_id
                    )));
                }
                if event.seq > cursor {
                    progressed = true;
                }
                match self.apply_remote_event(&event)? {
                    ApplyOutcome::Applied => outcome.applied += 1,
                    ApplyOutcome::Skipped => outcome.skipped += 1,
                }
            }
            if !progressed || !value.bool_field("has_more").unwrap_or(false) {
                break;
            }
        }
        outcome.complete = true;
        Ok(outcome)
    }

    fn apply_remote_event(&self, event: &RemoteConversationEvent) -> Result<ApplyOutcome> {
        self.store.transaction(|store| {
            store.upsert_conversation_thread_head(
                &self.config.workspace_id,
                &event.thread_id,
                event.seq,
            )?;
            let thread = store
                .conversation_thread(&event.thread_id)?
                .ok_or_else(|| SyncError::Sqlite("线程头写入后丢失".to_string()))?;
            if event.seq <= thread.last_applied_seq {
                if let Some(existing) = store.conversation_event_by_seq(&event.thread_id, event.seq)? {
                    if existing.source_event_id != event.source_event_id
                        || existing.device_id != event.device_id
                    {
                        return Err(SyncError::Protocol(format!(
                            "线程 {} 序号 {} 已有不同事件",
                            event.thread_id, event.seq
                        )));
                    }
                }
                return Ok(ApplyOutcome::Skipped);
            }
            if event.seq != thread.last_applied_seq + 1 {
                return Err(SyncError::Protocol(format!(
                    "线程 {} 事件序号不连续：游标 {}，收到 {}",
                    event.thread_id, thread.last_applied_seq, event.seq
                )));
            }
            if let Some(existing) = store.conversation_event_by_source(
                &event.thread_id,
                &event.device_id,
                &event.source_event_id,
            )? {
                if existing.seq != event.seq {
                    return Err(SyncError::Protocol(format!(
                        "来源事件 {} 已投影为序号 {}，远端返回 {}",
                        event.source_event_id, existing.seq, event.seq
                    )));
                }
            } else {
                store.insert_conversation_event(&event.to_row())?;
            }
            store.advance_conversation_cursor(&event.thread_id, event.seq)?;
            Ok(ApplyOutcome::Applied)
        })
    }

    fn fetch_conversations(&self) -> Result<(Vec<ConversationThreadSummary>, Vec<ConversationTombstone>)> {
        let path = format!(
            "/api/v1/conversations?workspace_id={}",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        let value = self.client.get_json(&path)?;
        parse_conversation_list(&value, &self.config.workspace_id)
    }

    fn handle_deleted_thread(
        &mut self,
        thread_id: &str,
        error: &SyncError,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<()> {
        let details = protocol::error_details(error).cloned().unwrap_or(Value::Null);
        let tombstone_value = details
            .get("tombstone")
            .cloned()
            .or_else(|| {
                if details.string_field("thread_id").is_some() {
                    Some(details.clone())
                } else {
                    None
                }
            });
        if let Some(value) = tombstone_value {
            if let Ok(tombstone) =
                parse_tombstone(&value, &self.config.workspace_id)
            {
                self.store.upsert_conversation_tombstone(&tombstone.to_row())?;
            }
        }
        if let Ok((_summaries, tombstones)) = self.fetch_conversations() {
            for tombstone in tombstones {
                self.store.upsert_conversation_tombstone(&tombstone.to_row())?;
            }
        }
        let known = self.store.list_conversation_tombstones()?;
        if known.iter().any(|row| row.thread_id == thread_id) {
            self.apply_tombstones(adapter)?;
        } else {
            self.store.transaction(|store| {
                store.delete_conversation_thread_local(thread_id)?;
                Ok(())
            })?;
        }
        Ok(())
    }

    fn reconcile_mirror(
        &mut self,
        completed_pulls: &BTreeSet<String>,
        report: &mut ConversationSyncReport,
    ) -> Result<()> {
        let unknown = self
            .store
            .list_conversation_outbox()?
            .into_iter()
            .filter(|row| row.mirror_status == STATUS_UNKNOWN)
            .collect::<Vec<_>>();
        if unknown.is_empty() {
            return Ok(());
        }
        for row in unknown {
            let key = row.key();
            if let Some(existing) = self.store.conversation_event_by_source(
                &row.thread_id,
                &row.device_id,
                &row.source_event_id,
            )? {
                self.store.update_conversation_outbox_mirror(
                    &key,
                    STATUS_CONFIRMED,
                    Some(existing.seq),
                    None,
                )?;
                report.mirror_confirmed += 1;
                continue;
            }
            if !completed_pulls.contains(&row.thread_id) {
                // 线程已删除或未成功拉取，不能把“没看到”当成未投递证据。
                continue;
            }
            // 已成功拉取该线程的完整事件列表且没有来源事件 ID，说明服务端确实
            // 没有提交过；这才允许回到 pending。
            self.store.update_conversation_outbox_mirror(
                &key,
                STATUS_PENDING,
                None,
                Some("server_events_absent"),
            )?;
            report.mirror_pending += 1;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 墓碑应用
    // ------------------------------------------------------------------

    pub fn apply_tombstones(
        &mut self,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<TombstoneReport> {
        let mut report = TombstoneReport::default();
        let tombstones = self.store.list_conversation_tombstones()?;
        for row in tombstones {
            if !row.applied {
                // 先持久化墓碑并清理投影/待传项，再清理原生缓存；只有两者都
                // 成功才把 applied 置位并允许 ACK。中途退出时下次重做幂等清理。
                self.store.transaction(|store| {
                    store.upsert_conversation_tombstone(&ConversationTombstoneRow {
                        applied: false,
                        ..row.clone()
                    })?;
                    store.delete_conversation_thread_local(&row.thread_id)?;
                    Ok(())
                })?;
                match adapter.clear_native(&row.thread_id) {
                    AdapterOutcome::Delivered { .. } => {}
                    AdapterOutcome::NotDelivered { reason }
                    | AdapterOutcome::Unknown { reason } => {
                        report.errors.push(format!(
                            "线程 {} 原生缓存清理未确认，暂不发送删除 ACK: {reason}",
                            row.thread_id
                        ));
                        continue;
                    }
                }
                self.store.mark_conversation_tombstone_applied(
                    &row.workspace_id,
                    &row.thread_id,
                    &row.deletion_id,
                )?;
                report.applied += 1;
            }
            if row.acked {
                continue;
            }
            match self.send_deletion_ack(&row) {
                Ok(value) => {
                    self.store.mark_conversation_tombstone_acked(
                        &row.workspace_id,
                        &row.thread_id,
                        &row.deletion_id,
                        &value.serialize(),
                    )?;
                    report.acked += 1;
                }
                Err(error) => report.errors.push(format!(
                    "删除 ACK 未确认（{} / {}）: {error}",
                    row.thread_id, row.deletion_id
                )),
            }
        }
        Ok(report)
    }

    fn send_deletion_ack(&self, row: &ConversationTombstoneRow) -> Result<Value> {
        let path = format!(
            "/api/v1/conversations/{}/deletions/{}/ack",
            crate::http::encode_segment(&row.thread_id),
            crate::http::encode_segment(&row.deletion_id)
        );
        let body = Value::object(vec![(
            "workspace_id",
            Value::str(self.config.workspace_id.clone()),
        )]);
        self.client.post_json(&path, &body)
    }

    // ------------------------------------------------------------------
    // 摘要转入与删除请求
    // ------------------------------------------------------------------

    pub fn request_deletion(
        &mut self,
        request: DeletionRequest,
        summary_source: &Path,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<DeletionReport> {
        validate_deletion_request(&request, &self.config.workspace_id)?;
        let summary_bytes = fs::read(summary_source).map_err(|error| {
            SyncError::Config(format!(
                "读取摘要 {} 失败: {error}",
                summary_source.display()
            ))
        })?;
        let actual_sha = sha256_hex(&summary_bytes);
        if actual_sha != request.summary_sha256 {
            return Err(SyncError::Config(format!(
                "摘要哈希不符：请求 {}，实际 {actual_sha}",
                request.summary_sha256
            )));
        }
        let summary_text = String::from_utf8(summary_bytes.clone())
            .map_err(|error| SyncError::Config(format!("摘要不是 UTF-8: {error}")))?;
        if self.faults.persist_deletion_failure {
            return Err(SyncError::FaultInjected("conversation_persist_deletion_failure"));
        }
        let summary_path = self.persist_summary(&request.deletion_id, &summary_bytes)?;

        if !self.target_summary_committed(&request)? {
            return Err(SyncError::Config(format!(
                "目标线程 {} 尚未提交摘要事件 {}（哈希 {}）",
                request.target_thread_id, request.target_item_id, request.summary_sha256
            )));
        }
        self.ensure_source_idle(&request.thread_id)?;
        match adapter.prepare_delete(&request.thread_id, &summary_text) {
            NativeDelete::Ready => {}
            NativeDelete::NotReady { reason } => {
                return Err(SyncError::Config(format!(
                    "来源线程 {} 未达到原生删除条件: {reason}",
                    request.thread_id
                )));
            }
            NativeDelete::Unknown { reason } => {
                return Err(SyncError::Config(format!(
                    "来源线程 {} 原生删除条件未知: {reason}",
                    request.thread_id
                )));
            }
        }

        if let Some(existing) = self.store.conversation_deletion(
            &self.config.workspace_id,
            &request.thread_id,
            &request.deletion_id,
        )? {
            if existing.summary_sha256 != request.summary_sha256
                || existing.target_thread_id != request.target_thread_id
                || existing.target_item_id != request.target_item_id
            {
                return Err(SyncError::Protocol(format!(
                    "删除 ID {} 已存在且参数不同",
                    request.deletion_id
                )));
            }
            match existing.status.as_str() {
                STATUS_CONFIRMED => {
                    let tombstone = self.store.conversation_tombstone(
                        &self.config.workspace_id,
                        &request.thread_id,
                        &request.deletion_id,
                    )?;
                    return Ok(DeletionReport {
                        requested: true,
                        status: STATUS_CONFIRMED.to_string(),
                        seq: existing
                            .response_json
                            .as_deref()
                            .and_then(|json| Value::parse(json).ok())
                            .and_then(|value| value.int_field("seq")),
                        tombstone_applied: tombstone
                            .as_ref()
                            .map(|row| row.applied)
                            .unwrap_or(false),
                        acked: tombstone.map(|row| row.acked).unwrap_or(false),
                        errors: Vec::new(),
                    });
                }
                STATUS_UNKNOWN | STATUS_DISPATCHING => {
                    return Ok(DeletionReport {
                        requested: true,
                        status: existing.status,
                        seq: None,
                        tombstone_applied: false,
                        acked: false,
                        errors: vec![
                            "删除结果未确认；重连后查询删除进度，不自动重发".to_string()
                        ],
                    });
                }
                _ => {}
            }
        }

        let now = now_epoch();
        let row = ConversationDeletionRow {
            workspace_id: self.config.workspace_id.clone(),
            thread_id: request.thread_id.clone(),
            deletion_id: request.deletion_id.clone(),
            summary_sha256: request.summary_sha256.clone(),
            target_thread_id: request.target_thread_id.clone(),
            target_item_id: request.target_item_id.clone(),
            summary_path,
            status: STATUS_DISPATCHING.to_string(),
            attempts: 1,
            last_error: None,
            response_json: None,
            created_at: now,
            updated_at: now,
        };
        self.store.upsert_conversation_deletion(&row)?;

        let body = Value::object(vec![
            ("workspace_id", Value::str(self.config.workspace_id.clone())),
            ("deletion_id", Value::str(request.deletion_id.clone())),
            (
                "summary_sha256",
                Value::str(request.summary_sha256.clone()),
            ),
            (
                "target_thread_id",
                Value::str(request.target_thread_id.clone()),
            ),
            (
                "target_item_id",
                Value::str(request.target_item_id.clone()),
            ),
        ]);
        let path = format!(
            "/api/v1/conversations/{}/deletions",
            crate::http::encode_segment(&request.thread_id)
        );
        match self.client.post_json(&path, &body) {
            Ok(value) => {
                self.store.update_conversation_deletion(
                    &self.config.workspace_id,
                    &request.thread_id,
                    &request.deletion_id,
                    STATUS_CONFIRMED,
                    Some(&value.serialize()),
                    None,
                )?;
                let tombstone = parse_tombstone_response(
                    &value,
                    &request,
                    &self.config.workspace_id,
                )?;
                self.store.upsert_conversation_tombstone(&tombstone.to_row())?;
                let applied = self.apply_tombstones(adapter)?;
                let acked = self
                    .store
                    .conversation_tombstone(
                        &self.config.workspace_id,
                        &request.thread_id,
                        &request.deletion_id,
                    )?
                    .map(|row| row.acked)
                    .unwrap_or(false);
                Ok(DeletionReport {
                    requested: true,
                    status: STATUS_CONFIRMED.to_string(),
                    seq: Some(tombstone.seq),
                    tombstone_applied: applied.applied > 0 || acked,
                    acked,
                    errors: applied.errors,
                })
            }
            Err(error) if is_connect_failure(&error) => {
                self.store.update_conversation_deletion(
                    &self.config.workspace_id,
                    &request.thread_id,
                    &request.deletion_id,
                    STATUS_PENDING,
                    None,
                    Some(&error.to_string()),
                )?;
                Ok(DeletionReport {
                    requested: true,
                    status: STATUS_PENDING.to_string(),
                    seq: None,
                    tombstone_applied: false,
                    acked: false,
                    errors: vec![format!("协调服务不可达，删除请求待重发: {error}")],
                })
            }
            Err(error) => {
                let code = protocol::error_code(&error).unwrap_or("");
                if code == "deletion_id_conflict" {
                    self.store.update_conversation_deletion(
                        &self.config.workspace_id,
                        &request.thread_id,
                        &request.deletion_id,
                        STATUS_CONFLICT,
                        None,
                        Some(&error.to_string()),
                    )?;
                    return Err(error);
                }
                let blocked = matches!(
                    error,
                    SyncError::Server { status, .. } if (400..500).contains(&status)
                );
                let status = if blocked {
                    STATUS_BLOCKED
                } else {
                    STATUS_UNKNOWN
                };
                self.store.update_conversation_deletion(
                    &self.config.workspace_id,
                    &request.thread_id,
                    &request.deletion_id,
                    status,
                    None,
                    Some(&error.to_string()),
                )?;
                Ok(DeletionReport {
                    requested: true,
                    status: status.to_string(),
                    seq: None,
                    tombstone_applied: false,
                    acked: false,
                    errors: vec![format!("删除请求未完成: {error}")],
                })
            }
        }
    }

    /// 查询 unknown 删除请求的进度；服务端登记过墓碑就应用并 ACK，
    /// 明确 404 才允许按同一删除 ID 重试。
    pub fn reconcile_deletions(
        &mut self,
        adapter: &mut dyn ConversationAdapter,
    ) -> Result<DeletionReport> {
        let mut report = DeletionReport {
            status: STATUS_CONFIRMED.to_string(),
            ..DeletionReport::default()
        };
        let rows = self
            .store
            .list_conversation_deletions()?
            .into_iter()
            .filter(|row| {
                row.status == STATUS_UNKNOWN
                    || row.status == STATUS_DISPATCHING
                    || row.status == STATUS_CONFIRMED
            })
            .collect::<Vec<_>>();
        for row in rows {
            if row.status == STATUS_CONFIRMED {
                // 已确认的删除只在本地墓碑缺失时补查询（例如响应落库后进程退出）。
                let tombstone = self.store.conversation_tombstone(
                    &row.workspace_id,
                    &row.thread_id,
                    &row.deletion_id,
                )?;
                if tombstone.as_ref().map(|row| row.applied).unwrap_or(false) {
                    continue;
                }
            }
            let path = format!(
                "/api/v1/conversations/{}/deletions/{}",
                crate::http::encode_segment(&row.thread_id),
                crate::http::encode_segment(&row.deletion_id)
            );
            match self.client.get_json(&path) {
                Ok(value) => {
                    self.store.update_conversation_deletion(
                        &row.workspace_id,
                        &row.thread_id,
                        &row.deletion_id,
                        STATUS_CONFIRMED,
                        Some(&value.serialize()),
                        None,
                    )?;
                    if let Ok(tombstone) = parse_tombstone_response(
                        &value,
                        &DeletionRequest {
                            thread_id: row.thread_id.clone(),
                            deletion_id: row.deletion_id.clone(),
                            summary_sha256: row.summary_sha256.clone(),
                            target_thread_id: row.target_thread_id.clone(),
                            target_item_id: row.target_item_id.clone(),
                        },
                        &self.config.workspace_id,
                    ) {
                        self.store
                            .upsert_conversation_tombstone(&tombstone.to_row())?;
                    }
                    report.requested = true;
                    report.status = STATUS_CONFIRMED.to_string();
                    report.seq = value
                        .get("tombstone")
                        .unwrap_or(&value)
                        .int_field("seq")
                        .or_else(|| value.int_field("seq"));
                    report.tombstone_applied = true;
                }
                Err(error)
                    if protocol::error_code(&error) == Some("deletion_not_found") =>
                {
                    self.store.update_conversation_deletion(
                        &row.workspace_id,
                        &row.thread_id,
                        &row.deletion_id,
                        STATUS_PENDING,
                        None,
                        Some("deletion_not_found"),
                    )?;
                    report.status = STATUS_PENDING.to_string();
                    report.errors.push(format!(
                        "删除 {} 未在服务端登记，允许按原 ID 重试",
                        row.deletion_id
                    ));
                }
                Err(error) if is_transient(&error) => {
                    report.errors.push(format!(
                        "查询删除进度 {} 失败: {error}",
                        row.deletion_id
                    ));
                }
                Err(error) => {
                    report.errors.push(format!(
                        "查询删除进度 {} 失败: {error}",
                        row.deletion_id
                    ));
                }
            }
        }
        let applied = self.apply_tombstones(adapter)?;
        report.tombstone_applied = report.tombstone_applied || applied.applied > 0;
        report.acked = applied.acked > 0;
        report.errors.extend(applied.errors);
        Ok(report)
    }

    fn persist_summary(&self, deletion_id: &str, bytes: &[u8]) -> Result<String> {
        let root = self.store.state_dir().join("conversation-summaries");
        fs::create_dir_all(&root)?;
        let path = root.join(format!("{}.md", sanitize_label(deletion_id)));
        let temp = root.join(format!(
            ".{}.{}.tmp",
            sanitize_label(deletion_id),
            std::process::id()
        ));
        {
            let mut file = fs::File::create(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        let (actual, _) = sha256_file(&temp)?;
        let expected = sha256_hex(bytes);
        if actual != expected {
            let _ = fs::remove_file(&temp);
            return Err(SyncError::Protocol("摘要临时文件哈希不符".to_string()));
        }
        fs::rename(&temp, &path)?;
        let (verified, _) = sha256_file(&path)?;
        if verified != expected {
            return Err(SyncError::Protocol("摘要落盘后哈希不符".to_string()));
        }
        Ok(path.to_string_lossy().to_string())
    }

    fn target_summary_committed(&self, request: &DeletionRequest) -> Result<bool> {
        let events = self
            .store
            .list_conversation_events(&request.target_thread_id)?;
        for event in events {
            if event.item_id != request.target_item_id {
                continue;
            }
            if event.kind == ConversationKind::Message.as_str()
                && sha256_hex(event.content.as_bytes()) == request.summary_sha256
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ensure_source_idle(&self, thread_id: &str) -> Result<()> {
        for row in self.store.list_conversation_outbox()? {
            if row.thread_id != thread_id {
                continue;
            }
            let pending_adapter = matches!(
                row.status.as_str(),
                STATUS_PENDING | STATUS_DISPATCHING | STATUS_UNKNOWN
            );
            let pending_mirror = matches!(
                row.mirror_status.as_str(),
                STATUS_PENDING | STATUS_DISPATCHING | STATUS_UNKNOWN
            );
            if pending_adapter || pending_mirror {
                return Err(SyncError::Config(format!(
                    "来源线程 {thread_id} 仍有待确认发送 {}（{} / {}）",
                    row.source_event_id, row.status, row.mirror_status
                )));
            }
        }
        Ok(())
    }

    fn outbox_mirror_status(&self, key: &OutboxKey) -> Result<String> {
        Ok(self
            .store
            .conversation_outbox_get(key)?
            .map(|row| row.mirror_status)
            .unwrap_or_else(|| STATUS_WAITING.to_string()))
    }

    fn outbox_mirror_seq(&self, key: &OutboxKey) -> Result<Option<i64>> {
        Ok(self
            .store
            .conversation_outbox_get(key)?
            .and_then(|row| row.mirror_seq))
    }
}

#[derive(Clone, Debug)]
pub struct DeletionRequest {
    pub thread_id: String,
    pub deletion_id: String,
    pub summary_sha256: String,
    pub target_thread_id: String,
    pub target_item_id: String,
}

#[derive(Clone, Debug, Default)]
pub struct TombstoneReport {
    pub applied: usize,
    pub acked: usize,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Default)]
struct PullOutcome {
    applied: usize,
    skipped: usize,
    warnings: Vec<String>,
    deleted: bool,
    /// 是否完整读到了线程尾部；只有完整拉取后才能把“事件不存在”当作未投递证据。
    complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyOutcome {
    Applied,
    Skipped,
}

#[derive(Clone, Debug)]
struct ConversationReceipt {
    thread_id: String,
    source_event_id: String,
    seq: i64,
    event: Option<RemoteConversationEvent>,
}

fn outbox_row(
    event: &ConversationEvent,
    device_id: &str,
    digest: &str,
) -> ConversationOutboxRow {
    let now = now_epoch();
    ConversationOutboxRow {
        workspace_id: event.workspace_id.clone(),
        device_id: device_id.to_string(),
        thread_id: event.thread_id.clone(),
        source_event_id: event.source_event_id.clone(),
        turn_id: event.turn_id.clone(),
        item_id: event.item_id.clone(),
        kind: event.kind.as_str().to_string(),
        role: event.role.clone(),
        content: event.content.clone(),
        status: STATUS_PENDING.to_string(),
        timestamp: event.timestamp,
        request_digest: digest.to_string(),
        mirror_status: STATUS_WAITING.to_string(),
        mirror_seq: None,
        attempts: 0,
        last_error: None,
        adapter_receipt: None,
        created_at: now,
        updated_at: now,
    }
}

fn event_from_outbox(row: &ConversationOutboxRow) -> ConversationEvent {
    ConversationEvent {
        workspace_id: row.workspace_id.clone(),
        thread_id: row.thread_id.clone(),
        source_event_id: row.source_event_id.clone(),
        turn_id: row.turn_id.clone(),
        item_id: row.item_id.clone(),
        kind: ConversationKind::parse(&row.kind).unwrap_or(ConversationKind::Message),
        role: row.role.clone(),
        content: row.content.clone(),
        status: row.status.clone(),
        timestamp: row.timestamp,
    }
}

fn remote_from_local(
    event: &ConversationEvent,
    device_id: &str,
    seq: i64,
) -> RemoteConversationEvent {
    RemoteConversationEvent {
        thread_id: event.thread_id.clone(),
        seq,
        workspace_id: event.workspace_id.clone(),
        device_id: device_id.to_string(),
        source_event_id: event.source_event_id.clone(),
        turn_id: event.turn_id.clone(),
        item_id: event.item_id.clone(),
        kind: event.kind,
        role: event.role.clone(),
        content: event.content.clone(),
        status: event.status.clone(),
        timestamp: event.timestamp,
    }
}

fn parse_conversation_receipt(
    value: &Value,
    request: &ConversationEvent,
    device_id: &str,
) -> Result<ConversationReceipt> {
    let inner = value.get("receipt").unwrap_or(value);
    let seq = inner
        .int_field("seq")
        .or_else(|| value.int_field("seq"))
        .or_else(|| inner.get("event").and_then(|event| event.int_field("seq")))
        .ok_or_else(|| SyncError::Protocol("会话事件回执缺少 seq".to_string()))?;
    let thread_id = inner
        .string_field("thread_id")
        .or_else(|| value.string_field("thread_id"))
        .unwrap_or_else(|| request.thread_id.clone());
    let source_event_id = inner
        .string_field("source_event_id")
        .or_else(|| inner.string_field("event_id"))
        .or_else(|| value.string_field("source_event_id"))
        .unwrap_or_else(|| request.source_event_id.clone());
    let event = inner
        .get("event")
        .map(|event| parse_remote_event(event, &request.workspace_id, device_id))
        .transpose()?;
    Ok(ConversationReceipt {
        thread_id,
        source_event_id,
        seq,
        event,
    })
}

fn parse_conversation_list(
    value: &Value,
    expected_workspace: &str,
) -> Result<(Vec<ConversationThreadSummary>, Vec<ConversationTombstone>)> {
    if let Some(workspace) = value.string_field("workspace_id") {
        if workspace != expected_workspace {
            return Err(SyncError::Protocol(format!(
                "会话列表工作区 {workspace} 与 {expected_workspace} 不符"
            )));
        }
    }
    let conversations = value
        .get("conversations")
        .or_else(|| value.get("threads"))
        .and_then(|value| value.as_array())
        .ok_or_else(|| SyncError::Protocol("会话列表缺少 conversations".to_string()))?;
    let mut threads = Vec::new();
    for conversation in conversations {
        let thread_id = conversation
            .string_field("thread_id")
            .or_else(|| conversation.string_field("id"))
            .ok_or_else(|| SyncError::Protocol("会话条目缺少 thread_id".to_string()))?;
        let head_seq = conversation
            .int_field("head_seq")
            .or_else(|| conversation.int_field("seq"))
            .unwrap_or(0);
        threads.push(ConversationThreadSummary {
            thread_id,
            head_seq,
        });
    }
    let mut tombstones = Vec::new();
    if let Some(items) = value
        .get("tombstones")
        .and_then(|value| value.as_array())
    {
        for item in items {
            tombstones.push(parse_tombstone(item, expected_workspace)?);
        }
    }
    Ok((threads, tombstones))
}

fn parse_tombstone(value: &Value, expected_workspace: &str) -> Result<ConversationTombstone> {
    let workspace_id = value
        .string_field("workspace_id")
        .unwrap_or_else(|| expected_workspace.to_string());
    if workspace_id != expected_workspace {
        return Err(SyncError::Protocol(format!(
            "墓碑工作区 {workspace_id} 与 {expected_workspace} 不符"
        )));
    }
    Ok(ConversationTombstone {
        workspace_id,
        thread_id: value
            .string_field("thread_id")
            .ok_or_else(|| SyncError::Protocol("墓碑缺少 thread_id".to_string()))?,
        deletion_id: value
            .string_field("deletion_id")
            .ok_or_else(|| SyncError::Protocol("墓碑缺少 deletion_id".to_string()))?,
        seq: value
            .int_field("seq")
            .ok_or_else(|| SyncError::Protocol("墓碑缺少 seq".to_string()))?,
        summary_sha256: value
            .string_field("summary_sha256")
            .ok_or_else(|| SyncError::Protocol("墓碑缺少 summary_sha256".to_string()))?,
        target_thread_id: value
            .string_field("target_thread_id")
            .ok_or_else(|| SyncError::Protocol("墓碑缺少 target_thread_id".to_string()))?,
        target_item_id: value
            .string_field("target_item_id")
            .unwrap_or_default(),
    })
}

fn parse_tombstone_response(
    value: &Value,
    request: &DeletionRequest,
    expected_workspace: &str,
) -> Result<ConversationTombstone> {
    let source = value.get("deletion").or_else(|| value.get("tombstone")).unwrap_or(value);
    if source.int_field("seq").is_some() {
        parse_tombstone(source, expected_workspace)
    } else {
        Ok(ConversationTombstone {
            workspace_id: expected_workspace.to_string(),
            thread_id: request.thread_id.clone(),
            deletion_id: request.deletion_id.clone(),
            seq: source
                .int_field("seq")
                .or_else(|| value.int_field("seq"))
                .ok_or_else(|| SyncError::Protocol("删除响应缺少 seq".to_string()))?,
            summary_sha256: source
                .string_field("summary_sha256")
                .unwrap_or_else(|| request.summary_sha256.clone()),
            target_thread_id: source
                .string_field("target_thread_id")
                .unwrap_or_else(|| request.target_thread_id.clone()),
            target_item_id: source
                .string_field("target_item_id")
                .unwrap_or_else(|| request.target_item_id.clone()),
        })
    }
}

fn parse_remote_event(
    value: &Value,
    expected_workspace: &str,
    fallback_device: &str,
) -> Result<RemoteConversationEvent> {
    let workspace_id = value
        .string_field("workspace_id")
        .unwrap_or_else(|| expected_workspace.to_string());
    if workspace_id != expected_workspace {
        return Err(SyncError::Protocol(format!(
            "会话事件工作区 {workspace_id} 与 {expected_workspace} 不符"
        )));
    }
    let thread_id = value
        .string_field("thread_id")
        .or_else(|| value.string_field("conversation_id"))
        .ok_or_else(|| SyncError::Protocol("会话事件缺少 thread_id".to_string()))?;
    let seq = value
        .int_field("seq")
        .or_else(|| value.int_field("sequence"))
        .ok_or_else(|| SyncError::Protocol("会话事件缺少 seq".to_string()))?;
    let source_event_id = value
        .string_field("source_event_id")
        .or_else(|| value.string_field("event_id"))
        .ok_or_else(|| SyncError::Protocol("会话事件缺少 source_event_id".to_string()))?;
    let item_id = value
        .string_field("item_id")
        .unwrap_or_else(|| source_event_id.clone());
    let kind_text = value
        .string_field("kind")
        .or_else(|| value.string_field("item_type"))
        .unwrap_or_else(|| "message".to_string());
    let kind = ConversationKind::parse(&kind_text)
        .ok_or_else(|| SyncError::Protocol(format!("未知会话事件类型 {kind_text}")))?;
    Ok(RemoteConversationEvent {
        thread_id,
        seq,
        workspace_id,
        device_id: value
            .string_field("device_id")
            .unwrap_or_else(|| fallback_device.to_string()),
        source_event_id,
        turn_id: value.string_field("turn_id").unwrap_or_default(),
        item_id,
        kind,
        role: value.string_field("role").unwrap_or_default(),
        content: value.string_field("content").unwrap_or_default(),
        status: value.string_field("status").unwrap_or_default(),
        timestamp: value.int_field("timestamp").unwrap_or(0),
    })
}

fn validate_event(event: &ConversationEvent, workspace_id: &str) -> Result<()> {
    if event.workspace_id != workspace_id {
        return Err(SyncError::Config(format!(
            "事件工作区 {} 与配置 {workspace_id} 不符",
            event.workspace_id
        )));
    }
    for (name, value) in [
        ("thread_id", event.thread_id.as_str()),
        ("source_event_id", event.source_event_id.as_str()),
        ("turn_id", event.turn_id.as_str()),
        ("item_id", event.item_id.as_str()),
    ] {
        if value.is_empty() {
            return Err(SyncError::Config(format!("会话事件缺少 {name}")));
        }
    }
    Ok(())
}

fn validate_deletion_request(request: &DeletionRequest, workspace_id: &str) -> Result<()> {
    let _ = workspace_id;
    if request.thread_id.is_empty()
        || request.deletion_id.is_empty()
        || request.target_thread_id.is_empty()
        || request.target_item_id.is_empty()
    {
        return Err(SyncError::Config(
            "删除请求缺少 thread_id、deletion_id、target_thread_id 或 target_item_id"
                .to_string(),
        ));
    }
    if request.thread_id == request.target_thread_id {
        return Err(SyncError::Config(
            "删除目标线程必须与来源线程不同".to_string(),
        ));
    }
    if request.summary_sha256.len() != 64
        || !request
            .summary_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(SyncError::Config(
            "summary_sha256 必须是 64 位十六进制".to_string(),
        ));
    }
    Ok(())
}

fn sanitize_label(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(80)
        .collect()
}

fn is_connect_failure(error: &SyncError) -> bool {
    matches!(error, SyncError::Http(message) if message.starts_with("连接 "))
}

fn is_transient(error: &SyncError) -> bool {
    match error {
        SyncError::Io(_) | SyncError::Http(_) => true,
        SyncError::Server {
            status, retryable, ..
        } => *retryable || *status >= 500 || *status == 429 || *status == 507,
        _ => false,
    }
}

fn option_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}

fn string_array(values: &[String]) -> Value {
    Value::Array(values.iter().cloned().map(Value::str).collect())
}
