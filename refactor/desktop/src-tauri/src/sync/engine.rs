//! 本机同步核心：扫描、待传队列、租约提交、事件应用、连续游标、ACK 与快照对账。
//!
//! 关键顺序（与协议 10.2 一致）：
//! 1. 先把应用记录（PREPARED）写入 SQLite；
//! 2. 下载并校验远端对象，写临时文件并原子替换；
//! 3. 复核实际文件哈希；
//! 4. 在同一个 SQLite 事务中提交路径基线、应用结果和连续游标；
//! 5. 最后才发送 ACK。

use crate::branch::{self, BranchState};
use crate::error::{Result, SyncError};
use crate::http::HttpClient;
use crate::json::Value;
use crate::protocol::{self, Lease, OpType, Operation};
use crate::scan::{self, ScannedFile, STATE_DIR_NAME};
use crate::schedule::{Policy, ScheduleState};
use crate::sha256::{sha256_file, sha256_hex};
use crate::store::{
    now_epoch, AckRecord, ApplicationRecord, ConflictRecord, Cursor, PathState, PendingUpload,
    Store, STREAM_FILES,
};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Config {
    pub project_dir: PathBuf,
    pub workspace_id: String,
    pub device_id: String,
    pub token: String,
    pub server_url: String,
    pub branch: String,
}

impl Config {
    pub fn state_dir(&self) -> PathBuf {
        self.project_dir.join(STATE_DIR_NAME)
    }

    pub fn config_path(&self) -> PathBuf {
        self.state_dir().join("config.json")
    }

    pub fn save(&self) -> Result<()> {
        fs::create_dir_all(self.state_dir())?;
        let value = Value::object(vec![
            ("workspace_id", Value::str(self.workspace_id.clone())),
            ("device_id", Value::str(self.device_id.clone())),
            ("token", Value::str(self.token.clone())),
            ("server_url", Value::str(self.server_url.clone())),
            ("branch", Value::str(self.branch.clone())),
        ]);
        let path = self.config_path();
        let temp = self.state_dir().join(format!(
            ".config-{}-{}.tmp",
            std::process::id(),
            now_epoch()
        ));
        fs::write(&temp, value.serialize())?;
        fs::rename(&temp, &path)?;
        Ok(())
    }

    pub fn load(project_dir: &Path) -> Result<Option<Config>> {
        let path = project_dir.join(STATE_DIR_NAME).join("config.json");
        if !path.is_file() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path)?;
        let value = Value::parse(&text).map_err(SyncError::Json)?;
        Ok(Some(Config {
            project_dir: project_dir.to_path_buf(),
            workspace_id: required_field(&value, "workspace_id")?,
            device_id: required_field(&value, "device_id")?,
            token: value
                .string_field("token")
                .unwrap_or_else(|| value.string_field("device_id").unwrap_or_default()),
            server_url: required_field(&value, "server_url")?,
            branch: value.string_field("branch").unwrap_or_default(),
        }))
    }

    pub fn resolve(
        project_dir: &Path,
        device_id: Option<&str>,
        server_url: Option<&str>,
        workspace_id: Option<&str>,
        branch: Option<&str>,
        token: Option<&str>,
    ) -> Result<Config> {
        let loaded = Config::load(project_dir)?;
        let device_id = device_id
            .map(|s| s.to_string())
            .or_else(|| loaded.as_ref().map(|c| c.device_id.clone()))
            .ok_or_else(|| SyncError::Config("缺少 --device-id".to_string()))?;
        let server_url = server_url
            .map(|s| s.to_string())
            .or_else(|| loaded.as_ref().map(|c| c.server_url.clone()))
            .ok_or_else(|| SyncError::Config("缺少 --server-url".to_string()))?;
        let workspace_id = workspace_id
            .map(|s| s.to_string())
            .or_else(|| loaded.as_ref().map(|c| c.workspace_id.clone()))
            .unwrap_or_else(|| {
                let name = project_dir
                    .file_name()
                    .map(|value| value.to_string_lossy().to_string())
                    .unwrap_or_else(|| "workspace".to_string());
                format!("workspace_{}", sanitize_id(&name))
            });
        let branch = branch
            .map(|s| s.to_string())
            .or_else(|| loaded.as_ref().map(|c| c.branch.clone()))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| default_branch(project_dir));
        let token = token
            .map(|s| s.to_string())
            .or_else(|| loaded.as_ref().map(|c| c.token.clone()))
            .unwrap_or_else(|| device_id.clone());
        if workspace_id.is_empty() {
            return Err(SyncError::Config("workspace_id 为空".to_string()));
        }
        if device_id.is_empty() {
            return Err(SyncError::Config("device_id 为空".to_string()));
        }
        Ok(Config {
            project_dir: project_dir.to_path_buf(),
            workspace_id,
            device_id,
            token,
            server_url,
            branch,
        })
    }
}

fn required_field(value: &Value, key: &str) -> Result<String> {
    value
        .string_field(key)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| SyncError::Config(format!("配置缺少 {key}")))
}

fn sanitize_id(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn default_branch(project_dir: &Path) -> String {
    match branch::inspect(project_dir, "") {
        BranchState::Ok { branch } => branch,
        BranchState::Mismatch { actual, .. } => actual,
        _ => "main".to_string(),
    }
}

#[derive(Clone, Debug, Default)]
pub struct Faults {
    /// 文件已落盘并核对，但在同一 SQLite 事务提交游标前中断。
    pub after_file_write_before_cursor_commit: bool,
    /// 目标替换/删除写盘失败。
    pub write_failure: bool,
    /// 冲突双方内容复制失败。
    pub conflict_copy_failure: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SyncReport {
    pub paused: bool,
    pub paused_reason: Option<String>,
    pub scanned: usize,
    pub queued: usize,
    pub uploads_attempted: usize,
    pub uploads_committed: usize,
    pub events_applied: usize,
    pub events_skipped: usize,
    pub recoveries: usize,
    pub conflicts: usize,
    pub cursor_before: i64,
    pub cursor_after: i64,
    pub ack_before: i64,
    pub ack_after: i64,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub complete: bool,
    pub manual: bool,
}

impl SyncReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("paused", Value::Bool(self.paused)),
            ("paused_reason", option_string(&self.paused_reason)),
            ("scanned", Value::Int(self.scanned as i64)),
            ("queued", Value::Int(self.queued as i64)),
            (
                "uploads_attempted",
                Value::Int(self.uploads_attempted as i64),
            ),
            (
                "uploads_committed",
                Value::Int(self.uploads_committed as i64),
            ),
            ("events_applied", Value::Int(self.events_applied as i64)),
            ("events_skipped", Value::Int(self.events_skipped as i64)),
            ("recoveries", Value::Int(self.recoveries as i64)),
            ("conflicts", Value::Int(self.conflicts as i64)),
            ("cursor_before", Value::Int(self.cursor_before)),
            ("cursor_after", Value::Int(self.cursor_after)),
            ("ack_before", Value::Int(self.ack_before)),
            ("ack_after", Value::Int(self.ack_after)),
            ("errors", string_array(&self.errors)),
            ("warnings", string_array(&self.warnings)),
            ("complete", Value::Bool(self.complete)),
            ("manual", Value::Bool(self.manual)),
        ])
    }
}

#[derive(Clone, Debug)]
pub struct LocalFileView {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug)]
pub struct StatusReport {
    pub config: Config,
    pub branch_state: BranchState,
    pub cursor: Cursor,
    pub local_files: Vec<LocalFileView>,
    pub baselines: Vec<PathState>,
    pub pending: Vec<PendingUpload>,
    pub conflicts: Vec<ConflictRecord>,
    pub ack_log: Vec<AckRecord>,
    pub unfinished_applications: usize,
    pub schedule: ScheduleState,
    pub lease: Option<Lease>,
    pub sqlite_version: String,
    pub warnings: Vec<String>,
}

