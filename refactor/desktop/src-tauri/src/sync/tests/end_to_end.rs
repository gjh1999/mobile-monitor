//! P1 端到端自测：用协议固定夹具与样例服务验证 A1 本机核心。
//!
//! 覆盖：同一文件两层修改（scan/queue/commit）、未推送提交式本地编辑、
//! 文件落盘后游标提交前中断、写盘失败、切换分支、重连分叉双方留存、
//! 410 快照恢复、响应丢失后的原 ID 重试，以及桌面黑盒 CLI。

use lanxi_sync::fixture_server::{fixture, FixtureOptions, FixtureServer};
use lanxi_sync::json::Value;
use lanxi_sync::protocol::{OpType, Operation};
use lanxi_sync::sha256::sha256_hex;
use lanxi_sync::store::STREAM_FILES;
use lanxi_sync::{Config, Faults, SyncEngine};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn test_dir(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-work")
        .join(format!(
            "e2e-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn init_git(project: &Path, branch: &str) {
    fs::create_dir_all(project.join(".git")).unwrap();
    fs::write(
        project.join(".git").join("HEAD"),
        format!("ref: refs/heads/{branch}\n"),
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

fn read_file(project: &Path, relative: &str) -> Vec<u8> {
    fs::read(project.join(relative)).unwrap()
}

fn make_project(name: &str, device: &str, server_url: &str) -> Config {
    let project = test_dir(name);
    init_git(&project, fixture::BRANCH);
    write_file(&project, "p", fixture::V7.as_bytes());
    Config {
        project_dir: project,
        workspace_id: fixture::WORKSPACE.to_string(),
        device_id: device.to_string(),
        token: device.to_string(),
        server_url: server_url.to_string(),
        branch: fixture::BRANCH.to_string(),
    }
}

fn new_engine(config: &Config, faults: Faults) -> SyncEngine {
    SyncEngine::new(config.clone()).unwrap().with_faults(faults)
}

fn seed_event_41(server: &FixtureServer) -> i64 {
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
        .unwrap()
}

fn bootstrap_at_40(config: &Config) -> SyncEngine {
    let mut engine = new_engine(config, Faults::default());
    let report = engine.sync_once().unwrap();
    assert!(!report.paused, "{:?}", report);
    assert_eq!(report.cursor_after, 40);
    assert_eq!(report.ack_after, 40);
    engine
}

#[test]
fn protocol_fixtures_json_hashes_and_digests_match() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../docs/protocol-draft/fixtures.json");
    let text = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
    let value = Value::parse(&text).unwrap();
    let contents = value.get("contents").unwrap().as_object().unwrap();
    for (key, content) in contents {
        let text = content.string_field("text").unwrap();
        let expected = content.string_field("sha256").unwrap();
        assert_eq!(sha256_hex(text.as_bytes()), expected, "内容 {key} 哈希不符");
        assert_eq!(
            content.int_field("size").unwrap(),
            text.len() as i64,
            "内容 {key} 长度不符"
        );
    }
    let operations = value.get("operations").unwrap().as_object().unwrap();
    for (key, operation) in operations {
        let op_type = OpType::parse(&operation.string_field("type").unwrap()).unwrap();
        let op = Operation {
            operation_id: operation.string_field("operation_id").unwrap(),
            device_id: operation.string_field("device_id").unwrap(),
            branch: operation.string_field("branch").unwrap(),
            op_type,
            path: operation.string_field("path").unwrap(),
            from_path: operation.string_field("from_path"),
            from_base_version: operation.int_field("from_base_version"),
            base_version: operation.int_field("base_version").unwrap(),
            sha256: operation.string_field("sha256"),
            size: operation.int_field("size").unwrap_or(0),
        };
        assert_eq!(
            op.request_digest("workspace_W"),
            operation.string_field("request_digest").unwrap(),
            "操作 {key} 摘要不符"
        );
    }
}

#[test]
fn two_device_sync_records_file_hashes_and_acks() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config_a = make_project("normal-a", fixture::DEVICE_A, &server.base_url);
    let config_b = make_project("normal-b", fixture::DEVICE_B, &server.base_url);
    let mut engine_a = bootstrap_at_40(&config_a);
    let mut engine_b = bootstrap_at_40(&config_b);

    write_file(&config_a.project_dir, "p", fixture::V8.as_bytes());
    let report = engine_a.sync_once().unwrap();
    assert_eq!(report.uploads_committed, 1, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert!(report.errors.is_empty(), "{:?}", report);

    let report_b = engine_b.sync_once().unwrap();
    assert_eq!(report_b.events_applied, 1, "{:?}", report_b);
    assert_eq!(report_b.cursor_after, 41);
    assert_eq!(report_b.ack_after, 41);
    assert!(report_b.errors.is_empty(), "{:?}", report_b);

    assert_eq!(
        read_file(&config_b.project_dir, "p"),
        fixture::V8.as_bytes()
    );
    let status_b = engine_b.status().unwrap();
    assert_eq!(status_b.cursor.last_applied_seq, 41);
    assert_eq!(status_b.cursor.last_ack_seq, 41);
    let local = status_b
        .local_files
        .iter()
        .find(|file| file.path == "p")
        .unwrap();
    assert_eq!(local.sha256, sha256_hex(fixture::V8.as_bytes()));
    let baseline = status_b
        .baselines
        .iter()
        .find(|state| state.path == "p")
        .unwrap();
    assert_eq!(baseline.version, 8);
    assert_eq!(baseline.sha256.as_deref(), Some(local.sha256.as_str()));
    assert!(status_b.conflicts.is_empty());
    assert!(status_b.pending.is_empty());

    let state = server.state().lock().unwrap();
    assert_eq!(state.head_seq, 41);
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
    assert_eq!(state.acks.get(fixture::DEVICE_A).copied(), Some(41));
    assert_eq!(state.receipts.len(), 1);
    let path_state = state.paths.get("p").unwrap();
    assert_eq!(path_state.version, 8);
    assert_eq!(
        path_state.sha256.as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
    assert_eq!(state.events.len(), 1);
    assert_eq!(state.events[0].int_field("seq"), Some(41));
}

#[test]
fn rename_event_moves_target_and_records_source_tombstone() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("rename", fixture::DEVICE_B, &server.base_url);
    let mut engine = bootstrap_at_40(&config);
    let seq = server
        .seed_commit(
            "op-rename",
            fixture::DEVICE_A,
            OpType::Renamed,
            "r",
            0,
            Some(fixture::V7.as_bytes()),
            Some("p"),
            Some(7),
        )
        .unwrap();
    assert_eq!(seq, 41);

    let report = engine.sync_once().unwrap();
    assert_eq!(report.events_applied, 1, "{:?}", report);
    assert_eq!(report.conflicts, 0, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert!(!config.project_dir.join("p").exists());
    assert_eq!(read_file(&config.project_dir, "r"), fixture::V7.as_bytes());

    let status = engine.status().unwrap();
    let source = status
        .baselines
        .iter()
        .find(|state| state.path == "p")
        .unwrap();
    assert!(source.deleted);
    assert_eq!(source.version, 8);
    let target = status
        .baselines
        .iter()
        .find(|state| state.path == "r")
        .unwrap();
    assert!(!target.deleted);
    assert_eq!(target.version, 1);
    assert_eq!(
        target.sha256.as_deref(),
        Some(sha256_hex(fixture::V7.as_bytes()).as_str())
    );
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
    assert!(state.paths.get("p").unwrap().deleted);
    assert_eq!(state.paths.get("p").unwrap().version, 8);
    assert_eq!(state.paths.get("r").unwrap().version, 1);
}

#[test]
fn interruption_after_file_write_before_cursor_commit_recovers_then_acks() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("interrupt", fixture::DEVICE_B, &server.base_url);
    let _engine = bootstrap_at_40(&config);
    seed_event_41(&server);

    let faults = Faults {
        after_file_write_before_cursor_commit: true,
        ..Faults::default()
    };
    let mut faulty = new_engine(&config, faults);
    let error = faulty.sync_once().unwrap_err();
    assert!(matches!(error, lanxi_sync::SyncError::FaultInjected(_)));
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V8.as_bytes());
    assert_eq!(
        faulty
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_applied_seq,
        40
    );
    assert_eq!(
        faulty
            .store()
            .get_application("workspace_W|files|41")
            .unwrap()
            .unwrap()
            .phase,
        "file_written"
    );
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(40));
    }

    let mut recovered = new_engine(&config, Faults::default());
    let report = recovered.sync_once().unwrap();
    assert_eq!(report.recoveries, 1, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert!(report.errors.is_empty(), "{:?}", report);
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V8.as_bytes());
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
    assert_eq!(state.head_seq, 41);
}

