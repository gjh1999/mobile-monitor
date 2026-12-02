//! 桌面黑盒与真实代理驱动入口：
//!
//! ```text
//! lanxi-sync init    --project-dir <目录> --device-id <设备> --server-url <地址>
//! lanxi-sync status  --project-dir <目录> [--json]
//! lanxi-sync config  --project-dir <目录> [--policy high|12h|24h|on-enter] [--json]
//! lanxi-sync sync    --project-dir <目录> [--scheduled|--manual] [--json]
//! lanxi-sync merge   --project-dir <目录> [--json]        # 手动合流，立即同步并校验分支/写入权
//! lanxi-sync enter   --project-dir <目录> [--delay-ms 5000] [--no-sync] [--json]
//! lanxi-sync lease   acquire|renew|release|status --project-dir <目录> [--json]
//! lanxi-sync conflict list|resolve --project-dir <目录> [--conflict-id <id> --action ...] [--json]
//! lanxi-sync conversation status|messages|send|sync|reconcile|delete --project-dir <目录> [--json]
//! ```
//!
//! 退出码：0 完成/跳过；2 因分支或租约暂停；3 完成但有错误；1 致命错误。

use lanxi_sync::engine::Config;
use lanxi_sync::conversation_store::OutboxKey;
use lanxi_sync::handoff::{
    derive_blockers, merge_blockers, parse_inventory_file, CheckpointOptions, HandoffEngine,
};
use lanxi_sync::handoff_store::ApprovalReceiptRecord;
use lanxi_sync::json::Value;
use lanxi_sync::native_conversation::NativeConversationAdapter;
use lanxi_sync::rollback::{self, RollbackExportOptions};
use lanxi_sync::schedule::parse_policy;
use lanxi_sync::sha256::sha256_hex;
use lanxi_sync::store::now_epoch;
use lanxi_sync::{
    AdapterOutcome, ConversationAdapter, ConversationEngine, ConversationEvent,
    ConversationFaults, ConversationKind, DeletionRequest, NativeDelete, Result,
    SyncEngine, SyncError,
};
use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

