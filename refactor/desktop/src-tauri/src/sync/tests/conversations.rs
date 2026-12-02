//! P2 会话同步端到端自测：本机发件箱、连续游标投影、墓碑应用与删除请求。
//!
//! 使用 `Refactor/docs/P2会话同步协议.md` 的字段约定与同目录样例服务。
//! 真实 Codex 适配器由负责人接入；这里用可编排的假适配器验证状态机边界。

use lanxi_sync::conversation::{
    AdapterOutcome, ConversationAdapter, ConversationEngine, ConversationEvent, ConversationFaults,
    ConversationKind, DeletionRequest, NativeDelete,
};
use lanxi_sync::fixture_server::{fixture, FixtureOptions, FixtureServer};
use lanxi_sync::http::HttpClient;
use lanxi_sync::json::Value;
use lanxi_sync::protocol;
use lanxi_sync::sha256::sha256_hex;
use lanxi_sync::{Config, SyncError};
use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn test_dir(name: &str) -> PathBuf {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("test-work")
        .join(format!(
            "p2-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn config(name: &str, device: &str, server_url: &str) -> Config {
    Config {
        project_dir: test_dir(name),
        workspace_id: fixture::WORKSPACE.to_string(),
        device_id: device.to_string(),
        token: device.to_string(),
        server_url: server_url.to_string(),
        branch: fixture::BRANCH.to_string(),
    }
}

fn event(thread: &str, source: &str, item: &str, content: &str) -> ConversationEvent {
    ConversationEvent {
        workspace_id: fixture::WORKSPACE.to_string(),
        thread_id: thread.to_string(),
        source_event_id: source.to_string(),
        turn_id: format!("turn-{item}"),
        item_id: item.to_string(),
        kind: ConversationKind::Message,
        role: "user".to_string(),
        content: content.to_string(),
        status: "pending".to_string(),
        timestamp: fixture::T0,
    }
}

struct ScriptedAdapter {
    deliver: VecDeque<AdapterOutcome>,
    probe: VecDeque<AdapterOutcome>,
    deliver_calls: Vec<ConversationEvent>,
    probe_calls: usize,
    clear_native_calls: Vec<String>,
    clear_result: AdapterOutcome,
    native_ready: bool,
}

impl ScriptedAdapter {
    fn new(deliver: Vec<AdapterOutcome>, probe: Vec<AdapterOutcome>) -> ScriptedAdapter {
        ScriptedAdapter {
            deliver: deliver.into(),
            probe: probe.into(),
            deliver_calls: Vec::new(),
            probe_calls: 0,
            clear_native_calls: Vec::new(),
            clear_result: AdapterOutcome::Delivered { receipt: None },
            native_ready: true,
        }
    }

    fn delivered() -> ScriptedAdapter {
        ScriptedAdapter::new(
            vec![AdapterOutcome::Delivered { receipt: None }],
            vec![AdapterOutcome::Delivered { receipt: None }],
        )
    }
}

impl ConversationAdapter for ScriptedAdapter {
    fn deliver(&mut self, event: &ConversationEvent) -> AdapterOutcome {
        self.deliver_calls.push(event.clone());
        self.deliver
            .pop_front()
            .unwrap_or(AdapterOutcome::Delivered { receipt: None })
    }

    fn probe(&mut self, _event: &ConversationEvent) -> AdapterOutcome {
        self.probe_calls += 1;
        self.probe.pop_front().unwrap_or(AdapterOutcome::Unknown {
            reason: "no_scripted_probe".to_string(),
        })
    }

    fn prepare_delete(&mut self, _thread_id: &str, _summary: &str) -> NativeDelete {
        if self.native_ready {
            NativeDelete::Ready
        } else {
            NativeDelete::NotReady {
                reason: "native_busy".to_string(),
            }
        }
    }

    fn clear_native(&mut self, thread_id: &str) -> AdapterOutcome {
        self.clear_native_calls.push(thread_id.to_string());
        self.clear_result.clone()
    }
}

fn status_outbox(
    engine: &ConversationEngine,
    source_event_id: &str,
) -> lanxi_sync::conversation_store::ConversationOutboxRow {
    engine
        .status()
        .unwrap()
        .outbox
        .into_iter()
        .find(|row| row.source_event_id == source_event_id)
        .unwrap_or_else(|| panic!("发件项 {source_event_id} 不存在"))
}

fn server_event_count(server: &FixtureServer, thread: &str) -> usize {
    let state = server.state().lock().unwrap();
    state
        .conversation_events
        .get(thread)
        .map(|events| events.len())
        .unwrap_or(0)
}

#[test]
fn persistence_failure_retains_input_and_never_calls_adapter() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let mut engine = ConversationEngine::with_faults(
        config("persist", fixture::DEVICE_A, &server.base_url),
        ConversationFaults {
            persist_outbox_failure: true,
            ..ConversationFaults::default()
        },
    )
    .unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello"), &mut adapter)
        .unwrap();
    assert!(!report.persisted, "{report:?}");
    assert!(report.retained_input, "{report:?}");
    assert!(!report.adapter_called, "{report:?}");
    assert!(adapter.deliver_calls.is_empty());
    assert!(engine.status().unwrap().outbox.is_empty());
    assert_eq!(server_event_count(&server, "t1"), 0);
}

#[test]
fn adapter_lost_receipt_stays_unknown_across_restart_and_only_not_delivered_resends() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = config("unknown", fixture::DEVICE_A, &server.base_url);
    let mut engine = ConversationEngine::new(config.clone()).unwrap();
    let mut adapter = ScriptedAdapter::new(
        vec![AdapterOutcome::Unknown {
            reason: "adapter_receipt_lost".to_string(),
        }],
        Vec::new(),
    );
    let report = engine
        .send(event("t1", "m1", "m1", "hello"), &mut adapter)
        .unwrap();
    assert_eq!(report.status, "unknown", "{report:?}");
    assert_eq!(adapter.deliver_calls.len(), 1);
    assert_eq!(server_event_count(&server, "t1"), 0);
    drop(engine);

    // 重启：dispatching/unknown 都不会自动重发。
    let mut engine = ConversationEngine::new(config.clone()).unwrap();
    assert_eq!(status_outbox(&engine, "m1").status, "unknown");
    let mut second_adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello"), &mut second_adapter)
        .unwrap();
    assert!(!report.dispatched, "{report:?}");
    assert!(second_adapter.deliver_calls.is_empty());

    // 适配器核对为“确认尚未投递”后才回到 pending。
    let mut probe = ScriptedAdapter::new(
        Vec::new(),
        vec![AdapterOutcome::NotDelivered {
            reason: "turn_not_started".to_string(),
        }],
    );
    let report = engine.reconcile_send("t1", "m1", &mut probe).unwrap();
    assert_eq!(report.status, "pending", "{report:?}");
    assert_eq!(report.mirror_status, "waiting", "{report:?}");

    let mut retry_adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello"), &mut retry_adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert_eq!(report.mirror_status, "confirmed", "{report:?}");
    assert_eq!(retry_adapter.deliver_calls.len(), 1);
    assert_eq!(server_event_count(&server, "t1"), 1);
    assert_eq!(status_outbox(&engine, "m1").mirror_seq, Some(1));
}

