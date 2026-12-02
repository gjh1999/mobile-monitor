//! P3 回滚导出：从交接基线到停写点的文件增量、待传项、会话轮次、摘要、
//! 删除标记与审批回执。
//!
//! 导出目录自包含并带逐文件 SHA-256，可在隔离的 R51 恢复副本中核对。
//! 本模块不访问服务端，也不修改同步状态；`export` 只读扫描本地项目与 SQLite。
//!
//! 待传与已确认修改分开标记：
//! - `confirmation=confirmed`：当前文件与最近一次已提交基线一致；
//! - `pending`：发件箱中尚未提交的任务；
//! - `unknown`：已发出但回执丢失，等待按同一操作 ID 核对；
//! - `local_uncommitted`：本机有修改但尚未进入待传队列。

use crate::error::{Result, SyncError};
use crate::handoff::{
    ensure_empty_dir, parse_manifest_entries, write_target_file, FixedSnapshot, ManifestEntry,
};
use crate::handoff_store::HandoffRecord;
use crate::json::Value;
use crate::scan::{self, ScannedFile, STATE_DIR_NAME};
use crate::sha256::{sha256_file, sha256_hex};
use crate::store::{now_epoch, PathState, PendingUpload, Store};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const SCHEMA: &str = "lanxi.rollback.v1";

#[derive(Clone, Debug, Default)]
pub struct RollbackExportOptions {
    pub handoff_id: Option<String>,
    pub baseline_manifest: Option<PathBuf>,
}

#[derive(Clone, Debug, Default)]
pub struct RollbackExportReport {
    pub bundle: String,
    pub manifest_sha256: String,
    pub baseline_kind: String,
    pub files: usize,
    pub confirmed: usize,
    pub pending: usize,
    pub unknown: usize,
    pub local_uncommitted: usize,
    pub thread_events: usize,
    pub outbox: usize,
    pub summaries: usize,
    pub tombstones: usize,
    pub deletions: usize,
    pub approvals: usize,
}

impl RollbackExportReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("exported", Value::Bool(true)),
            ("schema", Value::str(SCHEMA)),
            ("bundle", Value::str(self.bundle.clone())),
            (
                "manifest_sha256",
                Value::str(self.manifest_sha256.clone()),
            ),
            ("baseline_kind", Value::str(self.baseline_kind.clone())),
            ("files", Value::Int(self.files as i64)),
            ("confirmed", Value::Int(self.confirmed as i64)),
            ("pending", Value::Int(self.pending as i64)),
            ("unknown", Value::Int(self.unknown as i64)),
            (
                "local_uncommitted",
                Value::Int(self.local_uncommitted as i64),
            ),
            ("thread_events", Value::Int(self.thread_events as i64)),
            ("outbox", Value::Int(self.outbox as i64)),
            ("summaries", Value::Int(self.summaries as i64)),
            ("tombstones", Value::Int(self.tombstones as i64)),
            ("deletions", Value::Int(self.deletions as i64)),
            ("approvals", Value::Int(self.approvals as i64)),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct RollbackVerifyReport {
    pub ok: bool,
    pub bundle: String,
    pub manifest_sha256: String,
    pub files_checked: usize,
    pub bytes_checked: u64,
    pub summaries_checked: usize,
    pub errors: Vec<String>,
}

impl RollbackVerifyReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            ("ok", Value::Bool(self.ok)),
            ("bundle", Value::str(self.bundle.clone())),
            (
                "manifest_sha256",
                Value::str(self.manifest_sha256.clone()),
            ),
            ("files_checked", Value::Int(self.files_checked as i64)),
            ("bytes_checked", Value::Int(self.bytes_checked as i64)),
            (
                "summaries_checked",
                Value::Int(self.summaries_checked as i64),
            ),
            (
                "errors",
                Value::Array(self.errors.iter().cloned().map(Value::str).collect()),
            ),
        ])
    }
}

