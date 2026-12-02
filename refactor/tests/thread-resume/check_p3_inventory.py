"""Verify two real Codex native checkpoints against one target project."""

import os
from http.server import ThreadingHTTPServer
from pathlib import Path
import shutil
import tempfile
from threading import Thread
import time
from unittest import TestCase

from check_p2_native import UniversalRPC, dispatch_message, local_version
from handoff import HandoffError, install_native_inventory, session_info, sha, verify_native_inventory
from p2_native_bridge import wait_for_idle
from run_c0_thread_resume import FixtureHandler, PROMPT_A, write_codex_config


def run(root, port):
    source = root / "project-a"
    target = root / "project-b"
    home_a, home_b = root / "home-a", root / "home-b"
    sealed = root / "sealed"
    home_b.mkdir()
    for project in (source, target):
        (project / "nested").mkdir(parents=True)
    write_codex_config(home_a, port)
    env = dict(os.environ, CODEX_HOME=str(home_a), NO_PROXY="localhost,127.0.0.1")
    rpc = UniversalRPC("codex", custom_process=UniversalRPC._find_process("codex", env=env))
    checkpoints = []
    try:
        for index, relative in enumerate((".", "nested")):
            thread = rpc.call("thread/start", {
                "cwd": str(source / relative), "approvalPolicy": "never",
                "sandbox": "workspace-write",
            })["thread"]["id"]
            receipt = dispatch_message(rpc, thread, f"inventory-{index}", PROMPT_A)
            assert receipt["state"] == "confirmed", receipt
            deadline = time.monotonic() + 10
            while local_version(home_a, thread) is None:
                assert time.monotonic() < deadline, "Codex did not create a native record"
                time.sleep(0.1)
            wait_for_idle(rpc, thread, receipt["turn_id"])
            path, _, _ = local_version(home_a, thread)
            data = path.read_bytes()
            assert session_info(data)[:2] == (thread, receipt["turn_id"])
            destination = sealed / thread / "session.jsonl"
            destination.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, destination)
            checkpoints.append({
                "thread_id": thread, "last_completed_turn_id": receipt["turn_id"],
                "native_sha256": sha(data), "mapped_cwd": relative, "rollout": path.name,
            })
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)
    damaged = [checkpoints[0], {**checkpoints[1], "native_sha256": "0" * 64}]
    with TestCase().assertRaises(HandoffError):
        install_native_inventory(target, home_b, "fixture-project", sealed, damaged)
    assert not (home_b / "sessions").exists()
    verified = install_native_inventory(target, home_b, "fixture-project", sealed, checkpoints)
    assert install_native_inventory(target, home_b, "fixture-project", sealed, checkpoints) == verified
    assert {Path(row["mapped_cwd"]) for row in verified} == {target, target / "nested"}
    assert {row["thread_id"] for row in verified} == {row["thread_id"] for row in checkpoints}

    with TestCase().assertRaises(HandoffError):
        verify_native_inventory(target, home_b, damaged)
    print("P3 verified two actual native Codex checkpoints and rejected a mismatched inventory")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lanxi-p3-native-", ignore_cleanup_errors=True) as temp:
        with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(temp).resolve(), server.server_port)
            finally:
                server.shutdown()