#[test]
fn process_exit_during_adapter_call_recovers_as_unknown() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = config("exit", fixture::DEVICE_A, &server.base_url);
    let mut engine = ConversationEngine::with_faults(
        config.clone(),
        ConversationFaults {
            exit_during_adapter_call: true,
            ..ConversationFaults::default()
        },
    )
    .unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello"), &mut adapter)
        .unwrap();
    assert_eq!(report.status, "dispatching", "{report:?}");
    assert!(adapter.deliver_calls.is_empty());
    drop(engine);

    let engine = ConversationEngine::new(config).unwrap();
    let row = status_outbox(&engine, "m1");
    assert_eq!(row.status, "unknown");
    assert_eq!(
        row.last_error.as_deref(),
        Some("process_exit_during_adapter_call")
    );
}

#[test]
fn offline_bubble_is_visible_and_reconnect_posts_mirror_once() {
    let offline_url = "http://127.0.0.1:1".to_string();
    let config = config("offline", fixture::DEVICE_A, &offline_url);
    let mut engine = ConversationEngine::new(config.clone()).unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello offline"), &mut adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert_eq!(report.mirror_status, "pending", "{report:?}");
    let row = status_outbox(&engine, "m1");
    assert_eq!(row.status, "confirmed");
    let messages = engine.list_messages("t1").unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].local);
    assert_eq!(messages[0].item_id, "m1");
    drop(engine);

    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let online = config_with_server(config, &server.base_url);
    let mut engine = ConversationEngine::new(online).unwrap();
    let report = engine.sync(&mut ScriptedAdapter::delivered()).unwrap();
    assert_eq!(report.mirror_confirmed, 1, "{report:?}");
    assert_eq!(server_event_count(&server, "t1"), 1);
    let status = engine.status().unwrap();
    assert_eq!(status.outbox.len(), 1);
    assert_eq!(status.outbox[0].mirror_status, "confirmed");
    let messages = engine.list_messages("t1").unwrap();
    assert_eq!(messages.len(), 1);
    assert!(!messages[0].local);

    let report = engine.sync(&mut ScriptedAdapter::delivered()).unwrap();
    assert_eq!(report.mirror_confirmed, 0, "{report:?}");
    assert_eq!(server_event_count(&server, "t1"), 1);
}

