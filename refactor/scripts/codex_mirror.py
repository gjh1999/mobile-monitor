"""Project completed Codex App Server turns into P2 mirror events."""

import argparse
from hashlib import sha256
import json
from pathlib import Path
from queue import Empty
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from rpc_errors import RPCError, RPCNotSent
from session_retirement import (
    _has_context, checked_summary, delete_local_session, ensure_leaf, local_version,
    summary_context_item,
)
from universal_rpc import UniversalRPC


def dispatch_message(rpc, thread_id, item_id, content):
    """Send one locally reserved outbox item through the caller's native session."""
    if not all(isinstance(value, str) and value for value in (thread_id, item_id, content)):
        raise ValueError("thread ID, item ID and message content are required")
    try:
        response = rpc.call("turn/start", {
            "threadId": thread_id,
            "clientUserMessageId": item_id,
            "input": [{"type": "text", "text": content, "text_elements": []}],
        })
    except RPCNotSent:
        return {"state": "pending"}
    except (ConnectionError, TimeoutError, OSError, Empty, RPCError):
        # A lost reply can follow native acceptance. Only a pre-write refusal
        # makes a retry safe without positive reconciliation evidence.
        return {"state": "unknown"}
    turn_id = (response.get("turn") or {}).get("id")
    if not isinstance(turn_id, str) or not turn_id:
        return {"state": "unknown"}
    return {"state": "confirmed", "turn_id": turn_id}


def reconcile_message(rpc, thread_id, receipt_turn_id=None, *, item_id=None):
    """Confirm an exact native turn receipt or persisted client message ID."""
    if not receipt_turn_id and not item_id:
        return {"state": "unknown"}
    try:
        response = rpc.call("thread/read", {"threadId": thread_id, "includeTurns": True})
    except (OSError, Empty, RPCError):
        return {"state": "unknown"}
    thread = response["thread"]
    if thread.get("id") != thread_id:
        return {"state": "unknown"}
    matches = []
    for turn in thread.get("turns", []):
        turn_id = turn.get("id")
        if not turn_id:
            continue
        if turn_id == receipt_turn_id:
            return {"state": "confirmed", "turn_id": turn_id}
        if item_id and any(
            item.get("type") == "userMessage" and item.get("clientId") == item_id
            for item in turn.get("items", [])
        ):
            matches.append(turn_id)
    if len(matches) == 1:
        return {"state": "confirmed", "turn_id": matches[0]}
    return {"state": "unknown"}


def check_native_retirement(rpc, thread_id):
    """Check the source session before publishing a conversation deletion."""
    thread = rpc.call("thread/read", {
        "threadId": thread_id, "includeTurns": False,
    })["thread"]
    status = thread.get("status") or {}
    if thread.get("id") != thread_id or status.get("type") != "idle" or status.get("activeFlags"):
        raise ValueError("source Codex thread must be idle before retirement")
    ensure_leaf(rpc, thread_id)


def prepare_retirement_summary(state_dir, thread_id, target_thread_id, markdown):
    """Persist the exact Markdown that must be confirmed in the target thread."""
    from personal_sync import save_retirement_summary

    if not target_thread_id or target_thread_id == thread_id:
        raise ValueError("retirement summary requires a different target thread")
    content, sha256 = checked_summary(markdown)
    document = save_retirement_summary(Path(state_dir), thread_id, content, sha256)
    return {
        "content": content, "summary_sha256": sha256, "path": str(document),
        "native_item": summary_context_item(thread_id, content, sha256),
    }


def apply_native_tombstone(state_dir, codex_home, thread_id):
    """Clean local native records after the caller has persisted a tombstone."""
    delete_local_session(Path(state_dir), Path(codex_home), thread_id)