#[test]
fn write_failure_does_not_advance_cursor_or_ack() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("writefail", fixture::DEVICE_B, &server.base_url);
    let _engine = bootstrap_at_40(&config);
    seed_event_41(&server);

    let faults = Faults {
        write_failure: true,
        ..Faults::default()
    };
    let mut faulty = new_engine(&config, faults);
    let error = faulty.sync_once().unwrap_err();
    assert!(matches!(error, lanxi_sync::SyncError::FaultInjected(_)));
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V7.as_bytes());
    assert_eq!(
        faulty
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_applied_seq,
        40
    );
    assert_eq!(
        faulty
            .store()
            .get_application("workspace_W|files|41")
            .unwrap()
            .unwrap()
            .phase,
        "prepared"
    );
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(40));
    }

    let mut recovered = new_engine(&config, Faults::default());
    let report = recovered.sync_once().unwrap();
    assert_eq!(report.recoveries, 1, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V8.as_bytes());
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
}

#[test]
fn branch_switch_and_unresolved_merge_pause_before_any_ack() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("branch", fixture::DEVICE_B, &server.base_url);
    let mut engine = bootstrap_at_40(&config);
    seed_event_41(&server);

    fs::write(
        config.project_dir.join(".git").join("HEAD"),
        "ref: refs/heads/feature\n",
    )
    .unwrap();
    let paused = engine.sync_once().unwrap();
    assert!(paused.paused);
    assert!(paused
        .paused_reason
        .as_deref()
        .unwrap_or("")
        .contains("branch_mismatch"));
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V7.as_bytes());
    assert_eq!(
        engine
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_applied_seq,
        40
    );
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(40));
    }

    fs::write(
        config.project_dir.join(".git").join("HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();
    fs::write(
        config.project_dir.join(".git").join("MERGE_HEAD"),
        "deadbeef\n",
    )
    .unwrap();
    let paused = engine.sync_once().unwrap();
    assert!(paused.paused);
    assert_eq!(
        paused.paused_reason.as_deref(),
        Some("git_operation_in_progress:merge")
    );
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V7.as_bytes());

    fs::remove_file(config.project_dir.join(".git").join("MERGE_HEAD")).unwrap();
    let report = engine.sync_once().unwrap();
    assert!(!report.paused, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V8.as_bytes());
}