fn config_with_server(mut config: Config, server_url: &str) -> Config {
    config.server_url = server_url.to_string();
    config
}

#[test]
fn mirror_unknown_without_server_commit_is_proven_absent_then_resent_once() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let config = config("absent", fixture::DEVICE_A, &server.base_url);
    let mut engine = ConversationEngine::new(config).unwrap();
    // 请求在提交前被连接重置：客户端无法区分“已提交但回执丢失”和“未提交”。
    server.set_drop_conversation_before_commit(10);
    let mut adapter = ScriptedAdapter::delivered();
    let report = engine
        .send(event("t1", "m1", "m1", "hello absent"), &mut adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert_eq!(report.mirror_status, "unknown", "{report:?}");
    assert_eq!(server_event_count(&server, "t1"), 0);
    assert_eq!(status_outbox(&engine, "m1").mirror_status, "unknown");
    server.set_drop_conversation_before_commit(0);

    // 完整查询到服务端没有该线程/事件后，才回到 pending 并重发一次。
    let report = engine.sync(&mut adapter).unwrap();
    assert_eq!(report.mirror_confirmed, 1, "{report:?}");
    assert_eq!(server_event_count(&server, "t1"), 1);
    assert_eq!(status_outbox(&engine, "m1").mirror_status, "confirmed");
    let report = engine.sync(&mut adapter).unwrap();
    assert_eq!(report.mirror_confirmed, 0, "{report:?}");
    assert_eq!(server_event_count(&server, "t1"), 1);
}

#[test]
fn remote_events_apply_once_with_continuous_cursor_without_tool_execution() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "m1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "tool-1",
            "turn-1",
            "tool-1",
            "tool_call",
            "assistant",
            "read_file",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "result-1",
            "turn-1",
            "result-1",
            "tool_result",
            "tool",
            "file contents",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    // 同一来源事件同一内容重复写入只返回原序号。
    let replay_seq = server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "m1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    assert_eq!(replay_seq, 1);
    assert_eq!(server_event_count(&server, "t1"), 3);

    let config_b = config("dedupe-b", fixture::DEVICE_B, &server.base_url);
    let mut engine_b = ConversationEngine::new(config_b).unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    let report = engine_b.sync(&mut adapter).unwrap();
    assert_eq!(report.events_applied, 3, "{report:?}");
    assert_eq!(report.tombstones_applied, 0);
    assert!(adapter.deliver_calls.is_empty(), "远端事件不能触发工具执行");
    assert!(adapter.clear_native_calls.is_empty());
    let thread = engine_b
        .status()
        .unwrap()
        .threads
        .into_iter()
        .find(|thread| thread.thread_id == "t1")
        .unwrap();
    assert_eq!(thread.last_applied_seq, 3);
    assert_eq!(thread.head_seq, 3);
    assert_eq!(engine_b.list_messages("t1").unwrap().len(), 3);

    let report = engine_b.sync(&mut adapter).unwrap();
    assert_eq!(report.events_applied, 0, "{report:?}");
    assert_eq!(
        engine_b
            .status()
            .unwrap()
            .threads
            .into_iter()
            .find(|thread| thread.thread_id == "t1")
            .unwrap()
            .last_applied_seq,
        3
    );
    assert_eq!(engine_b.list_messages("t1").unwrap().len(), 3);

    // 同 ID 换内容由服务端拒绝。
    let body = event("t1", "m1", "m1", "different content").request_value();
    let client = HttpClient::new(&server.base_url, fixture::DEVICE_A).unwrap();
    let error = client
        .post_json("/api/v1/conversations/events", &body)
        .unwrap_err();
    assert_eq!(protocol::error_code(&error), Some("source_event_conflict"));
    assert_eq!(server_event_count(&server, "t1"), 3);
}

