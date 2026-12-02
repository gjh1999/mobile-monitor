"""Exercise P3 receipts against native Codex approval requests."""

from http.server import ThreadingHTTPServer
from contextlib import nullcontext
import os
from pathlib import Path
import tempfile
from threading import Thread
import time
from unittest.mock import patch

from check_p2_native import UniversalRPC, dispatch_message
from automation import Approvals
from handoff_approvals import (
    apply_decision, publish_source_request, reconcile_native_decision, report_source_decision,
)
from p2_native_bridge import wait_for_idle
from run_c0_thread_resume import FixtureHandler, PROMPT_A, write_codex_config


def run(root, port, coordinator=None, lease=None):
    home = root / "codex-home"
    write_codex_config(home, port)
    env = dict(os.environ, CODEX_HOME=str(home), NO_PROXY="localhost,127.0.0.1")
    rpc = UniversalRPC("codex", custom_process=UniversalRPC._find_process("codex", env=env))
    approvals = rpc.approvals = Approvals()
    ledger = root / "receipts.sqlite3"
    try:
        for label, choice in (("accept", "accept_once"), ("deny", "deny"),
                              ("lost", "accept_once"), ("revoked", "accept_once")):
            work = root / label
            work.mkdir()
            thread = rpc.call("thread/start", {
                "cwd": str(work), "approvalPolicy": "untrusted", "sandbox": "workspace-write",
            })["thread"]["id"]
            sent = dispatch_message(rpc, thread, label, PROMPT_A)
            assert sent["state"] == "confirmed", sent
            deadline = time.monotonic() + 12
            while time.monotonic() < deadline:
                pending = [row for row in approvals.pending("codex")
                           if row["details"].get("threadId") == thread]
                if pending:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("Codex did not produce the expected approval")
            token, = (row["token"] for row in pending)
            with approvals.lock:
                request_id = approvals.items[token]["request"]["id"]
            record = {
                "decision_id": label, "request_id": request_id, "source_device_id": "device_A",
                "thread_id": thread, "fencing_token": 7, "decision": choice,
            }
            if coordinator:
                record["fencing_token"] = lease["fencing_token"]
                request = publish_source_request(coordinator, "workspace_W", approvals, rpc, token)
                body = {key: value for key, value in record.items() if key != "request_id"}
                coordinator.handoff_approval_decision(
                    "workspace_W", request["request_id"], label, body,
                )
            send = rpc.send

            def lost_response(packet, *args, **kwargs):
                send(packet, *args, **kwargs)
                if packet.get("id") == request_id and "result" in packet:
                    raise OSError("simulated connection loss after the native write")

            transport = patch.object(rpc, "send", side_effect=lost_response) if label == "lost" else nullcontext()
            checks = 0

            def verify_authority(value):
                nonlocal checks
                checks += 1
                if label == "revoked" and checks != 1:
                    return False
                if coordinator:
                    renewed = coordinator.request("workspace_W", "lease/renew", {
                        "lease_id": lease["lease_id"], "fencing_token": lease["fencing_token"],
                    }, workspace=True)
                    return (renewed["device_id"], renewed["fencing_token"]) == (
                        value["source_device_id"], value["fencing_token"],
                    )
                return value["source_device_id"] == "device_A" and value["fencing_token"] == 7

            expected = {"lost": "unknown", "revoked": "rejected"}.get(label, "executed")
            with transport:
                for _ in range(2):
                    if coordinator:
                        result = report_source_decision(
                            coordinator, "workspace_W", ledger, approvals, rpc, token, label,
                            verify_authority,
                        )
                        assert result["execution"] == expected, result
                        if label == "lost":
                            break
                        continue
                    assert apply_decision(
                        ledger, approvals, rpc, token, record,
                        verify_authority=verify_authority,
                    ) == expected
            if label == "revoked":
                assert checks == 2 and approvals.pending("codex")
                assert approvals.decide_pending(token, allow=False, client="codex") == "denied"
            wait_for_idle(rpc, thread, sent["turn_id"])
            marker = work / "marker.txt"
            if choice == "accept_once" and label != "revoked":
                assert marker.read_text().splitlines() == ["A-marker"]
            else:
                assert not marker.exists()
            if label == "lost":
                if coordinator:
                    result = report_source_decision(
                        coordinator, "workspace_W", ledger, approvals, rpc, token, label, verify_authority,
                    )
                    assert result["execution"] == "executed" and result["native_verified"], result
                else:
                    assert reconcile_native_decision(ledger, rpc, label) == "executed"
                assert marker.read_text().splitlines() == ["A-marker"]
    finally:
        rpc.close()
        rpc.p.wait(timeout=5)
    print("P3 native approvals covered accept, decline, lost receipt and authority revocation")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lanxi-p3-approval-", ignore_cleanup_errors=True) as temp:
        with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(temp).resolve(), server.server_port)
            finally:
                server.shutdown()