#[test]
fn reconnect_fork_retains_both_sides_and_still_acks() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("fork", fixture::DEVICE_B, &server.base_url);
    let mut engine = bootstrap_at_40(&config);

    let local_bytes = b"B local edit while offline\n";
    write_file(&config.project_dir, "p", local_bytes);
    let local_sha = sha256_hex(local_bytes);
    seed_event_41(&server);

    let report = engine.sync_once().unwrap();
    assert_eq!(report.events_applied, 1, "{:?}", report);
    assert_eq!(report.conflicts, 1, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    // 本机主路径保持用户编辑，未被自动覆盖。
    assert_eq!(read_file(&config.project_dir, "p"), local_bytes);

    let status = engine.status().unwrap();
    assert_eq!(status.conflicts.len(), 1);
    let conflict = &status.conflicts[0];
    assert_eq!(conflict.path, "p");
    assert_eq!(conflict.local_sha256.as_deref(), Some(local_sha.as_str()));
    assert_eq!(
        conflict.remote_sha256.as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
    let local_copy = conflict.local_copy.as_ref().unwrap();
    let remote_copy = conflict.remote_copy.as_ref().unwrap();
    assert_eq!(
        fs::read(config.project_dir.join(".lanxi-sync").join(local_copy)).unwrap(),
        local_bytes
    );
    assert_eq!(
        fs::read(config.project_dir.join(".lanxi-sync").join(remote_copy)).unwrap(),
        fixture::V8.as_bytes()
    );
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
    assert_eq!(
        state.paths.get("p").unwrap().sha256.as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
}

#[test]
fn stale_writer_conflict_retains_local_and_remote_bytes() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("stale-writer", fixture::DEVICE_A, &server.base_url);
    let mut engine = bootstrap_at_40(&config);
    let local_bytes = b"A stale edit based on v7\n";
    write_file(&config.project_dir, "p", local_bytes);
    seed_event_41(&server);

    let report = engine.sync_once().unwrap();
    assert_eq!(report.events_applied, 1, "{:?}", report);
    assert!(report.conflicts >= 1, "{:?}", report);
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert_eq!(read_file(&config.project_dir, "p"), local_bytes);

    let conflicts = engine.store().unresolved_conflicts().unwrap();
    assert!(conflicts
        .iter()
        .any(|conflict| conflict.reason == "base_version_mismatch"));
    let with_copies = conflicts
        .iter()
        .find(|conflict| conflict.local_copy.is_some() && conflict.remote_copy.is_some())
        .expect("冲突应同时保存本机与远端内容");
    assert_eq!(
        fs::read(
            config
                .project_dir
                .join(".lanxi-sync")
                .join(with_copies.local_copy.as_ref().unwrap())
        )
        .unwrap(),
        local_bytes
    );
    assert_eq!(
        fs::read(
            config
                .project_dir
                .join(".lanxi-sync")
                .join(with_copies.remote_copy.as_ref().unwrap())
        )
        .unwrap(),
        fixture::V8.as_bytes()
    );
    let state = server.state().lock().unwrap();
    assert_eq!(
        state.paths.get("p").unwrap().sha256.as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
    assert_eq!(state.acks.get(fixture::DEVICE_A).copied(), Some(41));
}

#[test]
fn snapshot_recovery_acknowledges_snapshot_before_later_events() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("snapshot", fixture::DEVICE_B, &server.base_url);
    let mut engine = bootstrap_at_40(&config);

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
    server
        .seed_commit(
            "op-2",
            fixture::DEVICE_A,
            OpType::Updated,
            "p",
            8,
            Some(fixture::V9.as_bytes()),
            None,
            None,
        )
        .unwrap();
    let snapshot_seq = server.create_snapshot_now("snap_W_42");
    assert_eq!(snapshot_seq, 42);
    server.set_history_expired_after(Some(40));
    server
        .seed_commit(
            "op-3",
            fixture::DEVICE_A,
            OpType::Updated,
            "p",
            9,
            Some(fixture::V10.as_bytes()),
            None,
            None,
        )
        .unwrap();

    let report = engine.sync_once().unwrap();
    assert_eq!(report.events_applied, 1, "{:?}", report);
    assert_eq!(report.conflicts, 0, "{:?}", report);
    assert_eq!(report.cursor_after, 43);
    assert_eq!(report.ack_after, 43);
    assert!(report.errors.is_empty(), "{:?}", report);
    assert_eq!(read_file(&config.project_dir, "p"), fixture::V10.as_bytes());

    let acks = engine.store().ack_log().unwrap();
    let seqs = acks.iter().map(|ack| ack.ack_seq).collect::<Vec<_>>();
    assert!(seqs.contains(&42), "{seqs:?}");
    assert!(seqs.contains(&43), "{seqs:?}");
    assert!(!seqs.contains(&41), "快照对账前不应 ACK 41: {seqs:?}");
    assert_eq!(
        engine
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_ack_seq,
        43
    );

    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(43));
    assert!(state
        .request_log
        .iter()
        .any(|line| line.contains("snapshot_id=snap_W_42")));
    assert_eq!(
        state.paths.get("p").unwrap().sha256.as_deref(),
        Some(sha256_hex(fixture::V10.as_bytes()).as_str())
    );
}

