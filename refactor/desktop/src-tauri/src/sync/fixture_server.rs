//! 协议样例服务：按 `refactor/docs/protocol-draft/` 的固定夹具实现 P1 文件接口。
//!
//! 该服务只用于本机自测与桌面黑盒驱动，不是生产服务。它覆盖：
//! 对象上传/下载、文件操作与回执、幂等重放、租约、事件拉取、ACK 与 410 快照入口。
//! 时间按夹具固定为 t0，租约不做实际过期判断；真实租约由 B1 服务验证。

use crate::handoff::{
    handoff_request_digest, FixedSnapshot, Inventory, ManifestEntry, ACTION_ACQUIRE,
    ACTION_BEGIN, ACTION_COMMIT_SNAPSHOT, ACTION_INVENTORY, ACTION_RECONCILE, ACTION_RELEASE,
    ACTION_VERIFY, STATE_ACTIVE, STATE_LEASE_RELEASED, STATE_QUIESCING, STATE_RECONCILING,
    STATE_SNAPSHOT_COMMITTED, STATE_SYNCING, STATE_TARGET_ACQUIRED,
};
use crate::json::Value;
use crate::protocol::{OpType, Operation};
use crate::sha256::sha256_hex;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub mod fixture {
    pub const WORKSPACE: &str = "workspace_W";
    pub const BRANCH: &str = "main";
    pub const DEVICE_A: &str = "device_A";
    pub const DEVICE_B: &str = "device_B";
    pub const HEAD_SEQ: i64 = 40;
    pub const T0: i64 = 1_795_350_000;
    pub const V7: &str = "B0 fixture: path p version 7\n";
    pub const V8: &str = "B0 fixture: path p version 8 from op-1\n";
    pub const ALT: &str = "B0 fixture: path p alt bytes under op-1\n";
    pub const V9: &str = "B0 fixture: path p version 9 from op-2\n";
    pub const V10: &str = "B0 fixture: path p version 10 from op-3\n";
    pub const STALE: &str = "B0 fixture: path p stale edit from A\n";
    pub const Q3: &str = "B0 fixture: path q version 3 recreated\n";
}

#[derive(Clone, Debug)]
pub struct FixtureOptions {
    pub host: String,
    pub port: u16,
    pub initial_lease_device: Option<String>,
    pub b_initial_ack: i64,
}

impl Default for FixtureOptions {
    fn default() -> Self {
        FixtureOptions {
            host: "127.0.0.1".to_string(),
            port: 0,
            initial_lease_device: Some(fixture::DEVICE_A.to_string()),
            b_initial_ack: fixture::HEAD_SEQ,
        }
    }
}

#[derive(Clone, Debug)]
pub struct FixturePath {
    pub version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
}

#[derive(Clone, Debug)]
pub struct FixtureLease {
    pub lease_id: String,
    pub device_id: String,
    pub fencing_token: i64,
    pub expires_at: i64,
}

#[derive(Clone, Debug)]
pub struct FixtureReceipt {
    pub request_digest: String,
    pub value: Value,
}

/// P2 会话事件样例。`request` 是去重用的协议字段，`event` 含服务端分配的
/// `seq` 与来源设备；不保存任何环境值或原始事件。
#[derive(Clone, Debug)]
pub struct FixtureConversationEvent {
    pub device_id: String,
    pub request_digest: String,
    pub request: Value,
    pub event: Value,
}

#[derive(Clone, Debug)]
pub struct FixtureConversationDeletion {
    pub deletion_id: String,
    pub thread_id: String,
    pub seq: i64,
    pub summary_sha256: String,
    pub target_thread_id: String,
    pub target_item_id: String,
    pub request_digest: String,
    pub response: Value,
    pub acks: BTreeMap<String, Value>,
}

/// P3 交接记录样例：状态机、幂等操作与固定检查点。
#[derive(Clone, Debug)]
pub struct FixtureHandoff {
    pub handoff_id: String,
    pub source_device_id: String,
    pub target_device_id: String,
    pub branch: String,
    pub base_commit: String,
    pub state: String,
    pub fencing_token: i64,
    pub execution_allowed: bool,
    pub inventory: Value,
    pub inventory_sha256: String,
    pub snapshot_id: Option<String>,
    pub file_cursor: Option<i64>,
    pub manifest_sha256: Option<String>,
    /// `operation_id -> (规范化请求摘要, 原始回执)`。
    pub operations: BTreeMap<String, (String, Value)>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug)]
pub struct FixtureSnapshotEntry {
    pub path: String,
    pub version: i64,
    pub sha256: Option<String>,
    pub size: i64,
    pub deleted: bool,
}

#[derive(Clone, Debug)]
pub struct FixtureSnapshot {
    pub snapshot_id: String,
    pub snapshot_seq: i64,
    pub entries: Vec<FixtureSnapshotEntry>,
}

#[derive(Debug)]
pub struct FixtureState {
    pub workspace_id: String,
    pub branch: String,
    pub head_seq: i64,
    pub paths: BTreeMap<String, FixturePath>,
    pub objects: BTreeMap<String, Vec<u8>>,
    pub events: Vec<Value>,
    pub receipts: BTreeMap<String, FixtureReceipt>,
    pub acks: BTreeMap<String, i64>,
    pub lease: Option<FixtureLease>,
    pub next_fencing: i64,
    pub expire_history_after: Option<i64>,
    pub drop_commit_responses: usize,
    pub drop_ack_responses: usize,
    pub snapshots: BTreeMap<String, FixtureSnapshot>,
    pub request_log: Vec<String>,
    pub now: i64,
    /// P2：线程头序号。
    pub conversation_heads: BTreeMap<String, i64>,
    /// P2：按线程保存的事件，已按 seq 升序。
    pub conversation_events: BTreeMap<String, Vec<FixtureConversationEvent>>,
    /// P2：`device|thread|source_event_id` -> (请求摘要, 原始回执)。
    pub conversation_receipts: BTreeMap<String, (String, Value)>,
    /// P2：`thread|deletion_id` -> 删除登记。
    pub conversation_deletions: BTreeMap<String, FixtureConversationDeletion>,
    /// P2：`thread_id` -> 当前墓碑。
    pub conversation_tombstones: BTreeMap<String, FixtureConversationDeletion>,
    /// 接下来 N 次会话事件响应在提交后丢弃（可复现回执丢失）。
    pub conversation_drop_responses: usize,
    /// 接下来 N 次会话事件请求在提交前丢弃（可复现确认未投递）。
    pub conversation_drop_before_commit: usize,
    /// P3：`handoff_id -> 交接记录`。
    pub handoffs: BTreeMap<String, FixtureHandoff>,
    /// 接下来 N 次交接响应在提交后丢弃（可复现回执丢失与同 ID 重试）。
    pub handoff_drop_responses: usize,
    /// 接下来 N 次交接记录查询连接被丢弃（可复现查询也断线）。
    pub handoff_drop_queries: usize,
}

impl FixtureState {
    fn new(options: &FixtureOptions) -> FixtureState {
        let mut paths = BTreeMap::new();
        paths.insert(
            "p".to_string(),
            FixturePath {
                version: 7,
                sha256: Some(sha256_hex(fixture::V7.as_bytes())),
                size: fixture::V7.len() as i64,
                deleted: false,
            },
        );
        paths.insert(
            "q".to_string(),
            FixturePath {
                version: 2,
                sha256: None,
                size: 0,
                deleted: true,
            },
        );
        let mut objects = BTreeMap::new();
        objects.insert(
            sha256_hex(fixture::V7.as_bytes()),
            fixture::V7.as_bytes().to_vec(),
        );
        let mut acks = BTreeMap::new();
        acks.insert(fixture::DEVICE_B.to_string(), options.b_initial_ack);

        let mut next_fencing = 17;
        let lease = options.initial_lease_device.as_ref().map(|device| {
            let token = next_fencing;
            next_fencing += 1;
            FixtureLease {
                lease_id: lease_id_for(device, token),
                device_id: device.clone(),
                fencing_token: token,
                expires_at: fixture::T0 + 30,
            }
        });
        FixtureState {
            workspace_id: fixture::WORKSPACE.to_string(),
            branch: fixture::BRANCH.to_string(),
            head_seq: fixture::HEAD_SEQ,
            paths,
            objects,
            events: Vec::new(),
            receipts: BTreeMap::new(),
            acks,
            lease,
            next_fencing,
            expire_history_after: None,
            drop_commit_responses: 0,
            drop_ack_responses: 0,
            snapshots: BTreeMap::new(),
            request_log: Vec::new(),
            now: fixture::T0,
            conversation_heads: BTreeMap::new(),
            conversation_events: BTreeMap::new(),
            conversation_receipts: BTreeMap::new(),
            conversation_deletions: BTreeMap::new(),
            conversation_tombstones: BTreeMap::new(),
            conversation_drop_responses: 0,
            conversation_drop_before_commit: 0,
            handoffs: BTreeMap::new(),
            handoff_drop_responses: 0,
            handoff_drop_queries: 0,
        }
    }

    fn snapshot_current(&mut self, snapshot_id: String) -> FixtureSnapshot {
        let entries = self
            .paths
            .iter()
            .map(|(path, state)| FixtureSnapshotEntry {
                path: path.clone(),
                version: state.version,
                sha256: state.sha256.clone(),
                size: state.size,
                deleted: state.deleted,
            })
            .collect();
        let snapshot = FixtureSnapshot {
            snapshot_id: snapshot_id.clone(),
            snapshot_seq: self.head_seq,
            entries,
        };
        self.snapshots.insert(snapshot_id, snapshot.clone());
        snapshot
    }
}

fn lease_id_for(device: &str, token: i64) -> String {
    let short = device
        .strip_prefix("device_")
        .unwrap_or(device)
        .chars()
        .next()
        .unwrap_or('X')
        .to_ascii_uppercase();
    format!("lease-{short}-{token}")
}

