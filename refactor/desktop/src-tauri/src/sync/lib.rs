//! 澜汐 P1 文件同步与 P2 会话同步核心（隔离候选）。
//!
//! - 零第三方依赖，便于隔离环境离线 `cargo test`；
//! - SQLite 通过系统 `winsqlite3.dll` / `libsqlite3` 动态加载；
//! - P1 协议输入为 `refactor/docs/protocol-draft/` 的 `lanxi.v0-draft.1`；
//! - P2 会话协议输入为 `refactor/docs/P2会话同步协议.md`（`fdb58bd2`）。

pub mod branch;
pub mod conversation;
pub mod conversation_store;
pub mod native_conversation;
pub mod engine;
pub mod error;
pub mod fixture_server;
pub mod handoff;
pub mod handoff_store;
pub mod http;
pub mod json;
pub mod protocol;
pub mod rollback;
pub mod scan;
pub mod schedule;
pub mod sha256;
pub mod sqlite;
pub mod store;

pub use conversation::{
    AdapterOutcome, ConversationAdapter, ConversationEngine, ConversationEvent, ConversationFaults,
    ConversationKind, ConversationStatusReport, ConversationSyncReport, DeletionReport,
    DeletionRequest, NativeDelete, NoopAdapter, SendReport, STREAM_CONVERSATIONS,
};
pub use engine::{Config, Faults, StatusReport, SyncEngine, SyncReport};
pub use error::{Result, SyncError};
pub use fixture_server::{FixtureOptions, FixtureServer};
pub use handoff::{
    CheckpointOptions, CheckpointReport, HandoffEngine, HandoffReceipt, Inventory,
    RecoveryReport, VerifyReport,
};
pub use handoff_store::{ApprovalReceiptRecord, HandoffRecord};
pub use rollback::{RollbackApplyReport, RollbackExportOptions, RollbackExportReport,
    RollbackVerifyReport};