#[test]
fn lost_response_retries_same_operation_id_without_duplicate_event() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("retry", fixture::DEVICE_A, &server.base_url);
    let mut engine = bootstrap_at_40(&config);
    write_file(&config.project_dir, "p", fixture::V8.as_bytes());

    // 客户端单次请求最多尝试 3 次；让三次提交响应都丢失，进入待核对状态。
    server.set_drop_commit_responses(3);
    let first = engine.sync_once().unwrap();
    assert_eq!(first.uploads_committed, 0, "{:?}", first);
    assert!(!first.errors.is_empty());
    let pending_after_first = engine.store().list_pending().unwrap();
    assert_eq!(pending_after_first.len(), 1);
    let operation_id = pending_after_first[0].operation_id.clone();
    assert_eq!(pending_after_first[0].status, "awaiting_receipt");
    assert_eq!(pending_after_first[0].attempts, 1);
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.head_seq, 41);
        assert_eq!(state.events.len(), 1);
        assert_eq!(state.receipts.len(), 1);
    }

    let second = engine.sync_once().unwrap();
    assert!(second.errors.is_empty(), "{:?}", second);
    assert!(engine.store().list_pending().unwrap().is_empty());
    assert_eq!(
        engine
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_applied_seq,
        41
    );
    let state = server.state().lock().unwrap();
    assert_eq!(state.head_seq, 41);
    assert_eq!(state.events.len(), 1);
    assert_eq!(state.receipts.len(), 1);
    assert!(state.receipts.contains_key(&operation_id));
}

#[test]
fn conflict_copy_write_failure_blocks_ack_until_retry() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("conflictfail", fixture::DEVICE_B, &server.base_url);
    let _engine = bootstrap_at_40(&config);
    write_file(&config.project_dir, "p", b"another local edit\n");
    seed_event_41(&server);

    let mut faulty = new_engine(
        &config,
        Faults {
            conflict_copy_failure: true,
            ..Faults::default()
        },
    );
    let error = faulty.sync_once().unwrap_err();
    assert!(matches!(error, lanxi_sync::SyncError::FaultInjected(_)));
    assert_eq!(
        faulty
            .store()
            .get_cursor(STREAM_FILES)
            .unwrap()
            .unwrap()
            .last_applied_seq,
        40
    );
    assert!(faulty.store().unresolved_conflicts().unwrap().is_empty());
    {
        let state = server.state().lock().unwrap();
        assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(40));
    }
    let mut recovered = new_engine(&config, Faults::default());
    let report = recovered.sync_once().unwrap();
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    assert_eq!(recovered.store().unresolved_conflicts().unwrap().len(), 1);
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
}