pub struct FixtureServer {
    pub base_url: String,
    state: Arc<Mutex<FixtureState>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FixtureServer {
    pub fn start(options: FixtureOptions) -> std::io::Result<FixtureServer> {
        let listener = TcpListener::bind((options.host.as_str(), options.port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let state = Arc::new(Mutex::new(FixtureState::new(&options)));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_state = Arc::clone(&state);
        let thread_stop = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        if let Err(error) = handle_connection(stream, &thread_state) {
                            let mut state = thread_state.lock().unwrap();
                            state.request_log.push(format!("connection_error: {error}"));
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => {
                        let mut state = thread_state.lock().unwrap();
                        state.request_log.push(format!("accept_error: {error}"));
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
        });
        Ok(FixtureServer {
            base_url: format!("http://{}:{}", address.ip(), address.port()),
            state,
            stop,
            handle: Some(handle),
        })
    }

    pub fn state(&self) -> &Arc<Mutex<FixtureState>> {
        &self.state
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let address = self
            .base_url
            .strip_prefix("http://")
            .unwrap_or(&self.base_url);
        if let Ok(mut stream) = TcpStream::connect(address) {
            let _ = stream.write_all(b"GET /__fixture/state HTTP/1.1\r\n\r\n");
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }

    pub fn seed_commit(
        &self,
        operation_id: &str,
        device_id: &str,
        op_type: OpType,
        path: &str,
        base_version: i64,
        bytes: Option<&[u8]>,
        from_path: Option<&str>,
        from_base_version: Option<i64>,
    ) -> std::result::Result<i64, String> {
        let mut state = self.state.lock().unwrap();
        let sha256 = bytes.map(sha256_hex);
        if let (Some(sha), Some(bytes)) = (&sha256, bytes) {
            state.objects.insert(sha.clone(), bytes.to_vec());
        }
        let operation = Operation {
            operation_id: operation_id.to_string(),
            device_id: device_id.to_string(),
            branch: state.branch.clone(),
            op_type,
            path: path.to_string(),
            from_path: from_path.map(|s| s.to_string()),
            from_base_version,
            base_version,
            sha256,
            size: bytes.map(|b| b.len() as i64).unwrap_or(0),
        };
        let receipt = commit_operation(&mut state, &operation)
            .map_err(|error| format!("{}: {}", error.code, error.message))?;
        Ok(receipt
            .get("seq")
            .and_then(|value| value.as_i64())
            .unwrap_or(0))
    }

    pub fn create_snapshot_now(&self, snapshot_id: &str) -> i64 {
        let mut state = self.state.lock().unwrap();
        let snapshot = state.snapshot_current(snapshot_id.to_string());
        snapshot.snapshot_seq
    }

    pub fn set_history_expired_after(&self, value: Option<i64>) {
        let mut state = self.state.lock().unwrap();
        state.expire_history_after = value;
    }

    /// 让接下来 N 次提交响应被连接重置丢弃；服务端仍按幂等规则提交或重放。
    pub fn set_drop_commit_responses(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.drop_commit_responses = count;
    }

    /// 让接下来 N 次 ACK 已写入服务端状态但响应被连接重置丢弃。
    pub fn set_drop_ack_responses(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.drop_ack_responses = count;
    }

    pub fn set_lease(&self, device_id: &str, token: i64) {
        let mut state = self.state.lock().unwrap();
        state.lease = Some(FixtureLease {
            lease_id: lease_id_for(device_id, token),
            device_id: device_id.to_string(),
            fencing_token: token,
            expires_at: state.now + 30,
        });
        state.next_fencing = token + 1;
    }

    pub fn clear_lease(&self) {
        let mut state = self.state.lock().unwrap();
        state.lease = None;
    }

    /// 直接以指定设备身份写入一条会话事件，返回服务端分配的线程序号。
    #[allow(clippy::too_many_arguments)]
    pub fn seed_conversation_event(
        &self,
        device_id: &str,
        thread_id: &str,
        source_event_id: &str,
        turn_id: &str,
        item_id: &str,
        kind: &str,
        role: &str,
        content: &str,
        status: &str,
        timestamp: i64,
    ) -> std::result::Result<i64, String> {
        let mut state = self.state.lock().unwrap();
        let workspace_id = state.workspace_id.clone();
        let request = Value::object(vec![
            ("workspace_id", Value::str(workspace_id)),
            ("thread_id", Value::str(thread_id)),
            ("source_event_id", Value::str(source_event_id)),
            ("turn_id", Value::str(turn_id)),
            ("item_id", Value::str(item_id)),
            ("kind", Value::str(kind)),
            ("role", Value::str(role)),
            ("content", Value::str(content)),
            ("status", Value::str(status)),
            ("timestamp", Value::Int(timestamp)),
        ]);
        let response = commit_conversation_event(&mut state, device_id, &request)
            .map_err(|error| format!("{}: {}", error.code, error.message))?;
        Ok(response
            .get("receipt")
            .and_then(|receipt| receipt.int_field("seq"))
            .or_else(|| response.int_field("seq"))
            .unwrap_or(0))
    }

    /// 直接登记删除墓碑，模拟另一台设备完成的摘要转入与删除。
    #[allow(clippy::too_many_arguments)]
    pub fn seed_conversation_deletion(
        &self,
        device_id: &str,
        thread_id: &str,
        deletion_id: &str,
        summary_sha256: &str,
        target_thread_id: &str,
        target_item_id: &str,
    ) -> std::result::Result<i64, String> {
        let mut state = self.state.lock().unwrap();
        let workspace_id = state.workspace_id.clone();
        let request = Value::object(vec![
            ("workspace_id", Value::str(workspace_id)),
            ("deletion_id", Value::str(deletion_id)),
            ("summary_sha256", Value::str(summary_sha256)),
            ("target_thread_id", Value::str(target_thread_id)),
            ("target_item_id", Value::str(target_item_id)),
        ]);
        let response = commit_conversation_deletion(&mut state, device_id, thread_id, &request)
            .map_err(|error| format!("{}: {}", error.code, error.message))?;
        Ok(response
            .get("tombstone")
            .and_then(|tombstone| tombstone.int_field("seq"))
            .or_else(|| response.int_field("seq"))
            .unwrap_or(0))
    }

    pub fn set_drop_conversation_responses(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.conversation_drop_responses = count;
    }

    pub fn set_drop_conversation_before_commit(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.conversation_drop_before_commit = count;
    }

    /// 让接下来 N 次交接响应在状态推进后丢失；服务端仍保留幂等回执。
    pub fn set_drop_handoff_responses(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.handoff_drop_responses = count;
    }

    /// 让接下来 N 次交接记录查询连接被重置。
    pub fn set_drop_handoff_queries(&self, count: usize) {
        let mut state = self.state.lock().unwrap();
        state.handoff_drop_queries = count;
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct ApiError {
    status: u16,
    code: &'static str,
    message: String,
    retryable: bool,
    details: Value,
}

impl ApiError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            code,
            message: message.into(),
            retryable: false,
            details: Value::Null,
        }
    }

    fn with_details(mut self, details: Value) -> ApiError {
        self.details = details;
        self
    }
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

fn json_response(status: u16, value: &Value) -> Response {
    Response {
        status,
        content_type: "application/json",
        body: value.serialize().into_bytes(),
    }
}

fn error_response(workspace: &str, error: ApiError) -> Response {
    json_response(
        error.status,
        &Value::object(vec![(
            "error",
            Value::object(vec![
                ("code", Value::str(error.code)),
                ("message", Value::str(error.message)),
                ("retryable", Value::Bool(error.retryable)),
                ("workspace_id", Value::str(workspace)),
                ("details", error.details),
            ]),
        )]),
    )
}

struct HttpRequest {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn handle_connection(
    mut stream: TcpStream,
    state: &Arc<Mutex<FixtureState>>,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end;
    loop {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > 8 * 1024 * 1024 {
            return Ok(());
        }
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            header_end = position;
            break;
        }
    }
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("").to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < content_length {
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    let request = HttpRequest {
        method,
        target,
        headers,
        body,
    };

    let (response, log_line) = {
        let mut guard = state.lock().unwrap();
        let result = route(&mut guard, &request);
        match result {
            RouteResult::Response(response) => {
                let log = format!(
                    "{} {} -> {}",
                    request.method, request.target, response.status
                );
                (Some(response), log)
            }
            RouteResult::DropConnection => (
                None,
                format!("{} {} -> dropped", request.method, request.target),
            ),
        }
    };
    {
        let mut guard = state.lock().unwrap();
        guard.request_log.push(log_line);
    }
    if let Some(response) = response {
        write_response(&mut stream, &response)?;
        // 发送 FIN 而不是直接丢弃连接，降低 Windows 上客户端收到 10054 的概率。
        let _ = stream.shutdown(std::net::Shutdown::Write);
    }
    Ok(())
}

enum RouteResult {
    Response(Response),
    DropConnection,
}

fn route(state: &mut FixtureState, request: &HttpRequest) -> RouteResult {
    let (path, query) = split_target(&request.target);
    let segments = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    let workspace = state.workspace_id.clone();
    if request.method == "GET" && segments == ["__fixture", "state"] {
        return RouteResult::Response(json_response(200, &fixture_state_json(state)));
    }
    if segments.starts_with(&["api", "v1", "conversations"]) {
        return route_conversations(state, request, &segments[3..], &query);
    }
    if segments.len() >= 4
        && segments[0] == "api"
        && segments[1] == "v1"
        && segments[2] == "workspaces"
    {
        let requested_workspace = percent_decode(segments[3]);
        if requested_workspace != state.workspace_id {
            return RouteResult::Response(error_response(
                &workspace,
                ApiError::new(404, "workspace_not_found", "未知工作区"),
            ));
        }
        match (request.method.as_str(), &segments[4..]) {
            ("GET", ["manifest"]) => match manifest_response(state, &query) {
                Ok(value) => RouteResult::Response(json_response(200, &value)),
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            ("PUT", ["objects", sha]) => {
                let sha = percent_decode(sha);
                if sha256_hex(&request.body) != sha {
                    return RouteResult::Response(error_response(
                        &workspace,
                        ApiError::new(400, "object_hash_mismatch", "上传正文哈希与路径不符"),
                    ));
                }
                let existed = state.objects.contains_key(&sha);
                state.objects.insert(sha.clone(), request.body.clone());
                RouteResult::Response(json_response(
                    if existed { 200 } else { 201 },
                    &Value::object(vec![
                        ("sha256", Value::str(sha.clone())),
                        ("size", Value::Int(request.body.len() as i64)),
                        (
                            "status",
                            Value::str(if existed { "existing" } else { "created" }),
                        ),
                        ("durable", Value::Bool(true)),
                    ]),
                ))
            }
            ("GET", ["objects", sha]) => {
                let sha = percent_decode(sha);
                match state.objects.get(&sha) {
                    Some(bytes) => RouteResult::Response(Response {
                        status: 200,
                        content_type: "application/octet-stream",
                        body: bytes.clone(),
                    }),
                    None => RouteResult::Response(error_response(
                        &workspace,
                        ApiError::new(404, "object_not_found", "对象不存在"),
                    )),
                }
            }
            ("POST", ["files", "operations"]) => {
                let device = match authenticate(request) {
                    Some(device) => device,
                    None => {
                        return RouteResult::Response(error_response(
                            &workspace,
                            ApiError::new(401, "unauthorized", "缺少设备令牌"),
                        ))
                    }
                };
                match submit_operation(state, request, &device) {
                    Ok((replayed, receipt)) => {
                        if state.drop_commit_responses > 0 {
                            state.drop_commit_responses -= 1;
                            return RouteResult::DropConnection;
                        }
                        let operation_id = receipt.string_field("operation_id").unwrap_or_default();
                        RouteResult::Response(json_response(
                            200,
                            &Value::object(vec![
                                ("operation_id", Value::str(operation_id)),
                                ("replayed", Value::Bool(replayed)),
                                ("receipt", receipt),
                            ]),
                        ))
                    }
                    Err(error) => RouteResult::Response(error_response(&workspace, error)),
                }
            }
            ("GET", ["operations", operation_id]) => {
                let operation_id = percent_decode(operation_id);
                match state.receipts.get(&operation_id) {
                    Some(receipt) => RouteResult::Response(json_response(200, &receipt.value)),
                    None => RouteResult::Response(error_response(
                        &workspace,
                        ApiError::new(404, "receipt_not_found", "回执不存在"),
                    )),
                }
            }
            ("GET", ["events"]) => match events_response(state, &query) {
                Ok(value) => RouteResult::Response(json_response(200, &value)),
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            ("POST", ["ack"]) => {
                let device = match authenticate(request) {
                    Some(device) => device,
                    None => {
                        return RouteResult::Response(error_response(
                            &workspace,
                            ApiError::new(401, "unauthorized", "缺少设备令牌"),
                        ))
                    }
                };
                match ack_response(state, request, &device) {
                    Ok(value) => {
                        if state.drop_ack_responses > 0 {
                            state.drop_ack_responses -= 1;
                            return RouteResult::DropConnection;
                        }
                        RouteResult::Response(json_response(200, &value))
                    }
                    Err(error) => RouteResult::Response(error_response(&workspace, error)),
                }
            }
            ("POST", ["handoff"]) => match submit_handoff(state, request) {
                Ok((value, drop_response)) => {
                    if drop_response {
                        RouteResult::DropConnection
                    } else {
                        RouteResult::Response(json_response(200, &value))
                    }
                }
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            ("GET", ["handoff", handoff_id]) => {
                if authenticate(request).is_none() {
                    return RouteResult::Response(error_response(
                        &workspace,
                        ApiError::new(401, "unauthorized", "缺少设备令牌"),
                    ));
                }
                if state.handoff_drop_queries > 0 {
                    state.handoff_drop_queries -= 1;
                    return RouteResult::DropConnection;
                }
                let handoff_id = percent_decode(handoff_id);
                match state.handoffs.get(&handoff_id) {
                    Some(handoff) => RouteResult::Response(json_response(
                        200,
                        &handoff_record_json(handoff),
                    )),
                    None => RouteResult::Response(error_response(
                        &workspace,
                        ApiError::new(404, "handoff_not_found", "交接记录不存在"),
                    )),
                }
            }
            ("POST", ["lease", "acquire"]) => match lease_acquire(state, request) {
                Ok(value) => RouteResult::Response(json_response(200, &value)),
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            ("POST", ["lease", "renew"]) => match lease_renew(state, request) {
                Ok(value) => RouteResult::Response(json_response(200, &value)),
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            ("POST", ["lease", "release"]) => match lease_release(state, request) {
                Ok(value) => RouteResult::Response(json_response(200, &value)),
                Err(error) => RouteResult::Response(error_response(&workspace, error)),
            },
            _ => RouteResult::Response(error_response(
                &workspace,
                ApiError::new(404, "not_found", "未知接口"),
            )),
        }
    } else {
        RouteResult::Response(error_response(
            &workspace,
            ApiError::new(404, "not_found", "未知路径"),
        ))
    }
}

// ----------------------------------------------------------------------
// P2 会话端点
// ----------------------------------------------------------------------

fn route_conversations(
    state: &mut FixtureState,
    request: &HttpRequest,
    rest: &[&str],
    query: &BTreeMap<String, String>,
) -> RouteResult {
    let workspace = state.workspace_id.clone();
    let Some(device) = authenticate(request) else {
        return RouteResult::Response(error_response(
            &workspace,
            ApiError::new(401, "unauthorized", "缺少设备令牌"),
        ));
    };
    if let Some(requested) = query.get("workspace_id") {
        if requested != &state.workspace_id {
            return RouteResult::Response(error_response(
                &workspace,
                ApiError::new(404, "workspace_not_found", "未知工作区"),
            ));
        }
    }
    let result: std::result::Result<Value, ApiError> = match (request.method.as_str(), rest.len()) {
        ("GET", 0) => Ok(conversation_list_json(state)),
        ("POST", 1) if rest[0] == "events" => {
            let body = match parse_request_body(request) {
                Ok(body) => body,
                Err(error) => {
                    return RouteResult::Response(error_response(&workspace, error))
                }
            };
            if state.conversation_drop_before_commit > 0 {
                state.conversation_drop_before_commit -= 1;
                return RouteResult::DropConnection;
            }
            let response = match commit_conversation_event(state, &device, &body) {
                Ok(response) => response,
                Err(error) => {
                    return RouteResult::Response(error_response(&workspace, error))
                }
            };
            if state.conversation_drop_responses > 0 {
                state.conversation_drop_responses -= 1;
                return RouteResult::DropConnection;
            }
            Ok(response)
        }
        ("GET", 1) => {
            let thread_id = percent_decode(rest[0]);
            conversation_detail_json(state, &thread_id)
        }
        ("GET", 2) if rest[1] == "events" => {
            let thread_id = percent_decode(rest[0]);
            conversation_events_json(state, &thread_id, query)
        }
        ("POST", 2) if rest[1] == "deletions" => {
            let thread_id = percent_decode(rest[0]);
            let body = match parse_request_body(request) {
                Ok(body) => body,
                Err(error) => {
                    return RouteResult::Response(error_response(&workspace, error))
                }
            };
            commit_conversation_deletion(state, &device, &thread_id, &body)
        }
        ("GET", 3) if rest[1] == "deletions" => {
            let thread_id = percent_decode(rest[0]);
            let deletion_id = percent_decode(rest[2]);
            deletion_progress_json(state, &thread_id, &deletion_id)
        }
        ("POST", 4) if rest[1] == "deletions" && rest[3] == "ack" => {
            let thread_id = percent_decode(rest[0]);
            let deletion_id = percent_decode(rest[2]);
            let body = match parse_request_body(request) {
                Ok(body) => body,
                Err(error) => {
                    return RouteResult::Response(error_response(&workspace, error))
                }
            };
            ack_conversation_deletion(state, &device, &thread_id, &deletion_id, &body)
        }
        _ => Err(ApiError::new(404, "not_found", "未知会话接口")),
    };
    match result {
        Ok(value) => RouteResult::Response(json_response(200, &value)),
        Err(error) => RouteResult::Response(error_response(&workspace, error)),
    }
}

// ----------------------------------------------------------------------
// P3 交接端点
// ----------------------------------------------------------------------

fn empty_inventory_value() -> Value {
    Value::object(vec![
        ("tasks", Value::Array(Vec::new())),
        ("threads", Value::Array(Vec::new())),
        ("ide_occupancies", Value::Array(Vec::new())),
        ("blockers", Value::Array(Vec::new())),
    ])
}

fn handoff_receipt_json(record: &FixtureHandoff, operation_id: &str) -> Value {
    let blockers = record
        .inventory
        .get("blockers")
        .cloned()
        .unwrap_or_else(|| Value::Array(Vec::new()));
    Value::object(vec![
        ("handoff_id", Value::str(record.handoff_id.clone())),
        ("operation_id", Value::str(operation_id)),
        ("state", Value::str(record.state.clone())),
        (
            "source_device_id",
            Value::str(record.source_device_id.clone()),
        ),
        (
            "target_device_id",
            Value::str(record.target_device_id.clone()),
        ),
        ("fencing_token", Value::Int(record.fencing_token)),
        (
            "execution_allowed",
            Value::Bool(record.execution_allowed),
        ),
        ("blockers", blockers),
        ("replayed", Value::Bool(false)),
        (
            "snapshot_id",
            option_string(&record.snapshot_id),
        ),
        (
            "file_cursor",
            record
                .file_cursor
                .map(Value::Int)
                .unwrap_or(Value::Null),
        ),
        (
            "manifest_sha256",
            option_string(&record.manifest_sha256),
        ),
        (
            "inventory_sha256",
            Value::str(record.inventory_sha256.clone()),
        ),
    ])
}

fn handoff_record_json(record: &FixtureHandoff) -> Value {
    Value::object(vec![
        ("handoff_id", Value::str(record.handoff_id.clone())),
        (
            "source_device_id",
            Value::str(record.source_device_id.clone()),
        ),
        (
            "target_device_id",
            Value::str(record.target_device_id.clone()),
        ),
        ("branch", Value::str(record.branch.clone())),
        ("base_commit", Value::str(record.base_commit.clone())),
        ("state", Value::str(record.state.clone())),
        ("fencing_token", Value::Int(record.fencing_token)),
        (
            "execution_allowed",
            Value::Bool(record.execution_allowed),
        ),
        ("inventory", record.inventory.clone()),
        (
            "inventory_sha256",
            Value::str(record.inventory_sha256.clone()),
        ),
        (
            "snapshot_id",
            option_string(&record.snapshot_id),
        ),
        (
            "file_cursor",
            record
                .file_cursor
                .map(Value::Int)
                .unwrap_or(Value::Null),
        ),
        (
            "manifest_sha256",
            option_string(&record.manifest_sha256),
        ),
        (
            "operations",
            Value::Array(
                record
                    .operations
                    .iter()
                    .map(|(operation_id, (digest, _))| {
                        Value::object(vec![
                            ("operation_id", Value::str(operation_id.clone())),
                            ("request_digest", Value::str(digest.clone())),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("created_at", Value::Int(record.created_at)),
        ("updated_at", Value::Int(record.updated_at)),
    ])
}

fn option_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}

fn submit_handoff(
    state: &mut FixtureState,
    request: &HttpRequest,
) -> std::result::Result<(Value, bool), ApiError> {
    let device = authenticate(request)
        .ok_or_else(|| ApiError::new(401, "unauthorized", "缺少设备令牌"))?;
    let body = parse_request_body(request)?;
    let handoff_id = required_text(&body, "handoff_id")?;
    let operation_id = required_text(&body, "operation_id")?;
    let action = required_text(&body, "action")?;
    let expected_state = required_text(&body, "expected_state")?;
    let fencing_token = body
        .int_field("fencing_token")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 fencing_token"))?;
    let payload = body
        .get("payload")
        .cloned()
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 payload"))?;
    if payload.as_object().is_none() {
        return Err(ApiError::new(400, "bad_request", "payload 不是对象"));
    }
    let digest = handoff_request_digest(
        &handoff_id,
        &device,
        &action,
        &expected_state,
        fencing_token,
        &payload,
    );

    // 幂等重放：同 ID 同摘要返回原回执，换内容返回 operation_conflict。
    if let Some(record) = state.handoffs.get(&handoff_id) {
        if let Some((stored_digest, response)) = record.operations.get(&operation_id) {
            if stored_digest != &digest {
                return Err(ApiError::new(
                    409,
                    "operation_conflict",
                    "同一 operation_id 的请求内容不同",
                ));
            }
            let mut response = response.clone();
            if let Value::Object(map) = &mut response {
                map.insert("replayed".to_string(), Value::Bool(true));
            }
            let drop_response = state.handoff_drop_responses > 0;
            if drop_response {
                state.handoff_drop_responses -= 1;
            }
            return Ok((response, drop_response));
        }
    }

    let receipt = match action.as_str() {
        ACTION_BEGIN => {
            if state.handoffs.contains_key(&handoff_id) {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "交接记录已存在",
                ));
            }
            if expected_state != STATE_ACTIVE {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "begin 只能从 ACTIVE 开始",
                ));
            }
            let target_device_id = required_text(&payload, "target_device_id")?;
            if target_device_id == device {
                return Err(ApiError::new(
                    400,
                    "bad_request",
                    "目标设备不能与源设备相同",
                ));
            }
            let branch = required_text(&payload, "branch")?;
            if branch != state.branch {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "登记分支与样例服务不符",
                ));
            }
            let base_commit = payload.string_field("base_commit").unwrap_or_default();
            let token = state
                .lease
                .as_ref()
                .filter(|lease| lease.device_id == device)
                .map(|lease| lease.fencing_token)
                .unwrap_or(fencing_token);
            let inventory = empty_inventory_value();
            let inventory_sha256 = Inventory::from_value(&inventory)
                .map(|value| value.sha256())
                .map_err(|error| ApiError::new(400, "bad_request", error.to_string()))?;
            let mut record = FixtureHandoff {
                handoff_id: handoff_id.clone(),
                source_device_id: device.clone(),
                target_device_id,
                branch,
                base_commit,
                state: STATE_QUIESCING.to_string(),
                fencing_token: token,
                execution_allowed: false,
                inventory,
                inventory_sha256,
                snapshot_id: None,
                file_cursor: None,
                manifest_sha256: None,
                operations: BTreeMap::new(),
                created_at: state.now,
                updated_at: state.now,
            };
            let response = handoff_receipt_json(&record, &operation_id);
            record
                .operations
                .insert(operation_id.clone(), (digest.clone(), response.clone()));
            state.handoffs.insert(handoff_id.clone(), record);
            response
        }
        ACTION_INVENTORY
        | ACTION_COMMIT_SNAPSHOT
        | ACTION_RELEASE
        | ACTION_ACQUIRE
        | ACTION_RECONCILE
        | ACTION_VERIFY => {
            let mut record = state.handoffs.remove(&handoff_id).ok_or_else(|| {
                ApiError::new(404, "handoff_not_found", "交接记录不存在")
            })?;
            if expected_state != record.state {
                state.handoffs.insert(handoff_id.clone(), record);
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "expected_state 与当前状态不符",
                ));
            }
            if fencing_token != record.fencing_token {
                state.handoffs.insert(handoff_id.clone(), record);
                return Err(ApiError::new(
                    409,
                    "stale_fencing_token",
                    "租约代次不符",
                ));
            }
            let result = apply_handoff_action(state, &mut record, &device, &action, &payload);
            if let Err(error) = result {
                state.handoffs.insert(handoff_id.clone(), record);
                return Err(error);
            }
            record.updated_at = state.now;
            let response = handoff_receipt_json(&record, &operation_id);
            record
                .operations
                .insert(operation_id.clone(), (digest.clone(), response.clone()));
            state.handoffs.insert(handoff_id.clone(), record);
            response
        }
        other => {
            return Err(ApiError::new(
                400,
                "bad_request",
                format!("未知交接动作 {other}"),
            ))
        }
    };

    let drop_response = state.handoff_drop_responses > 0;
    if drop_response {
        state.handoff_drop_responses -= 1;
    }
    Ok((receipt, drop_response))
}

fn require_source_device(record: &FixtureHandoff, device: &str) -> std::result::Result<(), ApiError> {
    if record.source_device_id != device {
        Err(ApiError::new(
            403,
            "not_source_device",
            "只有源端可以推进该步骤",
        ))
    } else {
        Ok(())
    }
}

fn require_target_device(record: &FixtureHandoff, device: &str) -> std::result::Result<(), ApiError> {
    if record.target_device_id != device {
        Err(ApiError::new(
            403,
            "not_target_device",
            "只有目标设备可以推进该步骤",
        ))
    } else {
        Ok(())
    }
}

fn apply_handoff_action(
    state: &mut FixtureState,
    record: &mut FixtureHandoff,
    device: &str,
    action: &str,
    payload: &Value,
) -> std::result::Result<(), ApiError> {
    match action {
        ACTION_INVENTORY => {
            require_source_device(record, device)?;
            if record.state != STATE_QUIESCING && record.state != STATE_SYNCING {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "当前状态不接受 inventory",
                ));
            }
            let inventory = Inventory::from_value(payload)
                .map_err(|error| ApiError::new(400, "bad_request", error.to_string()))?;
            let canonical = inventory.canonical();
            record.inventory_sha256 = canonical.sha256();
            record.inventory = canonical.to_payload_json();
            record.state = if canonical.has_blockers() {
                STATE_QUIESCING.to_string()
            } else {
                STATE_SYNCING.to_string()
            };
            record.execution_allowed = false;
            Ok(())
        }
        ACTION_COMMIT_SNAPSHOT => {
            require_source_device(record, device)?;
            if record.state != STATE_SYNCING {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "只有 SYNCING 可以提交快照",
                ));
            }
            let snapshot_id = required_text(payload, "snapshot_id")?;
            let file_cursor = payload
                .int_field("file_cursor")
                .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 file_cursor"))?;
            let manifest_sha256 = required_text(payload, "manifest_sha256")?;
            let inventory_sha256 = required_text(payload, "inventory_sha256")?;
            if inventory_sha256 != record.inventory_sha256 {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "清单与冻结时不同",
                ));
            }
            let snapshot = state
                .snapshots
                .get(&snapshot_id)
                .cloned()
                .ok_or_else(|| ApiError::new(410, "snapshot_missing", "固定快照不存在"))?;
            if file_cursor != snapshot.snapshot_seq {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "文件游标与快照序号不符",
                ));
            }
            let fixed = FixedSnapshot {
                workspace_id: state.workspace_id.clone(),
                branch: state.branch.clone(),
                snapshot_id: snapshot.snapshot_id.clone(),
                snapshot_seq: snapshot.snapshot_seq,
                head_seq: state.head_seq,
                entries: snapshot
                    .entries
                    .iter()
                    .map(|entry| ManifestEntry {
                        path: entry.path.clone(),
                        version: entry.version,
                        sha256: entry.sha256.clone(),
                        size: entry.size,
                        deleted: entry.deleted,
                    })
                    .collect(),
            };
            if fixed.sha256() != manifest_sha256 {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "快照清单哈希不符",
                ));
            }
            record.snapshot_id = Some(snapshot_id);
            record.file_cursor = Some(file_cursor);
            record.manifest_sha256 = Some(manifest_sha256);
            record.state = STATE_SNAPSHOT_COMMITTED.to_string();
            record.execution_allowed = false;
            Ok(())
        }
        ACTION_RELEASE => {
            require_source_device(record, device)?;
            if record.state != STATE_SNAPSHOT_COMMITTED {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "只有 SNAPSHOT_COMMITTED 可以交还写权",
                ));
            }
            let inventory_sha256 = required_text(payload, "inventory_sha256")?;
            if inventory_sha256 != record.inventory_sha256 {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "清单与冻结时不同",
                ));
            }
            if state
                .lease
                .as_ref()
                .map(|lease| lease.device_id == record.source_device_id)
                .unwrap_or(false)
            {
                state.lease = None;
            }
            record.state = STATE_LEASE_RELEASED.to_string();
            record.execution_allowed = false;
            Ok(())
        }
        ACTION_ACQUIRE => {
            require_target_device(record, device)?;
            if record.state != STATE_LEASE_RELEASED {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "只有 LEASE_RELEASED 可以取得写权",
                ));
            }
            let token = state.next_fencing;
            state.next_fencing += 1;
            state.lease = Some(FixtureLease {
                lease_id: lease_id_for(device, token),
                device_id: device.to_string(),
                fencing_token: token,
                expires_at: state.now + 30,
            });
            record.fencing_token = token;
            record.state = STATE_TARGET_ACQUIRED.to_string();
            record.execution_allowed = false;
            Ok(())
        }
        ACTION_RECONCILE => {
            require_target_device(record, device)?;
            if record.state != STATE_TARGET_ACQUIRED {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "只有 TARGET_ACQUIRED 可以进入核验",
                ));
            }
            record.state = STATE_RECONCILING.to_string();
            record.execution_allowed = false;
            Ok(())
        }
        ACTION_VERIFY => {
            require_target_device(record, device)?;
            if record.state != STATE_RECONCILING {
                return Err(ApiError::new(
                    409,
                    "handoff_state_conflict",
                    "只有 RECONCILING 可以核验",
                ));
            }
            let snapshot_id = required_text(payload, "snapshot_id")?;
            let file_cursor = payload
                .int_field("file_cursor")
                .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 file_cursor"))?;
            let manifest_sha256 = required_text(payload, "manifest_sha256")?;
            let inventory_sha256 = required_text(payload, "inventory_sha256")?;
            let path_mapping_verified = payload
                .bool_field("path_mapping_verified")
                .unwrap_or(false);
            let threads_verified = payload.bool_field("threads_verified").unwrap_or(false);
            let matches = record.snapshot_id.as_deref() == Some(snapshot_id.as_str())
                && record.file_cursor == Some(file_cursor)
                && record.manifest_sha256.as_deref() == Some(manifest_sha256.as_str())
                && record.inventory_sha256 == inventory_sha256;
            if !matches || !path_mapping_verified || !threads_verified {
                return Err(ApiError::new(
                    409,
                    "target_unverified",
                    "目标端文件、线程或路径映射尚未核验",
                ));
            }
            record.state = STATE_ACTIVE.to_string();
            record.execution_allowed = true;
            Ok(())
        }
        _ => Err(ApiError::new(400, "bad_request", "未知交接动作")),
    }
}