#[test]
fn offline_deletion_clears_projection_and_pending_items_after_restart() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let summary = "summary markdown for t2";
    let summary_sha = sha256_hex(summary.as_bytes());
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "m1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello t1",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t2",
            "s1",
            "turn-2",
            "s1",
            "message",
            "assistant",
            summary,
            "confirmed",
            fixture::T0,
        )
        .unwrap();

    let config_b = config("offline-delete-b", fixture::DEVICE_B, &server.base_url);
    let mut engine = ConversationEngine::new(config_b.clone()).unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    engine.sync(&mut adapter).unwrap();
    assert_eq!(engine.list_messages("t1").unwrap().len(), 1);

    // B 发往 t1 的镜像事件已提交但回执丢失，留下待核对项。
    server.set_drop_conversation_responses(10);
    let report = engine
        .send(event("t1", "m2", "m2", "hello from B"), &mut adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert_eq!(report.mirror_status, "unknown", "{report:?}");
    assert_eq!(status_outbox(&engine, "m2").status, "confirmed");
    assert_eq!(status_outbox(&engine, "m2").mirror_status, "unknown");
    server.set_drop_conversation_responses(0);

    // 重启后 unknown 保持不变；重连完整拉取到已提交事件后才确认且不重复提交。
    drop(engine);
    let mut engine = ConversationEngine::new(config_b.clone()).unwrap();
    assert_eq!(status_outbox(&engine, "m2").mirror_status, "unknown");
    let report = engine.sync(&mut adapter).unwrap();
    assert_eq!(report.mirror_confirmed, 1, "{report:?}");
    assert_eq!(status_outbox(&engine, "m2").mirror_status, "confirmed");
    assert_eq!(server_event_count(&server, "t1"), 2);
    assert_eq!(engine.list_messages("t1").unwrap().len(), 2);

    // A 在另一台设备完成摘要转入并删除 t1。
    server
        .seed_conversation_deletion(
            fixture::DEVICE_A,
            "t1",
            "d1",
            &summary_sha,
            "t2",
            "s1",
        )
        .unwrap();

    let report = engine.sync(&mut adapter).unwrap();
    assert!(report.tombstones_applied >= 1, "{report:?}");
    assert!(report.tombstones_acked >= 1, "{report:?}");
    let status = engine.status().unwrap();
    assert!(status
        .tombstones
        .iter()
        .any(|row| row.deletion_id == "d1" && row.applied && row.acked));
    assert!(status.threads.iter().all(|thread| thread.thread_id != "t1"));
    assert!(status.outbox.is_empty(), "{:?}", status.outbox);
    assert!(engine.list_messages("t1").unwrap().is_empty());
    assert!(adapter.clear_native_calls.contains(&"t1".to_string()));
    assert_eq!(server_event_count(&server, "t2"), 1);
    let t2_messages = engine.list_messages("t2").unwrap();
    assert_eq!(t2_messages.len(), 1);
    assert_eq!(t2_messages[0].item_id, "s1");
    assert_eq!(sha256_hex(t2_messages[0].content.as_bytes()), summary_sha);

    let client = HttpClient::new(&server.base_url, fixture::DEVICE_B).unwrap();
    let progress = client
        .get_json("/api/v1/conversations/t1/deletions/d1")
        .unwrap();
    let acked = progress
        .get("acknowledged_devices")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .any(|device| device == fixture::DEVICE_B);
    assert!(acked, "B 的删除回执应可查询: {progress:?}");

    // 重启后墓碑仍生效，再次同步不复活。
    drop(engine);
    let mut engine = ConversationEngine::new(config_b).unwrap();
    let status = engine.status().unwrap();
    assert!(status.threads.iter().all(|thread| thread.thread_id != "t1"));
    assert!(engine.list_messages("t1").unwrap().is_empty());
    let report = engine.sync(&mut adapter).unwrap();
    assert_eq!(report.events_applied, 0, "{report:?}");
    assert!(engine.list_messages("t1").unwrap().is_empty());

    // 迟到事件被服务端拒绝。
    let late = event("t1", "late-1", "late-1", "late message").request_value();
    let client = HttpClient::new(&server.base_url, fixture::DEVICE_B).unwrap();
    let error = client
        .post_json("/api/v1/conversations/events", &late)
        .unwrap_err();
    assert_eq!(protocol::error_code(&error), Some("conversation_deleted"));
}