fn init_cli_project(name: &str, device: &str, server_url: &str) -> PathBuf {
    let project = test_dir(name);
    init_git(&project, fixture::BRANCH);
    write_file(&project, "p", fixture::V7.as_bytes());
    let output = run_cli(
        &project,
        &[
            "init",
            "--device-id",
            device,
            "--server-url",
            server_url,
            "--workspace-id",
            fixture::WORKSPACE,
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    project
}

#[test]
fn schedule_policy_persists_and_gates_scheduled_sync() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let project = init_cli_project("cli-schedule", fixture::DEVICE_A, &server.base_url);

    let baseline = run_cli(&project, &["sync", "--json"]);
    assert!(baseline.status.success(), "{}", String::from_utf8_lossy(&baseline.stderr));

    let configured = run_cli(&project, &["config", "--policy", "12h", "--json"]);
    assert!(configured.status.success());
    let value = cli_json(&configured);
    let schedule = value.get("schedule").unwrap();
    assert_eq!(schedule.string_field("policy").as_deref(), Some("12h"));
    assert_eq!(schedule.bool_field("due"), Some(false));
    assert!(schedule.int_field("next_due_at").unwrap() > lanxi_sync::store::now_epoch());

    let skipped = run_cli(&project, &["sync", "--scheduled", "--json"]);
    assert!(skipped.status.success());
    let value = cli_json(&skipped);
    assert_eq!(value.bool_field("skipped"), Some(true));
    assert_eq!(value.string_field("reason").as_deref(), Some("not_due"));

    let high = run_cli(&project, &["config", "--policy", "high", "--json"]);
    assert!(high.status.success());
    assert_eq!(
        cli_json(&high)
            .get("schedule")
            .unwrap()
            .bool_field("due"),
        Some(true)
    );
    let scheduled = run_cli(&project, &["sync", "--scheduled", "--json"]);
    assert!(scheduled.status.success(), "{}", String::from_utf8_lossy(&scheduled.stderr));
    let value = cli_json(&scheduled);
    assert_eq!(
        value
            .get("report")
            .unwrap()
            .int_field("cursor_after"),
        Some(40)
    );
}

#[test]
fn enter_records_delay_and_syncs_when_due() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let project = init_cli_project("cli-enter", fixture::DEVICE_A, &server.base_url);
    let configured = run_cli(&project, &["config", "--policy", "on-enter", "--json"]);
    assert!(configured.status.success());
    let entered = run_cli(&project, &["enter", "--no-sync", "--delay-ms", "5000", "--json"]);
    assert!(entered.status.success());
    let value = cli_json(&entered);
    let schedule = value.get("schedule").unwrap();
    assert_eq!(schedule.string_field("policy").as_deref(), Some("on-enter"));
    assert_eq!(schedule.bool_field("due"), Some(false));
    assert!(schedule.int_field("next_due_at").unwrap() >= lanxi_sync::store::now_epoch() + 4);
    assert!(value.get("report").is_none());

    let synced = run_cli(&project, &["enter", "--delay-ms", "0", "--json"]);
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    let value = cli_json(&synced);
    assert_eq!(value.bool_field("entered"), Some(true));
    assert_eq!(
        value.get("report").unwrap().int_field("cursor_after"),
        Some(40)
    );
}

#[test]
fn lease_commands_acquire_renew_release_and_status() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let project = init_cli_project("cli-lease", fixture::DEVICE_A, &server.base_url);

    let status = run_cli(&project, &["lease", "status", "--json"]);
    assert!(status.status.success());
    assert!(cli_json(&status).get("lease").unwrap().is_null());

    let acquired = run_cli(&project, &["lease", "acquire", "--json"]);
    assert!(acquired.status.success(), "{}", String::from_utf8_lossy(&acquired.stderr));
    let value = cli_json(&acquired);
    let lease = value.get("lease").unwrap();
    assert_eq!(lease.string_field("lease_id").as_deref(), Some("lease-A-17"));
    assert_eq!(lease.int_field("fencing_token"), Some(17));

    let renewed = run_cli(&project, &["lease", "renew", "--json"]);
    assert!(renewed.status.success());
    assert_eq!(
        cli_json(&renewed)
            .get("lease")
            .unwrap()
            .int_field("fencing_token"),
        Some(17)
    );
    let status = run_cli(&project, &["lease", "status", "--json"]);
    assert_eq!(
        cli_json(&status)
            .get("lease")
            .unwrap()
            .string_field("lease_id")
            .as_deref(),
        Some("lease-A-17")
    );

    let released = run_cli(&project, &["lease", "release", "--json"]);
    assert!(released.status.success());
    assert_eq!(cli_json(&released).bool_field("released"), Some(true));
    let status = run_cli(&project, &["lease", "status", "--json"]);
    assert!(cli_json(&status).get("lease").unwrap().is_null());
    assert!(server.state().lock().unwrap().lease.is_none());
}

