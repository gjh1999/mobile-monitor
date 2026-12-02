//! P3 本机交接端到端自测。
//!
//! 覆盖第十六章 P3 用例中属于本机核心的部分：
//! - 同一项目两个任务 + 一个 IDE 占用，任一未释放时保持等待；
//! - 冻结后清单变化必须重新 inventory，并登记 new_writer；
//! - 上传后断线：按同一操作 ID 重试，待传与已确认修改分开；
//! - 稳定检查点、固定快照、目标空目录恢复与未核验不能执行；
//! - 回滚导出包含文件增量、待传项、会话轮次、摘要、删除标记与审批回执；
//! - 黑盒 CLI 驱动并写出证据。

use lanxi_sync::conversation::{
    AdapterOutcome, ConversationAdapter, ConversationEngine, ConversationEvent, ConversationKind,
    NativeDelete, NoopAdapter,
};
use lanxi_sync::conversation_store::{ConversationDeletionRow, ConversationTombstoneRow};
use lanxi_sync::fixture_server::{fixture, FixtureOptions, FixtureServer};
use lanxi_sync::handoff::{CheckpointOptions, HandoffEngine};
use lanxi_sync::handoff_store::ApprovalReceiptRecord;
use lanxi_sync::json::Value;
use lanxi_sync::rollback::{self, RollbackExportOptions};
use lanxi_sync::sha256::sha256_hex;
use lanxi_sync::store::Store;
use lanxi_sync::{Config, SyncEngine};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn test_root(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-work")
        .join(format!(
            "p3-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn init_git(project: &Path) {
    fs::create_dir_all(project.join(".git").join("refs").join("heads")).unwrap();
    fs::write(
        project.join(".git").join("HEAD"),
        format!("ref: refs/heads/{}\n", fixture::BRANCH),
    )
    .unwrap();
    fs::write(
        project
            .join(".git")
            .join("refs")
            .join("heads")
            .join(fixture::BRANCH),
        "0123456789abcdef0123456789abcdef01234567\n",
    )
    .unwrap();
}

fn write_file(project: &Path, relative: &str, bytes: &[u8]) {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

fn make_project(root: &Path, name: &str, device: &str, server_url: &str) -> Config {
    let project = root.join(name);
    fs::create_dir_all(&project).unwrap();
    init_git(&project);
    write_file(&project, "p", fixture::V7.as_bytes());
    let config = Config {
        project_dir: project,
        workspace_id: fixture::WORKSPACE.to_string(),
        device_id: device.to_string(),
        token: device.to_string(),
        server_url: server_url.to_string(),
        branch: fixture::BRANCH.to_string(),
    };
    config.save().unwrap();
    config
}

fn bootstrap(config: &Config) {
    let mut engine = SyncEngine::new(config.clone()).unwrap();
    let report = engine.sync_once().unwrap();
    assert!(!report.paused, "{report:?}");
    assert_eq!(report.cursor_after, fixture::HEAD_SEQ, "{report:?}");
    assert_eq!(report.ack_after, fixture::HEAD_SEQ, "{report:?}");
}

fn task(task_id: &str, thread_id: &str, state: &str) -> Value {
    Value::object(vec![
        ("task_id", Value::str(task_id)),
        ("thread_id", Value::str(thread_id)),
        ("state", Value::str(state)),
    ])
}

fn thread_row(
    thread_id: &str,
    turn_id: &str,
    native_seed: char,
    owner: &str,
    approvals: &[&str],
) -> Value {
    Value::object(vec![
        ("thread_id", Value::str(thread_id)),
        ("last_completed_turn_id", Value::str(turn_id)),
        (
            "native_sha256",
            Value::str(native_seed.to_string().repeat(64)),
        ),
        ("owner_device_id", Value::str(owner)),
        (
            "pending_approval_ids",
            Value::Array(approvals.iter().map(|value| Value::str(*value)).collect()),
        ),
    ])
}

fn ide_row(occupancy_id: &str, device: &str, path_id: &str, state: &str) -> Value {
    Value::object(vec![
        ("occupancy_id", Value::str(occupancy_id)),
        ("device_id", Value::str(device)),
        ("path_id", Value::str(path_id)),
        ("state", Value::str(state)),
    ])
}

fn write_inventory(
    path: &Path,
    tasks: Vec<Value>,
    threads: Vec<Value>,
    ide: Vec<Value>,
) -> Value {
    let value = Value::object(vec![
        ("tasks", Value::Array(tasks)),
        ("threads", Value::Array(threads)),
        ("ide_occupancies", Value::Array(ide)),
        ("blockers", Value::Array(Vec::new())),
    ]);
    fs::write(path, value.serialize()).unwrap();
    value
}

fn blocker_keys(receipt: &lanxi_sync::handoff::HandoffReceipt) -> BTreeSet<String> {
    receipt
        .blockers
        .iter()
        .map(|blocker| format!("{}:{}", blocker.kind, blocker.id))
        .collect()
}

fn read_manifest(bundle: &Path) -> Value {
    Value::parse(&fs::read_to_string(bundle.join("manifest.json")).unwrap()).unwrap()
}

fn manifest_file<'a>(manifest: &'a Value, path: &str) -> &'a Value {
    manifest
        .get("files")
        .and_then(Value::as_array)
        .unwrap()
        .iter()
        .find(|row| row.string_field("path").as_deref() == Some(path))
        .unwrap_or_else(|| panic!("manifest 缺少 {path}"))
}

struct UnknownAdapter;

impl ConversationAdapter for UnknownAdapter {
    fn deliver(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        AdapterOutcome::Unknown {
            reason: "native_receipt_lost".to_string(),
        }
    }

    fn prepare_delete(&mut self, _thread_id: &str, _summary: &str) -> NativeDelete {
        NativeDelete::Ready
    }
}

#[test]
fn two_tasks_and_one_ide_block_until_all_released_then_target_recovers() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("block");
    let config_a = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config_a);
    let inventory_path = root.join("inventory.json");

    write_inventory(
        &inventory_path,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-2", "thread-2", "running"),
        ],
        vec![
            thread_row("thread-1", "turn-9", 'a', fixture::DEVICE_A, &[]),
            thread_row(
                "thread-2",
                "turn-3",
                'b',
                fixture::DEVICE_A,
                &["AP-1"],
            ),
        ],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "open")],
    );

    let engine_a = HandoffEngine::new(config_a.clone()).unwrap();
    let begin = engine_a
        .begin("h1", fixture::DEVICE_B, Some("0123456789abcdef0123456789abcdef01234567"))
        .unwrap();
    assert_eq!(begin.receipt.state, "QUIESCING");
    assert!(begin.receipt.fencing_token > 0);
    assert!(!begin.receipt.execution_allowed);

    let first = engine_a.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(first.receipt.state, "QUIESCING");
    let blockers = blocker_keys(&first.receipt);
    assert!(blockers.contains("active_task:task-2"), "{blockers:?}");
    assert!(blockers.contains("approval_unknown:AP-1"), "{blockers:?}");
    assert!(blockers.contains("ide_occupied:ide-1"), "{blockers:?}");

    let blocked = engine_a
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(!blocked.committed);
    assert!(blocked.reasons.iter().any(|reason| reason.starts_with("blocker:")));
    write_evidence("block-blocked-checkpoint.json", &blocked.to_json());

    // 只结束线程二、清空审批；IDE 仍打开时必须继续等待。
    write_inventory(
        &inventory_path,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-2", "thread-2", "completed"),
        ],
        vec![
            thread_row("thread-1", "turn-9", 'a', fixture::DEVICE_A, &[]),
            thread_row("thread-2", "turn-3", 'b', fixture::DEVICE_A, &[]),
        ],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "open")],
    );
    let second = engine_a.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(second.receipt.state, "QUIESCING");
    assert_eq!(
        blocker_keys(&second.receipt),
        BTreeSet::from(["ide_occupied:ide-1".to_string()])
    );
    let still_blocked = engine_a
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(!still_blocked.committed);

    // 释放 IDE 后才进入 SYNCING 并提交稳定检查点。
    write_inventory(
        &inventory_path,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-2", "thread-2", "completed"),
        ],
        vec![
            thread_row("thread-1", "turn-9", 'a', fixture::DEVICE_A, &[]),
            thread_row("thread-2", "turn-3", 'b', fixture::DEVICE_A, &[]),
        ],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let released = engine_a.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(released.receipt.state, "SYNCING");
    assert!(released.receipt.blockers.is_empty());

    let checkpoint = engine_a
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: true,
                refresh: false,
            },
        )
        .unwrap();
    assert!(checkpoint.committed, "{:?}", checkpoint.reasons);
    write_evidence("block-checkpoint.json", &checkpoint.to_json());
    assert_eq!(checkpoint.record.as_ref().unwrap().state, "SNAPSHOT_COMMITTED");
    let snapshot_id = checkpoint.snapshot_id.clone().unwrap();
    let manifest_sha256 = checkpoint.manifest_sha256.clone().unwrap();
    assert_eq!(manifest_sha256.len(), 64);

    let release = engine_a.release("h1").unwrap();
    assert_eq!(release.receipt.state, "LEASE_RELEASED");

    // 目标端从服务端取回同一交接记录，按代次取得并核验。
    let config_b = make_project(&root, "b", fixture::DEVICE_B, &server.base_url);
    let engine_b = HandoffEngine::new(config_b).unwrap();
    let acquire = engine_b.acquire("h1").unwrap();
    assert_eq!(acquire.receipt.state, "TARGET_ACQUIRED");
    assert!(!acquire.receipt.execution_allowed);
    assert_eq!(
        acquire.record.fencing_token, acquire.receipt.fencing_token,
        "目标端应拿到新代次"
    );
    let reconcile = engine_b.reconcile("h1").unwrap();
    assert_eq!(reconcile.receipt.state, "RECONCILING");
    assert!(!reconcile.receipt.execution_allowed);

    let non_empty = root.join("recovered-non-empty");
    fs::create_dir_all(&non_empty).unwrap();
    write_file(&non_empty, "leftover.txt", b"leftover");
    let error = engine_b.recover("h1", &non_empty).unwrap_err();
    assert!(error.to_string().contains("非空"), "{error}");
    assert_eq!(
        fs::read(non_empty.join("leftover.txt")).unwrap(),
        b"leftover"
    );

    let recovered = root.join("recovered");
    let recovery = engine_b.recover("h1", &recovered).unwrap();
    write_evidence("block-recovery.json", &recovery.to_json());
    assert!(recovery.empty_before);
    assert!(recovery.verification.is_ok(), "{recovery:?}");
    assert_eq!(
        fs::read(recovered.join("p")).unwrap(),
        fixture::V7.as_bytes()
    );
    assert!(!recovered.join("q").exists());
    assert_eq!(recovery.snapshot_id, snapshot_id);
    assert_eq!(recovery.manifest_sha256, manifest_sha256);

    let target_inventory = root.join("target-inventory.json");
    write_inventory(
        &target_inventory,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-2", "thread-2", "completed"),
        ],
        vec![
            thread_row("thread-1", "turn-9", 'a', fixture::DEVICE_A, &[]),
            thread_row("thread-2", "turn-3", 'b', fixture::DEVICE_A, &[]),
        ],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );

    let unverified = engine_b
        .verify("h1", Some(&recovered), None, false)
        .unwrap();
    assert!(!unverified.sent);
    assert!(!unverified.verified);
    assert!(unverified
        .reasons
        .iter()
        .any(|reason| reason == "threads_unverified"));

    write_evidence("block-verify-unverified.json", &unverified.to_json());
    let verified = engine_b
        .verify("h1", Some(&recovered), Some(&target_inventory), false)
        .unwrap();
    write_evidence("block-verify.json", &verified.to_json());
    assert!(verified.sent, "{:?}", verified.reasons);
    assert!(verified.verified, "{:?}", verified.reasons);
    assert_eq!(verified.record.as_ref().unwrap().state, "ACTIVE");
    assert!(verified
        .record
        .as_ref()
        .unwrap()
        .execution_allowed);

    let state = server.state().lock().unwrap();
    let handoff = state.handoffs.get("h1").unwrap();
    assert_eq!(handoff.state, "ACTIVE");
    assert!(handoff.execution_allowed);
    assert_eq!(handoff.snapshot_id.as_deref(), Some(snapshot_id.as_str()));
}