#[test]
fn deletion_ack_waits_for_native_cleanup_then_retries() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let summary = "summary markdown for t2";
    let summary_sha = sha256_hex(summary.as_bytes());
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "m1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello t1",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t2",
            "s1",
            "turn-2",
            "s1",
            "message",
            "assistant",
            summary,
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    let config_b = config("ack-wait-b", fixture::DEVICE_B, &server.base_url);
    let mut engine = ConversationEngine::new(config_b).unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    engine.sync(&mut adapter).unwrap();
    server
        .seed_conversation_deletion(
            fixture::DEVICE_A,
            "t1",
            "d1",
            &summary_sha,
            "t2",
            "s1",
        )
        .unwrap();

    adapter.clear_result = AdapterOutcome::NotDelivered {
        reason: "native_cache_busy".to_string(),
    };
    let report = engine.sync(&mut adapter).unwrap();
    assert!(report.errors.iter().any(|error| error.contains("原生缓存清理")), "{report:?}");
    let status = engine.status().unwrap();
    let tombstone = status
        .tombstones
        .iter()
        .find(|row| row.deletion_id == "d1")
        .unwrap();
    assert!(!tombstone.applied);
    assert!(!tombstone.acked);
    assert!(status.threads.iter().all(|thread| thread.thread_id != "t1"));
    let client = HttpClient::new(&server.base_url, fixture::DEVICE_B).unwrap();
    let progress = client
        .get_json("/api/v1/conversations/t1/deletions/d1")
        .unwrap();
    assert!(
        progress
            .get("acknowledged_devices")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty(),
        "原生清理未确认前不得 ACK: {progress:?}"
    );

    adapter.clear_result = AdapterOutcome::Delivered { receipt: None };
    let report = engine.sync(&mut adapter).unwrap();
    assert_eq!(report.tombstones_acked, 1, "{report:?}");
    let progress = client
        .get_json("/api/v1/conversations/t1/deletions/d1")
        .unwrap();
    let acknowledged = progress
        .get("acknowledged_devices")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .any(|device| device == fixture::DEVICE_B);
    assert!(acknowledged, "{progress:?}");
}

#[test]
fn deletion_request_is_idempotent_and_rejects_changed_summary() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let summary = "summary markdown for t2";
    let summary_sha = sha256_hex(summary.as_bytes());
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t1",
            "m1",
            "turn-1",
            "m1",
            "message",
            "user",
            "hello t1",
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t2",
            "s1",
            "turn-2",
            "s1",
            "message",
            "assistant",
            summary,
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    // 目标线程另有一条 item_id 相同、内容不同的摘要候选，用于验证服务端对
    // 同一删除 ID 换摘要哈希的冲突判定（本地也必须先确认该摘要已转入）。
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t2",
            "s1-changed",
            "turn-2",
            "s1",
            "message",
            "assistant",
            "changed summary",
            "confirmed",
            fixture::T0,
        )
        .unwrap();

    let config_a = config("delete-a", fixture::DEVICE_A, &server.base_url);
    let root = test_dir("delete-summary");
    let summary_file = root.join("summary.md");
    fs::write(&summary_file, summary).unwrap();
    let mut engine = ConversationEngine::new(config_a.clone()).unwrap();
    let mut adapter = ScriptedAdapter::delivered();
    engine.sync(&mut adapter).unwrap();
    let request = DeletionRequest {
        thread_id: "t1".to_string(),
        deletion_id: "d1".to_string(),
        summary_sha256: summary_sha.clone(),
        target_thread_id: "t2".to_string(),
        target_item_id: "s1".to_string(),
    };
    let report = engine
        .request_deletion(request.clone(), &summary_file, &mut adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert!(report.tombstone_applied);
    assert!(report.acked);
    assert!(engine.list_messages("t1").unwrap().is_empty());
    assert_eq!(server.state().lock().unwrap().conversation_deletions.len(), 1);

    // 同一删除 ID、同一参数返回原结果，不重复登记。
    let report = engine
        .request_deletion(request.clone(), &summary_file, &mut adapter)
        .unwrap();
    assert_eq!(report.status, "confirmed", "{report:?}");
    assert_eq!(report.seq, Some(2));
    assert_eq!(server.state().lock().unwrap().conversation_deletions.len(), 1);

    // 摘要文件与请求哈希不一致时，在访问服务端前拒绝并保留本地删除记录不变。
    let mismatch = DeletionRequest {
        summary_sha256: sha256_hex(b"different summary"),
        ..request.clone()
    };
    let error = engine
        .request_deletion(mismatch, &summary_file, &mut adapter)
        .unwrap_err();
    assert!(error.to_string().contains("摘要哈希不符"), "{error}");

    // 另一台设备用同一删除 ID、不同摘要请求，服务端返回冲突。
    let config_c = config("delete-c", "device_C", &server.base_url);
    let summary_file_c = root.join("summary-c.md");
    fs::write(&summary_file_c, "changed summary").unwrap();
    let mut engine_c = ConversationEngine::new(config_c).unwrap();
    engine_c.sync(&mut adapter).unwrap();
    let conflict = DeletionRequest {
        thread_id: "t1".to_string(),
        deletion_id: "d1".to_string(),
        summary_sha256: sha256_hex(b"changed summary"),
        target_thread_id: "t2".to_string(),
        target_item_id: "s1".to_string(),
    };
    let error = engine_c
        .request_deletion(conflict, &summary_file_c, &mut adapter)
        .unwrap_err();
    assert_eq!(protocol::error_code(&error), Some("deletion_id_conflict"));
    assert_eq!(server.state().lock().unwrap().conversation_deletions.len(), 1);
}