fn parse_request_body(request: &HttpRequest) -> std::result::Result<Value, ApiError> {
    let text = String::from_utf8(request.body.clone())
        .map_err(|_| ApiError::new(400, "bad_request", "请求正文不是 UTF-8"))?;
    Value::parse(&text).map_err(|error| ApiError::new(400, "bad_request", error))
}

fn required_text(value: &Value, key: &str) -> std::result::Result<String, ApiError> {
    value
        .string_field(key)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| ApiError::new(400, "bad_request", format!("缺少 {key}")))
}

fn canonical_conversation_request(
    body: &Value,
    fallback_workspace: &str,
    fallback_timestamp: i64,
) -> std::result::Result<Value, ApiError> {
    let source_event_id = required_text(body, "source_event_id")?;
    let kind = required_text(body, "kind")?;
    if !matches!(
        kind.as_str(),
        "message" | "tool_call" | "tool_result" | "approval" | "turn_status"
    ) {
        return Err(ApiError::new(400, "bad_request", "未知会话事件类型"));
    }
    Ok(Value::object(vec![
        (
            "workspace_id",
            Value::str(
                body.string_field("workspace_id")
                    .unwrap_or_else(|| fallback_workspace.to_string()),
            ),
        ),
        ("thread_id", Value::str(required_text(body, "thread_id")?)),
        ("source_event_id", Value::str(source_event_id)),
        (
            "turn_id",
            Value::str(body.string_field("turn_id").unwrap_or_default()),
        ),
        (
            "item_id",
            Value::str(
                body.string_field("item_id")
                    .unwrap_or_else(|| body.string_field("source_event_id").unwrap_or_default()),
            ),
        ),
        ("kind", Value::str(kind)),
        (
            "role",
            Value::str(body.string_field("role").unwrap_or_default()),
        ),
        (
            "content",
            Value::str(body.string_field("content").unwrap_or_default()),
        ),
        (
            "status",
            Value::str(body.string_field("status").unwrap_or_default()),
        ),
        (
            "timestamp",
            Value::Int(
                body.int_field("timestamp")
                    .unwrap_or(fallback_timestamp),
            ),
        ),
    ]))
}

