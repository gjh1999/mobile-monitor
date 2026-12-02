"""Durable source-side receipts for project handoff approvals."""

from contextlib import closing
from hashlib import sha256
import json
import sqlite3
import subprocess
import sys
from pathlib import Path
from coordination_client import ControlDenied


def publish_source_request(client, project, approvals, rpc, token):
    with approvals.lock:
        item = approvals.items[token]
        if item["rpc"] is not rpc or item["decision"] is not None or item["expires"] <= approvals.clock():
            raise ValueError("native approval is no longer pending on the source")
        thread = item["request"]["params"]["threadId"]
        expires = int(item["expires"])
    return client.register_handoff_approval(project, sha256(token.encode()).hexdigest(), thread, expires)


def decide_source_request(client, project, project_dir, executable, ledger, approvals, rpc, token, allow):
    """Route a source-side UI decision through the current workspace lease."""
    with approvals.lock:
        item = approvals.items.get(token)
        if not item or item["rpc"] is not rpc:
            return "not_found"
        if item["decision"] is None and item["expires"] <= approvals.clock():
            return "expired"
    bundle = getattr(sys, "_MEIPASS", None)
    binary = Path(executable) if executable else Path(bundle, "lanxi-sync.exe") if bundle else None
    if not binary or not binary.is_absolute() or not binary.is_file():
        return "unavailable"
    try:
        status = subprocess.run(
            [str(binary), "lease", "status", "--project-dir", str(project_dir), "--json"],
            capture_output=True, text=True, encoding="utf-8", timeout=5, check=True,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        lease = json.loads(status.stdout).get("lease")
        if not lease or lease["device_id"] != client.device:
            return "control_lost"
        request_id = sha256(token.encode()).hexdigest()
        decision_id = request_id
        if item["decision"] is None:
            request = publish_source_request(client, project, approvals, rpc, token)
            client.handoff_approval_decision(project, request_id, decision_id, {
                "decision_id": decision_id, "source_device_id": client.device, "thread_id": request["thread_id"],
                "fencing_token": lease["fencing_token"], "decision": "accept_once" if allow else "deny",
            })

        def verify_authority(value):
            try:
                current = client.request(project, "lease/renew", {
                    "lease_id": lease["lease_id"], "fencing_token": lease["fencing_token"],
                }, workspace=True)
            except ControlDenied:
                return False
            return (current["device_id"], current["fencing_token"]) == (
                value["source_device_id"], value["fencing_token"],
            )

        record = report_source_decision(
            client, project, ledger, approvals, rpc, token, decision_id, verify_authority,
        )
        if record["execution"] in {"executed", "rejected", "unknown"}:
            subprocess.run(
                [str(binary), "handoff", "approval", "--project-dir", str(project_dir), "--file", "-", "--json"],
                input=json.dumps([{**record, "status": record["execution"]}]),
                capture_output=True, text=True, encoding="utf-8", timeout=5, check=True,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
    except ControlDenied as error:
        return "control_lost" if error.code in (403, 409) else "unknown_delivery"
    except (OSError, ValueError, KeyError, TypeError, sqlite3.Error, subprocess.SubprocessError):
        return "unknown_delivery"
    if record["execution"] == "executed":
        return "allowed" if record["decision"] == "accept_once" else "denied"
    return "control_lost" if record["execution"] == "rejected" else "unknown_delivery"


def report_source_decision(client, project, path, approvals, rpc, token, decision_id, verify_authority):
    request_id = sha256(token.encode()).hexdigest()
    record = client.handoff_approval_decision(project, request_id, decision_id)
    if (record["source_device_id"], record["request_id"], record["decision_id"]) != (
        client.device, request_id, decision_id,
    ):
        raise ValueError("coordinator approval does not match the originating request")
    current = record["execution"]
    if current in {"executed", "rejected"}:
        return record
    if current == "pending":
        with approvals.lock:
            item = approvals.items.get(token)
            if item is None or item["rpc"] is not rpc:
                raise ValueError("original native approval connection is unavailable")
            native_request_id = item["request"]["id"]
        local = {**record, "request_id": native_request_id}
        state = apply_decision(path, approvals, rpc, token, local, verify_authority=verify_authority)
    else:
        state = reconcile_native_decision(path, rpc, decision_id) or "unknown"
    return client.handoff_approval_decision(project, request_id, decision_id, {
        "source_device_id": client.device,
        "execution": state,
        "native_verified": current == "unknown" and state == "executed",
    }, receipt=True)


def apply_decision(path, approvals, rpc, token, decision, *, verify_authority):
    """Execute a recorded decision at most once through the original connection."""
    decision_id = decision["decision_id"]
    choice = decision["decision"]
    if not decision_id or choice not in {"accept_once", "deny"}:
        raise ValueError("invalid handoff approval decision")
    payload = json.dumps({key: decision[key] for key in (
        "decision_id", "request_id", "source_device_id", "thread_id",
        "fencing_token", "decision",
    )}, sort_keys=True, separators=(",", ":"))
    with closing(sqlite3.connect(path)) as db:
        db.execute("""CREATE TABLE IF NOT EXISTS handoff_approval_receipts (
            decision_id TEXT PRIMARY KEY, payload TEXT NOT NULL, state TEXT NOT NULL)""")
        db.execute("""CREATE TABLE IF NOT EXISTS handoff_approval_native (
            decision_id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, turn_id TEXT NOT NULL,
            item_id TEXT NOT NULL, choice TEXT NOT NULL)""")
        previous = db.execute(
            "SELECT payload, state FROM handoff_approval_receipts WHERE decision_id=?", (decision_id,)
        ).fetchone()
        if previous:
            return _replay(previous, payload)
        if verify_authority(decision) is not True:
            raise ValueError("handoff approval source authority was not confirmed")
        with approvals.lock:
            item = approvals.items.get(token)
            if (not item or item["rpc"] is not rpc or
                    item["request"]["id"] != decision["request_id"] or
                    item["request"].get("params", {}).get("threadId") != decision["thread_id"]):
                return "rejected"
            if item["expires"] <= approvals.clock():
                return "rejected"
            if item["decision"] is not None:
                return "unknown"
            request = item["request"]
            params = request.get("params", {})
        with db:
            claim = db.execute(
                "INSERT OR IGNORE INTO handoff_approval_receipts VALUES (?, ?, 'unknown')",
                (decision_id, payload),
            )
            if (claim.rowcount and request["method"] == "item/commandExecution/requestApproval"
                    and params.get("turnId") and params.get("itemId")):
                db.execute("INSERT INTO handoff_approval_native VALUES (?, ?, ?, ?, ?)",
                           (decision_id, decision["thread_id"], params["turnId"], params["itemId"], choice))
        if not claim.rowcount:
            previous = db.execute(
                "SELECT payload, state FROM handoff_approval_receipts WHERE decision_id=?", (decision_id,)
            ).fetchone()
            return _replay(previous, payload)

        def before_write():
            if verify_authority(decision) is not True:
                raise ControlDenied(detail="handoff approval source authority changed")
            if item["expires"] <= approvals.clock():
                raise ControlDenied(detail="handoff approval expired before delivery")
            return True

        outcome = approvals.decide_pending(
            token, allow=choice == "accept_once", client="codex", transport_guard=before_write,
        )
        if outcome == ("allowed" if choice == "accept_once" else "denied"):
            state = "executed"
        elif outcome in {"not_found", "expired", "control_lost"}:
            state = "rejected"
        else:
            state = "unknown"
        with db:
            db.execute("UPDATE handoff_approval_receipts SET state=? WHERE decision_id=? AND state='unknown'",
                       (state, decision_id))
        return db.execute("SELECT state FROM handoff_approval_receipts WHERE decision_id=?",
                          (decision_id,)).fetchone()[0]


def _replay(previous, payload):
    if previous[0] != payload:
        raise ValueError("handoff approval decision conflicts with its original payload")
    return previous[1]


def reconcile_native_decision(path, rpc, decision_id):
    """Read the original command item to settle an ambiguous approval receipt."""
    with closing(sqlite3.connect(path)) as db:
        row = db.execute(
            """SELECT r.state, n.thread_id, n.turn_id, n.item_id, n.choice
               FROM handoff_approval_receipts r LEFT JOIN handoff_approval_native n USING (decision_id)
               WHERE r.decision_id=?""", (decision_id,),
        ).fetchone()
        if row is None:
            return None
        state, thread_id, turn_id, item_id, choice = row
        if state != "unknown" or thread_id is None:
            return state
        result = rpc.call("thread/read", {"threadId": thread_id, "includeTurns": True})
        thread = result["thread"]
        if thread["id"] != thread_id:
            return state
        expected = "completed" if choice == "accept_once" else "declined"
        if not any(turn["id"] == turn_id and any(
            item.get("id") == item_id and item.get("type") == "commandExecution"
            and item.get("status") == expected for item in turn.get("items", [])
        ) for turn in thread.get("turns", [])):
            return state
        with db:
            db.execute("""UPDATE handoff_approval_receipts SET state='executed'
                          WHERE decision_id=? AND state='unknown'""", (decision_id,))
        return db.execute("SELECT state FROM handoff_approval_receipts WHERE decision_id=?",
                          (decision_id,)).fetchone()[0]