#[test]
fn conflict_commands_resolve_keep_remote_then_resubmit_keep_local() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("cli-conflict", fixture::DEVICE_B, &server.base_url);
    let initialized = run_cli(
        &config.project_dir,
        &[
            "init",
            "--device-id",
            fixture::DEVICE_B,
            "--server-url",
            &server.base_url,
            "--workspace-id",
            fixture::WORKSPACE,
        ],
    );
    assert!(initialized.status.success());
    let mut engine = bootstrap_at_40(&config);
    let local_bytes = b"local conflict bytes\n";
    write_file(&config.project_dir, "p", local_bytes);
    seed_event_41(&server);
    let report = engine.sync_once().unwrap();
    assert!(report.conflicts >= 1, "{:?}", report);
    drop(engine);

    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("evidence")
        .join("conflict");
    fs::create_dir_all(&evidence).unwrap();
    let listed = run_cli(&config.project_dir, &["conflict", "list", "--json"]);
    assert!(listed.status.success());
    fs::write(evidence.join("conflict-list.json"), &listed.stdout).unwrap();
    let conflicts = cli_json(&listed);
    let entries = conflicts.get("conflicts").unwrap().as_array().unwrap();
    assert!(!entries.is_empty());
    let conflict_id = entries[0].int_field("id").unwrap();

    let resolved = run_cli(
        &config.project_dir,
        &[
            "conflict",
            "resolve",
            "--conflict-id",
            &conflict_id.to_string(),
            "--action",
            "keep-remote",
            "--json",
        ],
    );
    assert!(resolved.status.success(), "{}", String::from_utf8_lossy(&resolved.stderr));
    fs::write(evidence.join("resolve-keep-remote.json"), &resolved.stdout).unwrap();
    assert_eq!(cli_json(&resolved).bool_field("resolved"), Some(true));
    assert_eq!(
        read_file(&config.project_dir, "p"),
        fixture::V8.as_bytes()
    );

    // 远端继续前进，本机再次修改：先产生冲突，再逐一 keep-local。
    server
        .seed_commit(
            "op-2",
            fixture::DEVICE_A,
            OpType::Updated,
            "p",
            8,
            Some(fixture::V9.as_bytes()),
            None,
            None,
        )
        .unwrap();
    write_file(&config.project_dir, "p", b"second local edit\n");
    server.clear_lease();
    let mut engine = SyncEngine::new(config.clone()).unwrap();
    let report = engine.sync_once().unwrap();
    assert!(report.conflicts >= 1, "{:?}", report);
    drop(engine);

    for _ in 0..5 {
        let listed = run_cli(&config.project_dir, &["conflict", "list", "--json"]);
        assert!(listed.status.success());
        let value = cli_json(&listed);
        let entries = value.get("conflicts").unwrap().as_array().unwrap();
        if entries.is_empty() {
            break;
        }
        for entry in entries {
            let id = entry.int_field("id").unwrap();
            let resolved = run_cli(
                &config.project_dir,
                &[
                    "conflict",
                    "resolve",
                    "--conflict-id",
                    &id.to_string(),
                    "--action",
                    "keep-local",
                    "--json",
                ],
            );
            assert!(
                resolved.status.success(),
                "{}",
                String::from_utf8_lossy(&resolved.stderr)
            );
            fs::write(
                evidence.join(format!("resolve-keep-local-{id}.json")),
                &resolved.stdout,
            )
            .unwrap();
        }
    }

    let synced = run_cli(&config.project_dir, &["sync", "--json"]);
    assert!(synced.status.success(), "{}", String::from_utf8_lossy(&synced.stderr));
    let value = cli_json(&synced);
    assert_eq!(
        value
            .get("report")
            .unwrap()
            .int_field("cursor_after"),
        Some(43)
    );
    assert_eq!(
        read_file(&config.project_dir, "p"),
        b"second local edit\n"
    );
    let state = server.state().lock().unwrap();
    assert_eq!(state.head_seq, 43);
    assert_eq!(
        state.paths.get("p").unwrap().sha256.as_deref(),
        Some(sha256_hex(b"second local edit\n").as_str())
    );
    drop(state);
    let final_status = run_cli(&config.project_dir, &["status", "--json"]);
    assert!(final_status.status.success());
    fs::write(evidence.join("final-status.json"), final_status.stdout).unwrap();
}

#[test]
fn accept_delete_rejected_when_remote_file_still_exists() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("accept-delete", fixture::DEVICE_B, &server.base_url);
    let mut engine = bootstrap_at_40(&config);
    let local_bytes = b"local bytes for accept-delete regression\n";
    write_file(&config.project_dir, "p", local_bytes);
    seed_event_41(&server);
    let report = engine.sync_once().unwrap();
    assert!(report.conflicts >= 1, "{:?}", report);

    let pending_before = engine.store().list_pending().unwrap().len();
    let conflicts_before = engine.store().unresolved_conflicts().unwrap().len();
    let conflict_id = engine.store().unresolved_conflicts().unwrap()[0].id;
    let error = engine
        .resolve_conflict(conflict_id, "accept-delete", None)
        .unwrap_err();
    assert!(
        error.to_string().contains("accept-delete"),
        "unexpected error: {error}"
    );
    assert_eq!(read_file(&config.project_dir, "p"), local_bytes);
    assert_eq!(
        engine.store().list_pending().unwrap().len(),
        pending_before
    );
    assert_eq!(
        engine.store().unresolved_conflicts().unwrap().len(),
        conflicts_before
    );
    // 正常清理：远端文件存在时使用 keep-remote。
    engine
        .resolve_conflict(conflict_id, "keep-remote", None)
        .unwrap();
}