fn commit_conversation_event(
    state: &mut FixtureState,
    device_id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    let request = canonical_conversation_request(body, &state.workspace_id, state.now)?;
    let workspace = request.string_field("workspace_id").unwrap_or_default();
    if workspace != state.workspace_id {
        return Err(ApiError::new(404, "workspace_not_found", "未知工作区"));
    }
    let thread_id = request.string_field("thread_id").unwrap_or_default();
    let source_event_id = request
        .string_field("source_event_id")
        .unwrap_or_default();
    if state.conversation_tombstones.contains_key(&thread_id) {
        return Err(ApiError::new(410, "conversation_deleted", "会话已删除"));
    }
    let digest = sha256_hex(request.serialize().as_bytes());
    let key = format!("{device_id}|{thread_id}|{source_event_id}");
    if let Some((existing_digest, receipt)) = state.conversation_receipts.get(&key) {
        if existing_digest != &digest {
            return Err(ApiError::new(
                409,
                "source_event_conflict",
                "相同来源事件 ID 的内容不同",
            ));
        }
        return Ok(Value::object(vec![
            ("replayed", Value::Bool(true)),
            ("receipt", receipt.clone()),
        ]));
    }
    let seq = state
        .conversation_heads
        .get(&thread_id)
        .copied()
        .unwrap_or(0)
        + 1;
    let mut fields = request
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    fields.push(("device_id".to_string(), Value::str(device_id.to_string())));
    fields.push(("seq".to_string(), Value::Int(seq)));
    let event = Value::Object(fields.into_iter().collect());
    let receipt = Value::object(vec![
        ("thread_id", Value::str(thread_id.clone())),
        ("source_event_id", Value::str(source_event_id.clone())),
        ("seq", Value::Int(seq)),
        ("event", event.clone()),
    ]);
    state.conversation_heads.insert(thread_id.clone(), seq);
    state
        .conversation_events
        .entry(thread_id)
        .or_default()
        .push(FixtureConversationEvent {
            device_id: device_id.to_string(),
            request_digest: digest.clone(),
            request,
            event,
        });
    state
        .conversation_receipts
        .insert(key, (digest, receipt.clone()));
    Ok(Value::object(vec![
        ("replayed", Value::Bool(false)),
        ("receipt", receipt),
    ]))
}