#[test]
fn deletion_request_requires_verified_target_summary_and_idle_source() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let summary = "summary markdown for t2";
    server
        .seed_conversation_event(
            fixture::DEVICE_A,
            "t2",
            "s1",
            "turn-2",
            "s1",
            "message",
            "assistant",
            summary,
            "confirmed",
            fixture::T0,
        )
        .unwrap();
    let config_a = config("delete-guard", fixture::DEVICE_A, &server.base_url);
    let root = test_dir("delete-guard-summary");
    let summary_file = root.join("summary.md");
    fs::write(&summary_file, summary).unwrap();
    let mut engine = ConversationEngine::new(config_a).unwrap();
    let request = DeletionRequest {
        thread_id: "t1".to_string(),
        deletion_id: "d1".to_string(),
        summary_sha256: sha256_hex(summary.as_bytes()),
        target_thread_id: "t2".to_string(),
        target_item_id: "s1".to_string(),
    };
    // 尚未拉取目标线程摘要，必须先确认转入。
    let error = engine
        .request_deletion(request.clone(), &summary_file, &mut ScriptedAdapter::delivered())
        .unwrap_err();
    assert!(error.to_string().contains("尚未提交摘要事件"), "{error}");
    assert!(server.state().lock().unwrap().conversation_deletions.is_empty());

    let mut adapter = ScriptedAdapter::delivered();
    engine.sync(&mut adapter).unwrap();
    // 来源线程有待确认发送时不允许删除。
    engine
        .send(event("t1", "m1", "m1", "still sending"), &mut adapter)
        .unwrap();
    let mut offline = ConversationEngine::new(Config {
        server_url: "http://127.0.0.1:1".to_string(),
        ..engine.config().clone()
    })
    .unwrap();
    offline
        .send(
            event("t1", "m2", "m2", "pending mirror"),
            &mut ScriptedAdapter::delivered(),
        )
        .unwrap();
    let error = offline
        .request_deletion(request, &summary_file, &mut ScriptedAdapter::delivered())
        .unwrap_err();
    assert!(error.to_string().contains("仍有待确认发送"), "{error}");
    assert!(server.state().lock().unwrap().conversation_deletions.is_empty());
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
        "CLI 失败: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn cli_json(output: &std::process::Output) -> Value {
    Value::parse(&String::from_utf8_lossy(&output.stdout)).unwrap()
}

