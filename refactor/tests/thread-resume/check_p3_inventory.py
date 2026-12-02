"""Verify two real Codex native checkpoints against one target project."""

import argparse
from http.server import ThreadingHTTPServer
from pathlib import Path
import shutil
import tempfile
from threading import Thread
from unittest import TestCase

from run_c0_thread_resume import FixtureHandler, PROMPT_A, PROMPT_B, native_turn
from handoff import HandoffError, find_session, install_native_inventory, session_info, sha, verify_native_inventory


def run(root, port, executable):
    source = root / "project-a"
    target = root / "project-b"
    home_a, home_b = root / "home-a", root / "home-b"
    sealed = root / "sealed"
    home_b.mkdir()
    for project in (source, target):
        (project / "nested").mkdir(parents=True)
    checkpoints = []
    for relative in (".", "nested"):
        original = native_turn(executable, home_a, source / relative, port, PROMPT_A)
        thread = original["thread"]
        path, = find_session(home_a, thread)
        data = path.read_bytes()
        thread_id, turn, cwd = session_info(data)
        assert thread_id == thread and Path(cwd) == source / relative
        destination = sealed / thread / "session.jsonl"
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(data)
        checkpoints.append({
            "thread_id": thread, "last_completed_turn_id": turn,
            "native_sha256": sha(data), "mapped_cwd": relative, "rollout": path.name,
        })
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
    for record in verified:
        thread = record["thread_id"]
        cwd = Path(record["mapped_cwd"])
        marker = cwd / "marker.txt"
        assert not marker.exists()
        resumed = native_turn(executable, home_b, cwd, port, PROMPT_B, thread=thread)
        assert resumed["thread"] == thread and "B-done" in resumed["replies"]
        path, = find_session(home_b, thread)
        data = path.read_bytes()
        assert data.startswith((sealed / thread / "session.jsonl").read_bytes())
        thread_id, turn, native_cwd = session_info(data)
        assert thread_id == thread and turn != record["last_completed_turn_id"]
        assert Path(native_cwd) == cwd
        assert marker.read_text().splitlines() == ["B-marker"]
    for directory in (source, source / "nested"):
        assert (directory / "marker.txt").read_text().splitlines() == ["A-marker"]
    print("P3 verified and resumed both original native threads in their mapped directories")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--codex", default=shutil.which("codex.exe"))
    args = parser.parse_args()
    if not args.codex:
        parser.error("--codex must point to the native executable")
    with tempfile.TemporaryDirectory(prefix="lanxi-p3-native-", ignore_cleanup_errors=True) as temp:
        with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(temp).resolve(), server.server_port, args.codex)
            finally:
                server.shutdown()