fn commit_conversation_deletion(
    state: &mut FixtureState,
    _device_id: &str,
    thread_id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    let workspace = body
        .string_field("workspace_id")
        .unwrap_or_else(|| state.workspace_id.clone());
    if workspace != state.workspace_id {
        return Err(ApiError::new(404, "workspace_not_found", "未知工作区"));
    }
    let deletion_id = required_text(body, "deletion_id")?;
    let summary_sha256 = required_text(body, "summary_sha256")?;
    if summary_sha256.len() != 64
        || !summary_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(ApiError::new(
            400,
            "bad_request",
            "summary_sha256 必须是 64 位十六进制",
        ));
    }
    let target_thread_id = required_text(body, "target_thread_id")?;
    let target_item_id = required_text(body, "target_item_id")?;
    if target_thread_id == thread_id {
        return Err(ApiError::new(
            400,
            "bad_request",
            "删除目标线程必须与来源线程不同",
        ));
    }
    let canonical = Value::object(vec![
        ("workspace_id", Value::str(workspace.clone())),
        ("deletion_id", Value::str(deletion_id.clone())),
        ("summary_sha256", Value::str(summary_sha256.clone())),
        ("target_thread_id", Value::str(target_thread_id.clone())),
        ("target_item_id", Value::str(target_item_id.clone())),
    ]);
    let digest = sha256_hex(canonical.serialize().as_bytes());
    let key = format!("{thread_id}|{deletion_id}");
    if let Some(existing) = state.conversation_deletions.get(&key) {
        if existing.request_digest != digest {
            return Err(ApiError::new(
                409,
                "deletion_id_conflict",
                "相同删除 ID 的参数不同",
            ));
        }
        return Ok(Value::object(vec![
            ("replayed", Value::Bool(true)),
            ("deletion_id", Value::str(deletion_id.clone())),
            ("thread_id", Value::str(thread_id.to_string())),
            ("seq", Value::Int(existing.seq)),
            ("tombstone", tombstone_json(existing)),
        ]));
    }
    if state.conversation_tombstones.contains_key(thread_id) {
        return Err(ApiError::new(410, "conversation_deleted", "会话已删除"));
    }
    let target_events = state
        .conversation_events
        .get(&target_thread_id)
        .ok_or_else(|| ApiError::new(409, "summary_not_found", "目标线程不存在"))?;
    let summary_committed = target_events.iter().any(|event| {
        event.request.string_field("item_id").as_deref() == Some(target_item_id.as_str())
            && event
                .request
                .string_field("content")
                .map(|content| sha256_hex(content.as_bytes()) == summary_sha256)
                .unwrap_or(false)
    });
    if !summary_committed {
        return Err(ApiError::new(
            409,
            "summary_not_found",
            "目标线程没有匹配的摘要事件",
        ));
    }
    let seq = state
        .conversation_heads
        .get(thread_id)
        .copied()
        .unwrap_or(0)
        + 1;
    state
        .conversation_heads
        .insert(thread_id.to_string(), seq);
    let response = Value::object(vec![
        ("replayed", Value::Bool(false)),
        ("deletion_id", Value::str(deletion_id.clone())),
        ("thread_id", Value::str(thread_id.to_string())),
        ("seq", Value::Int(seq)),
        (
            "tombstone",
            Value::object(vec![
                ("workspace_id", Value::str(workspace.clone())),
                ("thread_id", Value::str(thread_id.to_string())),
                ("deletion_id", Value::str(deletion_id.clone())),
                ("seq", Value::Int(seq)),
                (
                    "summary_sha256",
                    Value::str(summary_sha256.clone()),
                ),
                (
                    "target_thread_id",
                    Value::str(target_thread_id.clone()),
                ),
                ("target_item_id", Value::str(target_item_id.clone())),
            ]),
        ),
    ]);
    let deletion = FixtureConversationDeletion {
        deletion_id: deletion_id.clone(),
        thread_id: thread_id.to_string(),
        seq,
        summary_sha256,
        target_thread_id,
        target_item_id,
        request_digest: digest,
        response: response.clone(),
        acks: BTreeMap::new(),
    };
    state
        .conversation_deletions
        .insert(key, deletion.clone());
    state
        .conversation_tombstones
        .insert(thread_id.to_string(), deletion);
    Ok(response)
}

fn ack_conversation_deletion(
    state: &mut FixtureState,
    device_id: &str,
    thread_id: &str,
    deletion_id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    let workspace = body
        .string_field("workspace_id")
        .unwrap_or_else(|| state.workspace_id.clone());
    if workspace != state.workspace_id {
        return Err(ApiError::new(404, "workspace_not_found", "未知工作区"));
    }
    let key = format!("{thread_id}|{deletion_id}");
    let deletion = state
        .conversation_deletions
        .get_mut(&key)
        .ok_or_else(|| ApiError::new(404, "deletion_not_found", "删除记录不存在"))?;
    if let Some(existing) = deletion.acks.get(device_id) {
        return Ok(Value::object(vec![
            ("replayed", Value::Bool(true)),
            ("ack", existing.clone()),
        ]));
    }
    let ack = Value::object(vec![
        ("acknowledged", Value::Bool(true)),
        ("device_id", Value::str(device_id.to_string())),
        ("thread_id", Value::str(thread_id.to_string())),
        ("deletion_id", Value::str(deletion_id.to_string())),
        ("seq", Value::Int(deletion.seq)),
        ("acked_at", Value::Int(state.now)),
    ]);
    deletion.acks.insert(device_id.to_string(), ack.clone());
    Ok(Value::object(vec![
        ("replayed", Value::Bool(false)),
        ("ack", ack),
    ]))
}