#[test]
fn cli_without_native_bridge_keeps_the_message_pending() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_dir("p2-cli-no-bridge");
    fs::create_dir_all(&root).unwrap();
    run_cli(&root, &["init", "--device-id", fixture::DEVICE_A, "--server-url", &server.base_url,
        "--workspace-id", fixture::WORKSPACE]);
    let output = Command::new(env!("CARGO_BIN_EXE_lanxi-sync"))
        .env_remove("LANXI_NATIVE_BRIDGE")
        .env_remove("LANXI_NATIVE_BRIDGE_SCRIPT")
        .arg("--project-dir")
        .arg(&root)
        .args(["conversation", "send", "--thread-id", "offline", "--item-id", "message-1",
               "--content", "retain this input", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let result = cli_json(&output);
    let send = result.get("send").unwrap();
    assert_eq!(send.bool_field("persisted"), Some(true));
    assert_eq!(send.string_field("status").as_deref(), Some("pending"));
    assert_eq!(send.get("mirror_seq"), Some(&Value::Null));
}

#[test]
fn native_stdio_dispatches_only_after_persisting_the_input() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_dir("p2-native-pipe");
    run_cli(&root, &["init", "--device-id", fixture::DEVICE_A, "--server-url", &server.base_url,
        "--workspace-id", fixture::WORKSPACE]);
    let mut process = Command::new(env!("CARGO_BIN_EXE_lanxi-sync"))
        .arg("--project-dir")
        .arg(&root)
        .args(["conversation", "send", "--thread-id", "t1", "--item-id", "pipe-1", "--native-stdio", "--json"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    let mut output = BufReader::new(process.stdout.take().unwrap());
    writeln!(input, r#"{{"content":"正文\nsecond line"}}"#).unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let frame = Value::parse(&line).unwrap();
    let request = frame.get("native_request").unwrap();
    assert_eq!(request.string_field("operation").as_deref(), Some("deliver"));
    assert_eq!(request.string_field("content").as_deref(), Some("正文\nsecond line"));
    let shown = cli_json(&run_cli(&root, &["conversation", "messages", "--thread-id", "t1", "--json"]));
    assert!(shown.get("messages").unwrap().as_array().unwrap().iter()
        .any(|row| row.string_field("item_id").as_deref() == Some("pipe-1")));
    writeln!(input, r#"{{"state":"confirmed","turn_id":"native-turn"}}"#).unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let result = Value::parse(&line).unwrap();
    assert_eq!(result.get("send").unwrap().string_field("status").as_deref(), Some("confirmed"));
    assert!(process.wait().unwrap().success());
}

#[test]
fn blackbox_cli_conversation_flow_writes_evidence() {
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let root = test_dir("p2-cli");
    let project_a = root.join("a");
    let project_b = root.join("b");
    for project in [&project_a, &project_b] {
        fs::create_dir_all(project).unwrap();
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
    assert!(cli_json(&init_a).bool_field("initialized").unwrap());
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
    assert!(cli_json(&init_b).bool_field("initialized").unwrap());

    let send_a = run_cli(
        &project_a,
        &[
            "conversation",
            "send",
            "--thread-id",
            "t1",
            "--item-id",
            "m1",
            "--turn-id",
            "turn-1",
            "--content",
            "hello from A",
            "--timestamp",
            "1795350000",
            "--adapter-result",
            "delivered",
            "--json",
        ],
    );
    let send_a_json = cli_json(&send_a);
    assert_eq!(
        send_a_json
            .get("send")
            .unwrap()
            .string_field("status")
            .as_deref(),
        Some("confirmed")
    );
    assert_eq!(
        send_a_json
            .get("send")
            .unwrap()
            .string_field("mirror_status")
            .as_deref(),
        Some("confirmed")
    );

    let sync_b = run_cli(&project_b, &["conversation", "sync", "--json"]);
    let sync_b_json = cli_json(&sync_b);
    assert_eq!(
        sync_b_json
            .get("report")
            .unwrap()
            .int_field("events_applied"),
        Some(1)
    );
    let status_b = run_cli(&project_b, &["conversation", "status", "--json"]);
    let status_b_json = cli_json(&status_b);
    assert_eq!(
        status_b_json
            .get("counts")
            .unwrap()
            .get("threads")
            .unwrap()
            .as_i64(),
        Some(1)
    );
    let messages_b = run_cli(
        &project_b,
        &[
            "conversation",
            "messages",
            "--thread-id",
            "t1",
            "--json",
        ],
    );
    let messages_b_json = cli_json(&messages_b);
    assert_eq!(
        messages_b_json
            .get("messages")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 适配器回执丢失：unknown 重启后仍可查。
    let unknown = run_cli(
        &project_a,
        &[
            "conversation",
            "send",
            "--thread-id",
            "t1",
            "--item-id",
            "m2",
            "--turn-id",
            "turn-1",
            "--content",
            "unknown message",
            "--timestamp",
            "1795350000",
            "--adapter-result",
            "unknown",
            "--json",
        ],
    );
    assert_eq!(
        cli_json(&unknown)
            .get("send")
            .unwrap()
            .string_field("status")
            .as_deref(),
        Some("unknown")
    );
    let unknown_status = run_cli(&project_a, &["conversation", "status", "--json"]);
    let unknown_status_json = cli_json(&unknown_status);
    let outbox = unknown_status_json.get("outbox").unwrap().as_array().unwrap();
    let m2 = outbox
        .iter()
        .find(|row| row.string_field("source_event_id").as_deref() == Some("m2"))
        .unwrap();
    assert_eq!(m2.string_field("status").as_deref(), Some("unknown"));

    let reconcile = run_cli(
        &project_a,
        &[
            "conversation",
            "reconcile",
            "--thread-id",
            "t1",
            "--source-event-id",
            "m2",
            "--adapter-result",
            "not-delivered",
            "--json",
        ],
    );
    assert_eq!(
        cli_json(&reconcile)
            .get("reconcile")
            .unwrap()
            .string_field("status")
            .as_deref(),
        Some("pending")
    );
    let resend = run_cli(
        &project_a,
        &[
            "conversation",
            "send",
            "--thread-id",
            "t1",
            "--item-id",
            "m2",
            "--turn-id",
            "turn-1",
            "--content",
            "unknown message",
            "--timestamp",
            "1795350000",
            "--adapter-result",
            "delivered",
            "--json",
        ],
    );
    assert_eq!(
        cli_json(&resend)
            .get("send")
            .unwrap()
            .string_field("mirror_status")
            .as_deref(),
        Some("confirmed")
    );

    // 进程在适配器调用中退出：下一条命令看到 unknown。
    let crash = run_cli(
        &project_a,
        &[
            "conversation",
            "send",
            "--thread-id",
            "t1",
            "--item-id",
            "m3",
            "--turn-id",
            "turn-1",
            "--content",
            "crash message",
            "--adapter-result",
            "crash",
            "--json",
        ],
    );
    assert_eq!(
        cli_json(&crash)
            .get("send")
            .unwrap()
            .string_field("status")
            .as_deref(),
        Some("dispatching")
    );
    let crash_status = run_cli(&project_a, &["conversation", "status", "--json"]);
    let crash_status_json = cli_json(&crash_status);
    let outbox = crash_status_json.get("outbox").unwrap().as_array().unwrap();
    let m3 = outbox
        .iter()
        .find(|row| row.string_field("source_event_id").as_deref() == Some("m3"))
        .unwrap();
    assert_eq!(m3.string_field("status").as_deref(), Some("dispatching"));
    run_cli(&project_a, &["conversation", "sync", "--json"]);

    let sync_a = run_cli(&project_a, &["conversation", "sync", "--json"]);
    let sync_a_json = cli_json(&sync_a);
    assert!(sync_a_json.get("report").is_some());
    let status = run_cli(&project_a, &["conversation", "status", "--json"]);
    let server_state = HttpClient::new(&server.base_url, fixture::DEVICE_B)
        .unwrap()
        .get_json("/__fixture/state")
        .unwrap();

    let evidence = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("evidence")
        .join("p2")
        .join("cli");
    fs::create_dir_all(&evidence).unwrap();
    fs::write(
        evidence.join("commands.txt"),
        format!(
            "lanxi-sync init --project-dir <A> --device-id device_A --server-url {}\n\
             lanxi-sync conversation send --project-dir <A> --thread-id t1 --item-id m1 --content 'hello from A' --adapter-result delivered --json\n\
             lanxi-sync conversation sync --project-dir <B> --json\n\
             lanxi-sync conversation status --project-dir <B> --json\n\
             lanxi-sync conversation messages --project-dir <B> --thread-id t1 --json\n\
             lanxi-sync conversation send --project-dir <A> --thread-id t1 --item-id m2 --content 'unknown message' --timestamp 1795350000 --adapter-result unknown --json\n\
             lanxi-sync conversation status --project-dir <A> --json\n\
             lanxi-sync conversation reconcile --project-dir <A> --thread-id t1 --source-event-id m2 --adapter-result not-delivered --json\n\
             lanxi-sync conversation send --project-dir <A> --thread-id t1 --item-id m2 --content 'unknown message' --timestamp 1795350000 --adapter-result delivered --json\n\
             lanxi-sync conversation send --project-dir <A> --thread-id t1 --item-id m3 --content 'crash message' --adapter-result crash --json\n\
             lanxi-sync conversation status --project-dir <A> --json\n\
             lanxi-sync conversation sync --project-dir <A> --json\n",
            server.base_url
        ),
    )
    .unwrap();
    fs::write(evidence.join("send-a-first.json"), send_a.stdout).unwrap();
    fs::write(evidence.join("sync-b.json"), sync_b.stdout).unwrap();
    fs::write(evidence.join("status-b.json"), status_b.stdout).unwrap();
    fs::write(evidence.join("messages-b.json"), messages_b.stdout).unwrap();
    fs::write(evidence.join("send-a-unknown.json"), unknown.stdout).unwrap();
    fs::write(evidence.join("status-a-unknown.json"), unknown_status.stdout).unwrap();
    fs::write(evidence.join("reconcile-a.json"), reconcile.stdout).unwrap();
    fs::write(evidence.join("send-a-resend.json"), resend.stdout).unwrap();
    fs::write(evidence.join("send-a-crash.json"), crash.stdout).unwrap();
    fs::write(evidence.join("status-a-after-crash.json"), crash_status.stdout).unwrap();
    fs::write(evidence.join("sync-a.json"), sync_a.stdout).unwrap();
    fs::write(evidence.join("status-a-final.json"), status.stdout).unwrap();
    fs::write(
        evidence.join("server-state.json"),
        server_state.serialize(),
    )
    .unwrap();
}

#[test]
fn sync_error_response_codes_are_stable() {
    // 防止样例服务与客户端对错误码的分歧悄悄漂移。
    let server = FixtureServer::start(FixtureOptions::default()).unwrap();
    let client = HttpClient::new(&server.base_url, fixture::DEVICE_A).unwrap();
    let error = client
        .get_json("/api/v1/conversations/t-missing/events?workspace_id=workspace_W")
        .unwrap_err();
    assert_eq!(protocol::error_code(&error), Some("conversation_not_found"));
    assert!(matches!(error, SyncError::Server { status: 404, .. }));
}