#[test]
fn inventory_change_after_freeze_requires_reinventory_and_blocks() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("change");
    let config_a = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config_a);
    let inventory_path = root.join("inventory.json");

    write_inventory(
        &inventory_path,
        vec![task("task-1", "thread-1", "completed")],
        vec![thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[])],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let engine = HandoffEngine::new(config_a).unwrap();
    engine.begin("h1", fixture::DEVICE_B, None).unwrap();
    let first = engine.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(first.receipt.state, "SYNCING");

    // 冻结后出现新的在途任务、线程和 IDE 占用。
    write_inventory(
        &inventory_path,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-3", "thread-3", "running"),
        ],
        vec![
            thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[]),
            thread_row("thread-3", "turn-0", 'c', fixture::DEVICE_A, &[]),
        ],
        vec![
            ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed"),
            ide_row("ide-2", fixture::DEVICE_A, "path-2", "open"),
        ],
    );
    let changed = engine
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(changed.inventory_changed, "{:?}", changed.reasons);
    assert!(!changed.committed);
    write_evidence("change-inventory-checkpoint.json", &changed.to_json());
    let record = changed.record.as_ref().unwrap();
    assert_eq!(record.state, "QUIESCING");
    assert!(record.snapshot_id.is_none());
    let server_blockers = {
        let state = server.state().lock().unwrap();
        let handoff = state.handoffs.get("h1").unwrap();
        handoff
            .inventory
            .get("blockers")
            .and_then(Value::as_array)
            .unwrap()
            .iter()
            .map(|blocker| {
                format!(
                    "{}:{}",
                    blocker.string_field("kind").unwrap_or_default(),
                    blocker.string_field("id").unwrap_or_default()
                )
            })
            .collect::<BTreeSet<_>>()
    };
    assert!(server_blockers.contains("new_writer:task-3"), "{server_blockers:?}");
    assert!(server_blockers.contains("new_writer:thread-3"), "{server_blockers:?}");
    assert!(server_blockers.contains("new_writer:ide-2"), "{server_blockers:?}");
    assert!(server_blockers.contains("active_task:task-3"), "{server_blockers:?}");
    assert!(server_blockers.contains("ide_occupied:ide-2"), "{server_blockers:?}");

    // 释放新增占用后重新 inventory，检查点才能提交。
    write_inventory(
        &inventory_path,
        vec![task("task-1", "thread-1", "completed")],
        vec![thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[])],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let cleared = engine.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(cleared.receipt.state, "SYNCING");
    let checkpoint = engine
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: true,
                refresh: false,
            },
        )
        .unwrap();
    assert!(checkpoint.committed, "{:?}", checkpoint.reasons);
}