fn conversation_list_json(state: &FixtureState) -> Value {
    let conversations = state
        .conversation_heads
        .iter()
        .filter(|(thread_id, _)| !state.conversation_tombstones.contains_key(*thread_id))
        .map(|(thread_id, head_seq)| {
            Value::object(vec![
                ("thread_id", Value::str(thread_id.clone())),
                ("head_seq", Value::Int(*head_seq)),
                ("updated_at", Value::Int(state.now)),
            ])
        })
        .collect();
    let tombstones = state
        .conversation_tombstones
        .values()
        .map(tombstone_json)
        .collect();
    Value::object(vec![
        ("workspace_id", Value::str(state.workspace_id.clone())),
        ("conversations", Value::Array(conversations)),
        ("tombstones", Value::Array(tombstones)),
    ])
}

fn conversation_detail_json(
    state: &FixtureState,
    thread_id: &str,
) -> std::result::Result<Value, ApiError> {
    if let Some(tombstone) = state.conversation_tombstones.get(thread_id) {
        return Err(ApiError::new(410, "conversation_deleted", "会话已删除")
            .with_details(Value::object(vec![(
                "tombstone",
                tombstone_json(tombstone),
            )])));
    }
    let events = state
        .conversation_events
        .get(thread_id)
        .ok_or_else(|| ApiError::new(404, "conversation_not_found", "会话不存在"))?;
    Ok(Value::object(vec![
        ("thread_id", Value::str(thread_id.to_string())),
        (
            "head_seq",
            Value::Int(
                state
                    .conversation_heads
                    .get(thread_id)
                    .copied()
                    .unwrap_or(0),
            ),
        ),
        ("event_count", Value::Int(events.len() as i64)),
    ]))
}

fn conversation_events_json(
    state: &FixtureState,
    thread_id: &str,
    query: &BTreeMap<String, String>,
) -> std::result::Result<Value, ApiError> {
    if let Some(tombstone) = state.conversation_tombstones.get(thread_id) {
        return Err(ApiError::new(410, "conversation_deleted", "会话已删除")
            .with_details(Value::object(vec![(
                "tombstone",
                tombstone_json(tombstone),
            )])));
    }
    let events = state
        .conversation_events
        .get(thread_id)
        .ok_or_else(|| ApiError::new(404, "conversation_not_found", "会话不存在"))?;
    let after_seq = query
        .get("after_seq")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .clamp(1, 100);
    let filtered = events
        .iter()
        .filter(|event| event.event.int_field("seq").unwrap_or(0) > after_seq)
        .collect::<Vec<_>>();
    let has_more = filtered.len() > limit;
    let page = filtered
        .into_iter()
        .take(limit)
        .map(|event| event.event.clone())
        .collect();
    Ok(Value::object(vec![
        ("events", Value::Array(page)),
        (
            "head_seq",
            Value::Int(
                state
                    .conversation_heads
                    .get(thread_id)
                    .copied()
                    .unwrap_or(0),
            ),
        ),
        ("has_more", Value::Bool(has_more)),
    ]))
}

fn deletion_progress_json(
    state: &FixtureState,
    thread_id: &str,
    deletion_id: &str,
) -> std::result::Result<Value, ApiError> {
    let key = format!("{thread_id}|{deletion_id}");
    let deletion = state
        .conversation_deletions
        .get(&key)
        .ok_or_else(|| ApiError::new(404, "deletion_not_found", "删除记录不存在"))?;
    let acks = deletion
        .acks
        .iter()
        .map(|(device, ack)| (device.clone(), ack.clone()))
        .collect::<BTreeMap<_, _>>();
    Ok(Value::object(vec![
        ("thread_id", Value::str(thread_id.to_string())),
        ("deletion_id", Value::str(deletion_id.to_string())),
        ("seq", Value::Int(deletion.seq)),
        ("tombstone", tombstone_json(deletion)),
        ("acks", Value::Object(acks)),
        (
            "acknowledged_devices",
            Value::Array(
                deletion
                    .acks
                    .keys()
                    .cloned()
                    .map(Value::str)
                    .collect(),
            ),
        ),
    ]))
}

fn tombstone_json(deletion: &FixtureConversationDeletion) -> Value {
    Value::object(vec![
        ("thread_id", Value::str(deletion.thread_id.clone())),
        ("deletion_id", Value::str(deletion.deletion_id.clone())),
        ("seq", Value::Int(deletion.seq)),
        (
            "summary_sha256",
            Value::str(deletion.summary_sha256.clone()),
        ),
        (
            "target_thread_id",
            Value::str(deletion.target_thread_id.clone()),
        ),
        ("target_item_id", Value::str(deletion.target_item_id.clone())),
    ])
}