struct Args {
    command: String,
    subcommand: Option<String>,
    project_dir: PathBuf,
    device_id: Option<String>,
    server_url: Option<String>,
    workspace_id: Option<String>,
    branch: Option<String>,
    token: Option<String>,
    json: bool,
    policy: Option<String>,
    action: Option<String>,
    conflict_id: Option<i64>,
    file: Option<PathBuf>,
    delay_ms: u64,
    no_sync: bool,
    scheduled: bool,
    manual: bool,
    thread_id: Option<String>,
    source_event_id: Option<String>,
    turn_id: Option<String>,
    item_id: Option<String>,
    kind: Option<String>,
    role: Option<String>,
    content: Option<String>,
    timestamp: Option<i64>,
    deletion_id: Option<String>,
    summary_file: Option<PathBuf>,
    target_thread_id: Option<String>,
    target_item_id: Option<String>,
    adapter_result: Option<String>,
    native_stdio: bool,
    sync: bool,
    handoff_id: Option<String>,
    target_device_id: Option<String>,
    base_commit: Option<String>,
    inventory: Option<PathBuf>,
    output: Option<PathBuf>,
    bundle: Option<PathBuf>,
    target_dir: Option<PathBuf>,
    baseline_manifest: Option<PathBuf>,
    target_inventory: Option<PathBuf>,
    threads_verified: bool,
    refresh: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<u8> {
    let args = match parse_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            print_usage();
            return Ok(1);
        }
    };
    match args.command.as_str() {
        "init" => {
            let config = resolve_config(&args)?;
            config.save()?;
            let value = Value::object(vec![
                ("initialized", Value::Bool(true)),
                (
                    "project_dir",
                    Value::str(config.project_dir.to_string_lossy().to_string()),
                ),
                ("workspace_id", Value::str(config.workspace_id)),
                ("device_id", Value::str(config.device_id)),
                ("server_url", Value::str(config.server_url)),
                ("branch", Value::str(config.branch)),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "status" => {
            let config = resolve_config(&args)?;
            let engine = SyncEngine::new(config)?;
            let status = engine.status()?;
            if args.json {
                println!("{}", status.to_json().serialize());
            } else {
                print_status(&status);
            }
            Ok(0)
        }
        "config" => {
            let config = resolve_config(&args)?;
            let engine = SyncEngine::new(config)?;
            let schedule = if let Some(policy) = &args.policy {
                engine.set_schedule_policy(parse_policy(policy)?)?
            } else {
                engine.schedule()?
            };
            let value = Value::object(vec![
                ("policy", Value::str(schedule.policy.as_str())),
                ("schedule", schedule.to_json()),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "sync" | "merge" => run_sync(&args, args.command == "merge" || args.manual),
        "enter" => run_enter(&args),
        "lease" => run_lease(&args),
        "conflict" => run_conflict(&args),
        "conversation" => run_conversation(&args),
        "handoff" => run_handoff(&args),
        "rollback" => run_rollback(&args),
        other => Err(SyncError::Config(format!("未知命令 {other}"))),
    }
}

fn run_sync(args: &Args, manual: bool) -> Result<u8> {
    let config = resolve_config(args)?;
    let mut engine = SyncEngine::new(config)?;
    if args.scheduled && !engine.is_due()? {
        let value = Value::object(vec![
            ("skipped", Value::Bool(true)),
            ("reason", Value::str("not_due")),
            ("schedule", engine.schedule()?.to_json()),
            ("status", engine.status()?.to_json()),
        ]);
        println!("{}", value.serialize());
        return Ok(0);
    }
    let report = if manual {
        engine.sync_once_manual()?
    } else {
        engine.sync_once()?
    };
    let status = engine.status()?;
    print_sync(&report, &status, args.json);
    Ok(exit_code(&report))
}

fn run_enter(args: &Args) -> Result<u8> {
    let config = resolve_config(args)?;
    let mut engine = SyncEngine::new(config)?;
    let schedule = engine.record_enter(args.delay_ms)?;
    if args.no_sync {
        let value = Value::object(vec![
            ("entered", Value::Bool(true)),
            ("sync_after_ms", Value::Int(args.delay_ms as i64)),
            ("schedule", schedule.to_json()),
        ]);
        println!("{}", value.serialize());
        return Ok(0);
    }
    if schedule.policy.as_str() == "on-enter" {
        std::thread::sleep(Duration::from_millis(args.delay_ms));
    }
    if !engine.is_due()? {
        let value = Value::object(vec![
            ("entered", Value::Bool(true)),
            ("skipped", Value::Bool(true)),
            ("reason", Value::str("not_due")),
            ("schedule", engine.schedule()?.to_json()),
        ]);
        println!("{}", value.serialize());
        return Ok(0);
    }
    let report = engine.sync_once()?;
    let status = engine.status()?;
    if args.json {
        let value = Value::object(vec![
            ("entered", Value::Bool(true)),
            ("schedule", engine.schedule()?.to_json()),
            ("report", report.to_json()),
            ("status", status.to_json()),
        ]);
        println!("{}", value.serialize());
    } else {
        print_sync(&report, &status, false);
    }
    Ok(exit_code(&report))
}

fn run_lease(args: &Args) -> Result<u8> {
    let config = resolve_config(args)?;
    let mut engine = SyncEngine::new(config)?;
    let action = args
        .subcommand
        .as_deref()
        .ok_or_else(|| SyncError::Config("lease 需要 acquire|renew|release|status".to_string()))?;
    let value = match action {
        "acquire" => {
            let lease = engine.lease_acquire()?;
            Value::object(vec![
                ("acquired", Value::Bool(true)),
                ("lease", lease_json(&lease)),
            ])
        }
        "renew" => {
            let lease = engine.lease_renew()?;
            Value::object(vec![
                ("renewed", Value::Bool(true)),
                ("lease", lease_json(&lease)),
            ])
        }
        "release" => {
            let lease = engine.lease_release()?;
            Value::object(vec![
                ("released", Value::Bool(true)),
                ("lease", lease_json(&lease)),
            ])
        }
        "status" => Value::object(vec![(
            "lease",
            match engine.lease_status()? {
                Some(lease) => lease_json(&lease),
                None => Value::Null,
            },
        )]),
        other => {
            return Err(SyncError::Config(format!(
                "未知 lease 动作 {other}；可选 acquire|renew|release|status"
            )))
        }
    };
    println!("{}", value.serialize());
    Ok(0)
}

fn run_conflict(args: &Args) -> Result<u8> {
    let config = resolve_config(args)?;
    let mut engine = SyncEngine::new(config)?;
    let action = args
        .subcommand
        .as_deref()
        .ok_or_else(|| SyncError::Config("conflict 需要 list|resolve".to_string()))?;
    let value = match action {
        "list" => Value::object(vec![(
            "conflicts",
            Value::Array(
                engine
                    .list_conflicts()?
                    .iter()
                    .map(conflict_json)
                    .collect(),
            ),
        )]),
        "resolve" => {
            let conflict_id = args
                .conflict_id
                .ok_or_else(|| SyncError::Config("conflict resolve 需要 --conflict-id".to_string()))?;
            let resolution = args
                .action
                .as_deref()
                .ok_or_else(|| SyncError::Config("conflict resolve 需要 --action".to_string()))?;
            engine.resolve_conflict(conflict_id, resolution, args.file.as_deref())?
        }
        other => {
            return Err(SyncError::Config(format!(
                "未知 conflict 动作 {other}；可选 list|resolve"
            )))
        }
    };
    println!("{}", value.serialize());
    Ok(0)
}

struct SimulatedAdapter {
    result: AdapterOutcome,
}

impl SimulatedAdapter {
    fn new(text: &str) -> Result<Self> {
        let result = match text {
            "delivered" | "ok" => AdapterOutcome::Delivered { receipt: None },
            // crash 由 ConversationFaults 模拟进程退出，适配器不会被调用。
            "crash" => AdapterOutcome::Delivered { receipt: None },
            "not-delivered" | "not_delivered" => AdapterOutcome::NotDelivered {
                reason: "simulated_not_delivered".to_string(),
            },
            "unknown" | "lost" => AdapterOutcome::Unknown {
                reason: "simulated_unknown".to_string(),
            },
            other => {
                return Err(SyncError::Config(format!(
                    "未知 --adapter-result {other}；可选 delivered|not-delivered|unknown"
                )))
            }
        };
        Ok(SimulatedAdapter { result })
    }
}

impl ConversationAdapter for SimulatedAdapter {
    fn deliver(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        self.result.clone()
    }

    fn probe(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        self.result.clone()
    }

    fn prepare_delete(&mut self, _thread_id: &str, _summary: &str) -> NativeDelete {
        NativeDelete::Ready
    }
}

fn read_native_frame() -> Result<Value> {
    let mut frame = Vec::new();
    std::io::stdin().lock().take(65_537).read_until(b'\n', &mut frame)?;
    if frame.len() > 65_536 || frame.last() != Some(&b'\n') {
        return Err(SyncError::Protocol("原生桥接输入缺少完整帧".to_string()));
    }
    let text = std::str::from_utf8(&frame)
        .map_err(|error| SyncError::Protocol(format!("原生桥接输入不是 UTF-8: {error}")))?;
    Value::parse(text).map_err(SyncError::Json)
}

fn native_adapter(native_stdio: bool) -> Option<Box<dyn ConversationAdapter>> {
    if native_stdio {
        return Some(Box::new(NativeConversationAdapter::new(|request| {
            let mut stdout = std::io::stdout().lock();
            let frame = Value::object(vec![("native_request", request)]);
            writeln!(stdout, "{}", frame.serialize()).ok()?;
            stdout.flush().ok()?;
            drop(stdout);
            read_native_frame().ok()
        })));
    }
    let executable = std::env::var_os("LANXI_NATIVE_BRIDGE")?;
    let script = std::env::var_os("LANXI_NATIVE_BRIDGE_SCRIPT");
    Some(Box::new(NativeConversationAdapter::new(
        move |request: Value| {
            let mut command = Command::new(&executable);
            if let Some(script) = &script {
                command.arg(script);
            }
            let mut child = command
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .ok()?;
            let input = child.stdin.take()?.write_all(request.serialize().as_bytes());
            let output = child.wait_with_output().ok()?;
            if input.is_err() || !output.status.success() {
                return None;
            }
            Value::parse(std::str::from_utf8(&output.stdout).ok()?).ok()
        },
    )))
}

fn unavailable_native_adapter() -> Box<dyn ConversationAdapter> {
    Box::new(NativeConversationAdapter::new(|request| {
        match request.get("operation").and_then(Value::as_str) {
            Some("deliver") => Some(Value::object(vec![("state", Value::str("pending"))])),
            _ => None,
        }
    }))
}

fn run_conversation(args: &Args) -> Result<u8> {
    if args.native_stdio && (args.adapter_result.is_some() || args.content.is_some()) {
        return Err(SyncError::Config("原生管道模式需要从首帧读取发送内容".to_string()));
    }
    let config = resolve_config(args)?;
    let action = args.subcommand.as_deref().ok_or_else(|| {
        SyncError::Config(
            "conversation 需要 status|send|sync|reconcile|delete|messages".to_string(),
        )
    })?;
    match action {
        "status" => {
            let engine = ConversationEngine::open_for_inspection(config)?;
            println!("{}", engine.status()?.to_json().serialize());
            Ok(0)
        }
        "messages" => {
            let thread_id = args.thread_id.as_deref().ok_or_else(|| {
                SyncError::Config("conversation messages 需要 --thread-id".to_string())
            })?;
            let engine = ConversationEngine::open_for_inspection(config)?;
            let messages = engine
                .list_messages(thread_id)?
                .iter()
                .map(|message| message.to_json())
                .collect();
            println!(
                "{}",
                Value::object(vec![("messages", Value::Array(messages))]).serialize()
            );
            Ok(0)
        }
        "send" => {
            let thread_id = args.thread_id.clone().ok_or_else(|| {
                SyncError::Config("conversation send 需要 --thread-id".to_string())
            })?;
            let item_id = args
                .item_id
                .clone()
                .or_else(|| args.source_event_id.clone())
                .ok_or_else(|| {
                    SyncError::Config(
                        "conversation send 需要 --item-id 或 --source-event-id".to_string(),
                    )
                })?;
            let source_event_id = args
                .source_event_id
                .clone()
                .unwrap_or_else(|| item_id.clone());
            let kind_text = args.kind.as_deref().unwrap_or("message");
            let kind = ConversationKind::parse(kind_text).ok_or_else(|| {
                SyncError::Config(format!(
                    "未知 --kind {kind_text}；可选 message|tool_call|tool_result|approval|turn_status"
                ))
            })?;
            let mut event = ConversationEvent {
                workspace_id: config.workspace_id.clone(),
                thread_id,
                source_event_id,
                turn_id: args
                    .turn_id
                    .clone()
                    .unwrap_or_else(|| format!("turn-{item_id}")),
                item_id,
                kind,
                role: args.role.clone().unwrap_or_else(|| "user".to_string()),
                content: if args.native_stdio {
                    read_native_frame()?.string_field("content")
                        .ok_or_else(|| SyncError::Config("原生桥接首帧缺少 content".to_string()))?
                } else {
                    args.content.clone().unwrap_or_default()
                },
                status: "pending".to_string(),
                timestamp: args.timestamp.unwrap_or_else(lanxi_sync::store::now_epoch),
            };
            let mut engine = if args.adapter_result.as_deref() == Some("crash") {
                ConversationEngine::with_faults(
                    config,
                    ConversationFaults {
                        exit_during_adapter_call: true,
                        ..ConversationFaults::default()
                    },
                )?
            } else {
                ConversationEngine::new(config)?
            };
            let key = OutboxKey {
                device_id: engine.config().device_id.clone(),
                thread_id: event.thread_id.clone(),
                source_event_id: event.source_event_id.clone(),
            };
            if args.timestamp.is_none() {
                if let Some(existing) = engine.store().conversation_outbox_get(&key)? {
                    event.timestamp = existing.timestamp;
                }
            }
            let mut adapter = match args.adapter_result.as_deref() {
                Some(result) => Box::new(SimulatedAdapter::new(result)?),
                None => native_adapter(args.native_stdio).unwrap_or_else(unavailable_native_adapter),
            };
            let report = engine.send(event, adapter.as_mut())?;
            let native_turn = engine.store().conversation_outbox_get(&key)?
                .and_then(|row| row.adapter_receipt)
                .map_or(Value::Null, Value::str);
            let value = Value::object(vec![
                ("send", report.to_json()),
                ("native_turn_id", native_turn),
                ("status", engine.status()?.to_json()),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "sync" => {
            let mut engine = ConversationEngine::new(config)?;
            let mut adapter = native_adapter(args.native_stdio).unwrap_or_else(unavailable_native_adapter);
            let report = engine.sync(adapter.as_mut())?;
            let value = Value::object(vec![
                ("report", report.to_json()),
                ("status", engine.status()?.to_json()),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "reconcile" => {
            let thread_id = args.thread_id.as_deref().ok_or_else(|| {
                SyncError::Config("conversation reconcile 需要 --thread-id".to_string())
            })?;
            let source_event_id = args.source_event_id.as_deref().ok_or_else(|| {
                SyncError::Config(
                    "conversation reconcile 需要 --source-event-id".to_string(),
                )
            })?;
            let mut engine = ConversationEngine::new(config)?;
            let mut adapter = match native_adapter(args.native_stdio) {
                Some(adapter) if args.adapter_result.is_none() => adapter,
                _ => Box::new(SimulatedAdapter::new(
                    args.adapter_result.as_deref().unwrap_or("unknown"),
                )?),
            };
            let report = engine.reconcile_send(thread_id, source_event_id, adapter.as_mut())?;
            let value = Value::object(vec![
                ("reconcile", report.to_json()),
                ("status", engine.status()?.to_json()),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "delete" => {
            let thread_id = args.thread_id.clone().ok_or_else(|| {
                SyncError::Config("conversation delete 需要 --thread-id".to_string())
            })?;
            let deletion_id = args.deletion_id.clone().ok_or_else(|| {
                SyncError::Config("conversation delete 需要 --deletion-id".to_string())
            })?;
            let summary_file = args.summary_file.as_ref().ok_or_else(|| {
                SyncError::Config("conversation delete 需要 --summary-file".to_string())
            })?;
            let target_thread_id = args.target_thread_id.clone().ok_or_else(|| {
                SyncError::Config("conversation delete 需要 --target-thread-id".to_string())
            })?;
            let target_item_id = args.target_item_id.clone().ok_or_else(|| {
                SyncError::Config("conversation delete 需要 --target-item-id".to_string())
            })?;
            let bytes = std::fs::read(summary_file).map_err(|error| {
                SyncError::Config(format!(
                    "读取摘要 {} 失败: {error}",
                    summary_file.display()
                ))
            })?;
            let request = DeletionRequest {
                thread_id,
                deletion_id,
                summary_sha256: sha256_hex(&bytes),
                target_thread_id,
                target_item_id,
            };
            let mut engine = ConversationEngine::new(config)?;
            let mut adapter = native_adapter(args.native_stdio).unwrap_or_else(unavailable_native_adapter);
            if args.sync {
                engine.sync(adapter.as_mut())?;
            }
            let report = engine.request_deletion(request, summary_file, adapter.as_mut())?;
            let value = Value::object(vec![
                ("deletion", report.to_json()),
                ("status", engine.status()?.to_json()),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        other => Err(SyncError::Config(format!(
            "未知 conversation 动作 {other}；可选 status|send|sync|reconcile|delete|messages"
        ))),
    }
}

fn run_handoff(args: &Args) -> Result<u8> {
    let config = resolve_config(args)?;
    let action = args.subcommand.as_deref().ok_or_else(|| {
        SyncError::Config(
            "handoff 需要 scan|begin|inventory|checkpoint|release|acquire|reconcile|recover|verify|status|approval"
                .to_string(),
        )
    })?;
    match action {
        "scan" => {
            let path = args
                .inventory
                .as_ref()
                .ok_or_else(|| SyncError::Config("handoff scan 需要 --inventory".to_string()))?;
            let mut inventory = parse_inventory_file(path)?;
            let derived = derive_blockers(&inventory);
            inventory.blockers = merge_blockers(&inventory.blockers, &derived);
            inventory.validate()?;
            let value = Value::object(vec![
                ("inventory", inventory.to_payload_json()),
                (
                    "inventory_sha256",
                    Value::str(inventory.sha256()),
                ),
                (
                    "blockers",
                    Value::Array(
                        inventory
                            .blockers
                            .iter()
                            .map(|blocker| blocker.to_json())
                            .collect(),
                    ),
                ),
                ("source", Value::str(path.to_string_lossy().to_string())),
            ]);
            println!("{}", value.serialize());
            Ok(0)
        }
        "begin" => {
            let handoff_id = args
                .handoff_id
                .as_deref()
                .ok_or_else(|| SyncError::Config("handoff begin 需要 --handoff-id".to_string()))?;
            let target = args.target_device_id.as_deref().ok_or_else(|| {
                SyncError::Config("handoff begin 需要 --target-device-id".to_string())
            })?;
            let engine = HandoffEngine::new(config)?;
            let outcome = engine.begin(handoff_id, target, args.base_commit.as_deref())?;
            println!("{}", outcome.to_json().serialize());
            Ok(0)
        }
        "inventory" => {
            let handoff_id = require_handoff_id(args)?;
            let inventory = args.inventory.as_ref().ok_or_else(|| {
                SyncError::Config("handoff inventory 需要 --inventory".to_string())
            })?;
            let engine = HandoffEngine::new(config)?;
            let outcome = engine.send_inventory(handoff_id, inventory)?;
            println!("{}", outcome.to_json().serialize());
            Ok(0)
        }
        "checkpoint" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            let report = engine.checkpoint(
                handoff_id,
                &CheckpointOptions {
                    sync: !args.no_sync,
                    refresh: args.refresh,
                },
            )?;
            println!("{}", report.to_json().serialize());
            if report.committed {
                Ok(0)
            } else if report.reasons.iter().any(|reason| {
                reason.starts_with("commit_snapshot") || reason.starts_with("sync_error")
            }) {
                Ok(3)
            } else {
                Ok(2)
            }
        }
        "release" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            println!("{}", engine.release(handoff_id)?.to_json().serialize());
            Ok(0)
        }
        "acquire" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            println!("{}", engine.acquire(handoff_id)?.to_json().serialize());
            Ok(0)
        }
        "reconcile" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            println!("{}", engine.reconcile(handoff_id)?.to_json().serialize());
            Ok(0)
        }
        "recover" => {
            let handoff_id = require_handoff_id(args)?;
            let target_dir = args
                .target_dir
                .as_ref()
                .ok_or_else(|| SyncError::Config("handoff recover 需要 --target-dir".to_string()))?;
            let engine = HandoffEngine::new(config)?;
            let report = engine.recover(handoff_id, target_dir)?;
            println!("{}", report.to_json().serialize());
            if report.verification.is_ok() {
                Ok(0)
            } else {
                Ok(3)
            }
        }
        "verify" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            let report = engine.verify(
                handoff_id,
                args.target_dir.as_deref(),
                args.target_inventory.as_deref(),
                args.threads_verified,
            )?;
            println!("{}", report.to_json().serialize());
            if report.verified {
                Ok(0)
            } else {
                Ok(2)
            }
        }
        "pull" => {
            let handoff_id = require_handoff_id(args)?;
            let engine = HandoffEngine::new(config)?;
            let record = engine.pull_record(handoff_id)?;
            println!(
                "{}",
                Value::object(vec![
                    ("pulled", Value::Bool(true)),
                    ("record", record.to_json()),
                ])
                .serialize()
            );
            Ok(0)
        }
        "status" => {
            let engine = HandoffEngine::new(config)?;
            let status = engine.status(args.handoff_id.as_deref())?;
            println!("{}", status.to_json().serialize());
            Ok(0)
        }
        "approval" => {
            let file = args.file.as_ref().ok_or_else(|| {
                SyncError::Config("handoff approval 需要 --file <回执 JSON>".to_string())
            })?;
            let text = if file.as_os_str() == "-" {
                let mut text = String::new();
                std::io::stdin().take(65_537).read_to_string(&mut text)?;
                if text.len() > 65_536 {
                    return Err(SyncError::Config("审批回执超过 65536 字节".to_string()));
                }
                text
            } else {
                std::fs::read_to_string(file).map_err(|error| {
                    SyncError::Config(format!("读取审批回执 {} 失败: {error}", file.display()))
                })?
            };
            let value = Value::parse(&text).map_err(SyncError::Json)?;
            let items = match &value {
                Value::Array(items) => items.clone(),
                Value::Object(_) => value
                    .get("receipts")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        SyncError::Config("审批回执文件缺少 receipts 数组".to_string())
                    })?
                    .to_vec(),
                _ => {
                    return Err(SyncError::Config(
                        "审批回执必须是数组或含 receipts 的对象".to_string(),
                    ))
                }
            };
            let mut receipts = Vec::new();
            for item in items {
                let decision = require_field(&item, "decision")?;
                if decision != "accept_once" && decision != "deny" {
                    return Err(SyncError::Config(format!(
                        "未知审批决定 {decision}；可选 accept_once|deny"
                    )));
                }
                let status = require_field(&item, "status")?;
                if !matches!(status.as_str(), "executed" | "rejected" | "unknown") {
                    return Err(SyncError::Config(format!(
                        "未知执行回执 {status}；可选 executed|rejected|unknown"
                    )));
                }
                receipts.push(ApprovalReceiptRecord {
                    decision_id: require_field(&item, "decision_id")?,
                    request_id: require_field(&item, "request_id")?,
                    thread_id: require_field(&item, "thread_id")?,
                    source_device_id: require_field(&item, "source_device_id")?,
                    decision,
                    status,
                    receipt_json: item.serialize(),
                    recorded_at: now_epoch(),
                });
            }
            let engine = HandoffEngine::new(config)?;
            let imported = engine.import_approval_receipts(&receipts)?;
            println!(
                "{}",
                Value::object(vec![
                    ("imported", Value::Int(imported as i64)),
                    ("approvals", Value::Int(receipts.len() as i64)),
                ])
                .serialize()
            );
            Ok(0)
        }
        other => Err(SyncError::Config(format!(
            "未知 handoff 动作 {other}；可选 scan|begin|inventory|checkpoint|release|acquire|reconcile|recover|verify|status|approval"
        ))),
    }
}

fn run_rollback(args: &Args) -> Result<u8> {
    let config = resolve_config(args)?;
    let action = args.subcommand.as_deref().ok_or_else(|| {
        SyncError::Config("rollback 需要 export|verify|apply".to_string())
    })?;
    match action {
        "export" => {
            let output = args.output.as_ref().ok_or_else(|| {
                SyncError::Config("rollback export 需要 --output".to_string())
            })?;
            let report = rollback::export(
                &config.project_dir,
                &config.state_dir(),
                &RollbackExportOptions {
                    handoff_id: args.handoff_id.clone(),
                    baseline_manifest: args.baseline_manifest.clone(),
                },
                output,
            )?;
            println!("{}", report.to_json().serialize());
            Ok(0)
        }
        "verify" => {
            let bundle = args
                .bundle
                .as_ref()
                .ok_or_else(|| SyncError::Config("rollback verify 需要 --bundle".to_string()))?;
            let report = rollback::verify(bundle)?;
            println!("{}", report.to_json().serialize());
            if report.ok {
                Ok(0)
            } else {
                Ok(3)
            }
        }
        "apply" => {
            let bundle = args
                .bundle
                .as_ref()
                .ok_or_else(|| SyncError::Config("rollback apply 需要 --bundle".to_string()))?;
            let target_dir = args.target_dir.as_ref().ok_or_else(|| {
                SyncError::Config("rollback apply 需要 --target-dir".to_string())
            })?;
            let report = rollback::apply(bundle, target_dir)?;
            println!("{}", report.to_json().serialize());
            if report.verification_errors.is_empty() {
                Ok(0)
            } else {
                Ok(3)
            }
        }
        other => Err(SyncError::Config(format!(
            "未知 rollback 动作 {other}；可选 export|verify|apply"
        ))),
    }
}

fn require_handoff_id(args: &Args) -> Result<&str> {
    args.handoff_id.as_deref().ok_or_else(|| {
        SyncError::Config("该 handoff 动作需要 --handoff-id".to_string())
    })
}

fn require_field(value: &Value, key: &str) -> Result<String> {
    value
        .string_field(key)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| SyncError::Config(format!("审批回执缺少 {key}")))
}

fn print_sync(report: &lanxi_sync::SyncReport, status: &lanxi_sync::StatusReport, json: bool) {
    if json {
        let value = Value::object(vec![
            ("report", report.to_json()),
            ("status", status.to_json()),
        ]);
        println!("{}", value.serialize());
        return;
    }
    println!(
        "sync: scanned={} queued={} committed={} applied={} conflicts={} cursor={}->{} ack={}->{}",
        report.scanned,
        report.queued,
        report.uploads_committed,
        report.events_applied,
        report.conflicts,
        report.cursor_before,
        report.cursor_after,
        report.ack_before,
        report.ack_after
    );
    if let Some(reason) = &report.paused_reason {
        println!("paused: {reason}");
    }
    for warning in &report.warnings {
        println!("warning: {warning}");
    }
    for error in &report.errors {
        println!("error: {error}");
    }
}

fn exit_code(report: &lanxi_sync::SyncReport) -> u8 {
    if report.paused {
        2
    } else if !report.errors.is_empty() {
        3
    } else {
        0
    }
}

fn resolve_config(args: &Args) -> Result<Config> {
    Config::resolve(
        &args.project_dir,
        args.device_id.as_deref(),
        args.server_url.as_deref(),
        args.workspace_id.as_deref(),
        args.branch.as_deref(),
        args.token.as_deref(),
    )
}

fn parse_args() -> std::result::Result<Args, String> {
    let mut positionals = Vec::new();
    let mut project_dir = None;
    let mut device_id = None;
    let mut server_url = None;
    let mut workspace_id = None;
    let mut branch = None;
    let mut token = None;
    let mut json = false;
    let mut policy = None;
    let mut action = None;
    let mut conflict_id = None;
    let mut file = None;
    let mut delay_ms = 5000u64;
    let mut no_sync = false;
    let mut scheduled = false;
    let mut manual = false;
    let mut thread_id = None;
    let mut source_event_id = None;
    let mut turn_id = None;
    let mut item_id = None;
    let mut kind = None;
    let mut role = None;
    let mut content = None;
    let mut native_stdio = false;
    let mut timestamp = None;
    let mut deletion_id = None;
    let mut summary_file = None;
    let mut target_thread_id = None;
    let mut target_item_id = None;
    let mut adapter_result = None;
    let mut sync = false;
    let mut handoff_id = None;
    let mut target_device_id = None;
    let mut base_commit = None;
    let mut inventory = None;
    let mut output = None;
    let mut bundle = None;
    let mut target_dir = None;
    let mut baseline_manifest = None;
    let mut target_inventory = None;
    let mut threads_verified = false;
    let mut refresh = false;
    let mut iterator = std::env::args().skip(1);
    while let Some(argument) = iterator.next() {
        match argument.as_str() {
            "--help" | "-h" => {
                print_usage();
                std::process::exit(0);
            }
            "--json" => json = true,
            "--native-stdio" => native_stdio = true,
            "--no-sync" => no_sync = true,
            "--scheduled" => scheduled = true,
            "--manual" => manual = true,
            "--sync" => sync = true,
            "--threads-verified" => threads_verified = true,
            "--refresh" => refresh = true,
            "--handoff-id" => handoff_id = Some(next_value(&mut iterator, "--handoff-id")?),
            "--target-device-id" => {
                target_device_id = Some(next_value(&mut iterator, "--target-device-id")?)
            }
            "--base-commit" => base_commit = Some(next_value(&mut iterator, "--base-commit")?),
            "--inventory" => {
                inventory = Some(PathBuf::from(next_value(&mut iterator, "--inventory")?))
            }
            "--output" => output = Some(PathBuf::from(next_value(&mut iterator, "--output")?)),
            "--bundle" => bundle = Some(PathBuf::from(next_value(&mut iterator, "--bundle")?)),
            "--target-dir" => {
                target_dir = Some(PathBuf::from(next_value(&mut iterator, "--target-dir")?))
            }
            "--baseline-manifest" => {
                baseline_manifest = Some(PathBuf::from(next_value(
                    &mut iterator,
                    "--baseline-manifest",
                )?))
            }
            "--target-inventory" => {
                target_inventory = Some(PathBuf::from(next_value(
                    &mut iterator,
                    "--target-inventory",
                )?))
            }
            "--thread-id" => thread_id = Some(next_value(&mut iterator, "--thread-id")?),
            "--source-event-id" => {
                source_event_id = Some(next_value(&mut iterator, "--source-event-id")?)
            }
            "--turn-id" => turn_id = Some(next_value(&mut iterator, "--turn-id")?),
            "--item-id" => item_id = Some(next_value(&mut iterator, "--item-id")?),
            "--kind" => kind = Some(next_value(&mut iterator, "--kind")?),
            "--role" => role = Some(next_value(&mut iterator, "--role")?),
            "--content" => content = Some(next_value(&mut iterator, "--content")?),
            "--content-stdin" => {
                let mut text = String::new();
                std::io::stdin().take(8193).read_to_string(&mut text)
                    .map_err(|error| format!("读取消息正文失败: {error}"))?;
                if text.len() > 8192 {
                    return Err("消息正文超过 8192 字节".to_string());
                }
                content = Some(text);
            }
            "--timestamp" => {
                timestamp = Some(
                    next_value(&mut iterator, "--timestamp")?
                        .parse::<i64>()
                        .map_err(|_| "--timestamp 需要整数".to_string())?,
                )
            }
            "--deletion-id" => {
                deletion_id = Some(next_value(&mut iterator, "--deletion-id")?)
            }
            "--summary-file" => {
                summary_file = Some(PathBuf::from(next_value(&mut iterator, "--summary-file")?))
            }
            "--target-thread-id" => {
                target_thread_id = Some(next_value(&mut iterator, "--target-thread-id")?)
            }
            "--target-item-id" => {
                target_item_id = Some(next_value(&mut iterator, "--target-item-id")?)
            }
            "--adapter-result" => {
                adapter_result = Some(next_value(&mut iterator, "--adapter-result")?)
            }
            "--project-dir" => {
                project_dir = Some(PathBuf::from(next_value(&mut iterator, "--project-dir")?))
            }
            "--device-id" => device_id = Some(next_value(&mut iterator, "--device-id")?),
            "--server-url" => server_url = Some(next_value(&mut iterator, "--server-url")?),
            "--workspace-id" => workspace_id = Some(next_value(&mut iterator, "--workspace-id")?),
            "--branch" => branch = Some(next_value(&mut iterator, "--branch")?),
            "--token" => token = Some(next_value(&mut iterator, "--token")?),
            "--policy" => policy = Some(next_value(&mut iterator, "--policy")?),
            "--action" => action = Some(next_value(&mut iterator, "--action")?),
            "--conflict-id" => {
                conflict_id = Some(
                    next_value(&mut iterator, "--conflict-id")?
                        .parse::<i64>()
                        .map_err(|_| "--conflict-id 需要整数".to_string())?,
                )
            }
            "--file" => file = Some(PathBuf::from(next_value(&mut iterator, "--file")?)),
            "--delay-ms" => {
                delay_ms = next_value(&mut iterator, "--delay-ms")?
                    .parse::<u64>()
                    .map_err(|_| "--delay-ms 需要非负整数".to_string())?
            }
            other if other.starts_with('-') => return Err(format!("未知参数 {other}")),
            other => positionals.push(other.to_string()),
        }
    }
    let mut positionals = positionals.into_iter();
    let command = positionals
        .next()
        .ok_or_else(|| {
            "缺少命令 init|status|config|sync|merge|enter|lease|conflict|conversation|handoff|rollback"
                .to_string()
        })?;
    let subcommand = positionals.next();
    if positionals.next().is_some() {
        return Err("多余的参数".to_string());
    }
    let project_dir = project_dir.ok_or_else(|| "缺少 --project-dir".to_string())?;
    Ok(Args {
        command,
        subcommand,
        project_dir,
        device_id,
        server_url,
        workspace_id,
        branch,
        token,
        json,
        policy,
        action,
        conflict_id,
        file,
        delay_ms,
        no_sync,
        scheduled,
        manual,
        thread_id,
        source_event_id,
        turn_id,
        item_id,
        kind,
        role,
        content,
        timestamp,
        deletion_id,
        summary_file,
        target_thread_id,
        target_item_id,
        adapter_result,
        native_stdio,
        sync,
        handoff_id,
        target_device_id,
        base_commit,
        inventory,
        output,
        bundle,
        target_dir,
        baseline_manifest,
        target_inventory,
        threads_verified,
        refresh,
    })
}

fn next_value(
    iterator: &mut impl Iterator<Item = String>,
    flag: &str,
) -> std::result::Result<String, String> {
    iterator
        .next()
        .ok_or_else(|| format!("参数 {flag} 缺少取值"))
}

fn print_usage() {
    eprintln!(
        "用法:\n  lanxi-sync init    --project-dir <目录> --device-id <设备> --server-url <地址> [--workspace-id <ID>] [--branch <分支>] [--token <令牌>]\n  lanxi-sync status  --project-dir <目录> [--json]\n  lanxi-sync config  --project-dir <目录> [--policy high|12h|24h|on-enter] [--json]\n  lanxi-sync sync    --project-dir <目录> [--scheduled|--manual] [--json]\n  lanxi-sync merge   --project-dir <目录> [--json]\n  lanxi-sync enter   --project-dir <目录> [--delay-ms 5000] [--no-sync] [--json]\n  lanxi-sync lease   acquire|renew|release|status --project-dir <目录> [--json]\n  lanxi-sync conflict list|resolve --project-dir <目录> [--conflict-id <id> --action keep-local|keep-remote|merge|accept-delete] [--file <合并结果>] [--json]\n  lanxi-sync conversation status|messages|send|sync|reconcile|delete --project-dir <目录> [--thread-id <线程>] [--item-id <条目>] [--content <文本>] [--adapter-result delivered|not-delivered|unknown|crash] [--json]\n  lanxi-sync handoff scan|begin|inventory|checkpoint|release|acquire|reconcile|recover|verify|status|approval --project-dir <目录> [--handoff-id <ID>] [--inventory <清单>] [--target-device-id <设备>] [--target-dir <空目录>] [--json]\n  lanxi-sync rollback export|verify|apply --project-dir <目录> [--output <目录>] [--bundle <目录>] [--target-dir <空目录>] [--handoff-id <ID>] [--baseline-manifest <清单>] [--json]\nWindows 正式服务使用 HTTPS，本机夹具可使用 HTTP。"
    );
}

fn lease_json(lease: &lanxi_sync::protocol::Lease) -> Value {
    Value::object(vec![
        ("lease_id", Value::str(lease.lease_id.clone())),
        ("device_id", Value::str(lease.device_id.clone())),
        ("fencing_token", Value::Int(lease.fencing_token)),
        ("expires_at", Value::Int(lease.expires_at)),
    ])
}

fn conflict_json(conflict: &lanxi_sync::store::ConflictRecord) -> Value {
    Value::object(vec![
        ("id", Value::Int(conflict.id)),
        ("path", Value::str(conflict.path.clone())),
        ("reason", Value::str(conflict.reason.clone())),
        ("local_sha256", option_string(&conflict.local_sha256)),
        ("remote_sha256", option_string(&conflict.remote_sha256)),
        ("local_copy", option_string(&conflict.local_copy)),
        ("remote_copy", option_string(&conflict.remote_copy)),
        ("remote_deleted", Value::Bool(conflict.remote_deleted)),
        ("event_key", option_string(&conflict.event_key)),
        ("created_at", Value::Int(conflict.created_at)),
    ])
}

fn option_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::str(text.clone()),
        None => Value::Null,
    }
}

fn print_status(status: &lanxi_sync::StatusReport) {
    println!(
        "project={} workspace={} device={} server={}",
        status.config.project_dir.display(),
        status.config.workspace_id,
        status.config.device_id,
        status.config.server_url
    );
    println!(
        "branch: registered={} state={} ok={}",
        status.config.branch,
        status.branch_state.as_text(),
        status.branch_state.is_ok()
    );
    if let Some(reason) = status.branch_state.paused_reason() {
        println!("paused: {reason}");
    }
    println!(
        "cursor={} last_ack={} sqlite={} unfinished_applications={}",
        status.cursor.last_applied_seq,
        status.cursor.last_ack_seq,
        status.sqlite_version,
        status.unfinished_applications
    );
    println!(
        "schedule: policy={} due={} next_due_at={:?} last_success_at={:?}",
        status.schedule.policy.as_str(),
        status.schedule.is_due(lanxi_sync::store::now_epoch()),
        status.schedule.next_due_at,
        status.schedule.last_success_at
    );
    if let Some(lease) = &status.lease {
        println!(
            "lease: {} token={} expires_at={}",
            lease.lease_id, lease.fencing_token, lease.expires_at
        );
    }
    for file in &status.local_files {
        println!("file {} {} {}", file.path, file.sha256, file.size);
    }
    for baseline in &status.baselines {
        println!(
            "baseline {} v{} deleted={} sha={}",
            baseline.path,
            baseline.version,
            baseline.deleted,
            baseline.sha256.clone().unwrap_or_else(|| "-".to_string())
        );
    }
    for pending in &status.pending {
        println!(
            "pending {} {} {} status={} attempts={}",
            pending.operation_id, pending.path, pending.op_type, pending.status, pending.attempts
        );
    }
    for conflict in &status.conflicts {
        println!(
            "conflict {} local={:?} remote={:?} local_copy={:?} remote_copy={:?}",
            conflict.path,
            conflict.local_sha256,
            conflict.remote_sha256,
            conflict.local_copy,
            conflict.remote_copy
        );
    }
}