#[test]
fn upload_disconnect_keeps_pending_separate_from_confirmed_and_checkpoint_waits() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("disconnect");
    let config_a = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config_a);

    write_file(&config_a.project_dir, "p", fixture::V8.as_bytes());
    // 客户端单次请求最多尝试 3 次；全部丢失响应，保持待核对状态。
    server.set_drop_commit_responses(3);
    let mut engine = SyncEngine::new(config_a.clone()).unwrap();
    let first = engine.sync_once().unwrap();
    assert_eq!(first.uploads_committed, 0, "{first:?}");
    assert!(!first.errors.is_empty());
    let pending = engine.store().list_pending().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].status, "awaiting_receipt");
    assert_eq!(pending[0].path, "p");

    let inventory_path = root.join("inventory.json");
    write_inventory(
        &inventory_path,
        vec![task("task-1", "thread-1", "completed")],
        vec![thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[])],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let handoff = HandoffEngine::new(config_a.clone()).unwrap();
    handoff.begin("h1", fixture::DEVICE_B, None).unwrap();
    let inventory = handoff.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(inventory.receipt.state, "SYNCING");

    let blocked = handoff
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(!blocked.committed);
    assert!(
        blocked
            .reasons
            .iter()
            .any(|reason| reason.starts_with("pending_upload:awaiting_receipt")),
        "{:?}",
        blocked.reasons
    );
    write_evidence("disconnect-blocked-checkpoint.json", &blocked.to_json());

    let pending_bundle = root.join("rollback-pending");
    let pending_export = rollback::export(
        &config_a.project_dir,
        &config_a.state_dir(),
        &RollbackExportOptions {
            handoff_id: Some("h1".to_string()),
            baseline_manifest: None,
        },
        &pending_bundle,
    )
    .unwrap();
    write_evidence(
        "disconnect-export-pending.json",
        &pending_export.to_json(),
    );
    assert_eq!(pending_export.unknown, 1, "{pending_export:?}");
    assert_eq!(pending_export.pending, 0);
    let manifest = read_manifest(&pending_bundle);
    let p_entry = manifest_file(&manifest, "p");
    // 本地已按服务端事件追平内容，但提交回执未确认；回滚包必须保留 unknown。
    assert_eq!(
        p_entry.string_field("confirmation").as_deref(),
        Some("unknown")
    );
    assert_eq!(
        p_entry.string_field("current_sha256").as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
    assert_eq!(
        p_entry.string_field("pending_status").as_deref(),
        Some("awaiting_receipt")
    );
    assert!(p_entry.string_field("pending_operation_id").is_some());
    assert!(p_entry.string_field("content_file").is_some());

    // 重连后按原 operation_id 重试，服务端回放既有回执。
    let second = engine.sync_once().unwrap();
    assert!(second.errors.is_empty(), "{second:?}");
    assert_eq!(second.uploads_committed, 1);
    assert!(engine.store().list_pending().unwrap().is_empty());
    assert_eq!(
        engine
            .store()
            .get_path_state("p")
            .unwrap()
            .unwrap()
            .sha256
            .as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );

    let confirmed_bundle = root.join("rollback-confirmed");
    let confirmed_export = rollback::export(
        &config_a.project_dir,
        &config_a.state_dir(),
        &RollbackExportOptions {
            handoff_id: Some("h1".to_string()),
            baseline_manifest: None,
        },
        &confirmed_bundle,
    )
    .unwrap();
    write_evidence(
        "disconnect-export-confirmed.json",
        &confirmed_export.to_json(),
    );
    assert_eq!(confirmed_export.unknown, 0);
    assert_eq!(confirmed_export.pending, 0);
    let confirmed_manifest = read_manifest(&confirmed_bundle);
    let p_confirmed = manifest_file(&confirmed_manifest, "p");
    assert_eq!(
        p_confirmed.string_field("confirmation").as_deref(),
        Some("confirmed")
    );
    assert_eq!(
        p_confirmed.string_field("current_sha256").as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );

    let checkpoint = handoff
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: true,
                refresh: false,
            },
        )
        .unwrap();
    assert!(checkpoint.committed, "{:?}", checkpoint.reasons);
    write_evidence("disconnect-final-checkpoint.json", &checkpoint.to_json());
}

