//! 统一错误类型。核心不依赖任何第三方错误库。

use std::fmt;

#[derive(Debug)]
pub enum SyncError {
    Io(std::io::Error),
    Json(String),
    Sqlite(String),
    Http(String),
    Protocol(String),
    Config(String),
    NotSupported(String),
    Server {
        status: u16,
        code: String,
        message: String,
        retryable: bool,
        details: crate::json::Value,
    },
    FaultInjected(&'static str),
}

pub type Result<T> = std::result::Result<T, SyncError>;

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SyncError::Io(e) => write!(f, "io: {e}"),
            SyncError::Json(e) => write!(f, "json: {e}"),
            SyncError::Sqlite(e) => write!(f, "sqlite: {e}"),
            SyncError::Http(e) => write!(f, "http: {e}"),
            SyncError::Protocol(e) => write!(f, "protocol: {e}"),
            SyncError::Config(e) => write!(f, "config: {e}"),
            SyncError::NotSupported(e) => write!(f, "not_supported: {e}"),
            SyncError::Server {
                status,
                code,
                message,
                retryable,
                ..
            } => write!(
                f,
                "server: http {status} {code} retryable={retryable} message={message}"
            ),
            SyncError::FaultInjected(point) => write!(f, "fault_injected: {point}"),
        }
    }
}

impl std::error::Error for SyncError {}

impl From<std::io::Error> for SyncError {
    fn from(e: std::io::Error) -> Self {
        SyncError::Io(e)
    }
}
