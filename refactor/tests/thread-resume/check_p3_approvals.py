"""Exercise P3 receipts against native Codex approval requests."""

from http.server import ThreadingHTTPServer
from contextlib import nullcontext
from hashlib import sha256
import os
from pathlib import Path
import tempfile
from threading import Thread
import time
from types import SimpleNamespace
from unittest.mock import patch

from check_p2_native import UniversalRPC, dispatch_message
from automation import Approvals
from handoff_approvals import (
    apply_decision, publish_source_request, reconcile_native_decision, report_source_decision,
)
from p2_native_bridge import wait_for_idle
from run_c0_thread_resume import FixtureHandler, PROMPT_A, write_codex_config


def decide_in_qt(root, approvals, pending, choice, settings, coordinator):
    import monitor
    from desktop_qt import MainWindow
    from PySide6.QtWidgets import QApplication

    class Shared:
        def detach(self):
            pass

    app = QApplication.instance() or QApplication([])
    token = pending["token"]
    with (
        patch.object(monitor, "ROOT", root),
        patch.object(monitor, "approvals", approvals),
        patch.object(monitor, "config", return_value={"handoffApprovals": settings}),
        patch.object(monitor, "start_background_service", side_effect=lambda stop: (stop, None)),
        patch.dict(os.environ, {"LANXI_DEVICE_TOKEN": coordinator.token}),
        patch("desktop_glass.local_wallpapers", return_value=[]),
    ):
        window = MainWindow(Shared())
        try:
            window.timer.stop()
            window.approval_timer.stop()
            window.activity_timer.stop()
            window.show()
            window.refresh_approvals()
            dialog = window.approval_dialog
            assert dialog is not None and dialog.isVisible()
            button = dialog.approve_all if choice == "accept_once" else dialog.reject_current
            assert button.isEnabled()
            button.click()
            deadline = time.monotonic() + 15
            while window._approval_sending and time.monotonic() < deadline:
                app.processEvents()
                time.sleep(0.02)
            assert not window._approval_sending
            expected = "allowed" if choice == "accept_once" else "denied"
            assert window._approval_feedback[token][1] == expected
        finally:
            window.shutdown()
            window.close()
            app.processEvents()


def relay_remote_decision(root, approvals, token, settings, coordinator):
    import monitor
    from codex_workspace import CodexWorkspace
    from personal_relay import Records

    records = Records(root / "approval-relay.sqlite3", "p3-wire")

    def store(device):
        return SimpleNamespace(client=SimpleNamespace(device=device), index=records.index,
                               read=records.read, put=records.put)

    source, target = store("device_A"), store("device_B")
    requester = CodexWorkspace(Approvals())
    with (
        patch.object(monitor, "ROOT", root),
        patch.object(monitor, "approvals", approvals),
        patch.object(monitor, "config", return_value={"handoffApprovals": settings}),
        patch.dict(os.environ, {"LANXI_DEVICE_TOKEN": coordinator.token}),
    ):
        relay = CodexWorkspace(approvals, decide_source=monitor.workspace_codex.decide_source)
        relay.sync(source)
        requester.sync(target)
        remote_token, = (row["token"] for row in requester.pending())
        assert remote_token == f"remote:device_A:{token}"
        assert requester.decide(remote_token, True) == "queued"
        requester.sync(target)
        assert not requester.decisions()
        relay.sync(source)
        # Re-read the same queued request with a fresh relay before the requester sees its receipt.
        restarted = CodexWorkspace(approvals, decide_source=monitor.workspace_codex.decide_source)
        restarted.sync(source)
        requester.sync(target)
        assert requester.decisions() == {remote_token: "allowed"}


def run(root, port, coordinator=None, lease=None, qt=False, sync=None):
    home = root / "codex-home"
    write_codex_config(home, port)
    env = dict(os.environ, CODEX_HOME=str(home), NO_PROXY="localhost,127.0.0.1")
    rpc = UniversalRPC("codex", custom_process=UniversalRPC._find_process("codex", env=env))
    approvals = rpc.approvals = Approvals()
    ledger = root / "receipts.sqlite3"
    try:
        cases = [("accept", "accept_once"), ("deny", "deny"),
                 ("lost", "accept_once"), ("revoked", "accept_once")]
        if qt:
            cases.append(("remote", "accept_once"))
        for label, choice in cases:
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
            if qt and label in {"accept", "deny", "remote"}:
                project_dir, = coordinator.paths
                settings = {
                    "url": coordinator.url, "device": coordinator.device, "executable": str(sync),
                    "projects": {"workspace_W": {"path": str(project_dir), "threads": [thread]}},
                }
                if label == "remote":
                    relay_remote_decision(root, approvals, token, settings, coordinator)
                else:
                    decide_in_qt(root, approvals, pending[0], choice, settings, coordinator)
                key = sha256(token.encode()).hexdigest()
                receipt = coordinator.handoff_approval_decision("workspace_W", key, key)
                assert receipt["execution"] == "executed" and receipt["decision"] == choice, receipt
                assert receipt["thread_id"] == thread and receipt["fencing_token"] == lease["fencing_token"], receipt
                wait_for_idle(rpc, thread, sent["turn_id"])
                marker = work / "marker.txt"
                if choice == "accept_once":
                    assert marker.read_text().splitlines() == ["A-marker"]
                else:
                    assert not marker.exists()
                continue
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
            if coordinator:
                coordinator.handoff_approval_decision("workspace_W", request["request_id"], label, body)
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
    if qt:
        print("Original R51 Qt approval buttons drove accepted and declined native requests")
        print("Cross-device relay recovered the persisted source result without executing twice")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="lanxi-p3-approval-", ignore_cleanup_errors=True) as temp:
        with ThreadingHTTPServer(("127.0.0.1", 0), FixtureHandler) as server:
            Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(temp).resolve(), server.server_port)
            finally:
                server.shutdown()