#[test]
fn lost_handoff_response_replays_same_commit_operation() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("replay");
    let config_a = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config_a);
    let inventory_path = root.join("inventory.json");
    write_inventory(
        &inventory_path,
        vec![task("task-1", "thread-1", "completed")],
        vec![thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[])],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let engine = HandoffEngine::new(config_a).unwrap();
    engine.begin("h1", fixture::DEVICE_B, None).unwrap();
    let inventory = engine.send_inventory("h1", &inventory_path).unwrap();
    assert_eq!(inventory.receipt.state, "SYNCING");

    // 三次响应全部丢失，随后的记录查询也断线；客户端返回错误，服务端已持久化提交与回执。
    server.set_drop_handoff_responses(3);
    server.set_drop_handoff_queries(3);
    let first = engine
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(!first.committed);
    assert!(
        first
            .reasons
            .iter()
            .any(|reason| reason.starts_with("commit_snapshot")),
        "{:?}",
        first.reasons
    );
    write_evidence("replay-first-checkpoint.json", &first.to_json());
    assert!(first.record.as_ref().unwrap().snapshot_id.is_some());
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.handoffs.get("h1").unwrap().state, "SNAPSHOT_COMMITTED");
    }

    let second = engine
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    assert!(second.committed, "{:?}", second.reasons);
    write_evidence("replay-second-checkpoint.json", &second.to_json());
    let receipt = second.receipt.as_ref().unwrap();
    assert!(receipt.replayed);
    assert_eq!(receipt.state, "SNAPSHOT_COMMITTED");
    assert_eq!(second.snapshot_id, first.snapshot_id);
    let operations = engine.store().list_handoff_operations("h1").unwrap();
    let commits = operations
        .iter()
        .filter(|operation| operation.action == "commit_snapshot")
        .count();
    assert_eq!(commits, 1, "{operations:?}");
}

