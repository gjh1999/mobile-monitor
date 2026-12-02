//! 澜汐 P1 本机文件同步核心（隔离候选）。
//!
//! - 零第三方依赖，便于隔离环境离线 `cargo test`；
//! - SQLite 通过系统 `winsqlite3.dll` / `libsqlite3` 动态加载；
//! - 协议输入为 `refactor/docs/protocol-draft/` 的 `lanxi.v0-draft.1`。

pub mod branch;
pub mod engine;
pub mod error;
pub mod fixture_server;
pub mod http;
pub mod json;
pub mod protocol;
pub mod scan;
pub mod schedule;
pub mod sha256;
pub mod sqlite;
pub mod store;

pub use engine::{Config, Faults, StatusReport, SyncEngine, SyncReport};
pub use error::{Result, SyncError};
pub use fixture_server::{FixtureOptions, FixtureServer};