fn authenticate(request: &HttpRequest) -> Option<String> {
    request
        .headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn submit_operation(
    state: &mut FixtureState,
    request: &HttpRequest,
    device: &str,
) -> std::result::Result<(bool, Value), ApiError> {
    let value = Value::parse(&String::from_utf8_lossy(&request.body))
        .map_err(|error| ApiError::new(400, "bad_request", error))?;
    let operation = parse_operation(&value, device, &state.branch)?;
    let digest = operation.request_digest(&state.workspace_id);
    if let Some(existing) = state.receipts.get(&operation.operation_id) {
        if existing.request_digest == digest {
            return Ok((true, existing.value.clone()));
        }
        return Err(
            ApiError::new(409, "operation_id_conflict", "同一操作 ID 绑定了不同请求").with_details(
                Value::object(vec![
                    ("operation_id", Value::str(operation.operation_id.clone())),
                    (
                        "existing_request_digest",
                        Value::str(existing.request_digest.clone()),
                    ),
                    ("submitted_request_digest", Value::str(digest)),
                    ("receipt", existing.value.clone()),
                ]),
            ),
        );
    }
    if operation.branch != state.branch {
        return Err(ApiError::new(
            409,
            "branch_mismatch",
            "请求分支与登记分支不符",
        ));
    }
    match &state.lease {
        None => return Err(ApiError::new(403, "lease_required", "新写入需要有效租约")),
        Some(lease) => {
            let submitted_id = value
                .get("lease")
                .and_then(|lease| lease.string_field("lease_id"))
                .unwrap_or_default();
            let submitted_token = value
                .get("lease")
                .and_then(|lease| lease.int_field("fencing_token"))
                .unwrap_or(-1);
            if submitted_id != lease.lease_id
                || submitted_token != lease.fencing_token
                || lease.device_id != device
            {
                return Err(
                    ApiError::new(403, "lease_fenced", "租约代次已失效").with_details(
                        Value::object(vec![
                            (
                                "submitted",
                                Value::object(vec![
                                    ("lease_id", Value::str(submitted_id)),
                                    ("fencing_token", Value::Int(submitted_token)),
                                ]),
                            ),
                            ("current", lease_json(lease)),
                        ]),
                    ),
                );
            }
        }
    }
    let receipt = commit_operation(state, &operation)?;
    Ok((false, receipt))
}

fn parse_operation(
    value: &Value,
    device: &str,
    branch: &str,
) -> std::result::Result<Operation, ApiError> {
    let operation_id = value
        .string_field("operation_id")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 operation_id"))?;
    let body_branch = value
        .string_field("branch")
        .unwrap_or_else(|| branch.to_string());
    let operation = value
        .get("operation")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 operation"))?;
    let op_type_text = operation
        .string_field("type")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少操作类型"))?;
    let op_type = OpType::parse(&op_type_text)
        .ok_or_else(|| ApiError::new(400, "bad_request", "未知操作类型"))?;
    let path = operation
        .string_field("path")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 path"))?;
    let base_version = operation
        .int_field("base_version")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 base_version"))?;
    let sha256 = operation.string_field("sha256");
    let size = operation.int_field("size").unwrap_or(0);
    Ok(Operation {
        operation_id,
        device_id: device.to_string(),
        branch: body_branch,
        op_type,
        path,
        from_path: operation.string_field("from_path"),
        from_base_version: operation.int_field("from_base_version"),
        base_version,
        sha256,
        size,
    })
}

fn commit_operation(
    state: &mut FixtureState,
    operation: &Operation,
) -> std::result::Result<Value, ApiError> {
    let current = state.paths.get(&operation.path).cloned();
    match operation.op_type {
        OpType::Created => {
            if let Some(current) = &current {
                if !current.deleted || operation.base_version != current.version {
                    return Err(base_mismatch(operation, current));
                }
            } else if operation.base_version != 0 {
                return Err(base_mismatch(
                    operation,
                    &FixturePath {
                        version: 0,
                        sha256: None,
                        size: 0,
                        deleted: true,
                    },
                ));
            }
            require_object(state, operation)?;
        }
        OpType::Updated | OpType::Deleted => {
            let current = match &current {
                Some(current) if !current.deleted => current,
                Some(current) => return Err(base_mismatch(operation, current)),
                None => {
                    return Err(base_mismatch(
                        operation,
                        &FixturePath {
                            version: 0,
                            sha256: None,
                            size: 0,
                            deleted: true,
                        },
                    ))
                }
            };
            if current.version != operation.base_version {
                return Err(base_mismatch(operation, current));
            }
            if operation.op_type == OpType::Updated {
                require_object(state, operation)?;
            }
        }
        OpType::Renamed => {
            let from_path = operation
                .from_path
                .as_deref()
                .ok_or_else(|| ApiError::new(400, "bad_request", "重命名缺少 from_path"))?;
            let from = state
                .paths
                .get(from_path)
                .filter(|state| !state.deleted)
                .ok_or_else(|| ApiError::new(409, "base_version_mismatch", "源路径不存在"))?;
            if Some(from.version) != operation.from_base_version {
                return Err(ApiError::new(
                    409,
                    "base_version_mismatch",
                    "源路径基线不符",
                ));
            }
            if let Some(current) = &current {
                if !current.deleted || operation.base_version != current.version {
                    return Err(base_mismatch(operation, current));
                }
            } else if operation.base_version != 0 {
                return Err(base_mismatch(
                    operation,
                    &FixturePath {
                        version: 0,
                        sha256: None,
                        size: 0,
                        deleted: true,
                    },
                ));
            }
            require_object(state, operation)?;
        }
    }

    let new_version = operation.base_version + 1;
    let deleted = operation.op_type == OpType::Deleted;
    let sha256 = if deleted {
        None
    } else {
        operation.sha256.clone()
    };
    let size = if deleted { 0 } else { operation.size };
    let mut from_new_version = None;
    if operation.op_type == OpType::Renamed {
        if let Some(from_path) = &operation.from_path {
            let from_current = state.paths.get(from_path).cloned();
            if let Some(from_current) = from_current {
                let tombstone_version = from_current.version + 1;
                state.paths.insert(
                    from_path.clone(),
                    FixturePath {
                        version: tombstone_version,
                        sha256: None,
                        size: 0,
                        deleted: true,
                    },
                );
                from_new_version = Some(tombstone_version);
            }
        }
    }
    state.paths.insert(
        operation.path.clone(),
        FixturePath {
            version: new_version,
            sha256: sha256.clone(),
            size,
            deleted,
        },
    );
    state.head_seq += 1;
    let seq = state.head_seq;
    let event_id = format!("evt_W_files_{seq}");
    let mut event_fields = vec![
        ("event_id".to_string(), Value::str(event_id.clone())),
        (
            "workspace_id".to_string(),
            Value::str(state.workspace_id.clone()),
        ),
        ("stream".to_string(), Value::str("files")),
        ("seq".to_string(), Value::Int(seq)),
        (
            "device_id".to_string(),
            Value::str(operation.device_id.clone()),
        ),
        (
            "event_type".to_string(),
            Value::str(operation.op_type.as_str()),
        ),
        ("path".to_string(), Value::str(operation.path.clone())),
        (
            "base_version".to_string(),
            Value::Int(operation.base_version),
        ),
        ("new_version".to_string(), Value::Int(new_version)),
        (
            "sha256".to_string(),
            match &sha256 {
                Some(sha) => Value::str(sha.clone()),
                None => Value::Null,
            },
        ),
        ("size".to_string(), Value::Int(size)),
        ("deleted".to_string(), Value::Bool(deleted)),
        ("timestamp".to_string(), Value::Int(state.now)),
    ];
    if operation.op_type == OpType::Renamed {
        if let Some(from_path) = &operation.from_path {
            event_fields.push(("from_path".to_string(), Value::str(from_path.clone())));
        }
        if let Some(from_base) = operation.from_base_version {
            event_fields.push(("from_base_version".to_string(), Value::Int(from_base)));
        }
        if let Some(from_new) = from_new_version {
            event_fields.push(("from_new_version".to_string(), Value::Int(from_new)));
        }
    }
    let event = Value::Object(event_fields.into_iter().collect());
    state.events.push(event);
    let mut result_fields = vec![
        ("path".to_string(), Value::str(operation.path.clone())),
        (
            "base_version".to_string(),
            Value::Int(operation.base_version),
        ),
        ("new_version".to_string(), Value::Int(new_version)),
        (
            "sha256".to_string(),
            match &sha256 {
                Some(sha) => Value::str(sha.clone()),
                None => Value::Null,
            },
        ),
        ("size".to_string(), Value::Int(size)),
        ("deleted".to_string(), Value::Bool(deleted)),
    ];
    if operation.op_type == OpType::Renamed {
        if let Some(from_path) = &operation.from_path {
            result_fields.push(("from_path".to_string(), Value::str(from_path.clone())));
        }
        if let Some(from_new) = from_new_version {
            result_fields.push(("from_new_version".to_string(), Value::Int(from_new)));
        }
    }
    let receipt = Value::object(vec![
        ("workspace_id", Value::str(state.workspace_id.clone())),
        ("operation_id", Value::str(operation.operation_id.clone())),
        ("device_id", Value::str(operation.device_id.clone())),
        ("branch", Value::str(state.branch.clone())),
        (
            "request_digest",
            Value::str(operation.request_digest(&state.workspace_id)),
        ),
        ("status", Value::str("committed")),
        ("result", Value::Object(result_fields.into_iter().collect())),
        ("event_id", Value::str(event_id)),
        ("stream", Value::str("files")),
        ("seq", Value::Int(seq)),
        ("committed_at", Value::Int(state.now)),
    ]);
    state.receipts.insert(
        operation.operation_id.clone(),
        FixtureReceipt {
            request_digest: operation.request_digest(&state.workspace_id),
            value: receipt.clone(),
        },
    );
    Ok(receipt)
}

fn require_object(
    state: &FixtureState,
    operation: &Operation,
) -> std::result::Result<(), ApiError> {
    let sha = operation
        .sha256
        .as_deref()
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 sha256"))?;
    match state.objects.get(sha) {
        Some(bytes) if bytes.len() as i64 == operation.size => Ok(()),
        Some(_) => Err(ApiError::new(
            400,
            "object_hash_mismatch",
            "对象长度与声明不符",
        )),
        None => Err(ApiError::new(409, "object_missing", "对象尚未就绪")),
    }
}

fn base_mismatch(operation: &Operation, current: &FixturePath) -> ApiError {
    ApiError::new(
        409,
        "base_version_mismatch",
        format!(
            "路径 {} 当前版本 {}，请求基点 {}",
            operation.path, current.version, operation.base_version
        ),
    )
    .with_details(Value::object(vec![
        ("operation_id", Value::str(operation.operation_id.clone())),
        ("path", Value::str(operation.path.clone())),
        ("submitted_base_version", Value::Int(operation.base_version)),
        (
            "current",
            Value::object(vec![
                ("version", Value::Int(current.version)),
                (
                    "sha256",
                    match &current.sha256 {
                        Some(sha) => Value::str(sha.clone()),
                        None => Value::Null,
                    },
                ),
                ("size", Value::Int(current.size)),
                ("deleted", Value::Bool(current.deleted)),
            ]),
        ),
    ]))
}

fn manifest_response(
    state: &mut FixtureState,
    query: &BTreeMap<String, String>,
) -> std::result::Result<Value, ApiError> {
    let snapshot = if let Some(snapshot_id) = query.get("snapshot_id") {
        match state.snapshots.get(snapshot_id).cloned() {
            Some(snapshot) => snapshot,
            None => {
                return Err(ApiError::new(410, "snapshot_expired", "快照不存在或已过期")
                    .with_details(Value::object(vec![
                        ("head_seq", Value::Int(state.head_seq)),
                        (
                            "manifest_url",
                            Value::str(format!(
                                "/api/v1/workspaces/{}/manifest",
                                state.workspace_id
                            )),
                        ),
                    ])))
            }
        }
    } else {
        let id = format!("snap_W_{}", state.head_seq);
        state.snapshot_current(id)
    };
    Ok(Value::object(vec![
        ("workspace_id", Value::str(state.workspace_id.clone())),
        ("branch", Value::str(state.branch.clone())),
        ("snapshot_id", Value::str(snapshot.snapshot_id.clone())),
        ("snapshot_seq", Value::Int(snapshot.snapshot_seq)),
        ("head_seq", Value::Int(state.head_seq)),
        ("retention_until", Value::Int(state.now + 3600)),
        (
            "entries",
            Value::Array(
                snapshot
                    .entries
                    .iter()
                    .map(|entry| {
                        Value::object(vec![
                            ("path", Value::str(entry.path.clone())),
                            ("version", Value::Int(entry.version)),
                            (
                                "sha256",
                                match &entry.sha256 {
                                    Some(sha) => Value::str(sha.clone()),
                                    None => Value::Null,
                                },
                            ),
                            ("size", Value::Int(entry.size)),
                            ("deleted", Value::Bool(entry.deleted)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("next_cursor", Value::Null),
    ]))
}

fn events_response(
    state: &FixtureState,
    query: &BTreeMap<String, String>,
) -> std::result::Result<Value, ApiError> {
    let after_seq = query
        .get("after_seq")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(100)
        .min(1000);
    if let Some(expire_after) = state.expire_history_after {
        if after_seq <= expire_after {
            if let Some(snapshot) = state
                .snapshots
                .values()
                .filter(|snapshot| snapshot.snapshot_seq >= after_seq)
                .max_by_key(|snapshot| snapshot.snapshot_seq)
            {
                let details = Value::object(vec![
                    ("stream", Value::str("files")),
                    ("after_seq", Value::Int(after_seq)),
                    ("head_seq", Value::Int(state.head_seq)),
                    (
                        "snapshot",
                        Value::object(vec![
                            ("snapshot_id", Value::str(snapshot.snapshot_id.clone())),
                            ("snapshot_seq", Value::Int(snapshot.snapshot_seq)),
                            ("retention_until", Value::Int(state.now + 3600)),
                            (
                                "manifest_url",
                                Value::str(format!(
                                    "/api/v1/workspaces/{}/manifest?snapshot_id={}",
                                    state.workspace_id, snapshot.snapshot_id
                                )),
                            ),
                        ]),
                    ),
                ]);
                return Err(ApiError::new(
                    410,
                    "history_expired",
                    "事件历史已清理，请使用固定快照对账",
                )
                .with_details(details));
            }
        }
    }
    let mut events = Vec::new();
    let mut has_more = false;
    for event in &state.events {
        let seq = event.int_field("seq").unwrap_or(0);
        if seq <= after_seq {
            continue;
        }
        if events.len() >= limit {
            has_more = true;
            break;
        }
        events.push(event.clone());
    }
    Ok(Value::object(vec![
        ("workspace_id", Value::str(state.workspace_id.clone())),
        ("stream", Value::str("files")),
        ("after_seq", Value::Int(after_seq)),
        ("head_seq", Value::Int(state.head_seq)),
        ("events", Value::Array(events)),
        ("has_more", Value::Bool(has_more)),
    ]))
}

fn ack_response(
    state: &mut FixtureState,
    request: &HttpRequest,
    device: &str,
) -> std::result::Result<Value, ApiError> {
    let value = Value::parse(&String::from_utf8_lossy(&request.body))
        .map_err(|error| ApiError::new(400, "bad_request", error))?;
    let stream = value
        .string_field("stream")
        .unwrap_or_else(|| "files".to_string());
    if stream != "files" {
        return Err(ApiError::new(400, "bad_request", "样例只支持 files 流"));
    }
    let ack = value
        .int_field("last_ack_seq")
        .ok_or_else(|| ApiError::new(400, "bad_request", "缺少 last_ack_seq"))?;
    let previous = state.acks.get(device).copied().unwrap_or(0);
    if ack < previous {
        return Err(ApiError::new(409, "ack_regression", "ACK 回退"));
    }
    if ack > state.head_seq {
        return Err(ApiError::new(409, "ack_ahead", "ACK 超过流头部"));
    }
    let advanced = ack > previous;
    if advanced {
        state.acks.insert(device.to_string(), ack);
    }
    Ok(Value::object(vec![
        ("stream", Value::str(stream)),
        ("previous_ack_seq", Value::Int(previous)),
        ("last_ack_seq", Value::Int(ack)),
        ("advanced", Value::Bool(advanced)),
        ("head_seq", Value::Int(state.head_seq)),
    ]))
}

fn lease_acquire(
    state: &mut FixtureState,
    request: &HttpRequest,
) -> std::result::Result<Value, ApiError> {
    let device =
        authenticate(request).ok_or_else(|| ApiError::new(401, "unauthorized", "缺少设备令牌"))?;
    if let Some(lease) = &state.lease {
        if lease.device_id == device {
            return Ok(lease_json(lease));
        }
        return Err(ApiError::new(409, "lease_held", "工作区已有活动写入者")
            .with_details(Value::object(vec![("holder", lease_json(lease))])));
    }
    let token = state.next_fencing;
    state.next_fencing += 1;
    let lease = FixtureLease {
        lease_id: lease_id_for(&device, token),
        device_id: device,
        fencing_token: token,
        expires_at: state.now + 30,
    };
    let value = lease_json(&lease);
    state.lease = Some(lease);
    Ok(value)
}

fn lease_renew(
    state: &mut FixtureState,
    request: &HttpRequest,
) -> std::result::Result<Value, ApiError> {
    let value = Value::parse(&String::from_utf8_lossy(&request.body))
        .map_err(|error| ApiError::new(400, "bad_request", error))?;
    let lease_id = value.string_field("lease_id").unwrap_or_default();
    let token = value.int_field("fencing_token").unwrap_or(-1);
    match &mut state.lease {
        Some(lease) if lease.lease_id == lease_id && lease.fencing_token == token => {
            lease.expires_at = state.now + 30;
            Ok(lease_json(lease))
        }
        _ => Err(ApiError::new(403, "lease_fenced", "租约代次已失效")),
    }
}

fn lease_release(
    state: &mut FixtureState,
    request: &HttpRequest,
) -> std::result::Result<Value, ApiError> {
    let value = Value::parse(&String::from_utf8_lossy(&request.body))
        .map_err(|error| ApiError::new(400, "bad_request", error))?;
    let lease_id = value.string_field("lease_id").unwrap_or_default();
    let token = value.int_field("fencing_token").unwrap_or(-1);
    match state.lease.take() {
        Some(lease) if lease.lease_id == lease_id && lease.fencing_token == token => {
            Ok(Value::object(vec![
                ("workspace_id", Value::str(state.workspace_id.clone())),
                ("released", Value::Bool(true)),
                ("lease_id", Value::str(lease.lease_id)),
                ("fencing_token", Value::Int(lease.fencing_token)),
                ("released_at", Value::Int(state.now)),
            ]))
        }
        Some(lease) => {
            state.lease = Some(lease);
            Err(ApiError::new(403, "lease_fenced", "租约代次已失效"))
        }
        None => Err(ApiError::new(403, "lease_expired", "没有活动租约")),
    }
}

fn lease_json(lease: &FixtureLease) -> Value {
    Value::object(vec![
        ("workspace_id", Value::str(fixture::WORKSPACE)),
        ("lease_id", Value::str(lease.lease_id.clone())),
        ("device_id", Value::str(lease.device_id.clone())),
        ("fencing_token", Value::Int(lease.fencing_token)),
        ("expires_at", Value::Int(lease.expires_at)),
        ("renew_after_seconds", Value::Int(5)),
        (
            "stream_heads",
            Value::object(vec![("files", Value::Int(fixture::HEAD_SEQ))]),
        ),
    ])
}

fn fixture_state_json(state: &FixtureState) -> Value {
    Value::object(vec![
        ("workspace_id", Value::str(state.workspace_id.clone())),
        ("branch", Value::str(state.branch.clone())),
        ("head_seq", Value::Int(state.head_seq)),
        (
            "paths",
            Value::Array(
                state
                    .paths
                    .iter()
                    .map(|(path, value)| {
                        Value::object(vec![
                            ("path", Value::str(path.clone())),
                            ("version", Value::Int(value.version)),
                            (
                                "sha256",
                                match &value.sha256 {
                                    Some(sha) => Value::str(sha.clone()),
                                    None => Value::Null,
                                },
                            ),
                            ("size", Value::Int(value.size)),
                            ("deleted", Value::Bool(value.deleted)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "acks",
            Value::Object(
                state
                    .acks
                    .iter()
                    .map(|(device, ack)| (device.clone(), Value::Int(*ack)))
                    .collect(),
            ),
        ),
        (
            "receipts",
            Value::Object(
                state
                    .receipts
                    .iter()
                    .map(|(operation_id, receipt)| {
                        (
                            operation_id.clone(),
                            Value::object(vec![
                                ("request_digest", Value::str(receipt.request_digest.clone())),
                                (
                                    "seq",
                                    Value::Int(receipt.value.int_field("seq").unwrap_or(0)),
                                ),
                            ]),
                        )
                    })
                    .collect(),
            ),
        ),
        (
            "event_seqs",
            Value::Array(
                state
                    .events
                    .iter()
                    .map(|event| Value::Int(event.int_field("seq").unwrap_or(0)))
                    .collect(),
            ),
        ),
        (
            "object_hashes",
            Value::Array(state.objects.keys().cloned().map(Value::str).collect()),
        ),
        (
            "lease",
            match &state.lease {
                Some(lease) => lease_json(lease),
                None => Value::Null,
            },
        ),
        (
            "expire_history_after",
            match state.expire_history_after {
                Some(value) => Value::Int(value),
                None => Value::Null,
            },
        ),
        (
            "snapshots",
            Value::Array(
                state
                    .snapshots
                    .values()
                    .map(|snapshot| {
                        Value::object(vec![
                            ("snapshot_id", Value::str(snapshot.snapshot_id.clone())),
                            ("snapshot_seq", Value::Int(snapshot.snapshot_seq)),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "conversation_heads",
            Value::Object(
                state
                    .conversation_heads
                    .iter()
                    .map(|(thread_id, head)| (thread_id.clone(), Value::Int(*head)))
                    .collect(),
            ),
        ),
        (
            "conversation_events",
            Value::Array(
                state
                    .conversation_events
                    .iter()
                    .flat_map(|(thread_id, events)| {
                        events.iter().map(move |event| {
                            Value::object(vec![
                                ("thread_id", Value::str(thread_id.clone())),
                                (
                                    "seq",
                                    Value::Int(event.event.int_field("seq").unwrap_or(0)),
                                ),
                                (
                                    "source_event_id",
                                    Value::str(
                                        event
                                            .request
                                            .string_field("source_event_id")
                                            .unwrap_or_default(),
                                    ),
                                ),
                                (
                                    "item_id",
                                    Value::str(
                                        event
                                            .request
                                            .string_field("item_id")
                                            .unwrap_or_default(),
                                    ),
                                ),
                                (
                                    "kind",
                                    Value::str(
                                        event
                                            .request
                                            .string_field("kind")
                                            .unwrap_or_default(),
                                    ),
                                ),
                                ("request_digest", Value::str(event.request_digest.clone())),
                            ])
                        })
                    })
                    .collect(),
            ),
        ),
        (
            "conversation_tombstones",
            Value::Array(
                state
                    .conversation_tombstones
                    .values()
                    .map(tombstone_json)
                    .collect(),
            ),
        ),
        (
            "conversation_deletions",
            Value::Array(
                state
                    .conversation_deletions
                    .values()
                    .map(|deletion| {
                        Value::object(vec![
                            (
                                "thread_id",
                                Value::str(deletion.thread_id.clone()),
                            ),
                            (
                                "deletion_id",
                                Value::str(deletion.deletion_id.clone()),
                            ),
                            ("seq", Value::Int(deletion.seq)),
                            (
                                "acknowledged_devices",
                                Value::Array(
                                    deletion
                                        .acks
                                        .keys()
                                        .cloned()
                                        .map(Value::str)
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect(),
            ),
        ),
        (
            "handoffs",
            Value::Array(
                state
                    .handoffs
                    .values()
                    .map(handoff_record_json)
                    .collect(),
            ),
        ),
        (
            "request_log",
            Value::Array(state.request_log.iter().cloned().map(Value::str).collect()),
        ),
    ])
}

fn split_target(target: &str) -> (String, BTreeMap<String, String>) {
    match target.split_once('?') {
        Some((path, query)) => {
            let mut map = BTreeMap::new();
            for pair in query.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                map.insert(percent_decode(key), percent_decode(value));
            }
            (path.to_string(), map)
        }
        None => (target.to_string(), BTreeMap::new()),
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = &value[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                output.push(byte);
                index += 3;
                continue;
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

fn write_response(stream: &mut TcpStream, response: &Response) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.status,
        status_text(response.status),
        response.content_type,
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(&response.body)?;
    stream.flush()
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        410 => "Gone",
        500 => "Internal Server Error",
        507 => "Insufficient Storage",
        _ => "Status",
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;

    #[test]
    fn fixture_hashes_match_protocol() {
        assert_eq!(
            sha256_hex(fixture::V7.as_bytes()),
            "a47bd93f1a8d1db41397fdc3afa6c48f90d79dc68de5e928232b3644c88bb10a"
        );
        assert_eq!(
            sha256_hex(fixture::V8.as_bytes()),
            "0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263"
        );
        assert_eq!(
            sha256_hex(fixture::V9.as_bytes()),
            "f797a7d603f4faff75e71520cf00e209050216ee3eda929ddffa51021d1e5fdb"
        );
        assert_eq!(
            sha256_hex(fixture::V10.as_bytes()),
            "be033d69fa67e65e6f11d9bebaaea4136574847e4355f22bb528edc81b238f7b"
        );
    }

    #[test]
    fn returns_410_snapshot_details() {
        let server = FixtureServer::start(FixtureOptions::default()).unwrap();
        server
            .seed_commit(
                "op-1",
                fixture::DEVICE_A,
                OpType::Updated,
                "p",
                7,
                Some(fixture::V8.as_bytes()),
                None,
                None,
            )
            .unwrap();
        server.create_snapshot_now("snap_W_41");
        server.set_history_expired_after(Some(40));
        let client = crate::http::HttpClient::new(&server.base_url, fixture::DEVICE_B).unwrap();
        let error = client
            .get_json(&format!(
                "/api/v1/workspaces/{}/events?after_seq=40",
                fixture::WORKSPACE
            ))
            .unwrap_err();
        assert_eq!(protocol::error_code(&error), Some("history_expired"));
        let snapshot = protocol::error_details(&error)
            .unwrap()
            .get("snapshot")
            .unwrap();
        assert_eq!(snapshot.int_field("snapshot_seq").unwrap(), 41);
    }
}