def verified_summary_event(codex_home, workspace_id, source_id, target_id, item_id, summary):
    """Build the coordinator event only after the target has persisted the summary."""
    if source_id == target_id or not item_id:
        raise ValueError("summary event requires a distinct target and stable item ID")
    content = summary["content"]
    checksum = summary["summary_sha256"]
    if sha256(content.encode("utf-8")).hexdigest() != checksum:
        raise ValueError("summary checksum does not match the content")
    home = Path(codex_home)
    version = local_version(home, target_id)
    item = summary_context_item(source_id, content, checksum)
    if version is None or not _has_context(home, version[0].relative_to(home).as_posix(), 0, item):
        raise ValueError("target Codex history has not persisted the summary")
    return {
        "workspace_id": workspace_id, "thread_id": target_id,
        "source_event_id": f"summary/{source_id}/{checksum}",
        "turn_id": f"summary/{source_id}", "item_id": item_id,
        "kind": "message", "role": "user", "content": content,
        "status": "completed", "timestamp": 0,
    }


def handle_native_request(rpc, request, *, state_dir, codex_home):
    """Handle one local queue operation using the owning Codex connection."""
    operation = request["operation"]
    thread_id = request["thread_id"]
    if operation == "deliver":
        existing = reconcile_message(rpc, thread_id, item_id=request["item_id"])
        if existing["state"] == "confirmed":
            return existing
        return dispatch_message(rpc, thread_id, request["item_id"], request["content"])
    if operation == "probe":
        return reconcile_message(rpc, thread_id, item_id=request["item_id"])
    if operation == "prepare_delete":
        check_native_retirement(rpc, thread_id)
        return {"state": "ready"}
    if operation == "clear_native":
        apply_native_tombstone(state_dir, codex_home, thread_id)
        return {"state": "confirmed"}
    raise ValueError("unsupported native conversation operation")


def project_thread(thread, workspace_id):
    events = []
    if not isinstance(thread.get("id"), str) or not thread["id"]:
        raise ValueError("Codex thread has no stable ID")
    for turn in thread.get("turns", []):
        status = turn.get("status")
        if status not in {"completed", "failed", "interrupted"}:
            continue
        turn_id = turn["id"]

        def event(item_id, kind, role, content, item_status, *, client_id=None):
            events.append({
                "workspace_id": workspace_id, "thread_id": thread["id"],
                "source_event_id": f"{turn_id}/{kind}/{item_id}",
                "turn_id": turn_id, "item_id": client_id or item_id, "kind": kind,
                "role": role, "content": content, "status": item_status,
                "timestamp": thread.get("createdAt", 0),
            })

        for item in turn.get("items", []):
            item_type = item.get("type")
            item_id = item.get("id")
            if not isinstance(item_id, str) or not item_id:
                continue
            if item_type == "userMessage":
                text = "\n".join(part["text"] for part in item.get("content", [])
                                 if part.get("type") == "text" and isinstance(part.get("text"), str))
                client_id = item.get("clientId")
                event(item_id, "message", "user", text, "completed",
                      client_id=client_id if isinstance(client_id, str) else None)
            elif item_type == "agentMessage" and isinstance(item.get("text"), str):
                event(item_id, "message", "assistant", item["text"], "completed")
            elif item_type in {"commandExecution", "fileChange", "mcpToolCall", "dynamicToolCall"}:
                event(item_id, "tool_call", "assistant", item_type, "completed")
                outcome = item.get("status")
                if outcome in {"completed", "failed", "declined"}:
                    event(item_id, "tool_result", "tool", item_type, outcome)
        event(turn_id, "turn_status", "system", "", status)
    return events


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--workspace")
    parser.add_argument("--thread", required=True)
    parser.add_argument("--operation", choices=("project", "reconcile"),
                        default="project")
    parser.add_argument("--item")
    parser.add_argument("--receipt-turn")
    args = parser.parse_args()
    if args.operation == "project" and not args.workspace:
        parser.error("--workspace is required for projection")
    if args.operation == "reconcile" and not (args.item or args.receipt_turn):
        parser.error("--item or --receipt-turn is required for reconciliation")
    rpc = UniversalRPC("codex")
    try:
        if args.operation == "reconcile":
            result = reconcile_message(rpc, args.thread, args.receipt_turn, item_id=args.item)
        else:
            thread = rpc.call("thread/read", {"threadId": args.thread, "includeTurns": True})["thread"]
            result = project_thread(thread, args.workspace)
        print(json.dumps(result))
    finally:
        rpc.close()


if __name__ == "__main__":
    main()