#[derive(Clone, Debug, Default)]
pub struct RollbackApplyReport {
    pub target_dir: String,
    pub empty_before: bool,
    pub files_written: usize,
    pub bytes_written: u64,
    pub files_removed: usize,
    pub approval_history_count: usize,
    pub verification_errors: Vec<String>,
}

impl RollbackApplyReport {
    pub fn to_json(&self) -> Value {
        Value::object(vec![
            (
                "applied",
                Value::Bool(self.verification_errors.is_empty()),
            ),
            ("target_dir", Value::str(self.target_dir.clone())),
            ("empty_before", Value::Bool(self.empty_before)),
            ("files_written", Value::Int(self.files_written as i64)),
            ("bytes_written", Value::Int(self.bytes_written as i64)),
            ("files_removed", Value::Int(self.files_removed as i64)),
            ("approval_history_count", Value::Int(self.approval_history_count as i64)),
            (
                "verification_errors",
                Value::Array(
                    self.verification_errors
                        .iter()
                        .cloned()
                        .map(Value::str)
                        .collect(),
                ),
            ),
        ])
    }
}

pub fn export(
    project_dir: &Path,
    state_dir: &Path,
    options: &RollbackExportOptions,
    output_dir: &Path,
) -> Result<RollbackExportReport> {
    let store = Store::open(state_dir)?;
    let loaded = crate::Config::load(project_dir)?;
    let workspace_id = loaded
        .as_ref()
        .map(|config| config.workspace_id.clone())
        .unwrap_or_default();
    let device_id = loaded
        .as_ref()
        .map(|config| config.device_id.clone())
        .unwrap_or_default();
    let branch = loaded
        .as_ref()
        .map(|config| config.branch.clone())
        .unwrap_or_default();
    let record = match &options.handoff_id {
        Some(handoff_id) => Some(
            store
                .get_handoff_record(handoff_id)?
                .ok_or_else(|| SyncError::Protocol(format!("本机没有交接记录 {handoff_id}")))?,
        ),
        None => None,
    };

    let baseline = baseline_entries(&store, record.as_ref(), options)?;
    let baseline_kind = if record
        .as_ref()
        .map(|row| row.manifest_json.is_some())
        .unwrap_or(false)
    {
        "handoff_snapshot".to_string()
    } else if options.baseline_manifest.is_some() {
        "manifest".to_string()
    } else {
        "store_baseline".to_string()
    };
    if output_dir.exists() {
        let mut entries = fs::read_dir(output_dir)?;
        if entries.next().is_some() {
            return Err(SyncError::Config(format!(
                "导出目录非空，拒绝覆盖: {}",
                output_dir.display()
            )));
        }
    } else {
        fs::create_dir_all(output_dir)?;
    }
    fs::create_dir_all(output_dir.join("files"))?;
    fs::create_dir_all(output_dir.join("summaries"))?;

    let scan_report = scan::scan_project(project_dir, state_dir)?;
    let store_baselines = store.all_path_states()?;
    let pending = store.list_pending()?;
    let pending_by_path = pending
        .iter()
        .map(|item| (item.path.clone(), item))
        .collect::<BTreeMap<_, _>>();
    let pending_paths = pending
        .iter()
        .map(|item| item.path.as_str())
        .collect::<BTreeSet<_>>();
    let mut paths = BTreeSet::new();
    paths.extend(scan_report.files.keys().cloned());
    paths.extend(baseline.keys().cloned());
    paths.extend(pending_paths.iter().map(|path| path.to_string()));

    let mut files = Vec::new();
    let mut confirmed = 0usize;
    let mut pending_count = 0usize;
    let mut unknown_count = 0usize;
    let mut uncommitted_count = 0usize;
    for path in paths {
        let baseline_entry = baseline.get(&path);
        let current = scan_report.files.get(&path);
        let pending_item = pending_by_path.get(&path).copied();
        let store_baseline = store_baselines.get(&path);
        let change = classify_change(baseline_entry, current);
        let confirmation = classify_confirmation(store_baseline, current, pending_item);
        match confirmation.as_str() {
            "confirmed" => confirmed += 1,
            "pending" => pending_count += 1,
            "unknown" => unknown_count += 1,
            _ => uncommitted_count += 1,
        }
        let mut content_file = None;
        if let Some(file) = current {
            let bytes = fs::read(scan::local_path(project_dir, &path)?)?;
            if sha256_hex(&bytes) != file.sha256 {
                return Err(SyncError::Protocol(format!(
                    "导出读取的文件哈希不符: {path}"
                )));
            }
            let file_name = copy_content(output_dir, &bytes, &file.sha256)?;
            content_file = Some(file_name);
        }
        let mut pending_content_file = None;
        if let Some(item) = pending_item {
            if let Some(sha) = &item.sha256 {
                let outbox = scan::outbox_path(state_dir, sha);
                match fs::read(&outbox) {
                    Ok(bytes) => {
                        if sha256_hex(&bytes) != *sha {
                            return Err(SyncError::Protocol(format!(
                                "待传内容哈希不符: {path}"
                            )));
                        }
                        pending_content_file = Some(copy_content(output_dir, &bytes, sha)?);
                    }
                    Err(_) => {
                        // 待传内容缺失时保留记录本身，复核人可据此判断不可重放。
                        pending_content_file = None;
                    }
                }
            }
        }
        files.push(file_json(
            &path,
            &change,
            &confirmation,
            baseline_entry,
            current,
            pending_item,
            content_file,
            pending_content_file,
        ));
    }

    let threads = store.list_conversation_threads()?;
    let mut events = Vec::new();
    for thread in &threads {
        for event in store.list_conversation_events(&thread.thread_id)? {
            events.push(Value::object(vec![
                ("thread_id", Value::str(event.thread_id)),
                ("seq", Value::Int(event.seq)),
                ("device_id", Value::str(event.device_id)),
                (
                    "source_event_id",
                    Value::str(event.source_event_id),
                ),
                ("turn_id", Value::str(event.turn_id)),
                ("item_id", Value::str(event.item_id)),
                ("kind", Value::str(event.kind)),
                ("role", Value::str(event.role)),
                ("content", Value::str(event.content)),
                ("status", Value::str(event.status)),
                ("timestamp", Value::Int(event.timestamp)),
            ]));
        }
    }
    let outbox_rows = store.list_conversation_outbox()?;
    let outbox = outbox_rows
        .iter()
        .map(|row| {
            Value::object(vec![
                ("thread_id", Value::str(row.thread_id.clone())),
                ("device_id", Value::str(row.device_id.clone())),
                (
                    "source_event_id",
                    Value::str(row.source_event_id.clone()),
                ),
                ("turn_id", Value::str(row.turn_id.clone())),
                ("item_id", Value::str(row.item_id.clone())),
                ("kind", Value::str(row.kind.clone())),
                ("role", Value::str(row.role.clone())),
                ("content", Value::str(row.content.clone())),
                ("status", Value::str(row.status.clone())),
                ("mirror_status", Value::str(row.mirror_status.clone())),
                ("attempts", Value::Int(row.attempts)),
                ("timestamp", Value::Int(row.timestamp)),
                ("last_error", text_or_null(&row.last_error)),
                ("adapter_receipt", text_or_null(&row.adapter_receipt)),
            ])
        })
        .collect::<Vec<_>>();

    let deletions = store.list_conversation_deletions()?;
    let mut summaries = Vec::new();
    for deletion in &deletions {
        let path = PathBuf::from(&deletion.summary_path);
        if !path.is_file() {
            return Err(SyncError::Config(format!(
                "删除请求 {} 的摘要文件缺失: {}",
                deletion.deletion_id, deletion.summary_path
            )));
        }
        let bytes = fs::read(&path)?;
        let actual = sha256_hex(&bytes);
        if actual != deletion.summary_sha256 {
            return Err(SyncError::Protocol(format!(
                "摘要 {} 哈希不符: 期望 {}，实际 {actual}",
                deletion.deletion_id, deletion.summary_sha256
            )));
        }
        let target = output_dir
            .join("summaries")
            .join(format!("{}.md", deletion.summary_sha256));
        if !target.is_file() {
            fs::write(&target, &bytes)?;
        }
        summaries.push(Value::object(vec![
            ("thread_id", Value::str(deletion.thread_id.clone())),
            ("deletion_id", Value::str(deletion.deletion_id.clone())),
            (
                "summary_sha256",
                Value::str(deletion.summary_sha256.clone()),
            ),
            (
                "summary_file",
                Value::str(format!("summaries/{}.md", deletion.summary_sha256)),
            ),
            (
                "target_thread_id",
                Value::str(deletion.target_thread_id.clone()),
            ),
            (
                "target_item_id",
                Value::str(deletion.target_item_id.clone()),
            ),
            ("status", Value::str(deletion.status.clone())),
        ]));
    }
    let tombstones = store
        .list_conversation_tombstones()?
        .iter()
        .map(|row| {
            Value::object(vec![
                ("thread_id", Value::str(row.thread_id.clone())),
                ("deletion_id", Value::str(row.deletion_id.clone())),
                ("seq", Value::Int(row.seq)),
                (
                    "summary_sha256",
                    Value::str(row.summary_sha256.clone()),
                ),
                ("applied", Value::Bool(row.applied)),
                ("acked", Value::Bool(row.acked)),
            ])
        })
        .collect::<Vec<_>>();
    let deletion_rows = deletions
        .iter()
        .map(|row| {
            Value::object(vec![
                ("thread_id", Value::str(row.thread_id.clone())),
                ("deletion_id", Value::str(row.deletion_id.clone())),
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
                ("status", Value::str(row.status.clone())),
                ("attempts", Value::Int(row.attempts)),
                ("last_error", text_or_null(&row.last_error)),
            ])
        })
        .collect::<Vec<_>>();
    let approvals = store
        .list_approval_receipts()?
        .iter()
        .map(|row| row.to_json())
        .collect::<Vec<_>>();

    let (cursor, manifest_sha256) = match &record {
        Some(record) => (
            record.file_cursor.unwrap_or(0),
            record.manifest_sha256.clone().unwrap_or_default(),
        ),
        None => (
            store
                .get_cursor(crate::store::STREAM_FILES)?
                .map(|cursor| cursor.last_applied_seq)
                .unwrap_or(0),
            String::new(),
        ),
    };
    let baseline_json = Value::Array(baseline.values().map(ManifestEntry::to_json).collect());
    let inventory = record
        .as_ref()
        .and_then(|row| row.inventory_json.as_deref())
        .map(Value::parse)
        .transpose()
        .map_err(SyncError::Json)?
        .unwrap_or(Value::Null);
    let manifest = Value::object(vec![
        ("schema", Value::str(SCHEMA)),
        ("workspace_id", Value::str(workspace_id)),
        ("device_id", Value::str(device_id)),
        ("branch", Value::str(branch)),
        ("generated_at", Value::Int(now_epoch())),
        ("handoff_id", option_string(&options.handoff_id)),
        ("handoff_inventory", inventory),
        (
            "baseline",
            Value::object(vec![
                ("kind", Value::str(baseline_kind.clone())),
                (
                    "snapshot_id",
                    record
                        .as_ref()
                        .and_then(|row| row.snapshot_id.clone())
                        .map(Value::str)
                        .unwrap_or(Value::Null),
                ),
                ("file_cursor", Value::Int(cursor)),
                ("manifest_sha256", Value::str(manifest_sha256)),
                ("entries", baseline_json),
            ]),
        ),
        (
            "stop_point",
            Value::object(vec![
                (
                    "state",
                    record
                        .as_ref()
                        .map(|row| Value::str(row.state.clone()))
                        .unwrap_or(Value::Null),
                ),
                (
                    "fencing_token",
                    record
                        .as_ref()
                        .map(|row| Value::Int(row.fencing_token))
                        .unwrap_or(Value::Null),
                ),
                ("file_cursor", Value::Int(cursor)),
            ]),
        ),
        ("files", Value::Array(files)),
        (
            "threads",
            Value::Array(
                threads
                    .iter()
                    .map(|row| {
                        Value::object(vec![
                            ("thread_id", Value::str(row.thread_id.clone())),
                            ("head_seq", Value::Int(row.head_seq)),
                            (
                                "last_applied_seq",
                                Value::Int(row.last_applied_seq),
                            ),
                            ("deleted", Value::Bool(row.deleted)),
                        ])
                    })
                    .collect(),
            ),
        ),
        ("events", Value::Array(events)),
        ("outbox", Value::Array(outbox)),
        ("summaries", Value::Array(summaries)),
        ("tombstones", Value::Array(tombstones)),
        ("deletions", Value::Array(deletion_rows)),
        ("approvals", Value::Array(approvals)),
    ]);
    let manifest_text = manifest.serialize();
    let manifest_hash = sha256_hex(manifest_text.as_bytes());
    let manifest_path = output_dir.join("manifest.json");
    let temp = output_dir.join(format!(".manifest-{}.tmp", std::process::id()));
    {
        let mut file = fs::File::create(&temp)?;
        file.write_all(manifest_text.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&temp, &manifest_path)?;
    let (actual_hash, _) = sha256_file(&manifest_path)?;
    if actual_hash != manifest_hash {
        return Err(SyncError::Protocol(
            "回滚导出清单落盘后哈希不符".to_string(),
        ));
    }
    let mut report = RollbackExportReport {
        bundle: output_dir.to_string_lossy().to_string(),
        manifest_sha256: manifest_hash,
        baseline_kind,
        files: manifest
            .get("files")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        confirmed,
        pending: pending_count,
        unknown: unknown_count,
        local_uncommitted: uncommitted_count,
        thread_events: manifest
            .get("events")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        outbox: manifest
            .get("outbox")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        summaries: manifest
            .get("summaries")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        tombstones: manifest
            .get("tombstones")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        deletions: manifest
            .get("deletions")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
        approvals: manifest
            .get("approvals")
            .and_then(Value::as_array)
            .map(|rows| rows.len())
            .unwrap_or(0),
    };
    report.bundle = output_dir.to_string_lossy().to_string();
    Ok(report)
}

pub fn verify(bundle_dir: &Path) -> Result<RollbackVerifyReport> {
    let manifest_path = bundle_dir.join("manifest.json");
    let manifest_text = fs::read_to_string(&manifest_path).map_err(|error| {
        SyncError::Config(format!(
            "读取回滚清单 {} 失败: {error}",
            manifest_path.display()
        ))
    })?;
    let manifest_hash = sha256_hex(manifest_text.as_bytes());
    let manifest = Value::parse(&manifest_text).map_err(SyncError::Json)?;
    let mut report = RollbackVerifyReport {
        ok: false,
        bundle: bundle_dir.to_string_lossy().to_string(),
        manifest_sha256: manifest_hash,
        ..RollbackVerifyReport::default()
    };
    if manifest.string_field("schema").as_deref() != Some(SCHEMA) {
        report
            .errors
            .push("schema 不是 lanxi.rollback.v1".to_string());
        return Ok(report);
    }
    let files = match manifest.get("files") {
        Some(Value::Array(items)) => items,
        _ => {
            report.errors.push("files 不是数组".to_string());
            return Ok(report);
        }
    };
    let mut seen_paths = BTreeSet::new();
    for file in files {
        let path = file.string_field("path").unwrap_or_default();
        if path.is_empty() {
            report.errors.push("文件条目缺少 path".to_string());
            continue;
        }
        if !seen_paths.insert(path.clone()) {
            report.errors.push(format!("文件路径重复: {path}"));
            continue;
        }
        if scan::validate_rel_path(&path).is_err() {
            report.errors.push(format!("文件路径非法: {path}"));
            continue;
        }
        let current_sha = file.string_field("current_sha256");
        let content_file = file.string_field("content_file");
        match (&current_sha, &content_file) {
            (Some(sha), Some(content)) => {
                match read_bundle_content(bundle_dir, &content) {
                    Ok(bytes) => {
                        report.files_checked += 1;
                        report.bytes_checked += bytes.len() as u64;
                        if sha256_hex(&bytes) != *sha {
                            report.errors.push(format!("内容哈希不符: {path}"));
                        }
                        if file.int_field("current_size") != Some(bytes.len() as i64) {
                            report.errors.push(format!("内容长度不符: {path}"));
                        }
                    }
                    Err(error) => report.errors.push(format!("{path}: {error}")),
                }
            }
            (None, _) => {
                if file
                    .get("current_sha256")
                    .map(|value| !value.is_null())
                    .unwrap_or(false)
                {
                    report
                        .errors
                        .push(format!("文件 {} 缺少内容引用", path));
                }
            }
            _ => report.errors.push(format!("文件 {path} 缺少 content_file")),
        }
        if let Some(pending_sha) = file.string_field("pending_sha256") {
            match file.string_field("pending_content_file") {
                Some(content) => match read_bundle_content(bundle_dir, &content) {
                    Ok(bytes) => {
                        if sha256_hex(&bytes) != pending_sha {
                            report
                                .errors
                                .push(format!("待传内容哈希不符: {path}"));
                        }
                    }
                    Err(error) => report.errors.push(format!("{path}: {error}")),
                },
                None => report
                    .errors
                    .push(format!("待传文件 {path} 缺少内容引用")),
            }
        }
    }
    if let Some(Value::Array(summaries)) = manifest.get("summaries") {
        for summary in summaries {
            let file = summary.string_field("summary_file").unwrap_or_default();
            let sha = summary.string_field("summary_sha256").unwrap_or_default();
            match read_bundle_content(bundle_dir, &file) {
                Ok(bytes) => {
                    report.summaries_checked += 1;
                    if sha256_hex(&bytes) != sha {
                        report
                            .errors
                            .push(format!("摘要哈希不符: {file}"));
                    }
                }
                Err(error) => report.errors.push(format!("摘要 {file}: {error}")),
            }
        }
    }
    report.ok = report.errors.is_empty();
    Ok(report)
}

pub fn apply(bundle_dir: &Path, target_dir: &Path) -> Result<RollbackApplyReport> {
    let verification = verify(bundle_dir)?;
    if !verification.ok {
        return Err(SyncError::Protocol(format!(
            "回滚包校验失败: {}",
            verification.errors.join("; ")
        )));
    }
    let manifest_text = fs::read_to_string(bundle_dir.join("manifest.json"))?;
    let manifest = Value::parse(&manifest_text).map_err(SyncError::Json)?;
    let empty_before = ensure_empty_dir(target_dir)?;
    let mut report = RollbackApplyReport {
        target_dir: target_dir.to_string_lossy().to_string(),
        empty_before,
        ..RollbackApplyReport::default()
    };
    let mut expected = BTreeMap::new();
    if let Some(Value::Array(files)) = manifest.get("files") {
        for file in files {
            let path = file.string_field("path").unwrap_or_default();
            scan::validate_rel_path(&path)?;
            match file.string_field("current_sha256") {
                Some(sha) => {
                    let content = file.string_field("content_file").ok_or_else(|| {
                        SyncError::Protocol(format!("文件 {path} 缺少内容引用"))
                    })?;
                    let bytes = read_bundle_content(bundle_dir, &content)?;
                    if sha256_hex(&bytes) != sha {
                        return Err(SyncError::Protocol(format!(
                            "恢复内容哈希不符: {path}"
                        )));
                    }
                    write_target_file(target_dir, &path, &bytes, &sha)?;
                    report.files_written += 1;
                    report.bytes_written += bytes.len() as u64;
                    expected.insert(path, sha);
                }
                None => {
                    let target = scan::local_path(target_dir, &path)?;
                    if target.exists() {
                        report.files_removed += 1;
                    }
                }
            }
        }
    }
    let scan_report = scan::scan_project(target_dir, &target_dir.join(STATE_DIR_NAME))?;
    for (path, sha) in &expected {
        match scan_report.files.get(path) {
            Some(file) if &file.sha256 == sha => {}
            Some(_) => report
                .verification_errors
                .push(format!("恢复后哈希不符: {path}")),
            None => report
                .verification_errors
                .push(format!("恢复后文件缺失: {path}")),
        }
    }
    for path in scan_report.files.keys() {
        if !expected.contains_key(path) {
            report
                .verification_errors
                .push(format!("恢复目录出现额外文件: {path}"));
        }
    }
    if report.verification_errors.is_empty() {
        if let Some(approvals) = manifest.get("approvals").filter(|value| {
            value.as_array().is_some_and(|rows| !rows.is_empty())
        }) {
            let state_dir = target_dir.join(STATE_DIR_NAME);
            fs::create_dir(&state_dir)?;
            let archive = approvals.serialize();
            let bytes = archive.as_bytes();
            write_target_file(&state_dir, "rollback-approvals.json", bytes, &sha256_hex(bytes))?;
            report.approval_history_count = approvals.as_array().map_or(0, |rows| rows.len());
        }
    }
    Ok(report)
}

fn baseline_entries(
    store: &Store,
    record: Option<&HandoffRecord>,
    options: &RollbackExportOptions,
) -> Result<BTreeMap<String, ManifestEntry>> {
    if let Some(record) = record {
        if let Some(text) = &record.manifest_json {
            let value = Value::parse(text).map_err(SyncError::Json)?;
            let snapshot = FixedSnapshot::parse(&value, &record.workspace_id, &record.branch)?;
            return Ok(snapshot
                .entries
                .into_iter()
                .map(|entry| (entry.path.clone(), entry))
                .collect());
        }
    }
    if let Some(path) = &options.baseline_manifest {
        let text = fs::read_to_string(path).map_err(|error| {
            SyncError::Config(format!("读取基线清单 {} 失败: {error}", path.display()))
        })?;
        let value = Value::parse(&text).map_err(SyncError::Json)?;
        return Ok(parse_manifest_entries(&value)?
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect());
    }
    Ok(store
        .all_path_states()?
        .into_iter()
        .map(|(path, state)| {
            (
                path.clone(),
                ManifestEntry {
                    path,
                    version: state.version,
                    sha256: state.sha256,
                    size: state.size,
                    deleted: state.deleted,
                },
            )
        })
        .collect())
}

fn classify_change(baseline: Option<&ManifestEntry>, current: Option<&ScannedFile>) -> String {
    match (baseline, current) {
        (None, Some(_)) | (Some(ManifestEntry { deleted: true, .. }), Some(_)) => {
            "added".to_string()
        }
        (Some(entry), None) if !entry.deleted => "deleted".to_string(),
        (Some(entry), Some(file))
            if !entry.deleted && entry.sha256.as_deref() != Some(file.sha256.as_str()) =>
        {
            "modified".to_string()
        }
        _ => "unchanged".to_string(),
    }
}

fn classify_confirmation(
    store_baseline: Option<&PathState>,
    current: Option<&ScannedFile>,
    pending: Option<&PendingUpload>,
) -> String {
    if let Some(pending) = pending {
        return match pending.status.as_str() {
            "pending" => "pending".to_string(),
            "awaiting_receipt" | "unknown" => "unknown".to_string(),
            other => other.to_string(),
        };
    }
    match (store_baseline, current) {
        (Some(state), Some(file))
            if !state.deleted && state.sha256.as_deref() == Some(file.sha256.as_str()) =>
        {
            "confirmed".to_string()
        }
        (Some(state), None) if state.deleted => "confirmed".to_string(),
        _ => "local_uncommitted".to_string(),
    }
}

fn copy_content(output_dir: &Path, bytes: &[u8], sha: &str) -> Result<String> {
    let relative = format!("files/{sha}");
    let target = output_dir.join("files").join(sha);
    if target.is_file() {
        let existing = fs::read(&target)?;
        if sha256_hex(&existing) == sha {
            return Ok(relative);
        }
    }
    let temp = output_dir
        .join("files")
        .join(format!(".{sha}-{}.tmp", std::process::id()));
    fs::write(&temp, bytes)?;
    if sha256_hex(&fs::read(&temp)?) != sha {
        let _ = fs::remove_file(&temp);
        return Err(SyncError::Protocol("导出内容落盘后哈希不符".to_string()));
    }
    if target.exists() {
        fs::remove_file(&target)?;
    }
    fs::rename(&temp, &target)?;
    Ok(relative)
}

fn read_bundle_content(bundle_dir: &Path, relative: &str) -> Result<Vec<u8>> {
    if relative.contains("..") || relative.starts_with('/') || relative.contains('\\') {
        return Err(SyncError::Protocol(format!(
            "回滚包内容路径非法: {relative}"
        )));
    }
    let path = bundle_dir.join(relative);
    fs::read(&path).map_err(|error| {
        SyncError::Config(format!("读取回滚内容 {} 失败: {error}", path.display()))
    })
}

fn file_json(
    path: &str,
    change: &str,
    confirmation: &str,
    baseline: Option<&ManifestEntry>,
    current: Option<&ScannedFile>,
    pending: Option<&PendingUpload>,
    content_file: Option<String>,
    pending_content_file: Option<String>,
) -> Value {
    let traceable = confirmation == "confirmed"
        || (pending.is_some() && content_file.is_some())
        || pending.map(|item| item.sha256.is_none()).unwrap_or(false);
    let mut value = Value::object(vec![
        ("path", Value::str(path)),
        ("change", Value::str(change)),
        ("confirmation", Value::str(confirmation)),
        (
            "baseline_deleted",
            Value::Bool(baseline.map(|entry| entry.deleted).unwrap_or(false)),
        ),
        (
            "baseline_sha256",
            match baseline {
                Some(entry) => option_string(&entry.sha256),
                None => Value::Null,
            },
        ),
        (
            "baseline_size",
            baseline
                .map(|entry| Value::Int(entry.size))
                .unwrap_or(Value::Null),
        ),
        (
            "current_sha256",
            current
                .map(|file| Value::str(file.sha256.clone()))
                .unwrap_or(Value::Null),
        ),
        (
            "current_size",
            current
                .map(|file| Value::Int(file.size as i64))
                .unwrap_or(Value::Null),
        ),
        (
            "content_file",
            content_file.map(Value::str).unwrap_or(Value::Null),
        ),
        (
            "pending_operation_id",
            pending
                .map(|item| Value::str(item.operation_id.clone()))
                .unwrap_or(Value::Null),
        ),
        (
            "pending_status",
            pending
                .map(|item| Value::str(item.status.clone()))
                .unwrap_or(Value::Null),
        ),
        (
            "pending_sha256",
            pending
                .map(|item| option_string(&item.sha256))
                .unwrap_or(Value::Null),
        ),
        (
            "pending_content_file",
            pending_content_file.map(Value::str).unwrap_or(Value::Null),
        ),
    ]);
    if let Value::Object(map) = &mut value {
        // 未开始阅读源码的复核人也能从单一字段判断待传与已确认。
        map.insert("traceable".to_string(), Value::Bool(traceable));
    }
    value
}

fn text_or_null(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}

fn option_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}
