"""Exercise P2 against a real Codex App Server and a loopback model fixture."""

from http.server import ThreadingHTTPServer
from hashlib import sha256
import json
import os
from pathlib import Path
from queue import Empty
import socket
import subprocess
import sys
import tempfile
from threading import Thread
import time
from unittest import TestCase

from run_c0_thread_resume import FixtureHandler, PROMPT_A, write_codex_config

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from codex_mirror import (
    apply_native_tombstone, check_native_retirement, dispatch_message,
    handle_native_request, prepare_retirement_summary, project_thread, reconcile_message,
    verified_summary_event,
)
from session_retirement import _has_context, local_version
from universal_rpc import UniversalRPC


class DropSendReply:
    def __init__(self, rpc):
        self.rpc = rpc

    def call(self, method, params):
        assert method == "turn/start"
        self.rpc.call(method, params)
        raise Empty


def read_thread(rpc, thread_id):
    return rpc.call("thread/read", {"threadId": thread_id, "includeTurns": True})["thread"]


def run(root, port):
    home = root / "codex-home"
    write_codex_config(home, port)
    env = dict(os.environ, CODEX_HOME=str(home), NO_PROXY="localhost,127.0.0.1")

    def open_rpc():
        return UniversalRPC("codex", custom_process=UniversalRPC._find_process("codex", env=env))

    item_id = "p2-native-lost-reply"
    rpc = open_rpc()
    try:
        thread_id = rpc.call("thread/start", {
            "cwd": str(root), "approvalPolicy": "never", "sandbox": "workspace-write",
        })["thread"]["id"]
        assert dispatch_message(DropSendReply(rpc), thread_id, item_id, PROMPT_A) == {
            "state": "unknown",
        }
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            if local_version(home, thread_id) is None:
                time.sleep(0.25)
                continue
            thread = read_thread(rpc, thread_id)
            if thread["status"]["type"] == "idle" and any(
                turn["status"] == "completed" for turn in thread["turns"]
            ):
                break
            time.sleep(0.25)
        else:
            raise AssertionError("native turn did not complete")
        check_native_retirement(rpc, thread_id)
        before = project_thread(thread, "p2-fixture")
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)

    rpc = open_rpc()
    try:
        receipt = reconcile_message(rpc, thread_id, item_id=item_id)
        assert receipt["state"] == "confirmed", receipt
        request = {"operation": "deliver", "thread_id": thread_id, "item_id": item_id, "content": PROMPT_A}
        assert handle_native_request(rpc, request, state_dir=root, codex_home=home) == receipt
        after = project_thread(read_thread(rpc, thread_id), "p2-fixture")
        assert after == before
        assert sum(event["item_id"] == item_id for event in after) == 1
        assert sum(event["kind"] == "turn_status" for event in after) == 1
        target_id = rpc.call("thread/start", {
            "cwd": str(root), "approvalPolicy": "never", "sandbox": "workspace-write",
        })["thread"]["id"]
        summary = prepare_retirement_summary(root, thread_id, target_id, "\n# Summary\n")
        with TestCase().assertRaisesRegex(ValueError, "has not persisted"):
            verified_summary_event(home, "p2-fixture", thread_id, target_id, "summary-1", summary)
        rpc.call("thread/inject_items", {"threadId": target_id, "items": [summary["native_item"]]})
        target_path, _, _ = local_version(home, target_id)
        assert _has_context(home, target_path.relative_to(home).as_posix(), 0, summary["native_item"])
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)

    assert local_version(home, thread_id) is not None
    bridge = subprocess.run(
        [sys.executable, str(Path(__file__).with_name("p2_native_bridge.py"))],
        input=json.dumps(request), text=True, encoding="utf-8", capture_output=True,
        env=dict(env, LANXI_P2_FIXTURE_ROOT=str(root)), check=True, timeout=45,
    )
    assert json.loads(bridge.stdout) == receipt
    if cli := os.environ.get("LANXI_P2_SYNC_EXE"):
        check_rust_queue(cli, root, env, thread_id)
    saved = Path(summary["path"]).read_bytes()
    assert saved == summary["content"].encode("utf-8")
    assert sha256(saved).hexdigest() == summary["summary_sha256"]
    assert prepare_retirement_summary(root, thread_id, target_id, "# Summary") == summary
    event = verified_summary_event(home, "p2-fixture", thread_id, target_id, "summary-1", summary)
    assert event["thread_id"] == target_id and event["item_id"] == "summary-1"
    assert sha256(event["content"].encode("utf-8")).hexdigest() == summary["summary_sha256"]
    for _ in range(2):
        apply_native_tombstone(root, home, thread_id)
        assert local_version(home, thread_id) is None
        assert Path(summary["path"]).read_bytes() == saved
        assert verified_summary_event(home, "p2-fixture", thread_id, target_id, "summary-1", summary) == event
    print("P2 native lost reply, restart reconciliation, deterministic replay, and local deletion passed")


def check_rust_queue(cli, root, env, thread_id):
    project = root / "rust-client"
    project.mkdir()
    env = dict(env, LANXI_P2_FIXTURE_ROOT=str(root), LANXI_NATIVE_BRIDGE=sys.executable,
               LANXI_NATIVE_BRIDGE_SCRIPT=str(Path(__file__).with_name("p2_native_bridge.py")))

    def invoke(*args):
        output = subprocess.check_output([cli, *args, "--project-dir", str(project)],
                                         env=env, encoding="utf-8", timeout=45)
        return json.loads(output)

    with socket.socket() as offline:
        offline.bind(("127.0.0.1", 0))
        url = f"http://127.0.0.1:{offline.getsockname()[1]}"
        invoke("init", "--device-id", "device_A", "--server-url", url, "--json")
        item_id = "p2-new-message-while-offline"
        args = ("conversation", "send", "--thread-id", thread_id,
                "--item-id", item_id, "--content", PROMPT_A, "--json")
        first = invoke(*args)["send"]
        assert first["persisted"] and first["adapter_called"] and first["status"] == "confirmed", first
        assert first["mirror_status"] == "pending" and first["mirror_seq"] is None, first
        time.sleep(1.1)
        second = invoke(*args)["send"]
        assert second["status"] == "confirmed" and not second["adapter_called"], second
        request = {
            "operation": "probe", "thread_id": thread_id, "item_id": item_id,
        }
        native = subprocess.run(
            [sys.executable, env["LANXI_NATIVE_BRIDGE_SCRIPT"]],
            input=json.dumps(request), text=True, encoding="utf-8", capture_output=True,
            env=env, check=True, timeout=30,
        )
        assert json.loads(native.stdout)["state"] == "confirmed"
    print("P2 persisted a fresh offline send, verified its native receipt, and avoided a duplicate")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lanxi-p2-native-", ignore_cleanup_errors=True) as temp:
        with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(temp), server.server_port)
            finally:
                server.shutdown()