#[test]
fn commit_response_loss_recovers_state_by_query() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("recover-query");
    let config_a = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config_a);
    let inventory_path = root.join("inventory.json");
    write_inventory(
        &inventory_path,
        vec![task("task-1", "thread-1", "completed")],
        vec![thread_row("thread-1", "turn-1", 'a', fixture::DEVICE_A, &[])],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let engine = HandoffEngine::new(config_a).unwrap();
    engine.begin("h1", fixture::DEVICE_B, None).unwrap();
    engine.send_inventory("h1", &inventory_path).unwrap();

    // 提交回执全部丢失，但按 handoff_id 查询可以确认服务端已提交。
    server.set_drop_handoff_responses(3);
    let report = engine
        .checkpoint(
            "h1",
            &CheckpointOptions {
                sync: false,
                refresh: false,
            },
        )
        .unwrap();
    write_evidence("recover-query-checkpoint.json", &report.to_json());
    assert!(report.committed, "{:?}", report.reasons);
    assert!(report.reasons.is_empty(), "{:?}", report.reasons);
    assert_eq!(report.record.as_ref().unwrap().state, "SNAPSHOT_COMMITTED");
    let operations = engine.store().list_handoff_operations("h1").unwrap();
    let commit = operations
        .iter()
        .find(|operation| operation.action == "commit_snapshot")
        .unwrap();
    assert_eq!(commit.status, "acknowledged_by_query");
    assert_eq!(server.state().lock().unwrap().handoffs["h1"].state, "SNAPSHOT_COMMITTED");
}

