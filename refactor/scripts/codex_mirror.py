"""Project completed Codex App Server turns into P2 mirror events."""

import argparse
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from universal_rpc import UniversalRPC


def project_thread(thread, workspace_id):
    events = []
    if not isinstance(thread.get("id"), str) or not thread["id"]:
        raise ValueError("Codex thread has no stable ID")
    for turn in thread.get("turns", []):
        status = turn.get("status")
        if status not in {"completed", "failed", "interrupted"}:
            continue
        turn_id = turn["id"]

        def event(item_id, kind, role, content, item_status):
            events.append({
                "workspace_id": workspace_id, "thread_id": thread["id"],
                "source_event_id": f"{turn_id}/{kind}/{item_id}",
                "turn_id": turn_id, "item_id": item_id, "kind": kind,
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
                event(item_id, "message", "user", text, "completed")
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
    parser.add_argument("--workspace", required=True)
    parser.add_argument("--thread", required=True)
    args = parser.parse_args()
    rpc = UniversalRPC("codex")
    try:
        result = rpc.call("thread/read", {"threadId": args.thread, "includeTurns": True})
        print(json.dumps(project_thread(result["thread"], args.workspace)))
    finally:
        rpc.close()


if __name__ == "__main__":
    main()
