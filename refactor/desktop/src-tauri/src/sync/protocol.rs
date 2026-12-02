//! 协议对象与规范化请求摘要。
//!
//! 摘要规则见 `refactor/docs/protocol-draft/protocol-v0.md` 3.2：取
//! workspace_id、device_id、branch、operation_id 和 operation 对象（不含 lease），
//! 对象键按 Unicode 码点升序、无空白、字符串按 UTF-8 原样输出。

use crate::error::{Result, SyncError};
use crate::json::Value;
use crate::sha256::sha256_hex;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpType {
    Created,
    Updated,
    Deleted,
    Renamed,
}

impl OpType {
    pub fn as_str(self) -> &'static str {
        match self {
            OpType::Created => "file.created",
            OpType::Updated => "file.updated",
            OpType::Deleted => "file.deleted",
            OpType::Renamed => "file.renamed",
        }
    }

    pub fn parse(value: &str) -> Option<OpType> {
        match value {
            "file.created" => Some(OpType::Created),
            "file.updated" => Some(OpType::Updated),
            "file.deleted" => Some(OpType::Deleted),
            "file.renamed" => Some(OpType::Renamed),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Operation {
    pub operation_id: String,
    pub device_id: String,
    pub branch: String,
    pub op_type: OpType,
    pub path: String,
    pub from_path: Option<String>,
    pub from_base_version: Option<i64>,
    pub base_version: i64,
    pub sha256: Option<String>,
    pub size: i64,
}

impl Operation {
    pub fn operation_value(&self) -> Value {
        let mut map = BTreeMap::new();
        map.insert("type".to_string(), Value::str(self.op_type.as_str()));
        map.insert("path".to_string(), Value::str(self.path.clone()));
        map.insert("base_version".to_string(), Value::Int(self.base_version));
        if self.op_type != OpType::Deleted {
            if let Some(sha) = &self.sha256 {
                map.insert("sha256".to_string(), Value::str(sha.clone()));
            }
            map.insert("size".to_string(), Value::Int(self.size));
        }
        if self.op_type == OpType::Renamed {
            if let Some(from_path) = &self.from_path {
                map.insert("from_path".to_string(), Value::str(from_path.clone()));
            }
            if let Some(from_base) = self.from_base_version {
                map.insert("from_base_version".to_string(), Value::Int(from_base));
            }
        }
        Value::Object(map)
    }

    pub fn canonical_request_json(&self, workspace_id: &str) -> String {
        Value::object(vec![
            ("branch", Value::str(self.branch.clone())),
            ("device_id", Value::str(self.device_id.clone())),
            ("operation", self.operation_value()),
            ("operation_id", Value::str(self.operation_id.clone())),
            ("workspace_id", Value::str(workspace_id.to_string())),
        ])
        .serialize()
    }

    pub fn request_digest(&self, workspace_id: &str) -> String {
        sha256_hex(self.canonical_request_json(workspace_id).as_bytes())
    }

    pub fn request_body(&self, lease: &Lease) -> Value {
        Value::object(vec![
            ("operation_id", Value::str(self.operation_id.clone())),
            ("branch", Value::str(self.branch.clone())),
            (
                "lease",
                Value::object(vec![
                    ("lease_id", Value::str(lease.lease_id.clone())),
                    ("fencing_token", Value::Int(lease.fencing_token)),
                ]),
            ),
            ("operation", self.operation_value()),
        ])
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub lease_id: String,
    pub device_id: String,
    pub fencing_token: i64,
    pub expires_at: i64,
}

impl Lease {
    pub fn parse(value: &Value) -> Result<Lease> {
        Ok(Lease {
            lease_id: required_string(value, "lease_id")?,
            device_id: value.string_field("device_id").unwrap_or_default(),
            fencing_token: required_int(value, "fencing_token")?,
            expires_at: required_int(value, "expires_at")?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Event {
    pub event_id: String,
    pub workspace_id: String,
    pub stream: String,
    pub seq: i64,
    pub device_id: String,
    pub event_type: OpType,
    pub path: String,
    pub from_path: Option<String>,
    pub base_version: i64,
    pub from_base_version: Option<i64>,
    /// P1 联调补充约定：重命名事件提供源路径的新版本，用于登记源路径墓碑。
    pub from_new_version: Option<i64>,
    pub new_version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
    pub timestamp: i64,
    pub raw: Value,
}

impl Event {
    pub fn event_key(&self) -> String {
        format!("{}|{}|{}", self.workspace_id, self.stream, self.seq)
    }
}

pub fn parse_event(value: &Value, expected_workspace: &str) -> Result<Event> {
    let event_type_text = required_string(value, "event_type")?;
    let event_type = OpType::parse(&event_type_text)
        .ok_or_else(|| SyncError::Protocol(format!("未知事件类型 {event_type_text}")))?;
    let workspace_id = value
        .string_field("workspace_id")
        .unwrap_or_else(|| expected_workspace.to_string());
    if workspace_id != expected_workspace {
        return Err(SyncError::Protocol(format!(
            "事件工作区 {workspace_id} 与 {expected_workspace} 不符"
        )));
    }
    let deleted = value
        .bool_field("deleted")
        .unwrap_or(event_type == OpType::Deleted);
    if deleted && event_type != OpType::Deleted {
        return Err(SyncError::Protocol(
            "deleted=true 但事件类型不是 file.deleted".to_string(),
        ));
    }
    let sha256 = match value.get("sha256") {
        Some(Value::Null) | None => None,
        Some(Value::Str(sha)) => Some(sha.clone()),
        _ => return Err(SyncError::Protocol("sha256 不是字符串".to_string())),
    };
    if !deleted && sha256.as_deref().map(|s| s.len()).unwrap_or(0) != 64 {
        return Err(SyncError::Protocol(
            "非删除事件缺少 64 字符 sha256".to_string(),
        ));
    }
    let path = required_string(value, "path")?;
    let from_path = value.string_field("from_path");
    let from_base_version = value.int_field("from_base_version");
    let from_new_version = value
        .int_field("from_new_version")
        .or_else(|| from_base_version.map(|version| version + 1));
    if event_type == OpType::Renamed {
        if from_path.is_none() {
            return Err(SyncError::Protocol("重命名事件缺少 from_path".to_string()));
        }
        if from_path.as_deref() == Some(path.as_str()) {
            return Err(SyncError::Protocol(
                "重命名事件的源路径与目标路径相同".to_string(),
            ));
        }
        if from_new_version.is_none() {
            return Err(SyncError::Protocol(
                "重命名事件缺少 from_new_version".to_string(),
            ));
        }
    }
    Ok(Event {
        event_id: required_string(value, "event_id")?,
        workspace_id,
        stream: value
            .string_field("stream")
            .unwrap_or_else(|| "files".to_string()),
        seq: required_int(value, "seq")?,
        device_id: value.string_field("device_id").unwrap_or_default(),
        event_type,
        path,
        from_path,
        base_version: required_int(value, "base_version")?,
        from_base_version,
        from_new_version,
        new_version: required_int(value, "new_version")?,
        sha256,
        size: value.int_field("size").unwrap_or(0),
        deleted,
        timestamp: value.int_field("timestamp").unwrap_or(0),
        raw: value.clone(),
    })
}

#[derive(Clone, Debug)]
pub struct Receipt {
    pub operation_id: String,
    pub request_digest: String,
    pub workspace_id: String,
    pub device_id: String,
    pub branch: String,
    pub stream: String,
    pub seq: i64,
    pub event_id: String,
    pub path: String,
    pub base_version: i64,
    pub new_version: i64,
    pub from_path: Option<String>,
    pub from_new_version: Option<i64>,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
    pub raw: Value,
}

pub fn parse_receipt(value: &Value) -> Result<Receipt> {
    let result = value
        .get("result")
        .ok_or_else(|| SyncError::Protocol("回执缺少 result".to_string()))?;
    let deleted = result.bool_field("deleted").unwrap_or(false);
    let sha256 = match result.get("sha256") {
        Some(Value::Null) | None => None,
        Some(Value::Str(sha)) => Some(sha.clone()),
        _ => return Err(SyncError::Protocol("回执 sha256 不是字符串".to_string())),
    };
    Ok(Receipt {
        operation_id: required_string(value, "operation_id")?,
        request_digest: required_string(value, "request_digest")?,
        workspace_id: required_string(value, "workspace_id")?,
        device_id: value.string_field("device_id").unwrap_or_default(),
        branch: value.string_field("branch").unwrap_or_default(),
        stream: value
            .string_field("stream")
            .unwrap_or_else(|| "files".to_string()),
        seq: required_int(value, "seq")?,
        event_id: value.string_field("event_id").unwrap_or_default(),
        path: required_string(result, "path")?,
        base_version: required_int(result, "base_version")?,
        new_version: required_int(result, "new_version")?,
        from_path: result.string_field("from_path"),
        from_new_version: result.int_field("from_new_version"),
        sha256,
        size: result.int_field("size").unwrap_or(0),
        deleted,
        raw: value.clone(),
    })
}

/// `POST /files/operations` 的 2xx 响应。
pub fn parse_submit_response(value: &Value) -> Result<(bool, Receipt)> {
    let replayed = value.bool_field("replayed").unwrap_or(false);
    let receipt_value = value
        .get("receipt")
        .ok_or_else(|| SyncError::Protocol("提交响应缺少 receipt".to_string()))?;
    let receipt = parse_receipt(receipt_value)?;
    Ok((replayed, receipt))
}

pub fn server_error(status: u16, value: &Value) -> SyncError {
    let error = value.get("error");
    let code = error
        .and_then(|e| e.string_field("code"))
        .unwrap_or_else(|| format!("http_{status}"));
    let message = error
        .and_then(|e| e.string_field("message"))
        .unwrap_or_else(|| format!("HTTP {status}"));
    let retryable = error
        .and_then(|e| e.bool_field("retryable"))
        .unwrap_or(false);
    let details = error
        .and_then(|e| e.get("details"))
        .cloned()
        .unwrap_or(Value::Null);
    SyncError::Server {
        status,
        code,
        message,
        retryable,
        details,
    }
}

pub fn error_code(error: &SyncError) -> Option<&str> {
    match error {
        SyncError::Server { code, .. } => Some(code.as_str()),
        _ => None,
    }
}

pub fn error_details(error: &SyncError) -> Option<&Value> {
    match error {
        SyncError::Server { details, .. } => Some(details),
        _ => None,
    }
}

fn required_string(value: &Value, key: &str) -> Result<String> {
    value
        .string_field(key)
        .ok_or_else(|| SyncError::Protocol(format!("缺少字符串字段 {key}")))
}

fn required_int(value: &Value, key: &str) -> Result<i64> {
    value
        .int_field(key)
        .ok_or_else(|| SyncError::Protocol(format!("缺少整数字段 {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn op1() -> Operation {
        Operation {
            operation_id: "op-1".to_string(),
            device_id: "device_A".to_string(),
            branch: "main".to_string(),
            op_type: OpType::Updated,
            path: "p".to_string(),
            from_path: None,
            from_base_version: None,
            base_version: 7,
            sha256: Some(
                "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263".to_string(),
            ),
            size: 39,
        }
    }

    #[test]
    fn op1_digest_matches_protocol_fixture() {
        assert_eq!(
            op1().canonical_request_json("workspace_W"),
            r#"{"branch":"main","device_id":"device_A","operation":{"base_version":7,"path":"p","sha256":"0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263","size":39,"type":"file.updated"},"operation_id":"op-1","workspace_id":"workspace_W"}"#
        );
        assert_eq!(
            op1().request_digest("workspace_W"),
            "221e52ff77c6279f1050f1e26b0642f387370c244e3086eb664d4b278c7ebd59"
        );
    }

    #[test]
    fn deleted_digest_matches_protocol_fixture() {
        let op = Operation {
            operation_id: "op-9".to_string(),
            device_id: "device_A".to_string(),
            branch: "main".to_string(),
            op_type: OpType::Deleted,
            path: "q".to_string(),
            from_path: None,
            from_base_version: None,
            base_version: 3,
            sha256: None,
            size: 0,
        };
        assert_eq!(
            op.request_digest("workspace_W"),
            "eea598ae22c6576b9fc29291cbde59b0b757975e6067dd724b5481741ff0a447"
        );
    }
}