#[test]
fn rollback_export_traces_files_sessions_summaries_and_approvals() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("rollback");
    let config = make_project(&root, "a", fixture::DEVICE_A, &server.base_url);
    bootstrap(&config);

    // 会话投影：服务端一条来源事件，经 P2 投影落到本机。
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "src-1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    let mut conversation = ConversationEngine::new(config.clone()).unwrap();
    let sync = conversation.sync(&mut NoopAdapter).unwrap();
    assert_eq!(sync.events_applied, 1, "{sync:?}");
    // 本机消息交给来源适配器后回执丢失，回滚包必须保留 unknown 状态。
    conversation
        .send(
            ConversationEvent {
                workspace_id: fixture::WORKSPACE.to_string(),
                thread_id: "t1".to_string(),
                source_event_id: "local-1".to_string(),
                turn_id: "turn-2".to_string(),
                item_id: "m2".to_string(),
                kind: ConversationKind::Message,
                role: "user".to_string(),
                content: "unsent local message".to_string(),
                status: "pending".to_string(),
                timestamp: fixture::T0 + 1,
            },
            &mut UnknownAdapter,
        )
        .unwrap();

    let state_dir = config.state_dir();
    fs::create_dir_all(state_dir.join("conversation-summaries")).unwrap();
    let summary_bytes = b"# summary for rollback\n";
    let summary_sha = sha256_hex(summary_bytes);
    let summary_path = state_dir
        .join("conversation-summaries")
        .join("d1.md");
    fs::write(&summary_path, summary_bytes).unwrap();
    let store = Store::open(&state_dir).unwrap();
    store
        .upsert_conversation_deletion(&ConversationDeletionRow {
            workspace_id: fixture::WORKSPACE.to_string(),
            thread_id: "t1".to_string(),
            deletion_id: "d1".to_string(),
            summary_sha256: summary_sha.clone(),
            target_thread_id: "t2".to_string(),
            target_item_id: "s1".to_string(),
            summary_path: summary_path.to_string_lossy().to_string(),
            status: "requested".to_string(),
            attempts: 0,
            last_error: None,
            response_json: None,
            created_at: fixture::T0,
            updated_at: fixture::T0,
        })
        .unwrap();
    store
        .upsert_conversation_tombstone(&ConversationTombstoneRow {
            workspace_id: fixture::WORKSPACE.to_string(),
            thread_id: "t1".to_string(),
            deletion_id: "d1".to_string(),
            seq: 7,
            summary_sha256: summary_sha.clone(),
            target_thread_id: "t2".to_string(),
            target_item_id: "s1".to_string(),
            applied: true,
            acked: true,
            ack_json: None,
            received_at: fixture::T0,
        })
        .unwrap();
    drop(store);

    HandoffEngine::new(config.clone())
        .unwrap()
        .import_approval_receipts(&[ApprovalReceiptRecord {
            decision_id: "dec-1".to_string(),
            request_id: "AP-1".to_string(),
            thread_id: "t1".to_string(),
            source_device_id: fixture::DEVICE_A.to_string(),
            decision: "accept_once".to_string(),
            status: "executed".to_string(),
            receipt_json:
                r#"{"decision_id":"dec-1","request_id":"AP-1","status":"executed"}"#
                    .to_string(),
            recorded_at: fixture::T0,
        }])
        .unwrap();

    // 已提交的新文件 + 尚未入队的本机修改。
    write_file(&config.project_dir, "new.txt", b"committed new file");
    let mut sync_engine = SyncEngine::new(config.clone()).unwrap();
    let report = sync_engine.sync_once().unwrap();
    assert!(report.errors.is_empty(), "{report:?}");
    write_file(&config.project_dir, "local.txt", b"local only change");

    let bundle = root.join("bundle");
    let export = rollback::export(
        &config.project_dir,
        &config.state_dir(),
        &RollbackExportOptions::default(),
        &bundle,
    )
    .unwrap();
    assert!(export.thread_events >= 1, "{export:?}");
    assert!(export.outbox >= 1, "{export:?}");
    assert_eq!(export.summaries, 1);
    assert_eq!(export.tombstones, 1);
    assert_eq!(export.deletions, 1);
    assert_eq!(export.approvals, 1);
    assert!(export.confirmed >= 3, "{export:?}");
    assert_eq!(export.local_uncommitted, 1, "{export:?}");

    let manifest = read_manifest(&bundle);
    write_evidence("rollback-engine-export.json", &export.to_json());
    write_evidence("rollback-engine-manifest.json", &manifest);
    let local_entry = manifest_file(&manifest, "local.txt");
    assert_eq!(local_entry.string_field("change").as_deref(), Some("added"));
    assert_eq!(
        local_entry.string_field("confirmation").as_deref(),
        Some("local_uncommitted")
    );
    let new_entry = manifest_file(&manifest, "new.txt");
    assert_eq!(
        new_entry.string_field("confirmation").as_deref(),
        Some("confirmed")
    );
    let outbox = manifest.get("outbox").and_then(Value::as_array).unwrap();
    assert_eq!(outbox.len(), 1);
    assert_eq!(outbox[0].string_field("status").as_deref(), Some("unknown"));
    let summaries = manifest.get("summaries").and_then(Value::as_array).unwrap();
    assert_eq!(
        summaries[0].string_field("summary_sha256").as_deref(),
        Some(summary_sha.as_str())
    );
    let approvals = manifest.get("approvals").and_then(Value::as_array).unwrap();
    assert_eq!(approvals[0].string_field("status").as_deref(), Some("executed"));

    let verification = rollback::verify(&bundle).unwrap();
    assert!(verification.ok, "{verification:?}");
    assert_eq!(verification.summaries_checked, 1);

    let applied = root.join("applied");
    let apply = rollback::apply(&bundle, &applied).unwrap();
    assert!(apply.verification_errors.is_empty(), "{apply:?}");
    assert!(apply.empty_before);
    assert_eq!(
        fs::read(applied.join("new.txt")).unwrap(),
        b"committed new file"
    );
    assert_eq!(
        fs::read(applied.join("local.txt")).unwrap(),
        b"local only change"
    );
    assert!(!applied.join("q").exists());

    let non_empty = root.join("apply-non-empty");
    fs::create_dir_all(&non_empty).unwrap();
    write_file(&non_empty, "keep.txt", b"keep");
    assert!(rollback::apply(&bundle, &non_empty).is_err());
    assert_eq!(fs::read(non_empty.join("keep.txt")).unwrap(), b"keep");
}

