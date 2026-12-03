"""Single-request native bridge for isolated P2 black-box acceptance."""

import json
import os
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
from codex_mirror import handle_native_request
from universal_rpc import UniversalRPC
from rpc_errors import RPCError


def main():
    root = Path(os.environ["LANXI_P2_FIXTURE_ROOT"]).resolve(strict=True)
    home = root / "codex-home"
    if home.resolve(strict=True) != home or not (home / "config.toml").is_file():
        raise ValueError("isolated P2 Codex home is required")
    if home == Path.home() / ".codex" or not root.name.startswith("lanxi-p2-"):
        raise ValueError("P2 bridge requires a dedicated fixture directory")
    request = json.load(sys.stdin)
    env = dict(os.environ, CODEX_HOME=str(home), NO_PROXY="localhost,127.0.0.1")
    process = UniversalRPC._find_process("codex", env=env)
    rpc = UniversalRPC("codex", custom_process=process)
    try:
        if request["operation"] in {"deliver", "prepare_delete"}:
            rpc.call("thread/resume", {"threadId": request["thread_id"]})
        result = handle_native_request(rpc, request, state_dir=root, codex_home=home)
        if request["operation"] == "deliver" and result["state"] == "confirmed":
            wait_for_idle(rpc, request["thread_id"], result["turn_id"])
        print(json.dumps(result))
    finally:
        rpc.close()
        process.wait(timeout=5)


def wait_for_idle(rpc, thread_id, turn_id=None):
    deadline = time.monotonic() + 25
    while time.monotonic() < deadline:
        try:
            thread = rpc.call("thread/read", {
                "threadId": thread_id, "includeTurns": turn_id is not None,
            })["thread"]
        except RPCError as error:
            if "not materialized yet" not in str(error.detail):
                raise
            time.sleep(0.2)
            continue
        recorded = turn_id is None or any(
            turn["id"] == turn_id and turn["status"] in {"completed", "failed", "interrupted"}
            for turn in thread.get("turns", [])
        )
        if recorded and thread["status"]["type"] == "idle":
            return
        time.sleep(0.25)
    raise TimeoutError("native P2 fixture thread did not become idle")


if __name__ == "__main__":
    main()