#[test]
fn transient_ack_connection_reset_is_retried_without_failing_the_report() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = make_project("ack-reset", fixture::DEVICE_B, &server.base_url);
    let _engine = bootstrap_at_40(&config);
    seed_event_41(&server);
    // 客户端单次请求最多尝试 3 次；让首轮 ACK 的 3 次尝试都收不到响应，
    // 再由同一轮稍后的第二次 send_ack 成功，验证错误聚合。
    server.set_drop_ack_responses(3);

    let mut engine = SyncEngine::new(config.clone()).unwrap();
    let report = engine.sync_once().unwrap();
    assert!(report.complete, "{:?}", report);
    assert!(report.errors.is_empty(), "{:?}", report);
    assert!(
        report.warnings.iter().any(|warning| warning.contains("后续 ACK 已成功")),
        "{:?}",
        report
    );
    assert_eq!(report.cursor_after, 41);
    assert_eq!(report.ack_after, 41);
    let state = server.state().lock().unwrap();
    assert_eq!(state.acks.get(fixture::DEVICE_B).copied(), Some(41));
}

#[test]
fn manual_merge_checks_branch_before_upload() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let project = init_cli_project("cli-merge", fixture::DEVICE_B, &server.base_url);
    fs::write(
        project.join(".git").join("HEAD"),
        "ref: refs/heads/feature\n",
    )
    .unwrap();
    let output = run_cli(&project, &["merge", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    let value = cli_json(&output);
    let report = value.get("report").unwrap();
    assert_eq!(report.bool_field("paused"), Some(true));
    assert!(report
        .string_field("paused_reason")
        .unwrap_or_default()
        .contains("branch_mismatch"));
    assert_eq!(report.int_field("cursor_after"), Some(0));
    let state = server.state().lock().unwrap();
    assert_eq!(state.head_seq, 40);
}

fn run_cli(project: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_lanxi-sync"));
    command.args(args);
    command.arg("--project-dir").arg(project);
    command.output().unwrap()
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

#[test]
fn blackbox_cli_status_and_sync_demo_writes_evidence() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_dir("cli");
    let project_a = root.join("a");
    let project_b = root.join("b");
    for project in [&project_a, &project_b] {
        fs::create_dir_all(project).unwrap();
        init_git(project, fixture::BRANCH);
        write_file(project, "p", fixture::V7.as_bytes());
    }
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
        ],
    );
    assert!(
        init_a.status.success(),
        "{}",
        String::from_utf8_lossy(&init_a.stderr)
    );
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
        ],
    );
    assert!(
        init_b.status.success(),
        "{}",
        String::from_utf8_lossy(&init_b.stderr)
    );

    // B 先建立基线，随后 A 修改并提交，B 再收到事件。
    let b_first = run_cli(&project_b, &["sync", "--json"]);
    assert!(
        b_first.status.success(),
        "{}",
        String::from_utf8_lossy(&b_first.stderr)
    );
    let b_first_json = cli_json(&b_first);
    assert_eq!(
        b_first_json
            .get("report")
            .unwrap()
            .int_field("cursor_after"),
        Some(40)
    );
    let a_first = run_cli(&project_a, &["sync", "--json"]);
    assert!(
        a_first.status.success(),
        "{}",
        String::from_utf8_lossy(&a_first.stderr)
    );

    write_file(&project_a, "p", fixture::V8.as_bytes());
    let a_second = run_cli(&project_a, &["sync", "--json"]);
    assert!(
        a_second.status.success(),
        "{}",
        String::from_utf8_lossy(&a_second.stderr)
    );
    let a_second_json = cli_json(&a_second);
    assert_eq!(
        a_second_json
            .get("report")
            .unwrap()
            .int_field("uploads_committed"),
        Some(1)
    );

    let b_second = run_cli(&project_b, &["sync", "--json"]);
    assert!(
        b_second.status.success(),
        "{}",
        String::from_utf8_lossy(&b_second.stderr)
    );
    let b_second_json = cli_json(&b_second);
    assert_eq!(
        b_second_json
            .get("report")
            .unwrap()
            .int_field("events_applied"),
        Some(1)
    );
    let b_status = run_cli(&project_b, &["status", "--json"]);
    assert!(b_status.status.success());
    let b_status_json = cli_json(&b_status);
    assert_eq!(b_status_json.int_field("cursor"), Some(41));
    assert_eq!(b_status_json.int_field("last_ack"), Some(41));
    let files = b_status_json
        .get("local_files")
        .unwrap()
        .as_array()
        .unwrap();
    let p_file = files
        .iter()
        .find(|file| file.string_field("path").as_deref() == Some("p"))
        .unwrap();
    assert_eq!(
        p_file.string_field("sha256").as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );
    assert_eq!(read_file(&project_b, "p"), fixture::V8.as_bytes());

    let client = lanxi_sync::http::HttpClient::new(&server.base_url, fixture::DEVICE_B).unwrap();
    let server_state = client
        .get_json("/__fixture/state")
        .expect("fixture state 需要 200");
    assert_eq!(
        server_state
            .get("acks")
            .unwrap()
            .int_field(fixture::DEVICE_B),
        Some(41)
    );
    let paths = server_state.get("paths").unwrap().as_array().unwrap();
    let p_path = paths
        .iter()
        .find(|entry| entry.string_field("path").as_deref() == Some("p"))
        .unwrap();
    assert_eq!(p_path.int_field("version"), Some(8));
    assert_eq!(
        p_path.string_field("sha256").as_deref(),
        Some(sha256_hex(fixture::V8.as_bytes()).as_str())
    );

    let schedule_12h = run_cli(&project_b, &["config", "--policy", "12h", "--json"]);
    assert!(schedule_12h.status.success());
    let scheduled_skip = run_cli(&project_b, &["sync", "--scheduled", "--json"]);
    assert!(scheduled_skip.status.success());
    assert_eq!(
        cli_json(&scheduled_skip).bool_field("skipped"),
        Some(true)
    );
    let schedule_on_enter = run_cli(&project_b, &["config", "--policy", "on-enter", "--json"]);
    assert!(schedule_on_enter.status.success());
    let enter = run_cli(
        &project_b,
        &["enter", "--no-sync", "--delay-ms", "5000", "--json"],
    );
    assert!(enter.status.success());
    assert_eq!(
        cli_json(&enter)
            .get("schedule")
            .unwrap()
            .bool_field("due"),
        Some(false)
    );
    let schedule_high = run_cli(&project_b, &["config", "--policy", "high", "--json"]);
    assert!(schedule_high.status.success());
    let conflict_list = run_cli(&project_b, &["conflict", "list", "--json"]);
    assert!(conflict_list.status.success());
    let lease_acquire = run_cli(&project_a, &["lease", "acquire", "--json"]);
    assert!(lease_acquire.status.success());
    let lease_renew = run_cli(&project_a, &["lease", "renew", "--json"]);
    assert!(lease_renew.status.success());
    let lease_status = run_cli(&project_a, &["lease", "status", "--json"]);
    assert!(lease_status.status.success());
    let lease_release = run_cli(&project_a, &["lease", "release", "--json"]);
    assert!(lease_release.status.success());

    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("evidence")
        .join("cli");
    fs::create_dir_all(&evidence).unwrap();
    fs::write(
        evidence.join("commands.txt"),
        format!(
            "lanxi-sync init --project-dir <B> --device-id device_B --server-url {}\n\
             lanxi-sync sync --project-dir <B> --json\n\
             lanxi-sync init --project-dir <A> --device-id device_A --server-url {}\n\
             lanxi-sync sync --project-dir <A> --json\n\
             lanxi-sync sync --project-dir <A> --json   # p 从 v7 改为 v8 后\n\
             lanxi-sync sync --project-dir <B> --json\n\
             lanxi-sync status --project-dir <B> --json\n\
             lanxi-sync config --project-dir <B> --policy 12h --json\n\
             lanxi-sync sync --project-dir <B> --scheduled --json\n\
             lanxi-sync config --project-dir <B> --policy on-enter --json\n\
             lanxi-sync enter --project-dir <B> --no-sync --delay-ms 5000 --json\n\
             lanxi-sync config --project-dir <B> --policy high --json\n\
             lanxi-sync conflict list --project-dir <B> --json\n\
             lanxi-sync lease acquire|renew|status|release --project-dir <A> --json\n",
            server.base_url, server.base_url
        ),
    )
    .unwrap();
    fs::write(evidence.join("sync-b-first.json"), b_first.stdout).unwrap();
    fs::write(evidence.join("sync-a-first.json"), a_first.stdout).unwrap();
    fs::write(evidence.join("sync-a-after-edit.json"), a_second.stdout).unwrap();
    fs::write(evidence.join("sync-b-after-event.json"), b_second.stdout).unwrap();
    fs::write(evidence.join("status-b-after.json"), b_status.stdout).unwrap();
    fs::write(evidence.join("schedule-12h.json"), schedule_12h.stdout).unwrap();
    fs::write(evidence.join("scheduled-skip.json"), scheduled_skip.stdout).unwrap();
    fs::write(
        evidence.join("schedule-on-enter.json"),
        schedule_on_enter.stdout,
    )
    .unwrap();
    fs::write(evidence.join("enter-no-sync.json"), enter.stdout).unwrap();
    fs::write(evidence.join("schedule-high.json"), schedule_high.stdout).unwrap();
    fs::write(evidence.join("conflict-list.json"), conflict_list.stdout).unwrap();
    fs::write(evidence.join("lease-acquire.json"), lease_acquire.stdout).unwrap();
    fs::write(evidence.join("lease-renew.json"), lease_renew.stdout).unwrap();
    fs::write(evidence.join("lease-status.json"), lease_status.stdout).unwrap();
    fs::write(evidence.join("lease-release.json"), lease_release.stdout).unwrap();
    fs::write(evidence.join("server-state.json"), server_state.serialize()).unwrap();
}