fn run_cli(project: &Path, args: &[&str]) -> std::process::Output {
    let output = Command::new(env!("CARGO_BIN_EXE_lanxi-sync"))
        .arg("--project-dir")
        .arg(project)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "CLI 失败: {}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn cli_json(output: &std::process::Output) -> Value {
    let text = String::from_utf8_lossy(&output.stdout);
    Value::parse(text.trim()).unwrap_or_else(|error| {
        panic!(
            "CLI 输出不是 JSON: {error}\nstdout={text}\nstderr={}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn evidence_dir() -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("evidence")
        .join("p3");
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_evidence(name: &str, value: &Value) {
    let path = evidence_dir().join(name);
    fs::write(&path, value.serialize()).unwrap();
}

#[test]
fn blackbox_cli_handoff_and_rollback_writes_evidence() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_root("cli");
    let project_a = root.join("a");
    let project_b = root.join("b");
    fs::create_dir_all(&project_a).unwrap();
    fs::create_dir_all(&project_b).unwrap();
    init_git(&project_a);
    init_git(&project_b);
    write_file(&project_a, "p", fixture::V7.as_bytes());
    write_file(&project_b, "p", fixture::V7.as_bytes());
    let inventory_path = root.join("inventory.json");
    write_inventory(
        &inventory_path,
        vec![
            task("task-1", "thread-1", "completed"),
            task("task-2", "thread-2", "completed"),
        ],
        vec![
            thread_row("thread-1", "turn-9", 'a', fixture::DEVICE_A, &[]),
            thread_row("thread-2", "turn-3", 'b', fixture::DEVICE_A, &[]),
        ],
        vec![ide_row("ide-1", fixture::DEVICE_A, "path-1", "closed")],
    );
    let target_inventory = root.join("target-inventory.json");
    fs::copy(&inventory_path, &target_inventory).unwrap();
    let inventory_arg = inventory_path.to_string_lossy().to_string();
    let target_inventory_arg = target_inventory.to_string_lossy().to_string();

    let init_a = run_cli(
        &project_a,
        &[
            "init",
            "--device-id",
            fixture::DEVICE_A,
            "--server-url",
            &server.base_url,
            "--workspace-id",
            fixture::WORKSPACE,
            "--json",
        ],
    );
    assert!(cli_json(&init_a).bool_field("initialized").unwrap());
    let bootstrap_a = run_cli(&project_a, &["sync", "--json"]);
    assert_eq!(
        cli_json(&bootstrap_a)
            .get("report")
            .and_then(|report| report.int_field("cursor_after")),
        Some(fixture::HEAD_SEQ)
    );

    // 会话轮次、结果未知的本机消息与审批回执也进入同一回滚包。
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "src-cli-1",
            "turn-cli-1",
            "m-cli-1",
            "message",
            "user",
            "hello from cli",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    let conversation_sync = run_cli(&project_a, &["conversation", "sync", "--json"]);
    write_evidence("conversation-sync.json", &cli_json(&conversation_sync));
    let conversation_send = run_cli(
        &project_a,
        &[
            "conversation",
            "send",
            "--thread-id",
            "t1",
            "--item-id",
            "m-cli-2",
            "--turn-id",
            "turn-cli-2",
            "--content",
            "offline cli message",
            "--adapter-result",
            "unknown",
            "--json",
        ],
    );
    write_evidence("conversation-send.json", &cli_json(&conversation_send));
    let approvals_file = root.join("approvals.json");
    fs::write(
        &approvals_file,
        Value::Array(vec![Value::object(vec![
            ("decision_id", Value::str("dec-cli-1")),
            ("request_id", Value::str("AP-cli-1")),
            ("thread_id", Value::str("t1")),
            ("source_device_id", Value::str(fixture::DEVICE_A)),
            ("decision", Value::str("accept_once")),
            ("status", Value::str("executed")),
        ])])
        .serialize(),
    )
    .unwrap();
    let approval = run_cli(
        &project_a,
        &[
            "handoff",
            "approval",
            "--file",
            &approvals_file.to_string_lossy(),
            "--json",
        ],
    );
    write_evidence("approval.json", &cli_json(&approval));

    let begin = run_cli(
        &project_a,
        &[
            "handoff",
            "begin",
            "--handoff-id",
            "h1",
            "--target-device-id",
            fixture::DEVICE_B,
            "--base-commit",
            "0123456789abcdef0123456789abcdef01234567",
            "--json",
        ],
    );
    write_evidence("begin.json", &cli_json(&begin));
    let inventory = run_cli(
        &project_a,
        &[
            "handoff",
            "inventory",
            "--handoff-id",
            "h1",
            "--inventory",
            &inventory_arg,
            "--json",
        ],
    );
    write_evidence("inventory.json", &cli_json(&inventory));
    let checkpoint = run_cli(
        &project_a,
        &[
            "handoff",
            "checkpoint",
            "--handoff-id",
            "h1",
            "--json",
        ],
    );
    write_evidence("checkpoint.json", &cli_json(&checkpoint));
    let release = run_cli(
        &project_a,
        &["handoff", "release", "--handoff-id", "h1", "--json"],
    );
    write_evidence("release.json", &cli_json(&release));

    let init_b = run_cli(
        &project_b,
        &[
            "init",
            "--device-id",
            fixture::DEVICE_B,
            "--server-url",
            &server.base_url,
            "--workspace-id",
            fixture::WORKSPACE,
            "--json",
        ],
    );
    assert!(cli_json(&init_b).bool_field("initialized").unwrap());
    let acquire = run_cli(
        &project_b,
        &["handoff", "acquire", "--handoff-id", "h1", "--json"],
    );
    write_evidence("acquire.json", &cli_json(&acquire));
    let reconcile = run_cli(
        &project_b,
        &["handoff", "reconcile", "--handoff-id", "h1", "--json"],
    );
    write_evidence("reconcile.json", &cli_json(&reconcile));
    let recovered_dir = root.join("recovered");
    let recover = run_cli(
        &project_b,
        &[
            "handoff",
            "recover",
            "--handoff-id",
            "h1",
            "--target-dir",
            &recovered_dir.to_string_lossy(),
            "--json",
        ],
    );
    write_evidence("recover.json", &cli_json(&recover));
    let verify = run_cli(
        &project_b,
        &[
            "handoff",
            "verify",
            "--handoff-id",
            "h1",
            "--target-dir",
            &recovered_dir.to_string_lossy(),
            "--target-inventory",
            &target_inventory_arg,
            "--json",
        ],
    );
    write_evidence("verify.json", &cli_json(&verify));

    write_file(&project_a, "rollback-note.txt", b"after handoff");
    let bundle = root.join("rollback");
    let export = run_cli(
        &project_a,
        &[
            "rollback",
            "export",
            "--output",
            &bundle.to_string_lossy(),
            "--handoff-id",
            "h1",
            "--json",
        ],
    );
    write_evidence("rollback-export.json", &cli_json(&export));
    let verify_bundle = run_cli(
        &project_a,
        &[
            "rollback",
            "verify",
            "--bundle",
            &bundle.to_string_lossy(),
            "--json",
        ],
    );
    write_evidence("rollback-verify.json", &cli_json(&verify_bundle));
    let applied_dir = root.join("rollback-applied");
    let apply = run_cli(
        &project_a,
        &[
            "rollback",
            "apply",
            "--bundle",
            &bundle.to_string_lossy(),
            "--target-dir",
            &applied_dir.to_string_lossy(),
            "--json",
        ],
    );
    write_evidence("rollback-apply.json", &cli_json(&apply));

    let state = server.state().lock().unwrap();
    write_evidence(
        "server-state.json",
        &Value::object(vec![
            ("workspace_id", Value::str(state.workspace_id.clone())),
            ("head_seq", Value::Int(state.head_seq)),
            (
                "handoffs",
                Value::Array(state.handoffs.values().map(|handoff| {
                    Value::object(vec![
                        ("handoff_id", Value::str(handoff.handoff_id.clone())),
                        ("state", Value::str(handoff.state.clone())),
                        (
                            "execution_allowed",
                            Value::Bool(handoff.execution_allowed),
                        ),
                        (
                            "inventory_sha256",
                            Value::str(handoff.inventory_sha256.clone()),
                        ),
                        (
                            "snapshot_id",
                            match &handoff.snapshot_id {
                                Some(value) => Value::str(value.clone()),
                                None => Value::Null,
                            },
                        ),
                        (
                            "operations",
                            Value::Array(
                                handoff
                                    .operations
                                    .keys()
                                    .cloned()
                                    .map(Value::str)
                                    .collect(),
                            ),
                        ),
                    ])
                }).collect()),
            ),
        ]),
    );

    let commands = format!(
        "lanxi-sync init --project-dir <a> --device-id device_A --server-url {}\n\
         lanxi-sync sync --project-dir <a> --json\n\
         lanxi-sync conversation sync --project-dir <a> --json\n\
         lanxi-sync conversation send --project-dir <a> --thread-id t1 --item-id m-cli-2 --turn-id turn-cli-2 --content \"offline cli message\" --adapter-result unknown --json\n\
         lanxi-sync handoff approval --project-dir <a> --file <approvals.json> --json\n\
         lanxi-sync handoff begin --project-dir <a> --handoff-id h1 --target-device-id device_B --base-commit 0123456789abcdef0123456789abcdef01234567 --json\n\
         lanxi-sync handoff inventory --project-dir <a> --handoff-id h1 --inventory <inventory.json> --json\n\
         lanxi-sync handoff checkpoint --project-dir <a> --handoff-id h1 --json\n\
         lanxi-sync handoff release --project-dir <a> --handoff-id h1 --json\n\
         lanxi-sync handoff acquire --project-dir <b> --handoff-id h1 --json\n\
         lanxi-sync handoff reconcile --project-dir <b> --handoff-id h1 --json\n\
         lanxi-sync handoff recover --project-dir <b> --handoff-id h1 --target-dir <empty> --json\n\
         lanxi-sync handoff verify --project-dir <b> --handoff-id h1 --target-dir <empty> --target-inventory <inventory.json> --json\n\
         lanxi-sync rollback export --project-dir <a> --output <bundle> --handoff-id h1 --json\n\
         lanxi-sync rollback verify --project-dir <a> --bundle <bundle> --json\n\
         lanxi-sync rollback apply --project-dir <a> --bundle <bundle> --target-dir <empty> --json\n",
        server.base_url
    );
    fs::write(evidence_dir().join("cli-commands.txt"), commands).unwrap();
}