impl StatusReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "project_dir",
                Value::str(self.config.project_dir.to_string_lossy().to_string()),
            ),
            ("workspace_id", Value::str(self.config.workspace_id.clone())),
            ("device_id", Value::str(self.config.device_id.clone())),
            ("server_url", Value::str(self.config.server_url.clone())),
            ("registered_branch", Value::str(self.config.branch.clone())),
            (
                "current_branch",
                option_string(&self.branch_state.current_branch().map(|s| s.to_string())),
            ),
            ("branch_state", Value::str(self.branch_state.as_text())),
            ("branch_ok", Value::Bool(self.branch_state.is_ok())),
            (
                "paused_reason",
                option_string(&self.branch_state.paused_reason()),
            ),
            ("cursor", Value::Int(self.cursor.last_applied_seq)),
            ("last_ack", Value::Int(self.cursor.last_ack_seq)),
            ("sqlite_version", Value::str(self.sqlite_version.clone())),
            (
                "local_files",
                Value::Array(
                    self.local_files
                        .iter()
                        .map(|file| {
                            Value::object(vec![
                                ("path", Value::str(file.path.clone())),
                                ("sha256", Value::str(file.sha256.clone())),
                                ("size", Value::Int(file.size as i64)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "baselines",
                Value::Array(self.baselines.iter().map(path_state_json).collect()),
            ),
            (
                "pending",
                Value::Array(
                    self.pending
                        .iter()
                        .map(|pending| {
                            Value::object(vec![
                                ("operation_id", Value::str(pending.operation_id.clone())),
                                ("path", Value::str(pending.path.clone())),
                                ("type", Value::str(pending.op_type.clone())),
                                ("base_version", Value::Int(pending.base_version)),
                                ("sha256", option_string(&pending.sha256)),
                                ("size", Value::Int(pending.size)),
                                ("status", Value::str(pending.status.clone())),
                                ("attempts", Value::Int(pending.attempts)),
                                ("last_error", option_string(&pending.last_error)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "conflicts",
                Value::Array(
                    self.conflicts
                        .iter()
                        .map(|conflict| {
                            Value::object(vec![
                                ("id", Value::Int(conflict.id)),
                                ("path", Value::str(conflict.path.clone())),
                                ("local_sha256", option_string(&conflict.local_sha256)),
                                ("remote_sha256", option_string(&conflict.remote_sha256)),
                                ("local_copy", option_string(&conflict.local_copy)),
                                ("remote_copy", option_string(&conflict.remote_copy)),
                                ("remote_deleted", Value::Bool(conflict.remote_deleted)),
                                ("reason", Value::str(conflict.reason.clone())),
                                ("resolved", Value::Bool(conflict.resolved)),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "unfinished_applications",
                Value::Int(self.unfinished_applications as i64),
            ),
            (
                "ack_log",
                Value::Array(
                    self.ack_log
                        .iter()
                        .map(|ack| {
                            Value::object(vec![
                                ("stream", Value::str(ack.stream.clone())),
                                ("ack_seq", Value::Int(ack.ack_seq)),
                                ("previous_ack_seq", option_int(ack.previous_ack_seq)),
                                ("advanced", Value::Bool(ack.advanced)),
                                ("head_seq", option_int(ack.head_seq)),
                            ])
                        })
                        .collect(),
                ),
            ),
            ("schedule", self.schedule.to_json()),
            ("lease", lease_value(&self.lease)),
            ("warnings", string_array(&self.warnings)),
        ])
    }
}

fn lease_value(lease: &Option<Lease>) -> Value {
    match lease {
        Some(lease) => Value::object(vec![
            ("lease_id", Value::str(lease.lease_id.clone())),
            ("device_id", Value::str(lease.device_id.clone())),
            ("fencing_token", Value::Int(lease.fencing_token)),
            ("expires_at", Value::Int(lease.expires_at)),
            (
                "expired",
                Value::Bool(now_epoch() >= lease.expires_at),
            ),
        ]),
        None => Value::Null,
    }
}

fn path_state_json(state: &PathState) -> Value {
    Value::object(vec![
        ("path", Value::str(state.path.clone())),
        ("version", Value::Int(state.version)),
        ("sha256", option_string(&state.sha256)),
        ("size", Value::Int(state.size)),
        ("deleted", Value::Bool(state.deleted)),
    ])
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

pub struct SyncEngine {
    config: Config,
    store: Store,
    client: HttpClient,
    faults: Faults,
    lease: Option<Lease>,
    lease_acquired_this_run: bool,
    lease_persisted: bool,
}

impl SyncEngine {
    pub fn new(config: Config) -> Result<SyncEngine> {
        let store = Store::open(&config.state_dir())?;
        let client = HttpClient::new(&config.server_url, &config.token)?;
        Ok(SyncEngine {
            config,
            store,
            client,
            faults: Faults::default(),
            lease: None,
            lease_acquired_this_run: false,
            lease_persisted: false,
        })
    }

    pub fn with_faults(mut self, faults: Faults) -> SyncEngine {
        self.faults = faults;
        self
    }

    pub fn set_faults(&mut self, faults: Faults) {
        self.faults = faults;
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn status(&self) -> Result<StatusReport> {
        let branch_state = branch::inspect(&self.config.project_dir, &self.config.branch);
        let scan_report = scan::scan_project(&self.config.project_dir, self.store.state_dir())?;
        let cursor = self.store.get_cursor(STREAM_FILES)?.unwrap_or(Cursor {
            stream: STREAM_FILES.to_string(),
            last_applied_seq: 0,
            last_ack_seq: 0,
        });
        let local_files = scan_report
            .files
            .values()
            .map(|file| LocalFileView {
                path: file.path.clone(),
                sha256: file.sha256.clone(),
                size: file.size,
            })
            .collect();
        Ok(StatusReport {
            config: self.config.clone(),
            branch_state,
            cursor,
            local_files,
            baselines: self.store.all_path_states()?.into_values().collect(),
            pending: self.store.list_pending()?,
            conflicts: self.store.unresolved_conflicts()?,
            ack_log: self.store.ack_log()?,
            unfinished_applications: self.store.list_unfinished_applications()?.len(),
            schedule: ScheduleState::load(&self.store)?,
            lease: self.store.load_lease()?,
            sqlite_version: self.store.sqlite_version(),
            warnings: scan_report.warnings,
        })
    }

    pub fn schedule(&self) -> Result<ScheduleState> {
        ScheduleState::load(&self.store)
    }

    pub fn set_schedule_policy(&self, policy: Policy) -> Result<ScheduleState> {
        ScheduleState::set_policy(&self.store, policy)
    }

    pub fn record_enter(&self, delay_ms: u64) -> Result<ScheduleState> {
        ScheduleState::record_enter(&self.store, delay_ms)
    }

    pub fn is_due(&self) -> Result<bool> {
        Ok(self.schedule()?.is_due(now_epoch()))
    }

    pub fn lease_status(&self) -> Result<Option<Lease>> {
        self.store.load_lease()
    }

    /// 独立取得租约并持久化，供后续 sync 复用；不会在一轮同步结束时释放。
    pub fn lease_acquire(&mut self) -> Result<Lease> {
        if let Some(lease) = self.store.load_lease()? {
            self.lease = Some(lease.clone());
            self.lease_persisted = true;
            return Ok(lease);
        }
        let lease = self.acquire_lease_from_server()?;
        self.store.save_lease(&lease)?;
        self.lease = Some(lease.clone());
        self.lease_persisted = true;
        self.lease_acquired_this_run = false;
        Ok(lease)
    }

    pub fn lease_renew(&mut self) -> Result<Lease> {
        let current = self
            .store
            .load_lease()?
            .or_else(|| self.lease.clone())
            .ok_or_else(|| SyncError::Config("本机没有已保存的租约".to_string()))?;
        let path = format!(
            "/api/v1/workspaces/{}/lease/renew",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        let body = Value::object(vec![
            ("lease_id", Value::str(current.lease_id.clone())),
            ("fencing_token", Value::Int(current.fencing_token)),
        ]);
        let value = self.client.post_json(&path, &body)?;
        let lease = Lease::parse(&value)?;
        self.store.save_lease(&lease)?;
        self.lease = Some(lease.clone());
        self.lease_persisted = true;
        Ok(lease)
    }

    pub fn lease_release(&mut self) -> Result<Lease> {
        let current = self
            .store
            .load_lease()?
            .or_else(|| self.lease.clone())
            .ok_or_else(|| SyncError::Config("本机没有已保存的租约".to_string()))?;
        let path = format!(
            "/api/v1/workspaces/{}/lease/release",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        let body = Value::object(vec![
            ("lease_id", Value::str(current.lease_id.clone())),
            ("fencing_token", Value::Int(current.fencing_token)),
        ]);
        match self.client.post_json(&path, &body) {
            Ok(_) => {}
            Err(error)
                if matches!(
                    protocol::error_code(&error),
                    Some("lease_expired" | "lease_fenced" | "lease_required")
                ) =>
            {
                // 服务端已没有该租约（可能续租失败或已换主）；本机清除即可。
            }
            Err(error) => return Err(error),
        }
        self.store.clear_lease()?;
        self.lease = None;
        self.lease_persisted = false;
        self.lease_acquired_this_run = false;
        Ok(current)
    }

    pub fn list_conflicts(&self) -> Result<Vec<ConflictRecord>> {
        self.store.unresolved_conflicts()
    }

    pub fn resolve_conflict(
        &mut self,
        conflict_id: i64,
        action: &str,
        merged_file: Option<&Path>,
    ) -> Result<Value> {
        let conflict = self
            .store
            .get_conflict(conflict_id)?
            .ok_or_else(|| SyncError::Config(format!("冲突 {conflict_id} 不存在")))?;
        if conflict.resolved {
            return Err(SyncError::Config(format!(
                "冲突 {conflict_id} 已解决"
            )));
        }
        if action != "keep-local"
            && action != "keep-remote"
            && action != "merge"
            && action != "accept-delete"
        {
            return Err(SyncError::Config(format!(
                "未知冲突处理动作 {action}；可选 keep-local|keep-remote|merge|accept-delete"
            )));
        }
        let label = format!("resolve-{conflict_id}");
        match action {
            "keep-local" => {
                let local = self.local_state(&conflict.path)?;
                if !local.exists {
                    return Err(SyncError::Config(format!(
                        "本机文件 {} 不存在，无法保留本机版本",
                        conflict.path
                    )));
                }
            }
            "keep-remote" => {
                if conflict.remote_deleted {
                    self.backup_path(&label, &conflict.path)?;
                    self.delete_target(&conflict.path)?;
                } else {
                    let remote_copy = conflict.remote_copy.as_deref().ok_or_else(|| {
                        SyncError::Config(format!(
                            "冲突 {conflict_id} 缺少远端副本，无法保留远端"
                        ))
                    })?;
                    let remote_path = self.store.state_dir().join(remote_copy);
                    let bytes = fs::read(&remote_path).map_err(|error| {
                        SyncError::Config(format!(
                            "读取远端副本 {} 失败: {error}",
                            remote_path.display()
                        ))
                    })?;
                    if let Some(expected) = &conflict.remote_sha256 {
                        let actual = sha256_hex(&bytes);
                        if actual != *expected {
                            return Err(SyncError::Protocol(format!(
                                "远端副本哈希不符: {}",
                                conflict.path
                            )));
                        }
                    }
                    self.backup_path(&label, &conflict.path)?;
                    self.write_target(
                        &conflict.path,
                        &bytes,
                        conflict.remote_sha256.as_deref(),
                    )?;
                }
            }
            "merge" => {
                let merged_file = merged_file.ok_or_else(|| {
                    SyncError::Config("merge 需要 --file <合并结果文件>".to_string())
                })?;
                let bytes = fs::read(merged_file).map_err(|error| {
                    SyncError::Config(format!(
                        "读取合并结果 {} 失败: {error}",
                        merged_file.display()
                    ))
                })?;
                self.backup_path(&label, &conflict.path)?;
                self.write_target(&conflict.path, &bytes, None)?;
            }
            "accept-delete" => {
                if !conflict.remote_deleted {
                    return Err(SyncError::Config(format!(
                        "冲突 {conflict_id} 的远端文件仍存在，accept-delete 仅用于远端删除"
                    )));
                }
                self.backup_path(&label, &conflict.path)?;
                self.delete_target(&conflict.path)?;
            }
            _ => unreachable!(),
        }
        self.store.transaction(|store| {
            store.mark_conflict_resolved(conflict_id)?;
            store.delete_pending_for_path(&conflict.path)?;
            Ok(())
        })?;
        let local = self.local_state(&conflict.path).ok();
        Ok(Value::object(vec![
            ("resolved", Value::Bool(true)),
            ("conflict_id", Value::Int(conflict_id)),
            ("action", Value::str(action.to_string())),
            ("path", Value::str(conflict.path.clone())),
            (
                "local_sha256",
                option_string(&local.and_then(|state| state.sha256)),
            ),
            (
                "next_step",
                Value::str("运行 sync 以最新远端基线重新提交或确认"),
            ),
        ]))
    }

    pub fn sync_once(&mut self) -> Result<SyncReport> {
        self.sync_once_with_mode(false)
    }

    pub fn sync_once_manual(&mut self) -> Result<SyncReport> {
        self.sync_once_with_mode(true)
    }

    fn sync_once_with_mode(&mut self, manual: bool) -> Result<SyncReport> {
        let cursor_before = self
            .store
            .get_cursor(STREAM_FILES)?
            .map(|cursor| cursor.last_applied_seq)
            .unwrap_or(0);
        let ack_before = self
            .store
            .get_cursor(STREAM_FILES)?
            .map(|cursor| cursor.last_ack_seq)
            .unwrap_or(0);
        let mut report = SyncReport {
            cursor_before,
            cursor_after: cursor_before,
            ack_before,
            ack_after: ack_before,
            manual,
            ..SyncReport::default()
        };

        let branch_state = branch::inspect(&self.config.project_dir, &self.config.branch);
        if !branch_state.is_ok() {
            report.paused = true;
            report.paused_reason = branch_state.paused_reason();
            report.complete = false;
            self.refresh_report_counters(&mut report)?;
            return Ok(report);
        }

        match self.recover_applications() {
            Ok(recovered) => report.recoveries = recovered,
            Err(error) if is_transient(&error) => {
                report
                    .errors
                    .push(format!("恢复未完成应用记录遇到连接错误: {error}"));
                report.complete = false;
                self.refresh_report_counters(&mut report)?;
                return Ok(report);
            }
            Err(error) => return Err(error),
        }

        if self.store.get_cursor(STREAM_FILES)?.is_none() {
            match self.bootstrap_from_manifest(&mut report) {
                Ok(()) => {}
                Err(error) if is_transient(&error) => {
                    report.errors.push(error.to_string());
                    report.complete = false;
                    self.refresh_report_counters(&mut report)?;
                    return Ok(report);
                }
                Err(error) => return Err(error),
            }
        }

        let scan_report = scan::scan_project(&self.config.project_dir, self.store.state_dir())?;
        report.scanned = scan_report.files.len();
        report.warnings.extend(scan_report.warnings.clone());
        report.queued = self.queue_scan(&scan_report.files, &mut report)?;

        let flush_result = self.flush_uploads(&mut report);
        self.release_lease();
        flush_result?;

        let pull_result = self.pull_events(&mut report);
        if pull_result.is_err() {
            let _ = self.send_ack(&mut report);
        }
        pull_result?;

        self.refresh_report_counters(&mut report)?;
        report.complete = !report.paused && report.errors.is_empty();
        ScheduleState::mark_sync(&self.store, report.complete)?;
        Ok(report)
    }

    fn refresh_report_counters(&self, report: &mut SyncReport) -> Result<()> {
        if let Some(cursor) = self.store.get_cursor(STREAM_FILES)? {
            report.cursor_after = cursor.last_applied_seq;
            report.ack_after = cursor.last_ack_seq;
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // 初始 Manifest 基线
    // ------------------------------------------------------------------

    fn bootstrap_from_manifest(&self, report: &mut SyncReport) -> Result<()> {
        let manifest = self.fetch_manifest(None)?;
        if manifest.branch != self.config.branch {
            return Err(SyncError::Protocol(format!(
                "服务端登记分支 {} 与本地 {} 不符",
                manifest.branch, self.config.branch
            )));
        }
        let label = format!("bootstrap-{}", manifest.snapshot_seq);
        let mut states = Vec::new();
        let mut conflicts = Vec::new();
        for entry in &manifest.entries {
            scan::validate_rel_path(&entry.path)?;
            let target_bytes = if entry.deleted {
                None
            } else {
                let sha = entry
                    .sha256
                    .as_deref()
                    .ok_or_else(|| SyncError::Protocol("清单条目缺少 sha256".to_string()))?;
                Some(self.ensure_object(sha, entry.size)?)
            };
            let local = self.local_state(&entry.path)?;
            if entry.deleted {
                if local.exists {
                    let (local_copy, remote_copy, remote_deleted) =
                        self.persist_snapshot_conflict_copies(&label, &entry.path, &local, None)?;
                    conflicts.push(ConflictRecord {
                        id: 0,
                        workspace_id: self.config.workspace_id.clone(),
                        event_key: None,
                        path: entry.path.clone(),
                        local_sha256: local.sha256.clone(),
                        remote_sha256: None,
                        local_copy,
                        remote_copy,
                        remote_deleted,
                        reason: "bootstrap_local_file_vs_remote_delete".to_string(),
                        resolved: false,
                        created_at: now_epoch(),
                    });
                }
            } else if !local.exists {
                self.write_target(
                    &entry.path,
                    target_bytes.as_deref().unwrap(),
                    entry.sha256.as_deref(),
                )?;
            } else if local.sha256.as_deref() != entry.sha256.as_deref() {
                let (local_copy, remote_copy, remote_deleted) = self
                    .persist_snapshot_conflict_copies(
                        &label,
                        &entry.path,
                        &local,
                        target_bytes.as_deref(),
                    )?;
                conflicts.push(ConflictRecord {
                    id: 0,
                    workspace_id: self.config.workspace_id.clone(),
                    event_key: None,
                    path: entry.path.clone(),
                    local_sha256: local.sha256.clone(),
                    remote_sha256: entry.sha256.clone(),
                    local_copy,
                    remote_copy,
                    remote_deleted,
                    reason: "bootstrap_local_diverged".to_string(),
                    resolved: false,
                    created_at: now_epoch(),
                });
            }
            states.push(PathState {
                path: entry.path.clone(),
                version: entry.version,
                sha256: entry.sha256.clone(),
                size: entry.size,
                deleted: entry.deleted,
            });
        }
        self.store.transaction(|store| {
            for state in &states {
                store.upsert_path_state(state)?;
            }
            for conflict in &conflicts {
                store.insert_conflict(conflict)?;
            }
            store.set_snapshot_cursor(STREAM_FILES, manifest.snapshot_seq)?;
            Ok(())
        })?;
        report.conflicts += conflicts.len();
        self.send_ack(report)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // 本地扫描 → 待传队列
    // ------------------------------------------------------------------

    fn queue_scan(
        &self,
        files: &BTreeMap<String, ScannedFile>,
        report: &mut SyncReport,
    ) -> Result<usize> {
        let baselines = self.store.all_path_states()?;
        let mut queued = 0usize;
        let mut paths = files.keys().cloned().collect::<Vec<_>>();
        for path in baselines.keys() {
            if !files.contains_key(path) {
                paths.push(path.clone());
            }
        }
        paths.sort();
        paths.dedup();

        for path in paths {
            if self.store.has_unresolved_conflict(&path)? {
                report
                    .warnings
                    .push(format!("路径 {path} 有未解决冲突，暂不生成待传任务"));
                continue;
            }
            if let Some(existing) = self.store.pending_for_path(&path)? {
                if existing.attempts > 0 || existing.status != "pending" {
                    report.warnings.push(format!(
                        "路径 {path} 仍有待核对任务 {}（{}），暂不覆盖",
                        existing.operation_id, existing.status
                    ));
                    continue;
                }
            }
            let baseline = baselines.get(&path);
            let file = files.get(&path);
            let (op_type, base_version, sha256, size) = match (baseline, file) {
                (None, Some(file)) => (OpType::Created, 0, Some(file.sha256.clone()), file.size),
                (Some(state), Some(file)) if state.deleted => (
                    OpType::Created,
                    state.version,
                    Some(file.sha256.clone()),
                    file.size,
                ),
                (Some(state), Some(file))
                    if state.deleted || state.sha256.as_deref() != Some(file.sha256.as_str()) =>
                {
                    (
                        OpType::Updated,
                        state.version,
                        Some(file.sha256.clone()),
                        file.size,
                    )
                }
                (Some(state), None) if !state.deleted => (OpType::Deleted, state.version, None, 0),
                _ => continue,
            };

            let operation_id = generated_operation_id(
                &self.config.workspace_id,
                &self.config.device_id,
                &self.config.branch,
                op_type,
                &path,
                base_version,
                sha256.as_deref(),
            );
            let operation = Operation {
                operation_id: operation_id.clone(),
                device_id: self.config.device_id.clone(),
                branch: self.config.branch.clone(),
                op_type,
                path: path.clone(),
                from_path: None,
                from_base_version: None,
                base_version,
                sha256: sha256.clone(),
                size: size as i64,
            };
            let request_digest = operation.request_digest(&self.config.workspace_id);
            if let Some(sha) = &sha256 {
                let scanned = ScannedFile {
                    path: path.clone(),
                    sha256: sha.clone(),
                    size,
                };
                if let Err(error) =
                    scan::copy_to_outbox(&self.config.project_dir, self.store.state_dir(), &scanned)
                {
                    report.warnings.push(error.to_string());
                    continue;
                }
            }
            let pending = PendingUpload {
                operation_id,
                workspace_id: self.config.workspace_id.clone(),
                device_id: self.config.device_id.clone(),
                branch: self.config.branch.clone(),
                op_type: op_type.as_str().to_string(),
                path,
                from_path: None,
                from_base_version: None,
                base_version,
                sha256,
                size: size as i64,
                request_digest,
                status: "pending".to_string(),
                attempts: 0,
                last_error: None,
                created_at: now_epoch(),
                updated_at: now_epoch(),
            };
            if self.store.queue_pending(&pending)? {
                queued += 1;
            }
        }
        Ok(queued)
    }

    // ------------------------------------------------------------------
    // 待传队列 → 服务端
    // ------------------------------------------------------------------

    fn flush_uploads(&mut self, report: &mut SyncReport) -> Result<()> {
        let pending = self
            .store
            .list_pending()?
            .into_iter()
            .filter(|pending| pending.status == "pending" || pending.status == "awaiting_receipt")
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return Ok(());
        }
        match self.ensure_lease() {
            Ok(lease) => {
                self.lease = Some(lease);
            }
            Err(error) if protocol::error_code(&error) == Some("lease_held") => {
                report
                    .errors
                    .push(format!("写入权不可用（lease_held），待传任务保留: {error}"));
                return Ok(());
            }
            Err(error) if is_transient(&error) => {
                report
                    .errors
                    .push(format!("获取写租约失败，待传任务保留: {error}"));
                return Ok(());
            }
            Err(error) => return Err(error),
        }

        for pending_op in pending {
            if pending_op.status == "conflict" || pending_op.status == "blocked" {
                continue;
            }
            report.uploads_attempted += 1;
            if let Some(sha) = &pending_op.sha256 {
                let object_path = scan::outbox_path(self.store.state_dir(), sha);
                let bytes = match fs::read(&object_path) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        report.warnings.push(format!(
                            "待传内容 {} 不在 outbox（{error}），跳过本轮",
                            pending_op.operation_id
                        ));
                        continue;
                    }
                };
                let actual = sha256_hex(&bytes);
                if actual != *sha {
                    return Err(SyncError::Protocol(format!(
                        "outbox 内容哈希不符: {}",
                        pending_op.operation_id
                    )));
                }
                if let Err(error) = self.upload_object(sha, &bytes) {
                    if is_transient(&error) {
                        self.store
                            .mark_pending_retry(&pending_op.operation_id, &error.to_string())?;
                        report.errors.push(format!(
                            "上传对象失败，保留待传任务 {}: {error}",
                            pending_op.operation_id
                        ));
                        return Ok(());
                    }
                    return Err(error);
                }
            }

            let operation = Operation {
                operation_id: pending_op.operation_id.clone(),
                device_id: pending_op.device_id.clone(),
                branch: pending_op.branch.clone(),
                op_type: OpType::parse(&pending_op.op_type)
                    .ok_or_else(|| SyncError::Protocol("未知待传类型".to_string()))?,
                path: pending_op.path.clone(),
                from_path: pending_op.from_path.clone(),
                from_base_version: pending_op.from_base_version,
                base_version: pending_op.base_version,
                sha256: pending_op.sha256.clone(),
                size: pending_op.size,
            };
            let lease = match &self.lease {
                Some(lease) => lease.clone(),
                None => return Err(SyncError::Protocol("缺少租约".to_string())),
            };
            let body = operation.request_body(&lease);
            let path = format!(
                "/api/v1/workspaces/{}/files/operations",
                crate::http::encode_segment(&self.config.workspace_id)
            );
            match self.client.post_json(&path, &body) {
                Ok(value) => {
                    let (_replayed, receipt) = protocol::parse_submit_response(&value)?;
                    if receipt.request_digest != pending_op.request_digest {
                        self.record_upload_conflict(
                            &pending_op,
                            "request_digest_mismatch",
                            receipt.sha256.clone(),
                            receipt.deleted,
                            "回执摘要不符",
                        )?;
                        report.conflicts += 1;
                        continue;
                    }
                    self.store.transaction(|store| {
                        store.save_receipt(
                            &receipt.operation_id,
                            &receipt.request_digest,
                            &receipt.stream,
                            receipt.seq,
                            &value.serialize(),
                        )?;
                        store.upsert_path_state(&PathState {
                            path: receipt.path.clone(),
                            version: receipt.new_version,
                            sha256: receipt.sha256.clone(),
                            size: receipt.size,
                            deleted: receipt.deleted,
                        })?;
                        store.delete_pending(&pending_op.operation_id)?;
                        Ok(())
                    })?;
                    report.uploads_committed += 1;
                }
                Err(error) => {
                    let code = protocol::error_code(&error).unwrap_or("");
                    match code {
                        "lease_expired" | "lease_fenced" | "lease_required" => {
                            self.lease = None;
                            if self.lease_persisted {
                                self.store.clear_lease()?;
                                self.lease_persisted = false;
                            }
                            match self.ensure_lease() {
                                Ok(lease) => {
                                    self.lease = Some(lease);
                                    self.store.mark_pending_status(
                                        &pending_op.operation_id,
                                        "pending",
                                        Some(&error.to_string()),
                                    )?;
                                    report.errors.push(format!(
                                        "租约失效，已重新取得，下一轮重试 {}",
                                        pending_op.operation_id
                                    ));
                                    return Ok(());
                                }
                                Err(lease_error) => {
                                    report.errors.push(format!(
                                        "重新取得租约失败，待传任务保留: {lease_error}"
                                    ));
                                    return Ok(());
                                }
                            }
                        }
                        "operation_id_conflict" => {
                            let details = protocol::error_details(&error)
                                .cloned()
                                .unwrap_or(Value::Null);
                            let result =
                                details.get("receipt").and_then(|value| value.get("result"));
                            let remote_sha = result.and_then(|value| value.string_field("sha256"));
                            let remote_deleted = result
                                .and_then(|value| value.bool_field("deleted"))
                                .unwrap_or(false);
                            self.record_upload_conflict(
                                &pending_op,
                                "operation_id_conflict",
                                remote_sha,
                                remote_deleted,
                                "operation_id_conflict",
                            )?;
                            report.conflicts += 1;
                        }
                        "base_version_mismatch" => {
                            let details = protocol::error_details(&error)
                                .cloned()
                                .unwrap_or(Value::Null);
                            let current = details.get("current");
                            let remote_sha = current.and_then(|value| value.string_field("sha256"));
                            let remote_deleted = current
                                .and_then(|value| value.bool_field("deleted"))
                                .unwrap_or(false);
                            self.record_upload_conflict(
                                &pending_op,
                                "base_version_mismatch",
                                remote_sha,
                                remote_deleted,
                                "base_version_mismatch",
                            )?;
                            report.conflicts += 1;
                        }
                        "branch_mismatch" => {
                            report.paused = true;
                            report.paused_reason = Some("server_branch_mismatch".to_string());
                            report.errors.push(error.to_string());
                            return Ok(());
                        }
                        "object_missing" => {
                            self.store
                                .mark_pending_retry(&pending_op.operation_id, &error.to_string())?;
                            report.errors.push(format!(
                                "对象尚未就绪，下一轮重传对象后重试 {}",
                                pending_op.operation_id
                            ));
                            return Ok(());
                        }
                        _ => {
                            if is_transient(&error) {
                                self.store.mark_pending_retry(
                                    &pending_op.operation_id,
                                    &error.to_string(),
                                )?;
                                report.errors.push(format!(
                                    "提交失败，保留待传任务 {}: {error}",
                                    pending_op.operation_id
                                ));
                                return Ok(());
                            }
                            self.store.mark_pending_status(
                                &pending_op.operation_id,
                                "blocked",
                                Some(&error.to_string()),
                            )?;
                            report.errors.push(format!(
                                "提交被拒绝，待传任务置为 blocked {}: {error}",
                                pending_op.operation_id
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn upload_object(&self, sha: &str, bytes: &[u8]) -> Result<()> {
        validate_sha(sha)?;
        let path = format!(
            "/api/v1/workspaces/{}/objects/{}",
            crate::http::encode_segment(&self.config.workspace_id),
            sha
        );
        let response = self.client.put_bytes(&path, bytes)?;
        if let Some(response_sha) = response.string_field("sha256") {
            if response_sha != sha {
                return Err(SyncError::Protocol("对象上传响应哈希不符".to_string()));
            }
        }
        Ok(())
    }

    fn ensure_lease(&mut self) -> Result<Lease> {
        if let Some(lease) = &self.lease {
            return Ok(lease.clone());
        }
        if let Some(lease) = self.store.load_lease()? {
            self.lease = Some(lease.clone());
            self.lease_persisted = true;
            return Ok(lease);
        }
        let lease = self.acquire_lease_from_server()?;
        self.lease = Some(lease.clone());
        self.lease_acquired_this_run = true;
        Ok(lease)
    }

    fn acquire_lease_from_server(&self) -> Result<Lease> {
        let path = format!(
            "/api/v1/workspaces/{}/lease/acquire",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        let body = Value::object(vec![
            ("branch", Value::str(self.config.branch.clone())),
            ("ttl_seconds", Value::Int(30)),
        ]);
        let value = self.client.post_json(&path, &body)?;
        Lease::parse(&value)
    }

    fn release_lease(&mut self) {
        if self.lease_persisted {
            self.lease = None;
            return;
        }
        if !self.lease_acquired_this_run {
            self.lease = None;
            return;
        }
        if let Some(lease) = self.lease.take() {
            let path = format!(
                "/api/v1/workspaces/{}/lease/release",
                crate::http::encode_segment(&self.config.workspace_id)
            );
            let body = Value::object(vec![
                ("lease_id", Value::str(lease.lease_id)),
                ("fencing_token", Value::Int(lease.fencing_token)),
            ]);
            let _ = self.client.post_json(&path, &body);
        }
        self.lease_acquired_this_run = false;
    }

    // ------------------------------------------------------------------
    // 事件拉取、应用、ACK
    // ------------------------------------------------------------------

    fn pull_events(&mut self, report: &mut SyncReport) -> Result<()> {
        loop {
            let cursor = self.store.ensure_cursor(STREAM_FILES)?.last_applied_seq;
            let path = format!(
                "/api/v1/workspaces/{}/events?stream=files&after_seq={}&limit=100",
                crate::http::encode_segment(&self.config.workspace_id),
                cursor
            );
            let value = match self.client.get_json(&path) {
                Ok(value) => value,
                Err(error) if protocol::error_code(&error) == Some("history_expired") => {
                    let details = protocol::error_details(&error)
                        .cloned()
                        .unwrap_or(Value::Null);
                    match self.reconcile_snapshot(&details, report) {
                        Ok(()) => {}
                        Err(reconcile_error) if is_transient(&reconcile_error) => {
                            report.errors.push(format!(
                                "快照对账遇到连接错误，保留游标待重试: {reconcile_error}"
                            ));
                            return Ok(());
                        }
                        Err(reconcile_error) => return Err(reconcile_error),
                    }
                    continue;
                }
                Err(error) if is_transient(&error) => {
                    report.errors.push(format!("拉取事件失败: {error}"));
                    return Ok(());
                }
                Err(error) => return Err(error),
            };
            let events = value
                .get("events")
                .and_then(|events| events.as_array())
                .ok_or_else(|| SyncError::Protocol("事件响应缺少 events".to_string()))?;
            if events.is_empty() {
                break;
            }
            let mut progressed = false;
            let mut transient_stop = false;
            for event_value in events {
                let event = protocol::parse_event(event_value, &self.config.workspace_id)?;
                let current = self.store.ensure_cursor(STREAM_FILES)?.last_applied_seq;
                if event.seq <= current {
                    report.events_skipped += 1;
                    continue;
                }
                if event.seq != current + 1 {
                    return Err(SyncError::Protocol(format!(
                        "事件序号不连续：游标 {current}，收到 {}",
                        event.seq
                    )));
                }
                let outcome = match self.apply_event(&event) {
                    Ok(outcome) => outcome,
                    Err(error) if is_transient(&error) => {
                        report.errors.push(format!(
                            "应用事件 {} 遇到连接错误，游标停在 {current}: {error}",
                            event.seq
                        ));
                        transient_stop = true;
                        break;
                    }
                    Err(error) => return Err(error),
                };
                match outcome {
                    ApplyOutcome::Applied => {
                        report.events_applied += 1;
                        progressed = true;
                    }
                    ApplyOutcome::Conflicted => {
                        report.events_applied += 1;
                        report.conflicts += 1;
                        progressed = true;
                    }
                    ApplyOutcome::AlreadyApplied => {
                        report.events_skipped += 1;
                    }
                }
            }
            if transient_stop {
                self.send_ack(report)?;
                return Ok(());
            }
            if !progressed {
                break;
            }
            self.send_ack(report)?;
            let has_more = value.bool_field("has_more").unwrap_or(false);
            if !has_more {
                break;
            }
        }
        self.send_ack(report)?;
        Ok(())
    }

    fn apply_event(&self, event: &protocol::Event) -> Result<ApplyOutcome> {
        let event_key = event.event_key();
        if let Some(existing) = self.store.get_application(&event_key)? {
            if existing.phase == "completed" || existing.phase == "conflicted" {
                let cursor = self.store.ensure_cursor(STREAM_FILES)?.last_applied_seq;
                if cursor >= existing.event_seq {
                    return Ok(ApplyOutcome::AlreadyApplied);
                }
                self.store
                    .advance_cursor(&existing.stream, existing.event_seq)?;
                return Ok(ApplyOutcome::AlreadyApplied);
            }
            return self.resume_application(&existing);
        }

        let baseline = self.store.get_path_state(&event.path)?;
        let expected_exists = event.base_version > 0;
        let expected_sha256 = match &baseline {
            Some(state) if state.version == event.base_version && !state.deleted => {
                state.sha256.clone()
            }
            _ if event.base_version == 0 => None,
            _ => None,
        };
        let app = ApplicationRecord {
            event_key: event_key.clone(),
            workspace_id: self.config.workspace_id.clone(),
            stream: event.stream.clone(),
            event_id: event.event_id.clone(),
            event_seq: event.seq,
            path: event.path.clone(),
            event_json: event.raw.serialize(),
            expected_exists,
            expected_version: if event.base_version > 0 {
                Some(event.base_version)
            } else {
                None
            },
            expected_sha256,
            target_exists: !event.deleted,
            target_version: event.new_version,
            target_sha256: event.sha256.clone(),
            target_size: event.size,
            phase: "prepared".to_string(),
            local_copy: None,
            remote_copy: None,
            conflict_remote_deleted: false,
        };
        self.store.insert_application(&app)?;
        let stored = self
            .store
            .get_application(&event_key)?
            .ok_or_else(|| SyncError::Sqlite("应用记录写入后丢失".to_string()))?;
        self.resume_application(&stored)
    }

    fn resume_application(&self, app: &ApplicationRecord) -> Result<ApplyOutcome> {
        let event = self.event_from_application(app)?;
        if event.event_type == OpType::Renamed {
            return self.resume_rename(app, &event);
        }
        if self.faults.write_failure {
            return Err(SyncError::FaultInjected("write_failure"));
        }
        let target_bytes = if app.target_exists {
            let sha = app
                .target_sha256
                .as_deref()
                .ok_or_else(|| SyncError::Protocol("目标缺少 sha256".to_string()))?;
            Some(self.ensure_object(sha, app.target_size)?)
        } else {
            None
        };
        let local = self.local_state(&app.path)?;

        if app.target_exists {
            if let (true, Some(local_sha)) = (local.exists, local.sha256.as_deref()) {
                if Some(local_sha) == app.target_sha256.as_deref() {
                    self.finalize_application(app, "completed", None, None, None)?;
                    return Ok(ApplyOutcome::Applied);
                }
            }
        } else if !local.exists {
            self.finalize_application(app, "completed", None, None, None)?;
            return Ok(ApplyOutcome::Applied);
        }

        let expected_matches = if app.expected_exists {
            local.exists
                && app.expected_sha256.is_some()
                && local.sha256.as_deref() == app.expected_sha256.as_deref()
        } else {
            !local.exists
        };

        if expected_matches {
            if let Some(bytes) = &target_bytes {
                self.backup_target(app)?;
                self.write_target(&app.path, bytes, app.target_sha256.as_deref())?;
            } else {
                self.backup_target(app)?;
                self.delete_target(&app.path)?;
            }
            if self.faults.after_file_write_before_cursor_commit {
                self.store
                    .update_application_phase(&app.event_key, "file_written", None, None)?;
                return Err(SyncError::FaultInjected(
                    "after_file_write_before_cursor_commit",
                ));
            }
            self.finalize_application(app, "completed", None, None, None)?;
            return Ok(ApplyOutcome::Applied);
        }

        let (local_copy, remote_copy, remote_deleted) =
            self.persist_conflict_copies(app, target_bytes.as_deref())?;
        let conflict = ConflictRecord {
            id: 0,
            workspace_id: self.config.workspace_id.clone(),
            event_key: Some(app.event_key.clone()),
            path: app.path.clone(),
            local_sha256: local.sha256.clone(),
            remote_sha256: app.target_sha256.clone(),
            local_copy: local_copy.clone(),
            remote_copy: remote_copy.clone(),
            remote_deleted,
            reason: "local_diverged_from_expected_base".to_string(),
            resolved: false,
            created_at: now_epoch(),
        };
        self.finalize_application(
            app,
            "conflicted",
            local_copy.as_deref(),
            remote_copy.as_deref(),
            Some(conflict),
        )?;
        Ok(ApplyOutcome::Conflicted)
    }

    fn event_from_application(&self, app: &ApplicationRecord) -> Result<protocol::Event> {
        let value = Value::parse(&app.event_json).map_err(SyncError::Json)?;
        protocol::parse_event(&value, &self.config.workspace_id)
    }

    /// 重命名事件同时登记目标路径与源路径墓碑；两者在同一事务内提交后才推进游标。
    fn resume_rename(
        &self,
        app: &ApplicationRecord,
        event: &protocol::Event,
    ) -> Result<ApplyOutcome> {
        if self.faults.write_failure {
            return Err(SyncError::FaultInjected("write_failure"));
        }
        let from_path = event
            .from_path
            .as_deref()
            .ok_or_else(|| SyncError::Protocol("重命名事件缺少 from_path".to_string()))?;
        let from_new_version = event
            .from_new_version
            .ok_or_else(|| SyncError::Protocol("重命名事件缺少 from_new_version".to_string()))?;
        if from_path == app.path || app.path.starts_with(&format!("{from_path}/")) {
            return Err(SyncError::Protocol(format!(
                "重命名目标 {} 不能位于源路径 {} 内",
                app.path, from_path
            )));
        }
        let target_bytes = if app.target_exists {
            let sha = app
                .target_sha256
                .as_deref()
                .ok_or_else(|| SyncError::Protocol("目标缺少 sha256".to_string()))?;
            Some(self.ensure_object(sha, app.target_size)?)
        } else {
            None
        };
        let target_local = self.local_state(&app.path)?;
        let source_local = self.local_state(from_path)?;
        let source_baseline = self.store.get_path_state(from_path)?;
        let source_expected_sha = match &source_baseline {
            Some(state) if !state.deleted && Some(state.version) == event.from_base_version => {
                state.sha256.clone()
            }
            _ => None,
        };

        let mut wrote = false;
        let mut conflicts = Vec::new();
        let mut target_conflicted = false;
        let mut source_conflicted = false;

        let target_done = app.target_exists
            && target_local.exists
            && target_local.sha256.as_deref() == app.target_sha256.as_deref();
        let target_absent_done = !app.target_exists && !target_local.exists;
        if !target_done && !target_absent_done {
            let target_expected_matches = if app.expected_exists {
                target_local.exists
                    && app.expected_sha256.is_some()
                    && target_local.sha256.as_deref() == app.expected_sha256.as_deref()
            } else {
                !target_local.exists
            };
            if target_expected_matches {
                self.backup_target(app)?;
                if let Some(bytes) = &target_bytes {
                    self.write_target(&app.path, bytes, app.target_sha256.as_deref())?;
                } else {
                    self.delete_target(&app.path)?;
                }
                wrote = true;
            } else {
                let label = format!("event-{}-target", app.event_seq);
                let (local_copy, remote_copy, remote_deleted) = self
                    .persist_snapshot_conflict_copies(
                        &label,
                        &app.path,
                        &target_local,
                        target_bytes.as_deref(),
                    )?;
                conflicts.push(ConflictRecord {
                    id: 0,
                    workspace_id: self.config.workspace_id.clone(),
                    event_key: Some(app.event_key.clone()),
                    path: app.path.clone(),
                    local_sha256: target_local.sha256.clone(),
                    remote_sha256: app.target_sha256.clone(),
                    local_copy,
                    remote_copy,
                    remote_deleted,
                    reason: "rename_target_diverged".to_string(),
                    resolved: false,
                    created_at: now_epoch(),
                });
                target_conflicted = true;
            }
        }

        if source_local.exists {
            let source_matches_target =
                source_local.sha256.as_deref() == app.target_sha256.as_deref();
            let source_matches_expected = source_expected_sha.is_some()
                && source_local.sha256.as_deref() == source_expected_sha.as_deref();
            if source_matches_target || source_matches_expected {
                self.backup_path(&format!("event-{}-source", app.event_seq), from_path)?;
                self.delete_target(from_path)?;
                wrote = true;
            } else {
                let label = format!("event-{}-source", app.event_seq);
                let (local_copy, remote_copy, remote_deleted) =
                    self.persist_snapshot_conflict_copies(&label, from_path, &source_local, None)?;
                conflicts.push(ConflictRecord {
                    id: 0,
                    workspace_id: self.config.workspace_id.clone(),
                    event_key: Some(app.event_key.clone()),
                    path: from_path.to_string(),
                    local_sha256: source_local.sha256.clone(),
                    remote_sha256: None,
                    local_copy,
                    remote_copy,
                    remote_deleted,
                    reason: "rename_source_diverged".to_string(),
                    resolved: false,
                    created_at: now_epoch(),
                });
                source_conflicted = true;
            }
        }

        if wrote && self.faults.after_file_write_before_cursor_commit {
            self.store
                .update_application_phase(&app.event_key, "file_written", None, None)?;
            return Err(SyncError::FaultInjected(
                "after_file_write_before_cursor_commit",
            ));
        }
        let phase = if target_conflicted || source_conflicted {
            "conflicted"
        } else {
            "completed"
        };
        self.finalize_rename(app, from_path, from_new_version, phase, &conflicts)?;
        Ok(if target_conflicted || source_conflicted {
            ApplyOutcome::Conflicted
        } else {
            ApplyOutcome::Applied
        })
    }

    fn finalize_rename(
        &self,
        app: &ApplicationRecord,
        from_path: &str,
        from_new_version: i64,
        phase: &str,
        conflicts: &[ConflictRecord],
    ) -> Result<()> {
        self.store.transaction(|store| {
            store.update_application_phase(&app.event_key, phase, None, None)?;
            for conflict in conflicts {
                store.insert_conflict(conflict)?;
            }
            store.upsert_path_state(&PathState {
                path: app.path.clone(),
                version: app.target_version,
                sha256: app.target_sha256.clone(),
                size: app.target_size,
                deleted: !app.target_exists,
            })?;
            store.upsert_path_state(&PathState {
                path: from_path.to_string(),
                version: from_new_version,
                sha256: None,
                size: 0,
                deleted: true,
            })?;
            store.advance_cursor(&app.stream, app.event_seq)?;
            Ok(())
        })
    }

    fn recover_applications(&self) -> Result<usize> {
        let unfinished = self.store.list_unfinished_applications()?;
        let mut recovered = 0usize;
        for app in unfinished {
            let cursor = self.store.ensure_cursor(STREAM_FILES)?.last_applied_seq;
            if app.event_seq <= cursor {
                continue;
            }
            if app.event_seq != cursor + 1 {
                break;
            }
            self.resume_application(&app)?;
            recovered += 1;
        }
        Ok(recovered)
    }

    fn finalize_application(
        &self,
        app: &ApplicationRecord,
        phase: &str,
        local_copy: Option<&str>,
        remote_copy: Option<&str>,
        conflict: Option<ConflictRecord>,
    ) -> Result<()> {
        self.store.transaction(|store| {
            store.update_application_phase(&app.event_key, phase, local_copy, remote_copy)?;
            if let Some(conflict) = &conflict {
                store.insert_conflict(conflict)?;
            }
            store.upsert_path_state(&PathState {
                path: app.path.clone(),
                version: app.target_version,
                sha256: app.target_sha256.clone(),
                size: app.target_size,
                deleted: !app.target_exists,
            })?;
            store.advance_cursor(&app.stream, app.event_seq)?;
            Ok(())
        })
    }

    fn send_ack(&self, report: &mut SyncReport) -> Result<()> {
        if let Some(code) = self.store.get_meta("ack_blocked")? {
            report.errors.push(format!(
                "ACK 已被阻止（{code}），需要人工核对游标后清除状态"
            ));
            return Ok(());
        }
        let cursor = self.store.ensure_cursor(STREAM_FILES)?;
        if cursor.last_applied_seq <= cursor.last_ack_seq {
            report.ack_after = cursor.last_ack_seq;
            return Ok(());
        }
        let path = format!(
            "/api/v1/workspaces/{}/ack",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        let body = Value::object(vec![
            ("stream", Value::str(STREAM_FILES)),
            ("last_ack_seq", Value::Int(cursor.last_applied_seq)),
        ]);
        match self.client.post_json(&path, &body) {
            Ok(value) => {
                let previous = value.int_field("previous_ack_seq");
                let advanced = value.bool_field("advanced").unwrap_or(true);
                let head = value.int_field("head_seq");
                self.store
                    .set_cursor_ack(STREAM_FILES, cursor.last_applied_seq)?;
                self.store.insert_ack_log(
                    STREAM_FILES,
                    cursor.last_applied_seq,
                    previous,
                    advanced,
                    head,
                )?;
                report.ack_after = cursor.last_applied_seq;
                // 同一轮中较早的 ACK 失败若已被后续成功 ACK 覆盖，保留为警告，
                // 不再让它把最终报告标记为失败。
                let mut recovered = Vec::new();
                report.errors.retain(|message| {
                    if message.starts_with("发送 ACK ") {
                        recovered.push(message.clone());
                        false
                    } else {
                        true
                    }
                });
                for message in recovered {
                    report
                        .warnings
                        .push(format!("{message}；后续 ACK 已成功"));
                }
                Ok(())
            }
            Err(error) => {
                let code = protocol::error_code(&error).unwrap_or("");
                if matches!(code, "ack_regression" | "ack_ahead") {
                    self.store.set_meta("ack_blocked", code)?;
                }
                report.errors.push(format!(
                    "发送 ACK {} 失败: {error}",
                    cursor.last_applied_seq
                ));
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------------
    // 固定快照对账
    // ------------------------------------------------------------------

    fn reconcile_snapshot(&self, details: &Value, report: &mut SyncReport) -> Result<()> {
        let snapshot = details
            .get("snapshot")
            .ok_or_else(|| SyncError::Protocol("410 缺少 snapshot".to_string()))?;
        let snapshot_id = snapshot
            .string_field("snapshot_id")
            .ok_or_else(|| SyncError::Protocol("快照缺少 snapshot_id".to_string()))?;
        let snapshot_seq = snapshot
            .int_field("snapshot_seq")
            .ok_or_else(|| SyncError::Protocol("快照缺少 snapshot_seq".to_string()))?;
        let cursor = self.store.ensure_cursor(STREAM_FILES)?.last_applied_seq;
        if snapshot_seq < cursor {
            return Err(SyncError::Protocol(format!(
                "快照序号 {snapshot_seq} 早于本机游标 {cursor}"
            )));
        }
        let manifest_url = snapshot.string_field("manifest_url");
        let manifest = match manifest_url {
            Some(url) => self.fetch_manifest_by_url(&url, Some(&snapshot_id))?,
            None => self.fetch_manifest(Some(&snapshot_id))?,
        };
        if manifest.snapshot_id != snapshot_id {
            return Err(SyncError::Protocol(format!(
                "快照 ID 不一致：410 为 {snapshot_id}，清单为 {}",
                manifest.snapshot_id
            )));
        }
        if manifest.snapshot_seq != snapshot_seq {
            return Err(SyncError::Protocol(format!(
                "快照序号不一致：410 为 {snapshot_seq}，清单为 {}",
                manifest.snapshot_seq
            )));
        }
        let label = format!("snapshot-{snapshot_seq}");
        let mut states = Vec::new();
        let mut conflicts = Vec::new();
        for entry in &manifest.entries {
            scan::validate_rel_path(&entry.path)?;
            let target_bytes = if entry.deleted {
                None
            } else {
                let sha = entry
                    .sha256
                    .as_deref()
                    .ok_or_else(|| SyncError::Protocol("清单条目缺少 sha256".to_string()))?;
                Some(self.ensure_object(sha, entry.size)?)
            };
            let local = self.local_state(&entry.path)?;
            let baseline = self.store.get_path_state(&entry.path)?;
            let baseline_matches_local = match &baseline {
                Some(state) if state.deleted => !local.exists,
                Some(state) => local.exists && local.sha256.as_deref() == state.sha256.as_deref(),
                None => false,
            };
            let mut conflict_reason: Option<&str> = None;
            if entry.deleted {
                if local.exists {
                    if baseline_matches_local {
                        self.backup_snapshot(&label, &entry.path)?;
                        self.delete_target(&entry.path)?;
                    } else {
                        conflict_reason = Some("local_file_vs_remote_delete");
                    }
                }
            } else if !local.exists || local.sha256.as_deref() != entry.sha256.as_deref() {
                let no_baseline_create = baseline.is_none() && !local.exists;
                if baseline_matches_local || no_baseline_create {
                    if local.exists {
                        self.backup_snapshot(&label, &entry.path)?;
                    }
                    self.write_target(
                        &entry.path,
                        target_bytes.as_deref().unwrap(),
                        entry.sha256.as_deref(),
                    )?;
                } else {
                    conflict_reason = Some("local_diverged_during_snapshot");
                }
            }
            if let Some(reason) = conflict_reason {
                let (local_copy, remote_copy, remote_deleted) = self
                    .persist_snapshot_conflict_copies(
                        &label,
                        &entry.path,
                        &local,
                        target_bytes.as_deref(),
                    )?;
                conflicts.push(ConflictRecord {
                    id: 0,
                    workspace_id: self.config.workspace_id.clone(),
                    event_key: None,
                    path: entry.path.clone(),
                    local_sha256: local.sha256.clone(),
                    remote_sha256: entry.sha256.clone(),
                    local_copy,
                    remote_copy,
                    remote_deleted,
                    reason: reason.to_string(),
                    resolved: false,
                    created_at: now_epoch(),
                });
            }
            states.push(PathState {
                path: entry.path.clone(),
                version: entry.version,
                sha256: entry.sha256.clone(),
                size: entry.size,
                deleted: entry.deleted,
            });
        }
        self.store.transaction(|store| {
            for state in &states {
                store.upsert_path_state(state)?;
            }
            for conflict in &conflicts {
                store.insert_conflict(conflict)?;
            }
            store.set_snapshot_cursor(STREAM_FILES, snapshot_seq)?;
            store.set_meta("last_snapshot_id", &snapshot_id)?;
            store.set_meta("last_snapshot_seq", &snapshot_seq.to_string())?;
            Ok(())
        })?;
        report.conflicts += conflicts.len();
        self.send_ack(report)?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Manifest
    // ------------------------------------------------------------------

    fn fetch_manifest(&self, snapshot_id: Option<&str>) -> Result<Manifest> {
        let mut url = format!(
            "/api/v1/workspaces/{}/manifest",
            crate::http::encode_segment(&self.config.workspace_id)
        );
        if let Some(snapshot_id) = snapshot_id {
            url.push_str(&format!(
                "?snapshot_id={}",
                crate::http::encode_segment(snapshot_id)
            ));
        }
        self.fetch_manifest_by_url(&url, snapshot_id)
    }

    fn fetch_manifest_by_url(&self, url: &str, expected_id: Option<&str>) -> Result<Manifest> {
        let mut entries = Vec::new();
        let base_url = url.to_string();
        let mut page_cursor: Option<String> = None;
        let mut expected_snapshot = expected_id.map(|s| s.to_string());
        let mut snapshot_id = String::new();
        let mut snapshot_seq = None;
        let mut branch: Option<String> = None;
        loop {
            let request_url = match &page_cursor {
                Some(cursor) => url_with_cursor(&base_url, cursor),
                None => base_url.clone(),
            };
            let value = self.client.get_json(&request_url)?;
            if let Some(workspace) = value.string_field("workspace_id") {
                if workspace != self.config.workspace_id {
                    return Err(SyncError::Protocol(format!(
                        "清单工作区 {workspace} 与 {} 不符",
                        self.config.workspace_id
                    )));
                }
            }
            let page_id = value
                .string_field("snapshot_id")
                .ok_or_else(|| SyncError::Protocol("清单缺少 snapshot_id".to_string()))?;
            if snapshot_id.is_empty() {
                snapshot_id = page_id.clone();
            } else if snapshot_id != page_id {
                return Err(SyncError::Protocol(
                    "分页返回了不同的 snapshot_id".to_string(),
                ));
            }
            if let Some(expected) = &expected_snapshot {
                if *expected != page_id {
                    return Err(SyncError::Protocol(format!(
                        "清单 snapshot_id {page_id} 与请求 {expected} 不符"
                    )));
                }
            } else {
                expected_snapshot = Some(page_id.clone());
            }
            let page_seq = value
                .int_field("snapshot_seq")
                .ok_or_else(|| SyncError::Protocol("清单缺少 snapshot_seq".to_string()))?;
            if let Some(existing) = snapshot_seq {
                if existing != page_seq {
                    return Err(SyncError::Protocol("分页 snapshot_seq 不一致".to_string()));
                }
            } else {
                snapshot_seq = Some(page_seq);
            }
            let page_branch = value.string_field("branch").unwrap_or_default();
            match &branch {
                Some(existing) if existing != &page_branch => {
                    return Err(SyncError::Protocol("分页清单的 branch 不一致".to_string()));
                }
                Some(_) => {}
                None => branch = Some(page_branch),
            }
            let page_entries = value
                .get("entries")
                .and_then(|entries| entries.as_array())
                .ok_or_else(|| SyncError::Protocol("清单缺少 entries".to_string()))?;
            for entry in page_entries {
                let deleted = entry.bool_field("deleted").unwrap_or(false);
                let sha256 = match entry.get("sha256") {
                    Some(Value::Null) | None => None,
                    Some(Value::Str(sha)) => Some(sha.clone()),
                    _ => return Err(SyncError::Protocol("清单 sha256 不是字符串".to_string())),
                };
                entries.push(ManifestEntry {
                    path: entry
                        .string_field("path")
                        .ok_or_else(|| SyncError::Protocol("清单条目缺少 path".to_string()))?,
                    version: entry
                        .int_field("version")
                        .ok_or_else(|| SyncError::Protocol("清单条目缺少 version".to_string()))?,
                    sha256,
                    size: entry.int_field("size").unwrap_or(0),
                    deleted,
                });
            }
            match value.string_field("next_cursor") {
                Some(cursor) if !cursor.is_empty() => {
                    page_cursor = Some(cursor);
                }
                _ => break,
            }
        }
        Ok(Manifest {
            branch: branch.unwrap_or_default(),
            snapshot_id,
            snapshot_seq: snapshot_seq.unwrap_or(0),
            entries,
        })
    }

    // ------------------------------------------------------------------
    // 文件与对象
    // ------------------------------------------------------------------

    fn ensure_object(&self, sha: &str, size: i64) -> Result<Vec<u8>> {
        let bytes = self.load_object_bytes(sha)?;
        if bytes.len() as i64 != size {
            return Err(SyncError::Protocol(format!(
                "下载对象长度校验失败：期望 {sha}/{size}，实际 {}",
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    fn load_object_bytes(&self, sha: &str) -> Result<Vec<u8>> {
        validate_sha(sha)?;
        let cache = self.store.state_dir().join("objects").join(sha);
        if cache.is_file() {
            if let Ok((actual, _)) = sha256_file(&cache) {
                if actual == sha {
                    return Ok(fs::read(&cache)?);
                }
            }
            let _ = fs::remove_file(&cache);
        }
        let path = format!(
            "/api/v1/workspaces/{}/objects/{}",
            crate::http::encode_segment(&self.config.workspace_id),
            sha
        );
        let bytes = match self.client.get_bytes(&path) {
            Ok(bytes) => bytes,
            Err(error) if is_transient(&error) => {
                std::thread::sleep(std::time::Duration::from_millis(50));
                self.client.get_bytes(&path)?
            }
            Err(error) => return Err(error),
        };
        let actual = sha256_hex(&bytes);
        if actual != sha {
            return Err(SyncError::Protocol(format!(
                "下载对象哈希校验失败：期望 {sha}，实际 {actual}"
            )));
        }
        fs::create_dir_all(cache.parent().unwrap())?;
        let temp = self.store.state_dir().join("tmp").join(format!(
            "obj-{}-{}-{}.tmp",
            std::process::id(),
            now_epoch(),
            &sha[..8]
        ));
        fs::create_dir_all(temp.parent().unwrap())?;
        {
            let mut file = fs::File::create(&temp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        fs::rename(&temp, &cache)?;
        Ok(bytes)
    }

    fn local_state(&self, relative: &str) -> Result<LocalState> {
        guard_no_symlink_components(&self.config.project_dir, relative)?;
        let path = scan::local_path(&self.config.project_dir, relative)?;
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err(SyncError::Protocol(format!("拒绝处理符号链接: {relative}")))
            }
            Ok(metadata) if metadata.is_file() => {
                let (sha256, _) = sha256_file(&path)?;
                Ok(LocalState {
                    exists: true,
                    sha256: Some(sha256),
                })
            }
            Ok(metadata) if metadata.is_dir() => Err(SyncError::Protocol(format!(
                "目标路径是目录，无法应用文件事件: {relative}"
            ))),
            Ok(_) => Ok(LocalState {
                exists: false,
                sha256: None,
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(LocalState {
                exists: false,
                sha256: None,
            }),
            Err(error) => Err(error.into()),
        }
    }

    fn backup_target(&self, app: &ApplicationRecord) -> Result<Option<String>> {
        self.backup_path(&format!("event-{}", app.event_seq), &app.path)
    }

    fn backup_snapshot(&self, label: &str, relative: &str) -> Result<Option<String>> {
        self.backup_path(label, relative)
    }

    fn backup_path(&self, label: &str, relative: &str) -> Result<Option<String>> {
        let source = scan::local_path(&self.config.project_dir, relative)?;
        let metadata = match fs::symlink_metadata(&source) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !metadata.is_file() {
            return Ok(None);
        }
        let destination = self
            .store
            .state_dir()
            .join("trash")
            .join(label)
            .join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&source, &destination)?;
        let (source_sha, _) = sha256_file(&source)?;
        let (backup_sha, _) = sha256_file(&destination)?;
        if source_sha != backup_sha {
            return Err(SyncError::Protocol(format!("备份原件校验失败: {relative}")));
        }
        Ok(Some(relative_state_path(
            self.store.state_dir(),
            &destination,
        )))
    }

    fn write_target(&self, relative: &str, bytes: &[u8], expected_sha: Option<&str>) -> Result<()> {
        if self.faults.write_failure {
            return Err(SyncError::FaultInjected("write_failure"));
        }
        let target = scan::local_path(&self.config.project_dir, relative)?;
        guard_no_symlink_components(&self.config.project_dir, relative)?;
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp_dir = self.store.state_dir().join("tmp");
        fs::create_dir_all(&tmp_dir)?;
        let temp = tmp_dir.join(format!(
            "apply-{}-{}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        {
            let mut file = fs::File::create(&temp)?;
            file.write_all(bytes)?;
            file.sync_all()?;
        }
        if let Some(expected) = expected_sha {
            let (actual, _) = sha256_file(&temp)?;
            if actual != expected {
                let _ = fs::remove_file(&temp);
                return Err(SyncError::Protocol(format!("临时文件哈希不符: {relative}")));
            }
        }
        fs::rename(&temp, &target)?;
        if let Some(expected) = expected_sha {
            let (actual, _) = sha256_file(&target)?;
            if actual != expected {
                return Err(SyncError::Protocol(format!("落盘后哈希不符: {relative}")));
            }
        }
        Ok(())
    }

    fn delete_target(&self, relative: &str) -> Result<()> {
        if self.faults.write_failure {
            return Err(SyncError::FaultInjected("write_failure"));
        }
        let target = scan::local_path(&self.config.project_dir, relative)?;
        guard_no_symlink_components(&self.config.project_dir, relative)?;
        match fs::remove_file(&target) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn persist_conflict_copies(
        &self,
        app: &ApplicationRecord,
        remote_bytes: Option<&[u8]>,
    ) -> Result<(Option<String>, Option<String>, bool)> {
        if self.faults.conflict_copy_failure {
            return Err(SyncError::FaultInjected("conflict_copy_failure"));
        }
        let label = format!("event-{}", app.event_seq);
        self.persist_copies(&label, &app.path, &app.event_json, remote_bytes)
    }

    fn persist_snapshot_conflict_copies(
        &self,
        label: &str,
        relative: &str,
        local: &LocalState,
        remote_bytes: Option<&[u8]>,
    ) -> Result<(Option<String>, Option<String>, bool)> {
        if self.faults.conflict_copy_failure {
            return Err(SyncError::FaultInjected("conflict_copy_failure"));
        }
        let remote_deleted = remote_bytes.is_none();
        let event_json = format!(
            "{{\"snapshot_conflict\":true,\"path\":{},\"local_sha256\":{},\"remote_deleted\":{}}}",
            Value::str(relative).serialize(),
            Value::str(local.sha256.clone().unwrap_or_default()).serialize(),
            remote_deleted
        );
        self.persist_copies(label, relative, &event_json, remote_bytes)
    }

    /// 待传操作被服务端拒绝时，也保存本机内容与可取得的远端版本，避免只留哈希。
    fn record_upload_conflict(
        &self,
        pending: &PendingUpload,
        reason: &str,
        remote_sha256: Option<String>,
        remote_deleted: bool,
        error_text: &str,
    ) -> Result<()> {
        let label = format!("upload-{}", sanitize_label(&pending.operation_id));
        let local = self.local_state(&pending.path).ok();
        let local_sha256 = local
            .as_ref()
            .and_then(|state| state.sha256.clone())
            .or_else(|| pending.sha256.clone());
        let remote_bytes = if !remote_deleted {
            remote_sha256
                .as_deref()
                .and_then(|sha| self.load_object_bytes(sha).ok())
        } else {
            None
        };
        let event_json = Value::object(vec![
            ("upload_conflict", Value::Bool(true)),
            ("operation_id", Value::str(pending.operation_id.clone())),
            ("path", Value::str(pending.path.clone())),
            ("reason", Value::str(reason.to_string())),
            ("local_sha256", option_string(&local_sha256)),
            ("remote_sha256", option_string(&remote_sha256)),
            ("remote_deleted", Value::Bool(remote_deleted)),
        ])
        .serialize();
        let (local_copy, remote_copy, remote_deleted) = if remote_deleted {
            self.persist_copies(&label, &pending.path, &event_json, None)?
        } else if let Some(bytes) = remote_bytes.as_deref() {
            self.persist_copies(&label, &pending.path, &event_json, Some(bytes))?
        } else {
            (
                self.persist_local_conflict_copy(&label, &pending.path)?,
                None,
                false,
            )
        };
        let conflict = ConflictRecord {
            id: 0,
            workspace_id: self.config.workspace_id.clone(),
            event_key: None,
            path: pending.path.clone(),
            local_sha256,
            remote_sha256,
            local_copy,
            remote_copy,
            remote_deleted,
            reason: reason.to_string(),
            resolved: false,
            created_at: now_epoch(),
        };
        self.store.insert_conflict(&conflict)?;
        self.store
            .mark_pending_status(&pending.operation_id, "conflict", Some(error_text))?;
        Ok(())
    }

    fn persist_local_conflict_copy(&self, label: &str, relative: &str) -> Result<Option<String>> {
        guard_no_symlink_components(&self.config.project_dir, relative)?;
        let conflict_root = self.store.state_dir().join("conflicts").join(label);
        let source = scan::local_path(&self.config.project_dir, relative)?;
        if !source.is_file() {
            return Ok(None);
        }
        let destination = conflict_root.join("local").join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&source, &destination)?;
        let (source_sha, _) = sha256_file(&source)?;
        let (copy_sha, _) = sha256_file(&destination)?;
        if source_sha != copy_sha {
            return Err(SyncError::Protocol(format!(
                "冲突本机副本校验失败: {relative}"
            )));
        }
        Ok(Some(relative_state_path(
            self.store.state_dir(),
            &destination,
        )))
    }

    fn persist_copies(
        &self,
        label: &str,
        relative: &str,
        remote_event_json: &str,
        remote_bytes: Option<&[u8]>,
    ) -> Result<(Option<String>, Option<String>, bool)> {
        let conflict_root = self.store.state_dir().join("conflicts").join(label);
        let local_copy = self.persist_local_conflict_copy(label, relative)?;
        let (remote_copy, remote_deleted) = if let Some(bytes) = remote_bytes {
            let destination = conflict_root.join("remote").join(relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&destination, bytes)?;
            let (copy_sha, _) = sha256_file(&destination)?;
            if copy_sha != sha256_hex(bytes) {
                return Err(SyncError::Protocol(format!(
                    "冲突远端副本校验失败: {relative}"
                )));
            }
            (
                Some(relative_state_path(self.store.state_dir(), &destination)),
                false,
            )
        } else {
            fs::create_dir_all(&conflict_root)?;
            let marker = conflict_root.join("remote-DELETED.json");
            fs::write(&marker, remote_event_json)?;
            (
                Some(relative_state_path(self.store.state_dir(), &marker)),
                true,
            )
        };
        Ok((local_copy, remote_copy, remote_deleted))
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApplyOutcome {
    Applied,
    Conflicted,
    AlreadyApplied,
}

#[derive(Clone, Debug)]
struct LocalState {
    exists: bool,
    sha256: Option<String>,
}

struct Manifest {
    branch: String,
    snapshot_id: String,
    snapshot_seq: i64,
    entries: Vec<ManifestEntry>,
}

struct ManifestEntry {
    path: String,
    version: i64,
    sha256: Option<String>,
    size: i64,
    deleted: bool,
}

fn generated_operation_id(
    workspace_id: &str,
    device_id: &str,
    branch: &str,
    op_type: OpType,
    path: &str,
    base_version: i64,
    sha256: Option<&str>,
) -> String {
    let seed = format!(
        "{workspace_id}|{device_id}|{branch}|{}|{path}|{base_version}|{}",
        op_type.as_str(),
        sha256.unwrap_or("")
    );
    format!("op-{}", &sha256_hex(seed.as_bytes())[..32])
}

fn validate_sha(sha: &str) -> Result<()> {
    if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(SyncError::Protocol(format!("非法对象哈希: {sha}")));
    }
    Ok(())
}

fn guard_no_symlink_components(project: &Path, relative: &str) -> Result<()> {
    scan::validate_rel_path(relative)?;
    let mut current = project.to_path_buf();
    for component in relative.split('/') {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SyncError::Protocol(format!(
                    "路径包含符号链接，拒绝应用: {relative}"
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn url_with_cursor(base: &str, cursor: &str) -> String {
    let encoded = crate::http::encode_segment(cursor);
    if let Some(position) = base.find("cursor=") {
        let end = base[position..]
            .find('&')
            .map(|offset| position + offset)
            .unwrap_or(base.len());
        format!("{}cursor={}{}", &base[..position], encoded, &base[end..])
    } else if base.contains('?') {
        format!("{base}&cursor={encoded}")
    } else {
        format!("{base}?cursor={encoded}")
    }
}

fn relative_state_path(state_dir: &Path, path: &Path) -> String {
    path.strip_prefix(state_dir)
        .unwrap_or(path)
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(text) => Some(text.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_operation_ids_are_stable() {
        let first = generated_operation_id(
            "workspace_W",
            "device_A",
            "main",
            OpType::Updated,
            "p",
            7,
            Some("abc"),
        );
        let second = generated_operation_id(
            "workspace_W",
            "device_A",
            "main",
            OpType::Updated,
            "p",
            7,
            Some("abc"),
        );
        assert_eq!(first, second);
        assert_ne!(
            first,
            generated_operation_id(
                "workspace_W",
                "device_A",
                "main",
                OpType::Updated,
                "p",
                8,
                Some("abc"),
            )
        );
    }

    #[test]
    fn validates_object_hashes() {
        assert!(
            validate_sha("0be5ed7221bea6b3b8d6b39e51270dbadcc938da3011012a13c68ca736a80263")
                .is_ok()
        );
        assert!(validate_sha("../x").is_err());
        assert!(
            validate_sha("0BE5ED7221BEA6B3B8D6B39E51270DBADCC938DA3011012A13C68CA736A80263")
                .is_ok()
        );
    }
}
